use crate::migration::auth::{
    MigrationAdmission, MigrationLimits, MigrationReceiverAuthorization, MigrationReplayCache,
};
use crate::migration::journal::{
    DestinationPhase, DestinationRecord, JournalRecord, MigrationJournal,
    MIGRATION_JOURNAL_SCHEMA_VERSION,
};
use crate::migration::receiver::{MigrationReceiver, ReceiverOutcome, RECEIVER_IDLE_TIMEOUT};
use chv_common::migration_auth::{MigrationAuthError, MigrationAuthorizationClaims};
use chv_common::types::BackendLocator;
use chv_errors::ChvError;
use chv_stord_api::chv_stord_api::{
    migration_message, storage_migration_service_server::StorageMigrationService, MigrationMessage,
    MigrationReady,
};
use chv_stord_backends::StorageBackend;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::Stream;
use tonic::{Request, Response, Status, Streaming};
use tracing::{error, info, warn};

/// Maximum volume size accepted for a migration (16 TiB).
const MAX_MIGRATION_SIZE_BYTES: u64 = 16 * 1024 * 1024 * 1024 * 1024;

/// Tonic service implementation for the storage migration receiver.
///
/// This handles incoming bidirectional streams. The first message in the
/// stream must be InitMigration, which causes this node to act as the
/// migration destination (receiver).
pub struct StorageMigrationServiceImpl<B: StorageBackend> {
    backend: Arc<B>,
    runtime_dir: Option<std::path::PathBuf>,
    /// Control-plane token verification policy (issue #663). Checked before
    /// any backend call that can provision a volume.
    authorization: MigrationReceiverAuthorization,
    /// Per-node in-flight count/byte limits, shared by every accepted
    /// stream (including both serving paths for the same service value).
    admission: Arc<MigrationAdmission>,
    /// Single-use token nonces, bounded by token expiry.
    replay: Arc<MigrationReplayCache>,
    /// Durable destination ownership journal (issue #1057).
    journal: Arc<MigrationJournal>,
}

impl<B: StorageBackend> StorageMigrationServiceImpl<B> {
    pub fn new(
        backend: Arc<B>,
        runtime_dir: std::path::PathBuf,
        authorization: MigrationReceiverAuthorization,
        limits: MigrationLimits,
    ) -> Self {
        let admission = MigrationAdmission::new(limits).unwrap_or_else(|error| {
            warn!(
                error = %error,
                "invalid migration admission limits; all inbound migrations will be rejected"
            );
            MigrationAdmission::unavailable()
        });
        let journal = Arc::new(MigrationJournal::for_runtime_dir(&runtime_dir));
        Self {
            backend,
            runtime_dir: Some(runtime_dir),
            authorization,
            admission,
            replay: MigrationReplayCache::new(),
            journal,
        }
    }

    /// Share one journal instance with the source service and startup
    /// recovery (tests keep the constructor default).
    pub fn with_migration_journal(mut self, journal: Arc<MigrationJournal>) -> Self {
        self.journal = journal;
        self
    }

    fn destination_locator(&self, volume_id: &str, backend_class: &str) -> BackendLocator {
        let locator = if self.backend.supports_artifact_stat(backend_class) {
            // Canonical local receiving carrier. The backend's
            // create_receiving_volume writes `{volume_id}.img` under
            // runtime_dir; stat and destroy resolve relative locators the
            // same way.
            format!("{volume_id}.img")
        } else {
            volume_id.to_string()
        };
        BackendLocator {
            backend_class: backend_class.to_string(),
            locator,
            options: Default::default(),
        }
    }

    fn is_local_destination_class(backend_class: &str) -> bool {
        matches!(backend_class, "" | "local" | "local-file" | "localdisk")
    }

    /// Validate a persisted destination locator before passing it to
    /// `backend.destroy` during restart recovery.
    ///
    /// Local-class carriers are always `runtime_dir/{volume_id}.img` by
    /// contract. A persisted absolute path, `..` traversal, or any other
    /// unexpected locator must fail closed rather than deleting an arbitrary
    /// path. The expected path is also checked canonically against
    /// `runtime_dir` (and must be a regular file if present) so a symlinked
    /// artifact cannot redirect the unlink outside the runtime directory.
    fn recovery_destination_locator(
        &self,
        record: &DestinationRecord,
    ) -> Result<BackendLocator, ChvError> {
        let locator = BackendLocator {
            backend_class: record.backend_class.clone(),
            locator: record.locator.clone(),
            options: Default::default(),
        };
        if !Self::is_local_destination_class(&record.backend_class) {
            return Ok(locator);
        }
        let invalid = |reason: String| ChvError::Precondition {
            code: "DESTINATION_MIGRATION_LOCATOR_INVALID".to_string(),
            reason: format!(
                "stord restart recovery refused unsafe local destination locator '{}' \
                 for volume '{}' on backend '{}': {reason}. Inspect and remove the journal \
                 record under {} once resolved",
                record.locator,
                record.volume_id,
                record.backend_class,
                self.journal.dir().display()
            ),
        };
        if !chv_common::is_safe_filesystem_id(&record.volume_id) {
            return Err(invalid(format!(
                "volume_id '{}' is not a safe id",
                record.volume_id
            )));
        }
        let expected = format!("{}.img", record.volume_id);
        if record.locator != expected {
            return Err(invalid(format!(
                "expected canonical local locator '{expected}', got '{}'; absolute, \
                 parent-traversal, and unexpected locators are refused",
                record.locator
            )));
        }
        let runtime_dir = self.runtime_dir.as_deref().ok_or_else(|| {
            invalid("runtime_dir is unavailable for the canonical containment check".to_string())
        })?;
        let runtime_canonical = crate::handlers::canonicalize_or_ancestor(runtime_dir)
            .map_err(|e| invalid(format!("cannot canonicalize runtime_dir: {e}")))?;
        let artifact = runtime_dir.join(&expected);
        let artifact_canonical = crate::handlers::canonicalize_or_ancestor(&artifact)
            .map_err(|e| invalid(format!("cannot canonicalize destination artifact: {e}")))?;
        if !artifact_canonical.starts_with(&runtime_canonical) {
            return Err(invalid(format!(
                "destination artifact '{}' escapes runtime_dir '{}'",
                artifact.display(),
                runtime_dir.display()
            )));
        }
        match std::fs::symlink_metadata(&artifact) {
            Ok(metadata)
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() =>
            {
                return Err(invalid(format!(
                    "destination artifact '{}' is not a regular file \
                     (symlink/non-regular artifacts are refused)",
                    artifact.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(invalid(format!(
                    "cannot inspect destination artifact '{}': {e}",
                    artifact.display()
                )))
            }
        }
        Ok(locator)
    }

    async fn abort_created_destination_volume(
        &self,
        volume_id: &str,
        handle: &str,
        locator: &BackendLocator,
    ) {
        if let Err(e) = self.backend.close(volume_id, handle).await {
            warn!(
                volume_id = %volume_id,
                error = %e,
                "failed to close destination volume during pre-ready abort"
            );
        }
        self.destroy_owned_destination_volume(volume_id, locator)
            .await;
    }

    async fn destroy_owned_destination_volume(&self, volume_id: &str, locator: &BackendLocator) {
        match self.backend.destroy(volume_id, locator).await {
            Ok(()) => {
                if let Err(e) = self.journal.remove_destination(volume_id).await {
                    error!(
                        volume_id = %volume_id,
                        error = %e,
                        "destination volume cleaned but journal record removal failed; restart recovery will retry"
                    );
                }
            }
            Err(e) => {
                error!(
                    volume_id = %volume_id,
                    backend_class = %locator.backend_class,
                    error = %e,
                    "failed to destroy interrupted destination volume; keeping journal record for fail-closed operator recovery"
                );
            }
        }
    }

    /// Resolve the destination journal record after `create_receiving_volume`
    /// failed for a backend whose pre-create stat proved the carrier absent.
    ///
    /// The backend is expected to remove an artifact it created itself before
    /// returning an error. Re-stat instead of assuming that: an artifact that
    /// appeared in the narrow window between pre-stat and create (or a backend
    /// that left its own partial behind) is not safe to destroy blindly. Only
    /// a proven-absent post-failure stat clears the intent record; an observed
    /// or unobservable artifact downgrades the record to the fail-closed
    /// ambiguous shape (`preexisting_artifact = None`) so recovery/retry
    /// requires an operator instead of deleting a possibly external volume.
    ///
    /// If persisting that ambiguous downgrade fails, leaving the original
    /// `Preparing(Some(false))` record active would let restart recovery
    /// destructively act on a possibly external artifact. In that case the
    /// stale record is removed (or quarantined out of the `*.json` recovery
    /// set) and a severe error is returned to the caller; if neutralization
    /// also fails the returned `Precondition` fails closed loudly.
    async fn resolve_failed_destination_create(
        &self,
        record: &DestinationRecord,
        locator: &BackendLocator,
    ) -> Result<(), ChvError> {
        match self.backend.stat_artifact(&record.volume_id, locator).await {
            Ok(stat) if !stat.exists && !stat.part_in_flight => {
                if let Err(e) = self.journal.remove_destination(&record.volume_id).await {
                    error!(
                        volume_id = %record.volume_id,
                        error = %e,
                        "destination create failed with an absent artifact but journal record removal failed; restart recovery will retry idempotently"
                    );
                }
                Ok(())
            }
            Ok(stat) => {
                let mut ambiguous = record.clone();
                ambiguous.generation = ambiguous.generation.saturating_add(1);
                ambiguous.updated_at_unix_ms = chv_common::now_unix_ms();
                ambiguous.preexisting_artifact = None;
                ambiguous.error_message = format!(
                    "receiving-volume creation failed but an artifact is present (exists={}, part_in_flight={}); ownership is in doubt and recovery will fail closed",
                    stat.exists, stat.part_in_flight
                );
                self.persist_ambiguous_destination_failure(record, &ambiguous)
                    .await
            }
            Err(e) => {
                let mut ambiguous = record.clone();
                ambiguous.generation = ambiguous.generation.saturating_add(1);
                ambiguous.updated_at_unix_ms = chv_common::now_unix_ms();
                ambiguous.preexisting_artifact = None;
                ambiguous.error_message = format!(
                    "receiving-volume creation failed and post-failure artifact inspection failed: {e}; recovery will fail closed"
                );
                self.persist_ambiguous_destination_failure(record, &ambiguous)
                    .await
            }
        }
    }

    async fn persist_ambiguous_destination_failure(
        &self,
        stale_record: &DestinationRecord,
        ambiguous: &DestinationRecord,
    ) -> Result<(), ChvError> {
        let persist_error = match self.journal.persist_destination(ambiguous).await {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };
        error!(
            volume_id = %stale_record.volume_id,
            error = %persist_error,
            "failed to persist ambiguous destination create-failure state; neutralizing stale destructive Preparing record"
        );
        let severe = match self
            .journal
            .remove_destination(&stale_record.volume_id)
            .await
        {
            Ok(()) => {
                let severe = format!(
                    "SEVERE: failed to persist ambiguous destination create-failure state \
                     ({persist_error}); removed the stale Preparing record so restart \
                     recovery will not destructively act on volume '{}', but durable \
                     ambiguous metadata was NOT persisted",
                    stale_record.volume_id
                );
                error!(
                    volume_id = %stale_record.volume_id,
                    error = %persist_error,
                    "SEVERE: failed to persist ambiguous destination create-failure state; removed stale Preparing record as fail-closed fallback"
                );
                severe
            }
            Err(remove_error) => {
                error!(
                    volume_id = %stale_record.volume_id,
                    error = %persist_error,
                    remove_error = %remove_error,
                    "failed to persist ambiguous destination create-failure state and remove stale Preparing record; attempting quarantine"
                );
                match self
                    .journal
                    .quarantine_destination(&stale_record.volume_id)
                    .await
                {
                    Ok(quarantined) => {
                        let severe = format!(
                            "SEVERE: failed to persist ambiguous destination create-failure \
                             state ({persist_error}) and failed to remove the stale Preparing \
                             record ({remove_error}); quarantined it to '{}' so restart \
                             recovery will not destructively act on volume '{}', but durable \
                             ambiguous metadata was NOT persisted",
                            quarantined.display(),
                            stale_record.volume_id
                        );
                        error!(
                            volume_id = %stale_record.volume_id,
                            error = %persist_error,
                            remove_error = %remove_error,
                            quarantined = %quarantined.display(),
                            "SEVERE: failed to persist ambiguous destination create-failure state; quarantined stale Preparing record as fail-closed fallback"
                        );
                        severe
                    }
                    Err(quarantine_error) => {
                        let reason = format!(
                            "SEVERE: failed to persist ambiguous destination create-failure \
                             state ({persist_error}), failed to remove the stale Preparing \
                             record ({remove_error}), and failed to quarantine it \
                             ({quarantine_error}); restart recovery may destructively act on \
                             volume '{}'. Preserve any external artifact and delete the journal \
                             record under {} manually before restarting stord",
                            stale_record.volume_id,
                            self.journal.dir().display()
                        );
                        error!(
                            volume_id = %stale_record.volume_id,
                            error = %persist_error,
                            remove_error = %remove_error,
                            quarantine_error = %quarantine_error,
                            "SEVERE: failed to neutralize stale destructive Preparing record; failing closed"
                        );
                        return Err(ChvError::Precondition {
                            code: "DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE".to_string(),
                            reason,
                        });
                    }
                }
            }
        };
        Err(ChvError::Internal { reason: severe })
    }

    /// Recover destination-side migration journal records at startup
    /// (issue #1057).
    ///
    /// - `Finalized`: the destination verified and committed the volume; keep
    ///   the volume and clear the leftover journal record.
    /// - `Retained`: an explicit integrity/protocol failure deliberately kept
    ///   the partial volume for operator inspection; keep both the volume and
    ///   the record so restart does not erase that evidence.
    /// - `Receiving` (stord provably created the volume) or `Preparing` with
    ///   `preexisting_artifact == Some(false)` (pre-create stat proved the
    ///   carrier absent): destroy the stord-owned partial volume idempotently,
    ///   then remove the record.
    /// - `Preparing` with `preexisting_artifact == None` (backend cannot prove
    ///   absence before create): fail closed; startup refuses until an
    ///   operator resolves the in-doubt volume/journal entry.
    /// - `Some(true)`: never destroy a pre-existing artifact; drop the record.
    pub async fn recover_destinations(&self) -> Result<usize, ChvError> {
        let records = self.journal.load_all().await?;
        let mut recovered = 0usize;
        for record in records {
            let JournalRecord::Destination(record) = record else {
                continue;
            };
            match record.phase {
                DestinationPhase::Finalized => {
                    self.journal.remove_destination(&record.volume_id).await?;
                    info!(
                        volume_id = %record.volume_id,
                        "restart recovery: keeping verified finalized destination volume and clearing journal record"
                    );
                    recovered += 1;
                }
                DestinationPhase::Retained => {
                    info!(
                        volume_id = %record.volume_id,
                        error = %record.error_message,
                        "restart recovery: keeping intentionally retained partial destination volume and journal record for operator inspection"
                    );
                }
                DestinationPhase::Preparing | DestinationPhase::Receiving => {
                    if record.preexisting_artifact == Some(true) {
                        self.journal.remove_destination(&record.volume_id).await?;
                        info!(
                            volume_id = %record.volume_id,
                            "restart recovery: pre-existing artifact left untouched; clearing journal record"
                        );
                        recovered += 1;
                        continue;
                    }
                    if record.phase == DestinationPhase::Preparing
                        && record.preexisting_artifact.is_none()
                    {
                        return Err(ChvError::Precondition {
                            code: "DESTINATION_MIGRATION_INTENT_IN_DOUBT".to_string(),
                            reason: format!(
                                "stord restart found an interrupted destination migration \
                                 for volume '{}' on backend '{}' that cannot prove whether \
                                 the receiving artifact pre-existed (no artifact pre-stat). \
                                 Inspect volume '{}' and remove it if it is the partial \
                                 transfer, then delete the journal record under {}",
                                record.volume_id,
                                record.backend_class,
                                record.locator,
                                self.journal.dir().display()
                            ),
                        });
                    }
                    let locator = self.recovery_destination_locator(&record)?;
                    self.backend
                        .destroy(&record.volume_id, &locator)
                        .await
                        .map_err(|e| ChvError::Precondition {
                            code: "DESTINATION_MIGRATION_CLEANUP_REQUIRED".to_string(),
                            reason: format!(
                                "stord restart recovery could not destroy interrupted \
                                 destination volume '{}' ({} on backend '{}'): {e}. Remove \
                                 it manually and delete the journal record under {}",
                                record.volume_id,
                                record.locator,
                                record.backend_class,
                                self.journal.dir().display()
                            ),
                        })?;
                    self.journal.remove_destination(&record.volume_id).await?;
                    info!(
                        volume_id = %record.volume_id,
                        "restart recovery: destroyed interrupted destination volume and cleared journal record"
                    );
                    recovered += 1;
                }
            }
        }
        Ok(recovered)
    }

    /// Verify the control-plane authorization before any volume creation.
    ///
    /// Ordering is deliberate: signature/claims first, then admission
    /// reservation, then nonce consumption. A replay is rejected even while
    /// capacity is free; a reservation failure never reaches the backend and
    /// drops the slot immediately.
    fn authorize_and_reserve(
        &self,
        init: &chv_stord_api::chv_stord_api::InitMigration,
    ) -> Result<
        (
            crate::migration::auth::MigrationReservation,
            MigrationAuthorizationClaims,
        ),
        Status,
    > {
        let claims = self
            .authorization
            .authorize(&init.authorization, &init.volume_id, init.size_bytes)
            .map_err(migration_auth_status)?;

        let reservation = self.admission.reserve(init.size_bytes).map_err(|error| {
            warn!(
                volume_id = %init.volume_id,
                size_bytes = init.size_bytes,
                error = %error,
                "migration rejected by per-node admission limits"
            );
            Status::resource_exhausted(format!("migration admission rejected: {error}"))
        })?;

        self.replay
            .consume(
                &claims.nonce,
                claims.expires_at_unix_ms,
                chv_common::now_unix_ms(),
            )
            .map_err(|error| {
                warn!(
                    volume_id = %init.volume_id,
                    "migration authorization replay rejected"
                );
                migration_auth_status(error)
            })?;

        Ok((reservation, claims))
    }

    /// Defense in depth at the migration gRPC boundary.
    ///
    /// The local backend builds the receiving volume path as
    /// `runtime_dir/{volume_id}.img`, so a hostile peer could escape the
    /// runtime directory via `../` components in `volume_id`. The agent-side
    /// `is_safe_filesystem_id` check already blocks such ids before they reach stord,
    /// but a peer stord is its own trust boundary: reject unsafe ids here
    /// too, and additionally verify that the resolved receiving path stays
    /// inside `runtime_dir` (fail closed on any resolution error).
    fn validate_receiving_volume_id(&self, volume_id: &str) -> Result<(), ReceivingVolumeError> {
        if !chv_common::is_safe_filesystem_id(volume_id) {
            return Err(ReceivingVolumeError::UnsafeId(volume_id.to_string()));
        }
        // Validate the destination journal filename length BEFORE any
        // pre-stat/canonicalize filesystem side effects, so an oversize id is
        // a clean InvalidArgument rather than ENAMETOOLONG I/O later.
        self.journal
            .destination_path(volume_id)
            .map_err(|e| ReceivingVolumeError::JournalName(e.to_string()))?;
        if let Some(runtime_dir) = self.runtime_dir.as_deref() {
            let dest = runtime_dir.join(format!("{}.img", volume_id));
            let canonical = crate::handlers::canonicalize_or_ancestor(&dest)
                .map_err(|e| ReceivingVolumeError::Resolution(e.to_string()))?;
            let canonical_runtime = crate::handlers::canonicalize_or_ancestor(runtime_dir)
                .map_err(|e| ReceivingVolumeError::Resolution(e.to_string()))?;
            if !canonical.starts_with(&canonical_runtime) {
                return Err(ReceivingVolumeError::Escape(dest.display().to_string()));
            }
        }
        Ok(())
    }
}

/// Small error type for receiving-volume id validation, kept separate from
/// `tonic::Status` so the hot error path doesn't carry a 176-byte `Status`.
enum ReceivingVolumeError {
    UnsafeId(String),
    JournalName(String),
    Resolution(String),
    Escape(String),
}

impl From<ReceivingVolumeError> for Status {
    fn from(error: ReceivingVolumeError) -> Self {
        match error {
            ReceivingVolumeError::UnsafeId(id) => Status::invalid_argument(format!(
                "volume_id '{id}' is not a safe id (path separators or traversal rejected)"
            )),
            ReceivingVolumeError::JournalName(message) => Status::invalid_argument(format!(
                "volume_id cannot name a valid destination migration journal record: {message}"
            )),
            ReceivingVolumeError::Resolution(message) => Status::permission_denied(message),
            ReceivingVolumeError::Escape(path) => Status::invalid_argument(format!(
                "receiving volume path '{path}' escapes runtime_dir"
            )),
        }
    }
}

type ResponseStream = Pin<Box<dyn Stream<Item = Result<MigrationMessage, Status>> + Send>>;

/// Cheap clone so the migration service can be served simultaneously on the
/// Unix socket and on the mTLS TCP receiver listener (issue #390): all state
/// is shared (`Arc` backend) or immutable, and per-stream receiver state is
/// created fresh in `stream_blocks`.
impl<B: StorageBackend> Clone for StorageMigrationServiceImpl<B> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            runtime_dir: self.runtime_dir.clone(),
            authorization: self.authorization.clone(),
            admission: Arc::clone(&self.admission),
            replay: Arc::clone(&self.replay),
            journal: Arc::clone(&self.journal),
        }
    }
}

/// Map a rejected authorization to a closed gRPC status. No variant ever
/// permits the caller to proceed to volume creation.
fn migration_auth_status(error: MigrationAuthError) -> Status {
    match error {
        MigrationAuthError::Missing => {
            Status::unauthenticated("missing control-plane migration authorization token")
        }
        MigrationAuthError::NotConfigured => Status::failed_precondition(
            "this stord has no migration authorization verifier configured; \
             inbound migrations are rejected",
        ),
        MigrationAuthError::SecretTooShort => Status::failed_precondition(
            "migration signing secret is misconfigured (shorter than 32 bytes)",
        ),
        MigrationAuthError::WrongDestination
        | MigrationAuthError::WrongVolume
        | MigrationAuthError::WrongSize { .. } => {
            Status::permission_denied(format!("migration authorization rejected: {error}"))
        }
        MigrationAuthError::Malformed
        | MigrationAuthError::UnsupportedVersion
        | MigrationAuthError::BadSignature
        | MigrationAuthError::Expired
        | MigrationAuthError::NotYetValid
        | MigrationAuthError::InvalidLifetime
        | MigrationAuthError::Replay
        | MigrationAuthError::InvalidClaims(_) => {
            Status::permission_denied(format!("migration authorization rejected: {error}"))
        }
    }
}

#[tonic::async_trait]
impl<B: StorageBackend> StorageMigrationService for StorageMigrationServiceImpl<B> {
    type StreamBlocksStream = ResponseStream;

    async fn stream_blocks(
        &self,
        request: Request<Streaming<MigrationMessage>>,
    ) -> Result<Response<Self::StreamBlocksStream>, Status> {
        let mut inbound = request.into_inner();

        // Read the first message to determine role. Bound the wait: an
        // authenticated peer that opens the stream and then never sends
        // `InitMigration` must not pin this connection (and its per-connection
        // task) forever. Same idle budget as the post-handshake loop.
        let first_msg = match tokio::time::timeout(RECEIVER_IDLE_TIMEOUT, inbound.message()).await {
            Ok(result) => result?.ok_or_else(|| {
                Status::invalid_argument("stream closed without sending a message")
            })?,
            Err(_) => {
                warn!(
                    idle_timeout_secs = RECEIVER_IDLE_TIMEOUT.as_secs(),
                    "migration stream idle before InitMigration; closing connection"
                );
                return Err(Status::deadline_exceeded(format!(
                    "migration receiver idle for {}s before InitMigration; closing connection",
                    RECEIVER_IDLE_TIMEOUT.as_secs()
                )));
            }
        };

        let init = match first_msg.payload {
            Some(migration_message::Payload::Init(init)) => init,
            _ => {
                return Err(Status::invalid_argument(
                    "first message must be InitMigration",
                ));
            }
        };

        if init.size_bytes > MAX_MIGRATION_SIZE_BYTES {
            return Err(Status::invalid_argument(format!(
                "InitMigration size_bytes {} exceeds maximum allowed {} bytes",
                init.size_bytes, MAX_MIGRATION_SIZE_BYTES
            )));
        }

        // Defense in depth: never let a peer-supplied volume_id escape the
        // runtime directory when the backend constructs the receiving path.
        self.validate_receiving_volume_id(&init.volume_id)?;

        // Issue #663: a CA-certified peer is not automatically authorized
        // to create this volume. Verify the control-plane token and reserve
        // capacity BEFORE the backend can provision anything.
        let (reservation, claims) = self.authorize_and_reserve(&init)?;

        info!(
            volume_id = %init.volume_id,
            size_bytes = init.size_bytes,
            block_size = init.block_size,
            format = %init.format,
            "received authorized InitMigration, starting receiver"
        );

        // Issue #1057: record destination ownership before creating anything,
        // so a crash/restart cannot mistake a stord-owned partial volume for
        // a pre-existing one (or leave an orphaned receiving volume).
        let backend_class = self.backend.backend_id().to_string();
        let locator = self.destination_locator(&init.volume_id, &backend_class);
        let preexisting_artifact = if self.backend.supports_artifact_stat(&backend_class) {
            match self.backend.stat_artifact(&init.volume_id, &locator).await {
                Ok(stat) => {
                    if stat.exists || stat.part_in_flight {
                        return Err(Status::invalid_argument(format!(
                            "receiving volume already exists, refusing to truncate it: {}",
                            locator.locator
                        )));
                    }
                    Some(false)
                }
                Err(e) => {
                    return Err(Status::internal(format!(
                        "failed to inspect destination artifact before creating receiving volume: {e}"
                    )));
                }
            }
        } else {
            None
        };

        let mut record = DestinationRecord {
            schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
            generation: 1,
            volume_id: init.volume_id.clone(),
            peer: claims.source_node.clone(),
            size_bytes: init.size_bytes,
            format: init.format.clone(),
            phase: DestinationPhase::Preparing,
            handle: String::new(),
            backend_id: self.backend.backend_id().to_string(),
            backend_class: backend_class.clone(),
            locator: locator.locator.clone(),
            preexisting_artifact,
            error_message: String::new(),
            updated_at_unix_ms: chv_common::now_unix_ms(),
        };
        if let Err(e) = self.journal.create_destination_intent(&record).await {
            return Err(match e {
                ChvError::AlreadyExists { .. } => Status::failed_precondition(format!(
                    "destination already has an unresolved migration journal record for volume '{}'; \
                     inspect/recover it before retrying: {e}",
                    init.volume_id
                )),
                ChvError::InvalidArgument { .. } => Status::invalid_argument(format!(
                    "invalid destination migration journal volume id/name: {e}"
                )),
                other => Status::internal(format!(
                    "failed to persist destination migration intent: {other}"
                )),
            });
        }

        // Create the receiving volume
        let export = match self
            .backend
            .create_receiving_volume(&init.volume_id, init.size_bytes, &init.format)
            .await
        {
            Ok(export) => export,
            Err(e) => {
                error!(
                    volume_id = %init.volume_id,
                    error = %e,
                    "failed to create receiving volume"
                );
                let resolution = if preexisting_artifact == Some(false) {
                    // Backends clean up an artifact they created before
                    // returning from a failed create; verify absence by
                    // re-stat rather than blindly destroying a path that an
                    // external writer may have created in the meantime.
                    self.resolve_failed_destination_create(&record, &locator)
                        .await
                } else {
                    Ok(())
                };
                return Err(match resolution {
                    Ok(()) => Status::internal(format!("failed to create receiving volume: {e}")),
                    Err(ChvError::Precondition { reason, .. }) => Status::failed_precondition(
                        format!("failed to create receiving volume: {e}; {reason}"),
                    ),
                    Err(resolution_error) => Status::internal(format!(
                        "failed to create receiving volume: {e}; {resolution_error}"
                    )),
                });
            }
        };

        let dest_volume_id = init.volume_id.clone();
        let handle = export.attachment_handle.clone();

        record.phase = DestinationPhase::Receiving;
        record.handle = handle.clone();
        record.generation = record.generation.saturating_add(1);
        record.updated_at_unix_ms = chv_common::now_unix_ms();
        if let Err(e) = self.journal.persist_destination(&record).await {
            error!(
                volume_id = %dest_volume_id,
                error = %e,
                "failed to persist receiving destination state; aborting migration"
            );
            self.abort_created_destination_volume(&dest_volume_id, &handle, &locator)
                .await;
            return Err(Status::internal(format!(
                "failed to persist destination receiving state: {e}"
            )));
        }

        // Set up outgoing response channel
        let (tx, rx) = mpsc::channel::<MigrationMessage>(256);

        // Send MigrationReady
        let ready_msg = MigrationMessage {
            payload: Some(migration_message::Payload::Ready(MigrationReady {
                dest_volume_id: dest_volume_id.clone(),
            })),
        };
        if tx.send(ready_msg).await.is_err() {
            self.abort_created_destination_volume(&dest_volume_id, &handle, &locator)
                .await;
            return Err(Status::internal(
                "failed to send MigrationReady: channel closed",
            ));
        }

        // Spawn the receiver loop
        let backend = self.backend.clone();
        let volume_id = dest_volume_id.clone();
        let cleanup_service = self.clone();
        let receiver_record = record;
        let receiver_locator = locator;
        tokio::spawn(async move {
            // Held for the entire stream lifetime and released on every exit
            // path (success, failure, or peer closing the stream).
            let _reservation = reservation;
            let receiver =
                MigrationReceiver::new(backend, volume_id.clone(), handle, init.size_bytes)
                    .with_destination_journal(cleanup_service.journal.clone(), receiver_record);
            match receiver.run(inbound, tx).await {
                ReceiverOutcome::Verified => {
                    info!(
                        volume_id = %volume_id,
                        "migration receiver completed with verified destination"
                    );
                }
                ReceiverOutcome::Failed {
                    status,
                    cleanup_partial,
                    retention_failure,
                } => {
                    if let Some(ref retention_error) = retention_failure {
                        error!(
                            volume_id = %volume_id,
                            error = %status,
                            %retention_error,
                            cleanup_partial,
                            "SEVERE: migration receiver failed to record Retained journal state; retention is NOT claimed as persisted"
                        );
                    } else {
                        error!(
                            volume_id = %volume_id,
                            error = %status,
                            cleanup_partial,
                            "migration receiver failed"
                        );
                    }
                    if cleanup_partial {
                        cleanup_service
                            .destroy_owned_destination_volume(&volume_id, &receiver_locator)
                            .await;
                    }
                }
            }
        });

        // Return the response stream
        let output_stream = ReceiverStream::new(rx);
        let mapped_stream: ResponseStream =
            Box::pin(tokio_stream::StreamExt::map(output_stream, Ok));

        Ok(Response::new(mapped_stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_stord_backends::LocalFileBackend;

    fn make_service(
        runtime_dir: std::path::PathBuf,
    ) -> StorageMigrationServiceImpl<LocalFileBackend> {
        StorageMigrationServiceImpl::new(
            Arc::new(LocalFileBackend::new(runtime_dir.clone())),
            runtime_dir,
            MigrationReceiverAuthorization::DenyAll,
            MigrationLimits::default(),
        )
    }

    #[test]
    fn receiving_volume_id_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path().to_path_buf());
        assert!(svc.validate_receiving_volume_id("../escape").is_err());
        assert!(svc
            .validate_receiving_volume_id("../../etc/passwd")
            .is_err());
        assert!(svc.validate_receiving_volume_id("a/b").is_err());
        assert!(svc.validate_receiving_volume_id("a\\b").is_err());
        assert!(svc.validate_receiving_volume_id("a..b").is_err());
        assert!(svc.validate_receiving_volume_id("").is_err());
    }

    #[test]
    fn receiving_volume_id_accepts_safe_ids() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path().to_path_buf());
        assert!(svc.validate_receiving_volume_id("vol-1").is_ok());
        assert!(svc.validate_receiving_volume_id("vm_2.disk").is_ok());
    }

    #[test]
    fn receiving_volume_id_boundary_uses_destination_journal_filename() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path().to_path_buf());
        let max_len = 255 - "destination-".len() - ".json".len();
        assert_eq!(max_len, 238);
        let at_limit = "a".repeat(max_len);
        assert!(
            svc.validate_receiving_volume_id(&at_limit).is_ok(),
            "id at the record filename limit must be accepted"
        );
        let over_limit = "a".repeat(max_len + 1);
        let err = svc
            .validate_receiving_volume_id(&over_limit)
            .expect_err("over-limit destination journal filename must fail validation");
        let status: Status = err.into();
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
        assert!(
            status.message().contains("filename limit"),
            "validation error must explain the filename bound: {status}"
        );
        assert!(
            !dir.path().join("migrations").exists(),
            "validation must happen before any journal directory/filesystem side effect"
        );
    }

    #[test]
    fn receiving_volume_id_fails_closed_on_unresolvable_runtime_dir() {
        // A symlink loop under runtime_dir cannot be canonicalized; the
        // containment check must fail closed instead of skipping.
        let dir = tempfile::tempdir().unwrap();
        let loop_path = dir.path().join("loop");
        std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
        let svc = make_service(loop_path);
        assert!(svc.validate_receiving_volume_id("vol-1").is_err());
    }

    fn preparing_record(volume_id: &str) -> DestinationRecord {
        DestinationRecord {
            schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
            generation: 1,
            volume_id: volume_id.to_string(),
            peer: "source-node".to_string(),
            size_bytes: 1024,
            format: "raw".to_string(),
            phase: DestinationPhase::Preparing,
            handle: String::new(),
            backend_id: "local".to_string(),
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            preexisting_artifact: Some(false),
            error_message: String::new(),
            updated_at_unix_ms: 1,
        }
    }

    fn local_locator(volume_id: &str) -> BackendLocator {
        BackendLocator {
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            options: Default::default(),
        }
    }

    #[tokio::test]
    async fn ambiguous_downgrade_persist_failure_removes_stale_destructive_record() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path().to_path_buf());
        let journal = svc.journal.clone();
        let volume_id = "vol-ambig-persist-fail";
        let external_path = dir.path().join(format!("{volume_id}.img"));
        std::fs::write(&external_path, b"external artifact must survive").unwrap();
        let record = preparing_record(volume_id);
        journal.persist_destination(&record).await.unwrap();
        journal.set_test_fail_destination_persist(true);

        let err = svc
            .resolve_failed_destination_create(&record, &local_locator(volume_id))
            .await
            .expect_err("failed ambiguous downgrade must surface a severe error");
        assert!(err.to_string().contains("SEVERE"), "{err}");
        assert!(
            journal.load_all().await.unwrap().is_empty(),
            "stale Preparing(Some(false)) record must be removed before restart recovery"
        );
        assert_eq!(
            std::fs::read(&external_path).unwrap(),
            b"external artifact must survive"
        );

        // Restart recovery must not delete the external artifact because the
        // destructive stale record was neutralized.
        let restarted = make_service(dir.path().to_path_buf());
        assert_eq!(restarted.recover_destinations().await.unwrap(), 0);
        assert_eq!(
            std::fs::read(&external_path).unwrap(),
            b"external artifact must survive"
        );
    }

    #[tokio::test]
    async fn ambiguous_downgrade_persist_and_remove_failure_quarantines_record() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path().to_path_buf());
        let journal = svc.journal.clone();
        let volume_id = "vol-ambig-remove-fail";
        let external_path = dir.path().join(format!("{volume_id}.img"));
        std::fs::write(&external_path, b"external artifact must survive").unwrap();
        let record = preparing_record(volume_id);
        journal.persist_destination(&record).await.unwrap();
        journal.set_test_fail_destination_persist(true);
        journal.set_test_fail_destination_remove(true);

        let err = svc
            .resolve_failed_destination_create(&record, &local_locator(volume_id))
            .await
            .expect_err("failed ambiguous downgrade must surface a severe error");
        assert!(
            err.to_string().contains("quarantined it to"),
            "quarantine fallback must be explained: {err}"
        );
        assert!(
            journal.load_all().await.unwrap().is_empty(),
            "quarantined non-json file must not participate in recovery"
        );
        let restarted = make_service(dir.path().to_path_buf());
        assert_eq!(restarted.recover_destinations().await.unwrap(), 0);
        assert_eq!(
            std::fs::read(&external_path).unwrap(),
            b"external artifact must survive"
        );
    }

    #[tokio::test]
    async fn ambiguous_downgrade_neutralization_failure_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let svc = make_service(dir.path().to_path_buf());
        let journal = svc.journal.clone();
        let volume_id = "vol-ambig-all-fail";
        let external_path = dir.path().join(format!("{volume_id}.img"));
        std::fs::write(&external_path, b"preserve me manually").unwrap();
        let record = preparing_record(volume_id);
        journal.persist_destination(&record).await.unwrap();
        journal.set_test_fail_destination_persist(true);
        journal.set_test_fail_destination_remove(true);
        journal.set_test_fail_destination_quarantine(true);

        let err = svc
            .resolve_failed_destination_create(&record, &local_locator(volume_id))
            .await
            .expect_err("unneutralizable stale record must fail closed loudly");
        assert!(
            matches!(
                &err,
                ChvError::Precondition { code, .. }
                    if code == "DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE"
            ),
            "expected fail-closed precondition, got {err:?}"
        );
        assert!(err.to_string().contains("SEVERE"), "{err}");
        assert!(
            err.to_string().contains("before restarting stord"),
            "operator action must be named: {err}"
        );
        assert_eq!(
            std::fs::read(&external_path).unwrap(),
            b"preserve me manually"
        );
    }
}

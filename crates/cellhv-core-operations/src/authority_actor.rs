//! Serialized async access to the single Core operation service.
//!
//! Sending a request transfers it to the authority queue. If its caller is
//! then cancelled, the actor may still durably accept the request; callers
//! must resolve ambiguity by replaying the same idempotency key. This actor is
//! deliberately transport-neutral and has no VMM or provider execution hooks.

use crate::{
    AcceptedOperation, AttemptToken, CancelMigrationAcceptance, ClaimResult, CompletionResult,
    HostRecord, HugePageMaterializationEvidence, LatestCreateState, MigrationCancellation,
    MigrationCancellationOutcome, MigrationDestinationStaging, MigrationInspection, MigrationPhase,
    MigrationRecord, MigrationRestartClass, MigrationStartFence, MigrationStatus,
    OperationJournalEntry, OperationService, OperationServiceError, RequeueCreateSubmission,
    RestartOperation, SubmitMutation, TerminalOutcome,
};
use async_channel::Sender;
use cellhv_core_types::{
    MigrationId, MigrationRole, OperationEvent, OperationId, OperationKind, VmDefinition, VmId,
};
use std::sync::OnceLock;
use std::thread;
use thiserror::Error;
use tokio::sync::oneshot;
use tokio::task::JoinError;

#[derive(Debug, Error)]
pub enum AuthorityActorError {
    #[error("authority queue capacity must be greater than zero")]
    InvalidCapacity,
    #[error("Core authority is unavailable")]
    Unavailable,
    #[error(transparent)]
    Service(#[from] OperationServiceError),
    #[error("Core authority task failed: {0}")]
    Join(#[from] JoinError),
    #[error("cannot start Core authority thread: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("Core authority thread panicked")]
    ThreadPanicked,
}

pub type Result<T> = std::result::Result<T, AuthorityActorError>;

type Reply<T> = oneshot::Sender<std::result::Result<T, OperationServiceError>>;

enum Request {
    Submit(Box<SubmitMutation>, Reply<AcceptedOperation>),
    SubmitCancelMigration(Box<SubmitMutation>, Reply<CancelMigrationAcceptance>),
    RequeueFailedCreate(Box<RequeueCreateSubmission>, Reply<AcceptedOperation>),
    Operation(OperationId, Reply<OperationJournalEntry>),
    Vm(VmId, Reply<VmDefinition>),
    ObserveVmCoreState(VmId, Reply<cellhv_core_store::VmCoreStateObservation>),
    ObserveVmCoreStateForMigration(
        VmId,
        cellhv_core_types::MigrationId,
        OperationId,
        cellhv_core_types::MigrationRole,
        Reply<cellhv_core_store::VmCoreStateObservation>,
    ),
    Vms(Reply<Vec<VmDefinition>>),
    ProjectionGenerations(Reply<std::collections::BTreeMap<String, u64>>),
    Operations(Reply<Vec<OperationJournalEntry>>),
    EventsAfter(u64, u32, Reply<Vec<OperationEvent>>),
    AppendOperationEvent(
        OperationId,
        String,
        String,
        serde_json::Value,
        Reply<OperationEvent>,
    ),
    ListOperationEvents(OperationId, Reply<Vec<OperationEvent>>),
    Host(Reply<HostRecord>),
    LatestCreateState(VmId, Reply<Option<LatestCreateState>>),
    LatestCreateStates(Reply<Vec<(VmId, Option<LatestCreateState>)>>),
    RestartOperations(Reply<Vec<RestartOperation>>),
    PersistObservedVmState(VmId, cellhv_core_types::ObservedPowerState, Reply<()>),
    RevalidateHugePageMaterialization(
        VmId,
        OperationKind,
        HugePageMaterializationEvidence,
        Reply<()>,
    ),
    ClaimAttempt(OperationId, AttemptToken, Reply<ClaimResult>),
    Finish(
        OperationId,
        AttemptToken,
        Box<TerminalOutcome>,
        Reply<CompletionResult>,
    ),
    ResolveInspectRequired(OperationId, bool, String, Reply<CompletionResult>),
    ClassifyRestartInterrupted(Reply<Vec<OperationId>>),
    MarkOperationAbandoned(OperationId, String, Reply<bool>),
    MigrationRecordByOperation(OperationId, Reply<Option<MigrationRecord>>),
    MigrationRecord(MigrationId, MigrationRole, Reply<Option<MigrationRecord>>),
    MigrationStatus(MigrationId, MigrationRole, Reply<Option<MigrationStatus>>),
    MigrationRecords(Reply<Vec<MigrationRecord>>),
    MigrationRestartClassification(
        MigrationId,
        MigrationRole,
        Reply<Option<MigrationRestartClass>>,
    ),
    InspectMigration(
        MigrationId,
        MigrationRole,
        Reply<Option<MigrationInspection>>,
    ),
    ActiveMigrationForVm(VmId, Reply<Option<MigrationRecord>>),
    SourceMigrationIntentForVm(VmId, Reply<Option<MigrationRecord>>),
    UnresolvedSourceMigrationIntent(VmId, Reply<bool>),
    PreparedDestinationMigrationForVm(VmId, Reply<Option<MigrationRecord>>),
    MigrationDestinationStaging(
        MigrationId,
        VmId,
        Reply<Option<MigrationDestinationStaging>>,
    ),
    MigrationStartFence(VmId, Reply<Option<MigrationStartFence>>),
    MigrationCancellationsForTarget(OperationId, Reply<Vec<MigrationCancellation>>),
    MigrationCancellation(OperationId, Reply<Option<MigrationCancellation>>),
    PendingMigrationCancellation(OperationId, Reply<Option<MigrationCancellation>>),
    ConsumeMigrationCancellation(
        OperationId,
        OperationId,
        MigrationCancellationOutcome,
        Reply<MigrationCancellation>,
    ),
    RecordMigrationSourceIntent(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationSendInvoked(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationSourceResumed(MigrationId, OperationId, Reply<MigrationRecord>),
    RecordMigrationTimeoutCanceled(MigrationId, OperationId, Reply<MigrationRecord>),
    RecordMigrationTlsHandshakeFailed(MigrationId, OperationId, Reply<MigrationRecord>),
    ClearMigrationSourceIntentPreSend(MigrationId, OperationId, String, Reply<MigrationRecord>),
    RecordMigrationStandbyPreparing(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationReceiverReady(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationReceiveStarted(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationReceiveCompleted(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationCutoverObserved(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationActivationObserved(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationActivated(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationSourceCompleted(
        MigrationId,
        OperationId,
        Option<AttemptToken>,
        Reply<MigrationRecord>,
    ),
    RecordMigrationRefused(
        MigrationId,
        MigrationRole,
        OperationId,
        String,
        String,
        Reply<MigrationRecord>,
    ),
    RecordMigrationRolledBack(
        MigrationId,
        MigrationRole,
        OperationId,
        String,
        Reply<MigrationRecord>,
    ),
    RecordMigrationCleanupPending(
        MigrationId,
        MigrationRole,
        OperationId,
        String,
        String,
        Reply<MigrationRecord>,
    ),
    CleanupMigrationDestinationStaging(MigrationId, OperationId, Reply<MigrationRecord>),
    RecordMigrationNeedsAttention(
        MigrationId,
        MigrationRole,
        OperationId,
        Option<String>,
        String,
        Reply<MigrationRecord>,
    ),
    ResolveMigrationNeedsAttention(
        MigrationId,
        MigrationRole,
        OperationId,
        bool,
        String,
        Reply<MigrationRecord>,
    ),
    ResolveMigrationNeedsAttentionForwardComplete(
        MigrationId,
        MigrationRole,
        OperationId,
        String,
        Reply<MigrationRecord>,
    ),
    FinalizeMigrationNeedsAttentionPreSend(
        MigrationId,
        MigrationRole,
        OperationId,
        MigrationPhase,
        String,
        Reply<MigrationRecord>,
    ),
    Shutdown(oneshot::Sender<()>),
    #[cfg(test)]
    Gate(oneshot::Sender<()>, std::sync::mpsc::Receiver<()>),
}

/// Cloneable, backpressured entry point shared by future compatibility and
/// native transports. No production transport constructs this handle yet.
#[derive(Clone)]
pub struct AuthorityHandle {
    sender: Sender<Request>,
}

impl AuthorityHandle {
    /// Creates a handle that is never connected to an authority actor.
    ///
    /// Test-only support: the receiver end is dropped immediately, so every
    /// `submit`/`operation`/`vm`/`vms` call on the returned handle fails
    /// without blocking. This lets dependent crates unit-test routing branches
    /// that only inspect `core_authority.is_some()` — e.g. the core-managed
    /// fail-closed RPC gates — without spinning up the authority runtime.
    #[doc(hidden)]
    pub fn disconnected() -> Self {
        let (sender, _receiver) = async_channel::unbounded();
        Self { sender }
    }

    pub async fn submit(&self, submission: SubmitMutation) -> Result<AcceptedOperation> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::Submit(Box::new(submission), reply),
            receive,
        )
        .await
    }

    /// Submit a Core migration cancellation control, preserving the truthful
    /// no-side-effect `NotTracked` outcome for an absent destination.
    pub async fn submit_cancel_migration(
        &self,
        submission: SubmitMutation,
    ) -> Result<CancelMigrationAcceptance> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::SubmitCancelMigration(Box::new(submission), reply),
            receive,
        )
        .await
    }

    /// #368 C1: re-drive the create of a VM whose latest journaled create
    /// terminally failed (see [`crate::RequeueCreateSubmission`]). Refusal
    /// (tombstoned VM, superseded spec, incomplete create, non-failed
    /// latest create) surfaces as
    /// [`AuthorityActorError::Service`] with the store's error class.
    pub async fn requeue_failed_create(
        &self,
        submission: RequeueCreateSubmission,
    ) -> Result<AcceptedOperation> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::RequeueFailedCreate(Box::new(submission), reply),
            receive,
        )
        .await
    }

    /// Latest CreateVm operation state for one VM (journal-derived; `None`
    /// when the VM has no journaled create). Read-only.
    pub async fn latest_create_state(&self, vm_id: VmId) -> Result<Option<LatestCreateState>> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::LatestCreateState(vm_id, reply),
            receive,
        )
        .await
    }

    /// Latest CreateVm operation state for every live VM, ordered by vm id.
    /// One queue round trip: the P1 telemetry loop calls this each report
    /// cycle.
    pub async fn latest_create_states(&self) -> Result<Vec<(VmId, Option<LatestCreateState>)>> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::LatestCreateStates(reply), receive).await
    }

    pub async fn operation(&self, id: OperationId) -> Result<OperationJournalEntry> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::Operation(id, reply), receive).await
    }

    pub async fn vm(&self, id: VmId) -> Result<VmDefinition> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::Vm(id, reply), receive).await
    }

    /// Read-only Core VM state observation for CP migration preflight.
    pub async fn observe_vm_core_state(
        &self,
        vm_id: VmId,
    ) -> Result<cellhv_core_store::VmCoreStateObservation> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::ObserveVmCoreState(vm_id, reply),
            receive,
        )
        .await
    }

    /// Read-only Core VM state observation scoped to one exact migration
    /// destination operation for clean staging tombstone provenance.
    pub async fn observe_vm_core_state_for_migration(
        &self,
        vm_id: VmId,
        migration_id: cellhv_core_types::MigrationId,
        operation_id: OperationId,
        role: cellhv_core_types::MigrationRole,
    ) -> Result<cellhv_core_store::VmCoreStateObservation> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::ObserveVmCoreStateForMigration(vm_id, migration_id, operation_id, role, reply),
            receive,
        )
        .await
    }

    pub async fn vms(&self) -> Result<Vec<VmDefinition>> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::Vms(reply), receive).await
    }

    pub async fn projection_generations(&self) -> Result<std::collections::BTreeMap<String, u64>> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::ProjectionGenerations(reply), receive).await
    }

    pub async fn operations(&self) -> Result<Vec<OperationJournalEntry>> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::Operations(reply), receive).await
    }

    pub async fn events_after(&self, sequence: u64, limit: u32) -> Result<Vec<OperationEvent>> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::EventsAfter(sequence, limit, reply),
            receive,
        )
        .await
    }

    /// Durably append one operation-scoped event using the existing `events`
    /// table. The operation must already exist; replaying the same event id
    /// and payload is idempotent and conflicting reuse fails closed.
    pub async fn append_operation_event(
        &self,
        operation_id: OperationId,
        event_id: String,
        kind: String,
        payload: serde_json::Value,
    ) -> Result<OperationEvent> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::AppendOperationEvent(operation_id, event_id, kind, payload, reply),
            receive,
        )
        .await
    }

    /// List durable events for one operation in sequence order.
    pub async fn list_operation_events(
        &self,
        operation_id: OperationId,
    ) -> Result<Vec<OperationEvent>> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::ListOperationEvents(operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn persist_observed_vm_state(
        &self,
        vm_id: VmId,
        observed: cellhv_core_types::ObservedPowerState,
    ) -> Result<()> {
        let (reply, receive) = oneshot::channel();
        self.sender
            .send(Request::PersistObservedVmState(vm_id, observed, reply))
            .await
            .map_err(|_| AuthorityActorError::Unavailable)?;
        receive
            .await
            .map_err(|_| AuthorityActorError::Unavailable)?
            .map_err(AuthorityActorError::Service)
    }

    /// #1256 slice 2: revalidate hugepage admission at VMM materialization.
    /// The runtime holds its node-local materialization lock around this
    /// authority call and the subsequent adapter materialization call.
    pub async fn revalidate_hugepage_materialization(
        &self,
        vm_id: VmId,
        operation_kind: OperationKind,
        evidence: HugePageMaterializationEvidence,
    ) -> Result<()> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::RevalidateHugePageMaterialization(vm_id, operation_kind, evidence, reply),
            receive,
        )
        .await
    }

    pub async fn host(&self) -> Result<HostRecord> {
        let (reply, receive) = oneshot::channel();
        Self::send(&self.sender, Request::Host(reply), receive).await
    }

    async fn send<T>(
        sender: &Sender<Request>,
        request: Request,
        receive: oneshot::Receiver<crate::Result<T>>,
    ) -> Result<T> {
        sender
            .send(request)
            .await
            .map_err(|_| AuthorityActorError::Unavailable)?;
        receive
            .await
            .map_err(|_| AuthorityActorError::Unavailable)?
            .map_err(AuthorityActorError::Service)
    }

    /// Resolves one restart-interrupted (`InspectRequired`) operation after
    /// operator inspection. Destructive-recovery capability: the store fails
    /// closed without the restart-interruption marker; composition decides
    /// who may invoke it.
    pub async fn resolve_inspect_required(
        &self,
        id: OperationId,
        succeeded: bool,
        note: String,
    ) -> Result<CompletionResult> {
        let (reply, receive) = oneshot::channel();
        Self::send(
            &self.sender,
            Request::ResolveInspectRequired(id, succeeded, note, reply),
            receive,
        )
        .await
    }

    /// Queue-ordered shutdown. Requests already popped and processed finish;
    /// requests still queued behind this message are rejected with
    /// `Unavailable` (their callers resolve ambiguity by replaying the same
    /// idempotency key); later sends fail once the actor processes it.
    pub async fn shutdown(&self) -> Result<()> {
        let (reply, receive) = oneshot::channel();
        self.sender
            .send(Request::Shutdown(reply))
            .await
            .map_err(|_| AuthorityActorError::Unavailable)?;
        receive.await.map_err(|_| AuthorityActorError::Unavailable)
    }

    pub fn execution_handle(&self) -> ExecutionHandle {
        ExecutionHandle {
            sender: self.sender.clone(),
        }
    }
}

/// Capability reserved for a journal executor. Protocol transports receive
/// only [`AuthorityHandle`] and therefore cannot claim or finish execution.
#[derive(Clone)]
pub struct ExecutionHandle {
    sender: Sender<Request>,
}

impl ExecutionHandle {
    /// Reads one operation's journal entry. Read-only: used by the executor
    /// to release failure quarantines once the ambiguous operation reached
    /// a terminal status (`scan_ready`'s per-scan reconcile).
    pub async fn operation(&self, id: OperationId) -> Result<OperationJournalEntry> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(&self.sender, Request::Operation(id, reply), receive).await
    }

    /// Lists one operation's durable events. Read-only execution capability
    /// helper: the executor uses the operation's prior live-compute history to
    /// keep a retry with durable partial progress non-terminal when the live
    /// gate/support or a deterministic preflight currently refuses it.
    pub async fn list_operation_events(&self, id: OperationId) -> Result<Vec<OperationEvent>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ListOperationEvents(id, reply),
            receive,
        )
        .await
    }

    pub async fn claim_attempt(
        &self,
        id: OperationId,
        attempt_token: AttemptToken,
    ) -> Result<ClaimResult> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ClaimAttempt(id, attempt_token, reply),
            receive,
        )
        .await
    }

    pub async fn finish(
        &self,
        id: OperationId,
        attempt_token: AttemptToken,
        outcome: TerminalOutcome,
    ) -> Result<CompletionResult> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::Finish(id, attempt_token, Box::new(outcome), reply),
            receive,
        )
        .await
    }

    /// Returns active attempt tokens only to the recovery/executor capability.
    pub async fn restart_operations(&self) -> Result<Vec<RestartOperation>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(&self.sender, Request::RestartOperations(reply), receive).await
    }

    /// Durably marks all `running` operations as restart-interrupted — the
    /// marker that distinguishes a stuck operation from one in flight in this
    /// process.
    ///
    /// Executor-domain recovery capability: composition must call this
    /// exactly once, after the actor starts and **before the executor starts
    /// claiming**. Afterwards, `running` without a marker means in flight in
    /// this process; calling this later would misclassify live operations as
    /// stuck.
    pub async fn classify_restart_interrupted(&self) -> Result<Vec<OperationId>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ClassifyRestartInterrupted(reply),
            receive,
        )
        .await
    }

    /// Durably marks one operation abandoned by this process's executor
    /// (claimed, execution failed ambiguously, deliberately left `running`),
    /// making it `InspectRequired` immediately. No-op when the operation is
    /// no longer `running`.
    pub async fn mark_operation_abandoned(&self, id: OperationId, code: String) -> Result<bool> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MarkOperationAbandoned(id, code, reply),
            receive,
        )
        .await
    }
}

impl AuthorityHandle {
    pub async fn migration_record_by_operation(
        &self,
        operation_id: OperationId,
    ) -> Result<Option<MigrationRecord>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationRecordByOperation(operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn migration_record(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationRecord>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationRecord(migration_id, role, reply),
            receive,
        )
        .await
    }

    pub async fn migration_status(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationStatus>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationStatus(migration_id, role, reply),
            receive,
        )
        .await
    }

    pub async fn migration_records(&self) -> Result<Vec<MigrationRecord>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(&self.sender, Request::MigrationRecords(reply), receive).await
    }

    pub async fn migration_restart_classification(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationRestartClass>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationRestartClassification(migration_id, role, reply),
            receive,
        )
        .await
    }

    pub async fn inspect_migration(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
    ) -> Result<Option<MigrationInspection>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::InspectMigration(migration_id, role, reply),
            receive,
        )
        .await
    }

    pub async fn active_migration_for_vm(&self, vm_id: VmId) -> Result<Option<MigrationRecord>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ActiveMigrationForVm(vm_id, reply),
            receive,
        )
        .await
    }

    pub async fn source_migration_intent_for_vm(
        &self,
        vm_id: VmId,
    ) -> Result<Option<MigrationRecord>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::SourceMigrationIntentForVm(vm_id, reply),
            receive,
        )
        .await
    }

    pub async fn unresolved_source_migration_intent(&self, vm_id: VmId) -> Result<bool> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::UnresolvedSourceMigrationIntent(vm_id, reply),
            receive,
        )
        .await
    }

    pub async fn prepared_destination_migration_for_vm(
        &self,
        vm_id: VmId,
    ) -> Result<Option<MigrationRecord>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::PreparedDestinationMigrationForVm(vm_id, reply),
            receive,
        )
        .await
    }

    pub async fn migration_start_fence(&self, vm_id: VmId) -> Result<Option<MigrationStartFence>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationStartFence(vm_id, reply),
            receive,
        )
        .await
    }

    pub async fn migration_cancellations_for_target(
        &self,
        target_operation_id: OperationId,
    ) -> Result<Vec<MigrationCancellation>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationCancellationsForTarget(target_operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn migration_cancellation(
        &self,
        operation_id: OperationId,
    ) -> Result<Option<MigrationCancellation>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationCancellation(operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn pending_migration_cancellation(
        &self,
        target_operation_id: OperationId,
    ) -> Result<Option<MigrationCancellation>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::PendingMigrationCancellation(target_operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn consume_migration_cancellation(
        &self,
        operation_id: OperationId,
        target_operation_id: OperationId,
        outcome: MigrationCancellationOutcome,
    ) -> Result<MigrationCancellation> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ConsumeMigrationCancellation(
                operation_id,
                target_operation_id,
                outcome,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_source_intent(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationSourceIntent(migration_id, operation_id, attempt_token, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_send_invoked(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationSendInvoked(migration_id, operation_id, attempt_token, reply),
            receive,
        )
        .await
    }

    /// Records the typed `MigrationSourceResumed` proof that CH resumed the
    /// source after a failed send. This is the only post-send transition that
    /// clears the source intent; evidence of the send marker is retained.
    pub async fn record_migration_source_resumed(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationSourceResumed(migration_id, operation_id, reply),
            receive,
        )
        .await
    }

    /// Records the typed `MIGRATION_TIMEOUT_CANCELED` proof that CH canceled
    /// the timed-out transfer under `Cancel` and left the source running.
    pub async fn record_migration_timeout_canceled(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationTimeoutCanceled(migration_id, operation_id, reply),
            receive,
        )
        .await
    }

    /// Records the typed `MIGRATION_TLS_HANDSHAKE_FAILED` proof that a source
    /// handshake failed before cutover with observed source-running proof.
    pub async fn record_migration_tls_handshake_failed(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationTlsHandshakeFailed(migration_id, operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn clear_migration_source_intent_pre_send(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        reason: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ClearMigrationSourceIntentPreSend(migration_id, operation_id, reason, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_standby_preparing(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationStandbyPreparing(
                migration_id,
                operation_id,
                attempt_token,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_receiver_ready(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationReceiverReady(migration_id, operation_id, attempt_token, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_receive_started(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationReceiveStarted(
                migration_id,
                operation_id,
                attempt_token,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_receive_completed(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationReceiveCompleted(
                migration_id,
                operation_id,
                attempt_token,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_cutover_observed(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationCutoverObserved(
                migration_id,
                operation_id,
                attempt_token,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_activation_observed(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationActivationObserved(
                migration_id,
                operation_id,
                attempt_token,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_activated(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationActivated(migration_id, operation_id, attempt_token, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_source_completed(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
        attempt_token: Option<AttemptToken>,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationSourceCompleted(
                migration_id,
                operation_id,
                attempt_token,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn record_migration_refused(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        code: String,
        reason: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationRefused(migration_id, role, operation_id, code, reason, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_rolled_back(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        reason: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationRolledBack(migration_id, role, operation_id, reason, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_cleanup_pending(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        code: String,
        reason: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationCleanupPending(
                migration_id,
                role,
                operation_id,
                code,
                reason,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn migration_destination_staging(
        &self,
        migration_id: MigrationId,
        vm_id: VmId,
    ) -> Result<Option<MigrationDestinationStaging>> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::MigrationDestinationStaging(migration_id, vm_id, reply),
            receive,
        )
        .await
    }

    pub async fn cleanup_migration_destination_staging(
        &self,
        migration_id: MigrationId,
        operation_id: OperationId,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::CleanupMigrationDestinationStaging(migration_id, operation_id, reply),
            receive,
        )
        .await
    }

    pub async fn record_migration_needs_attention(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        code: Option<String>,
        reason: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::RecordMigrationNeedsAttention(
                migration_id,
                role,
                operation_id,
                code,
                reason,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn resolve_migration_needs_attention(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        completed: bool,
        note: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ResolveMigrationNeedsAttention(
                migration_id,
                role,
                operation_id,
                completed,
                note,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn resolve_migration_needs_attention_forward_complete(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        note: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::ResolveMigrationNeedsAttentionForwardComplete(
                migration_id,
                role,
                operation_id,
                note,
                reply,
            ),
            receive,
        )
        .await
    }

    pub async fn finalize_migration_needs_attention_pre_send(
        &self,
        migration_id: MigrationId,
        role: MigrationRole,
        operation_id: OperationId,
        terminal_phase: MigrationPhase,
        note: String,
    ) -> Result<MigrationRecord> {
        let (reply, receive) = oneshot::channel();
        AuthorityHandle::send(
            &self.sender,
            Request::FinalizeMigrationNeedsAttentionPreSend(
                migration_id,
                role,
                operation_id,
                terminal_phase,
                note,
                reply,
            ),
            receive,
        )
        .await
    }
}

pub struct AuthorityActor;

impl AuthorityActor {
    /// Starts an unwired serialization boundary around one existing service.
    /// Database creation, startup cutover, and process-wide lease ownership
    /// remain the responsibility of later `chv-agent` startup wiring.
    pub fn spawn(
        service: OperationService,
        queue_capacity: usize,
    ) -> Result<(AuthorityHandle, AuthorityActorJoin)> {
        let (authority, _execution, join) = Self::spawn_with_execution(service, queue_capacity)?;
        Ok((authority, join))
    }

    /// Starts one actor and returns a separately typed execution capability.
    /// Runtime composition must keep this handle away from protocol adapters.
    pub fn spawn_with_execution(
        service: OperationService,
        queue_capacity: usize,
    ) -> Result<(AuthorityHandle, ExecutionHandle, AuthorityActorJoin)> {
        if queue_capacity == 0 {
            return Err(AuthorityActorError::InvalidCapacity);
        }
        let (sender, receiver) = async_channel::bounded(queue_capacity);
        let task = thread::Builder::new()
            .name("cellhv-core-authority".to_owned())
            .spawn(move || {
                let mut service = service;
                while let Ok(request) = receiver.recv_blocking() {
                    match request {
                        Request::Submit(value, reply) => {
                            let _ = reply.send(service.submit(*value));
                        }
                        Request::SubmitCancelMigration(value, reply) => {
                            let _ = reply.send(service.submit_cancel_migration(*value));
                        }
                        Request::RequeueFailedCreate(value, reply) => {
                            let _ = reply.send(service.requeue_failed_create(*value));
                        }
                        Request::Operation(id, reply) => {
                            let _ = reply.send(service.operation(&id));
                        }
                        Request::Vm(id, reply) => {
                            let _ = reply.send(service.vm(&id));
                        }
                        Request::ObserveVmCoreState(vm_id, reply) => {
                            let _ = reply.send(service.observe_vm_core_state(&vm_id));
                        }
                        Request::ObserveVmCoreStateForMigration(
                            vm_id,
                            migration_id,
                            operation_id,
                            role,
                            reply,
                        ) => {
                            let _ = reply.send(service.observe_vm_core_state_for_migration(
                                &vm_id,
                                &migration_id,
                                &operation_id,
                                role,
                            ));
                        }
                        Request::Vms(reply) => {
                            let _ = reply.send(service.vms());
                        }
                        Request::ProjectionGenerations(reply) => {
                            let _ = reply.send(service.projection_generations());
                        }
                        Request::Operations(reply) => {
                            let _ = reply.send(service.operations());
                        }
                        Request::EventsAfter(sequence, limit, reply) => {
                            let _ = reply.send(service.events_after(sequence, limit));
                        }
                        Request::AppendOperationEvent(
                            operation_id,
                            event_id,
                            kind,
                            payload,
                            reply,
                        ) => {
                            let _ = reply.send(service.append_operation_event(
                                &operation_id,
                                &event_id,
                                &kind,
                                payload,
                            ));
                        }
                        Request::ListOperationEvents(operation_id, reply) => {
                            let _ = reply.send(service.list_operation_events(&operation_id));
                        }
                        Request::Host(reply) => {
                            let _ = reply.send(service.host());
                        }
                        Request::LatestCreateState(vm_id, reply) => {
                            let _ = reply.send(service.latest_create_state(&vm_id));
                        }
                        Request::LatestCreateStates(reply) => {
                            let _ = reply.send(service.latest_create_states());
                        }
                        Request::PersistObservedVmState(vm_id, observed, reply) => {
                            let _ = reply.send(service.persist_observed_vm_state(&vm_id, observed));
                        }
                        Request::RevalidateHugePageMaterialization(
                            vm_id,
                            kind,
                            evidence,
                            reply,
                        ) => {
                            let _ = reply.send(
                                service.revalidate_hugepage_materialization(&vm_id, kind, evidence),
                            );
                        }

                        Request::RestartOperations(reply) => {
                            let _ = reply.send(service.restart_operations());
                        }
                        Request::ClaimAttempt(id, attempt_token, reply) => {
                            let _ = reply.send(service.claim_attempt(&id, &attempt_token));
                        }
                        Request::Finish(id, attempt_token, outcome, reply) => {
                            let _ = reply.send(service.finish(&id, &attempt_token, *outcome));
                        }
                        Request::ResolveInspectRequired(id, succeeded, note, reply) => {
                            let _ =
                                reply.send(service.resolve_inspect_required(&id, succeeded, &note));
                        }
                        Request::ClassifyRestartInterrupted(reply) => {
                            let _ = reply.send(service.classify_restart_interrupted_operations());
                        }
                        Request::MarkOperationAbandoned(id, code, reply) => {
                            let _ = reply.send(service.mark_operation_abandoned(&id, &code));
                        }
                        Request::MigrationRecordByOperation(id, reply) => {
                            let _ = reply.send(service.migration_record_by_operation(&id));
                        }
                        Request::MigrationRecord(migration_id, role, reply) => {
                            let _ = reply.send(service.migration_record(&migration_id, role));
                        }
                        Request::MigrationStatus(migration_id, role, reply) => {
                            let _ = reply.send(service.migration_status(&migration_id, role));
                        }
                        Request::MigrationRecords(reply) => {
                            let _ = reply.send(service.migration_records());
                        }
                        Request::MigrationRestartClassification(migration_id, role, reply) => {
                            let _ = reply.send(
                                service.migration_restart_classification(&migration_id, role),
                            );
                        }
                        Request::InspectMigration(migration_id, role, reply) => {
                            let _ = reply.send(service.inspect_migration(&migration_id, role));
                        }
                        Request::ActiveMigrationForVm(vm_id, reply) => {
                            let _ = reply.send(service.active_migration_for_vm(&vm_id));
                        }
                        Request::SourceMigrationIntentForVm(vm_id, reply) => {
                            let _ = reply.send(service.source_migration_intent_for_vm(&vm_id));
                        }
                        Request::UnresolvedSourceMigrationIntent(vm_id, reply) => {
                            let _ = reply.send(service.unresolved_source_migration_intent(&vm_id));
                        }
                        Request::PreparedDestinationMigrationForVm(vm_id, reply) => {
                            let _ =
                                reply.send(service.prepared_destination_migration_for_vm(&vm_id));
                        }
                        Request::MigrationDestinationStaging(migration_id, vm_id, reply) => {
                            let _ = reply
                                .send(service.migration_destination_staging(&migration_id, &vm_id));
                        }
                        Request::MigrationStartFence(vm_id, reply) => {
                            let _ = reply.send(service.migration_start_fence_for_vm(&vm_id));
                        }
                        Request::MigrationCancellationsForTarget(operation_id, reply) => {
                            let _ = reply
                                .send(service.migration_cancellations_for_target(&operation_id));
                        }
                        Request::MigrationCancellation(id, reply) => {
                            let _ = reply.send(service.migration_cancellation(&id));
                        }
                        Request::PendingMigrationCancellation(id, reply) => {
                            let _ = reply.send(service.pending_migration_cancellation(&id));
                        }
                        Request::ConsumeMigrationCancellation(
                            operation_id,
                            target_operation_id,
                            outcome,
                            reply,
                        ) => {
                            let _ = reply.send(service.consume_migration_cancellation(
                                &operation_id,
                                &target_operation_id,
                                outcome,
                            ));
                        }
                        Request::RecordMigrationSourceIntent(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_source_intent(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationSendInvoked(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_send_invoked(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationSourceResumed(
                            migration_id,
                            operation_id,
                            reply,
                        ) => {
                            let _ = reply.send(
                                service
                                    .record_migration_source_resumed(&migration_id, &operation_id),
                            );
                        }
                        Request::RecordMigrationTimeoutCanceled(
                            migration_id,
                            operation_id,
                            reply,
                        ) => {
                            let _ =
                                reply.send(service.record_migration_timeout_canceled(
                                    &migration_id,
                                    &operation_id,
                                ));
                        }
                        Request::RecordMigrationTlsHandshakeFailed(
                            migration_id,
                            operation_id,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_tls_handshake_failed(
                                &migration_id,
                                &operation_id,
                            ));
                        }
                        Request::ClearMigrationSourceIntentPreSend(
                            migration_id,
                            operation_id,
                            reason,
                            reply,
                        ) => {
                            let _ = reply.send(service.clear_migration_source_intent_pre_send(
                                &migration_id,
                                &operation_id,
                                &reason,
                            ));
                        }
                        Request::RecordMigrationStandbyPreparing(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_standby_preparing(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationReceiverReady(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_receiver_ready(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationReceiveStarted(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_receive_started(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationReceiveCompleted(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_receive_completed(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationCutoverObserved(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_cutover_observed(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationActivationObserved(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_activation_observed(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationActivated(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_activated(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationSourceCompleted(
                            migration_id,
                            operation_id,
                            attempt_token,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_source_completed(
                                &migration_id,
                                &operation_id,
                                attempt_token.as_ref(),
                            ));
                        }
                        Request::RecordMigrationRefused(
                            migration_id,
                            role,
                            operation_id,
                            code,
                            reason,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_refused(
                                &migration_id,
                                role,
                                &operation_id,
                                &code,
                                &reason,
                            ));
                        }
                        Request::RecordMigrationRolledBack(
                            migration_id,
                            role,
                            operation_id,
                            reason,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_rolled_back(
                                &migration_id,
                                role,
                                &operation_id,
                                &reason,
                            ));
                        }
                        Request::RecordMigrationCleanupPending(
                            migration_id,
                            role,
                            operation_id,
                            code,
                            reason,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_cleanup_pending(
                                &migration_id,
                                role,
                                &operation_id,
                                &code,
                                &reason,
                            ));
                        }
                        Request::CleanupMigrationDestinationStaging(
                            migration_id,
                            operation_id,
                            reply,
                        ) => {
                            let _ = reply.send(service.cleanup_migration_destination_staging(
                                &migration_id,
                                &operation_id,
                            ));
                        }
                        Request::RecordMigrationNeedsAttention(
                            migration_id,
                            role,
                            operation_id,
                            code,
                            reason,
                            reply,
                        ) => {
                            let _ = reply.send(service.record_migration_needs_attention(
                                &migration_id,
                                role,
                                &operation_id,
                                code.as_deref(),
                                &reason,
                            ));
                        }
                        Request::ResolveMigrationNeedsAttention(
                            migration_id,
                            role,
                            operation_id,
                            completed,
                            note,
                            reply,
                        ) => {
                            let _ = reply.send(service.resolve_migration_needs_attention(
                                &migration_id,
                                role,
                                &operation_id,
                                completed,
                                &note,
                            ));
                        }
                        Request::ResolveMigrationNeedsAttentionForwardComplete(
                            migration_id,
                            role,
                            operation_id,
                            note,
                            reply,
                        ) => {
                            let _ = reply.send(
                                service.resolve_migration_needs_attention_forward_complete(
                                    &migration_id,
                                    role,
                                    &operation_id,
                                    &note,
                                ),
                            );
                        }
                        Request::FinalizeMigrationNeedsAttentionPreSend(
                            migration_id,
                            role,
                            operation_id,
                            terminal_phase,
                            note,
                            reply,
                        ) => {
                            let _ =
                                reply.send(service.finalize_migration_needs_attention_pre_send(
                                    &migration_id,
                                    role,
                                    &operation_id,
                                    terminal_phase,
                                    &note,
                                ));
                        }
                        Request::Shutdown(reply) => {
                            receiver.close();
                            while receiver.try_recv().is_ok() {}
                            let _ = reply.send(());
                            break;
                        }
                        #[cfg(test)]
                        Request::Gate(entered, release) => {
                            let _ = entered.send(());
                            let _ = release.recv();
                        }
                    }
                }
            })
            .map_err(AuthorityActorError::Spawn)?;
        Ok((
            AuthorityHandle {
                sender: sender.clone(),
            },
            ExecutionHandle {
                sender: sender.clone(),
            },
            AuthorityActorJoin {
                task: Some(task),
                sender,
            },
        ))
    }
}

pub struct AuthorityActorJoin {
    task: Option<thread::JoinHandle<()>>,
    sender: Sender<Request>,
}

impl AuthorityActorJoin {
    pub async fn join(mut self) -> Result<()> {
        self.sender.close();
        let Some(task) = self.task.take() else {
            return Err(AuthorityActorError::Unavailable);
        };
        tokio::task::spawn_blocking(move || task.join())
            .await?
            .map_err(|_| AuthorityActorError::ThreadPanicked)
    }
}

impl Drop for AuthorityActorJoin {
    fn drop(&mut self) {
        self.sender.close();
        if let Some(task) = self.task.take() {
            // Dropping an owner may happen on an async runtime worker. Transfer
            // the blocking join to a named reaper so queued SQLite work cannot
            // stall that worker. Explicit `join()` remains the observable path.
            match authority_reaper() {
                Some(reaper) => {
                    if let Err(error) = reaper.send(task) {
                        let _ = error.0.join();
                    }
                }
                // No reaper thread could be started (thread/resource
                // exhaustion): degrade to joining in place — a blocked
                // dropper is better than a panic on a Drop path.
                None => {
                    let _ = task.join();
                }
            }
        }
    }
}

fn authority_reaper() -> Option<&'static std::sync::mpsc::Sender<thread::JoinHandle<()>>> {
    static REAPER: OnceLock<Option<std::sync::mpsc::Sender<thread::JoinHandle<()>>>> =
        OnceLock::new();
    REAPER
        .get_or_init(|| {
            let (sender, receiver) = std::sync::mpsc::channel::<thread::JoinHandle<()>>();
            thread::Builder::new()
                .name("cellhv-core-authority-reaper".to_owned())
                .spawn(move || {
                    while let Ok(task) = receiver.recv() {
                        let _ = task.join();
                    }
                })
                .map(|_| sender)
                // Starting the reaper is best-effort: on failure, Drops degrade
                // to joining in place (see AuthorityActorJoin::drop).
                .ok()
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Acceptance, MutationCommand, RestartDisposition};
    use cellhv_core_store::{CoreStore, StoreError};
    use cellhv_core_types::{
        BootSpec, ComputeSpec, IdempotencyKey, ObservedPowerState, OperationId,
        OperationRequestMetadata, OperationStatus, RequestedPowerState, ResourceVersion,
        VmDefinition, VmId,
    };
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::sync::Barrier;
    use tokio::time::{sleep, Duration};

    fn version(value: u64) -> ResourceVersion {
        ResourceVersion::new(value).unwrap()
    }

    fn vm(id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(id).unwrap(),

            display_name: None,
            description: None,
            labels: std::collections::BTreeMap::new(),
            name: format!("vm-{id}"),
            boot: BootSpec::new("/kernel").unwrap(),
            compute: ComputeSpec::new(2, 1024).unwrap(),
            storage: vec![],
            networks: vec![],
            requested_power_state: RequestedPowerState::Stopped,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: version(1),
            cloud_init_userdata: None,
            hypervisor_tuning: None,
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    fn submission(
        command: MutationCommand,
        operation: &str,
        key: &str,
        expected: u64,
    ) -> SubmitMutation {
        SubmitMutation {
            operation_id: OperationId::new(operation).unwrap(),
            idempotency_scope: "actor-test".to_owned(),
            idempotency_key: IdempotencyKey::new(key).unwrap(),
            expected_vm_version: Some(version(expected)),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command,
        }
    }

    fn service() -> (TempDir, std::path::PathBuf, OperationService) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("core.db");
        let store = CoreStore::create_new(&path).unwrap();
        (directory, path, OperationService::new(store))
    }

    async fn gate_actor(handle: &AuthorityHandle) -> std::sync::mpsc::Sender<()> {
        let (entered, wait_entered) = oneshot::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        handle
            .sender
            .send(Request::Gate(entered, wait_release))
            .await
            .unwrap();
        wait_entered.await.unwrap();
        release
    }

    async fn wait_for_queue_len(handle: &AuthorityHandle, expected: usize) {
        tokio::time::timeout(Duration::from_secs(1), async {
            while handle.sender.len() != expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("authority queue did not reach expected occupancy");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_identical_requests_share_one_operation() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 2).unwrap();
        let barrier = Arc::new(Barrier::new(17));
        let mut tasks = Vec::new();
        for index in 0..16 {
            let handle = handle.clone();
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                handle
                    .submit(submission(
                        MutationCommand::CreateVm {
                            definition: vm("a"),
                        },
                        &format!("op-{index}"),
                        "same-key",
                        1,
                    ))
                    .await
                    .unwrap()
            }));
        }
        barrier.wait().await;
        let mut accepted = 0;
        for task in tasks {
            let result = task.await.unwrap();
            accepted += usize::from(result.disposition == Acceptance::Accepted);
        }
        assert_eq!(accepted, 1);
        assert_eq!(handle.operations().await.unwrap().len(), 1);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn serialized_fingerprint_conflict_does_not_create_a_second_operation() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 2).unwrap();
        let first = handle.submit(submission(
            MutationCommand::CreateVm {
                definition: vm("a"),
            },
            "op-a",
            "key",
            1,
        ));
        let second = handle.submit(submission(
            MutationCommand::CreateVm {
                definition: vm("b"),
            },
            "op-b",
            "key",
            1,
        ));
        let (first, second) = tokio::join!(first, second);
        assert!(first.is_ok());
        assert!(matches!(
            second,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::IdempotencyConflict { .. }
            )))
        ));
        assert_eq!(handle.operations().await.unwrap().len(), 1);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn serialized_same_version_mutations_accept_exactly_one() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 2).unwrap();
        handle
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "create",
                "create",
                1,
            ))
            .await
            .unwrap();
        let start = handle.submit(submission(
            MutationCommand::StartVm {
                vm_id: VmId::new("a").unwrap(),
            },
            "start",
            "start",
            1,
        ));
        let reboot = handle.submit(submission(
            MutationCommand::RebootVm {
                vm_id: VmId::new("a").unwrap(),
            },
            "reboot",
            "reboot",
            1,
        ));
        let (start, reboot) = tokio::join!(start, reboot);
        let accepted = [&start, &reboot]
            .into_iter()
            .filter(|result| result.is_ok())
            .count();
        let stale = [&start, &reboot]
            .into_iter()
            .filter(|result| {
                matches!(
                    result,
                    Err(AuthorityActorError::Service(OperationServiceError::Store(
                        StoreError::StaleVersion { .. }
                    )))
                )
            })
            .count();
        assert_eq!((accepted, stale), (1, 1));
        assert_eq!(
            handle
                .vm(VmId::new("a").unwrap())
                .await
                .unwrap()
                .resource_version,
            version(2)
        );
        assert_eq!(handle.operations().await.unwrap().len(), 2);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn replay_survives_actor_restart() {
        let (_directory, path, service) = service();
        let original = submission(
            MutationCommand::CreateVm {
                definition: vm("a"),
            },
            "original",
            "key",
            1,
        );
        let (handle, join) = AuthorityActor::spawn(service, 1).unwrap();
        handle.submit(original.clone()).await.unwrap();
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
        let (handle, join) =
            AuthorityActor::spawn(OperationService::open_existing(&path).unwrap(), 1).unwrap();
        let replay = handle
            .submit(SubmitMutation {
                operation_id: OperationId::new("replay").unwrap(),
                ..original
            })
            .await
            .unwrap();
        assert_eq!(replay.disposition, Acceptance::Replay);
        assert_eq!(replay.operation.id.as_str(), "original");
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_same_token_claims_are_idempotent_and_differently_fenced() {
        let (_directory, _path, service) = service();
        let (handle, execution, join) = AuthorityActor::spawn_with_execution(service, 4).unwrap();
        handle
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op",
                "key",
                1,
            ))
            .await
            .unwrap();

        let barrier = Arc::new(Barrier::new(5));
        let mut claims = Vec::new();
        for _ in 0..4 {
            let execution = execution.clone();
            let barrier = barrier.clone();
            claims.push(tokio::spawn(async move {
                barrier.wait().await;
                execution
                    .claim_attempt(
                        OperationId::new("op").unwrap(),
                        AttemptToken::new("attempt-1").unwrap(),
                    )
                    .await
            }));
        }
        barrier.wait().await;

        let mut attempts = Vec::new();
        for claim in claims {
            match claim.await.unwrap() {
                Ok(ClaimResult::Acquired(entry)) => {
                    attempts.push((true, entry.operation.attempt_count))
                }
                Ok(ClaimResult::Replay(entry)) => {
                    attempts.push((false, entry.operation.attempt_count))
                }
                other => panic!("unexpected claim result: {other:?}"),
            }
        }
        assert_eq!(attempts.iter().filter(|(acquired, _)| *acquired).count(), 1);
        assert!(attempts.iter().all(|(_, attempt)| *attempt == 1));
        assert!(matches!(
            execution
                .claim_attempt(
                    OperationId::new("op").unwrap(),
                    AttemptToken::new("attempt-2").unwrap(),
                )
                .await,
            Err(AuthorityActorError::Service(OperationServiceError::Store(
                StoreError::Conflict { .. }
            )))
        ));
        let operation = handle
            .operation(OperationId::new("op").unwrap())
            .await
            .unwrap();
        assert_eq!(operation.operation.status, OperationStatus::Running);
        assert_eq!(operation.operation.attempt_count, 1);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn dropped_claim_reply_remains_durable_across_actor_restart() {
        let (_directory, path, service) = service();
        let (handle, _execution, join) = AuthorityActor::spawn_with_execution(service, 1).unwrap();
        handle
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op",
                "key",
                1,
            ))
            .await
            .unwrap();

        let (reply, receive) = oneshot::channel();
        handle
            .sender
            .send(Request::ClaimAttempt(
                OperationId::new("op").unwrap(),
                AttemptToken::new("attempt-1").unwrap(),
                reply,
            ))
            .await
            .unwrap();
        drop(receive);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();

        let (handle, execution, join) = AuthorityActor::spawn_with_execution(
            OperationService::open_existing(&path).unwrap(),
            1,
        )
        .unwrap();
        // Production composition classifies running operations as
        // restart-interrupted right after the actor restarts, before any
        // executor can claim.
        assert_eq!(
            execution
                .classify_restart_interrupted()
                .await
                .unwrap()
                .len(),
            1
        );
        let restart = execution.restart_operations().await.unwrap();
        assert_eq!(restart.len(), 1);
        assert_eq!(restart[0].disposition, RestartDisposition::InspectRequired);
        assert_eq!(restart[0].entry.operation.status, OperationStatus::Running);
        assert_eq!(restart[0].entry.operation.attempt_count, 1);
        assert_eq!(
            execution
                .claim_attempt(
                    OperationId::new("op").unwrap(),
                    AttemptToken::new("attempt-1").unwrap(),
                )
                .await
                .unwrap()
                .entry()
                .operation
                .attempt_count,
            1
        );
        assert!(execution
            .claim_attempt(
                OperationId::new("op").unwrap(),
                AttemptToken::new("attempt-2").unwrap(),
            )
            .await
            .is_err());
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn dropped_finish_reply_is_resolved_only_by_exact_completion_replay() {
        let (_directory, path, service) = service();
        let (handle, execution, join) = AuthorityActor::spawn_with_execution(service, 2).unwrap();
        handle
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op",
                "key",
                1,
            ))
            .await
            .unwrap();
        let token = AttemptToken::new("attempt-1").unwrap();
        assert!(matches!(
            execution
                .claim_attempt(OperationId::new("op").unwrap(), token.clone())
                .await
                .unwrap(),
            ClaimResult::Acquired(_)
        ));
        let outcome = TerminalOutcome::Succeeded(Some(serde_json::json!({"pid": 42})));
        let (reply, receive) = oneshot::channel();
        execution
            .sender
            .send(Request::Finish(
                OperationId::new("op").unwrap(),
                token.clone(),
                Box::new(outcome.clone()),
                reply,
            ))
            .await
            .unwrap();
        drop(receive);

        let replay = execution
            .finish(
                OperationId::new("op").unwrap(),
                token.clone(),
                outcome.clone(),
            )
            .await
            .unwrap();
        assert_eq!(replay.disposition, crate::CompletionDisposition::Replay);
        assert!(execution
            .finish(
                OperationId::new("op").unwrap(),
                token.clone(),
                TerminalOutcome::Succeeded(Some(serde_json::json!({"pid": 43}))),
            )
            .await
            .is_err());
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();

        let (handle, execution, join) = AuthorityActor::spawn_with_execution(
            OperationService::open_existing(&path).unwrap(),
            2,
        )
        .unwrap();
        assert_eq!(
            execution
                .finish(OperationId::new("op").unwrap(), token, outcome)
                .await
                .unwrap()
                .disposition,
            crate::CompletionDisposition::Replay
        );
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn finish_is_ordered_before_shutdown_and_persists_terminal_event() {
        let (_directory, path, service) = service();
        let (handle, execution, join) = AuthorityActor::spawn_with_execution(service, 2).unwrap();
        handle
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: vm("a"),
                },
                "op",
                "key",
                1,
            ))
            .await
            .unwrap();
        execution
            .claim_attempt(
                OperationId::new("op").unwrap(),
                AttemptToken::new("attempt-1").unwrap(),
            )
            .await
            .unwrap();

        let release = gate_actor(&handle).await;
        let finish_execution = execution.clone();
        let finish = tokio::spawn(async move {
            finish_execution
                .finish(
                    OperationId::new("op").unwrap(),
                    AttemptToken::new("attempt-1").unwrap(),
                    TerminalOutcome::Succeeded(Some(serde_json::json!({"runtime": "created"}))),
                )
                .await
        });
        wait_for_queue_len(&handle, 1).await;
        let shutdown_handle = handle.clone();
        let shutdown = tokio::spawn(async move { shutdown_handle.shutdown().await });
        wait_for_queue_len(&handle, 2).await;
        release.send(()).unwrap();
        let finished = finish.await.unwrap();
        assert_eq!(
            finished.unwrap().entry.operation.status,
            OperationStatus::Succeeded
        );
        shutdown.await.unwrap().unwrap();
        join.join().await.unwrap();

        let (handle, reopened_join) =
            AuthorityActor::spawn(OperationService::open_existing(&path).unwrap(), 2).unwrap();
        let operation = handle
            .operation(OperationId::new("op").unwrap())
            .await
            .unwrap();
        assert_eq!(operation.operation.status, OperationStatus::Succeeded);
        let events = handle.events_after(0, 100).await.unwrap();
        assert!(events.iter().any(|event| event.kind == "operation.running"));
        assert!(events
            .iter()
            .any(|event| event.kind == "operation.succeeded"));
        handle.shutdown().await.unwrap();
        reopened_join.join().await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_drains_prior_requests_and_rejects_later_requests() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 4).unwrap();
        let prior = handle.submit(submission(
            MutationCommand::CreateVm {
                definition: vm("a"),
            },
            "op",
            "key",
            1,
        ));
        let shutdown = handle.shutdown();
        let (prior, shutdown) = tokio::join!(prior, shutdown);
        assert!(prior.is_ok());
        shutdown.unwrap();
        assert!(matches!(
            handle.vms().await,
            Err(AuthorityActorError::Unavailable)
        ));
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn dropped_reply_does_not_cancel_durable_acceptance() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 1).unwrap();
        let (reply, receive) = oneshot::channel();
        handle
            .sender
            .send(Request::Submit(
                Box::new(submission(
                    MutationCommand::CreateVm {
                        definition: vm("a"),
                    },
                    "op",
                    "key",
                    1,
                )),
                reply,
            ))
            .await
            .unwrap();
        drop(receive);
        let operation = handle
            .operation(OperationId::new("op").unwrap())
            .await
            .unwrap();
        assert_eq!(operation.operation.id.as_str(), "op");
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn blocked_database_thread_does_not_stall_current_thread_runtime() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 1).unwrap();
        let release = gate_actor(&handle).await;

        tokio::time::timeout(Duration::from_millis(100), sleep(Duration::from_millis(10)))
            .await
            .expect("authority work blocked the Tokio runtime");

        release.send(()).unwrap();
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn full_queue_backpressures_and_cancel_before_enqueue_has_no_mutation() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 1).unwrap();
        let release = gate_actor(&handle).await;

        let first_handle = handle.clone();
        let first = tokio::spawn(async move {
            first_handle
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: vm("a"),
                    },
                    "first",
                    "first",
                    1,
                ))
                .await
        });
        wait_for_queue_len(&handle, 1).await;

        let cancelled_handle = handle.clone();
        let cancelled = tokio::spawn(async move {
            cancelled_handle
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: vm("b"),
                    },
                    "cancelled",
                    "cancelled",
                    1,
                ))
                .await
        });
        tokio::task::yield_now().await;
        assert!(!cancelled.is_finished());
        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());

        release.send(()).unwrap();
        assert!(first.await.unwrap().is_ok());
        let operations = handle.operations().await.unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].operation.id.as_str(), "first");
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn shutdown_orders_full_queue_and_rejects_request_behind_it() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 2).unwrap();
        let release = gate_actor(&handle).await;

        let prior_handle = handle.clone();
        let prior = tokio::spawn(async move {
            prior_handle
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: vm("a"),
                    },
                    "prior",
                    "prior",
                    1,
                ))
                .await
        });
        wait_for_queue_len(&handle, 1).await;
        let shutdown_handle = handle.clone();
        let shutdown = tokio::spawn(async move { shutdown_handle.shutdown().await });
        wait_for_queue_len(&handle, 2).await;
        let later_handle = handle.clone();
        let later = tokio::spawn(async move {
            later_handle
                .submit(submission(
                    MutationCommand::CreateVm {
                        definition: vm("b"),
                    },
                    "later",
                    "later",
                    1,
                ))
                .await
        });
        tokio::task::yield_now().await;
        assert!(!later.is_finished());

        release.send(()).unwrap();
        assert!(prior.await.unwrap().is_ok());
        assert!(shutdown.await.unwrap().is_ok());
        assert!(matches!(
            later.await.unwrap(),
            Err(AuthorityActorError::Unavailable)
        ));
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_shutdown_callers_have_one_linearization_winner() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 2).unwrap();
        let left_handle = handle.clone();
        let right_handle = handle.clone();
        let (left, right) = tokio::join!(left_handle.shutdown(), right_handle.shutdown());
        assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
        assert!(left.is_ok() || matches!(left, Err(AuthorityActorError::Unavailable)));
        assert!(right.is_ok() || matches!(right, Err(AuthorityActorError::Unavailable)));
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn dropping_owner_closes_handles_and_joins_worker() {
        let (_directory, _path, service) = service();
        let (handle, join) = AuthorityActor::spawn(service, 1).unwrap();
        drop(join);
        assert!(matches!(
            handle.vms().await,
            Err(AuthorityActorError::Unavailable)
        ));
    }

    #[tokio::test]
    async fn dropped_submit_reply_converges_on_replay_across_actor_restart() {
        // Fault point 1 (accept committed, reply lost): the caller cannot
        // know whether the mutation was accepted. Replaying the identical
        // request after a restart converges on the ONE accepted operation —
        // no second accept, no second reserved desired state.
        let (_directory, path, service) = service();
        let (handle, _execution, join) = AuthorityActor::spawn_with_execution(service, 2).unwrap();
        let request = Box::new(submission(
            MutationCommand::CreateVm {
                definition: vm("a"),
            },
            "op",
            "key",
            1,
        ));
        let (reply, receive) = oneshot::channel();
        handle
            .sender
            .send(Request::Submit(request.clone(), reply))
            .await
            .unwrap();
        drop(receive);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();

        // The accept was durable even though its reply was lost; the
        // caller's replay after restart converges instead of duplicating.
        let (handle, _execution, join) = AuthorityActor::spawn_with_execution(
            OperationService::open_existing(&path).unwrap(),
            2,
        )
        .unwrap();
        let replayed = handle.submit(*request).await.unwrap();
        assert_eq!(replayed.disposition, Acceptance::Replay);
        assert_eq!(replayed.operation.id.as_str(), "op");
        assert_eq!(replayed.operation.status, OperationStatus::Accepted);
        assert_eq!(handle.vms().await.unwrap().len(), 1);
        assert_eq!(handle.operations().await.unwrap().len(), 1);
        handle.shutdown().await.unwrap();
        join.join().await.unwrap();
    }
}

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! P7-3 Core-managed live-migration runtime substrate tests.
//!
//! These drive the real Core store/operation authority through the bound
//! `CloudHypervisorCoreRuntime` plus the deterministic mock hypervisor/host
//! resource doubles. All waits are event-driven or zero-timeout so the tests
//! prove durable intent/send markers, fences, rollback, and activation
//! behavior deterministically.

use cellhv_core_executor::{CoreVmRuntime, RuntimeFailure};
use cellhv_core_operations::{
    AttemptToken, AuthorityActor, AuthorityActorJoin, AuthorityHandle,
    MigrationCancellationOutcome, MutationCommand, OperationJournalEntry, OperationService,
    SubmitMutation,
};
use cellhv_core_types::{
    BootSpec, ComputeSpec, HostId, HostIdentity, HypervisorTuning, IdempotencyKey, MigrationId,
    MigrationMode, MigrationPhase, MigrationRestartClass, MigrationRole, NetworkAttachmentL2,
    NetworkAttachmentRef, ObservedPowerState, Operation, OperationId, OperationKind,
    OperationRequestMetadata, OperationStatus, RequestedPowerState, ResourceVersion,
    StorageAttachmentRef, VmDefinition, VmId,
};
use chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime;
use chv_agent_runtime_ch::mock::{MockCloudHypervisorAdapter, MockHostResourceController};
use chv_errors::ChvError;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const RECEIVER_URL: &str = "tcp://10.0.0.2:49152";

fn version(value: u64) -> ResourceVersion {
    ResourceVersion::new(value).unwrap()
}

fn migration_definition(vm_id: &str) -> VmDefinition {
    VmDefinition {
        id: VmId::new(vm_id).unwrap(),
        name: format!("{vm_id}-guest"),
        boot: BootSpec::new("/kernel").unwrap(),
        compute: ComputeSpec::new(2, 1024).unwrap(),
        storage: vec![StorageAttachmentRef {
            attachment_id: "vol-0".to_owned(),
            storage_ref: "vol-0".to_owned(),
            read_only: false,
            size_bytes: None,
            seed_from: None,
            backend_class: Some("nfs".to_owned()),
            nfs_mount_path: Some("/mnt/chv-shared".to_owned()),
            nfs_fsid: Some("0x5f3a1c2b0000000a".to_owned()),
            image_type: Some("raw".to_owned()),
            migratable: Some(true),
            direct: Some(true),
            locator: None,
        }],
        networks: vec![],
        requested_power_state: RequestedPowerState::Stopped,
        observed_power_state: ObservedPowerState::Unknown,
        resource_version: ResourceVersion::ONE,
        cloud_init_userdata: None,
        hypervisor_tuning: Some(HypervisorTuning {
            memory_shared: Some(true),
            ..HypervisorTuning::default()
        }),
        vsock: None,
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
        idempotency_scope: "runtime-tests".to_owned(),
        idempotency_key: IdempotencyKey::new(key).unwrap(),
        expected_vm_version: Some(version(expected)),
        metadata: OperationRequestMetadata {
            requested_by: "runtime-test".to_owned(),
            external_operation_id: "external-runtime-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command,
    }
}

fn role_token(role: MigrationRole) -> &'static str {
    match role {
        MigrationRole::Source => "source",
        MigrationRole::Destination => "destination",
    }
}

fn migration_operation_id(migration_id: &str, role: MigrationRole) -> String {
    cellhv_core_types::migration_operation_id(&MigrationId::new(migration_id).unwrap(), role)
        .unwrap()
        .to_string()
}

fn migrate_submission(
    migration_id: &str,
    vm_id: &VmId,
    role: MigrationRole,
    expected: u64,
    receiver_url: &str,
) -> SubmitMutation {
    let operation_id = migration_operation_id(migration_id, role);
    submission(
        MutationCommand::MigrateVm {
            migration_id: MigrationId::new(migration_id).unwrap(),
            vm_id: vm_id.clone(),
            role,
            peer_node_id: HostId::new("peer-node-2").unwrap(),
            mode: MigrationMode::SharedStorageMemory,
            expected_placement_generation: version(3),
            handoff_epoch: version(4),
            receiver_url: receiver_url.to_owned(),
        },
        &operation_id,
        &format!("key-migrate-{migration_id}-{}", role_token(role)),
        expected,
    )
}

fn cancel_submission(
    migration_id: &str,
    vm_id: &VmId,
    target_role: MigrationRole,
    expected: u64,
) -> SubmitMutation {
    let operation_id = cellhv_core_types::migration_cancel_operation_id(
        &MigrationId::new(migration_id).unwrap(),
        target_role,
    )
    .unwrap()
    .to_string();
    submission(
        MutationCommand::CancelMigration {
            migration_id: MigrationId::new(migration_id).unwrap(),
            vm_id: vm_id.clone(),
            target_role,
            target_operation_id: OperationId::new(migration_operation_id(
                migration_id,
                target_role,
            ))
            .unwrap(),
            expected_placement_generation: version(3),
            handoff_epoch: version(4),
        },
        &operation_id,
        &format!("key-cancel-{migration_id}-{}", role_token(target_role)),
        expected,
    )
}

fn entry(
    kind: OperationKind,
    vm_id: &str,
    op_id: &str,
    command: MutationCommand,
) -> OperationJournalEntry {
    OperationJournalEntry {
        operation: Operation {
            id: OperationId::new(op_id).unwrap(),
            kind,
            subject: cellhv_core_types::OperationSubject::Vm(VmId::new(vm_id).unwrap()),
            status: OperationStatus::Running,
            request_fingerprint: "test-fingerprint".to_owned(),
            attempt_count: 1,
            max_attempts: 3,
        },
        request: serde_json::json!({
            "command": command,
            "expected_vm_version": 1,
        }),
        result: None,
        error: None,
        request_metadata: None,
        recovery_assessment: None,
    }
}

struct MigrationHarness {
    _dir: TempDir,
    runtime_dir: PathBuf,
    adapter: Arc<MockCloudHypervisorAdapter>,
    controller: Arc<MockHostResourceController>,
    runtime: Arc<CloudHypervisorCoreRuntime>,
    authority: AuthorityHandle,
    join: Option<AuthorityActorJoin>,
}

impl MigrationHarness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime_dir = dir.path().join("runtime");
        let core_dir = dir.path().join("core");
        std::fs::create_dir_all(&core_dir).unwrap();
        std::fs::set_permissions(&core_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let adapter =
            Arc::new(MockCloudHypervisorAdapter::default().with_runtime_dir(runtime_dir.clone()));
        let controller = Arc::new(MockHostResourceController::new());
        let runtime = Arc::new(
            CloudHypervisorCoreRuntime::new(
                adapter.clone(),
                controller.clone(),
                runtime_dir.clone(),
            )
            .with_migration_activation_timeout(Duration::ZERO)
            .with_migration_receiver_ready_timeout(Duration::ZERO),
        );
        let host = HostIdentity {
            id: HostId::new("node-1").unwrap(),
            resource_version: ResourceVersion::ONE,
        };
        let service = OperationService::create_new(&core_dir.join("core.db"), &host).unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 64).unwrap();
        runtime.bind_migration_authority(authority.clone()).await;
        Self {
            _dir: dir,
            runtime_dir,
            adapter,
            controller,
            runtime,
            authority,
            join: Some(join),
        }
    }

    async fn finish(mut self) {
        self.authority.shutdown().await.unwrap();
        if let Some(join) = self.join.take() {
            join.join().await.unwrap();
        }
    }

    fn vm_dir(&self, vm_id: &str) -> PathBuf {
        self.runtime_dir.join("vms").join(vm_id)
    }

    async fn create_running_source(&self, vm_id: &str) -> VmId {
        let vm_id_type = VmId::new(vm_id).unwrap();
        self.authority
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: migration_definition(vm_id),
                },
                &format!("create-{vm_id}"),
                &format!("key-create-{vm_id}"),
                1,
            ))
            .await
            .unwrap();
        self.authority
            .persist_observed_vm_state(vm_id_type.clone(), ObservedPowerState::Running)
            .await
            .unwrap();
        self.authority
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id_type.clone(),
                },
                &format!("start-{vm_id}"),
                &format!("key-start-{vm_id}"),
                1,
            ))
            .await
            .unwrap();
        self.adapter.seed_vm(vm_id, "Running");
        vm_id_type
    }

    async fn create_running_source_with(&self, definition: VmDefinition) -> VmId {
        let vm_id = definition.id.clone();
        let vm_name = vm_id.as_str().to_string();
        self.authority
            .submit(submission(
                MutationCommand::CreateVm { definition },
                &format!("create-{vm_name}"),
                &format!("key-create-{vm_name}"),
                1,
            ))
            .await
            .unwrap();
        self.authority
            .persist_observed_vm_state(vm_id.clone(), ObservedPowerState::Running)
            .await
            .unwrap();
        self.authority
            .submit(submission(
                MutationCommand::StartVm {
                    vm_id: vm_id.clone(),
                },
                &format!("start-{vm_name}"),
                &format!("key-start-{vm_name}"),
                1,
            ))
            .await
            .unwrap();
        self.adapter.seed_vm(&vm_name, "Running");
        vm_id
    }

    async fn create_destination_vm_with(&self, definition: VmDefinition) -> VmId {
        let vm_id = definition.id.clone();
        let vm_name = vm_id.as_str().to_string();
        self.authority
            .submit(submission(
                MutationCommand::CreateVm { definition },
                &format!("create-{vm_name}"),
                &format!("key-create-{vm_name}"),
                1,
            ))
            .await
            .unwrap();
        self.authority
            .persist_observed_vm_state(vm_id.clone(), ObservedPowerState::Stopped)
            .await
            .unwrap();
        vm_id
    }

    async fn create_destination_vm(&self, vm_id: &str) -> VmId {
        let vm_id_type = VmId::new(vm_id).unwrap();
        self.authority
            .submit(submission(
                MutationCommand::CreateVm {
                    definition: migration_definition(vm_id),
                },
                &format!("create-{vm_id}"),
                &format!("key-create-{vm_id}"),
                1,
            ))
            .await
            .unwrap();
        self.authority
            .persist_observed_vm_state(vm_id_type.clone(), ObservedPowerState::Stopped)
            .await
            .unwrap();
        vm_id_type
    }

    async fn submit_and_claim(&self, submission: SubmitMutation) -> OperationJournalEntry {
        let op_id = submission.operation_id.clone();
        self.authority.submit(submission).await.unwrap();
        self.authority
            .execution_handle()
            .claim_attempt(op_id.clone(), AttemptToken::new("attempt-1").unwrap())
            .await
            .unwrap();
        self.authority.operation(op_id).await.unwrap()
    }

    async fn record(
        &self,
        migration_id: &str,
        role: MigrationRole,
    ) -> cellhv_core_store_record::MigrationRecord {
        self.authority
            .migration_record_by_operation(
                OperationId::new(migration_operation_id(migration_id, role)).unwrap(),
            )
            .await
            .unwrap()
            .expect("migration record")
    }

    fn migration_calls(&self) -> Vec<String> {
        self.adapter.migration_calls.lock().unwrap().clone()
    }

    fn controller_calls(&self) -> Vec<String> {
        self.controller.calls.lock().unwrap().clone()
    }
}

// Avoid a direct dev-dependency on the store crate: the record is accessed
// through the operations handle and only its serializable shape is used.
mod cellhv_core_store_record {
    pub use cellhv_core_operations::MigrationRecord;
}

#[tokio::test]
async fn source_persists_intent_before_send_and_blocks_start_family() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-a").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let operation_id = source_entry.operation.id.clone();

    // Park send_migration after the durable markers commit and after the call
    // is invoked, so we can observe both the sent marker and in-flight fence.
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(source_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start");

    let record = h.record("m-src", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.intent_recorded_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert_eq!(
        record.restart_class(),
        MigrationRestartClass::SendInvokedAmbiguous
    );
    assert!(h
        .authority
        .pending_migration_cancellation(operation_id.clone())
        .await
        .unwrap()
        .is_none());

    // Every start-family path is refused fail-closed while the source intent
    // is unresolved, and none reaches the adapter.
    let start_entry = entry(
        OperationKind::StartVm,
        "vm-a",
        "op-start-blocked",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(
        h.runtime.execute(start_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let resume_entry = entry(
        OperationKind::ResumeVm,
        "vm-a",
        "op-resume-blocked",
        MutationCommand::ResumeVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(
        h.runtime.execute(resume_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let reboot_entry = entry(
        OperationKind::RebootVm,
        "vm-a",
        "op-reboot-blocked",
        MutationCommand::RebootVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(
        h.runtime.execute(reboot_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let create_entry = entry(
        OperationKind::CreateVm,
        "vm-a",
        "op-create-blocked",
        MutationCommand::CreateVm {
            definition: migration_definition("vm-a"),
        },
    );
    assert_eq!(
        h.runtime.execute(create_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(!h.vm_dir("vm-a").join("vm.sock").exists());
    assert_eq!(
        h.controller_calls()
            .iter()
            .filter(|line| line.starts_with("open:"))
            .count(),
        0,
        "blocked create must not open storage"
    );
    assert_eq!(h.migration_calls().len(), 1);

    // Releasing send succeeds: cutover proof completes the source role while
    // the unresolved source intent remains durable and continues to fence.
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("source execution must finish")
        .unwrap();
    assert_eq!(result, Ok(None));
    let record = h.record("m-src", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.cutover_observed_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(record.has_unresolved_source_intent());
    assert!(!record.active);
    assert_eq!(record.restart_class(), MigrationRestartClass::PostCutover);
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("post-cutover source intent remains fenced");
    assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);
    assert_eq!(h.migration_calls().len(), 1);
    h.finish().await;
}

#[tokio::test]
async fn source_pre_send_cancel_and_refusal_roll_back_without_send() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-a").await;

    // Pre-send cancellation accepted before the executor runs rolls back the
    // migration record and consumes the marker as PreSendRollback.
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-cancel-pre",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let cancel_op = OperationId::new(
        migration_operation_id("m-cancel-pre", MigrationRole::Source)
            .replace(":source", ":cancel:source"),
    )
    .unwrap();
    h.authority
        .submit(cancel_submission(
            "m-cancel-pre",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let record = h.record("m-cancel-pre", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(h.migration_calls().is_empty());
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());

    // Deterministic preflight refusal (storage no longer migratable in live
    // Core desired state) is terminal, record phase Refused, and never calls
    // send_migration.
    let mut buffered = migration_definition("vm-c");
    buffered.storage[0].direct = Some(false);
    let vm_c = VmId::new("vm-c").unwrap();
    h.authority
        .submit(submission(
            MutationCommand::CreateVm {
                definition: buffered,
            },
            "create-vm-c",
            "key-create-vm-c",
            1,
        ))
        .await
        .unwrap();
    h.authority
        .persist_observed_vm_state(vm_c.clone(), ObservedPowerState::Running)
        .await
        .unwrap();
    h.authority
        .submit(submission(
            MutationCommand::StartVm {
                vm_id: vm_c.clone(),
            },
            "start-vm-c",
            "key-start-vm-c",
            1,
        ))
        .await
        .unwrap();
    h.adapter.seed_vm("vm-c", "Running");
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-buffered",
            &vm_c,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationDiskBufferedIo
    );
    let record = h.record("m-buffered", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_DISK_BUFFERED_IO")
    );
    assert!(record.send_invoked_at.is_none());
    assert!(!record.active);
    assert!(h.migration_calls().is_empty());
    assert!(h
        .authority
        .migration_start_fence(vm_c.clone())
        .await
        .unwrap()
        .is_none());
    h.finish().await;
}

#[tokio::test]
async fn source_post_send_unknown_is_needs_attention_and_never_resumes() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-a").await;
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-unknown",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let operation_id = source_entry.operation.id.clone();
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h.record("m-unknown", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.intent_recorded_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert_eq!(
        record.restart_class(),
        MigrationRestartClass::SendInvokedAmbiguous
    );
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    // A post-send cancellation converges to NeedsAttention, not a source
    // resume/rollback, and replay never issues a second send.
    h.authority
        .submit(cancel_submission(
            "m-unknown",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-unknown").unwrap(),
            MigrationRole::Source,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert_eq!(h.migration_calls().len(), 1, "replay must not resend");
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::NeedsAttention)
    );
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("unknown source fence");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    assert!(h
        .authority
        .pending_migration_cancellation(operation_id)
        .await
        .unwrap()
        .is_none());
    // Start-family still refused after replay.
    let start_entry = entry(
        OperationKind::StartVm,
        "vm-a",
        "op-start-after-unknown",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(
        h.runtime.execute(start_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn typed_migration_source_resumed_clears_the_only_post_send_fence() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-a").await;
    *h.adapter.migration_definitive_failure.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-resumed",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationSourceResumed
    );
    let record = h.record("m-resumed", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert_eq!(
        record.intent_clear_reason.as_deref(),
        Some("source_resumed")
    );
    assert!(record.intent_cleared_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(!record.active);
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    // The typed proof is the only post-send clear: a subsequent explicit
    // StartVm is admitted through the fence and reaches the adapter.
    let start_entry = entry(
        OperationKind::StartVm,
        "vm-a",
        "op-start-after-resumed",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(h.runtime.execute(start_entry).await.unwrap(), None);
    assert_eq!(
        h.adapter.start_calls.lock().unwrap().as_slice(),
        ["vm-a".to_owned()]
    );
    h.finish().await;
}

#[tokio::test]
async fn destination_standby_activation_success_proves_serial_off_standby_and_promotion() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller.activate_migration();
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.to_string();
    assert_eq!(h.runtime.execute(destination_entry).await.unwrap(), None);

    let record = h.record("m-dst", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.receiver_ready_at.is_some());
    assert!(record.receive_started_at.is_some());
    assert!(record.receive_completed_at.is_some());
    assert!(record.cutover_observed_at.is_some());
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_some());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());

    // Standby opened through the non-writable standby seam with the exact
    // operation id; no ordinary writable open ever occurred.
    let opens = h.controller.standby_open_calls.lock().unwrap().clone();
    assert_eq!(
        opens,
        vec![(
            "vol-0".to_owned(),
            "nfs".to_owned(),
            "/mnt/chv-shared/vol-0.img".to_owned(),
            Some(op_id.clone())
        )]
    );
    let log = h.controller_calls();
    assert!(
        log.iter().any(|line| line == "standby_open:vol-0"),
        "{log:?}"
    );
    assert!(!log.iter().any(|line| line.starts_with("open:")), "{log:?}");
    let promotes = h.controller.standby_promote_calls.lock().unwrap().clone();
    assert!(promotes
        .iter()
        .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some(op_id.as_str())));
    assert!(!promotes.is_empty());

    // Serial off + no boot on the standby VMM config; receive happened once.
    {
        let vms = h.adapter.vms.lock().unwrap();
        let config = vms.get("vm-dst").expect("destination VMM present");
        let overrides = config.hypervisor_overrides.as_ref().expect("overrides");
        assert_eq!(overrides.serial_mode.as_deref(), Some("Off"));
        assert!(config.disks.iter().all(|disk| disk.direct));
        assert!(config
            .disks
            .iter()
            .all(|disk| disk.image_type.as_deref() == Some("raw")));
    }
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let mut calls = h.migration_calls();
    calls.sort();
    let mut expected = vec![
        format!("receive:vm-dst:{RECEIVER_URL}:{op_id}"),
        format!("ready:{RECEIVER_URL}"),
    ];
    expected.sort();
    assert_eq!(calls, expected);
    h.finish().await;
}

#[tokio::test]
async fn destination_activation_not_observable_before_cp_commit_parks_needs_attention() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    // CP activation is NOT modeled: promote returns StillPrepared and the
    // zero-budget wait must fail closed to NeedsAttention/ActivationFailed.
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-act",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let first_entry = destination_entry.clone();
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = h.record("m-act", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    assert!(record.receive_completed_at.is_some());
    assert!(record.activation_observed_at.is_none());
    assert!(record.activated_at.is_none());
    assert!(record.active);
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst"));
    let mut calls = h.migration_calls();
    calls.sort();
    let mut expected = vec![
        format!("receive:vm-dst:{RECEIVER_URL}:migration:m-act:destination"),
        format!("ready:{RECEIVER_URL}"),
    ];
    expected.sort();
    assert_eq!(calls, expected);

    // Replay after durable NeedsAttention performs no second receive, no
    // cleanup/delete, and preserves the recorded failure.
    assert_eq!(
        h.runtime.execute(first_entry).await.unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst"));
    assert_eq!(h.migration_calls().len(), 2);
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_conflict_and_pre_send_cancellation_and_typed_refusal_are_clean() {
    let h = MigrationHarness::new().await;

    // Local destination conflict: adapter already has this VM even though the
    // Core desired state is stopped. Runtime refuses before opening standby.
    let conflict_vm = h.create_destination_vm("vm-conflict").await;
    h.adapter.seed_vm("vm-conflict", "Created");
    let entry_conflict = h
        .submit_and_claim(migrate_submission(
            "m-conflict",
            &conflict_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry_conflict).await.unwrap_err(),
        RuntimeFailure::MigrationDestConflict
    );
    let record = h.record("m-conflict", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_DEST_CONFLICT")
    );
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());

    // Pre-side-effect cancellation rolls back destination cleanly, consumes
    // the marker, and performs no resource/VMM effect.
    let cancel_vm = h.create_destination_vm("vm-cancel-pre").await;
    let cancel_entry = h
        .submit_and_claim(migrate_submission(
            "m-cancel-dst",
            &cancel_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.authority
        .submit(cancel_submission(
            "m-cancel-dst",
            &cancel_vm,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-cancel-dst").unwrap(),
            MigrationRole::Destination,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        h.runtime.execute(cancel_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let record = h.record("m-cancel-dst", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(!record.active);
    assert!(record.receiver_ready_at.is_none());
    assert!(!h.adapter.vms.lock().unwrap().contains_key("vm-cancel-pre"));
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("destination cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );

    // Typed standby-open refusal (e.g. prepared ticket/lease rejected) is a
    // deterministic pre-send refusal preserving its stable code and leaving no
    // VM/standby residue.
    let typed_vm = h.create_destination_vm("vm-typed").await;
    let typed_entry = h
        .submit_and_claim(migrate_submission(
            "m-typed",
            &typed_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.controller
        .fail_next_standby_open_with(ChvError::Precondition {
            code: "MIGRATION_LEASE_CONFLICT".to_owned(),
            reason: "prepared handoff ticket was refused".to_owned(),
        });
    assert_eq!(
        h.runtime.execute(typed_entry).await.unwrap_err(),
        RuntimeFailure::MigrationLeaseConflict
    );
    let record = h.record("m-typed", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_LEASE_CONFLICT")
    );
    assert!(!record.active);
    assert!(!h.adapter.vms.lock().unwrap().contains_key("vm-typed"));
    assert!(h.migration_calls().is_empty());

    // Receiver readiness refusal cleans standby and preserves deterministic
    // pre-cutover refusal; receive is never reported as started/completed.
    let ready_vm = h.create_destination_vm("vm-ready-fail").await;
    let ready_entry = h
        .submit_and_claim(migrate_submission(
            "m-ready-fail",
            &ready_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    *h.adapter.migration_receive_ready_failure.lock().unwrap() = true;
    assert_eq!(
        h.runtime.execute(ready_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let record = h.record("m-ready-fail", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    assert!(record.receiver_ready_at.is_none());
    assert!(record.receive_started_at.is_none());
    assert!(!record.active);
    assert!(!h.adapter.vms.lock().unwrap().contains_key("vm-ready-fail"));
    assert!(h
        .migration_calls()
        .iter()
        .any(|line| line.starts_with("ready:")));
    assert!(h
        .migration_calls()
        .iter()
        .any(|line| line.starts_with("receive:")));
    h.finish().await;
}

#[tokio::test]
async fn destination_progressed_restart_fails_closed_without_cleanup() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-progress",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    // Simulate a crash after the durable standby-preparation marker committed
    // and a standby VMM possibly exists.
    h.authority
        .record_migration_standby_preparing(MigrationId::new("m-progress").unwrap(), op_id, None)
        .await
        .unwrap();
    h.adapter.seed_vm("vm-dst", "Created");
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h.record("m-progress", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.active);
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst"));
    assert!(h.migration_calls().is_empty());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("needs-attention destination still fenced");
    assert_eq!(fence.role, MigrationRole::Destination);
    h.finish().await;
}

#[tokio::test]
async fn cancel_migration_operation_is_effect_free_and_requires_durable_marker() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-a").await;
    let cancel_entry = h
        .submit_and_claim(cancel_submission(
            "m-cancel-op",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await;
    assert_eq!(h.runtime.execute(cancel_entry).await.unwrap(), None);
    assert!(h.controller_calls().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-cancel-op").unwrap(),
            MigrationRole::Source,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("durable cancellation marker");
    assert!(marker.consumed_at.is_none());

    // A hand-crafted catalog entry for an unaccepted cancellation has no
    // durable marker and fails closed without any effect.
    let unaccepted = entry(
        OperationKind::CancelMigration,
        "vm-a",
        "migration:m-missing:cancel:source",
        MutationCommand::CancelMigration {
            migration_id: MigrationId::new("m-missing").unwrap(),
            vm_id: vm_id.clone(),
            target_role: MigrationRole::Source,
            target_operation_id: OperationId::new("migration:m-missing:source").unwrap(),
            expected_placement_generation: version(3),
            handoff_epoch: version(4),
        },
    );
    assert_eq!(
        h.runtime.execute(unaccepted).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.controller_calls().is_empty());
    assert!(h.migration_calls().is_empty());
    h.finish().await;
}

fn migration_network(l2: Option<NetworkAttachmentL2>) -> NetworkAttachmentRef {
    NetworkAttachmentRef {
        attachment_id: "nic-0".to_owned(),
        network_ref: "net-0".to_owned(),
        mac_address: None,
        addressing: None,
        firewall_policy_json: None,
        l2,
    }
}

fn valid_l2() -> NetworkAttachmentL2 {
    NetworkAttachmentL2 {
        vlan_id: None,
        uplink_iface: Some("eth1".to_owned()),
        l2_segment_id: Some("seg-a".to_owned()),
        mtu: None,
        dhcp_mode: Some("external".to_owned()),
        migratable: true,
        role: Some("tenant".to_owned()),
    }
}

#[tokio::test]
async fn destination_pre_send_cancel_while_awaiting_receiver_rolls_back_safely() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-cancel-recv").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-cancel-recv",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.adapter.park_next_migration_receive();
    h.adapter.park_next_migration_receive_ready();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(destination_entry).await });
    let receive_started = h.adapter.migration_receive_started.notified();
    let ready_started = h.adapter.migration_receive_ready_started.notified();
    tokio::time::timeout(Duration::from_secs(5), async {
        receive_started.await;
        ready_started.await;
    })
    .await
    .expect("receiver handshake should start and park");
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-cancel-recv"));
    let receive_finished = h.adapter.migration_receive_finished.notified();

    h.authority
        .submit(cancel_submission(
            "m-cancel-recv",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("cancellation must interrupt the awaiting receiver")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationPreconditionFailed));
    tokio::time::timeout(Duration::from_secs(5), receive_finished)
        .await
        .expect("standby deletion must terminate the spawned receive task without aborting it");

    let record = h.record("m-cancel-recv", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(record.receiver_ready_at.is_none());
    assert!(record.receive_started_at.is_none());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(!h.adapter.vms.lock().unwrap().contains_key("vm-cancel-recv"));
    let calls = h.controller_calls();
    assert!(calls.iter().any(|line| line == "detach:vol-0"), "{calls:?}");
    assert!(calls.iter().any(|line| line == "close:vol-0"), "{calls:?}");
    assert_eq!(h.controller.standby_open_calls.lock().unwrap().len(), 1);
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-cancel-recv").unwrap(),
            MigrationRole::Destination,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(h
        .authority
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .is_none());
    h.finish().await;
}

#[tokio::test]
async fn destination_cancel_between_receiver_ready_and_receive_start_parks_needs_attention_without_cleanup(
) {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-cancel-ready").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-cancel-ready",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.adapter.park_next_migration_receive();
    let (ready_reached, ready_release) = h.runtime.debug_park_after_migration_receiver_ready();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(destination_entry).await });
    let receive_started = h.adapter.migration_receive_started.notified();
    tokio::time::timeout(Duration::from_secs(5), async {
        ready_reached.notified().await;
        receive_started.await;
    })
    .await
    .expect("destination should park after durable receiver_ready_at with receive task alive");

    let record = h
        .record("m-dst-cancel-ready", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Prepared);
    assert!(record.receiver_ready_at.is_some());
    assert!(record.receive_started_at.is_none());
    assert!(record.receive_completed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-cancel-ready"));
    assert_eq!(h.controller.standby_open_calls.lock().unwrap().len(), 1);

    // Cancel in the exact durable receiver_ready_at -> receive_started_at
    // window: readiness is already the ACK after which CP may dispatch source.
    h.authority
        .submit(cancel_submission(
            "m-dst-cancel-ready",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    ready_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("receiver-ready-window cancellation must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));

    let record = h
        .record("m-dst-cancel-ready", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.receiver_ready_at.is_some());
    assert!(record.receive_started_at.is_none());
    assert!(record.receive_completed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-cancel-ready"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "receiver-ready-window cancellation must not clean standby/release tickets: {calls:?}"
    );
    assert_eq!(h.controller.standby_open_calls.lock().unwrap().len(), 1);
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-dst-cancel-ready").unwrap(),
            MigrationRole::Destination,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::NeedsAttention)
    );
    assert!(h
        .authority
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .is_some());

    let finished = h.adapter.migration_receive_finished.notified();
    h.adapter.migration_receive_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), finished)
        .await
        .expect("released receive task should finish");
    h.finish().await;
}

#[tokio::test]
async fn destination_replay_after_receiver_ready_requires_attention_without_cleanup() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-ready-replay").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-ready-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let migration_id = MigrationId::new("m-dst-ready-replay").unwrap();
    let op_id = destination_entry.operation.id.clone();
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    let ready = h
        .authority
        .record_migration_receiver_ready(migration_id, op_id, None)
        .await
        .unwrap();
    assert!(ready.receiver_ready_at.is_some());
    assert!(ready.receive_started_at.is_none());
    h.adapter.seed_vm("vm-dst-ready-replay", "Created");
    h.authority
        .submit(cancel_submission(
            "m-dst-ready-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();

    // Restart/replay with only durable receiver_ready_at committed is already
    // past the pre-send boundary: fail closed without cleanup or a second
    // receive, and burn a pending cancellation as NeedsAttention.
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h
        .record("m-dst-ready-replay", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.receiver_ready_at.is_some());
    assert!(record.receive_started_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-ready-replay"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "receiver-ready replay must not clean standby/release tickets: {calls:?}"
    );
    assert!(h.migration_calls().is_empty());
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-dst-ready-replay").unwrap(),
            MigrationRole::Destination,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::NeedsAttention)
    );
    assert!(h
        .authority
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .is_some());
    h.finish().await;
}

#[tokio::test]
async fn destination_post_receive_start_definitive_error_parks_needs_attention_without_cleanup() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-fail").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    *h.adapter.migration_definitive_failure.lock().unwrap() = true;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-fail",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h.record("m-dst-fail", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.receive_started_at.is_some());
    assert!(record.receive_completed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst-fail"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "post-receive-start failure must not clean standby/release tickets: {calls:?}"
    );
    let migration_calls_before_replay = h.migration_calls().len();
    assert_eq!(migration_calls_before_replay, 2);

    // Replay preserves NeedsAttention/CutoverUnknown and performs no cleanup
    // or second receive.
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst-fail"));
    assert_eq!(h.migration_calls().len(), migration_calls_before_replay);
    let record = h.record("m-dst-fail", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    h.finish().await;
}

#[tokio::test]
async fn destination_post_receive_start_cancellation_parks_needs_attention_without_cleanup() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-cancel-post").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-cancel-post",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.adapter.park_next_migration_receive();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(destination_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_receive_started.notified(),
    )
    .await
    .expect("receive should start and park");
    let mut record = h
        .record("m-dst-cancel-post", MigrationRole::Destination)
        .await;
    for _ in 0..500 {
        if record.receive_started_at.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        record = h
            .record("m-dst-cancel-post", MigrationRole::Destination)
            .await;
    }
    assert!(record.receive_started_at.is_some());
    assert_eq!(record.local_phase, MigrationPhase::Transferring);

    h.authority
        .submit(cancel_submission(
            "m-dst-cancel-post",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("post-receive-start cancellation must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));
    let record = h
        .record("m-dst-cancel-post", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.receive_started_at.is_some());
    assert!(record.receive_completed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-cancel-post"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "post-receive-start cancellation must not clean standby/release tickets: {calls:?}"
    );
    let cancel_op = OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new("m-dst-cancel-post").unwrap(),
            MigrationRole::Destination,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap();
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::NeedsAttention)
    );
    let finished = h.adapter.migration_receive_finished.notified();
    h.adapter.migration_receive_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), finished)
        .await
        .expect("released receive task should finish");
    h.finish().await;
}

#[tokio::test]
async fn migration_preflight_refuses_read_only_memory_and_network_before_effects() {
    let h = MigrationHarness::new().await;

    let mut source_read_only = migration_definition("vm-src-ro");
    source_read_only.storage[0].read_only = true;
    let vm_id = h.create_running_source_with(source_read_only).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-ro",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationVolumeReadOnly
    );
    let record = h.record("m-src-ro", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_VOLUME_READ_ONLY")
    );
    assert!(record.send_invoked_at.is_none());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(h.migration_calls().is_empty());

    let mut source_memory = migration_definition("vm-src-mem");
    source_memory.hypervisor_tuning = None;
    let vm_id = h.create_running_source_with(source_memory).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-mem",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationMemoryNotShared
    );
    let record = h.record("m-src-mem", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_MEMORY_NOT_SHARED")
    );
    assert!(record.send_invoked_at.is_none());
    assert!(!record.active);
    assert!(h.migration_calls().is_empty());

    let mut source_network = migration_definition("vm-src-net");
    source_network.networks = vec![migration_network(None)];
    let vm_id = h.create_running_source_with(source_network).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-net",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationUnsupportedNetwork
    );
    let record = h.record("m-src-net", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_UNSUPPORTED_NETWORK")
    );
    assert!(record.send_invoked_at.is_none());
    assert!(!record.active);
    assert!(h.migration_calls().is_empty());

    let mut destination_read_only = migration_definition("vm-dst-ro");
    destination_read_only.storage[0].read_only = true;
    let vm_id = h.create_destination_vm_with(destination_read_only).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-ro",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationVolumeReadOnly
    );
    let record = h.record("m-dst-ro", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_VOLUME_READ_ONLY")
    );
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(!h.adapter.vms.lock().unwrap().contains_key("vm-dst-ro"));

    let mut destination_memory = migration_definition("vm-dst-mem");
    destination_memory.hypervisor_tuning = Some(HypervisorTuning {
        memory_shared: Some(false),
        memory_hugepages: Some(false),
        ..HypervisorTuning::default()
    });
    let vm_id = h.create_destination_vm_with(destination_memory).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-mem",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationMemoryNotShared
    );
    let record = h.record("m-dst-mem", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_MEMORY_NOT_SHARED")
    );
    assert!(!record.active);
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());

    let mut destination_network = migration_definition("vm-dst-net");
    destination_network.networks = vec![migration_network(Some(NetworkAttachmentL2 {
        migratable: false,
        dhcp_mode: Some("none".to_owned()),
        l2_segment_id: Some("seg-a".to_owned()),
        uplink_iface: Some("eth1".to_owned()),
        ..NetworkAttachmentL2::default()
    }))];
    let vm_id = h.create_destination_vm_with(destination_network).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-net",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationUnsupportedNetwork
    );
    let record = h.record("m-dst-net", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_UNSUPPORTED_NETWORK")
    );
    assert!(!record.active);
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(!h.adapter.vms.lock().unwrap().contains_key("vm-dst-net"));

    let mut destination_dhcp = migration_definition("vm-dst-dhcp");
    destination_dhcp.networks = vec![migration_network(Some(NetworkAttachmentL2 {
        dhcp_mode: None,
        ..valid_l2()
    }))];
    let vm_id = h.create_destination_vm_with(destination_dhcp).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-dhcp",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationUnsupportedNetwork
    );
    let record = h.record("m-dst-dhcp", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_UNSUPPORTED_NETWORK")
    );
    assert!(!record.active);
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    h.finish().await;
}

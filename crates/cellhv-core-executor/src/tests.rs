use super::*;
use cellhv_core_operations::{AuthorityActor, MutationCommand, OperationService, SubmitMutation};
use cellhv_core_store::CoreStore;
use cellhv_core_types::{
    BootSpec, ComputeSpec, IdempotencyKey, ObservedPowerState, Operation, OperationKind,
    OperationRequestMetadata, OperationStatus, RequestedPowerState, ResourceVersion, VmDefinition,
    VolumeId,
};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    _dir: tempfile::TempDir,
    authority: cellhv_core_operations::AuthorityHandle,
    execution: ExecutionHandle,
    join: cellhv_core_operations::AuthorityActorJoin,
}
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = CoreStore::create_new(&dir.path().join("core.db")).unwrap();
    let (authority, execution, join) =
        AuthorityActor::spawn_with_execution(OperationService::new(store), 32).unwrap();
    Fixture {
        _dir: dir,
        authority,
        execution,
        join,
    }
}
fn submit(vm: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::ONE),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::CreateVm {
            definition: VmDefinition {
                balloon: None,
                id: VmId::new(vm).unwrap(),

                display_name: None,
                description: None,
                labels: std::collections::BTreeMap::new(),
                name: vm.into(),
                boot: BootSpec::new("/kernel").unwrap(),
                compute: ComputeSpec::new(1, 128).unwrap(),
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
            },
        },
    }
}
async fn stop(f: Fixture) {
    f.authority.shutdown().await.unwrap();
    f.join.join().await.unwrap();
}
fn submit_start(vm: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::ONE),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::StartVm {
            vm_id: VmId::new(vm).unwrap(),
        },
    }
}

fn submit_start_version(vm: &str, op: &str, expected_version: u64) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::new(expected_version).unwrap()),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::StartVm {
            vm_id: VmId::new(vm).unwrap(),
        },
    }
}
fn submit_update(
    vm: &str,
    op: &str,
    expected_version: u64,
    vcpus: u32,
    memory_bytes: u64,
) -> SubmitMutation {
    let expected = ResourceVersion::new(expected_version).unwrap();
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(expected),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::UpdateVm {
            definition: VmDefinition {
                balloon: None,
                id: VmId::new(vm).unwrap(),

                display_name: None,
                description: None,
                labels: std::collections::BTreeMap::new(),
                name: vm.into(),
                boot: BootSpec::new("/kernel").unwrap(),
                compute: ComputeSpec::new(vcpus, memory_bytes).unwrap(),
                storage: vec![],
                networks: vec![],
                requested_power_state: RequestedPowerState::Stopped,
                observed_power_state: ObservedPowerState::Unknown,
                resource_version: expected.next().unwrap(),
                cloud_init_userdata: None,
                hypervisor_tuning: None,
                vsock: None,
                platform: None,
                media: Vec::new(),
                boot_order: Vec::new(),
            },
        },
    }
}
struct Counting {
    calls: AtomicUsize,
    result: Option<serde_json::Value>,
}
#[async_trait]
impl CoreVmRuntime for Counting {
    async fn execute(
        &self,
        _: OperationJournalEntry,
    ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.result.clone())
    }
}
fn fixed(value: &str) -> TokenFactory {
    let token = AttemptToken::new(value).unwrap();
    Arc::new(move || token.clone())
}

#[tokio::test]
async fn replay_quarantines_later_same_vm_work() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("two").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("two").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: VmId::new("a").unwrap(),
            },
        })
        .await
        .unwrap();
    f.execution
        .claim_attempt(
            OperationId::new("one").unwrap(),
            AttemptToken::new("token").unwrap(),
        )
        .await
        .unwrap();
    // Production startup durably marks running operations as
    // restart-interrupted before the executor can claim.
    f.execution.classify_restart_interrupted().await.unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start_with_token_factory(
        f.execution.clone(),
        runtime.clone(),
        1,
        2,
        fixed("token"),
    )
    .unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(
        scan.inspect_required,
        vec![OperationId::new("one").unwrap()]
    );
    assert_eq!(scan.quarantined, vec![OperationId::new("two").unwrap()]);
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 0);
    stop(f).await;
}

#[tokio::test]
async fn claim_ambiguity_quarantines_queued_successor() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("two").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("two").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: VmId::new("a").unwrap(),
            },
        })
        .await
        .unwrap();
    f.execution
        .claim_attempt(
            OperationId::new("one").unwrap(),
            AttemptToken::new("other").unwrap(),
        )
        .await
        .unwrap();
    // Production startup durably marks running operations as
    // restart-interrupted before the executor can claim.
    f.execution.classify_restart_interrupted().await.unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start_with_token_factory(
        f.execution.clone(),
        runtime.clone(),
        1,
        2,
        fixed("token"),
    )
    .unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.inspect_required.len(), 1);
    assert_eq!(scan.quarantined.len(), 1);
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 0);
    stop(f).await;
}

#[tokio::test]
async fn invalid_result_is_not_finished_and_quarantines_vm() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::Value::String("not-object".into())),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime, 1, 1).unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.failures[0].code, ExecutionFailureCode::ResultInvalid);
    assert_eq!(
        f.execution.restart_operations().await.unwrap()[0].disposition,
        RestartDisposition::InspectRequired
    );
    stop(f).await;
}

#[tokio::test]
async fn restart_mid_clone_never_reaches_the_runtime() {
    // E04 restart safety: a clone claimed (Running) when the agent died may
    // have partially written the target. Restart classification must surface
    // it as `InspectRequired` and the executor must never hand it to the
    // runtime, which is asserted here with a runtime that would count calls.
    let f = fixture();
    let operation_id = OperationId::new("op-restart-clone").unwrap();
    let target = VolumeId::new("vol-restart-dst").unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: operation_id.clone(),
            idempotency_scope: "e04-restart".into(),
            idempotency_key: IdempotencyKey::new("op-restart-clone").unwrap(),
            expected_vm_version: None,
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "op-restart-clone".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: Some(1),
            },
            command: MutationCommand::CloneVolume {
                source_volume_id: VolumeId::new("vol-restart-src").unwrap(),
                target_volume_id: target.clone(),
                snapshot_name: target.as_str().to_string(),
                source_generation: ResourceVersion::ONE,
            },
        })
        .await
        .expect("clone must journal");

    // The dead agent's attempt claimed the clone, then the process died
    // mid-copy. Production startup marks it in doubt.
    f.execution
        .claim_attempt(
            operation_id.clone(),
            AttemptToken::new("dead-attempt").unwrap(),
        )
        .await
        .expect("claim");
    f.execution
        .classify_restart_interrupted()
        .await
        .expect("classify");

    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor =
        JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).expect("executor");
    let report = executor.scan_ready().await.expect("scan");
    assert_eq!(
        report.inspect_required,
        vec![operation_id],
        "a mid-copy clone must be surfaced for inspection"
    );
    assert!(
        report.scheduled.is_empty(),
        "an in-doubt copy must never be retried automatically"
    );
    assert_eq!(
        runtime.calls.load(Ordering::SeqCst),
        0,
        "the runtime must not run any storage effect"
    );
    executor.shutdown().await.expect("executor shutdown");
    stop(f).await;
}

#[test]
fn results_and_runtime_errors_are_publicly_bounded() {
    assert!(valid_result(&Some(serde_json::json!({"ok": true}))));
    assert!(!valid_result(&Some(serde_json::json!([1, 2]))));
    assert_eq!(
        RuntimeFailure::Internal.into_json(),
        serde_json::json!({"code":"INTERNAL"})
    );
    assert_eq!(
        RuntimeFailure::ResourceExhausted.into_json(),
        serde_json::json!({"code":"RESOURCE_EXHAUSTED"})
    );
    assert_eq!(
        RuntimeFailure::BootDidNotExecute.into_json(),
        serde_json::json!({"code":"BOOT_DID_NOT_EXECUTE"})
    );
    assert_eq!(
        RuntimeFailure::BootArtifactMissingEsp.into_json(),
        serde_json::json!({"code":"BOOT_ARTIFACT_MISSING_ESP"})
    );
    assert_eq!(
        RuntimeFailure::BootArtifactProbeFailed.into_json(),
        serde_json::json!({"code":"BOOT_ARTIFACT_PROBE_FAILED"})
    );
    assert_ne!(
        RuntimeFailure::ResourceExhausted.into_json(),
        serde_json::json!({"code":"RUNTIME_UNAVAILABLE"})
    );
}

#[test]
fn inject_nmi_runtime_failure_codes_are_publicly_bounded() {
    for (failure, code) in [
        (
            RuntimeFailure::InjectNmiVmNotRunning,
            "INJECT_NMI_VM_NOT_RUNNING",
        ),
        (
            RuntimeFailure::InjectNmiVmStateUnobserved,
            "INJECT_NMI_VM_STATE_UNOBSERVED",
        ),
        (
            RuntimeFailure::InjectNmiVmNotFound,
            "INJECT_NMI_VM_NOT_FOUND",
        ),
    ] {
        assert_eq!(failure.code(), code);
        assert_eq!(failure.into_json(), serde_json::json!({"code": code}));
    }
}

struct Blocking {
    entered: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
    calls: AtomicUsize,
}
#[async_trait]
impl CoreVmRuntime for Blocking {
    async fn execute(
        &self,
        _: OperationJournalEntry,
    ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.release.acquire().await.unwrap().forget();
        Ok(Some(serde_json::json!({"ok":true})))
    }
}

#[tokio::test]
async fn success_claim_is_durable_before_effect_and_terminal_afterward() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    struct Inspect {
        authority: cellhv_core_operations::AuthorityHandle,
    }
    #[async_trait]
    impl CoreVmRuntime for Inspect {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            assert_eq!(
                self.authority
                    .operation(op.operation.id)
                    .await
                    .unwrap()
                    .operation
                    .status,
                cellhv_core_types::OperationStatus::Running
            );
            Ok(Some(serde_json::json!({"ok":true})))
        }
    }
    let executor = JournalExecutor::start(
        f.execution.clone(),
        Arc::new(Inspect {
            authority: f.authority.clone(),
        }),
        1,
        1,
    )
    .unwrap();
    executor.scan_ready().await.unwrap();
    assert_eq!(executor.shutdown().await.unwrap().completed, 1);
    assert_eq!(
        f.authority
            .operation(OperationId::new("one").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    stop(f).await;
}

#[tokio::test]
async fn capacity_is_exact_total_admission_not_channel_plus_pending() {
    let f = fixture();
    for n in 0..3 {
        f.authority
            .submit(submit(&format!("v{n}"), &format!("o{n}")))
            .await
            .unwrap();
    }
    let runtime = Arc::new(Blocking {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 2);
    assert!(scan.capacity_reached);
    runtime.entered.notified().await;
    runtime.release.add_permits(2);
    assert_eq!(executor.shutdown().await.unwrap().completed, 2);
    assert_eq!(
        f.authority
            .operation(OperationId::new("o2").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Accepted
    );
    stop(f).await;
}

#[tokio::test]
async fn abort_leaves_claimed_inspect_required_and_queued_accepted() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority.submit(submit("b", "two")).await.unwrap();
    let runtime = Arc::new(Blocking {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    runtime.entered.notified().await;
    executor.abort().await.unwrap();
    // A restart classifies the aborted (still-running) claim as
    // InspectRequired before the next executor can claim.
    f.execution.classify_restart_interrupted().await.unwrap();
    let restart = f.execution.restart_operations().await.unwrap();
    assert_eq!(
        restart
            .iter()
            .filter(|x| x.disposition == RestartDisposition::InspectRequired)
            .count(),
        1
    );
    assert_eq!(
        restart
            .iter()
            .filter(|x| x.disposition == RestartDisposition::Ready)
            .count(),
        1
    );
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    stop(f).await;
}

#[tokio::test]
async fn finish_ambiguity_does_not_launch_same_vm_successor() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("two").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("two").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: VmId::new("a").unwrap(),
            },
        })
        .await
        .unwrap();
    let runtime = Arc::new(Blocking {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    runtime.entered.notified().await;
    f.authority.shutdown().await.unwrap();
    runtime.release.add_permits(1);
    let report = executor.shutdown().await.unwrap();
    assert_eq!(
        report.failures[0].code,
        ExecutionFailureCode::FinishAmbiguous
    );
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    f.join.join().await.unwrap();
}

#[tokio::test]
async fn durable_scan_order_is_stable_and_duplicate_scans_do_not_reorder() {
    let f = fixture();
    f.authority.submit(submit("a", "z-first")).await.unwrap();
    f.authority.submit(submit("b", "a-second")).await.unwrap();
    let expected: Vec<_> = f
        .execution
        .restart_operations()
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.entry.operation.id)
        .collect();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::json!({"ok":true})),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime, 1, 2).unwrap();
    let first = executor.scan_ready().await.unwrap();
    let second = executor.scan_ready().await.unwrap();
    assert_eq!(first.scheduled, expected);
    assert!(second.scheduled.is_empty());
    executor.shutdown().await.unwrap();
    stop(f).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panic_aborts_active_peer_and_never_launches_pending_work() {
    struct Mixed {
        barrier: tokio::sync::Barrier,
        hold: tokio::sync::Notify,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for Mixed {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.barrier.wait().await;
            if op.operation.id.as_str() == "one" {
                panic!("private panic payload");
            }
            self.hold.notified().await;
            Ok(None)
        }
    }
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority.submit(submit("b", "two")).await.unwrap();
    f.authority.submit(submit("c", "three")).await.unwrap();
    let runtime = Arc::new(Mixed {
        barrier: tokio::sync::Barrier::new(2),
        hold: tokio::sync::Notify::new(),
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 3).unwrap();
    executor.scan_ready().await.unwrap();
    let report = tokio::time::timeout(std::time::Duration::from_secs(1), executor.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(report
        .failures
        .iter()
        .any(|x| x.code == ExecutionFailureCode::TaskPanicked));
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
    // A restart classifies the panic-abandoned claims as InspectRequired.
    f.execution.classify_restart_interrupted().await.unwrap();
    let restart = f.execution.restart_operations().await.unwrap();
    assert_eq!(
        restart
            .iter()
            .filter(|x| x.disposition == RestartDisposition::InspectRequired)
            .count(),
        2
    );
    assert_eq!(
        restart
            .iter()
            .filter(|x| x.disposition == RestartDisposition::Ready)
            .count(),
        1
    );
    stop(f).await;
}

#[tokio::test]
async fn complete_snapshot_quarantines_before_capacity_admission() {
    let f = fixture();
    f.authority.submit(submit("a", "ready-a")).await.unwrap();
    f.authority.submit(submit("b", "ready-b")).await.unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("running-a").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("running-a").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: VmId::new("a").unwrap(),
            },
        })
        .await
        .unwrap();
    f.execution
        .claim_attempt(
            OperationId::new("running-a").unwrap(),
            AttemptToken::new("prior").unwrap(),
        )
        .await
        .unwrap();
    // Production startup durably marks running operations as
    // restart-interrupted before the executor can claim.
    f.execution.classify_restart_interrupted().await.unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::json!({"ok":true})),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 1).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![OperationId::new("ready-b").unwrap()]);
    assert_eq!(scan.quarantined, vec![OperationId::new("ready-a").unwrap()]);
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    stop(f).await;
}

#[tokio::test]
async fn concurrent_scans_admit_one_copy_without_false_quarantine() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::json!({"ok":true})),
    });
    let executor =
        Arc::new(JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 1).unwrap());
    let (a, b) = tokio::join!(executor.scan_ready(), executor.scan_ready());
    assert_eq!(a.unwrap().scheduled.len() + b.unwrap().scheduled.len(), 1);
    Arc::try_unwrap(executor)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    stop(f).await;
}

#[tokio::test]
async fn in_flight_operation_is_not_reclassified_inspect_required() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority.submit(submit_start("a", "two")).await.unwrap();
    let runtime = Arc::new(Blocking {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    let first = executor.scan_ready().await.unwrap();
    assert_eq!(first.scheduled.len(), 2);
    runtime.entered.notified().await;
    // While "one" is claimed and executing, the always-on poller must not
    // re-classify it as InspectRequired: doing so would quarantine VM "a" for
    // the process lifetime and drop the already-queued successor work.
    let second = executor.scan_ready().await.unwrap();
    assert!(second.inspect_required.is_empty());
    assert!(second.quarantined.is_empty());
    assert!(second.scheduled.is_empty());
    runtime.release.add_permits(2);
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.acquired, 2);
    assert_eq!(report.completed, 2);
    assert!(report.failures.is_empty());
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
    // Both operations are terminal: nothing is left inspect-required.
    assert!(f.execution.restart_operations().await.unwrap().is_empty());
    stop(f).await;
}

#[tokio::test]
async fn resolved_inspect_required_unquarantines_vm() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority.submit(submit_start("a", "two")).await.unwrap();
    f.execution
        .claim_attempt(
            OperationId::new("one").unwrap(),
            AttemptToken::new("prior").unwrap(),
        )
        .await
        .unwrap();
    // Resolution fails closed without the restart-interruption marker.
    assert!(f
        .authority
        .resolve_inspect_required(
            OperationId::new("one").unwrap(),
            true,
            "premature".to_owned()
        )
        .await
        .is_err());
    f.execution.classify_restart_interrupted().await.unwrap();
    // Classification is idempotent across crash-loop restarts.
    assert!(f
        .execution
        .classify_restart_interrupted()
        .await
        .unwrap()
        .is_empty());
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::json!({"ok":true})),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    let blocked = executor.scan_ready().await.unwrap();
    assert_eq!(
        blocked.inspect_required,
        vec![OperationId::new("one").unwrap()]
    );
    assert_eq!(blocked.quarantined, vec![OperationId::new("two").unwrap()]);
    // Operator inspection resolves the stuck operation as Succeeded.
    let resolved = f
        .authority
        .resolve_inspect_required(
            OperationId::new("one").unwrap(),
            true,
            "operator verified".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(
        resolved.disposition,
        cellhv_core_operations::CompletionDisposition::Applied
    );
    assert_eq!(
        resolved.entry.operation.status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    // The next scan un-quarantines VM "a" and admits the successor.
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![OperationId::new("two").unwrap()]);
    assert!(scan.quarantined.is_empty());
    assert!(scan.inspect_required.is_empty());
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    // Resolving again with the same evidence is an idempotent replay.
    let replay = f
        .authority
        .resolve_inspect_required(
            OperationId::new("one").unwrap(),
            true,
            "operator verified".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(
        replay.disposition,
        cellhv_core_operations::CompletionDisposition::Replay
    );
    stop(f).await;
}

#[tokio::test]
async fn task_panic_is_fatal_and_sticky() {
    struct Panicking;
    #[async_trait]
    impl CoreVmRuntime for Panicking {
        async fn execute(
            &self,
            _: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            panic!("task panic payload");
        }
    }
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let executor = JournalExecutor::start(f.execution.clone(), Arc::new(Panicking), 1, 1).unwrap();
    executor.scan_ready().await.unwrap();
    // The fatal termination is surfaced by every later scan instead of
    // silently disabling the executor while the authority keeps accepting.
    let mut fatal = None;
    for _ in 0..500 {
        match executor.scan_ready().await {
            Err(ExecutorError::Fatal { fatality }) => {
                fatal = Some(fatality);
                break;
            }
            Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            Err(other) => panic!("expected fatal termination, got {other:?}"),
        }
    }
    let fatal = fatal.expect("executor did not report fatal termination");
    assert_eq!(fatal.code, ExecutionFailureCode::TaskPanicked);
    assert_eq!(fatal.operation_id, Some(OperationId::new("one").unwrap()));
    // Sticky: the executor never recovers within the process lifetime.
    assert!(matches!(
        executor.scan_ready().await,
        Err(ExecutorError::Fatal { .. })
    ));
    let report = executor.shutdown().await.unwrap();
    assert!(report
        .failures
        .iter()
        .any(|x| x.code == ExecutionFailureCode::TaskPanicked));
    stop(f).await;
}

async fn seed_live_compute_update_fixture(op: &str) -> (Fixture, OperationId, SubmitMutation) {
    let dir = tempfile::tempdir().unwrap();
    let store = CoreStore::create_new(&dir.path().join("core.db")).unwrap();
    let mut service = OperationService::new(store);
    service.set_compute_reservation_support(true);
    service.set_live_compute_update_support(true);
    let (authority, execution, join) = AuthorityActor::spawn_with_execution(service, 32).unwrap();
    let f = Fixture {
        _dir: dir,
        authority,
        execution,
        join,
    };
    let vm_id = VmId::new("live-vm").unwrap();
    let create_definition = VmDefinition {
        balloon: None,
        id: vm_id.clone(),
        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
        name: "live-vm".into(),
        boot: BootSpec::new("/kernel").unwrap(),
        compute: ComputeSpec::new_with_reservation(
            2,
            1024,
            None,
            None,
            Some(8),
            Some(4096),
            Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
        )
        .unwrap(),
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
    };
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("create-live-vm").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("create-live-vm").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-create-live-vm".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::CreateVm {
                definition: create_definition,
            },
        })
        .await
        .unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime, 1, 4).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    f.authority
        .persist_observed_vm_state(vm_id.clone(), ObservedPowerState::Running)
        .await
        .unwrap();
    let current = f.authority.vm(vm_id.clone()).await.unwrap();
    let start_version = current.resource_version;
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("start-live-vm").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("start-live-vm").unwrap(),
            expected_vm_version: Some(start_version),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-start-live-vm".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: vm_id.clone(),
            },
        })
        .await
        .unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime, 1, 4).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    let current = f.authority.vm(vm_id).await.unwrap();
    let mut growth = current.clone();
    growth.resource_version = current.resource_version.next().unwrap();
    growth.compute = ComputeSpec::new_with_reservation(
        4,
        2048,
        None,
        None,
        Some(8),
        Some(4096),
        Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
    )
    .unwrap();
    let operation_id = OperationId::new(op).unwrap();
    let update_submission = SubmitMutation {
        operation_id: operation_id.clone(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(current.resource_version),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: format!("external-{op}"),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::UpdateVm { definition: growth },
    };
    f.authority.submit(update_submission.clone()).await.unwrap();
    (f, operation_id, update_submission)
}

#[tokio::test]
async fn b4_2_executor_rechecks_live_gate_and_runtime_support_under_claim() {
    struct LiveGateRuntime {
        calls: AtomicUsize,
        support: bool,
    }
    #[async_trait]
    impl CoreVmRuntime for LiveGateRuntime {
        async fn execute(
            &self,
            _: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }
        fn live_compute_update_support(&self) -> bool {
            self.support
        }
    }

    // 1. Default-off executor gate refuses terminally before runtime dispatch.
    let (f, op_id, _) = seed_live_compute_update_fixture("live-update-gated").await;
    let runtime = Arc::new(LiveGateRuntime {
        calls: AtomicUsize::new(0),
        support: true,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    assert!(!executor.live_compute_update_support());
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![op_id.clone()]);
    executor.shutdown().await.unwrap();
    assert_eq!(
        runtime.calls.load(Ordering::SeqCst),
        0,
        "default-off executor gate must not dispatch to runtime"
    );
    let entry = f.authority.operation(op_id).await.unwrap();
    assert_eq!(entry.operation.status, OperationStatus::Unsupported);
    assert_eq!(
        entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN")
    );
    stop(f).await;

    // 2. Enabled executor gate still refuses when runtime support is unproven.
    let (f, op_id, _) = seed_live_compute_update_fixture("live-update-runtime-unproven").await;
    let runtime = Arc::new(LiveGateRuntime {
        calls: AtomicUsize::new(0),
        support: false,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.set_live_compute_update_support(true);
    assert!(executor.live_compute_update_support());
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(
        runtime.calls.load(Ordering::SeqCst),
        0,
        "unproven runtime support must not dispatch to runtime"
    );
    let entry = f.authority.operation(op_id).await.unwrap();
    assert_eq!(entry.operation.status, OperationStatus::Unsupported);
    assert_eq!(
        entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN")
    );
    stop(f).await;

    // 3. Both gates proven: runtime executes and succeeds.
    let (f, op_id, _) = seed_live_compute_update_fixture("live-update-allowed").await;
    let runtime = Arc::new(LiveGateRuntime {
        calls: AtomicUsize::new(0),
        support: true,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.set_live_compute_update_support(true);
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    let entry = f.authority.operation(op_id).await.unwrap();
    assert_eq!(entry.operation.status, OperationStatus::Succeeded);
    stop(f).await;
}

#[tokio::test]
async fn b4_2_executor_partial_live_compute_is_inspectable_retryable_and_only_converged_succeeds() {
    struct PartialThenConvergedRuntime {
        calls: AtomicUsize,
        authority: cellhv_core_operations::AuthorityHandle,
    }
    #[async_trait]
    impl CoreVmRuntime for PartialThenConvergedRuntime {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let operation_id = entry.operation.id.clone();
            let attempt = entry.operation.attempt_count.max(1);
            let targets = cellhv_core_types::LiveComputeResultTargets {
                cpu: Some(4),
                memory: Some(2048),
            };
            if call == 0 {
                let confirmed = vec![cellhv_core_types::LiveComputeDimension::Cpu];
                let event_id = cellhv_core_types::live_compute_result_event_id(
                    operation_id.as_str(),
                    cellhv_core_types::LiveComputeResultPhase::Partial,
                    &confirmed,
                    &targets,
                    attempt,
                );
                self.authority
                    .append_operation_event(
                        operation_id,
                        event_id,
                        cellhv_core_types::LIVE_COMPUTE_RESULT_KIND.to_owned(),
                        serde_json::json!({
                            "schema_version": 1,
                            "phase": "partial",
                            "confirmed_dimensions": ["cpu"],
                            "targets": {"cpu": 4, "memory": 2048},
                            "attempt": attempt,
                            "error_code": "LIVE_COMPUTE_UPDATE_PARTIAL",
                        }),
                    )
                    .await
                    .unwrap();
                Err(RuntimeFailure::LiveComputeUpdatePartial)
            } else {
                let confirmed = vec![
                    cellhv_core_types::LiveComputeDimension::Cpu,
                    cellhv_core_types::LiveComputeDimension::Memory,
                ];
                let event_id = cellhv_core_types::live_compute_result_event_id(
                    operation_id.as_str(),
                    cellhv_core_types::LiveComputeResultPhase::Converged,
                    &confirmed,
                    &targets,
                    attempt,
                );
                self.authority
                    .append_operation_event(
                        operation_id,
                        event_id,
                        cellhv_core_types::LIVE_COMPUTE_RESULT_KIND.to_owned(),
                        serde_json::json!({
                            "schema_version": 1,
                            "phase": "converged",
                            "confirmed_dimensions": ["cpu", "memory"],
                            "targets": {"cpu": 4, "memory": 2048},
                            "attempt": attempt,
                        }),
                    )
                    .await
                    .unwrap();
                Ok(None)
            }
        }
        fn live_compute_update_support(&self) -> bool {
            true
        }
    }

    let (f, op_id, update_submission) =
        seed_live_compute_update_fixture("live-update-partial-retry").await;
    let vm_subject = OperationSubject::Vm(VmId::new("live-vm").unwrap());
    let runtime = Arc::new(PartialThenConvergedRuntime {
        calls: AtomicUsize::new(0),
        authority: f.authority.clone(),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.set_live_compute_update_support(true);
    let first_scan = executor.scan_ready().await.unwrap();
    assert_eq!(first_scan.scheduled, vec![op_id.clone()]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if f.authority
            .operation(op_id.clone())
            .await
            .unwrap()
            .recovery_assessment
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "partial live-compute operation was never abandoned/marked InspectRequired"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let failure_events = executor.drain_failure_events();
    assert!(
        failure_events.iter().any(|failure| {
            failure.code == ExecutionFailureCode::RuntimeLiveComputePartial
                && failure.operation_id.as_ref() == Some(&op_id)
        }),
        "partial outcome must be reported as a non-terminal failure: {failure_events:?}"
    );
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);

    let entry = f.authority.operation(op_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.status,
        OperationStatus::Running,
        "partial live-compute must remain non-terminal and inspectable, not Failed"
    );
    assert!(entry.error.is_none());
    assert!(executor.quarantined.contains(&vm_subject));
    let restarts = f.execution.restart_operations().await.unwrap();
    let restart = restarts
        .iter()
        .find(|restart| restart.entry.operation.id == op_id)
        .expect("partial operation must be visible in restart/inspect snapshot");
    assert_eq!(restart.disposition, RestartDisposition::InspectRequired);
    assert!(!restart.rearmed);
    let assessment = restart
        .recovery_assessment
        .as_ref()
        .expect("abandonment marker must be durable");
    assert_eq!(
        assessment.classification,
        cellhv_core_store::RecoveryClassification::ExitedOwned
    );
    assert_eq!(
        assessment.disposition,
        cellhv_core_store::RecoveryDisposition::ExitedPendingPolicy
    );
    let events = f
        .authority
        .list_operation_events(op_id.clone())
        .await
        .unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event.kind == "operation.failed" || event.kind == "operation.succeeded"),
        "partial result must not be terminalized: {events:?}"
    );

    // A scan before retry reports the operation InspectRequired and must not
    // dispatch it again or consume its lock.
    let inspect_scan = executor.scan_ready().await.unwrap();
    assert!(inspect_scan.inspect_required.contains(&op_id));
    assert!(inspect_scan.scheduled.is_empty());
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);

    // Conflicting/same-desired new UpdateVm operations are refused while the
    // non-terminal live-compute operation is unresolved, naming its id.
    let current = f.authority.vm(VmId::new("live-vm").unwrap()).await.unwrap();
    let conflict_op = OperationId::new("live-update-conflict-during-partial").unwrap();
    let mut conflict = current.clone();
    conflict.resource_version = current.resource_version.next().unwrap();
    conflict.compute = ComputeSpec::new_with_reservation(
        5,
        2048,
        None,
        None,
        Some(8),
        Some(4096),
        Some(cellhv_core_types::MemoryHotplugMethod::Acpi),
    )
    .unwrap();
    let conflict_error = f
        .authority
        .submit(SubmitMutation {
            operation_id: conflict_op.clone(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("live-update-conflict-during-partial").unwrap(),
            expected_vm_version: Some(current.resource_version),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-conflict-during-partial".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::UpdateVm {
                definition: conflict,
            },
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            conflict_error,
            cellhv_core_operations::AuthorityActorError::Service(
                cellhv_core_operations::OperationServiceError::Refused { ref code, ref reason }
            ) if code == cellhv_core_types::LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS
                && reason.contains(op_id.as_str())
        ),
        "conflicting UpdateVm must be refused naming unresolved op: {conflict_error:?}"
    );
    assert!(f.authority.operation(conflict_op).await.is_err());

    // Explicit same-operation retry re-arms only this operation and releases
    // the failure quarantine; no new operation id/idempotency key is needed.
    let rearmed = f.authority.submit(update_submission).await.unwrap();
    assert_eq!(
        rearmed.disposition,
        cellhv_core_operations::Acceptance::Replay
    );
    assert_eq!(rearmed.operation.id, op_id);
    assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
    assert_eq!(rearmed.operation.attempt_count, 0);
    let rearmed_restarts = f.execution.restart_operations().await.unwrap();
    let rearmed_restart = rearmed_restarts
        .iter()
        .find(|restart| restart.entry.operation.id == op_id)
        .expect("rearmed operation must be restart-visible");
    assert_eq!(rearmed_restart.disposition, RestartDisposition::Ready);
    assert!(rearmed_restart.rearmed);

    let retry_scan = executor.scan_ready().await.unwrap();
    assert_eq!(retry_scan.scheduled, vec![op_id.clone()]);
    assert!(retry_scan.quarantined.is_empty());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let completed = f.authority.operation(op_id.clone()).await.unwrap();
        if completed.operation.status == OperationStatus::Succeeded {
            assert!(completed.error.is_none());
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "retried live-compute operation never reached terminal success"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
    let completed = f.authority.operation(op_id.clone()).await.unwrap();
    assert_eq!(completed.operation.status, OperationStatus::Succeeded);
    assert!(completed.error.is_none());
    assert!(
        !executor.quarantined.contains(&vm_subject),
        "explicit retry must release the failure quarantine and leave it released after convergence"
    );
    let events = f.authority.list_operation_events(op_id).await.unwrap();
    let live_phases: Vec<&str> = events
        .iter()
        .filter(|event| event.kind == cellhv_core_types::LIVE_COMPUTE_RESULT_KIND)
        .map(|event| event.payload["phase"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(live_phases, vec!["partial", "converged"]);
    assert!(events.iter().any(|event| event.kind == "operation.rearmed"));
    assert_eq!(
        events.last().map(|event| event.kind.as_str()),
        Some("operation.succeeded")
    );
    executor.shutdown().await.unwrap();
    stop(f).await;
}

async fn wait_for_recovery_revision(f: &Fixture, op_id: &OperationId, revision: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let entry = f.authority.operation(op_id.clone()).await.unwrap();
        if entry
            .recovery_assessment
            .as_ref()
            .map(|assessment| assessment.revision)
            == Some(revision)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "operation {op_id} never reached recovery assessment revision {revision}: {entry:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn b4_2_partial_retry_gate_withdrawal_and_preflight_refusal_stay_retryable() {
    struct PartialRefusalThenConvergedRuntime {
        calls: AtomicUsize,
        authority: cellhv_core_operations::AuthorityHandle,
    }
    #[async_trait]
    impl CoreVmRuntime for PartialRefusalThenConvergedRuntime {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let operation_id = entry.operation.id.clone();
            let attempt = entry.operation.attempt_count.max(1);
            let targets = cellhv_core_types::LiveComputeResultTargets {
                cpu: Some(4),
                memory: Some(2048),
            };
            match call {
                0 => {
                    let confirmed = vec![cellhv_core_types::LiveComputeDimension::Cpu];
                    let event_id = cellhv_core_types::live_compute_result_event_id(
                        operation_id.as_str(),
                        cellhv_core_types::LiveComputeResultPhase::Partial,
                        &confirmed,
                        &targets,
                        attempt,
                    );
                    self.authority
                        .append_operation_event(
                            operation_id,
                            event_id,
                            cellhv_core_types::LIVE_COMPUTE_RESULT_KIND.to_owned(),
                            serde_json::json!({
                                "schema_version": 1,
                                "phase": "partial",
                                "confirmed_dimensions": ["cpu"],
                                "targets": {"cpu": 4, "memory": 2048},
                                "attempt": attempt,
                                "error_code": "LIVE_COMPUTE_UPDATE_PARTIAL",
                            }),
                        )
                        .await
                        .unwrap();
                    Err(RuntimeFailure::LiveComputeUpdatePartial)
                }
                1 => Err(RuntimeFailure::LiveComputeUpdateGranularityUnproven),
                _ => {
                    let confirmed = vec![
                        cellhv_core_types::LiveComputeDimension::Cpu,
                        cellhv_core_types::LiveComputeDimension::Memory,
                    ];
                    let event_id = cellhv_core_types::live_compute_result_event_id(
                        operation_id.as_str(),
                        cellhv_core_types::LiveComputeResultPhase::Converged,
                        &confirmed,
                        &targets,
                        attempt,
                    );
                    self.authority
                        .append_operation_event(
                            operation_id,
                            event_id,
                            cellhv_core_types::LIVE_COMPUTE_RESULT_KIND.to_owned(),
                            serde_json::json!({
                                "schema_version": 1,
                                "phase": "converged",
                                "confirmed_dimensions": ["cpu", "memory"],
                                "targets": {"cpu": 4, "memory": 2048},
                                "attempt": attempt,
                            }),
                        )
                        .await
                        .unwrap();
                    Ok(None)
                }
            }
        }
        fn live_compute_update_support(&self) -> bool {
            true
        }
    }

    let (f, op_id, update_submission) =
        seed_live_compute_update_fixture("live-update-retry-deferred").await;
    let runtime = Arc::new(PartialRefusalThenConvergedRuntime {
        calls: AtomicUsize::new(0),
        authority: f.authority.clone(),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.set_live_compute_update_support(true);
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![op_id.clone()]);
    wait_for_recovery_revision(&f, &op_id, 1).await;
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    assert!(executor
        .drain_failure_events()
        .iter()
        .any(|failure| failure.code == ExecutionFailureCode::RuntimeLiveComputePartial));
    let partial_entry = f.authority.operation(op_id.clone()).await.unwrap();
    assert_eq!(partial_entry.operation.status, OperationStatus::Running);
    assert!(partial_entry.error.is_none());
    let inspect_scan = executor.scan_ready().await.unwrap();
    assert!(inspect_scan.inspect_required.contains(&op_id));
    assert!(inspect_scan.scheduled.is_empty());

    // Withdraw the executor live gate after partial progress. Same-operation
    // retry re-arms through the still-enabled operations gate, but the
    // executor must leave it non-terminal/InspectRequired instead of
    // terminalizing Unsupported and stranding the partial result event.
    executor.set_live_compute_update_support(false);
    let rearmed = f.authority.submit(update_submission.clone()).await.unwrap();
    assert_eq!(
        rearmed.disposition,
        cellhv_core_operations::Acceptance::Replay
    );
    assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
    assert_eq!(rearmed.operation.attempt_count, 0);
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![op_id.clone()]);
    wait_for_recovery_revision(&f, &op_id, 2).await;
    assert_eq!(
        runtime.calls.load(Ordering::SeqCst),
        1,
        "withdrawn gate must refuse before runtime dispatch"
    );
    let deferred_gate = executor.drain_failure_events();
    assert!(
        deferred_gate.iter().any(|failure| {
            failure.code == ExecutionFailureCode::RuntimeLiveComputeRetryDeferred
                && failure.operation_id.as_ref() == Some(&op_id)
        }),
        "gate-withdrawn retry must be deferred non-terminally: {deferred_gate:?}"
    );
    let gate_entry = f.authority.operation(op_id.clone()).await.unwrap();
    assert_eq!(gate_entry.operation.status, OperationStatus::Running);
    assert!(gate_entry.error.is_none());
    let gate_events = f
        .authority
        .list_operation_events(op_id.clone())
        .await
        .unwrap();
    assert!(
        !gate_events.iter().any(|event| matches!(
            event.kind.as_str(),
            "operation.failed" | "operation.unsupported" | "operation.succeeded"
        )),
        "gate withdrawal after partial progress must not terminalize: {gate_events:?}"
    );
    let deferred_gate_scan = executor.scan_ready().await.unwrap();
    assert!(deferred_gate_scan.inspect_required.contains(&op_id));
    assert!(deferred_gate_scan.scheduled.is_empty());

    // Restore the gate and retry again. A deterministic preflight refusal
    // (granularity proof unavailable) must likewise leave the prior partial
    // operation non-terminal/retryable rather than Failed.
    executor.set_live_compute_update_support(true);
    let rearmed = f.authority.submit(update_submission.clone()).await.unwrap();
    assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
    assert_eq!(rearmed.operation.attempt_count, 0);
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![op_id.clone()]);
    wait_for_recovery_revision(&f, &op_id, 3).await;
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
    let deferred_preflight = executor.drain_failure_events();
    assert!(
        deferred_preflight.iter().any(|failure| {
            failure.code == ExecutionFailureCode::RuntimeLiveComputeRetryDeferred
                && failure.operation_id.as_ref() == Some(&op_id)
        }),
        "deterministic preflight refusal after partial progress must be deferred: {deferred_preflight:?}"
    );
    let preflight_entry = f.authority.operation(op_id.clone()).await.unwrap();
    assert_eq!(preflight_entry.operation.status, OperationStatus::Running);
    assert!(preflight_entry.error.is_none());
    let preflight_events = f
        .authority
        .list_operation_events(op_id.clone())
        .await
        .unwrap();
    assert!(
        !preflight_events.iter().any(|event| matches!(
            event.kind.as_str(),
            "operation.failed" | "operation.unsupported" | "operation.succeeded"
        )),
        "deterministic preflight refusal after partial progress must not terminalize: {preflight_events:?}"
    );
    let deferred_preflight_scan = executor.scan_ready().await.unwrap();
    assert!(deferred_preflight_scan.inspect_required.contains(&op_id));
    assert!(deferred_preflight_scan.scheduled.is_empty());

    // With refusal conditions cleared, the same-operation retry converges and
    // terminates success instead of leaving a permanently unresolved block.
    let rearmed = f.authority.submit(update_submission).await.unwrap();
    assert_eq!(rearmed.operation.status, OperationStatus::Accepted);
    assert_eq!(rearmed.operation.attempt_count, 0);
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![op_id.clone()]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let completed = f.authority.operation(op_id.clone()).await.unwrap();
        if completed.operation.status == OperationStatus::Succeeded {
            assert!(completed.error.is_none());
            assert!(
                completed.recovery_assessment.is_none(),
                "pre-rearm assessments must remain historical after convergence"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "retried live-compute operation never converged: {completed:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 3);
    let events = f
        .authority
        .list_operation_events(op_id.clone())
        .await
        .unwrap();
    let phases: Vec<&str> = events
        .iter()
        .filter(|event| event.kind == cellhv_core_types::LIVE_COMPUTE_RESULT_KIND)
        .map(|event| event.payload["phase"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(phases, vec!["partial", "converged"]);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "operation.rearmed")
            .count(),
        3
    );
    assert_eq!(
        events.last().map(|event| event.kind.as_str()),
        Some("operation.succeeded")
    );
    executor.shutdown().await.unwrap();
    stop(f).await;
}

#[test]
fn reconcile_failures_releases_ready_only_when_rearmed() {
    let case = |disposition: RestartDisposition, rearmed: bool| {
        let state = QuarantineState::default();
        let op = OperationId::new("op").unwrap();
        let subject = OperationSubject::Vm(VmId::new("vm").unwrap());
        state.record_failure(subject.clone(), Some(op.clone()));
        let dispositions = HashMap::from([(op.clone(), disposition)]);
        let rearmed_operations = if rearmed {
            HashSet::from([op])
        } else {
            HashSet::new()
        };
        state.reconcile_failures(&dispositions, &HashMap::new(), &rearmed_operations);
        state.contains(&subject)
    };
    assert!(!case(RestartDisposition::Ready, true));
    assert!(case(RestartDisposition::Ready, false));
    assert!(case(RestartDisposition::InspectRequired, true));
    assert!(case(RestartDisposition::InspectRequired, false));
}

#[tokio::test]
async fn unsupported_runtime_outcome_is_persisted_as_unsupported() {
    struct Unsupported;
    #[async_trait]
    impl CoreVmRuntime for Unsupported {
        async fn execute(
            &self,
            _: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            Err(RuntimeFailure::Unsupported)
        }
    }
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let executor =
        JournalExecutor::start(f.execution.clone(), Arc::new(Unsupported), 1, 1).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(
        f.authority
            .operation(OperationId::new("one").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Unsupported
    );
    stop(f).await;
}

#[tokio::test]
async fn network_attachment_stopped_outcome_is_unsupported_with_exact_reason() {
    struct RunningVm;
    #[async_trait]
    impl CoreVmRuntime for RunningVm {
        async fn execute(
            &self,
            _: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            Err(RuntimeFailure::NetworkAttachmentRequiresStoppedVm)
        }
    }
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let executor = JournalExecutor::start(f.execution.clone(), Arc::new(RunningVm), 1, 1).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    let operation = f
        .authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    assert_eq!(
        operation.operation.status,
        cellhv_core_types::OperationStatus::Unsupported
    );
    assert_eq!(
        operation
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("UNSUPPORTED")
    );
    assert_eq!(
        operation
            .error
            .as_ref()
            .and_then(|error| error.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("stop the VM or wait for live NIC hot-plug")
    );
    stop(f).await;
}

/// #939: a copy-time capacity failure surfaces as the distinct
/// `RESOURCE_EXHAUSTED` terminal code — never the generic
/// `RUNTIME_UNAVAILABLE` that `BackendUnavailable`/transport failures use.
/// This is the last hop: the runtime maps the typed stord class to
/// `RuntimeFailure::ResourceExhausted`, and the executor persists it verbatim.
#[tokio::test]
async fn resource_exhausted_runtime_outcome_is_persisted_as_resource_exhausted() {
    struct Exhausted;
    #[async_trait]
    impl CoreVmRuntime for Exhausted {
        async fn execute(
            &self,
            _: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            Err(RuntimeFailure::ResourceExhausted)
        }
    }
    let f = fixture();
    f.authority
        .submit(submit_snapshot_volume("vol-a", "snap-exhausted"))
        .await
        .unwrap();
    let executor = JournalExecutor::start(f.execution.clone(), Arc::new(Exhausted), 1, 1).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    let operation = f
        .authority
        .operation(OperationId::new("snap-exhausted").unwrap())
        .await
        .unwrap();
    assert_eq!(
        operation.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );
    assert_eq!(
        operation
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("RESOURCE_EXHAUSTED")
    );
    assert_ne!(
        operation
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("RUNTIME_UNAVAILABLE")
    );
    stop(f).await;
}

/// #Row7: an update whose post-side-effect outcome is ambiguous must never be
/// marked terminally Failed (a retry could reissue the VMM resize). The
/// operation is abandoned -> InspectRequired and the VM is failure-quarantined
/// so a same-VM successor cannot slip past the in-doubt state.
#[tokio::test]
async fn ambiguous_update_vm_is_inspect_required_and_quarantines_vm() {
    struct AmbiguousUpdate {
        calls: std::sync::Mutex<Vec<OperationKind>>,
    }
    #[async_trait]
    impl CoreVmRuntime for AmbiguousUpdate {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.lock().unwrap().push(entry.operation.kind);
            if entry.operation.kind == OperationKind::UpdateVm {
                Err(RuntimeFailure::Ambiguous)
            } else {
                Ok(None)
            }
        }
    }

    let f = fixture();
    f.authority.submit(submit("a", "create-a")).await.unwrap();
    f.authority
        .submit(submit_update("a", "update-a", 1, 4, 4096))
        .await
        .unwrap();
    f.authority
        .submit(submit_start_version("a", "start-a", 2))
        .await
        .unwrap();
    let runtime = Arc::new(AmbiguousUpdate {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 4).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 3);

    let update_id = OperationId::new("update-a").unwrap();
    let successor_id = OperationId::new("start-a").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let observed = loop {
        let scan = executor.scan_ready().await.unwrap();
        if scan.inspect_required.contains(&update_id) && scan.quarantined.contains(&successor_id) {
            break scan;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "ambiguous update was not marked InspectRequired and quarantined: {scan:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert!(observed.inspect_required.contains(&update_id));
    assert!(observed.quarantined.contains(&successor_id));

    let entry = f.authority.operation(update_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.status,
        OperationStatus::Running,
        "ambiguous execution must stay non-terminal for inspection"
    );
    assert!(
        entry.recovery_assessment.is_some(),
        "abandonment must record the restart-interruption marker"
    );
    let calls = runtime.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![OperationKind::CreateVm, OperationKind::UpdateVm],
        "the quarantined successor must never reach the runtime"
    );

    let report = executor.shutdown().await.unwrap();
    assert!(report.failures.iter().any(|failure| {
        failure.code == ExecutionFailureCode::RuntimeAmbiguous
            && failure.operation_id.as_ref() == Some(&update_id)
    }));
    assert!(
        report.failures.iter().all(
            |failure| failure.code != ExecutionFailureCode::FinishAmbiguous
                || failure.operation_id.as_ref() != Some(&update_id)
        ),
        "ambiguity is recorded as RuntimeAmbiguous, not a terminal failure"
    );
    stop(f).await;
}

/// #Row7: a preflight refusal is a decided terminal `Unsupported` outcome; it
/// does not quarantine the VM and the queued same-VM successor still executes.
#[tokio::test]
async fn unsupported_update_vm_is_terminal_and_does_not_quarantine() {
    struct RejectUpdate {
        calls: std::sync::Mutex<Vec<OperationKind>>,
    }
    #[async_trait]
    impl CoreVmRuntime for RejectUpdate {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.lock().unwrap().push(entry.operation.kind);
            if entry.operation.kind == OperationKind::UpdateVm {
                Err(RuntimeFailure::Unsupported)
            } else {
                Ok(None)
            }
        }
    }

    let f = fixture();
    f.authority.submit(submit("a", "create-a")).await.unwrap();
    f.authority
        .submit(submit_update("a", "update-a", 1, 4, 4096))
        .await
        .unwrap();
    f.authority
        .submit(submit_start_version("a", "start-a", 2))
        .await
        .unwrap();
    let runtime = Arc::new(RejectUpdate {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 4).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 3);
    let report = executor.shutdown().await.unwrap();
    assert!(
        report.failures.is_empty(),
        "terminal Unsupported is a decided outcome, not an ambiguous failure: {:?}",
        report.failures
    );
    assert_eq!(
        f.authority
            .operation(OperationId::new("update-a").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Unsupported
    );
    assert_eq!(
        f.authority
            .operation(OperationId::new("start-a").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Succeeded
    );
    assert_eq!(
        runtime.calls.lock().unwrap().as_slice(),
        &[
            OperationKind::CreateVm,
            OperationKind::UpdateVm,
            OperationKind::StartVm
        ]
    );
    stop(f).await;
}

/// #Row7: a running `UpdateVm` interrupted by an agent restart must be
/// classified `InspectRequired` and never blindly re-executed. A live resize
/// cannot be safely retried without first proving whether the VMM effect
/// landed.
#[tokio::test]
async fn restart_interrupted_update_vm_is_inspect_required_and_not_reexecuted() {
    let f = fixture();
    f.authority.submit(submit("a", "create-a")).await.unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);

    f.authority
        .submit(submit_update("a", "update-a", 1, 4, 4096))
        .await
        .unwrap();
    let update_id = OperationId::new("update-a").unwrap();
    f.execution
        .claim_attempt(
            update_id.clone(),
            AttemptToken::new("interrupted-attempt").unwrap(),
        )
        .await
        .unwrap();
    f.execution.classify_restart_interrupted().await.unwrap();

    let restarted_runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let restarted =
        JournalExecutor::start(f.execution.clone(), restarted_runtime.clone(), 1, 2).unwrap();
    let scan = restarted.scan_ready().await.unwrap();
    assert_eq!(scan.inspect_required, vec![update_id.clone()]);
    assert!(scan.scheduled.is_empty());
    restarted.shutdown().await.unwrap();
    assert_eq!(
        restarted_runtime.calls.load(Ordering::SeqCst),
        0,
        "a restart-interrupted UpdateVm must never reach the runtime"
    );
    assert_eq!(
        f.authority
            .operation(update_id)
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Running
    );
    stop(f).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_vm_is_ordered_while_different_vms_overlap() {
    struct Concurrent {
        active: Mutex<std::collections::HashMap<OperationSubject, usize>>,
        entered: Mutex<Vec<String>>,
        count: AtomicUsize,
        two: tokio::sync::Notify,
        three: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        active_total: AtomicUsize,
        max_total: AtomicUsize,
        max_same: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for Concurrent {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let total = self.active_total.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_total.fetch_max(total, Ordering::SeqCst);
            {
                let mut active = self.active.lock().unwrap();
                let current = active.entry(op.operation.subject.clone()).or_default();
                *current += 1;
                self.max_same.fetch_max(*current, Ordering::SeqCst);
            }
            self.entered
                .lock()
                .unwrap()
                .push(op.operation.id.to_string());
            match self.count.fetch_add(1, Ordering::SeqCst) + 1 {
                2 => self.two.notify_one(),
                3 => self.three.notify_one(),
                _ => {}
            }
            self.release.acquire().await.unwrap().forget();
            {
                let mut active = self.active.lock().unwrap();
                *active.get_mut(&op.operation.subject).unwrap() -= 1;
            }
            self.active_total.fetch_sub(1, Ordering::SeqCst);
            Ok(Some(serde_json::json!({"ok":true})))
        }
    }
    let f = fixture();
    f.authority.submit(submit("a", "a1")).await.unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("a2").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("a2").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: VmId::new("a").unwrap(),
            },
        })
        .await
        .unwrap();
    f.authority.submit(submit("b", "b1")).await.unwrap();
    let runtime = Arc::new(Concurrent {
        active: Mutex::new(std::collections::HashMap::new()),
        entered: Mutex::new(Vec::new()),
        count: AtomicUsize::new(0),
        two: tokio::sync::Notify::new(),
        three: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        active_total: AtomicUsize::new(0),
        max_total: AtomicUsize::new(0),
        max_same: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 3).unwrap();
    executor.scan_ready().await.unwrap();
    runtime.two.notified().await;
    let first = runtime.entered.lock().unwrap().clone();
    assert_eq!(first.len(), 2);
    assert!(first.contains(&"a1".into()));
    assert!(first.contains(&"b1".into()));
    assert!(!first.contains(&"a2".into()));
    runtime.release.add_permits(2);
    runtime.three.notified().await;
    assert_eq!(
        runtime
            .entered
            .lock()
            .unwrap()
            .iter()
            .filter(|id| id.starts_with('a'))
            .cloned()
            .collect::<Vec<_>>(),
        vec!["a1", "a2"]
    );
    runtime.release.add_permits(1);
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.max_same.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.max_total.load(Ordering::SeqCst), 2);
    stop(f).await;
}

#[tokio::test]
async fn shutdown_bounded_drains_in_flight_work() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    struct Inspect {
        authority: cellhv_core_operations::AuthorityHandle,
    }
    #[async_trait]
    impl CoreVmRuntime for Inspect {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            assert_eq!(
                self.authority
                    .operation(op.operation.id)
                    .await
                    .unwrap()
                    .operation
                    .status,
                cellhv_core_types::OperationStatus::Running
            );
            Ok(Some(serde_json::json!({"ok":true})))
        }
    }
    let executor = JournalExecutor::start(
        f.execution.clone(),
        Arc::new(Inspect {
            authority: f.authority.clone(),
        }),
        1,
        1,
    )
    .unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor
        .shutdown_bounded(std::time::Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(
        f.authority
            .operation(OperationId::new("one").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    stop(f).await;
}

#[tokio::test]
async fn shutdown_bounded_cancels_wedged_work_and_returns_drain_timeout() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let runtime = Arc::new(Blocking {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 1).unwrap();
    executor.scan_ready().await.unwrap();
    runtime.entered.notified().await; // execute() is now wedged on `release`
    let started = std::time::Instant::now();
    let err = executor
        .shutdown_bounded(std::time::Duration::from_millis(150))
        .await
        .unwrap_err();
    assert!(matches!(err, ExecutorError::DrainTimedOut { .. }));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "bounded drain must return promptly after the budget expires"
    );
    // The wedged op was cancelled and left Running -> InspectRequired on restart.
    assert_eq!(
        f.authority
            .operation(OperationId::new("one").unwrap())
            .await
            .unwrap()
            .operation
            .status,
        cellhv_core_types::OperationStatus::Running
    );
    stop(f).await;
}

#[tokio::test]
async fn scheduled_bookkeeping_is_bounded_after_completion() {
    let f = fixture();
    // Distinct vms: repeated CreateVm mutations for one vm id conflict.
    for (vm, op) in [("vm-a", "op-a"), ("vm-b", "op-b"), ("vm-c", "op-c")] {
        f.authority.submit(submit(vm, op)).await.unwrap();
    }
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 16).unwrap();
    executor.scan_ready().await.unwrap();
    {
        let scheduled = executor.scheduled.lock().unwrap();
        assert_eq!(
            scheduled.len(),
            3,
            "all submitted Ready ops are admitted after the first scan"
        );
    }
    // Drive the scheduler to terminal state for every op.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let mut done = true;
        for op in ["op-a", "op-b", "op-c"] {
            let status = f
                .authority
                .operation(OperationId::new(op).unwrap())
                .await
                .unwrap()
                .operation
                .status;
            if status != cellhv_core_types::OperationStatus::Succeeded {
                done = false;
            }
        }
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "accepted operations never reached Succeeded"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // The unbounded-growth regression guard: after the ops are terminal, a
    // further scan must prune their ids out of `scheduled` (only still-Ready
    // ops may be retained), so the always-on poller never accumulates every
    // operation it has ever admitted.
    executor.scan_ready().await.unwrap();
    {
        let scheduled = executor.scheduled.lock().unwrap();
        assert_eq!(
            scheduled.len(),
            0,
            "completed operations must be pruned from the scheduled set"
        );
    }
    executor
        .shutdown_bounded(std::time::Duration::from_secs(5))
        .await
        .unwrap();
    stop(f).await;
}

#[test]
fn claim_replay_outcome_is_counted_and_never_poisons_the_vm() {
    // Contract pin for the R1 fix: a claim replay is the idempotent-success
    // path. It must not be a failure, must not failure-quarantine the VM
    // (the old rule "anything but AcquiredCompleted quarantines" would
    // poison a VM whose claim is merely shared), and must only bump the
    // claim_replays counter. Under restart-marker semantics the executor
    // only claims Accepted operations, so this unit pin is the regression
    // guard for the outcome arm.
    let outcome = WorkOutcome::ClaimReplay;
    assert!(!outcome.quarantines());
    let mut report = ExecutionReport::default();
    merge_outcome(&mut report, WorkOutcome::ClaimReplay);
    assert_eq!(report.claim_replays, 1);
    assert!(report.failures.is_empty());
}

// --- M2.4 fault-injection matrix: deterministic crash windows ---

/// Fault point 2 (after the claim, before the provider effect): simulated
/// process death at the window leaves the operation durably `running` with
/// an attempt token and no side effect; a restarted composition classifies
/// it `InspectRequired`, never re-executes it, and an operator resolution
/// unblocks the successor.
#[tokio::test]
async fn fault_before_effect_never_reexecutes_after_restart_until_resolved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let store = CoreStore::create_new(&path).unwrap();
    let (authority, execution, join) =
        AuthorityActor::spawn_with_execution(OperationService::new(store), 32).unwrap();
    authority.submit(submit("a", "one")).await.unwrap();

    let counting = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let fault = FaultRuntime::park_at(FaultPoint::BeforeEffect, counting.clone());
    let executor = JournalExecutor::start(execution.clone(), fault.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), fault.reached.notified())
        .await
        .expect("fault point must be reached");
    // Process death at the fault point: the parked task is aborted with the
    // composition; no claim or finish RPC happens after the window.
    executor.abort().await.unwrap();
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
    assert_eq!(
        counting.calls.load(Ordering::SeqCst),
        0,
        "the effect must not have started at fault point 2"
    );

    // Restart: a fresh composition over the same journal classifies the
    // interrupted claim before any new claim can exist.
    let store = CoreStore::open_existing(&path).unwrap();
    let (authority, execution, join) =
        AuthorityActor::spawn_with_execution(OperationService::new(store), 32).unwrap();
    execution.classify_restart_interrupted().await.unwrap();
    let restart = execution.restart_operations().await.unwrap();
    assert_eq!(restart.len(), 1);
    assert_eq!(restart[0].disposition, RestartDisposition::InspectRequired);

    // The restarted executor must not execute the stuck operation.
    let executor = JournalExecutor::start(execution.clone(), counting.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    assert_eq!(
        counting.calls.load(Ordering::SeqCst),
        0,
        "an InspectRequired operation must never be re-executed"
    );

    // Operator resolution: the effect never ran, so the honest disposition
    // is failure. The stuck operation terminal-persists.
    authority
        .resolve_inspect_required(
            OperationId::new("one").unwrap(),
            false,
            "effect never started at fault point 2".to_owned(),
        )
        .await
        .unwrap();
    let resolved = authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    assert_eq!(
        resolved.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );

    // The successor on the same VM now executes exactly once. Graceful
    // shutdown drains the scheduled work to terminal persistence before
    // the assertion (scheduling is asynchronous).
    authority.submit(submit_start("a", "two")).await.unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(counting.calls.load(Ordering::SeqCst), 1);
    let successor = authority
        .operation(OperationId::new("two").unwrap())
        .await
        .unwrap();
    assert_eq!(
        successor.operation.status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// Fault point 5 (after the provider effect, before terminal persistence):
/// simulated process death at the window leaves the effect done and the
/// operation `running`; the restarted composition never launches the effect
/// a second time, and the operator resolution records the outcome the
/// effect already had.
#[tokio::test]
async fn fault_after_effect_resolves_without_a_second_effect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("core.db");
    let store = CoreStore::create_new(&path).unwrap();
    let (authority, execution, join) =
        AuthorityActor::spawn_with_execution(OperationService::new(store), 32).unwrap();
    authority.submit(submit("a", "one")).await.unwrap();

    let counting = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let fault = FaultRuntime::park_at(FaultPoint::AfterEffect, counting.clone());
    let executor = JournalExecutor::start(execution.clone(), fault.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), fault.reached.notified())
        .await
        .expect("fault point must be reached");
    assert_eq!(
        counting.calls.load(Ordering::SeqCst),
        1,
        "the effect completed before the fault point"
    );
    executor.abort().await.unwrap();
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();

    // Restart over the same journal: the completed-but-unpersisted effect
    // must not be re-executed.
    let store = CoreStore::open_existing(&path).unwrap();
    let (authority, execution, join) =
        AuthorityActor::spawn_with_execution(OperationService::new(store), 32).unwrap();
    execution.classify_restart_interrupted().await.unwrap();
    let restart = execution.restart_operations().await.unwrap();
    assert_eq!(restart.len(), 1);
    assert_eq!(restart[0].disposition, RestartDisposition::InspectRequired);

    let executor = JournalExecutor::start(execution.clone(), counting.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    assert_eq!(
        counting.calls.load(Ordering::SeqCst),
        1,
        "no second effect after restart: the journal, not runtime state, fences re-execution"
    );

    // Operator resolution: the effect did happen (calls == 1), so the
    // honest disposition is success.
    authority
        .resolve_inspect_required(
            OperationId::new("one").unwrap(),
            true,
            "effect completed before fault point 5".to_owned(),
        )
        .await
        .unwrap();
    let resolved = authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    assert_eq!(
        resolved.operation.status,
        cellhv_core_types::OperationStatus::Succeeded
    );

    // A successor on the same VM executes exactly once more (drained to
    // terminal before the assertion).
    authority.submit(submit_start("a", "two")).await.unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(counting.calls.load(Ordering::SeqCst), 2);
    authority.shutdown().await.unwrap();
    join.join().await.unwrap();
}

/// The disarm contract: a disarmed `FaultRuntime` is a pure pass-through —
/// the wrapped effect executes to completion, `inner_completions` counts
/// it, and `reached` never fires.
#[tokio::test]
async fn disarmed_fault_runtime_is_a_passthrough() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    let counting = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let fault = FaultRuntime::park_at(FaultPoint::AfterEffect, counting.clone());
    fault.disarm();
    let executor = JournalExecutor::start(f.execution.clone(), fault.clone(), 1, 2).unwrap();
    executor.scan_ready().await.unwrap();
    executor.shutdown().await.unwrap();
    assert_eq!(counting.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fault.inner_completions.load(Ordering::SeqCst), 1);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            fault.reached.notified()
        )
        .await
        .is_err(),
        "a disarmed wrapper must never park"
    );
    let done = f
        .authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    assert_eq!(
        done.operation.status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    stop(f).await;
}

/// The single-park contract: after the first armed park, a second
/// operation flowing through the SAME armed wrapper passes through and
/// executes — later armed executes are deterministic pass-throughs, never
/// unawaitable second parks.
#[tokio::test]
async fn armed_fault_runtime_parks_once_then_passes_through() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority.submit(submit("b", "two")).await.unwrap();
    let counting = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let fault = FaultRuntime::park_at(FaultPoint::BeforeEffect, counting.clone());
    let executor = JournalExecutor::start(f.execution.clone(), fault.clone(), 2, 4).unwrap();
    executor.scan_ready().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), fault.reached.notified())
        .await
        .expect("the first operation through the wrapper must park");
    // Whichever operation parked first, the other (different VM, so not
    // serialized behind the parked one) executes through the same armed
    // wrapper and finishes. Its terminal status is the authoritative
    // signal that the pass-through ran to completion.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let one = f
            .authority
            .operation(OperationId::new("one").unwrap())
            .await
            .unwrap();
        let two = f
            .authority
            .operation(OperationId::new("two").unwrap())
            .await
            .unwrap();
        let one_done = one.operation.status == cellhv_core_types::OperationStatus::Succeeded;
        let two_done = two.operation.status == cellhv_core_types::OperationStatus::Succeeded;
        if one_done || two_done {
            assert_ne!(one_done, two_done, "only one operation may pass through");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the pass-through operation never finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The parked task never completes: only the abort path tears down.
    executor.abort().await.unwrap();
    assert_eq!(counting.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fault.inner_completions.load(Ordering::SeqCst), 1);
    let one = f
        .authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    let two = f
        .authority
        .operation(OperationId::new("two").unwrap())
        .await
        .unwrap();
    let statuses = [one.operation.status, two.operation.status];
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == cellhv_core_types::OperationStatus::Succeeded)
            .count(),
        1,
        "exactly one operation passed through and finished"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| **status == cellhv_core_types::OperationStatus::Running)
            .count(),
        1,
        "exactly one operation stayed parked (running with its claim fence)"
    );
    stop(f).await;
}

/// Deterministic failure injector for the failure-quarantine release path:
/// the first executed operation returns an invalid result (a `ResultInvalid`
/// executor failure — the op stays `running` and is marked abandoned /
/// InspectRequired), later operations succeed.
struct FlippingResult {
    calls: AtomicUsize,
}
#[async_trait]
impl CoreVmRuntime for FlippingResult {
    async fn execute(
        &self,
        _: OperationJournalEntry,
    ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(Some(serde_json::Value::String("not-object".into())))
        } else {
            Ok(None)
        }
    }
}

#[test]
fn reconcile_failures_releases_only_resolved_entries() {
    let state = QuarantineState::default();
    let vm = VmId::new("a").unwrap();
    let resolved = OperationId::new("resolved").unwrap();
    let interrupted = OperationId::new("interrupted").unwrap();
    let claimable = OperationId::new("claimable").unwrap();
    let unmarked = OperationId::new("unmarked").unwrap();
    let vm_subject = OperationSubject::Vm(vm.clone());
    let vm_b_subject = OperationSubject::Vm(VmId::new("b").unwrap());
    state.record_failure(vm_subject.clone(), Some(resolved.clone()));
    state.record_failure(vm_subject.clone(), Some(interrupted.clone()));
    state.record_failure(vm_subject.clone(), Some(claimable.clone()));
    state.record_failure(vm_subject.clone(), Some(unmarked.clone()));
    state.record_failure(vm_b_subject.clone(), None);
    assert!(state.contains(&vm_subject));
    assert!(state.contains(&vm_b_subject));

    let dispositions = HashMap::from([
        (interrupted.clone(), RestartDisposition::InspectRequired),
        (claimable.clone(), RestartDisposition::Ready),
    ]);
    let statuses = HashMap::from([
        // Resolved while not being scanned: terminal in the journal.
        (resolved.clone(), cellhv_core_types::OperationStatus::Failed),
        // Unmarked `running` (abandonment marking failed): invisible to the
        // incomplete snapshot, not terminal — must stay quarantined.
        (
            unmarked.clone(),
            cellhv_core_types::OperationStatus::Running,
        ),
    ]);
    state.reconcile_failures(&dispositions, &statuses, &HashSet::new());
    // `interrupted`, `claimable` and `unmarked` keep VM "a" quarantined.
    assert!(
        state.contains(&vm_subject),
        "unresolved entries must keep the quarantine"
    );
    // The vm-only entry is never released in-process.
    assert!(state.contains(&vm_b_subject));

    // The interrupted op resolves (absent from the snapshot, terminal).
    let dispositions = HashMap::from([(claimable.clone(), RestartDisposition::Ready)]);
    let statuses = HashMap::from([
        (resolved.clone(), cellhv_core_types::OperationStatus::Failed),
        (
            interrupted.clone(),
            cellhv_core_types::OperationStatus::Failed,
        ),
        (
            unmarked.clone(),
            cellhv_core_types::OperationStatus::Running,
        ),
    ]);
    state.reconcile_failures(&dispositions, &statuses, &HashSet::new());
    assert!(
        state.contains(&vm_subject),
        "claimable and unmarked entries remain"
    );

    // Same snapshot, but the unmarked op is now resolved too: only the
    // claimable entry (ambiguous claim, op still Ready) remains.
    let statuses = HashMap::from([(unmarked, cellhv_core_types::OperationStatus::Unsupported)]);
    state.reconcile_failures(&dispositions, &statuses, &HashSet::new());
    assert!(state.contains(&vm_subject), "the claimable entry remains");

    // POSITIVE release pin (the keep-side asserts above cannot distinguish
    // a correct reconcile from one that never releases anything): VM "c"
    // has exactly one failure entry, and once that op is terminal the VM
    // must be RELEASED — contains() goes false.
    let vm_c = OperationSubject::Vm(VmId::new("c").unwrap());
    let solo = OperationId::new("solo").unwrap();
    state.record_failure(vm_c.clone(), Some(solo.clone()));
    assert!(state.contains(&vm_c), "vm c starts quarantined");
    state.reconcile_failures(
        &HashMap::new(),
        &HashMap::from([(solo, cellhv_core_types::OperationStatus::Succeeded)]),
        &HashSet::new(),
    );
    assert!(
        !state.contains(&vm_c),
        "a fully resolved entry set must release the quarantine"
    );
}

/// A VM failure-quarantined by an in-process ambiguous outcome is released
/// when the interrupted operation is resolved in the journal, and the queued
/// successor — dropped from the pending queue by the quarantine — is
/// re-admitted and completes in the same process. Before the reconcile and
/// scheduled-release fixes, both the sticky failure entry and the leaked
/// admission id wedged the VM until a process restart.
#[tokio::test]
async fn resolution_releases_failure_quarantine_and_readmits_dropped_work() {
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority.submit(submit_start("a", "two")).await.unwrap();
    let runtime = Arc::new(FlippingResult {
        calls: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 4).unwrap();
    let first = executor.scan_ready().await.unwrap();
    assert_eq!(first.scheduled.len(), 2, "both operations are admitted");

    // The first operation fails with an invalid result: it stays `running`
    // (never finished), is marked abandoned → InspectRequired, and VM "a"
    // is failure-quarantined. The same-VM successor waits in the pending
    // queue and is dropped by the quarantine retain.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let blocked = loop {
        let scan = executor.scan_ready().await.unwrap();
        if scan.quarantined.contains(&OperationId::new("two").unwrap()) {
            break scan;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the successor was never quarantined"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(blocked.quarantined, vec![OperationId::new("two").unwrap()]);
    assert_eq!(
        blocked.inspect_required,
        vec![OperationId::new("one").unwrap()]
    );
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);

    // The operator resolves the interrupted operation as failed.
    f.authority
        .resolve_inspect_required(
            OperationId::new("one").unwrap(),
            false,
            "invalid runtime result".to_owned(),
        )
        .await
        .unwrap();

    // The next scan releases the failure quarantine (the op is terminal in
    // the journal) and re-admits the successor (its admission id was
    // released when it was dropped from the pending queue).
    let released = executor.scan_ready().await.unwrap();
    assert!(released.quarantined.is_empty());
    assert_eq!(released.scheduled, vec![OperationId::new("two").unwrap()]);

    // The failure-event ring recorded the failure with full operator
    // context (VM, operation, code): this is what the runtime-owner poller
    // drains and logs at its boundary.
    let events = executor.drain_failure_events();
    assert_eq!(events.len(), 1, "exactly one failure event was recorded");
    assert_eq!(
        events[0].subject,
        OperationSubject::Vm(VmId::new("a").unwrap())
    );
    assert_eq!(
        events[0].operation_id,
        Some(OperationId::new("one").unwrap())
    );
    assert_eq!(events[0].code, ExecutionFailureCode::ResultInvalid);
    assert!(
        executor.drain_failure_events().is_empty(),
        "drain is destructive"
    );

    let report = executor.shutdown().await.unwrap();
    assert!(report
        .failures
        .iter()
        .any(|failure| failure.code == ExecutionFailureCode::ResultInvalid));
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
    let two = f
        .authority
        .operation(OperationId::new("two").unwrap())
        .await
        .unwrap();
    assert_eq!(
        two.operation.status,
        cellhv_core_types::OperationStatus::Succeeded
    );
    let one = f
        .authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    assert_eq!(
        one.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );
    stop(f).await;
}

#[tokio::test]
async fn tombstone_fence_refuses_a_create_without_executing_or_quarantining() {
    // #368 C1 claim-time fence: a claimable create whose VM row a
    // concurrent delete tombstoned at accept must never reach a runtime.
    // The store terminally persists it as Failed (VM_TOMBSTONED) inside
    // the claim; the executor learns the outcome through the Refused
    // disposition — no execution, no finish, no quarantine.
    let f = fixture();
    f.authority.submit(submit("a", "one")).await.unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("delete").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("delete").unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-test".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::DeleteVm {
                vm_id: VmId::new("a").unwrap(),
            },
        })
        .await
        .unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 4).unwrap();
    executor.scan_ready().await.unwrap();
    assert!(executor.drain_failure_events().is_empty());
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.claim_refusals, 1);
    assert!(report.failures.is_empty());
    // Only the delete ran; the fenced create never reached the runtime.
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    assert_eq!(report.completed, 1);
    let create = f
        .authority
        .operation(OperationId::new("one").unwrap())
        .await
        .unwrap();
    assert_eq!(
        create.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );
    assert_eq!(
        create
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("VM_TOMBSTONED")
    );
    stop(f).await;
}

fn submit_snapshot_volume(volume: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: None,
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::SnapshotVolume {
            volume_id: cellhv_core_types::VolumeId::new(volume).unwrap(),
            snapshot_name: format!("snap-{op}"),
            source_generation: ResourceVersion::new(3).unwrap(),
        },
    }
}

fn submit_snapshot_vm(vm: &str, destination: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::ONE),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::SnapshotVm {
            vm_id: VmId::new(vm).unwrap(),
            snapshot_name: destination.to_owned(),
        },
    }
}

fn submit_inject_nmi(vm: &str, op: &str, expected_version: u64) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::new(expected_version).unwrap()),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::InjectNmiVm {
            vm_id: VmId::new(vm).unwrap(),
        },
    }
}

/// Complete a VM create so later SnapshotVm commands have an existing VM at
/// resource version 1 without leaving another non-terminal operation around.
async fn create_vm_for_snapshot(f: &Fixture, vm: &str) {
    f.authority
        .submit(submit(vm, &format!("create-{vm}")))
        .await
        .unwrap();
    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime, 1, 2).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 1);
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 1);
    assert!(report.failures.is_empty());
}

fn submit_clone_volume(source: &str, target: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: None,
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::CloneVolume {
            source_volume_id: cellhv_core_types::VolumeId::new(source).unwrap(),
            target_volume_id: cellhv_core_types::VolumeId::new(target).unwrap(),
            snapshot_name: format!("snap-{op}"),
            source_generation: ResourceVersion::new(3).unwrap(),
        },
    }
}

/// #706/E04 review: a clone reads its source, so it must hold the source
/// volume's single-writer lock too — not just the target it journals. Without
/// the source lock this clone overlaps the source snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clone_serializes_with_its_source_volume() {
    struct MaxTotal {
        active: AtomicUsize,
        max: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for MaxTotal {
        async fn execute(
            &self,
            _op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let total = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max.fetch_max(total, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let f = fixture();
    f.authority
        .submit(submit_clone_volume("vol-a", "vol-new", "clone-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-a", "snap-1"))
        .await
        .unwrap();
    let runtime = Arc::new(MaxTotal {
        active: AtomicUsize::new(0),
        max: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 2).unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 2);
    assert!(report.failures.is_empty());
    assert_eq!(
        runtime.max.load(Ordering::SeqCst),
        1,
        "a clone must serialize against an operation on its source volume"
    );
    stop(f).await;
}

/// #706/E04 review: an unresolved clone has no trustworthy source/target
/// state, so both volume locks are restart-quarantined. Resolving the clone
/// must un-quarantine both, or a single ambiguous clone would block every
/// later snapshot of its source and target for the process lifetime.
#[tokio::test]
async fn resolving_inspect_required_clone_unquarantines_source_and_target() {
    let f = fixture();
    f.authority
        .submit(submit_clone_volume("vol-a", "vol-new", "clone-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-a", "snap-src"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-new", "snap-tgt"))
        .await
        .unwrap();
    f.execution
        .claim_attempt(
            OperationId::new("clone-1").unwrap(),
            AttemptToken::new("prior").unwrap(),
        )
        .await
        .unwrap();
    f.execution.classify_restart_interrupted().await.unwrap();

    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::json!({"ok": true})),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 4).unwrap();
    let blocked = executor.scan_ready().await.unwrap();
    assert_eq!(
        blocked.inspect_required,
        vec![OperationId::new("clone-1").unwrap()]
    );
    assert_eq!(blocked.quarantined.len(), 2, "both clone subjects are held");
    assert!(blocked
        .quarantined
        .contains(&OperationId::new("snap-src").unwrap()));
    assert!(blocked
        .quarantined
        .contains(&OperationId::new("snap-tgt").unwrap()));

    // Operator inspection resolves the ambiguous clone as failed.
    let resolved = f
        .authority
        .resolve_inspect_required(
            OperationId::new("clone-1").unwrap(),
            false,
            "operator verified the clone never started".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(
        resolved.entry.operation.status,
        cellhv_core_types::OperationStatus::Failed
    );

    // The next scan releases both the source and target subject.
    let scan = executor.scan_ready().await.unwrap();
    assert!(scan.inspect_required.is_empty());
    assert!(scan.quarantined.is_empty());
    assert_eq!(
        scan.scheduled.len(),
        2,
        "both queued snapshots must be admitted after resolution"
    );
    assert!(scan
        .scheduled
        .contains(&OperationId::new("snap-src").unwrap()));
    assert!(scan
        .scheduled
        .contains(&OperationId::new("snap-tgt").unwrap()));
    executor.shutdown().await.unwrap();
    assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
    stop(f).await;
}

/// E04 restart-mid-copy: a volume operation that was Running when the agent
/// died must surface as `InspectRequired` and never be re-executed blindly
/// (the copy may have partially written the artifact).
#[tokio::test]
async fn restart_mid_copy_marks_a_running_volume_operation_inspect_required() {
    let f = fixture();
    f.authority
        .submit(submit_snapshot_volume("vol-copy", "snap-copy"))
        .await
        .unwrap();
    f.execution
        .claim_attempt(
            OperationId::new("snap-copy").unwrap(),
            AttemptToken::new("prior-attempt").unwrap(),
        )
        .await
        .unwrap();
    f.execution.classify_restart_interrupted().await.unwrap();

    let entry = f
        .authority
        .operation(OperationId::new("snap-copy").unwrap())
        .await
        .unwrap();
    assert_eq!(
        entry.operation.status,
        cellhv_core_types::OperationStatus::Running,
        "a mid-copy operation is still non-terminal"
    );
    assert!(
        entry.recovery_assessment.is_some(),
        "the restart classifier must mark it in doubt"
    );

    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: Some(serde_json::json!({"ok": true})),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    let report = executor.scan_ready().await.unwrap();
    assert_eq!(
        report.inspect_required,
        vec![OperationId::new("snap-copy").unwrap()],
        "the interrupted copy must be inspect-required, not ready"
    );
    assert!(
        report.scheduled.is_empty(),
        "an in-doubt copy must never be retried automatically"
    );
    assert_eq!(
        runtime.calls.load(Ordering::SeqCst),
        0,
        "the runtime must not be invoked for an in-doubt copy"
    );
    executor.shutdown().await.unwrap();
    stop(f).await;
}

/// E04 P5-C3: a SnapshotVm claimed when the agent died is in doubt (the
/// artifact may be half-written or the guest may still be paused). Restart
/// classification must surface it as `InspectRequired`, never retry it, keep
/// it non-terminal until operator resolution, and then terminalize it.
#[tokio::test]
async fn restart_mid_snapshot_vm_is_inspect_required_and_never_retried() {
    let f = fixture();
    create_vm_for_snapshot(&f, "vm-snap-restart").await;
    f.authority
        .submit(submit_snapshot_vm(
            "vm-snap-restart",
            "snap-restart",
            "op-snap-restart",
        ))
        .await
        .unwrap();
    let id = OperationId::new("op-snap-restart").unwrap();
    f.execution
        .claim_attempt(id.clone(), AttemptToken::new("dead-snap-attempt").unwrap())
        .await
        .unwrap();
    f.execution.classify_restart_interrupted().await.unwrap();

    let pending = f.execution.restart_operations().await.unwrap();
    let classified = pending
        .iter()
        .find(|operation| operation.entry.operation.id == id)
        .expect("interrupted snapshot must be reported");
    assert_eq!(
        classified.disposition,
        RestartDisposition::InspectRequired,
        "a crashed running snapshot must never be classified Ready"
    );
    assert!(classified.recovery_assessment.is_some());

    let entry = f.authority.operation(id.clone()).await.unwrap();
    assert_eq!(entry.operation.kind, OperationKind::SnapshotVm);
    assert_eq!(
        entry.operation.status,
        OperationStatus::Running,
        "an in-doubt snapshot stays non-terminal for inspection"
    );
    assert!(entry.recovery_assessment.is_some());

    let runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 2).unwrap();
    let report = executor.scan_ready().await.unwrap();
    assert_eq!(report.inspect_required, vec![id.clone()]);
    assert!(
        report.scheduled.is_empty(),
        "an in-doubt snapshot must never be handed back to the runtime"
    );
    assert_eq!(
        runtime.calls.load(Ordering::SeqCst),
        0,
        "the runtime must not be invoked for an in-doubt snapshot"
    );
    executor.shutdown().await.unwrap();

    let resolved = f
        .authority
        .resolve_inspect_required(
            id.clone(),
            false,
            "operator verified snapshot artifact and guest state".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(resolved.entry.operation.status, OperationStatus::Failed);
    assert_eq!(
        resolved
            .entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("OPERATOR_RESOLUTION")
    );
    let pending = f.execution.restart_operations().await.unwrap();
    assert!(
        pending
            .iter()
            .all(|operation| operation.entry.operation.id != id),
        "resolved snapshot must leave the restart-inspection set"
    );
    stop(f).await;
}

/// E04 P5-C3: an ambiguous SnapshotVm (for example a failed resume after a
/// successful snapshot) must stay Running for inspection and quarantine a
/// same-VM successor rather than marking a definite failure or retrying. An
/// explicit operator resolution then unblocks the successor.
#[tokio::test]
async fn ambiguous_snapshot_vm_is_inspect_required_and_quarantines_vm() {
    struct AmbiguousSnapshot {
        calls: std::sync::Mutex<Vec<OperationKind>>,
    }
    #[async_trait]
    impl CoreVmRuntime for AmbiguousSnapshot {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.lock().unwrap().push(entry.operation.kind);
            if entry.operation.kind == OperationKind::SnapshotVm {
                Err(RuntimeFailure::Ambiguous)
            } else {
                Ok(None)
            }
        }
    }

    let f = fixture();
    create_vm_for_snapshot(&f, "vm-snap-ambiguous").await;
    f.authority
        .submit(submit_snapshot_vm(
            "vm-snap-ambiguous",
            "snap-ambiguous",
            "op-snap-ambiguous",
        ))
        .await
        .unwrap();
    f.authority
        .submit(submit_start_version("vm-snap-ambiguous", "start-after", 1))
        .await
        .unwrap();

    let runtime = Arc::new(AmbiguousSnapshot {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 4).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 2);
    let snapshot_id = OperationId::new("op-snap-ambiguous").unwrap();
    let successor_id = OperationId::new("start-after").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let observed = loop {
        let scan = executor.scan_ready().await.unwrap();
        if scan.inspect_required.contains(&snapshot_id) && scan.quarantined.contains(&successor_id)
        {
            break scan;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "ambiguous snapshot was not inspect-required/quarantined: {scan:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert!(observed.inspect_required.contains(&snapshot_id));
    assert!(observed.quarantined.contains(&successor_id));
    assert_eq!(
        runtime.calls.lock().unwrap().clone(),
        vec![OperationKind::SnapshotVm],
        "the quarantined same-VM successor must never reach the runtime"
    );

    let entry = f.authority.operation(snapshot_id.clone()).await.unwrap();
    assert_eq!(
        entry.operation.status,
        OperationStatus::Running,
        "ambiguous snapshot must stay non-terminal for inspection"
    );
    assert!(entry.recovery_assessment.is_some());

    let report = executor.shutdown().await.unwrap();
    assert!(report.failures.iter().any(|failure| {
        failure.code == ExecutionFailureCode::RuntimeAmbiguous
            && failure.operation_id.as_ref() == Some(&snapshot_id)
    }));

    let resolved = f
        .authority
        .resolve_inspect_required(
            snapshot_id.clone(),
            false,
            "operator confirmed snapshot not retained and guest inspected".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(resolved.entry.operation.status, OperationStatus::Failed);
    assert_eq!(
        resolved
            .entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("OPERATOR_RESOLUTION")
    );

    // Once the snapshot is resolved terminal, a fresh executor can admit the
    // previously quarantined successor.
    let successor_runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let successor_executor =
        JournalExecutor::start(f.execution.clone(), successor_runtime.clone(), 1, 2).unwrap();
    let scan = successor_executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled, vec![successor_id]);
    let report = successor_executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(successor_runtime.calls.load(Ordering::SeqCst), 1);
    stop(f).await;
}

/// E04 P5-C3: SnapshotVm holds the single-writer VM subject lock, so two
/// snapshots of the same VM never overlap inside the executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_vm_serializes_same_vm_operations() {
    struct SnapshotConcurrency {
        active: AtomicUsize,
        max: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for SnapshotConcurrency {
        async fn execute(
            &self,
            _op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let f = fixture();
    create_vm_for_snapshot(&f, "vm-snap-serialize").await;
    f.authority
        .submit(submit_snapshot_vm(
            "vm-snap-serialize",
            "snap-one",
            "op-snap-one",
        ))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_vm(
            "vm-snap-serialize",
            "snap-two",
            "op-snap-two",
        ))
        .await
        .unwrap();
    let runtime = Arc::new(SnapshotConcurrency {
        active: AtomicUsize::new(0),
        max: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 2).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 2);
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 2);
    assert!(report.failures.is_empty());
    assert_eq!(
        runtime.max.load(Ordering::SeqCst),
        1,
        "two snapshots of the same VM must serialize on the VM subject lock"
    );
    stop(f).await;
}

/// Issue #1249 review L1: `InjectNmiVm` holds the same per-VM single-writer
/// executor lock as the other VM operations, so the runtime's durable Running
/// proof + adapter injection cannot overlap a same-VM lifecycle mutation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inject_nmi_vm_serializes_same_vm_operations() {
    struct NmiConcurrency {
        active: AtomicUsize,
        max: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for NmiConcurrency {
        async fn execute(
            &self,
            _op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let f = fixture();
    let vm_id = VmId::new("vm-nmi-serialize").unwrap();
    // Create the VM, record observed Running, then complete StartVm so both
    // desired and observed power state are Running before NMI admission.
    f.authority
        .submit(submit("vm-nmi-serialize", "create-vm-nmi-serialize"))
        .await
        .unwrap();
    let setup_runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let setup_executor =
        JournalExecutor::start(f.execution.clone(), setup_runtime.clone(), 1, 2).unwrap();
    setup_executor.scan_ready().await.unwrap();
    setup_executor.shutdown().await.unwrap();
    f.authority
        .persist_observed_vm_state(vm_id.clone(), ObservedPowerState::Running)
        .await
        .unwrap();
    f.authority
        .submit(submit_start_version(
            "vm-nmi-serialize",
            "start-vm-nmi-serialize",
            1,
        ))
        .await
        .unwrap();
    let setup_executor =
        JournalExecutor::start(f.execution.clone(), setup_runtime.clone(), 1, 2).unwrap();
    setup_executor.scan_ready().await.unwrap();
    setup_executor.shutdown().await.unwrap();
    let version = f
        .authority
        .vm(vm_id.clone())
        .await
        .unwrap()
        .resource_version
        .get();
    let version_after_setup = f.authority.vm(vm_id.clone()).await.unwrap();

    f.authority
        .submit(submit_inject_nmi("vm-nmi-serialize", "op-nmi-one", version))
        .await
        .unwrap();
    f.authority
        .submit(submit_inject_nmi("vm-nmi-serialize", "op-nmi-two", version))
        .await
        .unwrap();
    let runtime = Arc::new(NmiConcurrency {
        active: AtomicUsize::new(0),
        max: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 2).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 2);
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 2);
    assert!(report.failures.is_empty());
    assert_eq!(
        runtime.max.load(Ordering::SeqCst),
        1,
        "InjectNmiVm operations for the same VM must serialize on the VM subject lock"
    );
    assert_eq!(
        f.authority.vm(vm_id).await.unwrap(),
        version_after_setup,
        "journal-only NMI execution must not mutate durable VM state"
    );
    stop(f).await;
}

/// ADR-053 O2a online resize holds the same per-VM single-writer lock as
/// StopVm/StartVm/DeleteVm, so a lifecycle transition accepted concurrently
/// cannot interleave with storage/device mutation. A deterministic
/// generation refusal among the racing operations still terminalizes with
/// its typed contract error (never quarantine/InspectRequired).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn online_resize_serializes_with_same_vm_lifecycle_and_delete() {
    struct LifecycleRaceRuntime {
        active: Mutex<std::collections::HashMap<OperationId, Vec<OperationSubject>>>,
        overlaps: Mutex<Vec<String>>,
        seen_locks: Mutex<std::collections::HashMap<String, Vec<OperationSubject>>>,
        active_total: AtomicUsize,
        max_total: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for LifecycleRaceRuntime {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let request = CanonicalRequest::try_from_value(&op.request)
                .expect("canonical request")
                .expect("canonical envelope");
            let locks = request.command.lock_subjects();
            {
                let mut active = self.active.lock().unwrap();
                for (other_id, other_locks) in active.iter() {
                    for lock in &locks {
                        if other_locks.contains(lock) {
                            self.overlaps.lock().unwrap().push(format!(
                                "{} overlapped {} on {lock:?}",
                                op.operation.id, other_id
                            ));
                        }
                    }
                }
                active.insert(op.operation.id.clone(), locks.clone());
            }
            self.seen_locks
                .lock()
                .unwrap()
                .insert(op.operation.id.to_string(), locks);
            let total = self.active_total.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_total.fetch_max(total, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.active_total.fetch_sub(1, Ordering::SeqCst);
            self.active.lock().unwrap().remove(&op.operation.id);
            if matches!(
                &request.command,
                MutationCommand::ResizeVolume { volume_id, .. } if volume_id.as_str() == "vol-b"
            ) {
                return Err(RuntimeFailure::VolumeGenerationMismatch);
            }
            Ok(None)
        }
    }

    let f = fixture();
    let vm_id = VmId::new("vm-a").unwrap();
    f.authority
        .submit(submit("vm-a", "create-vm"))
        .await
        .unwrap();
    f.authority
        .submit(submit_attach_volume(
            "vm-a",
            "disk-a",
            "vol-a",
            "attach-vol-a",
        ))
        .await
        .unwrap();
    let mut second_attach = submit_attach_volume("vm-a", "disk-b", "vol-b", "attach-vol-b");
    second_attach.expected_vm_version = Some(ResourceVersion::new(2).unwrap());
    f.authority.submit(second_attach).await.unwrap();
    f.authority
        .submit(submit_start_version("vm-a", "start-vm", 3))
        .await
        .unwrap();
    f.authority
        .persist_observed_vm_state(vm_id.clone(), ObservedPowerState::Running)
        .await
        .unwrap();
    let setup_runtime = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        result: None,
    });
    let setup_executor = JournalExecutor::start(f.execution.clone(), setup_runtime, 1, 8).unwrap();
    let setup_scan = setup_executor.scan_ready().await.unwrap();
    assert_eq!(setup_scan.scheduled.len(), 4);
    let setup_report = setup_executor.shutdown().await.unwrap();
    assert_eq!(setup_report.completed, 4);
    assert!(setup_report.failures.is_empty());

    let version = f
        .authority
        .vm(vm_id.clone())
        .await
        .unwrap()
        .resource_version
        .get();
    let resize_submission = |volume: &str, attachment: &str, op: &str| SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: None,
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: format!("external-{op}"),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::ResizeVolume {
            volume_id: VolumeId::new(volume).unwrap(),
            source_generation: ResourceVersion::new(3).unwrap(),
            expected_generation: ResourceVersion::new(3).unwrap(),
            backend_class: "local".to_owned(),
            size_bytes: 8192,
            current_size_bytes: 4096,
            image_type: Some("raw".to_owned()),
            migratable: Some(true),
            nfs_mount_path: None,
            nfs_fsid: None,
            owner_id: "u-operator".to_owned(),
            volume_kind: "data".to_owned(),
            attached_vm_id: Some(vm_id.clone()),
            online: true,
            attachment_id: Some(attachment.to_owned()),
        },
    };
    f.authority
        .submit(resize_submission("vol-a", "disk-a", "resize-vol-a"))
        .await
        .unwrap();
    f.authority
        .submit(resize_submission("vol-b", "disk-b", "resize-vol-b"))
        .await
        .unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("stop-vm").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("stop-vm").unwrap(),
            expected_vm_version: Some(ResourceVersion::new(version).unwrap()),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-stop-vm".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StopVm {
                vm_id: vm_id.clone(),
            },
        })
        .await
        .unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("start-vm-race").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("start-vm-race").unwrap(),
            expected_vm_version: Some(ResourceVersion::new(version + 1).unwrap()),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-start-vm-race".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::StartVm {
                vm_id: vm_id.clone(),
            },
        })
        .await
        .unwrap();
    f.authority
        .submit(SubmitMutation {
            operation_id: OperationId::new("delete-vm-race").unwrap(),
            idempotency_scope: "test".into(),
            idempotency_key: IdempotencyKey::new("delete-vm-race").unwrap(),
            expected_vm_version: Some(ResourceVersion::new(version + 2).unwrap()),
            metadata: OperationRequestMetadata {
                requested_by: "test-requester".to_owned(),
                external_operation_id: "external-delete-vm-race".to_owned(),
                request_unix_ms: 1_700_000_000_000,
                legacy_generation: None,
            },
            command: MutationCommand::DeleteVm {
                vm_id: vm_id.clone(),
            },
        })
        .await
        .unwrap();

    let runtime = Arc::new(LifecycleRaceRuntime {
        active: Mutex::new(std::collections::HashMap::new()),
        overlaps: Mutex::new(Vec::new()),
        seen_locks: Mutex::new(std::collections::HashMap::new()),
        active_total: AtomicUsize::new(0),
        max_total: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 4, 8).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(
        scan.scheduled.len(),
        5,
        "both resizes plus stop/start/delete are scheduled"
    );
    let report = executor.shutdown().await.unwrap();
    assert_eq!(
        report.completed, 5,
        "all racing operations terminalize: {report:?}"
    );
    assert!(report.failures.is_empty(), "{report:?}");
    assert!(
        runtime.overlaps.lock().unwrap().is_empty(),
        "online resize must never overlap stop/start/delete on the same VM: {:?}",
        runtime.overlaps.lock().unwrap()
    );
    assert_eq!(
        runtime.max_total.load(Ordering::SeqCst),
        1,
        "every racing operation shares the VM single-writer lock"
    );
    let vm_lock = OperationSubject::Vm(vm_id);
    let vol_a = OperationSubject::Volume(VolumeId::new("vol-a").unwrap());
    let vol_b = OperationSubject::Volume(VolumeId::new("vol-b").unwrap());
    {
        let seen = runtime.seen_locks.lock().unwrap();
        assert_eq!(
            seen.get("resize-vol-a"),
            Some(&vec![vm_lock.clone(), vol_a]),
            "resize locks the attached VM and its own backing volume"
        );
        assert_eq!(
            seen.get("resize-vol-b"),
            Some(&vec![vm_lock.clone(), vol_b]),
            "second resize has an independent volume lock but shares the VM lock"
        );
        for op in ["stop-vm", "start-vm-race", "delete-vm-race"] {
            assert_eq!(
                seen.get(op),
                Some(&vec![vm_lock.clone()]),
                "{op} must lock the same VM subject"
            );
        }
    }
    let resize_a = f
        .authority
        .operation(OperationId::new("resize-vol-a").unwrap())
        .await
        .unwrap();
    assert_eq!(resize_a.operation.status, OperationStatus::Succeeded);
    let resize_b = f
        .authority
        .operation(OperationId::new("resize-vol-b").unwrap())
        .await
        .unwrap();
    assert_eq!(resize_b.operation.status, OperationStatus::Failed);
    assert!(resize_b.recovery_assessment.is_none());
    assert_eq!(
        resize_b.error,
        Some(serde_json::json!({"code": "VOLUME_GENERATION_MISMATCH"})),
        "stale generation must fail closed with its typed error under the race"
    );
    for op in ["stop-vm", "start-vm-race", "delete-vm-race"] {
        assert_eq!(
            f.authority
                .operation(OperationId::new(op).unwrap())
                .await
                .unwrap()
                .operation
                .status,
            OperationStatus::Succeeded,
            "{op} must succeed after serialized execution"
        );
    }
    let resumed = JournalExecutor::start(
        f.execution.clone(),
        Arc::new(Counting {
            calls: AtomicUsize::new(0),
            result: None,
        }),
        1,
        2,
    )
    .unwrap();
    let scan = resumed.scan_ready().await.unwrap();
    assert!(scan.scheduled.is_empty());
    assert!(scan.inspect_required.is_empty());
    assert!(scan.quarantined.is_empty());
    resumed.shutdown().await.unwrap();
    stop(f).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn volume_operations_serialize_by_volume() {
    struct VolumeConcurrency {
        active: Mutex<std::collections::HashMap<OperationSubject, usize>>,
        active_total: AtomicUsize,
        max_total: AtomicUsize,
        max_same: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for VolumeConcurrency {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let total = self.active_total.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_total.fetch_max(total, Ordering::SeqCst);
            {
                let mut active = self.active.lock().unwrap();
                let current = active.entry(op.operation.subject.clone()).or_default();
                *current += 1;
                self.max_same.fetch_max(*current, Ordering::SeqCst);
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            {
                let mut active = self.active.lock().unwrap();
                *active.get_mut(&op.operation.subject).unwrap() -= 1;
            }
            self.active_total.fetch_sub(1, Ordering::SeqCst);
            Ok(None)
        }
    }

    let f = fixture();
    f.authority
        .submit(submit_snapshot_volume("vol-a", "a1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-a", "a2"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-b", "b1"))
        .await
        .unwrap();
    let runtime = Arc::new(VolumeConcurrency {
        active: Mutex::new(std::collections::HashMap::new()),
        active_total: AtomicUsize::new(0),
        max_total: AtomicUsize::new(0),
        max_same: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 3).unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 3);
    assert!(report.failures.is_empty());
    assert_eq!(
        runtime.max_same.load(Ordering::SeqCst),
        1,
        "operations on the same volume must never overlap"
    );
    assert_eq!(
        runtime.max_total.load(Ordering::SeqCst),
        2,
        "different volumes must execute independently"
    );
    stop(f).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn different_volumes_do_not_share_vm_quarantine() {
    struct SubjectRuntime {
        completed: AtomicUsize,
        notify: tokio::sync::Notify,
    }
    #[async_trait]
    impl CoreVmRuntime for SubjectRuntime {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let result = if op.operation.id.as_str() == "vfail" {
                Ok(Some(serde_json::Value::String("not-object".into())))
            } else {
                Ok(None)
            };
            self.completed.fetch_add(1, Ordering::SeqCst);
            self.notify.notify_waiters();
            result
        }
    }

    let f = fixture();
    f.authority
        .submit(submit_snapshot_volume("vol-a", "vfail"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-b", "vok"))
        .await
        .unwrap();
    f.authority
        .submit(submit("vm-a", "create-a"))
        .await
        .unwrap();
    let runtime = Arc::new(SubjectRuntime {
        completed: AtomicUsize::new(0),
        notify: tokio::sync::Notify::new(),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 3, 4).unwrap();
    executor.scan_ready().await.unwrap();
    while runtime.completed.load(Ordering::SeqCst) < 3 {
        runtime.notify.notified().await;
    }
    // The scheduler records the failure event after the task returns; wait
    // for that bookkeeping before the next scan observes the quarantine.
    let mut events = Vec::new();
    for _ in 0..200 {
        events = executor.drain_failure_events();
        if !events.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(events.len(), 1, "only the failing volume op failed");
    assert_eq!(
        events[0].subject,
        OperationSubject::Volume(cellhv_core_types::VolumeId::new("vol-a").unwrap())
    );

    f.authority
        .submit(submit_snapshot_volume("vol-a", "v2"))
        .await
        .unwrap();
    f.authority
        .submit(submit_snapshot_volume("vol-b", "v3"))
        .await
        .unwrap();
    f.authority
        .submit(submit_start("vm-a", "vm-start"))
        .await
        .unwrap();
    let report = executor.scan_ready().await.unwrap();
    assert!(
        report
            .quarantined
            .contains(&OperationId::new("v2").unwrap()),
        "the failed volume must stay quarantined: {report:?}"
    );
    assert!(
        report.scheduled.contains(&OperationId::new("v3").unwrap()),
        "a different volume must not inherit the quarantine: {report:?}"
    );
    assert!(
        report
            .scheduled
            .contains(&OperationId::new("vm-start").unwrap()),
        "an unrelated VM must not inherit a volume quarantine: {report:?}"
    );
    assert!(!report.scheduled.contains(&OperationId::new("v2").unwrap()));
    executor.shutdown().await.unwrap();
    stop(f).await;
}

fn submit_attach_volume(vm: &str, disk: &str, volume: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::ONE),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::AttachVolume {
            vm_id: VmId::new(vm).unwrap(),
            attachment: cellhv_core_types::StorageAttachmentRef {
                attachment_id: disk.to_owned(),
                storage_ref: volume.to_owned(),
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
            },
            online: false,
        },
    }
}

fn submit_detach_volume(
    vm: &str,
    disk: &str,
    volume: &str,
    op: &str,
    expected_vm_version: u64,
) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: Some(ResourceVersion::new(expected_vm_version).unwrap()),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::DetachVolume {
            vm_id: VmId::new(vm).unwrap(),
            attachment_id: disk.to_owned(),
            storage_ref: volume.to_owned(),
        },
    }
}

fn submit_delete_volume(volume: &str, op: &str) -> SubmitMutation {
    SubmitMutation {
        operation_id: OperationId::new(op).unwrap(),
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(op).unwrap(),
        expected_vm_version: None,
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::DeleteVolume {
            volume_id: VolumeId::new(volume).unwrap(),
            source_generation: ResourceVersion::new(5).unwrap(),
            expected_generation: ResourceVersion::new(4).unwrap(),
            backend_class: "local".to_owned(),
            nfs_mount_path: None,
            nfs_fsid: None,
            image_type: None,
            migratable: None,
            owner_id: "u-operator".to_owned(),
            volume_kind: "data".to_owned(),
            create_reclaim_operation_id: None,
            create_reclaim_vm_id: None,
        },
    }
}

#[test]
fn lock_subjects_for_entry_is_canonical_for_multi_subject_commands() {
    let source = VolumeId::new("vol-z").unwrap();
    let target = VolumeId::new("vol-a").unwrap();
    let command = MutationCommand::CloneVolume {
        source_volume_id: source.clone(),
        target_volume_id: target.clone(),
        snapshot_name: "snap-1".to_owned(),
        source_generation: ResourceVersion::new(3).unwrap(),
    };
    let request = serde_json::json!({
        "command": serde_json::to_value(command).unwrap(),
        "expected_vm_version": null,
    });
    let entry = OperationJournalEntry {
        operation: Operation {
            id: OperationId::new("clone-locks").unwrap(),
            kind: cellhv_core_types::OperationKind::CloneVolume,
            subject: OperationSubject::Volume(target.clone()),
            status: cellhv_core_types::OperationStatus::Accepted,
            request_fingerprint: "fingerprint".to_owned(),
            attempt_count: 0,
            max_attempts: 3,
        },
        request,
        result: None,
        error: None,
        request_metadata: None,
        recovery_assessment: None,
        update_vm_effect: None,
        update_vm_platform_assigned: None,
    };
    assert_eq!(
        lock_subjects_for_entry(&entry),
        vec![
            OperationSubject::Volume(target),
            OperationSubject::Volume(source),
        ],
        "the executor must acquire the same canonical sorted lock order"
    );

    let malformed = OperationJournalEntry {
        operation: Operation {
            id: OperationId::new("malformed-locks").unwrap(),
            subject: OperationSubject::Vm(VmId::new("vm-a").unwrap()),
            ..entry.operation.clone()
        },
        request: serde_json::json!({"not": "an envelope"}),
        ..entry
    };
    assert_eq!(
        lock_subjects_for_entry(&malformed),
        vec![OperationSubject::Vm(VmId::new("vm-a").unwrap())],
        "unparseable entries fall back to their journal subject"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn attach_detach_and_delete_serialize_on_shared_volume_lock() {
    struct LockOverlapRuntime {
        active: Mutex<std::collections::HashMap<OperationId, Vec<OperationSubject>>>,
        overlaps: Mutex<Vec<String>>,
        seen_locks: Mutex<std::collections::HashMap<String, Vec<OperationSubject>>>,
        active_total: AtomicUsize,
        max_total: AtomicUsize,
    }
    #[async_trait]
    impl CoreVmRuntime for LockOverlapRuntime {
        async fn execute(
            &self,
            op: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            let request = CanonicalRequest::try_from_value(&op.request)
                .expect("canonical request")
                .expect("canonical envelope");
            let locks = request.command.lock_subjects();
            {
                let mut active = self.active.lock().unwrap();
                for (other_id, other_locks) in active.iter() {
                    for lock in &locks {
                        if other_locks.contains(lock) {
                            self.overlaps.lock().unwrap().push(format!(
                                "{} overlapped {} on {lock:?}",
                                op.operation.id, other_id
                            ));
                        }
                    }
                }
                active.insert(op.operation.id.clone(), locks.clone());
            }
            self.seen_locks
                .lock()
                .unwrap()
                .insert(op.operation.id.to_string(), locks);
            let total = self.active_total.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_total.fetch_max(total, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            self.active_total.fetch_sub(1, Ordering::SeqCst);
            self.active.lock().unwrap().remove(&op.operation.id);
            Ok(None)
        }
    }

    let f = fixture();
    f.authority
        .submit(submit("vm-a", "create-vm"))
        .await
        .unwrap();
    f.authority
        .submit(submit_attach_volume(
            "vm-a",
            "disk-a",
            "vol-a",
            "attach-vol",
        ))
        .await
        .unwrap();
    f.authority
        .submit(submit_detach_volume(
            "vm-a",
            "disk-a",
            "vol-a",
            "detach-vol",
            2,
        ))
        .await
        .unwrap();
    f.authority
        .submit(submit_delete_volume("vol-a", "delete-vol"))
        .await
        .unwrap();
    let runtime = Arc::new(LockOverlapRuntime {
        active: Mutex::new(std::collections::HashMap::new()),
        overlaps: Mutex::new(Vec::new()),
        seen_locks: Mutex::new(std::collections::HashMap::new()),
        active_total: AtomicUsize::new(0),
        max_total: AtomicUsize::new(0),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 4, 8).unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor.shutdown().await.unwrap();
    assert_eq!(
        report.completed, 4,
        "all four operations complete: {report:?}"
    );
    assert!(report.failures.is_empty(), "{report:?}");
    assert!(
        runtime.overlaps.lock().unwrap().is_empty(),
        "overlapping lock subjects must never execute concurrently: {:?}",
        runtime.overlaps.lock().unwrap()
    );
    assert_eq!(
        runtime.max_total.load(Ordering::SeqCst),
        2,
        "create (VM lock) and delete (volume lock) are disjoint and may run together"
    );
    let (attach_locks, detach_locks, delete_locks) = {
        let seen = runtime.seen_locks.lock().unwrap();
        (
            seen.get("attach-vol").cloned(),
            seen.get("detach-vol").cloned(),
            seen.get("delete-vol").cloned(),
        )
    };
    let vm = OperationSubject::Vm(VmId::new("vm-a").unwrap());
    let volume = OperationSubject::Volume(VolumeId::new("vol-a").unwrap());
    assert_eq!(
        attach_locks,
        Some(vec![vm.clone(), volume.clone()]),
        "attach must lock both its VM and backing volume"
    );
    assert_eq!(
        detach_locks,
        Some(vec![vm, volume.clone()]),
        "detach must lock both its VM and backing volume"
    );
    assert_eq!(
        delete_locks,
        Some(vec![volume]),
        "delete locks the volume and serializes against attach/detach"
    );
    stop(f).await;
}

fn submit_migrate(
    vm: &str,
    migration: &str,
    role: cellhv_core_types::MigrationRole,
    expected_version: u64,
) -> SubmitMutation {
    let migration_id = cellhv_core_types::MigrationId::new(migration).unwrap();
    let operation_id = cellhv_core_types::migration_operation_id(&migration_id, role).unwrap();
    SubmitMutation {
        operation_id,
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(format!("migrate-{migration}-{role}")).unwrap(),
        expected_vm_version: Some(ResourceVersion::new(expected_version).unwrap()),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-migrate".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::MigrateVm {
            migration_id,
            vm_id: VmId::new(vm).unwrap(),
            role,
            peer_node_id: cellhv_core_types::HostId::new("peer-node").unwrap(),
            mode: cellhv_core_types::MigrationMode::SharedStorageMemory,
            expected_placement_generation: ResourceVersion::new(2).unwrap(),
            handoff_epoch: ResourceVersion::new(2).unwrap(),
            receiver_url: "tcp://192.0.2.10:49152".to_owned(),
            destination_vm_definition: None,
            downtime_ms: None,
            timeout_s: None,
            timeout_strategy: None,
            connections: None,
            stream_security: 0,
            migration_tls_ca_sha256: String::new(),
        },
    }
}

fn submit_cancel(
    vm: &str,
    migration: &str,
    target_role: cellhv_core_types::MigrationRole,
    expected_version: u64,
) -> SubmitMutation {
    let migration_id = cellhv_core_types::MigrationId::new(migration).unwrap();
    let target_operation_id =
        cellhv_core_types::migration_operation_id(&migration_id, target_role).unwrap();
    let operation_id =
        cellhv_core_types::migration_cancel_operation_id(&migration_id, target_role).unwrap();
    SubmitMutation {
        operation_id,
        idempotency_scope: "test".into(),
        idempotency_key: IdempotencyKey::new(format!("cancel-{migration}-{target_role}")).unwrap(),
        expected_vm_version: Some(ResourceVersion::new(expected_version).unwrap()),
        metadata: OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-cancel".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        },
        command: MutationCommand::CancelMigration {
            migration_id,
            vm_id: VmId::new(vm).unwrap(),
            target_role,
            target_operation_id,
            expected_placement_generation: ResourceVersion::new(2).unwrap(),
            handoff_epoch: ResourceVersion::new(2).unwrap(),
        },
    }
}

#[test]
fn migration_runtime_failure_codes_and_lock_subjects_are_explicit() {
    let expected = [
        (RuntimeFailure::MigrationInProgress, "MIGRATION_IN_PROGRESS"),
        (
            RuntimeFailure::MigrationPreconditionFailed,
            "MIGRATION_PRECONDITION_FAILED",
        ),
        (
            RuntimeFailure::MigrationLeaseConflict,
            "MIGRATION_LEASE_CONFLICT",
        ),
        (
            RuntimeFailure::MigrationDestConflict,
            "MIGRATION_DEST_CONFLICT",
        ),
        (
            RuntimeFailure::MigrationNetworkUnisolated,
            "MIGRATION_NETWORK_UNISOLATED",
        ),
        (
            RuntimeFailure::MigrationDestCapacity,
            "MIGRATION_DEST_CAPACITY",
        ),
        (
            RuntimeFailure::MigrationUnsupportedLocalStorage,
            "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
        ),
        (
            RuntimeFailure::MigrationUnsupportedQcow2,
            "MIGRATION_UNSUPPORTED_QCOW2",
        ),
        (
            RuntimeFailure::MigrationVolumeReadOnly,
            "MIGRATION_VOLUME_READ_ONLY",
        ),
        (
            RuntimeFailure::MigrationUnsupportedNetwork,
            "MIGRATION_UNSUPPORTED_NETWORK",
        ),
        (
            RuntimeFailure::MigrationDiskBufferedIo,
            "MIGRATION_DISK_BUFFERED_IO",
        ),
        (
            RuntimeFailure::MigrationMemoryNotShared,
            "MIGRATION_MEMORY_NOT_SHARED",
        ),
        (
            RuntimeFailure::MigrationCutoverUnknown,
            "MIGRATION_CUTOVER_UNKNOWN",
        ),
        (
            RuntimeFailure::MigrationActivationFailed,
            "MIGRATION_ACTIVATION_FAILED",
        ),
        (
            RuntimeFailure::MigrationSourceResumed,
            "MIGRATION_SOURCE_RESUMED",
        ),
        (
            RuntimeFailure::MigrationTimeoutCanceled,
            "MIGRATION_TIMEOUT_CANCELED",
        ),
        (
            RuntimeFailure::MigrationDiskSpecUnresolved,
            "MIGRATION_DISK_SPEC_UNRESOLVED",
        ),
        (
            RuntimeFailure::MigrationUnsupportedNat,
            "MIGRATION_UNSUPPORTED_NAT",
        ),
        (
            RuntimeFailure::MigrationCpuIncompatible,
            "MIGRATION_CPU_INCOMPATIBLE",
        ),
        (
            RuntimeFailure::MigrationDestPathMismatch,
            "MIGRATION_DEST_PATH_MISMATCH",
        ),
        (
            RuntimeFailure::MigrationPauseFirstUnsupported,
            "MIGRATION_PAUSE_FIRST_UNSUPPORTED",
        ),
        (
            RuntimeFailure::MigrationVmUnhealthy,
            "MIGRATION_VM_UNHEALTHY",
        ),
        (RuntimeFailure::MigrationSeedLocal, "MIGRATION_SEED_LOCAL"),
        (
            RuntimeFailure::MigrationTlsUnsupported,
            "MIGRATION_TLS_UNSUPPORTED",
        ),
        (
            RuntimeFailure::MigrationTlsMaterialMissing,
            "MIGRATION_TLS_MATERIAL_MISSING",
        ),
        (
            RuntimeFailure::MigrationTlsMaterialInvalid,
            "MIGRATION_TLS_MATERIAL_INVALID",
        ),
        (
            RuntimeFailure::MigrationTlsMaterialExpired,
            "MIGRATION_TLS_MATERIAL_EXPIRED",
        ),
        (
            RuntimeFailure::MigrationTlsTrustMismatch,
            "MIGRATION_TLS_TRUST_MISMATCH",
        ),
        (
            RuntimeFailure::MigrationTlsHandshakeFailed,
            "MIGRATION_TLS_HANDSHAKE_FAILED",
        ),
        (
            RuntimeFailure::MigrationAntiAffinity,
            "MIGRATION_ANTI_AFFINITY",
        ),
        (
            RuntimeFailure::MigrationSourceUnreachable,
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
        (
            RuntimeFailure::MigrationDestUnreachable,
            "MIGRATION_DEST_UNREACHABLE",
        ),
        (
            RuntimeFailure::MigrationDidNotConverge,
            "MIGRATION_DID_NOT_CONVERGE",
        ),
    ];
    for (failure, code) in expected {
        assert_eq!(failure.code(), code);
        assert_eq!(failure.into_json(), serde_json::json!({"code": code}));
    }

    for role in [
        cellhv_core_types::MigrationRole::Source,
        cellhv_core_types::MigrationRole::Destination,
    ] {
        let command = submit_migrate("vm-a", "mig-lock", role, 1).command;
        let request = serde_json::json!({
            "command": serde_json::to_value(command).unwrap(),
            "expected_vm_version": 1,
        });
        let entry = OperationJournalEntry {
            operation: Operation {
                id: OperationId::new(format!("mig-{role}")).unwrap(),
                kind: OperationKind::MigrateVm,
                subject: OperationSubject::Vm(VmId::new("vm-a").unwrap()),
                status: OperationStatus::Accepted,
                request_fingerprint: "fingerprint".to_owned(),
                attempt_count: 0,
                max_attempts: 3,
            },
            request,
            result: None,
            error: None,
            request_metadata: None,
            recovery_assessment: None,
            update_vm_effect: None,
            update_vm_platform_assigned: None,
        };
        assert_eq!(
            lock_subjects_for_entry(&entry),
            vec![OperationSubject::Vm(VmId::new("vm-a").unwrap())],
            "the {role} migration role must hold the VM single-writer lock"
        );
    }

    let cancel_command = submit_cancel(
        "vm-a",
        "mig-lock",
        cellhv_core_types::MigrationRole::Source,
        1,
    )
    .command;
    let cancel = OperationJournalEntry {
        operation: Operation {
            id: OperationId::new("cancel-mig-lock").unwrap(),
            kind: OperationKind::CancelMigration,
            subject: OperationSubject::Vm(VmId::new("vm-a").unwrap()),
            status: OperationStatus::Accepted,
            request_fingerprint: "fingerprint".to_owned(),
            attempt_count: 0,
            max_attempts: 3,
        },
        request: serde_json::json!({
            "command": serde_json::to_value(cancel_command).unwrap(),
            "expected_vm_version": 1,
        }),
        result: None,
        error: None,
        request_metadata: None,
        recovery_assessment: None,
        update_vm_effect: None,
        update_vm_platform_assigned: None,
    };
    assert!(
        lock_subjects_for_entry(&cancel).is_empty(),
        "cancel is an effect-free control and must not wait on the migration's VM lock"
    );
}

#[tokio::test]
async fn migration_deterministic_refusal_is_terminal_failed_with_contract_code() {
    struct RefuseMigration;
    #[async_trait]
    impl CoreVmRuntime for RefuseMigration {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            if entry.operation.kind == OperationKind::MigrateVm {
                Err(RuntimeFailure::MigrationDestConflict)
            } else {
                Ok(None)
            }
        }
    }
    let f = fixture();
    f.authority
        .submit(submit("vm-1", "create-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_migrate(
            "vm-1",
            "mig-refusal",
            cellhv_core_types::MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let migration_id = cellhv_core_types::MigrationId::new("mig-refusal").unwrap();
    let operation_id = cellhv_core_types::migration_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Destination,
    )
    .unwrap();
    let executor =
        JournalExecutor::start(f.execution.clone(), Arc::new(RefuseMigration), 1, 4).unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 2, "create and migrate both completed");
    let entry = f.authority.operation(operation_id.clone()).await.unwrap();
    assert_eq!(entry.operation.status, OperationStatus::Failed);
    assert_eq!(
        entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("MIGRATION_DEST_CONFLICT"),
        "the contract refusal code must survive the executor boundary"
    );
    assert!(
        report
            .failures
            .iter()
            .all(|failure| failure.operation_id.as_ref() != Some(&operation_id)),
        "a deterministic pre-send refusal is terminal Failed, not ambiguous/inspect-required"
    );
    stop(f).await;
}

/// Issue #1247: a typed `MigrationTimeoutCanceled` outcome is a definite
/// source-still-running failure. The executor must terminalise it as `Failed`
/// with the typed `MIGRATION_TIMEOUT_CANCELED` code (never
/// `InspectRequired`/`OutcomeUnknown`), because the runtime only emits it after
/// observed source-resumed proof.
#[tokio::test]
async fn migration_timeout_canceled_is_terminal_failed_with_typed_code() {
    struct TimeoutCanceledMigration;
    #[async_trait]
    impl CoreVmRuntime for TimeoutCanceledMigration {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            if entry.operation.kind == OperationKind::MigrateVm {
                Err(RuntimeFailure::MigrationTimeoutCanceled)
            } else {
                Ok(None)
            }
        }
    }
    let f = fixture();
    f.authority
        .submit(submit("vm-1", "create-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_migrate(
            "vm-1",
            "mig-timeout-canceled",
            cellhv_core_types::MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let migration_id = cellhv_core_types::MigrationId::new("mig-timeout-canceled").unwrap();
    let operation_id = cellhv_core_types::migration_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Destination,
    )
    .unwrap();
    let executor = JournalExecutor::start(
        f.execution.clone(),
        Arc::new(TimeoutCanceledMigration),
        1,
        4,
    )
    .unwrap();
    executor.scan_ready().await.unwrap();
    let report = executor.shutdown().await.unwrap();
    assert_eq!(report.completed, 2, "create and migrate both completed");
    let entry = f.authority.operation(operation_id.clone()).await.unwrap();
    assert_eq!(entry.operation.status, OperationStatus::Failed);
    assert_eq!(
        entry
            .error
            .as_ref()
            .and_then(|error| error.get("code"))
            .and_then(serde_json::Value::as_str),
        Some("MIGRATION_TIMEOUT_CANCELED"),
        "the typed timeout-canceled code must survive the executor boundary"
    );
    assert!(
        report
            .failures
            .iter()
            .all(|failure| failure.operation_id.as_ref() != Some(&operation_id)),
        "a proven timeout-canceled outcome is terminal Failed, not inspect-required"
    );
    stop(f).await;
}

#[tokio::test]
async fn migration_post_send_unknown_is_inspect_required_quarantined_and_never_retried() {
    struct PostSendUnknown {
        calls: std::sync::Mutex<Vec<OperationKind>>,
        sentinel_started: tokio::sync::Notify,
    }
    #[async_trait]
    impl CoreVmRuntime for PostSendUnknown {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.lock().unwrap().push(entry.operation.kind);
            match entry.operation.kind {
                OperationKind::MigrateVm => Err(RuntimeFailure::MigrationCutoverUnknown),
                _ => {
                    // The scheduler has concurrency 1, so this unrelated VM's
                    // execute starts only after the preceding migration
                    // failure was classified and marked abandoned.
                    if entry
                        .operation
                        .require_vm_id()
                        .is_ok_and(|vm| vm.as_str() == "vm-2")
                    {
                        self.sentinel_started.notify_one();
                    }
                    Ok(None)
                }
            }
        }
    }
    let f = fixture();
    f.authority
        .submit(submit("vm-1", "create-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_migrate(
            "vm-1",
            "mig-unknown",
            cellhv_core_types::MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    // Unrelated sentinel on another VM, scheduled after the failing migration.
    f.authority
        .submit(submit("vm-2", "create-2"))
        .await
        .unwrap();
    let migration_id = cellhv_core_types::MigrationId::new("mig-unknown").unwrap();
    let migration_op = cellhv_core_types::migration_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Destination,
    )
    .unwrap();
    let runtime = Arc::new(PostSendUnknown {
        calls: std::sync::Mutex::new(Vec::new()),
        sentinel_started: tokio::sync::Notify::new(),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 1, 4).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 3);
    runtime.sentinel_started.notified().await;
    let scan = executor.scan_ready().await.unwrap();
    assert!(
        scan.inspect_required.contains(&migration_op),
        "post-send unknown migration was not marked InspectRequired: {scan:?}"
    );
    // A successor start on the same VM must stay quarantined behind the
    // in-doubt migration and never reach the runtime.
    f.authority
        .submit(submit_start_version("vm-1", "start-after", 1))
        .await
        .unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert!(
        scan.quarantined
            .contains(&OperationId::new("start-after").unwrap()),
        "the in-doubt VM subject must be quarantined"
    );
    let entry = f.authority.operation(migration_op.clone()).await.unwrap();
    assert_eq!(
        entry.operation.status,
        OperationStatus::Running,
        "ambiguous post-send outcome must stay non-terminal"
    );
    assert!(entry.recovery_assessment.is_some());
    let calls = runtime.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![
            OperationKind::CreateVm,
            OperationKind::MigrateVm,
            OperationKind::CreateVm
        ],
        "post-send unknown must never be retried or allow a same-VM start"
    );
    let report = executor.shutdown().await.unwrap();
    assert!(report.failures.iter().any(|failure| {
        failure.code == ExecutionFailureCode::MigrationCutoverUnknown
            && failure.operation_id.as_ref() == Some(&migration_op)
    }));
    assert!(
        report
            .failures
            .iter()
            .all(|failure| { failure.code != ExecutionFailureCode::MigrationActivationFailed }),
        "the migration cutover-unknown code must be preserved"
    );
    stop(f).await;
}

#[tokio::test]
async fn cancel_migration_runs_while_migration_role_holds_vm_lock() {
    struct CancelDuringMigration {
        migration_entered: tokio::sync::Notify,
        release_migration: tokio::sync::Semaphore,
        cancel_completed: Arc<tokio::sync::Notify>,
    }
    #[async_trait]
    impl CoreVmRuntime for CancelDuringMigration {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            match entry.operation.kind {
                OperationKind::MigrateVm => {
                    self.migration_entered.notify_one();
                    self.release_migration.acquire().await.unwrap().forget();
                    Ok(None)
                }
                OperationKind::CancelMigration => {
                    self.cancel_completed.notify_one();
                    Ok(None)
                }
                _ => Ok(None),
            }
        }
    }
    let f = fixture();
    f.authority
        .submit(submit("vm-1", "create-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_migrate(
            "vm-1",
            "mig-cancel",
            cellhv_core_types::MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_completed = Arc::new(tokio::sync::Notify::new());
    let runtime = Arc::new(CancelDuringMigration {
        migration_entered: tokio::sync::Notify::new(),
        release_migration: tokio::sync::Semaphore::new(0),
        cancel_completed: cancel_completed.clone(),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 4).unwrap();
    executor.scan_ready().await.unwrap();
    runtime.migration_entered.notified().await;
    f.authority
        .submit(submit_cancel(
            "vm-1",
            "mig-cancel",
            cellhv_core_types::MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    executor.scan_ready().await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        cancel_completed.notified(),
    )
    .await
    .expect("cancel must run without waiting for the migration VM lock");
    let migration_id = cellhv_core_types::MigrationId::new("mig-cancel").unwrap();
    let migration_op = cellhv_core_types::migration_operation_id(
        &migration_id,
        cellhv_core_types::MigrationRole::Destination,
    )
    .unwrap();
    assert_eq!(
        f.authority
            .operation(migration_op)
            .await
            .unwrap()
            .operation
            .status,
        OperationStatus::Running,
        "the migration operation is still holding its VM lock while cancel completed"
    );
    runtime.release_migration.add_permits(1);
    executor.shutdown().await.unwrap();
    stop(f).await;
}

#[tokio::test]
async fn migration_role_lock_serializes_same_vm_start() {
    struct BlockingMigration {
        entered: tokio::sync::Notify,
        release: tokio::sync::Semaphore,
        calls: std::sync::Mutex<Vec<OperationKind>>,
    }
    #[async_trait]
    impl CoreVmRuntime for BlockingMigration {
        async fn execute(
            &self,
            entry: OperationJournalEntry,
        ) -> std::result::Result<Option<serde_json::Value>, RuntimeFailure> {
            self.calls.lock().unwrap().push(entry.operation.kind);
            if entry.operation.kind == OperationKind::MigrateVm {
                self.entered.notify_one();
                self.release.acquire().await.unwrap().forget();
            }
            Ok(None)
        }
    }
    let f = fixture();
    f.authority
        .submit(submit("vm-1", "create-1"))
        .await
        .unwrap();
    f.authority
        .submit(submit_migrate(
            "vm-1",
            "mig-lock-serial",
            cellhv_core_types::MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    f.authority
        .submit(submit_start_version("vm-1", "start-after", 1))
        .await
        .unwrap();
    let runtime = Arc::new(BlockingMigration {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Semaphore::new(0),
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let executor = JournalExecutor::start(f.execution.clone(), runtime.clone(), 2, 4).unwrap();
    let scan = executor.scan_ready().await.unwrap();
    assert_eq!(scan.scheduled.len(), 3);
    runtime.entered.notified().await;
    assert_eq!(
        runtime.calls.lock().unwrap().as_slice(),
        &[OperationKind::CreateVm, OperationKind::MigrateVm],
        "the same-VM StartVm must not execute while MigrateVm holds the VM lock"
    );
    runtime.release.add_permits(1);
    executor.shutdown().await.unwrap();
    assert_eq!(
        runtime.calls.lock().unwrap().as_slice(),
        &[
            OperationKind::CreateVm,
            OperationKind::MigrateVm,
            OperationKind::StartVm
        ],
        "the StartVm runs only after the migration role releases the VM lock"
    );
    stop(f).await;
}

#[test]
fn volume_session_cleanup_failed_failure_retains_original_and_cleanup_evidence() {
    let failure = RuntimeFailure::VolumeSessionCleanupFailed {
        original: Box::new(RuntimeFailure::Conflict),
        original_detail: "stord returned a mismatched explicit handle".to_string(),
        cleanup: "close_volume volume vol-1 handle 'h': backend unavailable".to_string(),
    };
    assert_eq!(failure.code(), "RUNTIME_UNAVAILABLE");
    let json = failure.into_json();
    assert_eq!(json["code"], "RUNTIME_UNAVAILABLE");
    assert_eq!(json["session_cleanup_failed"], true);
    let reason = json["reason"].as_str().expect("reason");
    assert!(
        reason.contains("stord returned a mismatched explicit handle"),
        "{reason}"
    );
    assert!(reason.contains("session close also failed"), "{reason}");
    assert!(
        reason.contains("close_volume volume vol-1 handle 'h': backend unavailable"),
        "{reason}"
    );
    assert_eq!(json["original_error"]["code"], "CONFLICT");
    assert_eq!(
        json["cleanup_failures"],
        "close_volume volume vol-1 handle 'h': backend unavailable"
    );
}

#[test]
fn network_rollback_failed_failure_retains_original_code_and_both_causes() {
    let failure = RuntimeFailure::NetworkAttachmentRollbackFailed {
        original: Box::new(RuntimeFailure::Internal),
        original_detail: "vm-config write failed".to_string(),
        rollback: "detach new port nic-a::net-a: backend unavailable".to_string(),
    };
    assert_eq!(failure.code(), "INTERNAL");
    let json = failure.into_json();
    assert_eq!(json["code"], "INTERNAL");
    assert_eq!(json["rollback_failed"], true);
    let reason = json["reason"].as_str().expect("reason");
    assert!(reason.contains("vm-config write failed"), "{reason}");
    assert!(
        reason.contains("rollback also failed: detach new port nic-a::net-a: backend unavailable"),
        "{reason}"
    );
    assert_eq!(json["original_error"]["code"], "INTERNAL");
    assert_eq!(
        json["rollback_failures"],
        "detach new port nic-a::net-a: backend unavailable"
    );
}

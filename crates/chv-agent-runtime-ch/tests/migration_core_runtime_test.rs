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
    AttemptToken, AuthorityActor, AuthorityActorError, AuthorityActorJoin, AuthorityHandle,
    MigrationCancellationOutcome, MutationCommand, OperationJournalEntry, OperationService,
    OperationServiceError, SubmitMutation, TerminalOutcome,
};
use cellhv_core_types::{
    BootSpec, ComputeSpec, HostId, HostIdentity, HypervisorTuning, IdempotencyKey, MigrationId,
    MigrationMode, MigrationPhase, MigrationRestartClass, MigrationRole, NetworkAttachmentL2,
    NetworkAttachmentRef, ObservedPowerState, Operation, OperationId, OperationKind,
    OperationRequestMetadata, OperationStatus, RequestedPowerState, ResourceVersion,
    StorageAttachmentRef, VmDefinition, VmId,
};
use chv_agent_runtime_ch::core_runtime::CloudHypervisorCoreRuntime;
use chv_agent_runtime_ch::mock::{
    MockCloudHypervisorAdapter, MockHostResourceController, MockStandbyHintState,
};
use chv_errors::ChvError;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

const RECEIVER_URL: &str = "tcp://10.0.0.2:49152";

#[derive(Default)]
struct TestMigrationTlsMaterializerState {
    calls: Vec<(String, String, String, String)>,
    cleanups: Vec<String>,
    next_errors: std::collections::VecDeque<ChvError>,
}

struct TestMigrationTlsMaterializer {
    root: PathBuf,
    state: std::sync::Mutex<TestMigrationTlsMaterializerState>,
}

impl TestMigrationTlsMaterializer {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            state: std::sync::Mutex::new(TestMigrationTlsMaterializerState::default()),
        }
    }

    fn fail_next(&self, error: ChvError) {
        self.state.lock().unwrap().next_errors.push_back(error);
    }

    fn calls(&self) -> Vec<(String, String, String, String)> {
        self.state.lock().unwrap().calls.clone()
    }

    fn cleanup_count(&self) -> usize {
        self.state.lock().unwrap().cleanups.len()
    }
}

#[async_trait::async_trait]
impl chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer
    for TestMigrationTlsMaterializer
{
    async fn materialize(
        &self,
        vm_id: &str,
        migration_id: &str,
        role: &str,
        expected_ca_sha256: &str,
    ) -> Result<PathBuf, ChvError> {
        let injected = {
            let mut state = self.state.lock().unwrap();
            state.calls.push((
                vm_id.to_string(),
                migration_id.to_string(),
                role.to_string(),
                expected_ca_sha256.to_string(),
            ));
            state.next_errors.pop_front()
        };
        if let Some(error) = injected {
            return Err(error);
        }
        let dir = self
            .root
            .join("migration-tls")
            .join(vm_id)
            .join(migration_id)
            .join(role);
        std::fs::create_dir_all(&dir).unwrap();
        Ok(dir)
    }

    async fn cleanup(&self, tls_dir: &std::path::Path, _role: &str) {
        self.state
            .lock()
            .unwrap()
            .cleanups
            .push(tls_dir.display().to_string());
        match std::fs::remove_dir_all(tls_dir) {
            Ok(()) => {}
            Err(error) => assert_eq!(
                error.kind(),
                std::io::ErrorKind::NotFound,
                "test materializer cleanup failed for {}: {error}",
                tls_dir.display()
            ),
        }
    }
}

fn version(value: u64) -> ResourceVersion {
    ResourceVersion::new(value).unwrap()
}

fn migration_definition(vm_id: &str) -> VmDefinition {
    VmDefinition {
        balloon: None,
        id: VmId::new(vm_id).unwrap(),

        display_name: None,
        description: None,
        labels: std::collections::BTreeMap::new(),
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
            qos: None,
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

fn cancel_operation_id(migration_id: &str, role: MigrationRole) -> OperationId {
    OperationId::new(
        cellhv_core_types::migration_cancel_operation_id(
            &MigrationId::new(migration_id).unwrap(),
            role,
        )
        .unwrap()
        .to_string(),
    )
    .unwrap()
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
            destination_vm_definition: None,
            downtime_ms: None,
            timeout_s: None,
            timeout_strategy: None,
            connections: None,
            stream_security: chv_common::migration_tls::MIGRATION_STREAM_SECURITY_TLS_REQUIRED,
            migration_tls_ca_sha256: "a".repeat(64),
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
        update_vm_effect: None,
        update_vm_platform_assigned: None,
    }
}

struct MigrationHarness {
    _dir: TempDir,
    runtime_dir: PathBuf,
    adapter: Arc<MockCloudHypervisorAdapter>,
    controller: Arc<MockHostResourceController>,
    materializer: Arc<TestMigrationTlsMaterializer>,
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
        let materializer = Arc::new(TestMigrationTlsMaterializer::new(runtime_dir.clone()));
        let runtime = Arc::new(
            CloudHypervisorCoreRuntime::new(
                adapter.clone(),
                controller.clone(),
                runtime_dir.clone(),
            )
            .with_migration_tls_materializer(materializer.clone())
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
            materializer,
            runtime,
            authority,
            join: Some(join),
        }
    }

    async fn finish(mut self) {
        let _ = self.authority.shutdown().await;
        if let Some(join) = self.join.take() {
            join.join().await.unwrap();
        }
    }

    /// Stop the sole authority actor so subsequent requests fail with a real
    /// `Unavailable` transport error, then join it before inspecting the store
    /// offline through a separate read-only facade handle.
    async fn stop_authority(&mut self) {
        self.authority.shutdown().await.unwrap();
        if let Some(join) = self.join.take() {
            join.join().await.unwrap();
        }
    }

    fn offline_service(&self) -> OperationService {
        OperationService::open_read_only(&self._dir.path().join("core").join("core.db")).unwrap()
    }

    /// Reopen the durable Core store and spawn a fresh authority actor after a
    /// test deliberately stopped the original actor to inject a transport
    /// failure. Used to prove replay/retry paths converge once authority is
    /// reachable again.
    async fn restart_authority(&mut self) -> AuthorityHandle {
        assert!(
            self.join.is_none(),
            "restart_authority requires the previous actor to be stopped"
        );
        let service =
            OperationService::open_existing(&self._dir.path().join("core").join("core.db"))
                .unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 64).unwrap();
        self.authority = authority.clone();
        self.join = Some(join);
        authority
    }

    fn vm_dir(&self, vm_id: &str) -> PathBuf {
        self.runtime_dir.join("vms").join(vm_id)
    }

    fn tls_snapshot_dir(&self, vm_id: &str, migration_id: &str, role: &str) -> PathBuf {
        self.runtime_dir
            .join("migration-tls")
            .join(vm_id)
            .join(migration_id)
            .join(role)
    }

    async fn wait_for_tls_snapshot_removed(&self, path: &std::path::Path) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if !path.exists() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "expected TLS snapshot {} to be removed",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn write_source_disk_config(&self, vm_id: &str, payload: &serde_json::Value) {
        let vm_dir = self.vm_dir(vm_id);
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(
            vm_dir.join("vm-config.json"),
            serde_json::to_vec(payload).unwrap(),
        )
        .unwrap();
    }

    fn write_valid_source_disk_config(&self, definition: &VmDefinition) {
        let mut disks = Vec::new();
        for storage in &definition.storage {
            let path = storage
                .nfs_mount_path
                .as_deref()
                .and_then(|mount| {
                    chv_hypervisor_api::resources::nfs_volume_locator(
                        mount,
                        storage.storage_ref.as_str(),
                    )
                    .ok()
                })
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("/mnt/chv-shared/{}.img", storage.storage_ref));
            let image_type = match storage.image_type.as_deref() {
                Some(value) if value.eq_ignore_ascii_case("qcow2") => "Qcow2",
                _ => "Raw",
            };
            let mut disk = serde_json::Map::new();
            disk.insert("path".to_owned(), path.into());
            if storage.read_only {
                disk.insert("readonly".to_owned(), true.into());
            }
            disk.insert("id".to_owned(), storage.attachment_id.clone().into());
            disk.insert(
                "serial".to_owned(),
                chv_hypervisor_api::virtio_blk_serial_for_volume_id(storage.storage_ref.as_str())
                    .expect("safe test volume id")
                    .into(),
            );
            disk.insert("image_type".to_owned(), image_type.into());
            if storage.direct.unwrap_or(false) {
                disk.insert("direct".to_owned(), true.into());
            }
            if let Some(qos) = storage.qos {
                if let Some(config) = qos
                    .to_rate_limiter_config()
                    .expect("test migration QoS must be valid")
                {
                    disk.insert("rate_limiter_config".to_owned(), config);
                }
            }
            disks.push(serde_json::Value::Object(disk));
        }
        if let Some(seed_from) = definition
            .storage
            .iter()
            .find_map(|storage| storage.seed_from.as_deref())
        {
            disks.push(serde_json::json!({
                "path": seed_from,
                "readonly": true,
                "image_type": "Raw",
            }));
        }
        let mut payload = serde_json::json!({ "disks": disks });
        if let Some(balloon) = &definition.balloon {
            payload["memory"] = serde_json::json!({ "size": definition.compute.memory_bytes });
            payload["balloon"] = balloon.to_ch_json().expect("valid test balloon");
        }
        if let Some(identity) = &definition.platform {
            let mut platform = serde_json::Map::new();
            platform.insert(
                "system_uuid".to_owned(),
                serde_json::Value::String(identity.uuid.clone()),
            );
            platform.insert(
                "system_serial_number".to_owned(),
                serde_json::Value::String(definition.id.as_str().to_owned()),
            );
            if !identity.oem_strings.is_empty() {
                platform.insert(
                    "oem_strings".to_owned(),
                    serde_json::json!(identity.oem_strings),
                );
            }
            payload["platform"] = serde_json::Value::Object(platform);
        }
        self.write_source_disk_config(definition.id.as_str(), &payload);
    }

    async fn create_running_source(&self, vm_id: &str) -> VmId {
        self.create_running_source_with(migration_definition(vm_id))
            .await
    }

    async fn create_running_source_with(&self, definition: VmDefinition) -> VmId {
        let vm_id = definition.id.clone();
        let vm_name = vm_id.as_str().to_string();
        let platform_identity = definition.platform.clone();
        self.write_valid_source_disk_config(&definition);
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
        if let Some(identity) = platform_identity {
            let mut vms = self.adapter.vms.lock().unwrap();
            if let Some(config) = vms.get_mut(&vm_name) {
                config.platform_identity = Some(identity);
            }
        }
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

    /// Terminalize the claimed operation while its runtime worker is parked,
    /// so every subsequent migration authority write fails closed with the
    /// store's "operation is not running" binding conflict. This is a real
    /// authority write-failure injection that keeps the authority handle and
    /// durable migration record readable for assertions.
    async fn fail_operation_terminally(&self, op_id: &OperationId) {
        self.authority
            .execution_handle()
            .finish(
                op_id.clone(),
                AttemptToken::new("attempt-1").unwrap(),
                TerminalOutcome::Failed(serde_json::json!({"code": "INJECTED_TEST_FAILURE"})),
            )
            .await
            .unwrap();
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

async fn fresh_bound_runtime(
    h: &MigrationHarness,
    activation_timeout: Duration,
) -> Arc<CloudHypervisorCoreRuntime> {
    let runtime = Arc::new(
        CloudHypervisorCoreRuntime::new(
            h.adapter.clone(),
            h.controller.clone(),
            h.runtime_dir.clone(),
        )
        .with_migration_tls_materializer(h.materializer.clone())
        .with_migration_activation_timeout(activation_timeout)
        .with_migration_receiver_ready_timeout(Duration::ZERO),
    );
    runtime.bind_migration_authority(h.authority.clone()).await;
    runtime
}

async fn assert_source_refused(
    h: &MigrationHarness,
    migration_id: &str,
    vm_id: &VmId,
    expected_failure: RuntimeFailure,
    expected_code: &str,
) -> cellhv_core_store_record::MigrationRecord {
    let entry = h
        .submit_and_claim(migrate_submission(
            migration_id,
            vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        expected_failure,
        "{migration_id}"
    );
    let record = h.record(migration_id, MigrationRole::Source).await;
    assert_eq!(
        record.local_phase,
        MigrationPhase::Refused,
        "{migration_id}"
    );
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(expected_code),
        "{migration_id}"
    );
    assert!(record.intent_recorded_at.is_none(), "{migration_id}");
    assert!(record.send_invoked_at.is_none(), "{migration_id}");
    assert!(!record.active, "{migration_id}");
    assert!(record.terminal_at.is_some(), "{migration_id}");
    assert!(h.migration_calls().is_empty(), "{migration_id}");
    assert!(
        h.authority
            .migration_start_fence(vm_id.clone())
            .await
            .unwrap()
            .is_none(),
        "{migration_id}"
    );
    record
}

async fn assert_destination_refused(
    h: &MigrationHarness,
    migration_id: &str,
    vm_id: &VmId,
    expected_failure: RuntimeFailure,
    expected_code: &str,
) -> cellhv_core_store_record::MigrationRecord {
    let entry = h
        .submit_and_claim(migrate_submission(
            migration_id,
            vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        expected_failure,
        "{migration_id}"
    );
    let record = h.record(migration_id, MigrationRole::Destination).await;
    assert_eq!(
        record.local_phase,
        MigrationPhase::Refused,
        "{migration_id}"
    );
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(expected_code),
        "{migration_id}"
    );
    assert!(record.receiver_ready_at.is_none(), "{migration_id}");
    assert!(!record.active, "{migration_id}");
    assert!(record.terminal_at.is_some(), "{migration_id}");
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(!h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()));
    record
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

    let source_tls = h.tls_snapshot_dir("vm-a", "m-src", "source");
    assert!(
        source_tls.is_dir(),
        "source TLS snapshot must exist while the CH send is in flight"
    );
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
    assert!(
        !source_tls.exists(),
        "clean terminal source success must remove the TLS snapshot"
    );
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
    assert!(
        !h.tls_snapshot_dir("vm-a", "m-cancel-pre", "source")
            .exists(),
        "pre-send source cancellation rollback must clean the TLS snapshot"
    );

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
    assert!(
        h.tls_snapshot_dir("vm-a", "m-unknown", "source").is_dir(),
        "post-send unknown source outcome must retain the TLS snapshot"
    );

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
    assert!(
        h.tls_snapshot_dir("vm-a", "m-resumed", "source")
            .is_dir(),
        "MigrationSourceResumed is not clean Ok(()) terminal success; the source TLS snapshot must be retained"
    );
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

/// Issue #1247: the Core runtime resolves the persisted tuning options and
/// forwards them to the adapter; invalid persisted values fail closed before
/// any send.
#[tokio::test]
async fn core_runtime_forwards_resolved_migration_tuning_and_rejects_invalid() {
    use chv_common::migration_tuning::{MigrationSendOptions, MigrationTimeoutStrategy};

    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-tuning-forward").await;
    let mut submission = migrate_submission(
        "m-tuning-forward",
        &vm_id,
        MigrationRole::Source,
        2,
        RECEIVER_URL,
    );
    let MutationCommand::MigrateVm {
        downtime_ms,
        timeout_s,
        timeout_strategy,
        connections,
        ..
    } = &mut submission.command
    else {
        panic!("expected MigrateVm");
    };
    *downtime_ms = Some(750);
    *timeout_s = Some(120);
    *timeout_strategy = Some(MigrationTimeoutStrategy::Ignore);
    *connections = Some(4);
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let source_entry = h.submit_and_claim(submission).await;
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert_eq!(
        h.adapter.migration_send_options.lock().unwrap().as_slice(),
        &[MigrationSendOptions {
            downtime_ms: 750,
            timeout_s: 120,
            timeout_strategy: MigrationTimeoutStrategy::Ignore,
            connections: 4,
        }],
        "persisted non-default tuning must reach the adapter unchanged"
    );

    // Absent legacy fields resolve to the CHV-owned defaults.
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let default_vm = h.create_running_source("vm-tuning-default").await;
    let default_entry = h
        .submit_and_claim(migrate_submission(
            "m-tuning-default",
            &default_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(default_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    {
        let recorded = h.adapter.migration_send_options.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[1], MigrationSendOptions::default());
    }

    // A raw persisted command with an invalid value is refused before any
    // controller or adapter effect; because an active durable record exists,
    // the runtime parks it NeedsAttention (non-terminal fail-closed) instead
    // of fabricating a terminal refusal.
    let bad_vm = h.create_running_source("vm-tuning-invalid").await;
    let mut bad_entry = h
        .submit_and_claim(migrate_submission(
            "m-tuning-invalid",
            &bad_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    bad_entry.request["command"]["downtime_ms"] = serde_json::json!(0);
    let calls_before = h.migration_calls().len();
    assert_eq!(
        h.runtime.execute(bad_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert_eq!(
        h.migration_calls().len(),
        calls_before,
        "invalid persisted tuning must not reach the adapter"
    );
    let bad_record = h.record("m-tuning-invalid", MigrationRole::Source).await;
    assert_eq!(bad_record.local_phase, MigrationPhase::NeedsAttention);
    h.finish().await;
}

/// Issue #1247: a CH worker timeout under `Cancel` that is accompanied by
/// observed source-resumed proof (the mock represents the adapter's typed
/// post-proof error) is a terminal typed `MigrationTimeoutCanceled` failure,
/// not `OutcomeUnknown`/NeedsAttention, and the source fence is cleared.
#[tokio::test]
async fn typed_timeout_canceled_proof_persists_durable_failure_and_clears_source_fence() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-timeout-canceled").await;
    *h.adapter.migration_timeout_canceled.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-timeout-canceled",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTimeoutCanceled
    );
    let record = h.record("m-timeout-canceled", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert_eq!(
        record.intent_clear_reason.as_deref(),
        Some("timeout_canceled")
    );
    assert!(record.intent_cleared_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(!record.active);
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(
        h.tls_snapshot_dir("vm-timeout-canceled", "m-timeout-canceled", "source")
            .is_dir(),
        "MigrationTimeoutCanceled is not clean Ok(()) terminal success; the source TLS snapshot must be retained"
    );
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Running
    );
    // The proof clears the post-send fence: an explicit StartVm is admitted.
    let operation_entry = h
        .runtime
        .execute(entry(
            OperationKind::StartVm,
            "vm-timeout-canceled",
            "op-start-after-timeout-canceled",
            MutationCommand::StartVm {
                vm_id: vm_id.clone(),
            },
        ))
        .await;
    assert_eq!(operation_entry.unwrap(), None);
    h.finish().await;
}

/// Issue #1247: a bare send timeout (`Timeout`/`OutcomeUnknown`) without
/// observed source-resumed proof must stay ambiguous/fail-closed in
/// `NeedsAttention` and must never clear the source fence as a timeout proof.
#[tokio::test]
async fn bare_send_timeout_without_source_resumed_proof_stays_ambiguous() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-timeout-ambiguous").await;
    *h.adapter.migration_timeout.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-timeout-ambiguous",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h.record("m-timeout-ambiguous", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.intent_cleared_at.is_none());
    assert!(record.intent_clear_reason.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("ambiguous post-send timeout must keep the source fence closed");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(
        h.tls_snapshot_dir("vm-timeout-ambiguous", "m-timeout-ambiguous", "source")
            .is_dir(),
        "bare post-send timeout must retain the source TLS snapshot"
    );
    h.finish().await;
}

#[tokio::test]
async fn typed_source_resumed_persistence_failure_keeps_fence_and_returns_non_terminal() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-resume-auth-fail").await;
    *h.adapter.migration_definitive_failure.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-resume-auth-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start and park");
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("source-resumed persistence failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));

    let record = h
        .record("m-src-resume-auth-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.intent_recorded_at.is_some());
    assert!(record.intent_cleared_at.is_none());
    assert!(record.intent_clear_reason.is_none());
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.refusal_code.is_none());
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("failed resumed proof must keep the source fence closed");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    let operation = h.authority.operation(op_id).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);

    // Start-family paths remain fenced while the source-resumed proof is not
    // durable.
    let start_entry = entry(
        OperationKind::StartVm,
        vm_id.as_str(),
        "op-start-blocked-after-resume-failure",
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
        vm_id.as_str(),
        "op-resume-blocked-after-resume-failure",
        MutationCommand::ResumeVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(
        h.runtime.execute(resume_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    // Replay neither returns the terminal SourceResumed proof nor sends or
    // resumes while the durable proof is absent.
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn typed_source_resumed_cancellation_consume_failure_keeps_fence_and_returns_non_terminal() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-resume-consume-fail").await;
    *h.adapter.migration_definitive_failure.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-resume-consume-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_completed_cancellation_drain();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("source-resumed branch should reach cancellation handling");
    h.authority
        .submit(cancel_submission(
            "m-src-resume-consume-fail",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-resume-consume-fail", MigrationRole::Source);
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("cancellation-consume failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&source_entry.operation.id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.intent_recorded_at.is_some());
    assert!(record.intent_cleared_at.is_none());
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.refusal_code.is_none());
    let marker = service
        .migration_cancellation(&cancel_op)
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    let fence = service
        .migration_start_fence_for_vm(&vm_id)
        .unwrap()
        .expect("failed cancellation handling must keep the source fence closed");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    h.finish().await;
}

#[tokio::test]
async fn destination_standby_activation_success_proves_serial_off_standby_and_promotion() {
    let h = MigrationHarness::new().await;
    let mut definition = migration_definition("vm-dst");
    definition.storage[0].attachment_id = "attach-dst".to_owned();
    let vm_id = h.create_destination_vm_with(definition).await;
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
    assert!(
        !h.tls_snapshot_dir("vm-dst", "m-dst", "destination")
            .exists(),
        "clean terminal destination success must remove the TLS snapshot"
    );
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
    let promoted = h.authority.observe_vm_core_state(vm_id).await.unwrap();
    assert_eq!(promoted.status, cellhv_core_store::VmCoreStateStatus::Found);
    assert_eq!(promoted.resource_version, Some(version(2)));
    assert_eq!(
        promoted.requested_power_state,
        Some(RequestedPowerState::Running)
    );
    assert_eq!(
        promoted.observed_power_state,
        Some(ObservedPowerState::Running)
    );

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
        let expected_serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-0").unwrap();
        assert_eq!(
            config.disks[0].serial.as_deref(),
            Some(expected_serial.as_str()),
            "destination disk serial must derive from the durable storage_ref"
        );
        assert_ne!(
            config.disks[0].serial.as_deref(),
            Some(
                chv_hypervisor_api::virtio_blk_serial_for_volume_id("attach-dst")
                    .unwrap()
                    .as_str()
            ),
            "destination attachment id must not become the serial"
        );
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
    let replay_entry = destination_entry.clone();
    let migration_id = MigrationId::new("m-progress").unwrap();
    // Simulate a crash after the durable standby-preparation marker committed
    // and a standby VMM possibly exists. This `Prepared` record has no
    // receiver-ready/receive/cutover marker, so it is still pre-send.
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.adapter.seed_vm("vm-dst", "Created");
    h.authority
        .submit(cancel_submission(
            "m-progress",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-progress", MigrationRole::Destination);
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
    assert!(record.receiver_ready_at.is_none());
    assert!(record.receive_started_at.is_none());
    assert!(record.active);
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst"));
    assert!(h.migration_calls().is_empty());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    let calls_before_replay = h.controller_calls();
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(
        marker.consumed_at.is_none(),
        "pre-send Prepared destination parking must withhold cancellation consumption"
    );
    assert!(marker.outcome.is_none());

    // Replaying the active pre-send NeedsAttention record also withholds the
    // marker (there is still no receiver-ready/receive/cutover boundary).
    assert_eq!(
        h.runtime.execute(replay_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h.record("m-progress", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(h.controller_calls(), calls_before_replay);
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker after pre-send NeedsAttention replay");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("needs-attention destination still fenced");
    assert_eq!(fence.role, MigrationRole::Destination);

    // Operator pre-send finalization makes the record terminal, and terminal
    // replay drains the withheld marker as PreSendRollback with no VM effects.
    let finalized = h
        .authority
        .finalize_migration_needs_attention_pre_send(
            migration_id,
            MigrationRole::Destination,
            op_id,
            MigrationPhase::RolledBack,
            "operator confirmed pre-send standby preparation".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
    assert!(!finalized.active);
    assert!(finalized.terminal_at.is_some());
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker after finalization");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    let replay_runtime = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replay_runtime.execute(replay_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker after terminal replay");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(marker.consumed_at.is_some());
    assert_eq!(h.controller_calls(), calls_before_replay);
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst"));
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
    let destination_tls = h.tls_snapshot_dir("vm-cancel-recv", "m-cancel-recv", "destination");
    assert!(
        destination_tls.is_dir(),
        "destination TLS snapshot must exist while receive is in flight"
    );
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
    h.wait_for_tls_snapshot_removed(&destination_tls).await;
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
async fn destination_active_post_boundary_needs_attention_replay_consumes_pending_cancellation() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-ready-attn-replay").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-ready-attn-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let migration_id = MigrationId::new("m-dst-ready-attn-replay").unwrap();
    let op_id = destination_entry.operation.id.clone();
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    let ready = h
        .authority
        .record_migration_receiver_ready(migration_id, op_id.clone(), None)
        .await
        .unwrap();
    assert!(ready.receiver_ready_at.is_some());
    assert!(ready.receive_started_at.is_none());
    h.adapter.seed_vm("vm-dst-ready-attn-replay", "Created");

    // First restart replay has no pending cancellation and parks the durable
    // active NeedsAttention/CutoverUnknown record past the receiver-ready
    // pre-send boundary.
    assert_eq!(
        h.runtime
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h
        .record("m-dst-ready-attn-replay", MigrationRole::Destination)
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

    // Replaying that already-active post-boundary NeedsAttention record with
    // a pending cancellation must consume it as NeedsAttention without
    // cleanup or a second receive.
    h.authority
        .submit(cancel_submission(
            "m-dst-ready-attn-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-dst-ready-attn-replay", MigrationRole::Destination);
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());
    let controller_calls_before = h.controller_calls();
    let migration_calls_before = h.migration_calls();
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h
        .record("m-dst-ready-attn-replay", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(h.controller_calls(), controller_calls_before);
    assert_eq!(h.migration_calls(), migration_calls_before);
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "post-boundary NeedsAttention replay must not clean standby resources: {calls:?}"
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker after replay");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::NeedsAttention)
    );
    assert!(marker.consumed_at.is_some());
    assert!(h
        .authority
        .pending_migration_cancellation(op_id)
        .await
        .unwrap()
        .is_none());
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
    assert!(
        h.tls_snapshot_dir("vm-dst-fail", "m-dst-fail", "destination")
            .is_dir(),
        "post-receive-start failure/NeedsAttention must retain the destination TLS snapshot"
    );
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

#[tokio::test]
async fn source_preflight_refuses_local_storage_qcow2_and_local_seed() {
    let h = MigrationHarness::new().await;

    let mut local = migration_definition("vm-src-local");
    local.storage[0].backend_class = Some("local".to_owned());
    let vm = h.create_running_source_with(local).await;
    assert_source_refused(
        &h,
        "m-src-local",
        &vm,
        RuntimeFailure::MigrationUnsupportedLocalStorage,
        "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
    )
    .await;

    let mut not_migratable = migration_definition("vm-src-not-migratable");
    not_migratable.storage[0].migratable = Some(false);
    let vm = h.create_running_source_with(not_migratable).await;
    assert_source_refused(
        &h,
        "m-src-not-migratable",
        &vm,
        RuntimeFailure::MigrationUnsupportedLocalStorage,
        "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
    )
    .await;

    let mut qcow2 = migration_definition("vm-src-qcow2");
    qcow2.storage[0].image_type = Some("qcow2".to_owned());
    let vm = h.create_running_source_with(qcow2).await;
    assert_source_refused(
        &h,
        "m-src-qcow2",
        &vm,
        RuntimeFailure::MigrationUnsupportedQcow2,
        "MIGRATION_UNSUPPORTED_QCOW2",
    )
    .await;

    let mut local_seed = migration_definition("vm-src-seed-local");
    local_seed.storage[0].seed_from = Some("/var/lib/images/seed.iso".to_owned());
    let vm = h.create_running_source_with(local_seed).await;
    assert_source_refused(
        &h,
        "m-src-seed-local",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    h.finish().await;
}

#[tokio::test]
async fn source_applied_disk_spec_is_required_and_must_prove_direct_io() {
    let h = MigrationHarness::new().await;

    let vm = h.create_running_source("vm-disk-missing").await;
    std::fs::remove_file(h.vm_dir("vm-disk-missing").join("vm-config.json")).unwrap();
    assert_source_refused(
        &h,
        "m-disk-missing",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let vm = h.create_running_source("vm-disk-malformed").await;
    std::fs::write(
        h.vm_dir("vm-disk-malformed").join("vm-config.json"),
        b"{not-json",
    )
    .unwrap();
    assert_source_refused(
        &h,
        "m-disk-malformed",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let vm = h.create_running_source("vm-disk-no-array").await;
    h.write_source_disk_config(
        "vm-disk-no-array",
        &serde_json::json!({ "kernel": "/kernel" }),
    );
    assert_source_refused(
        &h,
        "m-disk-no-array",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let vm = h.create_running_source("vm-disk-unmatched").await;
    h.write_source_disk_config(
        "vm-disk-unmatched",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/other.img",
                "id": "other",
                "image_type": "Raw",
                "direct": true
            }]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-unmatched",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let vm = h.create_running_source("vm-disk-conflict").await;
    h.write_source_disk_config(
        "vm-disk-conflict",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/wrong.img",
                "id": "vol-0",
                "image_type": "Raw",
                "direct": true
            }]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-conflict",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let valid_serial = chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-0").unwrap();
    let vm = h.create_running_source("vm-disk-image-mismatch").await;
    h.write_source_disk_config(
        "vm-disk-image-mismatch",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/vol-0.img",
                "id": "vol-0",
                "serial": valid_serial,
                "image_type": "Qcow2",
                "direct": true
            }]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-image-mismatch",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let vm = h.create_running_source("vm-disk-nonbool-direct").await;
    h.write_source_disk_config(
        "vm-disk-nonbool-direct",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/vol-0.img",
                "id": "vol-0",
                "serial": valid_serial,
                "image_type": "Raw",
                "direct": "true"
            }]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-nonbool-direct",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    // The definition claims direct=true, but the applied payload proves the
    // disk was opened buffered (missing `direct` key).
    let vm = h.create_running_source("vm-disk-applied-buffered").await;
    h.write_source_disk_config(
        "vm-disk-applied-buffered",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/vol-0.img",
                "id": "vol-0",
                "serial": valid_serial,
                "image_type": "Raw"
            }]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-applied-buffered",
        &vm,
        RuntimeFailure::MigrationDiskBufferedIo,
        "MIGRATION_DISK_BUFFERED_IO",
    )
    .await;

    // #1251: a pre-serial source config lacks the deterministic serial and
    // fails closed; stop/start or respawn does not backfill vm-config.json, so
    // the VM must be recreated/rebuilt through the create path (or its config
    // regenerated) before retrying migration.
    let vm = h.create_running_source("vm-disk-serial-missing").await;
    h.write_source_disk_config(
        "vm-disk-serial-missing",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/vol-0.img",
                "id": "vol-0",
                "image_type": "Raw",
                "direct": true
            }]
        }),
    );
    let record = assert_source_refused(
        &h,
        "m-disk-serial-missing",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("serial") && reason.contains("deterministic"),
        "missing-serial refusal must name the serial mismatch detail: {reason}"
    );
    assert!(
        reason.contains("recreate") && reason.contains("regenerate"),
        "missing-serial refusal must not tell operators a cold boot converges the config: {reason}"
    );
    assert!(
        !reason.contains("cold boot"),
        "pre-serial configs are not backfilled by cold boot: {reason}"
    );

    // A persisted serial for a different durable volume id is refused rather
    // than silently moving a guest device with a different by-id identity.
    let vm = h.create_running_source("vm-disk-serial-mismatch").await;
    h.write_source_disk_config(
        "vm-disk-serial-mismatch",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/vol-0.img",
                "id": "vol-0",
                "serial": chv_hypervisor_api::virtio_blk_serial_for_volume_id("vol-other").unwrap(),
                "image_type": "Raw",
                "direct": true
            }]
        }),
    );
    let record = assert_source_refused(
        &h,
        "m-disk-serial-mismatch",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("serial") && reason.contains("does not match"),
        "mismatch refusal must name the divergent serial detail: {reason}"
    );

    // A malformed persisted serial is rejected during strict parsing before
    // any comparison, still failing closed as unresolved.
    let vm = h.create_running_source("vm-disk-serial-malformed").await;
    h.write_source_disk_config(
        "vm-disk-serial-malformed",
        &serde_json::json!({
            "disks": [{
                "path": "/mnt/chv-shared/vol-0.img",
                "id": "vol-0",
                "serial": "bad\nserial",
                "image_type": "Raw",
                "direct": true
            }]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-serial-malformed",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    // A matching declared disk does not excuse an extra local/buffered disk
    // persisted in the applied create payload.
    let declared_disk = serde_json::json!({
        "path": "/mnt/chv-shared/vol-0.img",
        "id": "vol-0",
        "serial": valid_serial,
        "image_type": "Raw",
        "direct": true
    });
    let vm = h.create_running_source("vm-disk-extra-local").await;
    h.write_source_disk_config(
        "vm-disk-extra-local",
        &serde_json::json!({
            "disks": [
                declared_disk.clone(),
                {
                    "path": "/var/lib/chv/extra-local.img",
                    "id": "extra-local",
                    "image_type": "Raw",
                    "direct": true
                }
            ]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-extra-local",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let vm = h.create_running_source("vm-disk-extra-buffered").await;
    h.write_source_disk_config(
        "vm-disk-extra-buffered",
        &serde_json::json!({
            "disks": [
                declared_disk.clone(),
                {
                    "path": "/mnt/chv-shared/extra-buffered.img",
                    "id": "extra-buffered",
                    "image_type": "Raw",
                    "direct": false
                }
            ]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-extra-buffered",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    // The same path with a non-runtime seed id/direct shape is not a
    // recognized seed ISO and fails closed.
    let vm = h.create_running_source("vm-disk-seed-bad-shape").await;
    let bad_seed_path = h
        .vm_dir("vm-disk-seed-bad-shape")
        .join("seed.iso")
        .to_string_lossy()
        .into_owned();
    h.write_source_disk_config(
        "vm-disk-seed-bad-shape",
        &serde_json::json!({
            "disks": [
                declared_disk.clone(),
                {
                    "path": bad_seed_path,
                    "id": "seed",
                    "readonly": true,
                    "image_type": "Raw"
                }
            ]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-seed-bad-shape",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    // #1251: a seed-shaped entry carrying a serial is not the runtime seed
    // ISO (seed entries never receive a serial) and fails closed.
    let vm = h.create_running_source("vm-disk-seed-with-serial").await;
    let seeded_path = h
        .vm_dir("vm-disk-seed-with-serial")
        .join("seed.iso")
        .to_string_lossy()
        .into_owned();
    h.write_source_disk_config(
        "vm-disk-seed-with-serial",
        &serde_json::json!({
            "disks": [
                declared_disk,
                {
                    "path": seeded_path,
                    "serial": valid_serial,
                    "readonly": true,
                    "image_type": "Raw"
                }
            ]
        }),
    );
    assert_source_refused(
        &h,
        "m-disk-seed-with-serial",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    // #1258: the persisted source disk must carry the exact token-bucket
    // QoS declared by the authoritative definition; a missing, divergent, or
    // malformed live rate limiter refuses before intent/send.
    let qos = chv_hypervisor_api::DiskQos {
        max_bytes_per_sec: Some(1_048_576),
        max_iops: Some(500),
        max_bytes_burst: Some(2_097_152),
        max_iops_burst: None,
    };
    let mut qos_definition = migration_definition("vm-disk-qos-missing");
    qos_definition.storage[0].qos = Some(qos);
    let vm = h.create_running_source_with(qos_definition).await;
    let config_path = h.vm_dir("vm-disk-qos-missing").join("vm-config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    assert!(config["disks"][0].get("rate_limiter_config").is_some());
    config["disks"][0]
        .as_object_mut()
        .unwrap()
        .remove("rate_limiter_config");
    h.write_source_disk_config("vm-disk-qos-missing", &config);
    assert_source_refused(
        &h,
        "m-disk-qos-missing",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let mut qos_definition = migration_definition("vm-disk-qos-mismatch");
    qos_definition.storage[0].qos = Some(qos);
    let vm = h.create_running_source_with(qos_definition).await;
    let config_path = h.vm_dir("vm-disk-qos-mismatch").join("vm-config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["disks"][0]["rate_limiter_config"]["bandwidth"]["size"] = serde_json::json!(999u64);
    h.write_source_disk_config("vm-disk-qos-mismatch", &config);
    assert_source_refused(
        &h,
        "m-disk-qos-mismatch",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    let mut qos_definition = migration_definition("vm-disk-qos-malformed");
    qos_definition.storage[0].qos = Some(qos);
    let vm = h.create_running_source_with(qos_definition).await;
    let config_path = h.vm_dir("vm-disk-qos-malformed").join("vm-config.json");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["disks"][0]["rate_limiter_config"] = serde_json::json!({"bandwidth": {"size": 1}});
    h.write_source_disk_config("vm-disk-qos-malformed", &config);
    assert_source_refused(
        &h,
        "m-disk-qos-malformed",
        &vm,
        RuntimeFailure::MigrationDiskSpecUnresolved,
        "MIGRATION_DISK_SPEC_UNRESOLVED",
    )
    .await;

    // The runtime-generated read-only raw seed ISO at `{vm_dir}/seed.iso` is
    // the one recognized non-storage disk and is accepted.
    let vm = h.create_running_source("vm-disk-seed-ok").await;
    let seed_path = h
        .vm_dir("vm-disk-seed-ok")
        .join("seed.iso")
        .to_string_lossy()
        .into_owned();
    std::fs::write(&seed_path, b"seed").unwrap();
    h.write_source_disk_config(
        "vm-disk-seed-ok",
        &serde_json::json!({
            "disks": [
                declared_disk.clone(),
                {
                    "path": seed_path,
                    "readonly": true,
                    "image_type": "Raw"
                }
            ]
        }),
    );
    let seed_entry = h
        .submit_and_claim(migrate_submission(
            "m-disk-seed-ok",
            &vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(h.runtime.execute(seed_entry).await.unwrap(), None);
    assert_eq!(
        h.record("m-disk-seed-ok", MigrationRole::Source)
            .await
            .local_phase,
        MigrationPhase::Completed
    );

    let mut qos_definition = migration_definition("vm-disk-qos-ok");
    qos_definition.storage[0].qos = Some(qos);
    let vm = h.create_running_source_with(qos_definition).await;
    let qos_entry = h
        .submit_and_claim(migrate_submission(
            "m-disk-qos-ok",
            &vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(h.runtime.execute(qos_entry).await.unwrap(), None);
    assert_eq!(
        h.record("m-disk-qos-ok", MigrationRole::Source)
            .await
            .local_phase,
        MigrationPhase::Completed
    );

    h.finish().await;
}

#[tokio::test]
async fn source_unhealthy_state_and_state_probe_failure_refuse_before_intent() {
    let h = MigrationHarness::new().await;

    let vm = h.create_running_source("vm-src-paused").await;
    h.adapter.seed_vm("vm-src-paused", "Paused");
    assert_source_refused(
        &h,
        "m-src-paused",
        &vm,
        RuntimeFailure::MigrationVmUnhealthy,
        "MIGRATION_VM_UNHEALTHY",
    )
    .await;

    let vm = h.create_running_source("vm-src-stopped").await;
    h.adapter.seed_vm("vm-src-stopped", "Stopped");
    assert_source_refused(
        &h,
        "m-src-stopped",
        &vm,
        RuntimeFailure::MigrationVmUnhealthy,
        "MIGRATION_VM_UNHEALTHY",
    )
    .await;

    let vm = h.create_running_source("vm-src-probe-error").await;
    h.adapter.fail_next_get_vm_state();
    assert_source_refused(
        &h,
        "m-src-probe-error",
        &vm,
        RuntimeFailure::MigrationVmUnhealthy,
        "MIGRATION_VM_UNHEALTHY",
    )
    .await;

    h.finish().await;
}

#[tokio::test]
async fn source_live_platform_identity_mismatch_refuses_before_intent_and_send() {
    let h = MigrationHarness::new().await;
    let mut definition = migration_definition("vm-src-platform");
    let identity = cellhv_core_types::PlatformIdentity {
        uuid: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
        oem_strings: vec!["asset-01".to_owned(), "rack-2".to_owned()],
    };
    definition.platform = Some(identity.clone());
    let vm = h.create_running_source_with(definition).await;

    // The live VMM still reports an old/different platform identity than the
    // authoritative definition; source migration must refuse pre-send.
    h.adapter.set_vm_info_platform(serde_json::json!({
        "system_uuid": "6ba7b810-9dad-41d1-80b4-00c04fd430c8",
        "system_serial_number": vm.as_str(),
        "oem_strings": ["asset-01", "rack-2"],
    }));
    let record = assert_source_refused(
        &h,
        "m-src-platform-mismatch",
        &vm,
        RuntimeFailure::MigrationPreconditionFailed,
        "MIGRATION_PRECONDITION_FAILED",
    )
    .await;
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(h.migration_calls().is_empty());

    // Once the live VMM reports the authoritative identity, source migration
    // proceeds through durable intent and send.
    h.adapter.set_vm_info_platform(serde_json::json!({
        "system_uuid": identity.uuid,
        "system_serial_number": vm.as_str(),
        "oem_strings": identity.oem_strings,
    }));
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-platform-match",
            &vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("matching platform identity should reach send_migration");
    let in_flight = h
        .record("m-src-platform-match", MigrationRole::Source)
        .await;
    assert_eq!(in_flight.local_phase, MigrationPhase::Transferring);
    assert!(in_flight.intent_recorded_at.is_some());
    assert!(in_flight.send_invoked_at.is_some());
    assert!(h
        .migration_calls()
        .iter()
        .any(|call| call.starts_with("send:vm-src-platform:")));
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("source execution must finish")
        .unwrap();
    assert_eq!(result, Ok(None));
    h.finish().await;
}

#[tokio::test]
async fn destination_preflight_refuses_storage_path_seed_and_probe_failure_before_effects() {
    let h = MigrationHarness::new().await;

    let mut local = migration_definition("vm-dst-local");
    local.storage[0].backend_class = Some("local".to_owned());
    let vm = h.create_destination_vm_with(local).await;
    assert_destination_refused(
        &h,
        "m-dst-local",
        &vm,
        RuntimeFailure::MigrationUnsupportedLocalStorage,
        "MIGRATION_UNSUPPORTED_LOCAL_STORAGE",
    )
    .await;

    let mut qcow2 = migration_definition("vm-dst-qcow2");
    qcow2.storage[0].image_type = Some("qcow2".to_owned());
    let vm = h.create_destination_vm_with(qcow2).await;
    assert_destination_refused(
        &h,
        "m-dst-qcow2",
        &vm,
        RuntimeFailure::MigrationUnsupportedQcow2,
        "MIGRATION_UNSUPPORTED_QCOW2",
    )
    .await;

    let mut relative_mount = migration_definition("vm-dst-relative");
    relative_mount.storage[0].nfs_mount_path = Some("mnt/chv-shared".to_owned());
    let vm = h.create_destination_vm_with(relative_mount).await;
    assert_destination_refused(
        &h,
        "m-dst-relative",
        &vm,
        RuntimeFailure::MigrationDestPathMismatch,
        "MIGRATION_DEST_PATH_MISMATCH",
    )
    .await;

    let mut local_seed = migration_definition("vm-dst-seed-local");
    local_seed.storage[0].seed_from = Some("/var/lib/images/seed.iso".to_owned());
    let vm = h.create_destination_vm_with(local_seed).await;
    assert_destination_refused(
        &h,
        "m-dst-seed-local",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    for (index, mount_path) in [
        " /mnt/chv-shared",
        "/mnt/chv-shared ",
        "/mnt/chv-shared/",
        "/mnt/chv-shared/.",
        "/mnt/chv-shared/../etc",
    ]
    .into_iter()
    .enumerate()
    {
        let mut padded_or_non_normalized =
            migration_definition(&format!("vm-dst-mount-bad-{index}"));
        padded_or_non_normalized.storage[0].nfs_mount_path = Some(mount_path.to_owned());
        let vm = h.create_destination_vm_with(padded_or_non_normalized).await;
        assert_destination_refused(
            &h,
            &format!("m-dst-mount-bad-{index}"),
            &vm,
            RuntimeFailure::MigrationDestPathMismatch,
            "MIGRATION_DEST_PATH_MISMATCH",
        )
        .await;
    }

    let mut padded_fsid = migration_definition("vm-dst-fsid-padded");
    padded_fsid.storage[0].nfs_fsid = Some(" 0x5f3a1c2b0000000a".to_owned());
    let vm = h.create_destination_vm_with(padded_fsid).await;
    assert_destination_refused(
        &h,
        "m-dst-fsid-padded",
        &vm,
        RuntimeFailure::MigrationDestPathMismatch,
        "MIGRATION_DEST_PATH_MISMATCH",
    )
    .await;

    for (index, seed_from) in [
        "/mnt/chv-shared/seed.iso ",
        " /mnt/chv-shared/seed.iso",
        "/mnt/chv-shared/./seed.iso",
        "/mnt/chv-shared/sub/../seed.iso",
    ]
    .into_iter()
    .enumerate()
    {
        let mut bad_seed = migration_definition(&format!("vm-dst-seed-bad-{index}"));
        bad_seed.storage[0].seed_from = Some(seed_from.to_owned());
        let vm = h.create_destination_vm_with(bad_seed).await;
        assert_destination_refused(
            &h,
            &format!("m-dst-seed-bad-{index}"),
            &vm,
            RuntimeFailure::MigrationSeedLocal,
            "MIGRATION_SEED_LOCAL",
        )
        .await;
    }

    // A seed path that lexically lives under the mount but escapes through a
    // symlink component is rejected: containment is verified after resolving
    // the existing prefix.
    let mount_dir = h._dir.path().join("nfs-mount-symlink");
    let outside_dir = h._dir.path().join("nfs-outside");
    std::fs::create_dir_all(&mount_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    let outside_seed = outside_dir.join("seed.iso");
    std::fs::write(&outside_seed, b"outside").unwrap();
    let mount_path = mount_dir.to_string_lossy().into_owned();
    std::os::unix::fs::symlink(&outside_seed, mount_dir.join("escape.iso")).unwrap();
    let mut symlink_seed = migration_definition("vm-dst-seed-symlink");
    symlink_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
    symlink_seed.storage[0].seed_from = Some(format!("{mount_path}/escape.iso"));
    let vm = h.create_destination_vm_with(symlink_seed).await;
    assert_destination_refused(
        &h,
        "m-dst-seed-symlink",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    std::os::unix::fs::symlink(&outside_dir, mount_dir.join("escape-dir")).unwrap();
    let mut symlink_parent_seed = migration_definition("vm-dst-seed-symlink-dir");
    symlink_parent_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
    symlink_parent_seed.storage[0].seed_from = Some(format!("{mount_path}/escape-dir/seed.iso"));
    let vm = h.create_destination_vm_with(symlink_parent_seed).await;
    assert_destination_refused(
        &h,
        "m-dst-seed-symlink-dir",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    // Dangling leaf symlink: lstat must reject the symlink itself rather than
    // treating the missing target as part of a lexical missing tail.
    std::os::unix::fs::symlink(
        mount_dir.join("missing-leaf-target.iso"),
        mount_dir.join("dangling.iso"),
    )
    .unwrap();
    let mut dangling_seed = migration_definition("vm-dst-seed-dangling-symlink");
    dangling_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
    dangling_seed.storage[0].seed_from = Some(format!("{mount_path}/dangling.iso"));
    let vm = h.create_destination_vm_with(dangling_seed).await;
    assert_destination_refused(
        &h,
        "m-dst-seed-dangling-symlink",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    // Dangling directory symlink in the seed path tail is rejected too.
    std::os::unix::fs::symlink(
        mount_dir.join("missing-dir-target"),
        mount_dir.join("dangling-dir"),
    )
    .unwrap();
    let mut dangling_dir_seed = migration_definition("vm-dst-seed-dangling-dir");
    dangling_dir_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
    dangling_dir_seed.storage[0].seed_from = Some(format!("{mount_path}/dangling-dir/seed.iso"));
    let vm = h.create_destination_vm_with(dangling_dir_seed).await;
    assert_destination_refused(
        &h,
        "m-dst-seed-dangling-dir",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    // Existing symlink component followed by a missing tail is rejected
    // without walking/resolving the missing tail lexically.
    let mut symlink_missing_tail_seed = migration_definition("vm-dst-seed-symlink-missing-tail");
    symlink_missing_tail_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
    symlink_missing_tail_seed.storage[0].seed_from =
        Some(format!("{mount_path}/escape-dir/missing/seed.iso"));
    let vm = h
        .create_destination_vm_with(symlink_missing_tail_seed)
        .await;
    assert_destination_refused(
        &h,
        "m-dst-seed-symlink-missing-tail",
        &vm,
        RuntimeFailure::MigrationSeedLocal,
        "MIGRATION_SEED_LOCAL",
    )
    .await;

    let mut legitimate_seed = migration_definition("vm-dst-seed-shared-ok");
    legitimate_seed.storage[0].nfs_mount_path = Some(mount_path.clone());
    std::fs::write(mount_dir.join("legit.iso"), b"legit").unwrap();
    legitimate_seed.storage[0].seed_from = Some(format!("{mount_path}/legit.iso"));
    let _vm = h.create_destination_vm_with(legitimate_seed).await;

    let vm = h.create_destination_vm("vm-dst-probe-failure").await;
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "fresh destination probe failed".to_owned(),
    });
    assert_destination_refused(
        &h,
        "m-dst-probe-failure",
        &vm,
        RuntimeFailure::MigrationPreconditionFailed,
        "MIGRATION_PRECONDITION_FAILED",
    )
    .await;

    h.finish().await;
}

#[tokio::test]
async fn receiver_url_mode_pause_first_and_authorization_requests_fail_closed() {
    let h = MigrationHarness::new().await;

    for bad_url in [
        "",
        "tcp://127.0.0.1:49152",
        "tcp://0.0.0.0:49152",
        "tcp://10.0.0.2:49151",
        "tcp://10.0.0.2:49201",
        "tcp://10.0.0.2:+49152",
        "tcp://10.0.0.2:049152",
        "tcp://255.255.255.255:49152",
        "tcp://010.000.000.002:49152",
        "tcp://migration.example:49152",
        "udp://10.0.0.2:49152",
    ] {
        let op_id = migration_operation_id("m-bad-url", MigrationRole::Source);
        let command = MutationCommand::MigrateVm {
            migration_id: MigrationId::new("m-bad-url").unwrap(),
            vm_id: VmId::new("vm-url").unwrap(),
            role: MigrationRole::Source,
            peer_node_id: HostId::new("peer-node-2").unwrap(),
            mode: MigrationMode::SharedStorageMemory,
            expected_placement_generation: version(3),
            handoff_epoch: version(4),
            receiver_url: bad_url.to_owned(),
            destination_vm_definition: None,
            downtime_ms: None,
            timeout_s: None,
            timeout_strategy: None,
            connections: None,
            stream_security: 0,
            migration_tls_ca_sha256: String::new(),
        };
        let bad_entry = entry(OperationKind::MigrateVm, "vm-url", &op_id, command);
        assert_eq!(
            h.runtime.execute(bad_entry).await.unwrap_err(),
            RuntimeFailure::MigrationNetworkUnisolated,
            "receiver_url {bad_url:?}"
        );
    }
    assert!(h
        .authority
        .migration_record(
            MigrationId::new("m-bad-url").unwrap(),
            MigrationRole::Source
        )
        .await
        .unwrap()
        .is_none());
    assert!(h.controller_calls().is_empty());
    assert!(h.migration_calls().is_empty());

    // Core acceptance refuses the same unisolated URL before journaling.
    let vm = h.create_running_source("vm-url-accept").await;
    let refused = h
        .authority
        .submit(migrate_submission(
            "m-url-accept",
            &vm,
            MigrationRole::Source,
            2,
            "tcp://127.0.0.1:49152",
        ))
        .await
        .unwrap_err();
    match refused {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_NETWORK_UNISOLATED");
        }
        other => panic!("expected Refused MIGRATION_NETWORK_UNISOLATED, got {other:?}"),
    }

    // Unknown mode is rejected by strict command deserialization, never
    // reinterpreted as shared storage.
    let op_id = migration_operation_id("m-unknown-mode", MigrationRole::Source);
    let command = MutationCommand::MigrateVm {
        migration_id: MigrationId::new("m-unknown-mode").unwrap(),
        vm_id: VmId::new("vm-unknown-mode").unwrap(),
        role: MigrationRole::Source,
        peer_node_id: HostId::new("peer-node-2").unwrap(),
        mode: MigrationMode::SharedStorageMemory,
        expected_placement_generation: version(3),
        handoff_epoch: version(4),
        receiver_url: RECEIVER_URL.to_owned(),
        destination_vm_definition: None,
        downtime_ms: None,
        timeout_s: None,
        timeout_strategy: None,
        connections: None,
        stream_security: 0,
        migration_tls_ca_sha256: String::new(),
    };
    let mut unknown_mode = entry(OperationKind::MigrateVm, "vm-unknown-mode", &op_id, command);
    unknown_mode.request["command"]["mode"] = serde_json::json!("local_precopy");
    assert_eq!(
        h.runtime.execute(unknown_mode).await.unwrap_err(),
        RuntimeFailure::InvalidRequest
    );
    assert!(h.controller_calls().is_empty());
    assert!(h.migration_calls().is_empty());

    // pause_first=true smuggled into a shared-mode raw request maps to the
    // exact contract refusal and records the durable refusal code.
    let pause_vm = h.create_running_source("vm-pause-first").await;
    let mut pause_entry = h
        .submit_and_claim(migrate_submission(
            "m-pause-first",
            &pause_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    pause_entry.request["command"]["pause_first"] = serde_json::json!(true);
    assert_eq!(
        h.runtime.execute(pause_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPauseFirstUnsupported
    );
    let record = h.record("m-pause-first", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_PAUSE_FIRST_UNSUPPORTED")
    );
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(h.migration_calls().is_empty());
    assert!(h
        .authority
        .migration_start_fence(pause_vm.clone())
        .await
        .unwrap()
        .is_none());

    // Shared mode carries no per-volume migration authorization field; a raw
    // request that tries to add one fails closed with no side effect.
    let auth_vm = h.create_running_source("vm-volume-auth").await;
    let mut auth_entry = h
        .submit_and_claim(migrate_submission(
            "m-volume-auth",
            &auth_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    auth_entry.request["command"]["volume_authorizations"] =
        serde_json::json!([{"volume_id": "vol-0"}]);
    assert_eq!(
        h.runtime.execute(auth_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h.record("m-volume-auth", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.controller_calls().is_empty());

    h.finish().await;
}

#[tokio::test]
async fn early_request_validation_failure_parks_active_migration_attention_non_terminal() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-validation-active").await;
    let mut source_entry = h
        .submit_and_claim(migrate_submission(
            "m-validation-active",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    source_entry.request["command"]["unexpected_validation_field"] = serde_json::json!(true);
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h.record("m-validation-active", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("validation failed"), "{reason}");
    assert!(reason.contains("INVALID_REQUEST"), "{reason}");
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.controller_calls().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    // No source intent was recorded, so the pre-send validation failure keeps
    // the active record but does not manufacture a post-intent start fence.
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());
    let blocked = h
        .authority
        .submit(migrate_submission(
            "m-validation-active-next",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await
        .unwrap_err();
    match blocked {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_IN_PROGRESS");
        }
        other => panic!("expected Refused MIGRATION_IN_PROGRESS, got {other:?}"),
    }
    h.finish().await;
}

#[tokio::test]
async fn operations_acceptance_produces_in_progress_unhealthy_and_destination_conflict_refusals() {
    let h = MigrationHarness::new().await;

    let active_vm = h.create_running_source("vm-active").await;
    let _active_entry = h
        .submit_and_claim(migrate_submission(
            "m-active-first",
            &active_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let duplicate = h
        .authority
        .submit(migrate_submission(
            "m-active-second",
            &active_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await
        .unwrap_err();
    match duplicate {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_IN_PROGRESS");
        }
        other => panic!("expected Refused MIGRATION_IN_PROGRESS, got {other:?}"),
    }
    assert!(h
        .authority
        .migration_record(
            MigrationId::new("m-active-second").unwrap(),
            MigrationRole::Source
        )
        .await
        .unwrap()
        .is_none());

    let stopped_vm = h.create_destination_vm("vm-stopped").await;
    let unhealthy = h
        .authority
        .submit(migrate_submission(
            "m-source-stopped",
            &stopped_vm,
            MigrationRole::Source,
            1,
            RECEIVER_URL,
        ))
        .await
        .unwrap_err();
    match unhealthy {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_VM_UNHEALTHY");
        }
        other => panic!("expected Refused MIGRATION_VM_UNHEALTHY, got {other:?}"),
    }

    let live_vm = h.create_running_source("vm-live-destination").await;
    let conflict = h
        .authority
        .submit(migrate_submission(
            "m-destination-live",
            &live_vm,
            MigrationRole::Destination,
            2,
            RECEIVER_URL,
        ))
        .await
        .unwrap_err();
    match conflict {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_DEST_CONFLICT");
        }
        other => panic!("expected Refused MIGRATION_DEST_CONFLICT, got {other:?}"),
    }
    assert!(h
        .authority
        .migration_record(
            MigrationId::new("m-destination-live").unwrap(),
            MigrationRole::Destination
        )
        .await
        .unwrap()
        .is_none());

    h.finish().await;
}

#[tokio::test]
async fn source_and_destination_restart_preserve_ambiguity_without_resume_or_cleanup() {
    let h = MigrationHarness::new().await;

    let source_vm = h.create_running_source("vm-restart-src").await;
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-restart-src",
            &source_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert_eq!(h.migration_calls().len(), 1);
    *h.adapter.migration_outcome_unknown.lock().unwrap() = false;

    let restarted_source_runtime = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        restarted_source_runtime
            .execute(source_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert_eq!(
        h.migration_calls().len(),
        1,
        "a restarted source runtime must never issue a second send"
    );
    let source_record = h.record("m-restart-src", MigrationRole::Source).await;
    assert_eq!(source_record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        source_record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(source_record.send_invoked_at.is_some());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let start_blocked = entry(
        OperationKind::StartVm,
        "vm-restart-src",
        "op-start-after-restart",
        MutationCommand::StartVm {
            vm_id: source_vm.clone(),
        },
    );
    assert_eq!(
        restarted_source_runtime
            .execute(start_blocked)
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    let destination_vm = h.create_destination_vm("vm-restart-dst").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-restart-dst",
            &destination_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let destination_migration = MigrationId::new("m-restart-dst").unwrap();
    let destination_op = destination_entry.operation.id.clone();
    h.authority
        .record_migration_standby_preparing(
            destination_migration.clone(),
            destination_op.clone(),
            None,
        )
        .await
        .unwrap();
    h.authority
        .record_migration_receiver_ready(
            destination_migration.clone(),
            destination_op.clone(),
            None,
        )
        .await
        .unwrap();
    h.authority
        .record_migration_receive_started(destination_migration, destination_op, None)
        .await
        .unwrap();
    h.adapter.seed_vm("vm-restart-dst", "Created");

    let restarted_destination_runtime = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        restarted_destination_runtime
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let destination_record = h.record("m-restart-dst", MigrationRole::Destination).await;
    assert_eq!(
        destination_record.local_phase,
        MigrationPhase::NeedsAttention
    );
    assert_eq!(
        destination_record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(destination_record.receiver_ready_at.is_some());
    assert!(destination_record.receive_started_at.is_some());
    assert!(destination_record.active);
    assert!(destination_record.terminal_at.is_none());
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-restart-dst"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "restarted destination must not cleanup a possibly running guest: {calls:?}"
    );
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert_eq!(h.migration_calls().len(), 1);

    // Replaying the progressed destination again on a fresh runtime preserves
    // NeedsAttention/CutoverUnknown and performs no cleanup or receive.
    let restarted_again = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        restarted_again
            .execute(destination_entry)
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-restart-dst"));
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert_eq!(h.migration_calls().len(), 1);

    h.finish().await;
}

#[tokio::test]
async fn destination_activation_retries_promotion_and_requires_running_state() {
    let h = MigrationHarness::new().await;

    let vm = h.create_destination_vm("vm-act-retry").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let runtime = fresh_bound_runtime(&h, Duration::from_secs(5)).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-act-retry",
            &vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let runner = runtime.clone();
    let execution = tokio::spawn(async move { runner.execute(entry).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !h
                .controller
                .standby_promote_calls
                .lock()
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("first activation promotion attempt should be observed");
    h.controller.activate_migration();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("activation retry should converge after promotion")
        .unwrap();
    assert_eq!(result, Ok(None));
    let promotes = h.controller.standby_promote_calls.lock().unwrap().clone();
    assert!(
        promotes.len() >= 2,
        "activation observation must retry until promoted: {promotes:?}"
    );
    let record = h.record("m-act-retry", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.activated_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    // Final running proof failure after paid activation parks NeedsAttention
    // with MIGRATION_ACTIVATION_FAILED and no cleanup.
    let vm_not_running = h.create_destination_vm("vm-act-not-running").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.adapter.fail_next_get_vm_state();
    let entry_not_running = h
        .submit_and_claim(migrate_submission(
            "m-act-not-running",
            &vm_not_running,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry_not_running).await.unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = h
        .record("m-act-not-running", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    assert!(record.activated_at.is_none());
    assert!(record.terminal_at.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-act-not-running"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "post-cutover activation failure must not cleanup standby: {calls:?}"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());

    h.finish().await;
}

#[tokio::test]
async fn cancel_migration_verifies_durable_marker_identity_without_effects() {
    let h = MigrationHarness::new().await;
    let vm_a = h.create_running_source("vm-cancel-a").await;
    let vm_b = h.create_running_source("vm-cancel-b").await;
    let cancel_entry = h
        .submit_and_claim(cancel_submission(
            "m-cancel-identity",
            &vm_a,
            MigrationRole::Source,
            2,
        ))
        .await;
    let cancel_op_id = cancel_entry.operation.id.clone();
    let target_op = OperationId::new(migration_operation_id(
        "m-cancel-identity",
        MigrationRole::Source,
    ))
    .unwrap();
    let mismatched = entry(
        OperationKind::CancelMigration,
        "vm-cancel-b",
        cancel_op_id.as_str(),
        MutationCommand::CancelMigration {
            migration_id: MigrationId::new("m-cancel-identity").unwrap(),
            vm_id: vm_b,
            target_role: MigrationRole::Source,
            target_operation_id: target_op,
            expected_placement_generation: version(3),
            handoff_epoch: version(4),
        },
    );
    assert_eq!(
        h.runtime.execute(mismatched).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.controller_calls().is_empty());
    assert!(h.migration_calls().is_empty());
    let marker = h
        .authority
        .migration_cancellation(cancel_op_id)
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());

    assert_eq!(h.runtime.execute(cancel_entry).await.unwrap(), None);
    assert!(h.controller_calls().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_cleanup_failure_parks_cleanup_pending_attention_and_withholds_cancellation() {
    let mut h = MigrationHarness::new().await;

    // Detach failure during a pre-send cancellation rollback: the durable
    // cleanup_pending window commits before destructive cleanup, cleanup
    // failure is recorded as active NeedsAttention/AMBIGUOUS, and the pending
    // cancellation is not consumed because cleanup is unproven.
    let vm_id = h.create_destination_vm("vm-cleanup-detach").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-cleanup-detach",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let detach_op_id = destination_entry.operation.id.clone();
    let replay_entry = destination_entry.clone();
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
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-cleanup-detach"));
    let receive_finished = h.adapter.migration_receive_finished.notified();
    *h.controller.fail_next.lock().unwrap() = Some("detach:1".to_owned());
    h.authority
        .submit(cancel_submission(
            "m-cleanup-detach",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("cleanup failure must still converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    tokio::time::timeout(Duration::from_secs(5), receive_finished)
        .await
        .expect("standby deletion interrupts the receiving task");

    let record = h
        .record("m-cleanup-detach", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("cleanup failed"), "{reason}");
    assert!(reason.contains("detach_volume vol-0"), "{reason}");
    let calls = h.controller_calls();
    assert!(
        !calls.iter().any(|line| line == "detach:vol-0"),
        "injected detach failure must not record a successful detach: {calls:?}"
    );
    assert!(
        !calls.iter().any(|line| line == "close:vol-0"),
        "a volume whose detach failed must not be closed: {calls:?}"
    );
    let cancel_op = cancel_operation_id("m-cleanup-detach", MigrationRole::Destination);
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(
        marker.consumed_at.is_none(),
        "unproven cleanup must withhold cancellation consumption"
    );
    assert!(marker.outcome.is_none());

    // Replaying the active cleanup-failure NeedsAttention record is effect-free
    // and provably pre-send, so it must continue to withhold cancellation
    // consumption until terminal pre-send finalization/replay drains it.
    let controller_calls_before_replay = h.controller_calls();
    let migration_calls_before_replay = h.migration_calls();
    assert_eq!(
        h.runtime.execute(replay_entry.clone()).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-cleanup-detach", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(h.controller_calls(), controller_calls_before_replay);
    assert_eq!(h.migration_calls(), migration_calls_before_replay);
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker after NeedsAttention replay");
    assert!(
        marker.consumed_at.is_none(),
        "pre-send NeedsAttention replay must withhold cancellation consumption"
    );
    assert!(marker.outcome.is_none());

    // The active NeedsAttention record remains resolvable without authorizing
    // completion, and continues to block a new migration for the same VM.
    let resolved = h
        .authority
        .resolve_migration_needs_attention(
            MigrationId::new("m-cleanup-detach").unwrap(),
            MigrationRole::Destination,
            detach_op_id.clone(),
            false,
            "operator inspected failed standby cleanup".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(resolved.local_phase, MigrationPhase::NeedsAttention);
    assert!(resolved.active);
    assert!(resolved.terminal_at.is_none());
    assert_eq!(resolved.resolution_completed, Some(false));
    assert_eq!(
        resolved.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let blocked = h
        .authority
        .submit(migrate_submission(
            "m-cleanup-detach-next",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await
        .unwrap_err();
    match blocked {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_IN_PROGRESS");
        }
        other => panic!("expected Refused MIGRATION_IN_PROGRESS, got {other:?}"),
    }

    // Delete failure during receiver-readiness refusal: the durable
    // cleanup_pending window commits first, cleanup fails on delete_vm, and the
    // runtime surfaces active non-terminal Ambiguous/cleanup-pending instead of
    // a terminal deterministic refusal. The standby remains present for
    // inspection.
    let delete_vm = h.create_destination_vm("vm-cleanup-delete").await;
    let delete_entry = h
        .submit_and_claim(migrate_submission(
            "m-cleanup-delete",
            &delete_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    *h.adapter.migration_receive_ready_failure.lock().unwrap() = true;
    *h.adapter.fail_delete.lock().unwrap() = true;
    assert_eq!(
        h.runtime.execute(delete_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-cleanup-delete", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("cleanup failed"), "{reason}");
    assert!(reason.contains("delete_vm vm-cleanup-delete"), "{reason}");
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-cleanup-delete"));

    // Reopen the Core store read-only after stopping the authority and prove
    // the active/non-terminal cleanup-attention state and unconsumed marker
    // survived durably.
    h.stop_authority().await;
    let service = h.offline_service();
    let reopened = service
        .migration_record_by_operation(&detach_op_id)
        .unwrap()
        .expect("migration record after reopen");
    assert_eq!(reopened.local_phase, MigrationPhase::NeedsAttention);
    assert!(reopened.active);
    assert!(reopened.terminal_at.is_none());
    assert_eq!(reopened.resolution_completed, Some(false));
    assert_eq!(
        reopened.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reopened_marker = service
        .migration_cancellation(&cancel_op)
        .unwrap()
        .expect("cancel marker after reopen");
    assert!(reopened_marker.consumed_at.is_none());
    assert!(reopened_marker.outcome.is_none());
    drop(reopened_marker);
    drop(reopened);
    drop(service);

    // The explicit pre-send NeedsAttention finalization consumer can close
    // the provably pre-send cleanup-failure record with an operator note. It
    // preserves refusal evidence, frees the VM slot, and leaves the withheld
    // cancellation marker unconsumed until a later terminal replay drains it.
    h.restart_authority().await;
    let finalize_note = "operator confirmed pre-send standby cleanup failure";
    let finalized = h
        .authority
        .finalize_migration_needs_attention_pre_send(
            MigrationId::new("m-cleanup-detach").unwrap(),
            MigrationRole::Destination,
            detach_op_id.clone(),
            MigrationPhase::RolledBack,
            finalize_note.to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
    assert!(!finalized.active);
    assert!(finalized.terminal_at.is_some());
    assert_eq!(finalized.resolution_note.as_deref(), Some(finalize_note));
    assert_eq!(finalized.resolution_completed, Some(false));
    assert_eq!(
        finalized.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reason = finalized.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("cleanup failed"), "{reason}");
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker after finalization");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());

    // Once finalization makes the pre-send failure terminal, terminal replay
    // drains the withheld cancellation as PreSendRollback with no VM effects.
    let controller_calls_before_terminal_replay = h.controller_calls();
    let migration_calls_before_terminal_replay = h.migration_calls();
    let replay_runtime = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replay_runtime.execute(replay_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker after terminal replay");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(marker.consumed_at.is_some());
    assert_eq!(
        h.controller_calls(),
        controller_calls_before_terminal_replay
    );
    assert_eq!(h.migration_calls(), migration_calls_before_terminal_replay);
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_replay_of_active_cleanup_pending_fails_closed_without_cleanup_or_cancel_consumption(
) {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-cleanup-replay").await;
    h.adapter.seed_vm("vm-cleanup-replay", "Created");
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-cleanup-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    let replay_entry = destination_entry.clone();
    let migration_id = MigrationId::new("m-cleanup-replay").unwrap();
    let pending = h
        .authority
        .record_migration_cleanup_pending(
            migration_id.clone(),
            MigrationRole::Destination,
            op_id.clone(),
            "MIGRATION_PRECONDITION_FAILED".to_owned(),
            "destination standby cleanup pending".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(pending.local_phase, MigrationPhase::CleanupPending);
    assert!(pending.active);
    assert!(pending.terminal_at.is_none());
    h.authority
        .submit(cancel_submission(
            "m-cleanup-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-cleanup-replay", MigrationRole::Destination);
    let controller_calls_before = h.controller_calls();
    let migration_calls_before = h.migration_calls();

    // Replay with no in-memory cleanup handles must fail closed to durable
    // NeedsAttention/Ambiguous: no blind cleanup, terminal refusal, or
    // cancellation consumption.
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-cleanup-replay", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("cleanup_pending"), "{reason}");
    assert!(reason.contains("cleanup is unproven"), "{reason}");
    assert_eq!(h.controller_calls(), controller_calls_before);
    assert_eq!(h.migration_calls(), migration_calls_before);
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-cleanup-replay"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "cleanup_pending replay must not clean standby resources: {calls:?}"
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(
        marker.consumed_at.is_none(),
        "cleanup_pending replay must not consume cancellation"
    );
    assert!(marker.outcome.is_none());

    // A second replay now sees the active NeedsAttention park (still no
    // send/receiver markers), so it must also withhold cancellation rather
    // than burning it as NeedsAttention.
    assert_eq!(
        h.runtime.execute(replay_entry.clone()).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-cleanup-replay", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(h.controller_calls(), controller_calls_before);
    assert_eq!(h.migration_calls(), migration_calls_before);
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker after NeedsAttention replay");
    assert!(
        marker.consumed_at.is_none(),
        "pre-send NeedsAttention replay must not consume cancellation"
    );
    assert!(marker.outcome.is_none());

    // Operator pre-send finalization makes it terminal, and terminal replay
    // drains the withheld marker as PreSendRollback.
    let finalized = h
        .authority
        .finalize_migration_needs_attention_pre_send(
            migration_id,
            MigrationRole::Destination,
            op_id,
            MigrationPhase::RolledBack,
            "operator confirmed unproven cleanup_pending without handles".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
    assert!(!finalized.active);
    assert!(finalized.terminal_at.is_some());
    assert_eq!(
        h.runtime.execute(replay_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker after terminal replay");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(marker.consumed_at.is_some());
    assert_eq!(h.controller_calls(), controller_calls_before);
    assert_eq!(h.migration_calls(), migration_calls_before);
    h.finish().await;
}

#[tokio::test]
async fn destination_refusal_transition_failure_skips_cleanup_and_returns_non_terminal_ambiguity() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-transition-fail").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-transition-fail",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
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
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-transition-fail"));
    h.fail_operation_terminally(&op_id).await;
    *h.adapter.migration_receive_ready_failure.lock().unwrap() = true;
    h.adapter.migration_receive_ready_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("transition failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));

    let record = h
        .record("m-transition-fail", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Prepared);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.refusal_code.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-transition-fail"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "failed durable transition must not destructive-cleanup: {calls:?}"
    );
    assert_eq!(h.controller.standby_open_calls.lock().unwrap().len(), 1);
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-transition-fail"));
    let operation = h.authority.operation(op_id).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);
    assert!(operation.recovery_assessment.is_none());
    let finished = h.adapter.migration_receive_finished.notified();
    h.adapter.migration_receive_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), finished)
        .await
        .expect("released receive task should finish");
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-transition-fail"));
    h.finish().await;
}

#[tokio::test]
async fn refusal_persistence_failures_return_non_terminal_ambiguity_without_terminal_records() {
    let h = MigrationHarness::new().await;

    // Source preflight refusal cannot be persisted because the operation is no
    // longer running: it must not become a terminal Refused record or a
    // terminal deterministic failure, and must never send or resume.
    let source_vm = h.create_running_source("vm-src-refuse-fail").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-refuse-fail",
            &source_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let source_op = source_entry.operation.id.clone();
    h.fail_operation_terminally(&source_op).await;
    h.adapter.seed_vm("vm-src-refuse-fail", "Paused");
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h.record("m-src-refuse-fail", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Accepted);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.refusal_code.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let operation = h.authority.operation(source_op).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);
    assert!(operation.recovery_assessment.is_none());

    // Destination conflict refusal persistence failure: non-terminal
    // Ambiguous, no destructive cleanup, standby untouched, record stays
    // Accepted/active for inspection.
    let destination_vm = h.create_destination_vm("vm-dst-refuse-fail").await;
    h.adapter.seed_vm("vm-dst-refuse-fail", "Created");
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-refuse-fail",
            &destination_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let destination_op = destination_entry.operation.id.clone();
    h.fail_operation_terminally(&destination_op).await;
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-dst-refuse-fail", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Accepted);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.refusal_code.is_none());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-refuse-fail"));
    let operation = h.authority.operation(destination_op).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);
    assert!(operation.recovery_assessment.is_none());
    h.finish().await;
}

#[tokio::test]
async fn post_send_attention_persistence_failure_returns_non_terminal_ambiguity_and_keeps_fence() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-post-send-auth-fail").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-post-send-auth-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.adapter.park_next_migration_send();
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(source_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start and park");
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("post-send ambiguity must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));

    let record = h
        .record("m-post-send-auth-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.intent_recorded_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.refusal_code.is_none());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("unresolved post-send source fence must remain");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    let operation = h.authority.operation(op_id).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);
    assert!(operation.recovery_assessment.is_none());
    h.finish().await;
}

#[tokio::test]
async fn destination_post_cutover_authority_failure_is_non_terminal_and_performs_no_cleanup() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-post-cutover-auth").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-post-cutover-auth",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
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
        .record("m-post-cutover-auth", MigrationRole::Destination)
        .await;
    for _ in 0..500 {
        if record.receive_started_at.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        record = h
            .record("m-post-cutover-auth", MigrationRole::Destination)
            .await;
    }
    assert!(record.receive_started_at.is_some());
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_receive_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("post-cutover authority failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));

    let record = h
        .record("m-post-cutover-auth", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.receive_started_at.is_some());
    assert!(record.receive_completed_at.is_none());
    assert!(record.activation_observed_at.is_none());
    assert!(record.activated_at.is_none());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-post-cutover-auth"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "post-cutover authority failure must not cleanup the destination: {calls:?}"
    );
    assert!(h
        .authority
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .is_some());
    let operation = h.authority.operation(op_id).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);
    assert!(operation.recovery_assessment.is_none());
    h.finish().await;
}

#[tokio::test]
async fn source_forward_completion_replay_from_durable_cutover_proof_is_idempotent() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-forward").await;
    h.controller
        .add_volume_session("vol-0", vm_id.as_str(), "h-source");
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-forward",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-src-forward").unwrap();
    h.authority
        .record_migration_source_intent(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_send_invoked(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_cutover_observed(migration_id, op_id, None)
        .await
        .unwrap();
    assert!(h.migration_calls().is_empty());
    h.authority
        .submit(cancel_submission(
            "m-src-forward",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-forward", MigrationRole::Source);

    let restarted = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(restarted.execute(source_entry.clone()).await.unwrap(), None);
    let record = h.record("m-src-forward", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.cutover_observed_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    assert!(record.has_unresolved_source_intent());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PostSendForward)
    );
    assert!(marker.consumed_at.is_some());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("post-cutover source intent remains fenced");
    assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().as_slice(),
        [(
            vm_id.as_str().to_owned(),
            Some(source_entry.operation.id.to_string())
        )],
        "forward completion retires the source epoch-E hints/handles"
    );
    assert!(h.controller.volume_sessions.lock().unwrap().is_empty());
    let controller_calls = h.controller_calls();
    assert!(controller_calls.iter().any(|line| line == "detach:vol-0"));
    assert!(controller_calls.iter().any(|line| line == "close:vol-0"));

    // Replaying the completed source again is also idempotent and effect-free.
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(replayed.execute(source_entry.clone()).await.unwrap(), None);
    assert!(h.migration_calls().is_empty());
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().len(),
        2,
        "completed replay retries source retirement idempotently"
    );
    assert_eq!(
        h.controller_calls(),
        controller_calls,
        "no source handle remains to detach/close on replay"
    );
    h.finish().await;
}

#[tokio::test]
async fn source_send_marker_without_cutover_proof_parks_needs_attention_without_resend_or_resume() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-no-cutover").await;
    h.controller
        .add_volume_session("vol-0", vm_id.as_str(), "h-src-no-cutover");
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-no-cutover",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-src-no-cutover").unwrap();
    h.authority
        .record_migration_source_intent(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_send_invoked(migration_id, op_id, None)
        .await
        .unwrap();
    h.authority
        .submit(cancel_submission(
            "m-src-no-cutover",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();

    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let record = h.record("m-src-no-cutover", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(
        h.controller.source_retire_calls.lock().unwrap().is_empty(),
        "an ambiguous send-invoked marker is not send-success proof, so replay must not retire hints/handles"
    );
    assert!(
        h.controller
            .volume_sessions
            .lock()
            .unwrap()
            .iter()
            .any(|session| session.vm_id == vm_id.as_str()
                && session.attachment_handle == "h-src-no-cutover"),
        "source handles remain intact until send success is proven or an operator resolves the record"
    );
    assert!(
        !h.controller_calls()
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "ambiguous replay must not touch stord handles"
    );
    let cancel_op = cancel_operation_id("m-src-no-cutover", MigrationRole::Source);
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
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .expect("send marker keeps source fenced");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    h.finish().await;
}

#[tokio::test]
async fn source_cutover_marker_write_failure_keeps_fence_and_never_resumes_or_resends() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-cutover-write-fail").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-cutover-write-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start and park");
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("cutover marker failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));

    let record = h
        .record("m-src-cutover-write-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.intent_recorded_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(
        h.tls_snapshot_dir(
            "vm-src-cutover-write-fail",
            "m-src-cutover-write-fail",
            "source"
        )
        .is_dir(),
        "post-send cutover authority failure must retain the source TLS snapshot"
    );
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("unresolved send fence remains");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    let operation = h.authority.operation(op_id).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);
    assert!(operation.recovery_assessment.is_none());

    // Replay refuses a second send and never resumes; with the authority
    // still unable to persist attention it surfaces non-terminal ambiguity.
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_forward_completion_replay_from_durable_activation_proof_is_idempotent() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-forward").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-forward",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-dst-forward").unwrap();
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receiver_ready(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_started(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_completed(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_activation_observed(migration_id, op_id.clone(), None)
        .await
        .unwrap();
    assert!(h.migration_calls().is_empty());
    h.adapter.seed_vm("vm-dst-forward", "Created");
    // Model the cached prepared handoff ticket that a prior standby open would
    // leave behind across the restart; promotion remains deferred until CP
    // activation is observable.
    h.controller
        .set_standby_hint("vol-0", MockStandbyHintState::Prepared);

    // Durable receive+activation proof without a running/activated destination
    // must not claim completion or cleanup; it parks ActivationFailed.
    let restarted = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        restarted
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = h.record("m-dst-forward", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    assert!(record.receive_completed_at.is_some());
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst-forward"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "failed forward completion re-verification must not cleanup: {calls:?}"
    );
    let promotes_before_completion = {
        let promotes = h.controller.standby_promote_calls.lock().unwrap().clone();
        assert!(!promotes.is_empty());
        assert!(
            promotes
                .iter()
                .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some(op_id.as_str())),
            "forward-completion re-verification must forward the operation id: {promotes:?}"
        );
        promotes.len()
    };

    // Once CP promotion and running state are observable, replay forward
    // completes idempotently, drains a cancellation arriving after the
    // confirmation confirmation-attempt poll as PostSendForward, and never
    // repeats receive/cleanup.
    let cancel_op = cancel_operation_id("m-dst-forward", MigrationRole::Destination);
    h.controller.activate_migration();
    h.adapter.seed_vm("vm-dst-forward", "Running");
    h.controller.pause_step_once("confirm_standby:1");
    let completed = fresh_bound_runtime(&h, Duration::ZERO).await;
    let completed_runtime = completed.clone();
    let completed_entry = destination_entry.clone();
    let execution = tokio::spawn(async move { completed_runtime.execute(completed_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.controller.pause_step_reached.notified(),
    )
    .await
    .expect("forward completion should pause at the witness confirmation step");
    h.authority
        .submit(cancel_submission(
            "m-dst-forward",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    h.controller.pause_step_release.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), execution)
            .await
            .expect("forward completion should converge")
            .unwrap()
            .unwrap(),
        None
    );
    let record = h.record("m-dst-forward", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.activated_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    assert_eq!(record.resolution_completed, Some(true));
    let resolution_note = record.resolution_note.as_deref().unwrap_or_default();
    assert!(
        resolution_note.contains("forward completion"),
        "{resolution_note}"
    );
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.vms.lock().unwrap().contains_key("vm-dst-forward"));
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PostSendForward)
    );
    assert!(marker.consumed_at.is_some());
    assert!(h
        .authority
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .is_none());
    let promotes_after_completion = {
        let promotes = h.controller.standby_promote_calls.lock().unwrap().clone();
        assert!(
            promotes.len() > promotes_before_completion,
            "forward completion must re-observe promotion idempotently: {promotes:?}"
        );
        assert!(
            promotes
                .iter()
                .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some(op_id.as_str())),
            "every promotion observation must carry the operation id: {promotes:?}"
        );
        promotes.len()
    };

    // A further completed replay remains effect-free and does not re-run
    // activation promotion.
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(replayed.execute(destination_entry).await.unwrap(), None);
    assert!(h.migration_calls().is_empty());
    assert_eq!(
        h.controller.standby_promote_calls.lock().unwrap().len(),
        promotes_after_completion
    );
    h.finish().await;
}

#[tokio::test]
async fn source_success_cancellation_consume_failure_surfaces_non_terminal_cutover_unknown() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-consume-fail").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-consume-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_completed_cancellation_drain();
    let runtime = h.runtime.clone();
    let execution_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(execution_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("source success path should reach cancellation consumption after completion");
    h.authority
        .submit(cancel_submission(
            "m-src-consume-fail",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-consume-fail", MigrationRole::Source);
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("consume failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(
        h.tls_snapshot_dir("vm-src-consume-fail", "m-src-consume-fail", "source")
            .is_dir(),
        "post-send cancellation-drain authority failure must retain the source TLS snapshot"
    );

    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&source_entry.operation.id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.intent_recorded_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    let marker = service
        .migration_cancellation(&cancel_op)
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    h.finish().await;
}

#[tokio::test]
async fn destination_success_cancellation_consume_failure_surfaces_non_terminal_cutover_unknown() {
    let mut h = MigrationHarness::new().await;
    h.controller.activate_migration();
    let vm_id = h.create_destination_vm("vm-dst-consume-fail").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-consume-fail",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_completed_cancellation_drain();
    let runtime = h.runtime.clone();
    let execution_entry = destination_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(execution_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("destination success path should reach cancellation consumption after activation");
    // Lifecycle activation promoted the live destination VM to version 2.
    h.authority
        .submit(cancel_submission(
            "m-dst-consume-fail",
            &vm_id,
            MigrationRole::Destination,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-dst-consume-fail", MigrationRole::Destination);
    let calls_before = h.migration_calls().len();
    let controller_calls_before = h.controller_calls();
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("consume failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));
    assert_eq!(h.migration_calls().len(), calls_before);
    assert_eq!(h.controller_calls(), controller_calls_before);
    assert!(
        h.tls_snapshot_dir("vm-dst-consume-fail", "m-dst-consume-fail", "destination")
            .is_dir(),
        "post-send cancellation-drain authority failure must retain the destination TLS snapshot"
    );

    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&destination_entry.operation.id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.receive_completed_at.is_some());
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    let marker = service
        .migration_cancellation(&cancel_op)
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    h.finish().await;
}

#[tokio::test]
async fn completed_source_replay_drains_pending_cancellation_and_returns_non_terminal_on_failure() {
    let mut h = MigrationHarness::new().await;

    let vm_id = h.create_running_source("vm-src-done-drain").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-done-drain",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(h.runtime.execute(source_entry.clone()).await.unwrap(), None);
    assert_eq!(h.migration_calls().len(), 1);
    assert_eq!(
        h.record("m-src-done-drain", MigrationRole::Source)
            .await
            .local_phase,
        MigrationPhase::Completed
    );
    h.authority
        .submit(cancel_submission(
            "m-src-done-drain",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-done-drain", MigrationRole::Source);
    let restarted = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(restarted.execute(source_entry.clone()).await.unwrap(), None);
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PostSendForward)
    );
    assert!(marker.consumed_at.is_some());
    assert_eq!(h.migration_calls().len(), 1);
    assert_eq!(
        h.record("m-src-done-drain", MigrationRole::Source)
            .await
            .local_phase,
        MigrationPhase::Completed
    );

    // A completed replay always attempts pending-cancellation consumption. If
    // that drain fails after the durable record was loaded, it must return
    // non-terminal CutoverUnknown and leave the marker pending for retry
    // rather than succeeding or sending again.
    let drain_fail_vm = h.create_running_source("vm-src-done-drain-fail").await;
    let drain_fail_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-done-drain-fail",
            &drain_fail_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(drain_fail_entry.clone()).await.unwrap(),
        None
    );
    let calls_before = h.migration_calls().len();
    h.authority
        .submit(cancel_submission(
            "m-src-done-drain-fail",
            &drain_fail_vm,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let drain_cancel_op = cancel_operation_id("m-src-done-drain-fail", MigrationRole::Source);
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_completed_cancellation_drain();
    let runtime = h.runtime.clone();
    let replay_entry = drain_fail_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(replay_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("completed replay should reach cancellation drain");
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("drain failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));
    assert_eq!(h.migration_calls().len(), calls_before);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&drain_fail_entry.operation.id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    let marker = service
        .migration_cancellation(&drain_cancel_op)
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    h.finish().await;
}

#[tokio::test]
async fn completed_destination_replay_drains_pending_cancellation_and_returns_non_terminal_on_failure(
) {
    let mut h = MigrationHarness::new().await;
    h.controller.activate_migration();

    let vm_id = h.create_destination_vm("vm-dst-done-drain").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-done-drain",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(destination_entry.clone()).await.unwrap(),
        None
    );
    let calls_before = h.migration_calls().len();
    assert_eq!(
        h.record("m-dst-done-drain", MigrationRole::Destination)
            .await
            .local_phase,
        MigrationPhase::Completed
    );
    // Lifecycle activation promoted the live destination VM to version 2.
    h.authority
        .submit(cancel_submission(
            "m-dst-done-drain",
            &vm_id,
            MigrationRole::Destination,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-dst-done-drain", MigrationRole::Destination);
    let restarted = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(restarted.execute(destination_entry).await.unwrap(), None);
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PostSendForward)
    );
    assert!(marker.consumed_at.is_some());
    assert_eq!(h.migration_calls().len(), calls_before);
    assert_eq!(
        h.record("m-dst-done-drain", MigrationRole::Destination)
            .await
            .local_phase,
        MigrationPhase::Completed
    );

    let drain_fail_vm = h.create_destination_vm("vm-dst-done-drain-fail").await;
    let drain_fail_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-done-drain-fail",
            &drain_fail_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(drain_fail_entry.clone()).await.unwrap(),
        None
    );
    let drain_calls_before = h.migration_calls().len();
    // Lifecycle activation promoted the live destination VM to version 2.
    h.authority
        .submit(cancel_submission(
            "m-dst-done-drain-fail",
            &drain_fail_vm,
            MigrationRole::Destination,
            2,
        ))
        .await
        .unwrap();
    let drain_cancel_op = cancel_operation_id("m-dst-done-drain-fail", MigrationRole::Destination);
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_completed_cancellation_drain();
    let runtime = h.runtime.clone();
    let replay_entry = drain_fail_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(replay_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("completed destination replay should reach cancellation drain");
    let controller_calls_before = h.controller_calls();
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("drain failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));
    assert_eq!(h.migration_calls().len(), drain_calls_before);
    assert_eq!(h.controller_calls(), controller_calls_before);
    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&drain_fail_entry.operation.id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    let marker = service
        .migration_cancellation(&drain_cancel_op)
        .unwrap()
        .expect("cancel marker");
    assert!(marker.consumed_at.is_none());
    assert!(marker.outcome.is_none());
    h.finish().await;
}

#[tokio::test]
async fn destination_receiver_ready_poll_authority_failure_fails_closed_without_cleanup() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-poll-auth-fail").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-poll-auth-fail",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.adapter.park_next_migration_receive();
    h.adapter.park_next_migration_receive_ready();
    let runtime = h.runtime.clone();
    let execution_entry = destination_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(execution_entry).await });
    let receive_started = h.adapter.migration_receive_started.notified();
    let ready_started = h.adapter.migration_receive_ready_started.notified();
    tokio::time::timeout(Duration::from_secs(5), async {
        receive_started.await;
        ready_started.await;
    })
    .await
    .expect("receiver handshake should start and park");
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-poll-auth-fail"));

    // The authority disappears while the destination awaits receiver
    // readiness. The cancellation poll fails with a real transport error and
    // must fail closed: no durable transition, no destructive cleanup, no
    // terminal record, and the standby stays intact for inspection.
    h.stop_authority().await;
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("poll authority failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    let calls = h.controller_calls();
    assert!(
        calls.iter().any(|line| line.starts_with("standby_open:")),
        "standby resource prep should have happened before the poll failure: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "poll authority failure without durable transition must not cleanup: {calls:?}"
    );
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-poll-auth-fail"));
    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&destination_entry.operation.id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Prepared);
    assert!(record.receiver_ready_at.is_none());
    assert!(record.receive_started_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.refusal_code.is_none());

    let destination_tls =
        h.tls_snapshot_dir("vm-poll-auth-fail", "m-poll-auth-fail", "destination");
    assert!(
        destination_tls.is_dir(),
        "destination TLS snapshot must be retained while the receive worker is still in flight"
    );

    let finished = h.adapter.migration_receive_finished.notified();
    h.adapter.migration_receive_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), finished)
        .await
        .expect("released receive task should finish");
    // The receive worker owns pre-send snapshot cleanup and removes it only
    // after its CH call has returned; standby resources stay withheld.
    h.wait_for_tls_snapshot_removed(&destination_tls).await;
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-poll-auth-fail"));
    h.finish().await;
}

#[tokio::test]
async fn destination_pre_send_rollback_never_deletes_tls_snapshot_while_receive_worker_in_flight() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-no-race-tls").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-no-race-tls",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    h.adapter.park_next_migration_receive();
    h.adapter.park_next_migration_receive_ready();
    h.adapter.hold_next_migration_receive_after_abort();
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
    let destination_tls = h.tls_snapshot_dir("vm-no-race-tls", "m-no-race-tls", "destination");
    assert!(
        destination_tls.is_dir(),
        "destination TLS snapshot must exist while receive is in flight"
    );

    h.authority
        .submit(cancel_submission(
            "m-no-race-tls",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let abort_held = h.adapter.migration_receive_abort_held.notified();
    tokio::time::timeout(Duration::from_secs(5), abort_held)
        .await
        .expect("standby deletion should abort the parked receive worker");
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("pre-send rollback must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationPreconditionFailed));
    let record = h.record("m-no-race-tls", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(!record.active);
    // The receive worker is still inside its CH receive call even after abort
    // was signalled: rollback must not have removed the snapshot yet.
    assert!(
        destination_tls.is_dir(),
        "destination TLS snapshot must not be deleted while the receive worker is still active"
    );

    let finished = h.adapter.migration_receive_finished.notified();
    h.adapter.migration_receive_abort_release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), finished)
        .await
        .expect("released receive worker should finish");
    h.wait_for_tls_snapshot_removed(&destination_tls).await;
    h.finish().await;
}

#[tokio::test]
async fn destination_cancellation_poll_authority_failure_before_standby_vmm_cleans_tls_snapshot() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-poll-pre-standby").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-poll-pre-standby",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let operation_id = destination_entry.operation.id.clone();
    h.controller.pause_step_once("standby_open:1");
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(destination_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.controller.pause_step_reached.notified(),
    )
    .await
    .expect("standby open should pause before the pre-standby-vmm cancellation poll");
    let destination_tls =
        h.tls_snapshot_dir("vm-poll-pre-standby", "m-poll-pre-standby", "destination");
    assert!(destination_tls.is_dir());

    h.stop_authority().await;
    h.controller.pause_step_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("pre-standby poll authority failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert!(
        !destination_tls.exists(),
        "pre-worker cancellation poll authority failure must clean the destination TLS snapshot synchronously"
    );
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "poll authority failure must still withhold standby cleanup: {calls:?}"
    );
    assert!(h.migration_calls().is_empty());
    assert!(!h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-poll-pre-standby"));
    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&operation_id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Prepared);
    assert!(record.receiver_ready_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    h.finish().await;
}

#[tokio::test]
async fn destination_cancellation_poll_authority_failure_before_receiver_cleans_tls_snapshot() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-poll-pre-recv").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-poll-pre-recv",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let operation_id = destination_entry.operation.id.clone();
    h.adapter.pause_next_create_vm_return();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(destination_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.create_vm_return_pause_started.notified(),
    )
    .await
    .expect("standby create should pause before the pre-receiver cancellation poll");
    let destination_tls = h.tls_snapshot_dir("vm-poll-pre-recv", "m-poll-pre-recv", "destination");
    assert!(destination_tls.is_dir());

    h.stop_authority().await;
    h.adapter.create_vm_return_pause_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("pre-receiver poll authority failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert!(
        !destination_tls.exists(),
        "pre-receiver cancellation poll authority failure must clean the destination TLS snapshot synchronously"
    );
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-poll-pre-recv"));
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "poll authority failure must still withhold standby cleanup: {calls:?}"
    );
    assert!(h.migration_calls().is_empty());
    let service = h.offline_service();
    let record = service
        .migration_record_by_operation(&operation_id)
        .unwrap()
        .expect("migration record");
    assert_eq!(record.local_phase, MigrationPhase::Prepared);
    assert!(record.receiver_ready_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    h.finish().await;
}

#[tokio::test]
async fn source_pre_intent_cancel_consume_failure_keeps_terminal_and_replay_retries_pre_send() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-pre-consume").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-pre-consume",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.authority
        .submit(cancel_submission(
            "m-src-pre-consume",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-pre-consume", MigrationRole::Source);
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_pre_send_cancellation_drain();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("source pre-intent rollback should reach the cancellation drain gate");
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("consume failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());

    {
        let service = h.offline_service();
        let record = service
            .migration_record_by_operation(&op_id)
            .unwrap()
            .expect("migration record");
        assert_eq!(record.local_phase, MigrationPhase::RolledBack);
        assert!(!record.active);
        assert!(record.terminal_at.is_some());
        assert!(record.send_invoked_at.is_none());
        assert!(record.refusal_code.is_none());
        assert!(record.intent_recorded_at.is_none());
        let marker = service
            .migration_cancellation(&cancel_op)
            .unwrap()
            .expect("cancel marker");
        assert!(marker.consumed_at.is_none());
        assert!(marker.outcome.is_none());
    }

    h.restart_authority().await;
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let record = h.record("m-src-pre-consume", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(record.refusal_code.is_none());
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(marker.consumed_at.is_some());
    assert!(h.migration_calls().is_empty());

    // A further terminal replay is effect-free and keeps the consumed marker.
    let replayed_again = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed_again.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert_eq!(
        h.record("m-src-pre-consume", MigrationRole::Source)
            .await
            .local_phase,
        MigrationPhase::RolledBack
    );
    assert_eq!(h.migration_calls().len(), 0);
    h.finish().await;
}

#[tokio::test]
async fn source_post_intent_clear_consume_failure_keeps_terminal_and_replay_retries_pre_send() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-intent-consume").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-intent-consume",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-src-intent-consume").unwrap();
    h.authority
        .record_migration_source_intent(migration_id, op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .submit(cancel_submission(
            "m-src-intent-consume",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-intent-consume", MigrationRole::Source);
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_pre_send_cancellation_drain();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("source post-intent clear should reach the cancellation drain gate");
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("consume failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());

    {
        let service = h.offline_service();
        let record = service
            .migration_record_by_operation(&op_id)
            .unwrap()
            .expect("migration record");
        assert_eq!(record.local_phase, MigrationPhase::RolledBack);
        assert!(!record.active);
        assert!(record.terminal_at.is_some());
        assert!(record.intent_recorded_at.is_some());
        assert!(record.intent_cleared_at.is_some());
        assert_eq!(
            record.intent_clear_reason.as_deref(),
            Some("cancelled_pre_send")
        );
        assert!(record.send_invoked_at.is_none());
        assert!(record.refusal_code.is_none());
        let marker = service
            .migration_cancellation(&cancel_op)
            .unwrap()
            .expect("cancel marker");
        assert!(marker.consumed_at.is_none());
        assert!(marker.outcome.is_none());
    }

    h.restart_authority().await;
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let record = h
        .record("m-src-intent-consume", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert_eq!(
        record.intent_clear_reason.as_deref(),
        Some("cancelled_pre_send")
    );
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
    assert!(marker.consumed_at.is_some());
    assert!(h.migration_calls().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn terminal_pre_send_destination_replay_drain_failure_keeps_terminal_and_retries_pre_send() {
    let mut h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-pre-replay").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-pre-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-dst-pre-replay").unwrap();
    h.authority
        .submit(cancel_submission(
            "m-dst-pre-replay",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-dst-pre-replay", MigrationRole::Destination);
    let rolled_back = h
        .authority
        .record_migration_rolled_back(
            migration_id,
            MigrationRole::Destination,
            op_id.clone(),
            "pre_send_replay_test".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(rolled_back.local_phase, MigrationPhase::RolledBack);
    assert!(!rolled_back.active);
    assert!(rolled_back.terminal_at.is_some());
    let (reached, release) = h
        .runtime
        .debug_park_before_migration_pre_send_cancellation_drain();
    let runtime = h.runtime.clone();
    let spawned_entry = destination_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("terminal pre-send replay should reach cancellation drain gate");
    h.stop_authority().await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("drain failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert!(h.migration_calls().is_empty());
    assert!(h.controller_calls().is_empty());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());

    {
        let service = h.offline_service();
        let record = service
            .migration_record_by_operation(&op_id)
            .unwrap()
            .expect("migration record");
        assert_eq!(record.local_phase, MigrationPhase::RolledBack);
        assert!(!record.active);
        assert!(record.terminal_at.is_some());
        assert!(record.refusal_code.is_none());
        assert!(record.receiver_ready_at.is_none());
        let marker = service
            .migration_cancellation(&cancel_op)
            .unwrap()
            .expect("cancel marker");
        assert!(marker.consumed_at.is_none());
        assert!(marker.outcome.is_none());
    }

    h.restart_authority().await;
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    let record = h
        .record("m-dst-pre-replay", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(record.refusal_code.is_none());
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
    assert!(marker.consumed_at.is_some());
    assert!(h.migration_calls().is_empty());
    assert!(h.controller_calls().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn terminal_refused_source_replay_drains_pending_cancel_as_pre_send_rollback() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-refused-replay").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-refused-replay",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-src-refused-replay").unwrap();
    h.authority
        .submit(cancel_submission(
            "m-src-refused-replay",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-refused-replay", MigrationRole::Source);
    h.authority
        .record_migration_refused(
            migration_id,
            MigrationRole::Source,
            op_id,
            "MIGRATION_VM_UNHEALTHY".to_owned(),
            "source vm was not running".to_owned(),
        )
        .await
        .unwrap();
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationVmUnhealthy
    );
    let record = h
        .record("m-src-refused-replay", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_VM_UNHEALTHY")
    );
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
    assert!(marker.consumed_at.is_some());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn terminal_source_resumed_replay_never_drains_pending_cancel_as_pre_send_rollback() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-resumed-replay").await;
    *h.adapter.migration_definitive_failure.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-resumed-replay",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationSourceResumed
    );
    let record = h
        .record("m-src-resumed-replay", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert_eq!(
        record.intent_clear_reason.as_deref(),
        Some("source_resumed")
    );
    h.authority
        .submit(cancel_submission(
            "m-src-resumed-replay",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-resumed-replay", MigrationRole::Source);
    assert!(h
        .authority
        .pending_migration_cancellation(op_id)
        .await
        .unwrap()
        .is_some());
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationSourceResumed
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(
        marker.consumed_at.is_none(),
        "post-send source-resumed replay must never drain as PreSendRollback"
    );
    assert!(marker.outcome.is_none());
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn early_source_authority_failure_parks_durable_attention_and_stays_replay_safe() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-early-park").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-early-park",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-src-early-park").unwrap();
    let pending = h
        .authority
        .record_migration_cleanup_pending(
            migration_id.clone(),
            MigrationRole::Source,
            op_id.clone(),
            "MIGRATION_PRECONDITION_FAILED".to_owned(),
            "synthetic active phase forcing the source intent transition to fail".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(pending.local_phase, MigrationPhase::CleanupPending);
    assert!(pending.active);

    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h.record("m-src-early-park", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("source pre-send intent transition"),
        "{reason}"
    );
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());

    h.authority
        .submit(cancel_submission(
            "m-src-early-park",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-early-park", MigrationRole::Source);
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h.record("m-src-early-park", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h.migration_calls().is_empty());
    let marker = h
        .authority
        .migration_cancellation(cancel_op.clone())
        .await
        .unwrap()
        .expect("cancel marker");
    assert!(
        marker.consumed_at.is_none(),
        "pre-send source NeedsAttention replay must withhold cancellation consumption"
    );
    assert!(marker.outcome.is_none());

    let finalized = h
        .authority
        .finalize_migration_needs_attention_pre_send(
            migration_id,
            MigrationRole::Source,
            op_id,
            MigrationPhase::RolledBack,
            "operator confirmed source pre-send attention without send".to_owned(),
        )
        .await
        .unwrap();
    assert_eq!(finalized.local_phase, MigrationPhase::RolledBack);
    assert!(!finalized.active);
    assert!(finalized.terminal_at.is_some());
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker after terminal replay");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PreSendRollback)
    );
    assert!(marker.consumed_at.is_some());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn early_authority_transition_and_attention_failures_keep_active_records_replay_safe() {
    let h = MigrationHarness::new().await;

    let source_vm = h.create_running_source("vm-src-early-auth-fail").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-early-auth-fail",
            &source_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let source_op = source_entry.operation.id.clone();
    h.fail_operation_terminally(&source_op).await;
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-src-early-auth-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Accepted);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.refusal_code.is_none());
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    let replayed_source = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed_source.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-src-early-auth-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Accepted);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h.migration_calls().is_empty());

    let destination_vm = h.create_destination_vm("vm-dst-early-auth-fail").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-early-auth-fail",
            &destination_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let destination_op = destination_entry.operation.id.clone();
    h.fail_operation_terminally(&destination_op).await;
    assert_eq!(
        h.runtime
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-dst-early-auth-fail", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Accepted);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.refusal_code.is_none());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(!h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-early-auth-fail"));
    let replayed_destination = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed_destination
            .execute(destination_entry)
            .await
            .unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-dst-early-auth-fail", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Accepted);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_standby_mock_fidelity_covers_idempotent_grant_hint_mismatch_and_authority_errors(
) {
    // Already-promoted active grant: forward completion re-verifies promotion
    // idempotently without another authority acquire and carries the operation
    // id.
    let active_h = MigrationHarness::new().await;
    let active_vm = active_h.create_destination_vm("vm-dst-active-grant").await;
    let active_entry = active_h
        .submit_and_claim(migrate_submission(
            "m-dst-active-grant",
            &active_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let active_op = active_entry.operation.id.clone();
    let active_migration = MigrationId::new("m-dst-active-grant").unwrap();
    active_h
        .authority
        .record_migration_standby_preparing(active_migration.clone(), active_op.clone(), None)
        .await
        .unwrap();
    active_h
        .authority
        .record_migration_receiver_ready(active_migration.clone(), active_op.clone(), None)
        .await
        .unwrap();
    active_h
        .authority
        .record_migration_receive_started(active_migration.clone(), active_op.clone(), None)
        .await
        .unwrap();
    active_h
        .authority
        .record_migration_receive_completed(active_migration.clone(), active_op.clone(), None)
        .await
        .unwrap();
    active_h
        .authority
        .record_migration_activation_observed(active_migration, active_op.clone(), None)
        .await
        .unwrap();
    active_h.adapter.seed_vm("vm-dst-active-grant", "Running");
    active_h
        .controller
        .set_standby_hint("vol-0", MockStandbyHintState::Active);
    assert_eq!(active_h.runtime.execute(active_entry).await.unwrap(), None);
    let record = active_h
        .record("m-dst-active-grant", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.activated_at.is_some());
    assert!(record.terminal_at.is_some());
    assert_eq!(
        *active_h.controller.standby_promote_acquires.lock().unwrap(),
        0
    );
    let promotes = active_h
        .controller
        .standby_promote_calls
        .lock()
        .unwrap()
        .clone();
    assert!(!promotes.is_empty());
    assert!(promotes
        .iter()
        .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some(active_op.as_str())));
    assert!(active_h.migration_calls().is_empty());
    assert!(active_h
        .controller
        .standby_open_calls
        .lock()
        .unwrap()
        .is_empty());
    active_h.finish().await;

    // Prepared-hint grant mismatch fails closed after activation is observable
    // (NFS_LEASE_FENCED) and parks non-terminal ActivationFailed without
    // cleanup, terminal refusal, or activation.
    let mismatch_h = MigrationHarness::new().await;
    let mismatch_vm = mismatch_h.create_destination_vm("vm-dst-mismatch").await;
    let mismatch_entry = mismatch_h
        .submit_and_claim(migrate_submission(
            "m-dst-mismatch",
            &mismatch_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let mismatch_op = mismatch_entry.operation.id.clone();
    let mismatch_migration = MigrationId::new("m-dst-mismatch").unwrap();
    mismatch_h
        .authority
        .record_migration_standby_preparing(mismatch_migration.clone(), mismatch_op.clone(), None)
        .await
        .unwrap();
    mismatch_h
        .authority
        .record_migration_receiver_ready(mismatch_migration.clone(), mismatch_op.clone(), None)
        .await
        .unwrap();
    mismatch_h
        .authority
        .record_migration_receive_started(mismatch_migration.clone(), mismatch_op.clone(), None)
        .await
        .unwrap();
    mismatch_h
        .authority
        .record_migration_receive_completed(mismatch_migration.clone(), mismatch_op.clone(), None)
        .await
        .unwrap();
    mismatch_h
        .authority
        .record_migration_activation_observed(mismatch_migration, mismatch_op.clone(), None)
        .await
        .unwrap();
    mismatch_h.adapter.seed_vm("vm-dst-mismatch", "Running");
    mismatch_h.controller.activate_migration();
    mismatch_h
        .controller
        .set_standby_hint("vol-0", MockStandbyHintState::PreparedGrantMismatch);
    assert_eq!(
        mismatch_h
            .runtime
            .execute(mismatch_entry)
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = mismatch_h
        .record("m-dst-mismatch", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("NFS_LEASE_FENCED"), "{reason}");
    assert!(record.activated_at.is_none());
    assert!(mismatch_h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-mismatch"));
    let calls = mismatch_h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "promotion mismatch must not cleanup the standby: {calls:?}"
    );
    let promotes = mismatch_h
        .controller
        .standby_promote_calls
        .lock()
        .unwrap()
        .clone();
    assert!(!promotes.is_empty());
    assert!(promotes
        .iter()
        .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some(mismatch_op.as_str())));
    mismatch_h.finish().await;

    // Standby-open authority errors are wrapped as MIGRATION_LEASE_CONFLICT
    // and propagate as the deterministic lease-conflict refusal.
    let open_h = MigrationHarness::new().await;
    let open_vm = open_h.create_destination_vm("vm-dst-open-auth").await;
    let open_entry = open_h
        .submit_and_claim(migrate_submission(
            "m-dst-open-auth",
            &open_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    open_h
        .controller
        .fail_next_standby_open_authority_with(ChvError::ControlPlaneUnavailable {
            reason: "standby lease cp unavailable".to_owned(),
        });
    assert_eq!(
        open_h.runtime.execute(open_entry).await.unwrap_err(),
        RuntimeFailure::MigrationLeaseConflict
    );
    let record = open_h
        .record("m-dst-open-auth", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_LEASE_CONFLICT")
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(reason.contains("standby lease cp unavailable"), "{reason}");
    assert!(open_h
        .controller
        .standby_open_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(!open_h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-open-auth"));
    open_h.finish().await;

    // Raw promotion authority errors propagate into the activation failure
    // reason and park non-terminal ActivationFailed without cleanup.
    let promote_h = MigrationHarness::new().await;
    let promote_vm = promote_h.create_destination_vm("vm-dst-promote-auth").await;
    *promote_h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    promote_h.controller.activate_migration();
    let promote_entry = promote_h
        .submit_and_claim(migrate_submission(
            "m-dst-promote-auth",
            &promote_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let promote_op = promote_entry.operation.id.clone();
    promote_h
        .controller
        .fail_next_standby_promote_with(ChvError::ControlPlaneUnavailable {
            reason: "promotion lease cp unavailable".to_owned(),
        });
    assert_eq!(
        promote_h.runtime.execute(promote_entry).await.unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = promote_h
        .record("m-dst-promote-auth", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    let reason = record.refusal_reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains("promotion lease cp unavailable"),
        "{reason}"
    );
    let promotes = promote_h
        .controller
        .standby_promote_calls
        .lock()
        .unwrap()
        .clone();
    assert!(!promotes.is_empty());
    assert!(promotes
        .iter()
        .all(|(vol, op)| vol == "vol-0" && op.as_deref() == Some(promote_op.as_str())));
    assert!(promote_h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-promote-auth"));
    let calls = promote_h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "promotion authority failure must not cleanup the standby: {calls:?}"
    );
    promote_h.finish().await;
}

#[tokio::test]
async fn early_record_read_authority_failure_keeps_active_records_replay_safe_and_converges_after_restart(
) {
    // Source: authority transport failure on the very first durable record
    // read must attempt attention, return non-terminal Ambiguous, and leave
    // the accepted record active so a restarted authority replay succeeds.
    let mut source_h = MigrationHarness::new().await;
    let source_vm = source_h.create_running_source("vm-src-read-retry").await;
    let source_entry = source_h
        .submit_and_claim(migrate_submission(
            "m-src-read-retry",
            &source_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let source_op = source_entry.operation.id.clone();
    source_h.stop_authority().await;
    assert_eq!(
        source_h
            .runtime
            .execute(source_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert!(source_h.migration_calls().is_empty());
    assert!(source_h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(source_h.adapter.resume_calls.lock().unwrap().is_empty());
    {
        let service = source_h.offline_service();
        let record = service
            .migration_record_by_operation(&source_op)
            .unwrap()
            .expect("migration record");
        assert_eq!(record.local_phase, MigrationPhase::Accepted);
        assert!(record.active);
        assert!(record.terminal_at.is_none());
        assert!(record.refusal_code.is_none());
        assert!(record.intent_recorded_at.is_none());
        assert!(record.send_invoked_at.is_none());
    }
    source_h.restart_authority().await;
    let source_replay = fresh_bound_runtime(&source_h, Duration::ZERO).await;
    assert_eq!(source_replay.execute(source_entry).await.unwrap(), None);
    let record = source_h
        .record("m-src-read-retry", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert_eq!(source_h.migration_calls().len(), 1);
    assert!(source_h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(source_h.adapter.resume_calls.lock().unwrap().is_empty());
    source_h.finish().await;

    // Destination: the same early read failure must not materialize standby
    // resources, fabricate a terminal refusal, or consume any cancellation.
    let mut destination_h = MigrationHarness::new().await;
    let destination_vm = destination_h
        .create_destination_vm("vm-dst-read-retry")
        .await;
    let destination_entry = destination_h
        .submit_and_claim(migrate_submission(
            "m-dst-read-retry",
            &destination_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let destination_op = destination_entry.operation.id.clone();
    *destination_h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    destination_h.controller.activate_migration();
    destination_h.stop_authority().await;
    assert_eq!(
        destination_h
            .runtime
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert!(destination_h.migration_calls().is_empty());
    assert!(destination_h
        .controller
        .standby_open_calls
        .lock()
        .unwrap()
        .is_empty());
    assert!(destination_h.controller_calls().is_empty());
    assert!(!destination_h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-read-retry"));
    {
        let service = destination_h.offline_service();
        let record = service
            .migration_record_by_operation(&destination_op)
            .unwrap()
            .expect("migration record");
        assert_eq!(record.local_phase, MigrationPhase::Accepted);
        assert!(record.active);
        assert!(record.terminal_at.is_none());
        assert!(record.refusal_code.is_none());
        assert!(record.receiver_ready_at.is_none());
    }
    destination_h.restart_authority().await;
    let destination_replay = fresh_bound_runtime(&destination_h, Duration::ZERO).await;
    assert_eq!(
        destination_replay.execute(destination_entry).await.unwrap(),
        None
    );
    let record = destination_h
        .record("m-dst-read-retry", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert_eq!(
        destination_h
            .controller
            .standby_open_calls
            .lock()
            .unwrap()
            .len(),
        1
    );
    destination_h.finish().await;
}

#[tokio::test]
async fn source_needs_attention_forward_completion_replay_resolves_and_retains_source_intent() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-needs-forward").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-needs-forward",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-src-needs-forward").unwrap();
    h.authority
        .record_migration_source_intent(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_send_invoked(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_cutover_observed(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_needs_attention(
            migration_id.clone(),
            MigrationRole::Source,
            op_id.clone(),
            Some(RuntimeFailure::MigrationCutoverUnknown.code().to_owned()),
            "synthetic source quarantine with complete durable cutover proof".to_owned(),
        )
        .await
        .unwrap();
    h.authority
        .submit(cancel_submission(
            "m-src-needs-forward",
            &vm_id,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-src-needs-forward", MigrationRole::Source);
    assert!(h.migration_calls().is_empty());

    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(replayed.execute(source_entry.clone()).await.unwrap(), None);
    let record = h.record("m-src-needs-forward", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert_eq!(record.resolution_completed, Some(true));
    let resolution_note = record.resolution_note.as_deref().unwrap_or_default();
    assert!(
        resolution_note.contains("forward completion"),
        "{resolution_note}"
    );
    assert!(record.has_unresolved_source_intent());
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_some());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    let marker = h
        .authority
        .migration_cancellation(cancel_op)
        .await
        .unwrap()
        .expect("cancel marker");
    assert_eq!(
        marker.outcome,
        Some(MigrationCancellationOutcome::PostSendForward)
    );
    assert!(marker.consumed_at.is_some());
    let fence = h
        .authority
        .migration_start_fence(vm_id)
        .await
        .unwrap()
        .expect("forward-completed source intent remains fenced");
    assert_eq!(fence.restart_class, MigrationRestartClass::PostCutover);
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());

    let completed_replay = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(completed_replay.execute(source_entry).await.unwrap(), None);
    assert!(h.migration_calls().is_empty());
    h.finish().await;
}

/// Core-managed lifecycle effects persist real observed power to the Core
/// `vms` row through the bound authority. A failed adapter probe never
/// overwrites state, and persistence failures are logged without masking a
/// successful hypervisor effect.
#[tokio::test]
async fn runtime_lifecycle_persists_observed_power_state() {
    let h = MigrationHarness::new().await;
    let vm_name = "vm-observed-lifecycle";
    let vm_id = h.create_destination_vm(vm_name).await;
    h.adapter.seed_vm(vm_name, "Running");

    let start = entry(
        OperationKind::StartVm,
        vm_name,
        "op-observed-start",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    h.runtime.execute(start).await.unwrap();
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Running
    );

    let pause = entry(
        OperationKind::PauseVm,
        vm_name,
        "op-observed-pause",
        MutationCommand::PauseVm {
            vm_id: vm_id.clone(),
        },
    );
    h.runtime.execute(pause).await.unwrap();
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Paused
    );

    let resume = entry(
        OperationKind::ResumeVm,
        vm_name,
        "op-observed-resume",
        MutationCommand::ResumeVm {
            vm_id: vm_id.clone(),
        },
    );
    h.runtime.execute(resume).await.unwrap();
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Running
    );

    let stop = entry(
        OperationKind::StopVm,
        vm_name,
        "op-observed-stop",
        MutationCommand::StopVm {
            vm_id: vm_id.clone(),
        },
    );
    h.runtime.execute(stop).await.unwrap();
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Stopped
    );

    let reboot = entry(
        OperationKind::RebootVm,
        vm_name,
        "op-observed-reboot",
        MutationCommand::RebootVm {
            vm_id: vm_id.clone(),
        },
    );
    h.runtime.execute(reboot).await.unwrap();
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Running
    );

    // Failed adapter effect with a successful probe refreshes to the real
    // observed state.
    h.adapter
        .vm_states
        .lock()
        .unwrap()
        .insert(vm_name.to_owned(), "Paused".to_owned());
    *h.adapter.fail_start.lock().unwrap() = true;
    let failed_start = entry(
        OperationKind::StartVm,
        vm_name,
        "op-observed-start-fail",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    assert!(h.runtime.execute(failed_start).await.is_err());
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Paused
    );

    // Failed probe fails closed to Unknown instead of preserving a stale
    // observation.
    h.adapter.fail_next_vm_info_with(ChvError::Internal {
        reason: "forced observed-state probe failure".to_string(),
    });
    let failed_start_again = entry(
        OperationKind::StartVm,
        vm_name,
        "op-observed-start-probe-fail",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    assert!(h.runtime.execute(failed_start_again).await.is_err());
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Unknown
    );

    // Persistence failure (authority unavailable) must not mask a successful
    // adapter effect.
    *h.adapter.fail_start.lock().unwrap() = false;
    let h = h;
    h.authority.shutdown().await.unwrap();
    let stop_without_authority = entry(
        OperationKind::StopVm,
        vm_name,
        "op-observed-stop-no-authority",
        MutationCommand::StopVm {
            vm_id: vm_id.clone(),
        },
    );
    h.runtime.execute(stop_without_authority).await.unwrap();
    h.finish().await;
}

fn migrate_submission_with_definition(
    migration_id: &str,
    vm_id: &VmId,
    definition: VmDefinition,
    expected: u64,
    receiver_url: &str,
) -> SubmitMutation {
    let mut submission = migrate_submission(
        migration_id,
        vm_id,
        MigrationRole::Destination,
        expected,
        receiver_url,
    );
    if let MutationCommand::MigrateVm {
        destination_vm_definition,
        ..
    } = &mut submission.command
    {
        *destination_vm_definition = Some(definition);
    }
    submission
}

#[tokio::test]
async fn staged_destination_absent_vm_succeeds_using_only_staged_definition() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-dst").unwrap();
    let definition = migration_definition("vm-staged-dst");
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-dst",
            &vm_id,
            definition,
            1,
            RECEIVER_URL,
        ))
        .await;
    let migration_id = MigrationId::new("m-staged-dst").unwrap();
    let staging = h
        .authority
        .migration_destination_staging(migration_id.clone(), vm_id.clone())
        .await
        .unwrap()
        .expect("staged destination provenance");
    assert_eq!(staging.state, "staged");
    assert_eq!(staging.staged_vm_version, version(1));
    assert!(staging.cleaned_vm_version.is_none());
    assert!(staging.activated_vm_version.is_none());
    assert!(!staging.definition_fingerprint.is_empty());

    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller.activate_migration();
    let op_id = destination_entry.operation.id.to_string();
    assert_eq!(h.runtime.execute(destination_entry).await.unwrap(), None);

    let record = h.record("m-staged-dst", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.receiver_ready_at.is_some());
    assert!(record.receive_started_at.is_some());
    assert!(record.receive_completed_at.is_some());
    assert!(record.cutover_observed_at.is_some());
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_some());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());

    let staging = h
        .authority
        .migration_destination_staging(migration_id, vm_id.clone())
        .await
        .unwrap()
        .expect("activated staging provenance");
    assert_eq!(staging.state, "activated");
    assert!(staging.cleaned_vm_version.is_none());
    assert_eq!(staging.activated_vm_version, Some(version(2)));
    assert!(staging.activated_at.is_some());
    let promoted = h.authority.observe_vm_core_state(vm_id).await.unwrap();
    assert_eq!(promoted.status, cellhv_core_store::VmCoreStateStatus::Found);
    assert_eq!(promoted.resource_version, Some(version(2)));
    assert_eq!(
        promoted.requested_power_state,
        Some(RequestedPowerState::Running)
    );
    assert_eq!(
        promoted.observed_power_state,
        Some(ObservedPowerState::Running)
    );

    let opens = h.controller.standby_open_calls.lock().unwrap().clone();
    assert_eq!(
        opens,
        vec![(
            "vol-0".to_owned(),
            "nfs".to_owned(),
            "/mnt/chv-shared/vol-0.img".to_owned(),
            Some(op_id)
        )]
    );
    let log = h.controller_calls();
    assert!(
        !log.iter().any(|line| line.starts_with("open:")),
        "staged destination must only use the serial-off non-writable standby seam: {log:?}"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn migration_source_preserves_network_mtu_in_live_definition() {
    let h = MigrationHarness::new().await;
    let mut definition = migration_definition("vm-src-mtu");
    let mut l2 = valid_l2();
    l2.mtu = Some(1400);
    definition.networks = vec![migration_network(Some(l2))];
    let vm_id = h.create_running_source_with(definition).await;
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-mtu",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let live = h.authority.vm(vm_id).await.unwrap();
    assert_eq!(live.networks.len(), 1);
    assert_eq!(
        live.networks[0].l2.as_ref().and_then(|l2| l2.mtu),
        Some(1400),
        "source migration preflight/send must preserve the network MTU definition"
    );
    assert_eq!(h.migration_calls().len(), 1);
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_preserves_network_mtu_in_standby_config_and_sidecar() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-mtu").unwrap();
    let mut definition = migration_definition("vm-staged-mtu");
    let mut l2 = valid_l2();
    l2.mtu = Some(1400);
    definition.networks = vec![migration_network(Some(l2))];
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-mtu",
            &vm_id,
            definition,
            1,
            RECEIVER_URL,
        ))
        .await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller.activate_migration();
    assert_eq!(h.runtime.execute(destination_entry).await.unwrap(), None);

    {
        let vms = h.adapter.vms.lock().unwrap();
        let config = vms.get("vm-staged-mtu").expect("standby VMM present");
        assert_eq!(config.nics.len(), 1);
        assert_eq!(
            config.nics[0].mtu,
            Some(1400),
            "destination standby VmNicConfig must carry the staged network MTU"
        );
    }
    assert!(
        h.controller
            .network_l2_mtus
            .lock()
            .unwrap()
            .contains(&("net-0".to_string(), Some(1400))),
        "destination topology ensure must carry the staged network MTU"
    );
    let vm_dir = h.vm_dir("vm-staged-mtu");
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vm_dir.join("vm-config.json")).unwrap())
            .unwrap();
    assert_eq!(config["net"][0]["mtu"], serde_json::json!(1400));
    let sidecar: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(vm_dir.join("network-attachments.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(sidecar["attachments"][0]["mtu"], serde_json::json!(1400));
    let record = h.record("m-staged-mtu", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_rejects_out_of_range_network_mtu_at_acceptance() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-bad-mtu").unwrap();
    let mut definition = migration_definition("vm-staged-bad-mtu");
    let mut l2 = valid_l2();
    l2.mtu = Some(9001);
    definition.networks = vec![migration_network(Some(l2))];
    let error = h
        .authority
        .submit(migrate_submission_with_definition(
            "m-staged-bad-mtu",
            &vm_id,
            definition,
            1,
            RECEIVER_URL,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            AuthorityActorError::Service(OperationServiceError::Store(
                cellhv_core_store::StoreError::InvalidDomain(ref message)
            )) if message.contains("network.l2.mtu")
        ),
        "out-of-range staged MTU must be refused as invalid: {error:?}"
    );
    assert!(h
        .authority
        .migration_destination_staging(MigrationId::new("m-staged-bad-mtu").unwrap(), vm_id)
        .await
        .unwrap()
        .is_none());
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_mtu_is_immutable_and_cannot_be_rewritten_after_staging() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-mtu-change").unwrap();
    let mut definition = migration_definition("vm-staged-mtu-change");
    let mut l2 = valid_l2();
    l2.mtu = Some(1400);
    definition.networks = vec![migration_network(Some(l2))];
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-mtu-change",
            &vm_id,
            definition,
            1,
            RECEIVER_URL,
        ))
        .await;
    let migration_id = MigrationId::new("m-staged-mtu-change").unwrap();

    // The generic UpdateVm validator is the only public mutation path, and it
    // refuses attachment-topology changes; the live staged definition must
    // therefore retain the exact staged MTU through activation checks.
    let mut updated = migration_definition("vm-staged-mtu-change");
    let mut updated_l2 = valid_l2();
    updated_l2.mtu = Some(1450);
    updated.networks = vec![migration_network(Some(updated_l2))];
    updated.resource_version = version(2);
    let error = h
        .authority
        .submit(submission(
            MutationCommand::UpdateVm {
                definition: updated,
            },
            "update-staged-mtu-change",
            "key-update-staged-mtu-change",
            1,
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            AuthorityActorError::Service(OperationServiceError::Invalid(ref message))
                if message.contains("attachment topology")
        ),
        "staged network MTU rewrite must be refused: {error:?}"
    );
    let live = h.authority.vm(vm_id.clone()).await.unwrap();
    assert_eq!(
        live.networks[0].l2.as_ref().and_then(|l2| l2.mtu),
        Some(1400),
        "staged MTU must remain unchanged after the refused update"
    );
    let staging = h
        .authority
        .migration_destination_staging(migration_id, vm_id)
        .await
        .unwrap()
        .expect("staging provenance remains");
    assert_eq!(staging.state, "staged");
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller.activate_migration();
    assert_eq!(h.runtime.execute(destination_entry).await.unwrap(), None);
    assert_eq!(
        h.adapter.vms.lock().unwrap()["vm-staged-mtu-change"].nics[0].mtu,
        Some(1400)
    );
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_modified_live_definition_parks_without_fallback_cleanup() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-tamper").unwrap();
    let definition = migration_definition("vm-staged-tamper");
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-tamper",
            &vm_id,
            definition,
            1,
            RECEIVER_URL,
        ))
        .await;
    let migration_id = MigrationId::new("m-staged-tamper").unwrap();

    // Mutate the live staged VM definition/version after acceptance (for
    // example via a direct Core update) so the live row no longer matches the
    // exact staged provenance.
    let mut updated = migration_definition("vm-staged-tamper");
    updated.resource_version = version(2);
    updated.compute.vcpus = 4;
    h.authority
        .submit(submission(
            MutationCommand::UpdateVm {
                definition: updated,
            },
            "update-staged-tamper",
            "key-update-staged-tamper",
            1,
        ))
        .await
        .unwrap();
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller.activate_migration();

    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    let record = h
        .record("m-staged-tamper", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(RuntimeFailure::Ambiguous.code())
    );
    let staging = h
        .authority
        .migration_destination_staging(migration_id, vm_id)
        .await
        .unwrap()
        .expect("staging provenance remains");
    assert_eq!(staging.state, "staged");
    assert!(staging.cleaned_vm_version.is_none());
    assert!(staging.activated_vm_version.is_none());
    assert!(h.adapter.vms.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_pre_send_conflict_cleans_only_staging_and_finalizes_refusal() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-clean").unwrap();
    let definition = migration_definition("vm-staged-clean");
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-clean",
            &vm_id,
            definition,
            1,
            RECEIVER_URL,
        ))
        .await;
    let migration_id = MigrationId::new("m-staged-clean").unwrap();
    // An unrelated preexisting local VMM is a conflict; the pre-send staging
    // cleanup must tombstone the staged Core VM row without touching it.
    h.adapter.seed_vm("vm-staged-clean", "Created");

    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationDestConflict
    );
    let record = h.record("m-staged-clean", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_DEST_CONFLICT")
    );
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(record.receiver_ready_at.is_none());
    assert!(record.send_invoked_at.is_none());

    let staging = h
        .authority
        .migration_destination_staging(migration_id, vm_id.clone())
        .await
        .unwrap()
        .expect("cleaned staging provenance");
    assert_eq!(staging.state, "cleaned");
    assert_eq!(staging.cleaned_vm_version, Some(version(2)));
    assert!(staging.activated_vm_version.is_none());
    let observed = h.authority.observe_vm_core_state(vm_id).await.unwrap();
    assert_eq!(
        observed.status,
        cellhv_core_store::VmCoreStateStatus::CleanStagingTombstone
    );
    assert_eq!(observed.resource_version, Some(version(2)));
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-staged-clean"));
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_acceptance_rejects_source_live_and_invalid_definitions() {
    let h = MigrationHarness::new().await;

    // Source role may never carry the destination definition field.
    let source_vm = h.create_running_source("vm-staged-source").await;
    let mut source = migrate_submission(
        "m-staged-source-field",
        &source_vm,
        MigrationRole::Source,
        2,
        RECEIVER_URL,
    );
    if let MutationCommand::MigrateVm {
        destination_vm_definition,
        ..
    } = &mut source.command
    {
        *destination_vm_definition = Some(migration_definition("vm-staged-source"));
    }
    let source_op = source.operation_id.clone();
    let source_error = h.authority.submit(source).await.unwrap_err();
    assert!(
        matches!(
            source_error,
            AuthorityActorError::Service(OperationServiceError::Invalid(_))
        ),
        "{source_error:?}"
    );
    assert!(h.authority.operation(source_op).await.is_err());
    assert!(h
        .authority
        .migration_record(
            MigrationId::new("m-staged-source-field").unwrap(),
            MigrationRole::Source,
        )
        .await
        .unwrap()
        .is_none());

    // A live destination VM is a conflict for definition staging.
    let live_vm = h.create_destination_vm("vm-staged-live").await;
    let live_submission = migrate_submission_with_definition(
        "m-staged-live",
        &live_vm,
        migration_definition("vm-staged-live"),
        1,
        RECEIVER_URL,
    );
    let error = h.authority.submit(live_submission).await.unwrap_err();
    match error {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_DEST_CONFLICT");
        }
        other => panic!("expected Refused MIGRATION_DEST_CONFLICT, got {other:?}"),
    }
    assert!(h
        .authority
        .migration_destination_staging(MigrationId::new("m-staged-live").unwrap(), live_vm,)
        .await
        .unwrap()
        .is_none());

    // Absent destination requires expected_vm_version=1.
    let absent_vm = VmId::new("vm-staged-absent-wrong-version").unwrap();
    let wrong_version = migrate_submission_with_definition(
        "m-staged-wrong-version",
        &absent_vm,
        migration_definition("vm-staged-absent-wrong-version"),
        2,
        RECEIVER_URL,
    );
    let error = h.authority.submit(wrong_version).await.unwrap_err();
    match error {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_DEST_CONFLICT");
        }
        other => panic!("expected Refused MIGRATION_DEST_CONFLICT, got {other:?}"),
    }

    // Shared-validator refusals map to typed precondition codes at acceptance.
    let mut local = migration_definition("vm-staged-local");
    local.storage[0].backend_class = Some("local".to_owned());
    let local_submission = migrate_submission_with_definition(
        "m-staged-local",
        &VmId::new("vm-staged-local").unwrap(),
        local,
        1,
        RECEIVER_URL,
    );
    let error = h.authority.submit(local_submission).await.unwrap_err();
    match error {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_UNSUPPORTED_LOCAL_STORAGE");
        }
        other => panic!("expected Refused MIGRATION_UNSUPPORTED_LOCAL_STORAGE, got {other:?}"),
    }

    // Destination definition vm id mismatch is a typed precondition refusal.
    let mismatch = migrate_submission_with_definition(
        "m-staged-id-mismatch",
        &VmId::new("vm-staged-mismatch-request").unwrap(),
        migration_definition("vm-staged-mismatch-definition"),
        1,
        RECEIVER_URL,
    );
    let error = h.authority.submit(mismatch).await.unwrap_err();
    match error {
        AuthorityActorError::Service(OperationServiceError::Refused { code, .. }) => {
            assert_eq!(code, "MIGRATION_PRECONDITION_FAILED");
        }
        other => panic!("expected Refused MIGRATION_PRECONDITION_FAILED, got {other:?}"),
    }
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_forward_completion_verifies_and_promotes_exact_staging() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-forward").unwrap();
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-forward",
            &vm_id,
            migration_definition("vm-staged-forward"),
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-staged-forward").unwrap();
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receiver_ready(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_started(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_completed(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_activation_observed(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.adapter.seed_vm("vm-staged-forward", "Created");
    h.controller
        .set_standby_hint("vol-0", MockStandbyHintState::Prepared);

    // Durable proofs without running activation must park NeedsAttention and
    // must not promote or clean up the staged definition.
    let restarted = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        restarted
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = h
        .record("m-staged-forward", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    let staging = h
        .authority
        .migration_destination_staging(migration_id.clone(), vm_id.clone())
        .await
        .unwrap()
        .expect("staging provenance");
    assert_eq!(staging.state, "staged");
    assert!(staging.activated_vm_version.is_none());
    assert!(staging.cleaned_vm_version.is_none());
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "failed staged forward completion must not clean up: {calls:?}"
    );
    assert!(h.migration_calls().is_empty());

    // Once activation is observable, replay verifies the exact staged
    // definition, resolves NeedsAttention forward, promotes only the staged
    // provenance row, and never repeats receive or cleanup.
    h.controller.activate_migration();
    h.adapter.seed_vm("vm-staged-forward", "Running");
    let completed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        completed.execute(destination_entry.clone()).await.unwrap(),
        None
    );
    let record = h
        .record("m-staged-forward", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.activated_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    assert_eq!(record.resolution_completed, Some(true));
    let staging = h
        .authority
        .migration_destination_staging(migration_id, vm_id.clone())
        .await
        .unwrap()
        .expect("promoted staging provenance");
    assert_eq!(staging.state, "activated");
    assert_eq!(staging.activated_vm_version, Some(version(2)));
    assert!(staging.activated_at.is_some());
    assert!(staging.cleaned_vm_version.is_none());
    assert!(h.migration_calls().is_empty());
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "staged forward completion must not clean up: {calls:?}"
    );
    let observed = h.authority.observe_vm_core_state(vm_id).await.unwrap();
    assert_eq!(observed.status, cellhv_core_store::VmCoreStateStatus::Found);
    assert_eq!(observed.resource_version, Some(version(2)));
    assert_eq!(
        observed.requested_power_state,
        Some(RequestedPowerState::Running)
    );
    assert_eq!(
        observed.observed_power_state,
        Some(ObservedPowerState::Running)
    );
    h.finish().await;
}

#[tokio::test]
async fn migration_source_preserves_balloon_and_refuses_persisted_mismatch() {
    let h = MigrationHarness::new().await;
    let mut definition = migration_definition("vm-src-balloon");
    definition.balloon = Some(chv_common::balloon::BalloonConfig {
        enabled: true,
        size_bytes: 256,
        deflate_on_oom: false,
        free_page_reporting: true,
    });
    let vm = h.create_running_source_with(definition.clone()).await;
    *h.adapter.migration_outcome_unknown.lock().unwrap() = true;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-balloon",
            &vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    let live = h.authority.vm(vm.clone()).await.unwrap();
    assert_eq!(
        live.balloon, definition.balloon,
        "balloon must survive source send"
    );
    assert_eq!(h.migration_calls().len(), 1);
    h.finish().await;

    // A persisted vm-config balloon that disagrees with the definition must
    // refuse migration before any intent or send.
    let h = MigrationHarness::new().await;
    let mut mismatched = migration_definition("vm-src-balloon-mismatch");
    mismatched.balloon = Some(chv_common::balloon::BalloonConfig::default());
    let vm_mismatch = h.create_running_source_with(mismatched).await;
    let vm_dir = h.vm_dir(vm_mismatch.as_str());
    let path = vm_dir.join("vm-config.json");
    let mut payload: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    payload["balloon"]["size"] = serde_json::json!(512);
    std::fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
    let record = assert_source_refused(
        &h,
        "m-src-balloon-mismatch",
        &vm_mismatch,
        RuntimeFailure::MigrationPreconditionFailed,
        "MIGRATION_PRECONDITION_FAILED",
    )
    .await;
    assert!(record.intent_recorded_at.is_none());
    h.finish().await;
}

#[tokio::test]
async fn staged_destination_carries_balloon_into_standby_config() {
    let h = MigrationHarness::new().await;
    let vm_id = VmId::new("vm-staged-balloon").unwrap();
    let mut definition = migration_definition("vm-staged-balloon");
    definition.balloon = Some(chv_common::balloon::BalloonConfig {
        enabled: true,
        size_bytes: 128,
        deflate_on_oom: true,
        free_page_reporting: false,
    });
    let destination_entry = h
        .submit_and_claim(migrate_submission_with_definition(
            "m-staged-balloon",
            &vm_id,
            definition.clone(),
            1,
            RECEIVER_URL,
        ))
        .await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller.activate_migration();
    assert_eq!(h.runtime.execute(destination_entry).await.unwrap(), None);
    {
        let vms = h.adapter.vms.lock().unwrap();
        let config = vms
            .get(vm_id.as_str())
            .expect("staged destination VmConfig");
        assert_eq!(config.balloon, definition.balloon);
    }
    let record = h
        .record("m-staged-balloon", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    h.finish().await;
}

fn tls_precondition(code: &str, detail: &str) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: detail.to_string(),
    }
}

fn tls_dispatch_failure(code: &str) -> Option<(RuntimeFailure, &'static str)> {
    match code {
        chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED => Some((
            RuntimeFailure::MigrationTlsUnsupported,
            chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED,
        )),
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_MISSING => Some((
            RuntimeFailure::MigrationTlsMaterialMissing,
            chv_common::migration_tls::MIGRATION_TLS_MATERIAL_MISSING,
        )),
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_INVALID => Some((
            RuntimeFailure::MigrationTlsMaterialInvalid,
            chv_common::migration_tls::MIGRATION_TLS_MATERIAL_INVALID,
        )),
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED => Some((
            RuntimeFailure::MigrationTlsMaterialExpired,
            chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED,
        )),
        chv_common::migration_tls::MIGRATION_TLS_TRUST_MISMATCH => Some((
            RuntimeFailure::MigrationTlsTrustMismatch,
            chv_common::migration_tls::MIGRATION_TLS_TRUST_MISMATCH,
        )),
        _ => None,
    }
}

/// ADR-056 §5/§11 item 3: every typed dispatch-side TLS refusal on the source
/// is terminal, mapped to its typed Core failure, and leaves no migration
/// intent, send call, fence, source mutation, or stale TLS snapshot.
#[tokio::test]
async fn source_dispatch_tls_refusal_matrix_is_typed_and_effect_free() {
    for code in [
        chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED,
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_MISSING,
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_INVALID,
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED,
        chv_common::migration_tls::MIGRATION_TLS_TRUST_MISMATCH,
    ] {
        let h = MigrationHarness::new().await;
        let slug = code.to_ascii_lowercase().replace('_', "-");
        let vm_id = h.create_running_source(&format!("vm-src-{slug}")).await;
        h.materializer
            .fail_next(tls_precondition(code, "dispatch material refusal"));
        let migration_id = format!("m-src-{slug}");
        let source_entry = h
            .submit_and_claim(migrate_submission(
                &migration_id,
                &vm_id,
                MigrationRole::Source,
                2,
                RECEIVER_URL,
            ))
            .await;
        let (expected_failure, expected_code) =
            tls_dispatch_failure(code).expect("known TLS refusal code");
        assert_eq!(
            h.runtime.execute(source_entry).await.unwrap_err(),
            expected_failure,
            "{code}"
        );
        let record = h.record(&migration_id, MigrationRole::Source).await;
        assert_eq!(record.local_phase, MigrationPhase::Refused, "{code}");
        assert_eq!(
            record.refusal_code.as_deref(),
            Some(expected_code),
            "{code}"
        );
        assert!(record.intent_recorded_at.is_none(), "{code}");
        assert!(record.intent_cleared_at.is_none(), "{code}");
        assert!(record.send_invoked_at.is_none(), "{code}");
        assert!(!record.active, "{code}");
        assert!(record.terminal_at.is_some(), "{code}");
        assert!(h.migration_calls().is_empty(), "{code}");
        assert!(h.adapter.start_calls.lock().unwrap().is_empty(), "{code}");
        assert!(h.adapter.resume_calls.lock().unwrap().is_empty(), "{code}");
        assert!(h
            .authority
            .migration_start_fence(vm_id.clone())
            .await
            .unwrap()
            .is_none());
        assert!(
            !h.tls_snapshot_dir(vm_id.as_str(), &migration_id, "source")
                .exists(),
            "{code}: failed materialization must not leave a final snapshot"
        );
        assert!(h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()));
        assert_eq!(
            h.adapter
                .vm_states
                .lock()
                .unwrap()
                .get(vm_id.as_str())
                .map(String::as_str),
            Some("Running"),
            "{code}: source VM must remain untouched/running"
        );
        assert_eq!(
            h.authority
                .vm(vm_id.clone())
                .await
                .unwrap()
                .observed_power_state,
            ObservedPowerState::Running,
            "{code}"
        );
        let calls = h.materializer.calls();
        assert_eq!(calls.len(), 1, "{code}");
        assert_eq!(calls[0].0, vm_id.as_str(), "{code}");
        assert_eq!(calls[0].1, migration_id, "{code}");
        assert_eq!(calls[0].2, "source", "{code}");
        assert_eq!(calls[0].3, "a".repeat(64), "{code}");

        // The terminal refusal clears any start fence: an explicit StartVm is
        // admitted through the authority (and reaches only the mock adapter).
        let start_entry = entry(
            OperationKind::StartVm,
            vm_id.as_str(),
            &format!("op-start-after-{slug}"),
            MutationCommand::StartVm {
                vm_id: vm_id.clone(),
            },
        );
        assert_eq!(h.runtime.execute(start_entry).await.unwrap(), None);
        assert_eq!(
            h.adapter.start_calls.lock().unwrap().as_slice(),
            [vm_id.as_str().to_string()]
        );
        h.finish().await;
    }
}

/// ADR-056 §5/§11 item 3: every typed dispatch-side TLS refusal on the
/// destination happens before standby preparation, receiver start, storage,
/// or VM mutation, and preserves the existing VM definition untouched.
#[tokio::test]
async fn destination_dispatch_tls_refusal_matrix_is_typed_and_effect_free() {
    for code in [
        chv_common::migration_tls::MIGRATION_TLS_UNSUPPORTED,
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_MISSING,
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_INVALID,
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED,
        chv_common::migration_tls::MIGRATION_TLS_TRUST_MISMATCH,
    ] {
        let h = MigrationHarness::new().await;
        let slug = code.to_ascii_lowercase().replace('_', "-");
        let vm_id = h.create_destination_vm(&format!("vm-dst-{slug}")).await;
        h.materializer
            .fail_next(tls_precondition(code, "dispatch material refusal"));
        let migration_id = format!("m-dst-{slug}");
        let entry = h
            .submit_and_claim(migrate_submission(
                &migration_id,
                &vm_id,
                MigrationRole::Destination,
                1,
                RECEIVER_URL,
            ))
            .await;
        let (expected_failure, expected_code) =
            tls_dispatch_failure(code).expect("known TLS refusal code");
        assert_eq!(
            h.runtime.execute(entry).await.unwrap_err(),
            expected_failure,
            "{code}"
        );
        let record = h.record(&migration_id, MigrationRole::Destination).await;
        assert_eq!(record.local_phase, MigrationPhase::Refused, "{code}");
        assert_eq!(
            record.refusal_code.as_deref(),
            Some(expected_code),
            "{code}"
        );
        assert!(record.receiver_ready_at.is_none(), "{code}");
        assert!(record.receive_started_at.is_none(), "{code}");
        assert!(!record.active, "{code}");
        assert!(record.terminal_at.is_some(), "{code}");
        assert!(
            h.controller.standby_open_calls.lock().unwrap().is_empty(),
            "{code}"
        );
        assert!(
            h.controller.calls.lock().unwrap().is_empty(),
            "{code}: destination TLS preflight refusal must not mutate host resources"
        );
        assert!(h.migration_calls().is_empty(), "{code}");
        assert!(h.adapter.start_calls.lock().unwrap().is_empty(), "{code}");
        assert!(h.adapter.resume_calls.lock().unwrap().is_empty(), "{code}");
        assert!(
            !h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()),
            "{code}"
        );
        assert!(
            !h.tls_snapshot_dir(vm_id.as_str(), &migration_id, "destination")
                .exists(),
            "{code}: failed materialization must not leave a final snapshot"
        );
        let definition = h.authority.vm(vm_id.clone()).await.unwrap();
        let mut expected_definition = migration_definition(vm_id.as_str());
        expected_definition.observed_power_state = ObservedPowerState::Stopped;
        assert_eq!(definition, expected_definition, "{code}");
        let calls = h.materializer.calls();
        assert_eq!(calls.len(), 1, "{code}");
        assert_eq!(calls[0].2, "destination", "{code}");
        h.finish().await;
    }
}

/// ADR-056 §3/§5: a runtime without a configured materializer fails `tcp:`
/// migration closed as `MIGRATION_TLS_UNSUPPORTED` on both roles before any
/// intent/side effect.
#[tokio::test]
async fn migration_without_tls_materializer_fails_closed_on_both_roles() {
    let h = MigrationHarness::new().await;
    let runtime = Arc::new(CloudHypervisorCoreRuntime::new(
        h.adapter.clone(),
        h.controller.clone(),
        h.runtime_dir.clone(),
    ));
    runtime.bind_migration_authority(h.authority.clone()).await;

    let source_vm = h.create_running_source("vm-src-no-materializer").await;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-no-materializer",
            &source_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsUnsupported
    );
    let source_record = h
        .record("m-src-no-materializer", MigrationRole::Source)
        .await;
    assert_eq!(source_record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        source_record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_UNSUPPORTED")
    );
    assert!(source_record.intent_recorded_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-src-no-materializer"));

    let dest_vm = h.create_destination_vm("vm-dst-no-materializer").await;
    let dest_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-no-materializer",
            &dest_vm,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        runtime.execute(dest_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsUnsupported
    );
    let dest_record = h
        .record("m-dst-no-materializer", MigrationRole::Destination)
        .await;
    assert_eq!(dest_record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        dest_record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_UNSUPPORTED")
    );
    assert!(!h
        .adapter
        .vms
        .lock()
        .unwrap()
        .contains_key("vm-dst-no-materializer"));
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    h.finish().await;
}

/// ADR-056 §5/§11 item 4: material removed or changed after the CP's
/// read-only inventory is rechecked at agent dispatch. The source refuses
/// before `migration_intent`/send and stays resumable/running.
#[tokio::test]
async fn source_dispatch_recheck_refuses_removed_or_changed_material_before_intent() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-recheck").await;
    // CP admission/journaling already happened (claimed operation); the agent
    // then observes that the local material was removed before dispatch.
    h.materializer.fail_next(tls_precondition(
        "MIGRATION_TLS_MATERIAL_MISSING",
        "identity generation removed after CP inventory observation",
    ));
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-src-recheck",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsMaterialMissing
    );
    let record = h.record("m-src-recheck", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_MATERIAL_MISSING")
    );
    assert!(record.intent_recorded_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());
    assert!(h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()));
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id.as_str())
            .map(String::as_str),
        Some("Running")
    );
    h.finish().await;
}

/// ADR-056 §5/§11 item 4: changed dispatch material on the destination is
/// rechecked before standby marker/create, storage open, receiver readiness,
/// or any VM mutation, and stays typed/effect-free.
#[tokio::test]
async fn destination_dispatch_recheck_refuses_changed_material_before_standby() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-recheck").await;
    h.materializer.fail_next(tls_precondition(
        "MIGRATION_TLS_TRUST_MISMATCH",
        "local migration CA changed after CP inventory observation",
    ));
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-recheck",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsTrustMismatch
    );
    let record = h.record("m-dst-recheck", MigrationRole::Destination).await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_TRUST_MISMATCH")
    );
    assert!(record.receiver_ready_at.is_none());
    assert!(record.receive_started_at.is_none());
    assert!(h.controller.standby_open_calls.lock().unwrap().is_empty());
    assert!(h.controller.calls.lock().unwrap().is_empty());
    assert!(h.migration_calls().is_empty());
    assert!(!h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()));
    h.finish().await;
}

/// ADR-056 §4/§11 item 5: a multi-connection migration pins one materialized
/// snapshot; creating a newer-generation snapshot for another migration does
/// not mutate it, and the in-flight transfer completes with the exact pinned
/// `tls_dir` before only that snapshot is cleaned.
#[tokio::test]
async fn source_inflight_multi_connection_snapshot_is_isolated_from_new_generation() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-rotate").await;
    let mut submission = migrate_submission(
        "m-src-rotate",
        &vm_id,
        MigrationRole::Source,
        2,
        RECEIVER_URL,
    );
    let MutationCommand::MigrateVm { connections, .. } = &mut submission.command else {
        panic!("expected MigrateVm");
    };
    *connections = Some(4);
    let entry = h.submit_and_claim(submission).await;
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("multi-connection send should start and park");

    let pinned = h.tls_snapshot_dir(vm_id.as_str(), "m-src-rotate", "source");
    assert!(pinned.is_dir());
    std::fs::write(pinned.join("pinned-generation.marker"), "old-generation").unwrap();

    // A new preflight/materialization uses a fresh snapshot; it must neither
    // rewrite nor remove the pinned in-flight snapshot.
    use chv_agent_runtime_ch::migration_tls::MigrationTlsMaterializer as _;
    let newer = h
        .materializer
        .materialize(
            vm_id.as_str(),
            "m-src-rotate-new",
            "source",
            &"b".repeat(64),
        )
        .await
        .unwrap();
    std::fs::write(newer.join("pinned-generation.marker"), "new-generation").unwrap();
    assert_eq!(
        std::fs::read_to_string(pinned.join("pinned-generation.marker")).unwrap(),
        "old-generation"
    );
    assert_eq!(
        std::fs::read_to_string(newer.join("pinned-generation.marker")).unwrap(),
        "new-generation"
    );

    let tls_dirs = h.adapter.migration_tls_dirs.lock().unwrap().clone();
    assert_eq!(
        tls_dirs,
        vec![format!("send:{}:{}", vm_id.as_str(), pinned.display())],
        "the in-flight send must receive the pinned non-plaintext tls_dir"
    );
    assert_eq!(
        h.adapter.migration_send_options.lock().unwrap()[0].connections,
        4
    );

    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("multi-connection send must finish")
        .unwrap();
    assert_eq!(result, Ok(None));
    let record = h.record("m-src-rotate", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(
        !pinned.exists(),
        "clean source completion removes only its pinned snapshot"
    );
    assert!(newer.is_dir(), "newer migration snapshot must survive");
    h.finish().await;
}

/// ADR-056 §6/§11 item 6: a typed source handshake failure with observed
/// source-running proof durably rolls back the source intent, leaves the
/// source Running/startable, retains the snapshot for inspection, and never
/// resends or resumes automatically.
#[tokio::test]
async fn source_tls_handshake_failure_rolls_back_durably_and_stays_resumable() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-tls-handshake").await;
    *h.adapter.migration_source_handshake_failure.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-tls-handshake",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationTlsHandshakeFailed
    );
    let record = h.record("m-src-tls-handshake", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::RolledBack);
    assert_eq!(
        record.intent_clear_reason.as_deref(),
        Some("tls_handshake_failed")
    );
    assert!(record.intent_cleared_at.is_some());
    assert!(record.send_invoked_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());
    assert!(
        h.tls_snapshot_dir(vm_id.as_str(), "m-src-tls-handshake", "source")
            .is_dir(),
        "typed handshake failure is non-success and must retain the source snapshot"
    );
    assert!(h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()));
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id.as_str())
            .map(String::as_str),
        Some("Running")
    );
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Running
    );

    // Replaying the terminal typed proof neither resends nor auto-resumes.
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsHandshakeFailed
    );
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());

    // The durable proof clears the start fence: only an explicit operator
    // StartVm reaches the adapter (and no automatic resume happened).
    let start_entry = entry(
        OperationKind::StartVm,
        vm_id.as_str(),
        "op-start-after-tls-handshake",
        MutationCommand::StartVm {
            vm_id: vm_id.clone(),
        },
    );
    assert_eq!(h.runtime.execute(start_entry).await.unwrap(), None);
    assert_eq!(
        h.adapter.start_calls.lock().unwrap().as_slice(),
        [vm_id.as_str().to_string()]
    );
    h.finish().await;
}

/// ADR-056 §6: failure to persist the typed source handshake proof keeps the
/// source fence closed, returns non-terminal `Ambiguous`, and never resends or
/// auto-resumes while no durable rollback proof exists.
#[tokio::test]
async fn source_tls_handshake_persistence_failure_keeps_fence_and_is_replay_safe() {
    let h = MigrationHarness::new().await;
    let vm_id = h
        .create_running_source("vm-src-tls-handshake-auth-fail")
        .await;
    *h.adapter.migration_source_handshake_failure.lock().unwrap() = true;
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-tls-handshake-auth-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start and park");
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("handshake persistence failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    let record = h
        .record("m-src-tls-handshake-auth-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(record.intent_recorded_at.is_some());
    assert!(record.intent_cleared_at.is_none());
    assert!(record.intent_clear_reason.is_none());
    assert!(record.send_invoked_at.is_some());
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    let fence = h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .expect("failed handshake proof must keep the source fence closed");
    assert_eq!(
        fence.restart_class,
        MigrationRestartClass::SendInvokedAmbiguous
    );
    let operation = h.authority.operation(op_id).await.unwrap();
    assert_eq!(operation.operation.status, OperationStatus::Failed);

    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

/// ADR-056 §5/§6: a destination CH config-validation TLS failure before
/// receiver readiness must surface the typed material-invalid refusal promptly
/// (not wait out the receiver-ready timeout), clean standby and only let the
/// returned receive worker clean the destination snapshot, and never record
/// receiver-ready/receive-start markers or the source-proof handshake code.
#[tokio::test]
async fn destination_tls_config_validation_failure_refuses_typed_before_receiver_ready() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-tls-config-invalid").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    *h.adapter
        .migration_destination_tls_material_invalid
        .lock()
        .unwrap() = true;
    // Model the real adapter waiting on a listener that never binds because
    // config validation failed; the runtime must observe the worker's typed
    // failure instead of parking until receiver-ready timeout/cancel.
    h.adapter.park_next_migration_receive_ready();
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-tls-config-invalid",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        h.runtime.execute(destination_entry.clone()),
    )
    .await
    .expect("typed pre-readiness TLS refusal must not wait for receiver-ready timeout");
    assert_eq!(
        result.unwrap_err(),
        RuntimeFailure::MigrationTlsMaterialInvalid
    );

    let record = h
        .record("m-dst-tls-config-invalid", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_MATERIAL_INVALID")
    );
    assert_ne!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_HANDSHAKE_FAILED"),
        "destination must never record the source-proof handshake code"
    );
    assert!(record.receiver_ready_at.is_none());
    assert!(record.receive_started_at.is_none());
    assert!(record.receive_completed_at.is_none());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());
    assert!(
        !h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()),
        "pre-readiness refusal must unwind the standby VMM"
    );
    let destination_tls =
        h.tls_snapshot_dir(vm_id.as_str(), "m-dst-tls-config-invalid", "destination");
    h.wait_for_tls_snapshot_removed(&destination_tls).await;
    assert!(h.materializer.cleanup_count() >= 1);
    let receive_calls = h
        .migration_calls()
        .iter()
        .filter(|line| line.starts_with("receive:"))
        .count();
    assert_eq!(receive_calls, 1);

    // Replaying a terminal typed refusal performs no second receive or
    // materialization and reproduces the same code.
    let calls_before_replay = h.migration_calls().len();
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsMaterialInvalid
    );
    assert_eq!(h.migration_calls().len(), calls_before_replay);
    let record = h
        .record("m-dst-tls-config-invalid", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_MATERIAL_INVALID")
    );
    h.finish().await;
}

/// ADR-056 §6/§11 item 6: a destination-classified TLS handshake failure
/// cleans only the destination snapshot after the in-flight worker returns,
/// keeps the record parked in NeedsAttention/CutoverUnknown, preserves the
/// standby/tickets, and never maps to the source-proof failure code.
#[tokio::test]
async fn destination_tls_handshake_failure_cleans_snapshot_after_worker_but_parks_record() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-tls-handshake").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    *h.adapter
        .migration_destination_handshake_failure
        .lock()
        .unwrap() = true;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-tls-handshake",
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
    let record = h
        .record("m-dst-tls-handshake", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert_ne!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_TLS_HANDSHAKE_FAILED"),
        "destination handshake failure must never record the source-proof code"
    );
    assert!(record.receive_started_at.is_some());
    assert!(record.receive_completed_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(
        h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()),
        "standby VM must be retained for inspection"
    );
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "destination handshake failure must not release standby tickets: {calls:?}"
    );
    assert_eq!(h.controller.standby_open_calls.lock().unwrap().len(), 1);
    assert_eq!(
        h.controller.standby_hints.lock().unwrap().get("vol-0"),
        Some(&MockStandbyHintState::Prepared)
    );
    let tls_dirs = h.adapter.migration_tls_dirs.lock().unwrap().clone();
    assert_eq!(
        tls_dirs.last().map(String::as_str),
        Some(
            format!(
                "receive:{}:{}",
                vm_id.as_str(),
                h.tls_snapshot_dir(vm_id.as_str(), "m-dst-tls-handshake", "destination")
                    .display()
            )
            .as_str()
        ),
        "destination receive must receive a non-plaintext tls_dir"
    );
    assert!(
        !h.tls_snapshot_dir(vm_id.as_str(), "m-dst-tls-handshake", "destination")
            .exists(),
        "classified destination handshake failure cleans the snapshot only after the receive worker returns"
    );
    assert!(h.materializer.cleanup_count() >= 1);
    assert_eq!(h.migration_calls().len(), 2);
    let migration_calls_before_replay = h.migration_calls().len();
    // Replay preserves NeedsAttention/CutoverUnknown and issues no second
    // receive or cleanup of standby resources.
    assert_eq!(
        h.runtime.execute(destination_entry).await.unwrap_err(),
        RuntimeFailure::MigrationCutoverUnknown
    );
    assert_eq!(h.migration_calls().len(), migration_calls_before_replay);
    assert!(h.adapter.vms.lock().unwrap().contains_key(vm_id.as_str()));
    let record = h
        .record("m-dst-tls-handshake", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    h.finish().await;
}

/// ADR-056 §5/§11 item 5: material that passed the control-plane preflight
/// can expire before agent dispatch. Dispatch refuses with the typed expired
/// code before intent/send/standby, never auto-resumes or retries, replays
/// the stored terminal refusal without another materialization, and leaves
/// the source Running/startable.
#[tokio::test]
async fn expired_material_after_preflight_refuses_without_resume_or_retry() {
    let h = MigrationHarness::new().await;
    let vm_id = h
        .create_running_source("vm-src-expired-after-preflight")
        .await;
    // The CP already admitted and claimed the operation after its inventory
    // preflight; the agent's generation material is expired by dispatch time.
    h.materializer.fail_next(tls_precondition(
        chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED,
        "migration identity expired after control-plane preflight passed",
    ));
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-expired-after-preflight",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(source_entry.clone()).await.unwrap_err(),
        RuntimeFailure::MigrationTlsMaterialExpired
    );
    let record = h
        .record("m-src-expired-after-preflight", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Refused);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some(chv_common::migration_tls::MIGRATION_TLS_MATERIAL_EXPIRED)
    );
    assert!(record.intent_recorded_at.is_none());
    assert!(record.intent_cleared_at.is_none());
    assert!(record.send_invoked_at.is_none());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h
        .authority
        .migration_start_fence(vm_id.clone())
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        h.adapter
            .vm_states
            .lock()
            .unwrap()
            .get(vm_id.as_str())
            .map(String::as_str),
        Some("Running")
    );
    assert_eq!(
        h.authority
            .vm(vm_id.clone())
            .await
            .unwrap()
            .observed_power_state,
        ObservedPowerState::Running
    );
    assert!(!h
        .tls_snapshot_dir(vm_id.as_str(), "m-src-expired-after-preflight", "source")
        .exists());
    assert_eq!(h.materializer.calls().len(), 1);

    // Replaying the terminal refusal returns the same typed code and issues no
    // new materialization, send, or automatic resume.
    assert_eq!(
        h.runtime.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTlsMaterialExpired
    );
    assert_eq!(h.materializer.calls().len(), 1);
    assert!(h.migration_calls().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_witness_confirmation_runs_only_after_promotion_and_retries() {
    let h = MigrationHarness::new().await;
    h.controller.activate_migration();
    let vm_id = h.create_destination_vm("vm-dst-confirm-retry").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller
        .fail_next_standby_confirm_with(ChvError::Internal {
            reason: "transient witness write failure".to_owned(),
        });

    let runtime = fresh_bound_runtime(&h, Duration::from_secs(5)).await;
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-confirm-retry",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = entry.operation.id.to_string();
    let result = tokio::time::timeout(Duration::from_secs(5), runtime.execute(entry))
        .await
        .expect("confirmation retry should converge within the bounded deadline")
        .unwrap();
    assert_eq!(result, None);

    let record = h
        .record("m-dst-confirm-retry", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_some());
    assert!(!record.active);
    assert!(record.terminal_at.is_some());

    let calls = h.controller_calls();
    let last_promote = calls
        .iter()
        .rposition(|line| line == "promote_standby:vol-0")
        .expect("promotion happened");
    let first_confirm = calls
        .iter()
        .position(|line| line == "confirm_standby:vol-0")
        .expect("witness confirmation happened");
    assert!(
        last_promote < first_confirm,
        "witness confirmation must run only after promotion returned Promoted: {calls:?}"
    );
    assert_eq!(
        *h.controller.standby_confirm_attempts.lock().unwrap(),
        2,
        "the injected failure must trigger a retry through the helper"
    );
    let confirms = h.controller.standby_confirm_calls.lock().unwrap().clone();
    assert_eq!(
        confirms,
        vec![
            ("vol-0".to_owned(), Some(op_id.clone())),
            ("vol-0".to_owned(), Some(op_id.clone())),
        ],
        "every confirmation attempt carries the exact destination operation id"
    );
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "confirmation retries must not close/release the standby handle: {calls:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn destination_witness_confirmation_failure_blocks_activation_and_never_rolls_back() {
    let h = MigrationHarness::new().await;
    h.controller.activate_migration();
    let vm_id = h.create_destination_vm("vm-dst-confirm-fail").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller
        .fail_next_standby_confirm_with(ChvError::Internal {
            reason: "witness write refused".to_owned(),
        });
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-confirm-fail",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = entry.operation.id.to_string();
    assert_eq!(
        h.runtime.execute(entry).await.unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );

    let record = h
        .record("m-dst-confirm-fail", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    assert!(record.receive_completed_at.is_some());
    assert!(record.activation_observed_at.is_none());
    assert!(record.activated_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert!(!h
        .controller
        .standby_promote_calls
        .lock()
        .unwrap()
        .is_empty());
    assert_eq!(*h.controller.standby_confirm_attempts.lock().unwrap(), 1);
    assert_eq!(
        h.controller
            .standby_confirm_calls
            .lock()
            .unwrap()
            .as_slice(),
        [("vol-0".to_owned(), Some(op_id))]
    );
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "failed witness confirmation must not roll back the promoted destination: {calls:?}"
    );
    assert!(
        h.controller
            .standby_hints
            .lock()
            .unwrap()
            .get("vol-0")
            .is_some_and(|state| *state == MockStandbyHintState::Active),
        "the promoted CP grant remains active after confirmation failure"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn destination_confirmation_failure_parks_needs_attention_and_consumes_pending_cancellation()
{
    let h = MigrationHarness::new().await;
    h.controller.activate_migration();
    let vm_id = h.create_destination_vm("vm-dst-confirm-cancel").await;
    *h.adapter.create_vm_state.lock().unwrap() = Some("Created".to_owned());
    h.controller
        .fail_next_standby_confirm_with(ChvError::Internal {
            reason: "witness unavailable at deadline".to_owned(),
        });
    h.controller.pause_step_once("confirm_standby:1");
    let entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-confirm-cancel",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let runtime = h.runtime.clone();
    let execution = tokio::spawn(async move { runtime.execute(entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.controller.pause_step_reached.notified(),
    )
    .await
    .expect("execution should pause at the witness confirmation step");
    h.authority
        .submit(cancel_submission(
            "m-dst-confirm-cancel",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-dst-confirm-cancel", MigrationRole::Destination);
    h.controller.pause_step_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("confirmation failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationActivationFailed));

    let record = h
        .record("m-dst-confirm-cancel", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    assert!(record.receive_completed_at.is_some());
    assert!(record.activation_observed_at.is_none());
    assert!(record.activated_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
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
    assert!(marker.consumed_at.is_some());
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "post-send cancellation at confirmation failure must not roll back: {calls:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn destination_forward_completion_requires_witness_confirmation_and_retries_after_failure() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_destination_vm("vm-dst-forward-confirm").await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-forward-confirm",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-dst-forward-confirm").unwrap();
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receiver_ready(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_started(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_completed(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_activation_observed(migration_id, op_id.clone(), None)
        .await
        .unwrap();
    h.adapter.seed_vm("vm-dst-forward-confirm", "Running");
    // The CP row is already promoted (Active); forward completion must still
    // perform the promoted witness-confirmation step before claiming success.
    h.controller
        .set_standby_hint("vol-0", MockStandbyHintState::Active);
    h.controller
        .fail_next_standby_confirm_with(ChvError::Internal {
            reason: "forward witness confirmation unavailable".to_owned(),
        });

    let restarted = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        restarted
            .execute(destination_entry.clone())
            .await
            .unwrap_err(),
        RuntimeFailure::MigrationActivationFailed
    );
    let record = h
        .record("m-dst-forward-confirm", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_ACTIVATION_FAILED")
    );
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
    assert_eq!(*h.controller.standby_confirm_attempts.lock().unwrap(), 1);
    assert!(h.migration_calls().is_empty());
    let calls = h.controller_calls();
    let last_promote = calls
        .iter()
        .rposition(|line| line == "promote_standby:vol-0")
        .expect("forward completion promotes/verifies first");
    let first_confirm = calls
        .iter()
        .position(|line| line == "confirm_standby:vol-0")
        .expect("forward completion confirms witness");
    assert!(last_promote < first_confirm, "{calls:?}");
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "failed forward confirmation must not clean up: {calls:?}"
    );

    // Replay with the transient failure consumed completes idempotently.
    let completed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(completed.execute(destination_entry).await.unwrap(), None);
    let record = h
        .record("m-dst-forward-confirm", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Completed);
    assert!(record.activated_at.is_some());
    assert!(record.terminal_at.is_some());
    assert!(!record.active);
    assert_eq!(*h.controller.standby_confirm_attempts.lock().unwrap(), 2);
    assert_eq!(
        h.controller
            .standby_confirm_calls
            .lock()
            .unwrap()
            .as_slice(),
        [
            ("vol-0".to_owned(), Some(op_id.to_string())),
            ("vol-0".to_owned(), Some(op_id.to_string())),
        ]
    );
    h.finish().await;
}

/// #1395 LOW: the forward-completion witness-confirmation loop polls pending
/// post-cutover cancellation before each confirmation attempt, exactly like the
/// normal activation confirmation loop. A cancellation arriving during a
/// retrying confirmation is parked as NeedsAttention/CutoverUnknown and
/// consumed as NeedsAttention, never re-parked as ActivationFailed and never
/// rolled back.
#[tokio::test]
async fn destination_forward_completion_confirmation_retry_parks_cancellation() {
    let h = MigrationHarness::new().await;
    let vm_id = h
        .create_destination_vm("vm-dst-forward-confirm-cancel")
        .await;
    let destination_entry = h
        .submit_and_claim(migrate_submission(
            "m-dst-forward-confirm-cancel",
            &vm_id,
            MigrationRole::Destination,
            1,
            RECEIVER_URL,
        ))
        .await;
    let op_id = destination_entry.operation.id.clone();
    let migration_id = MigrationId::new("m-dst-forward-confirm-cancel").unwrap();
    h.authority
        .record_migration_standby_preparing(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receiver_ready(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_started(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_receive_completed(migration_id.clone(), op_id.clone(), None)
        .await
        .unwrap();
    h.authority
        .record_migration_activation_observed(migration_id, op_id, None)
        .await
        .unwrap();
    h.adapter
        .seed_vm("vm-dst-forward-confirm-cancel", "Running");
    h.controller
        .set_standby_hint("vol-0", MockStandbyHintState::Active);
    h.controller
        .fail_next_standby_confirm_with(ChvError::Internal {
            reason: "transient forward witness confirmation failure".to_owned(),
        });
    h.controller.pause_step_once("confirm_standby:1");

    let runtime = fresh_bound_runtime(&h, Duration::from_secs(5)).await;
    let execution = tokio::spawn(async move { runtime.execute(destination_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.controller.pause_step_reached.notified(),
    )
    .await
    .expect("forward completion should pause at the witness confirmation step");
    h.authority
        .submit(cancel_submission(
            "m-dst-forward-confirm-cancel",
            &vm_id,
            MigrationRole::Destination,
            1,
        ))
        .await
        .unwrap();
    let cancel_op = cancel_operation_id("m-dst-forward-confirm-cancel", MigrationRole::Destination);
    h.controller.pause_step_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("forward completion cancellation should converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::MigrationCutoverUnknown));

    let record = h
        .record("m-dst-forward-confirm-cancel", MigrationRole::Destination)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::NeedsAttention);
    assert_eq!(
        record.refusal_code.as_deref(),
        Some("MIGRATION_CUTOVER_UNKNOWN")
    );
    assert!(record.activation_observed_at.is_some());
    assert!(record.activated_at.is_none());
    assert!(record.active);
    assert!(record.terminal_at.is_none());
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
    assert!(marker.consumed_at.is_some());
    assert_eq!(*h.controller.standby_confirm_attempts.lock().unwrap(), 1);
    assert!(h.migration_calls().is_empty());
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "forward-completion cancellation must not roll back: {calls:?}"
    );
    h.finish().await;
}

#[tokio::test]
async fn source_send_success_retires_source_volumes_and_replay_is_idempotent() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-retire").await;
    h.controller
        .add_volume_session("vol-0", vm_id.as_str(), "h-src");
    h.controller
        .add_volume_session("vol-other", "vm-other", "h-other");
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-retire",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.to_string();
    assert_eq!(h.runtime.execute(source_entry.clone()).await.unwrap(), None);
    assert_eq!(h.migration_calls().len(), 1);
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().as_slice(),
        [(vm_id.as_str().to_owned(), Some(op_id.clone()))],
        "send success retires the source once with the exact operation id"
    );
    {
        let sessions = h.controller.volume_sessions.lock().unwrap();
        assert!(
            !sessions
                .iter()
                .any(|session| session.vm_id == vm_id.as_str()),
            "source-attached stord handles are closed: {sessions:?}"
        );
        assert!(
            sessions.iter().any(
                |session| session.vm_id == "vm-other" && session.attachment_handle == "h-other"
            ),
            "another VM's stord handle is untouched"
        );
    }
    let calls = h.controller_calls();
    let detach_index = calls
        .iter()
        .position(|line| line == "detach:vol-0")
        .expect("source detach");
    let close_index = calls
        .iter()
        .position(|line| line == "close:vol-0")
        .expect("source close");
    assert!(detach_index < close_index, "{calls:?}");
    assert!(
        !calls.iter().any(|line| line.contains("vol-other")),
        "unrelated volumes are never touched: {calls:?}"
    );
    let calls_after_first = calls.clone();
    assert_eq!(
        h.record("m-src-retire", MigrationRole::Source)
            .await
            .local_phase,
        MigrationPhase::Completed
    );

    // Completed replay on a fresh runtime (no in-memory side-effect state)
    // retries retirement idempotently, never sends/resumes/starts again.
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(replayed.execute(source_entry).await.unwrap(), None);
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().as_slice(),
        [
            (vm_id.as_str().to_owned(), Some(op_id.clone())),
            (vm_id.as_str().to_owned(), Some(op_id)),
        ],
        "completed replay attempts retirement again idempotently"
    );
    assert_eq!(
        h.controller_calls(),
        calls_after_first,
        "replay has no remaining source handle to detach/close"
    );
    h.finish().await;
}

#[tokio::test]
async fn source_send_success_retires_before_cutover_proof_persistence_failure() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-retire-cutover-fail").await;
    h.controller
        .add_volume_session("vol-0", vm_id.as_str(), "h-src");
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-retire-cutover-fail",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start and park");
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("cutover proof failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));

    let record = h
        .record("m-src-retire-cutover-fail", MigrationRole::Source)
        .await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.active);
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().as_slice(),
        [(vm_id.as_str().to_owned(), Some(op_id.to_string()))],
        "retirement runs immediately after send success, before cutover-proof persistence"
    );
    assert!(
        h.controller.volume_sessions.lock().unwrap().is_empty(),
        "the source stord handle is retired even when attention persistence fails"
    );
    let calls = h.controller_calls();
    assert!(calls.iter().any(|line| line == "detach:vol-0"));
    assert!(calls.iter().any(|line| line == "close:vol-0"));
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn source_ambiguous_send_invoked_replay_parks_without_retiring_source_state() {
    let h = MigrationHarness::new().await;
    let vm_id = h.create_running_source("vm-src-retire-retry").await;
    h.controller
        .add_volume_session("vol-0", vm_id.as_str(), "h-src");
    h.controller
        .fail_next_source_retire_with(ChvError::Internal {
            reason: "stord temporarily unavailable".to_owned(),
        });
    let source_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-retire-retry",
            &vm_id,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    let op_id = source_entry.operation.id.clone();
    h.adapter.park_next_migration_send();
    let runtime = h.runtime.clone();
    let spawned_entry = source_entry.clone();
    let execution = tokio::spawn(async move { runtime.execute(spawned_entry).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        h.adapter.migration_send_started.notified(),
    )
    .await
    .expect("send should start and park");
    h.fail_operation_terminally(&op_id).await;
    h.adapter.migration_send_release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), execution)
        .await
        .expect("cutover proof failure must converge promptly")
        .unwrap();
    assert_eq!(result, Err(RuntimeFailure::Ambiguous));
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().as_slice(),
        [(vm_id.as_str().to_owned(), Some(op_id.to_string()))],
        "the first attempt failed after send success"
    );
    assert_eq!(
        h.controller.volume_sessions.lock().unwrap().len(),
        1,
        "the injected retirement failure left the source handle behind"
    );
    let record = h.record("m-src-retire-retry", MigrationRole::Source).await;
    assert_eq!(record.local_phase, MigrationPhase::Transferring);
    assert!(record.send_invoked_at.is_some());
    assert!(record.cutover_observed_at.is_none());
    assert!(record.active);

    // Replaying an ambiguous send-invoked record without durable cutover proof
    // must not retire source hints/handles: the marker alone is not send-success
    // proof, so the handle and local hints remain for inspection/operator
    // resolution.
    let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
    assert_eq!(
        replayed.execute(source_entry).await.unwrap_err(),
        RuntimeFailure::Ambiguous
    );
    assert_eq!(
        h.controller.source_retire_calls.lock().unwrap().as_slice(),
        [(vm_id.as_str().to_owned(), Some(op_id.to_string()))],
        "ambiguous post-send replay must not attempt retirement again"
    );
    assert_eq!(
        h.controller.volume_sessions.lock().unwrap().len(),
        1,
        "source handles stay intact while send success remains unproven"
    );
    let calls = h.controller_calls();
    assert!(
        !calls
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "ambiguous replay must not detach/close source handles"
    );
    assert_eq!(h.migration_calls().len(), 1);
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    h.finish().await;
}

#[tokio::test]
async fn source_pre_send_and_non_success_outcomes_never_retire_source_volumes() {
    let h = MigrationHarness::new().await;

    // Pre-send cancellation rollback.
    let cancel_vm = h.create_running_source("vm-src-no-retire-cancel").await;
    h.controller
        .add_volume_session("vol-0", cancel_vm.as_str(), "h-cancel");
    let cancel_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-no-retire-cancel",
            &cancel_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    h.authority
        .submit(cancel_submission(
            "m-src-no-retire-cancel",
            &cancel_vm,
            MigrationRole::Source,
            2,
        ))
        .await
        .unwrap();
    assert_eq!(
        h.runtime.execute(cancel_entry).await.unwrap_err(),
        RuntimeFailure::MigrationPreconditionFailed
    );
    assert!(h.controller.source_retire_calls.lock().unwrap().is_empty());

    // Pre-send deterministic refusal (buffered disk).
    let mut buffered = migration_definition("vm-src-no-retire-refuse");
    buffered.storage[0].direct = Some(false);
    let refuse_vm = buffered.id.clone();
    h.write_valid_source_disk_config(&buffered);
    h.authority
        .submit(submission(
            MutationCommand::CreateVm {
                definition: buffered,
            },
            "create-vm-src-no-retire-refuse",
            "key-create-vm-src-no-retire-refuse",
            1,
        ))
        .await
        .unwrap();
    h.authority
        .persist_observed_vm_state(refuse_vm.clone(), ObservedPowerState::Running)
        .await
        .unwrap();
    h.authority
        .submit(submission(
            MutationCommand::StartVm {
                vm_id: refuse_vm.clone(),
            },
            "start-vm-src-no-retire-refuse",
            "key-start-vm-src-no-retire-refuse",
            1,
        ))
        .await
        .unwrap();
    h.adapter.seed_vm(refuse_vm.as_str(), "Running");
    h.controller
        .add_volume_session("vol-0", refuse_vm.as_str(), "h-refuse");
    let refuse_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-no-retire-refuse",
            &refuse_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(refuse_entry).await.unwrap_err(),
        RuntimeFailure::MigrationDiskBufferedIo
    );
    assert!(h.controller.source_retire_calls.lock().unwrap().is_empty());

    // Typed timeout-canceled proof is not a successful send.
    let timeout_vm = h.create_running_source("vm-src-no-retire-timeout").await;
    h.controller
        .add_volume_session("vol-0", timeout_vm.as_str(), "h-timeout");
    *h.adapter.migration_timeout_canceled.lock().unwrap() = true;
    let timeout_entry = h
        .submit_and_claim(migrate_submission(
            "m-src-no-retire-timeout",
            &timeout_vm,
            MigrationRole::Source,
            2,
            RECEIVER_URL,
        ))
        .await;
    assert_eq!(
        h.runtime.execute(timeout_entry).await.unwrap_err(),
        RuntimeFailure::MigrationTimeoutCanceled
    );
    assert!(h.controller.source_retire_calls.lock().unwrap().is_empty());
    assert_eq!(
        h.controller.volume_sessions.lock().unwrap().len(),
        3,
        "none of the non-success outcomes may retire a source handle"
    );
    assert!(
        !h.controller_calls()
            .iter()
            .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
        "non-success source outcomes must not touch stord handles"
    );
    assert!(h.adapter.start_calls.lock().unwrap().is_empty());
    assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
    h.finish().await;
}

/// #1395 regression: terminal non-success `RolledBack` source records that keep
/// a stale `send_invoked_at` marker (source_resumed, timeout_canceled,
/// tls_handshake_failed) must never retire source hints/handles on replay.
/// The source remains authoritative and startable after the failure.
#[tokio::test]
async fn terminal_non_success_source_replays_never_retire_source_state_and_remain_startable() {
    let h = MigrationHarness::new().await;
    let scenarios = [
        (
            "vm-src-terminal-resumed",
            "m-src-terminal-resumed",
            RuntimeFailure::MigrationSourceResumed,
            "source_resumed",
            0u8,
        ),
        (
            "vm-src-terminal-timeout",
            "m-src-terminal-timeout",
            RuntimeFailure::MigrationTimeoutCanceled,
            "timeout_canceled",
            1u8,
        ),
        (
            "vm-src-terminal-tls",
            "m-src-terminal-tls",
            RuntimeFailure::MigrationTlsHandshakeFailed,
            "tls_handshake_failed",
            2u8,
        ),
    ];
    for (vm_name, migration_id, expected_failure, reason, kind) in scenarios {
        let vm_id = h.create_running_source(vm_name).await;
        h.controller
            .add_volume_session("vol-0", vm_id.as_str(), "h-source");
        let source_entry = h
            .submit_and_claim(migrate_submission(
                migration_id,
                &vm_id,
                MigrationRole::Source,
                2,
                RECEIVER_URL,
            ))
            .await;
        match kind {
            0 => *h.adapter.migration_definitive_failure.lock().unwrap() = true,
            1 => *h.adapter.migration_timeout_canceled.lock().unwrap() = true,
            _ => *h.adapter.migration_source_handshake_failure.lock().unwrap() = true,
        }
        let result = h.runtime.execute(source_entry.clone()).await.unwrap_err();
        match kind {
            0 => *h.adapter.migration_definitive_failure.lock().unwrap() = false,
            1 => *h.adapter.migration_timeout_canceled.lock().unwrap() = false,
            _ => *h.adapter.migration_source_handshake_failure.lock().unwrap() = false,
        }
        assert_eq!(result, expected_failure, "{migration_id}");
        let record = h.record(migration_id, MigrationRole::Source).await;
        assert_eq!(record.local_phase, MigrationPhase::RolledBack);
        assert_eq!(record.intent_clear_reason.as_deref(), Some(reason));
        assert!(record.send_invoked_at.is_some());
        assert!(record.cutover_observed_at.is_none());
        assert!(!record.active);
        assert!(record.terminal_at.is_some());
        assert!(
            h.controller.source_retire_calls.lock().unwrap().is_empty(),
            "{migration_id}: terminal non-success must not retire hints/handles"
        );
        assert!(
            h.controller
                .volume_sessions
                .lock()
                .unwrap()
                .iter()
                .any(|session| session.vm_id == vm_id.as_str()
                    && session.attachment_handle == "h-source"),
            "{migration_id}: source stord handle must remain"
        );
        assert!(
            !h.controller_calls()
                .iter()
                .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
            "{migration_id}: terminal non-success must not touch stord handles"
        );

        // Replay the terminal record on a fresh runtime: same typed failure,
        // still no retirement/detach/close, and the source stays startable.
        let replayed = fresh_bound_runtime(&h, Duration::ZERO).await;
        assert_eq!(
            replayed.execute(source_entry).await.unwrap_err(),
            expected_failure,
            "{migration_id} replay"
        );
        assert!(
            h.controller.source_retire_calls.lock().unwrap().is_empty(),
            "{migration_id}: replay must not retire hints/handles"
        );
        assert!(
            h.controller
                .volume_sessions
                .lock()
                .unwrap()
                .iter()
                .any(|session| session.vm_id == vm_id.as_str()
                    && session.attachment_handle == "h-source"),
            "{migration_id}: replay must leave source handles intact"
        );
        assert!(
            !h.controller_calls()
                .iter()
                .any(|line| line.starts_with("detach:") || line.starts_with("close:")),
            "{migration_id}: replay must not detach/close source handles"
        );
        assert!(h.adapter.resume_calls.lock().unwrap().is_empty());
        let start_entry = entry(
            OperationKind::StartVm,
            vm_name,
            &format!("op-start-after-{reason}"),
            MutationCommand::StartVm {
                vm_id: vm_id.clone(),
            },
        );
        assert_eq!(
            replayed.execute(start_entry).await.unwrap(),
            None,
            "{migration_id}: source remains startable after terminal non-success replay"
        );
        assert!(h
            .adapter
            .start_calls
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == vm_id.as_str()));
    }
    assert_eq!(h.migration_calls().len(), 3);
    h.finish().await;
}

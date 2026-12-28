//! The Core executor's durable migration-fence oracle (P7-3).
//!
//! `CloudHypervisorCoreRuntime` performs `CreateVm`/`StartVm`/`RebootVm`/
//! `ResumeVm` directly, so the legacy `AgentServer` handlers' NodeCache intent
//! checks alone are not enough in Core-managed mode. The runtime consults the
//! migration fence before every start-family effect and must read **Core
//! durable state** — never the legacy `NodeCache` projection — because the
//! source intent, send-invoked marker, and destination standby/activation
//! markers are Core authority records.
//!
//! [`CoreMigrationFenceOracle`] adapts the bound Core [`AuthorityHandle`] to
//! [`MigrationFenceOracle`]. It fails closed on an invalid VM id or a query
//! error: if the authority cannot prove there is no unresolved migration, the
//! start-family effect is refused rather than risking a split writer or a
//! source resume after `send_migration`.

use cellhv_core_operations::{AuthorityActorError, AuthorityHandle};
use cellhv_core_types::VmId;
use chv_agent_runtime_ch::core_runtime::MigrationFenceOracle;
use tracing::warn;

/// Stable log marker for a refused start-family migration fence.
pub const MIGRATION_FENCE_BLOCKED_MARKER: &str = "MIGRATION_FENCE_BLOCKED:";

/// [`MigrationFenceOracle`] backed by the durable Core authority.
pub struct CoreMigrationFenceOracle {
    authority: AuthorityHandle,
}

impl CoreMigrationFenceOracle {
    pub fn new(authority: AuthorityHandle) -> Self {
        Self { authority }
    }
}

#[async_trait::async_trait]
impl MigrationFenceOracle for CoreMigrationFenceOracle {
    async fn start_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String> {
        let parsed = match VmId::new(vm_id) {
            Ok(parsed) => parsed,
            Err(error) => {
                warn!(
                    vm_id,
                    operation_id,
                    error = %error,
                    "invalid VM id while consulting the Core migration fence; failing closed"
                );
                return Some(format!(
                    "{MIGRATION_FENCE_BLOCKED_MARKER} vm {vm_id} has an invalid id for the Core migration fence; operation {operation_id} refused"
                ));
            }
        };
        match self.authority.migration_start_fence(parsed).await {
            Ok(None) => None,
            Ok(Some(fence)) => {
                warn!(
                    marker = MIGRATION_FENCE_BLOCKED_MARKER,
                    vm_id,
                    operation_id,
                    migration_id = %fence.migration_id,
                    role = %fence.role,
                    phase = ?fence.phase,
                    restart_class = ?fence.restart_class,
                    reason = fence.reason,
                    "refusing a start-family effect while a Core migration fence is unresolved"
                );
                Some(format!(
                    "{MIGRATION_FENCE_BLOCKED_MARKER} vm {vm_id} migration {} ({}) operation {} is {}: {}; operation {operation_id} refused",
                    fence.migration_id, fence.role, fence.operation_id, fence.phase.as_str(), fence.reason
                ))
            }
            Err(error) => {
                warn!(
                    vm_id,
                    operation_id,
                    error = %error,
                    "Core migration fence query failed; failing closed"
                );
                let detail = match error {
                    AuthorityActorError::Unavailable => "authority unavailable",
                    _ => "authority error",
                };
                Some(format!(
                    "{MIGRATION_FENCE_BLOCKED_MARKER} vm {vm_id} core migration fence query failed ({detail}); operation {operation_id} refused"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cellhv_core_operations::{
        AttemptToken, AuthorityActor, MutationCommand, OperationService, SubmitMutation,
    };
    use cellhv_core_types::{
        BootSpec, ComputeSpec, HostId, HostIdentity, IdempotencyKey, MigrationId, MigrationMode,
        MigrationRole, ObservedPowerState, OperationId, OperationRequestMetadata,
        RequestedPowerState, ResourceVersion, VmDefinition,
    };

    fn version(value: u64) -> ResourceVersion {
        ResourceVersion::new(value).unwrap()
    }

    fn metadata() -> OperationRequestMetadata {
        OperationRequestMetadata {
            requested_by: "test-requester".to_owned(),
            external_operation_id: "external-test".to_owned(),
            request_unix_ms: 1_700_000_000_000,
            legacy_generation: None,
        }
    }

    fn create_vm(vm_id: &str) -> SubmitMutation {
        let id = VmId::new(vm_id).unwrap();
        SubmitMutation {
            operation_id: OperationId::new(format!("create-{vm_id}")).unwrap(),
            idempotency_scope: "test".to_owned(),
            idempotency_key: IdempotencyKey::new(format!("create-{vm_id}")).unwrap(),
            expected_vm_version: Some(ResourceVersion::ONE),
            metadata: metadata(),
            command: MutationCommand::CreateVm {
                definition: VmDefinition {
                    balloon: None,
                    id,

                    display_name: None,
                    description: None,
                    labels: std::collections::BTreeMap::new(),
                    name: vm_id.to_owned(),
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

    fn start_vm(vm_id: &str) -> SubmitMutation {
        let id = VmId::new(vm_id).unwrap();
        SubmitMutation {
            operation_id: OperationId::new(format!("start-{vm_id}")).unwrap(),
            idempotency_scope: "test".to_owned(),
            idempotency_key: IdempotencyKey::new(format!("start-{vm_id}")).unwrap(),
            expected_vm_version: Some(version(1)),
            metadata: metadata(),
            command: MutationCommand::StartVm { vm_id: id },
        }
    }

    fn migrate_vm(
        migration: &str,
        vm_id: &str,
        role: MigrationRole,
        expected_vm_version: u64,
        receiver_url: &str,
    ) -> SubmitMutation {
        let migration_id = MigrationId::new(migration).unwrap();
        let operation_id = cellhv_core_types::migration_operation_id(&migration_id, role).unwrap();
        SubmitMutation {
            operation_id,
            idempotency_scope: "test".to_owned(),
            idempotency_key: IdempotencyKey::new(format!("migrate-{migration}-{role}")).unwrap(),
            expected_vm_version: Some(version(expected_vm_version)),
            metadata: metadata(),
            command: MutationCommand::MigrateVm {
                migration_id,
                vm_id: VmId::new(vm_id).unwrap(),
                role,
                peer_node_id: HostId::new(if role == MigrationRole::Source {
                    "node-b"
                } else {
                    "node-a"
                })
                .unwrap(),
                mode: MigrationMode::SharedStorageMemory,
                expected_placement_generation: version(2),
                handoff_epoch: version(2),
                receiver_url: receiver_url.to_owned(),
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

    #[tokio::test]
    async fn unresolved_source_intent_refuses_until_typed_source_resumed() {
        let dir = tempfile::tempdir().unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = dir.path().join("core.db");
        let mut service = OperationService::create_new(
            &path,
            &HostIdentity {
                id: HostId::new("node-a").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        service.submit(create_vm("vm-1")).unwrap();
        service.submit(start_vm("vm-1")).unwrap();
        service
            .persist_observed_vm_state(&VmId::new("vm-1").unwrap(), ObservedPowerState::Running)
            .unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 16).unwrap();
        let oracle = CoreMigrationFenceOracle::new(authority.clone());
        let migration_id = MigrationId::new("mig-1").unwrap();
        let operation_id =
            cellhv_core_types::migration_operation_id(&migration_id, MigrationRole::Source)
                .unwrap();

        authority
            .submit(migrate_vm(
                "mig-1",
                "vm-1",
                MigrationRole::Source,
                2,
                "tcp://192.0.2.10:49152",
            ))
            .await
            .unwrap();
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_none(),
            "an accepted source operation with no recorded intent does not yet claim a send"
        );

        let execution = authority.execution_handle();
        execution
            .claim_attempt(
                operation_id.clone(),
                AttemptToken::new("attempt-1").unwrap(),
            )
            .await
            .unwrap();
        authority
            .record_migration_source_intent(migration_id.clone(), operation_id.clone(), None)
            .await
            .unwrap();
        let refusal = oracle
            .start_refusal("vm-1", "op-start")
            .await
            .expect("unresolved source intent refuses start-family effects");
        assert!(
            refusal.contains(MIGRATION_FENCE_BLOCKED_MARKER),
            "refusal must carry the stable marker: {refusal}"
        );

        authority
            .record_migration_send_invoked(migration_id.clone(), operation_id.clone(), None)
            .await
            .unwrap();
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_some(),
            "send-invoked marker keeps the source fence unresolved"
        );

        authority
            .record_migration_source_resumed(migration_id, operation_id)
            .await
            .unwrap();
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_none(),
            "only the typed MigrationSourceResumed proof clears the source fence"
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn destination_standby_refuses_until_terminal() {
        let dir = tempfile::tempdir().unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = dir.path().join("core.db");
        let mut service = OperationService::create_new(
            &path,
            &HostIdentity {
                id: HostId::new("node-b").unwrap(),
                resource_version: ResourceVersion::ONE,
            },
        )
        .unwrap();
        service.submit(create_vm("vm-1")).unwrap();
        let (authority, join) = AuthorityActor::spawn(service, 16).unwrap();
        let oracle = CoreMigrationFenceOracle::new(authority.clone());
        let migration_id = MigrationId::new("mig-dest").unwrap();
        let operation_id =
            cellhv_core_types::migration_operation_id(&migration_id, MigrationRole::Destination)
                .unwrap();

        authority
            .submit(migrate_vm(
                "mig-dest",
                "vm-1",
                MigrationRole::Destination,
                1,
                "tcp://192.0.2.20:49153",
            ))
            .await
            .unwrap();
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_some(),
            "an unactivated destination standby holds the start fence"
        );

        let execution = authority.execution_handle();
        execution
            .claim_attempt(
                operation_id.clone(),
                AttemptToken::new("attempt-d").unwrap(),
            )
            .await
            .unwrap();
        authority
            .record_migration_refused(
                migration_id,
                MigrationRole::Destination,
                operation_id,
                "MIGRATION_DEST_CONFLICT".to_owned(),
                "destination conflict".to_owned(),
            )
            .await
            .unwrap();
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_none(),
            "a refused destination record no longer holds the start fence"
        );

        authority.shutdown().await.unwrap();
        join.join().await.unwrap();
    }

    #[tokio::test]
    async fn invalid_vm_id_and_unavailable_authority_fail_closed() {
        let oracle = CoreMigrationFenceOracle::new(AuthorityHandle::disconnected());
        assert!(
            oracle
                .start_refusal("not a safe id", "op-start")
                .await
                .is_some(),
            "invalid VM id must fail closed"
        );
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_some(),
            "an unavailable Core authority must fail closed rather than authorize a start"
        );
    }
}

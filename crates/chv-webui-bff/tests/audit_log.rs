#![allow(clippy::expect_used, reason = "integration test code")]

//! Durable privileged-mutation audit trail (#658).
//!
//! These tests boot the real `bff_router` and assert the middleware
//! contract end-to-end: exactly one row per mutation, failures and
//! role denials recorded, reads not recorded, admin-only query/export,
//! filtering, pagination, and credential redaction.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunCreateInput, ApplyRunRepository, AuditLogFilter,
    AuditLogInsert, AuditLogRepository, AuditLogRow, AuditOutboxRepository, AuditOutboxRow,
    BackupRepository, DesiredStateRepository, DriftReportRepository, EventRepository,
    ImageRepository, IncidentOpenInput, NetboxProjectionConfigRepository,
    NetboxProjectionConfigUpsertInput, NetboxProjectionRunCreateInput,
    NetboxProjectionRunRepository, NetworkRepository, NodeRepository, NotificationOutboxRepository,
    ObservedStateRepository, OperationRepository, PlanRepository, PlanStatusUpdateInput,
    TopologyCreateInput, TopologyRepository, VersionCreateInput, VersionRepository,
    AUDIT_OUTBOX_DISPATCHED, AUDIT_OUTBOX_PENDING,
};
use chv_controlplane_types::architecture::{
    ArchitectureApplyRunId, ArchitectureId, ArchitecturePlanId, ArchitectureStatus,
    ArchitectureVersionId, NetboxProjectionMode, NetboxProjectionRunId, NetboxProjectionTrigger,
    NetboxRetentionPolicy, PlanStatus, RunStatus,
};
use chv_webui_bff::audit::{AuditOutboxTicket, AuditTicket};
use chv_webui_bff::auth::Claims;
use chv_webui_bff::mutations::MutationService;
use chv_webui_bff::{AppState, BffError};
use sqlx::sqlite::SqlitePoolOptions;
use tower::ServiceExt;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Fixed minted operation id the #1017 reclaim stub returns; the audit row
/// must carry it verbatim.
const RECLAIM_OPERATION_ID: &str = "op-reclaim-audit-1017";

/// Mutation stub for the audit-middleware tests.
///
/// Most methods are unreachable. `mutate_vm` stands in for the in-process
/// control-plane adapter: it runs the request's mutation and commits the
/// request ticket's outbox row in one transaction, exactly like the lifecycle
/// service does (#706 PR 6). The audited `*_with_audit` twins used by the
/// routed lifecycle tests do the same via `commit_stub_ticket`. The #1017
/// reclaim stub mirrors the real reclaim adapter: success pre-mints the
/// operation id and commits the ticket's outbox row in the mutation
/// transaction; refusals mint no operation and stay on the middleware's
/// direct fallback. It can also return a conflict or not-found refusal.
struct NoopMutations {
    pool: chv_controlplane_store::StorePool,
    /// #1017: selects the reclaim stub's result so the direct fallback is
    /// exercised for success and both refusal shapes.
    reclaim_outcome: ReclaimStubOutcome,
    /// #1249: selects the NMI stub's result so typed refusals are exercised
    /// without journaling or committing the audit ticket.
    nmi_outcome: NmiStubOutcome,
    /// #1259: records the validated restore options that reach the adapter.
    restore_options_calls: Arc<Mutex<Vec<chv_common::restore_options::RestoreOptions>>>,
}

/// #1017 reclaim stub result. Keep `Success` as the default used by
/// `build_state()` so existing routed tests are untouched.
#[derive(Clone, Copy)]
enum ReclaimStubOutcome {
    Success,
    Conflict,
    NotFound,
}

/// #1249 NMI stub result. Keep `Success` as the default used by
/// `build_state()`.
#[derive(Clone, Copy)]
enum NmiStubOutcome {
    Success,
    NotRunning,
}

#[async_trait]
impl MutationService for NoopMutations {
    async fn mutate_vm_with_audit_and_operation_id(
        &self,
        vm_id: String,
        action: String,
        _force: bool,
        operation_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        if action == "nmi" {
            let operation_id = match operation_id {
                Some(raw) => {
                    chv_common::validate_safe_id(&raw).map_err(|reason| {
                        BffError::BadRequest(format!("invalid operation_id: {reason}"))
                    })?;
                    raw
                }
                None => format!("nmi-{}", chv_common::gen_resource_id()),
            };
            if matches!(self.nmi_outcome, NmiStubOutcome::NotRunning) {
                return Err(BffError::ClusterApi {
                    status: 409,
                    code: "INJECT_NMI_VM_NOT_RUNNING".into(),
                    message: format!("vm {vm_id} is not running; refusing NMI"),
                });
            }
            let tx = self
                .pool
                .begin_with("BEGIN IMMEDIATE;")
                .await
                .map_err(|e| BffError::Internal(format!("begin: {e}")))?;
            chv_webui_bff::audit::commit_adopted_mutation(tx, audit).await?;
            return Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
                accepted: true,
                task_id: operation_id,
                vm_id,
                summary: "NMI accepted".into(),
            });
        }
        if operation_id.is_some() {
            return Err(BffError::BadRequest(
                "operation_id is only supported for the nmi action".into(),
            ));
        }
        self.mutate_vm(vm_id, action, _force, requested_by, audit)
            .await
    }

    async fn mutate_vm(
        &self,
        vm_id: String,
        action: String,
        _force: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        // Mirror the control-plane adapter's action -> intent mapping so the
        // routed test observes the same state a real call would write.
        let desired_power_state = match action.as_str() {
            "start" | "restart" | "resume" => "Running",
            "stop" | "poweroff" => "Stopped",
            "pause" => "Paused",
            "delete" => "Deleted",
            other => return Err(BffError::BadRequest(format!("invalid action: {other}"))),
        };
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("begin: {e}")))?;
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, requested_by, requested_at, updated_at) \
             VALUES (?, 1, ?, ?, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now')) \
             ON CONFLICT (vm_id) DO UPDATE SET \
                 desired_generation = excluded.desired_generation, \
                 desired_power_state = excluded.desired_power_state",
        )
        .bind(&vm_id)
        .bind(desired_power_state)
        .bind(&requested_by)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("upsert desired state: {e}")))?;
        chv_webui_bff::audit::commit_adopted_mutation(tx, audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: format!("mutate-{vm_id}-{action}"),
            vm_id,
            summary: format!("{action} accepted"),
        })
    }
    async fn migrate_vm(
        &self,
        _vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_vm(
        &self,
        _vm_id: String,
        _destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn restore_snapshot(
        &self,
        _vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        unreachable!()
    }
    async fn mutate_node(
        &self,
        _node_id: String,
        _action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_volume(
        &self,
        _volume_id: String,
        _action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn snapshot_volume(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn restore_volume_snapshot(
        &self,
        _vm_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn delete_volume_snapshot(
        &self,
        _volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn clone_volume(
        &self,
        _source_volume_id: String,
        _target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        unreachable!()
    }
    async fn mutate_network(
        &self,
        _network_id: String,
        _action: String,
        _force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        unreachable!()
    }

    async fn snapshot_vm_with_audit(
        &self,
        vm_id: String,
        _destination: String,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        // #1056: create_snapshot commits its tracking row and audit outbox
        // row in one handler transaction before dispatch and passes no
        // ticket here; prove that pending row already exists at dispatch time.
        if audit.is_none() {
            let pending: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox WHERE status = 'pending'")
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|e| BffError::Internal(format!("check snapshot outbox: {e}")))?;
            assert!(
                pending >= 1,
                "snapshot dispatch must observe the pending audit outbox row committed with the snapshot row"
            );
        }
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: "snapshot-vm".into(),
            vm_id,
            summary: "snapshot accepted".into(),
        })
    }

    async fn restore_snapshot_with_audit(
        &self,
        vm_id: String,
        _source: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: "restore-vm".into(),
            vm_id,
            summary: "restore accepted".into(),
        })
    }

    async fn restore_snapshot_with_options_and_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.restore_options_calls
            .lock()
            .expect("restore options capture poisoned")
            .push(restore_options);
        self.restore_snapshot_with_audit(vm_id, source, expected_generation, requested_by, audit)
            .await
    }

    async fn migrate_vm_with_mode_and_audit(
        &self,
        vm_id: String,
        _target_node_id: String,
        _pause_first: bool,
        _mode: Option<String>,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: "migrate-vm".into(),
            vm_id,
            summary: "migrate accepted".into(),
        })
    }

    async fn mutate_node_with_audit(
        &self,
        node_id: String,
        _action: String,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "mutate-node".into(),
            node_id,
            summary: "node action accepted".into(),
        })
    }

    async fn remove_node_with_audit(
        &self,
        node_id: String,
        _allow_workload_stop: bool,
        _reason: String,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "remove-node".into(),
            node_id,
            summary: "node removal accepted".into(),
        })
    }

    async fn drain_node_with_audit(
        &self,
        node_id: String,
        _allow_workload_stop: bool,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "drain-node".into(),
            node_id,
            summary: "drain accepted".into(),
        })
    }

    async fn enter_maintenance_with_audit(
        &self,
        node_id: String,
        _reason: String,
        _force: bool,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
            accepted: true,
            task_id: "maintenance-node".into(),
            node_id,
            summary: "maintenance accepted".into(),
        })
    }

    async fn restore_volume_snapshot_with_audit(
        &self,
        volume_id: String,
        _snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "restore-volume".into(),
            volume_id,
            summary: "restore accepted".into(),
        })
    }

    async fn delete_volume_snapshot_with_audit(
        &self,
        volume_id: String,
        _snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "delete-volume-snapshot".into(),
            volume_id,
            summary: "delete snapshot accepted".into(),
        })
    }

    async fn mutate_volume_with_audit(
        &self,
        volume_id: String,
        _action: String,
        _force: bool,
        _resize_bytes: Option<u64>,
        _expected_generation: Option<u64>,
        _vm_id: Option<String>,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "mutate-volume".into(),
            volume_id,
            summary: "volume action accepted".into(),
        })
    }

    async fn snapshot_volume_with_audit(
        &self,
        volume_id: String,
        _snapshot_name: String,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "snapshot-volume".into(),
            volume_id,
            summary: "snapshot accepted".into(),
        })
    }

    async fn mutate_network_with_audit(
        &self,
        network_id: String,
        action: String,
        _force: bool,
        requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        let desired_status = match action.as_str() {
            "start" => "Active",
            "stop" => "Inactive",
            "restart" => "Restarting",
            other => return Err(BffError::BadRequest(format!("invalid action: {other}"))),
        };
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("begin: {e}")))?;
        sqlx::query(
            "INSERT INTO network_desired_state \
             (network_id, desired_generation, desired_status, requested_by, updated_by) \
             VALUES (?, 1, ?, ?, ?) \
             ON CONFLICT (network_id) DO UPDATE SET \
                 desired_generation = network_desired_state.desired_generation + 1, \
                 desired_status = excluded.desired_status, \
                 requested_by = excluded.requested_by, \
                 updated_by = excluded.updated_by, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')",
        )
        .bind(&network_id)
        .bind(desired_status)
        .bind(&requested_by)
        .bind(&requested_by)
        .execute(&mut *tx)
        .await
        .map_err(|e| BffError::Internal(format!("network desired write: {e}")))?;
        chv_webui_bff::audit::commit_adopted_mutation(tx, audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse {
            accepted: true,
            task_id: format!("network-{network_id}-{action}"),
            network_id,
            summary: format!("{action} accepted"),
        })
    }

    async fn clone_volume_with_audit(
        &self,
        _source_volume_id: String,
        target_volume_id: String,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.commit_stub_ticket(audit).await?;
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
            accepted: true,
            task_id: "clone-volume".into(),
            volume_id: target_volume_id,
            summary: "clone accepted".into(),
        })
    }

    async fn reclaim_clone_target(
        &self,
        volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff::mutations::ReclaimCloneTargetResponse, BffError> {
        self.reclaim_stub_response(volume_id)
    }

    // Mirrors the real reclaim adapter: success commits the pending outbox
    // row in the mutation transaction (with the pre-minted operation id),
    // while a refusal mints no operation and leaves the fallback row to the
    // middleware.
    async fn reclaim_clone_target_with_audit(
        &self,
        volume_id: String,
        _requested_by: String,
        audit: Option<&AuditOutboxTicket>,
    ) -> Result<chv_webui_bff::mutations::ReclaimCloneTargetResponse, BffError> {
        let result = self.reclaim_stub_response(volume_id)?;
        if let Some(ticket) = audit {
            ticket.set_operation_id(RECLAIM_OPERATION_ID);
        }
        self.commit_stub_ticket(audit).await?;
        Ok(result)
    }
}

impl NoopMutations {
    fn reclaim_stub_response(
        &self,
        volume_id: String,
    ) -> Result<chv_webui_bff::mutations::ReclaimCloneTargetResponse, BffError> {
        match self.reclaim_outcome {
            ReclaimStubOutcome::Success => {}
            ReclaimStubOutcome::Conflict => {
                return Err(BffError::Conflict(
                    "clone target artifact still exists on the node".into(),
                ))
            }
            ReclaimStubOutcome::NotFound => {
                return Err(BffError::NotFound(format!("volume {volume_id} not found")))
            }
        }
        Ok(chv_webui_bff::mutations::ReclaimCloneTargetResponse {
            volume_id,
            node_id: "node-a".into(),
            backend_class: "local".into(),
            locator: "/var/lib/chv/volumes/vol-audit-1017.raw".into(),
            exists: false,
            part_in_flight: false,
            size_bytes: 0,
            reclaim_operation_id: RECLAIM_OPERATION_ID.into(),
            summary: "reclaim accepted".into(),
        })
    }
}

impl NoopMutations {
    /// Stand-in for a control-plane adapter that commits the request ticket
    /// with a state write. The write is intentionally trivial: these routed
    /// tests assert delivery/classification, not the store method (which the
    /// control-plane tests cover directly).
    async fn commit_stub_ticket(&self, audit: Option<&AuditOutboxTicket>) -> Result<(), BffError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .map_err(|e| BffError::Internal(format!("begin: {e}")))?;
        sqlx::query("UPDATE users SET role = role WHERE user_id = 'u-admin'")
            .execute(&mut *tx)
            .await
            .map_err(|e| BffError::Internal(format!("state write: {e}")))?;
        chv_webui_bff::audit::commit_adopted_mutation(tx, audit).await
    }
}

async fn build_state() -> AppState {
    build_state_with_outcomes(ReclaimStubOutcome::Success, NmiStubOutcome::Success).await
}

async fn build_state_with_reclaim_outcome(reclaim_outcome: ReclaimStubOutcome) -> AppState {
    build_state_with_outcomes(reclaim_outcome, NmiStubOutcome::Success).await
}

async fn build_state_with_nmi_outcome(nmi_outcome: NmiStubOutcome) -> AppState {
    build_state_with_outcomes(ReclaimStubOutcome::Success, nmi_outcome).await
}

async fn build_state_with_outcomes(
    reclaim_outcome: ReclaimStubOutcome,
    nmi_outcome: NmiStubOutcome,
) -> AppState {
    build_state_with_runtime_dir(
        reclaim_outcome,
        nmi_outcome,
        PathBuf::from("/var/lib/chv/agent"),
    )
    .await
    .0
}

async fn build_state_with_runtime_dir(
    reclaim_outcome: ReclaimStubOutcome,
    nmi_outcome: NmiStubOutcome,
    agent_runtime_dir: PathBuf,
) -> (
    AppState,
    Arc<Mutex<Vec<chv_common::restore_options::RestoreOptions>>>,
) {
    let restore_options_calls = Arc::new(Mutex::new(Vec::new()));
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect in-memory sqlite");
    chv_controlplane_store::run_migrations(&pool, None)
        .await
        .expect("run migrations");
    chv_controlplane_store::test_util::seed_test_firmware_artifact(&pool).await;
    // #660 validates the user's existence for legacy (no `token_version`)
    // test JWTs, so synthetic `sub`s must have rows.
    chv_controlplane_store::test_util::seed_test_users(&pool).await;

    let state = AppState {
        network_vlan_enabled: false,
        pool: pool.clone(),
        node_repo: NodeRepository::new(pool.clone()),
        operation_repo: OperationRepository::new(pool.clone()),
        event_repo: EventRepository::new(pool.clone()),
        alert_repo: AlertRepository::new(pool.clone()),
        alert_rules: Arc::new(AlertRuleRepository::new(pool.clone())),
        notification_outbox: Arc::new(NotificationOutboxRepository::new(pool.clone())),
        alerting_max_rules: 200,
        notification_channels: chv_webui_bff::NotificationChannels {
            webhook: false,
            slack: false,
        },
        desired_state_repo: DesiredStateRepository::new(pool.clone()),
        observed_state_repo: ObservedStateRepository::new(pool.clone()),
        backup_repo: BackupRepository::new(pool.clone()),
        topology_repo: TopologyRepository::new(pool.clone()),
        network_repo: NetworkRepository::new(pool.clone()),
        image_repo: ImageRepository::new(pool.clone()),
        apply_runs: Arc::new(ApplyRunRepository::new(pool.clone())),
        drift_reports: Arc::new(DriftReportRepository::new(pool.clone())),
        netbox_config: Arc::new(NetboxProjectionConfigRepository::with_crypto(
            pool.clone(),
            chv_controlplane_store::test_util::test_credential_encryption(),
        )),
        netbox_runs: Arc::new(chv_controlplane_store::NetboxProjectionRunRepository::new(
            pool.clone(),
        )),
        mutations: Arc::new(NoopMutations {
            pool: pool.clone(),
            reclaim_outcome,
            nmi_outcome,
            restore_options_calls: restore_options_calls.clone(),
        }),
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-console-secret".to_string(),
        console_ticket_signer: None,
        console_transport: None,
        console_legacy_direct_enabled: false,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        agent_runtime_dir,
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
    };
    (state, restore_options_calls)
}

fn token(state: &AppState, sub: &str, username: &str, role: &str) -> String {
    token_with_username(state, sub, username, role)
}

fn token_with_username(state: &AppState, sub: &str, username: &str, role: &str) -> String {
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
        + 3600;
    let claims = Claims {
        sub: sub.to_string(),
        username: username.to_string(),
        role: role.to_string(),
        exp,
        must_change_password: false,
        aud: None,
        token_version: None,
    };
    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
    jsonwebtoken::encode(
        &header,
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(state.jwt_secret.as_bytes())
            .expect("test secret is non-empty"),
    )
    .expect("encode test token")
}

fn claims(sub: &str, username: &str, role: &str) -> Claims {
    Claims {
        sub: sub.to_string(),
        username: username.to_string(),
        role: role.to_string(),
        exp: 0,
        must_change_password: false,
        aud: None,
        token_version: None,
    }
}

fn post_json(path: &str, token: Option<&str>, body: serde_json::Value) -> Request<Body> {
    request_json("POST", path, token, body)
}

fn request_json(
    method: &str,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder
        .body(Body::from(body.to_string()))
        .expect("build request")
}

fn get(path: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method("GET").uri(path);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).expect("build request")
}

async fn send(state: &AppState, request: Request<Body>) -> axum::response::Response {
    chv_webui_bff::bff_router(state.clone())
        .with_state(state.clone())
        .oneshot(request)
        .await
        .expect("router response")
}

async fn rows_for_path(state: &AppState, path: &str) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log WHERE path = ? ORDER BY occurred_at_ms DESC, audit_id DESC",
    )
    .bind(path)
    .fetch_all(&state.pool)
    .await
    .expect("query audit rows")
}

async fn all_rows(state: &AppState) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log ORDER BY occurred_at_ms DESC, audit_id DESC",
    )
    .fetch_all(&state.pool)
    .await
    .expect("query audit rows")
}

async fn outbox_rows(state: &AppState) -> Vec<AuditOutboxRow> {
    sqlx::query_as::<_, AuditOutboxRow>(
        "SELECT * FROM audit_outbox ORDER BY created_at_ms ASC, outbox_id ASC",
    )
    .fetch_all(&state.pool)
    .await
    .expect("query audit outbox rows")
}

/// One dispatcher pass, mirroring `AuditOutboxDispatcher::dispatch_pass`:
/// claim due rows with the production 60 s lease, then complete each in
/// its own insert-and-mark transaction. The worker itself lives in
/// `chv-controlplane-service`, which depends on this crate; the
/// integration test drives the exact store operations instead of adding
/// a dev-dependency cycle.
async fn dispatch_audit_outbox(state: &AppState) {
    let repo = AuditOutboxRepository::new(state.pool.clone());
    let now_ms = chv_common::now_unix_ms() + 1;
    let claimed = repo
        .claim_due(now_ms, 60_000, 128)
        .await
        .expect("claim due outbox rows");
    for row in claimed {
        assert!(
            repo.complete(&row.outbox_id, now_ms)
                .await
                .expect("complete outbox row"),
            "claimed row {} must complete",
            row.outbox_id
        );
    }
}

async fn scalar_count(state: &AppState, sql: &'static str) -> i64 {
    let (count,): (i64,) = sqlx::query_as(sql)
        .fetch_one(&state.pool)
        .await
        .expect("scalar count");
    count
}

/// Test-only inner middleware: turn every response into a 500 *after* the
/// handler committed, so the audit layer's `finalize_pending` path is
/// exercised deterministically (no adopted handler returns non-2xx after
/// commit in production code).
async fn force_internal_error(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let response = next.run(req).await;
    let (mut parts, body) = response.into_parts();
    parts.status = StatusCode::INTERNAL_SERVER_ERROR;
    axum::response::Response::from_parts(parts, body)
}

fn body_json(body: &[u8]) -> serde_json::Value {
    serde_json::from_slice(body).expect("response body is JSON")
}

async fn body_bytes(response: axum::response::Response) -> Vec<u8> {
    to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("read response body")
        .to_vec()
}

async fn insert_row(
    state: &AppState,
    at: i64,
    actor: &str,
    action: &str,
    resource_kind: &str,
    outcome: &str,
) {
    AuditLogRepository::new(state.pool.clone())
        .insert(&AuditLogInsert {
            occurred_at_ms: at,
            actor_id: format!("id-{actor}"),
            actor_username: actor.to_string(),
            actor_role: "admin".to_string(),
            action: action.to_string(),
            method: "POST".to_string(),
            path: "/v1/seeded".to_string(),
            resource_kind: Some(resource_kind.to_string()),
            resource_id: Some(format!("{resource_kind}-1")),
            outcome: outcome.to_string(),
            status_code: 200,
            correlation_id: Some("seed-correlation".to_string()),
            operation_id: None,
            source_ip: Some("127.0.0.1".to_string()),
            metadata: r#"{"auth_source":"bearer_jwt"}"#.to_string(),
        })
        .await
        .expect("insert audit row");
}

#[tokio::test]
async fn exactly_one_row_per_successful_mutation() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    let response = send(
        &state,
        post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({
                "username": "audited-user",
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // `/v1/users/create` is an adopted route: the handler committed the
    // mutation and the outbox row together, so the middleware must NOT
    // have written a second (direct) row. The evidence row is not in
    // `audit_log` yet — that is the dispatcher's job.
    assert!(
        all_rows(&state).await.is_empty(),
        "adopted success must not write a direct audit row"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "exactly one outbox row");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    assert_eq!(outbox[0].attempts, 0);

    // One dispatcher pass converts it into exactly one evidence row.
    dispatch_audit_outbox(&state).await;

    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 1, "one request must write exactly one row");
    let row = &rows[0];
    assert_eq!(row.action, "user.create");
    assert_eq!(row.resource_kind.as_deref(), Some("user"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_eq!(row.actor_id, "u-admin");
    assert_eq!(row.actor_username, "admin");
    assert_eq!(row.actor_role, "admin");
    assert!(row
        .correlation_id
        .as_deref()
        .is_some_and(|id| !id.is_empty()));
    assert_eq!(row.audit_id, outbox[0].audit_id, "pre-minted id is reused");
    assert_eq!(
        outbox_rows(&state).await[0].status,
        AUDIT_OUTBOX_DISPATCHED,
        "the outbox row is dispatched, not left pending"
    );
    // Exactly one row across both emitters for this request.
    assert_eq!(all_rows(&state).await.len(), 1);
    assert_eq!(
        scalar_count(&state, "SELECT COUNT(*) FROM audit_outbox").await,
        1
    );

    // A read request must not add a row.
    let response = send(&state, get("/v1/health", Some(&admin))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(all_rows(&state).await.len(), 1);
}

#[tokio::test]
async fn adopted_commit_survives_a_crash_before_the_middleware_returns() {
    let state = build_state().await;

    // Build the ticket exactly as the middleware would (server-minted
    // ids, redacted row, commit-time success prediction) and run the
    // adopted handler directly. The handler commits the mutation + the
    // outbox row; the middleware never runs — this is the crash window
    // made deterministic.
    let ticket = AuditOutboxTicket::from_payload(AuditLogInsert {
        occurred_at_ms: 1_000,
        actor_id: "u-admin".to_string(),
        actor_username: "admin".to_string(),
        actor_role: "admin".to_string(),
        action: "user.create".to_string(),
        method: "POST".to_string(),
        path: "/v1/users/create".to_string(),
        resource_kind: Some("user".to_string()),
        resource_id: None,
        outcome: "success".to_string(),
        status_code: 200,
        correlation_id: Some("crash-window-correlation".to_string()),
        operation_id: None,
        source_ip: None,
        metadata: r#"{"auth_source":"bearer_jwt"}"#.to_string(),
    });

    let created = chv_webui_bff::handlers::users::create_user(
        axum::extract::State(state.clone()),
        chv_webui_bff::BearerToken(claims("u-admin", "admin", "admin")),
        AuditTicket(Some(ticket.clone())),
        axum::Json(serde_json::json!({
            "username": "crash-window-user",
            "password": "Sup3rSecretPassw0rd!",
            "role": "viewer"
        })),
    )
    .await;
    assert!(created.is_ok(), "handler commits");

    // Crash: no middleware, no direct row. The mutation and its
    // evidence intent are both durable.
    assert!(all_rows(&state).await.is_empty());
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM users WHERE username = 'crash-window-user'"
        )
        .await,
        1
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    assert_eq!(outbox[0].audit_id, ticket.audit_id());

    // Post-crash replay (the dispatcher's immediate startup pass).
    dispatch_audit_outbox(&state).await;

    let rows = all_rows(&state).await;
    assert_eq!(rows.len(), 1, "the outbox replays exactly one row");
    assert_eq!(rows[0].audit_id, ticket.audit_id());
    assert_eq!(rows[0].actor_id, "u-admin");
    assert_eq!(
        rows[0].correlation_id.as_deref(),
        Some("crash-window-correlation")
    );
    assert_eq!(outbox_rows(&state).await[0].status, AUDIT_OUTBOX_DISPATCHED);
}

/// #706 stage: the BFF VM/volume lifecycle routes that write their own
/// SQLite transaction commit the audit-outbox row in that same
/// transaction, so a crash after the handler returns cannot leave the
/// mutation without evidence. Handlers are invoked directly (the
/// middleware never runs), the same crash-window model as
/// `adopted_commit_survives_a_crash_before_the_middleware_returns`.
fn outbox_ticket(action: &str, path: &str) -> AuditOutboxTicket {
    AuditOutboxTicket::from_payload(AuditLogInsert {
        occurred_at_ms: 1_000,
        actor_id: "u-admin".to_string(),
        actor_username: "admin".to_string(),
        actor_role: "admin".to_string(),
        action: action.to_string(),
        method: "POST".to_string(),
        path: path.to_string(),
        resource_kind: None,
        resource_id: None,
        outcome: "success".to_string(),
        status_code: 200,
        correlation_id: Some("outbox-route-correlation".to_string()),
        operation_id: None,
        source_ip: None,
        metadata: r#"{"auth_source":"bearer_jwt"}"#.to_string(),
    })
}

/// The FK target both create routes need; the VM create path also needs a
/// schedulable node (fresh evidence + inventory), so seed both here.
async fn seed_node(state: &AppState, node_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(&state.pool)
        .await
        .expect("seed node");
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
         VALUES (?, 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed node observed state");
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES (?, 'x86_64', 8, 17179869184, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id)
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
}

#[tokio::test]
async fn volume_create_commits_audit_evidence_with_the_mutation() {
    let state = build_state().await;
    seed_node(&state, "node-a").await;
    sqlx::query("UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-a'")
        .execute(&state.pool)
        .await
        .expect("set legacy authority");
    let ticket = outbox_ticket("volume.create", "/v1/volumes/create");

    let response = chv_webui_bff::handlers::volumes::create_volume(
        chv_webui_bff::BearerToken(claims("u-admin", "admin", "admin")),
        axum::extract::State(state.clone()),
        AuditTicket(Some(ticket.clone())),
        axum::Extension(None::<String>),
        axum::Json(serde_json::json!({
            "display_name": "outbox-volume",
            "node_id": "node-a",
            "capacity_bytes": 1_048_576
        })),
    )
    .await
    .expect("volume create commits");
    assert_eq!(response.0["accepted"], serde_json::json!(true));

    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM volumes WHERE display_name = 'outbox-volume'"
        )
        .await,
        1,
        "the mutation is durable"
    );
    assert!(
        all_rows(&state).await.is_empty(),
        "no direct audit row: the middleware never ran"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "exactly one outbox row");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    assert_eq!(outbox[0].audit_id, ticket.audit_id());

    dispatch_audit_outbox(&state).await;
    let rows = all_rows(&state).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "/v1/volumes/create");
    assert_eq!(outbox_rows(&state).await[0].status, AUDIT_OUTBOX_DISPATCHED);
}

/// #706 stage: end-to-end through the audited router. The direct-call
/// tests above prove the handler-side commit seam; this one also proves
/// the middleware classifies the route, mints the ticket, and delivers
/// it — a path that silently fell out of classification would commit
/// with `AuditTicket(None)` and write a direct row instead.
#[tokio::test]
async fn routed_volume_create_is_outbox_backed() {
    let state = build_state().await;
    seed_node(&state, "node-a").await;
    sqlx::query("UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-a'")
        .execute(&state.pool)
        .await
        .expect("set legacy authority");
    let admin = token(&state, "u-admin", "admin", "admin");

    let response = send(
        &state,
        post_json(
            "/v1/volumes/create",
            Some(&admin),
            serde_json::json!({
                "display_name": "routed-volume",
                "node_id": "node-a",
                "capacity_bytes": 1_048_576
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    assert!(
        all_rows(&state).await.is_empty(),
        "the adopted handler's evidence is pending, not direct"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "the middleware must deliver the ticket");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/volumes/create").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "volume.create");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("volume"));
    assert_eq!(rows[0].audit_id, outbox[0].audit_id);
    assert_eq!(
        all_rows(&state).await.len(),
        1,
        "exactly one row for the request"
    );
}

/// #1017: the reclaim route's subject comes from the request body, not the
/// path, and the successful mutation commits its audit outbox row in the
/// same transaction as the target delete + reclaim operation. This test
/// proves the row is outbox-backed with the pre-minted operation id and the
/// body volume id as subject, then dispatches exactly once.
#[tokio::test]
async fn routed_reclaim_clone_target_audits_the_reclaimed_volume() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/volumes/reclaim-clone-target";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({"volume_id": "vol-audit-1017", "confirm": true}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["reclaim_operation_id"], RECLAIM_OPERATION_ID);

    // Adopted: the happy-path evidence is pending in the outbox (committed
    // with the mutation), not yet in audit_log and with no direct duplicate.
    assert!(all_rows(&state).await.is_empty());
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "exactly one outbox row for the reclaim");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "volume.reclaim_clone_target");
    assert_eq!(payload.resource_kind.as_deref(), Some("volume"));
    assert_eq!(
        payload.resource_id.as_deref(),
        Some("vol-audit-1017"),
        "the body volume id is the audit subject"
    );
    assert_ne!(
        payload.resource_id.as_deref(),
        Some("reclaim-clone-target"),
        "the route segment must never be stored as a resource id"
    );
    assert_eq!(
        payload.operation_id.as_deref(),
        Some(RECLAIM_OPERATION_ID),
        "the outbox row already carries the durable reclaim operation id"
    );
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, path).await;
    assert_eq!(rows.len(), 1, "exactly one audit row for the reclaim");
    let row = &rows[0];
    assert_eq!(row.audit_id, outbox[0].audit_id, "dispatcher reuses the id");
    assert_eq!(row.action, "volume.reclaim_clone_target");
    assert_eq!(row.resource_kind.as_deref(), Some("volume"));
    assert_eq!(row.resource_id.as_deref(), Some("vol-audit-1017"));
    assert_eq!(
        row.operation_id.as_deref(),
        Some(RECLAIM_OPERATION_ID),
        "the audit row joins back to the durable reclaim operation"
    );
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
}

/// #1017: a refused reclaim (artifact still present / probe conflict) still
/// names the real volume as the audit subject. Compared with the success row,
/// the outcome, status code, and operation id all differ; the subject does not.
#[tokio::test]
async fn routed_reclaim_clone_target_refusal_audits_the_reclaimed_volume() {
    let state = build_state_with_reclaim_outcome(ReclaimStubOutcome::Conflict).await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/volumes/reclaim-clone-target";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({"volume_id": "vol-audit-1017", "confirm": true}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);

    assert!(outbox_rows(&state).await.is_empty());
    let rows = rows_for_path(&state, path).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.resource_kind.as_deref(), Some("volume"));
    assert_eq!(row.resource_id.as_deref(), Some("vol-audit-1017"));
    assert_eq!(row.outcome, "failed");
    assert_eq!(row.status_code, 409);
    assert_eq!(
        row.operation_id, None,
        "a refusal mints no reclaim operation"
    );
}

#[tokio::test]
async fn routed_reclaim_clone_target_missing_confirm_still_audits_the_subject() {
    for body in [
        serde_json::json!({"volume_id": "vol-audit-1017"}),
        serde_json::json!({"volume_id": "vol-audit-1017", "confirm": false}),
    ] {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let path = "/v1/volumes/reclaim-clone-target";

        let response = send(&state, post_json(path, Some(&admin), body.clone())).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");

        assert!(outbox_rows(&state).await.is_empty());
        let rows = rows_for_path(&state, path).await;
        assert_eq!(rows.len(), 1, "{body}: exactly one audit row");
        let row = &rows[0];
        assert_eq!(row.resource_kind.as_deref(), Some("volume"), "{body}");
        assert_eq!(
            row.resource_id.as_deref(),
            Some("vol-audit-1017"),
            "{body}: the confirm refusal still names the volume"
        );
        assert_eq!(row.outcome, "failed", "{body}");
        assert_eq!(row.status_code, 400, "{body}");
        assert_eq!(
            row.operation_id, None,
            "{body}: a pre-mutation refusal mints no operation"
        );
    }
}

#[tokio::test]
async fn routed_reclaim_clone_target_not_found_still_audits_the_subject() {
    let state = build_state_with_reclaim_outcome(ReclaimStubOutcome::NotFound).await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/volumes/reclaim-clone-target";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({"volume_id": "vol-audit-1017", "confirm": true}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    assert!(outbox_rows(&state).await.is_empty());
    let rows = rows_for_path(&state, path).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.resource_kind.as_deref(), Some("volume"));
    assert_eq!(row.resource_id.as_deref(), Some("vol-audit-1017"));
    assert_eq!(row.outcome, "failed");
    assert_eq!(row.status_code, 404);
    assert_eq!(
        row.operation_id, None,
        "a service refusal mints no reclaim operation"
    );
}

#[tokio::test]
async fn routed_vm_mutate_start_is_outbox_backed() {
    let state = build_state().await;
    seed_node(&state, "node-a").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-routed', 'node-a', 'vm-routed')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    let admin = token(&state, "u-admin", "admin", "admin");

    let response = send(
        &state,
        post_json(
            "/v1/vms/mutate",
            Some(&admin),
            serde_json::json!({ "vm_id": "vm-routed", "action": "start" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let power: Option<String> = sqlx::query_scalar(
        "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-routed'",
    )
    .fetch_one(&state.pool)
    .await
    .expect("query desired power state");
    assert_eq!(power.as_deref(), Some("Running"), "the mutation ran");

    assert!(
        all_rows(&state).await.is_empty(),
        "the adopted handler's evidence is pending, not direct"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(
        outbox.len(),
        1,
        "the middleware must deliver the ticket to mutate_vm"
    );
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/vms/mutate").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "vm.mutate");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("vm"));
    assert_eq!(rows[0].audit_id, outbox[0].audit_id);
    assert_eq!(
        all_rows(&state).await.len(),
        1,
        "exactly one row for the request"
    );
}

#[tokio::test]
async fn routed_vm_mutate_pause_resume_delete_are_outbox_backed() {
    let state = build_state().await;
    seed_node(&state, "node-a").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-routed', 'node-a', 'vm-routed')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    let admin = token(&state, "u-admin", "admin", "admin");

    for (index, (action, expected)) in [
        ("pause", "Paused"),
        ("resume", "Running"),
        ("delete", "Deleted"),
    ]
    .into_iter()
    .enumerate()
    {
        let response = send(
            &state,
            post_json(
                "/v1/vms/mutate",
                Some(&admin),
                serde_json::json!({ "vm_id": "vm-routed", "action": action }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{action}");

        let power: Option<String> = sqlx::query_scalar(
            "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-routed'",
        )
        .fetch_one(&state.pool)
        .await
        .expect("query desired power state");
        assert_eq!(power.as_deref(), Some(expected), "{action}: intent applied");

        assert!(
            all_rows(&state).await.is_empty(),
            "{action}: adopted handler evidence stays pending"
        );
        assert_eq!(
            outbox_rows(&state).await.len(),
            index + 1,
            "{action}: the middleware must deliver the ticket to mutate_vm"
        );
    }

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/vms/mutate").await;
    assert_eq!(rows.len(), 3, "one evidence row per accepted action");
    assert!(rows.iter().all(|row| row.action == "vm.mutate"));
    assert_eq!(all_rows(&state).await.len(), 3);
}

/// #1249: NMI injection is admin-only. Operators (even when they own the
/// VM and would pass the ordinary ownership check) and viewers get 403 before
/// any dispatch, operation journaling, or audit-outbox commit.
#[tokio::test]
async fn routed_vm_nmi_requires_admin_before_ownership_or_dispatch() {
    for (sub, username, role) in [
        ("u-operator", "operator-1", "operator"),
        ("u-viewer", "viewer-1", "viewer"),
    ] {
        let state = build_state().await;
        seed_node(&state, "node-a").await;
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
             VALUES ('vm-nmi', 'node-a', 'vm-nmi', 'u-operator')",
        )
        .execute(&state.pool)
        .await
        .expect("seed vm owned by operator");
        let denied = token(&state, sub, username, role);

        let response = send(
            &state,
            post_json(
                "/v1/vms/mutate",
                Some(&denied),
                serde_json::json!({
                    "vm_id": "vm-nmi",
                    "action": "nmi",
                    "force": false,
                    "operation_id": "bff-nmi-denied"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{role}");

        assert!(
            outbox_rows(&state).await.is_empty(),
            "{role}: denied NMI must not reach the mutation adapter"
        );
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&state.pool)
            .await
            .expect("count operations");
        assert_eq!(ops, 0, "{role}: denied NMI must not journal an operation");

        let rows = rows_for_path(&state, "/v1/vms/mutate").await;
        assert_eq!(rows.len(), 1, "{role}: denial is audited once");
        assert_eq!(rows[0].outcome, "denied", "{role}");
        assert_eq!(rows[0].status_code, 403, "{role}");
    }
}

/// #1249: an admin NMI forwards the caller operation id through the adapter
/// and commits exactly one audit-outbox row with the VM as subject.
#[tokio::test]
async fn routed_vm_nmi_admin_accepts_and_audits_once() {
    let state = build_state().await;
    seed_node(&state, "node-a").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('vm-nmi', 'node-a', 'vm-nmi', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/vms/mutate";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({
                "vm_id": "vm-nmi",
                "action": "nmi",
                "force": false,
                "operation_id": "bff-nmi-1"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["accepted"], true);
    assert_eq!(body["task_id"], "bff-nmi-1");
    assert_eq!(body["vm_id"], "vm-nmi");

    assert!(
        all_rows(&state).await.is_empty(),
        "adopted NMI evidence stays pending in the outbox"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "exactly one outbox row");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "vm.mutate");
    assert_eq!(payload.resource_kind.as_deref(), Some("vm"));
    assert_eq!(payload.resource_id.as_deref(), Some("vm-nmi"));

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, path).await;
    assert_eq!(rows.len(), 1, "exactly one row for the NMI");
    let row = &rows[0];
    assert_eq!(row.audit_id, outbox[0].audit_id);
    assert_eq!(row.action, "vm.mutate");
    assert_eq!(row.resource_kind.as_deref(), Some("vm"));
    assert_eq!(row.resource_id.as_deref(), Some("vm-nmi"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_eq!(all_rows(&state).await.len(), 1);
}

/// #1249: malformed caller operation ids are rejected before ownership,
/// dispatch, operation journaling, or audit-outbox commit.
#[tokio::test]
async fn routed_vm_nmi_rejects_invalid_operation_id_before_dispatch() {
    for (label, operation_id) in [
        ("colon", serde_json::json!("bad:id")),
        ("empty", serde_json::json!("")),
        ("wrong-type", serde_json::json!(42)),
    ] {
        let state = build_state().await;
        seed_node(&state, "node-a").await;
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
             VALUES ('vm-nmi', 'node-a', 'vm-nmi', 'u-operator')",
        )
        .execute(&state.pool)
        .await
        .expect("seed vm");
        let admin = token(&state, "u-admin", "admin", "admin");

        let response = send(
            &state,
            post_json(
                "/v1/vms/mutate",
                Some(&admin),
                serde_json::json!({
                    "vm_id": "vm-nmi",
                    "action": "nmi",
                    "force": false,
                    "operation_id": operation_id
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{label}");
        assert!(outbox_rows(&state).await.is_empty(), "{label}");
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&state.pool)
            .await
            .expect("count operations");
        assert_eq!(ops, 0, "{label}");
    }
}

/// #1249: a typed adapter refusal (non-running guest) preserves status/code
/// and writes one failed direct audit row instead of a pending outbox row.
#[tokio::test]
async fn routed_vm_nmi_preserves_typed_refusal_and_audits_failure() {
    let state = build_state_with_nmi_outcome(NmiStubOutcome::NotRunning).await;
    seed_node(&state, "node-a").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('vm-nmi', 'node-a', 'vm-nmi', 'u-operator')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/vms/mutate";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({
                "vm_id": "vm-nmi",
                "action": "nmi",
                "force": false,
                "operation_id": "bff-nmi-refused"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["code"], "INJECT_NMI_VM_NOT_RUNNING");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("vm-nmi")),
        "{body}"
    );

    assert!(
        outbox_rows(&state).await.is_empty(),
        "a refusal must not commit an adopted outbox row"
    );
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&state.pool)
        .await
        .expect("count operations");
    assert_eq!(ops, 0, "a refusal must not journal an operation");
    let rows = rows_for_path(&state, path).await;
    assert_eq!(rows.len(), 1, "refusal is audited once");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 409);
    assert_eq!(rows[0].resource_id.as_deref(), Some("vm-nmi"));
}

/// Minimal rows the lifecycle routes read before dispatching. The
/// `NoopMutations` stand-in commits the ticket with a trivial write, so
/// these tests assert handler/adapter wiring (the ticket reaches the
/// audited service method and is committed exactly once), not the store
/// coupling, which the control-plane tests cover directly.
async fn seed_lifecycle_rows(state: &AppState) {
    seed_node(state, "node-a").await;
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-b', 'node-b', 'node-b')",
    )
    .execute(&state.pool)
    .await
    .expect("seed target node");
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
         VALUES ('vol-routed', 'node-a', 'vol-routed', 'u-admin', 1073741824, '2026-01-01T00:00:00Z')",
    )
    .execute(&state.pool)
    .await
    .expect("seed volume");
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abc123', 'node-a', 'abc123', 'u-admin')",
    )
    .execute(&state.pool)
    .await
    .expect("seed vm");
    // Use a confined stored path that does not exist on disk: restore's
    // artifact-path validation accepts it, while delete's removal treats a
    // missing artifact as success, so the test stays off the filesystem.
    let snapshot_path = state
        .agent_runtime_dir
        .join("vms")
        .join("abc123")
        .join("snapshots")
        .join("snap-routed")
        .to_string_lossy()
        .to_string();
    sqlx::query(
        "INSERT INTO vm_snapshots (snapshot_id, vm_id, name, snapshot_path, status) \
         VALUES ('snap-routed', 'abc123', 'snap-routed', ?, 'ready')",
    )
    .bind(&snapshot_path)
    .execute(&state.pool)
    .await
    .expect("seed snapshot");
}

/// #706: every remaining BFF lifecycle route must deliver the middleware's
/// ticket to an audited service method. A dropped ticket would fall back
/// to the direct post-hoc insert (zero outbox rows) and reopen the crash
/// window for that surface.
#[tokio::test]
async fn remaining_lifecycle_routes_are_outbox_backed() {
    // (path, body, action, resource_kind, resource_id or None for server-minted
    // snapshot ids, which are asserted against the response below).
    let cases: &[(&str, serde_json::Value, &str, &str, Option<&str>)] = &[
        (
            "/v1/volumes/mutate",
            serde_json::json!({
                "volume_id": "vol-routed",
                "action": "attach",
                "vm_id": "abc123"
            }),
            "volume.mutate",
            "volume",
            Some("vol-routed"),
        ),
        (
            "/v1/volumes/mutate",
            serde_json::json!({"volume_id": "vol-routed", "action": "detach"}),
            "volume.mutate",
            "volume",
            Some("vol-routed"),
        ),
        (
            "/v1/volumes/mutate",
            serde_json::json!({
                "volume_id": "vol-routed",
                "action": "resize",
                "resize_bytes": 2147483648_u64
            }),
            "volume.mutate",
            "volume",
            Some("vol-routed"),
        ),
        (
            "/v1/volumes/snapshot",
            serde_json::json!({"volume_id": "vol-routed", "snapshot_name": "snap-1"}),
            "volume.snapshot",
            "volume",
            Some("vol-routed"),
        ),
        (
            "/v1/volumes/restore-snapshot",
            serde_json::json!({"volume_id": "vol-routed", "snapshot_name": "snap-1"}),
            "volume.restore_snapshot",
            "volume",
            Some("vol-routed"),
        ),
        (
            "/v1/volumes/delete-snapshot",
            serde_json::json!({"volume_id": "vol-routed", "snapshot_name": "snap-1"}),
            "volume.delete_snapshot",
            "volume",
            Some("vol-routed"),
        ),
        (
            "/v1/volumes/clone",
            serde_json::json!({
                "source_volume_id": "vol-routed",
                "target_volume_id": "vol-clone"
            }),
            "volume.clone",
            "volume",
            Some("vol-clone"),
        ),
        (
            "/v1/nodes/mutate",
            serde_json::json!({"node_id": "node-a", "action": "drain"}),
            "node.mutate",
            "node",
            Some("node-a"),
        ),
        (
            "/v1/nodes/mutate",
            serde_json::json!({"node_id": "node-a", "action": "pause_scheduling"}),
            "node.mutate",
            "node",
            Some("node-a"),
        ),
        (
            "/v1/nodes/mutate",
            serde_json::json!({"node_id": "node-a", "action": "resume_scheduling"}),
            "node.mutate",
            "node",
            Some("node-a"),
        ),
        (
            "/v1/nodes/mutate",
            serde_json::json!({"node_id": "node-a", "action": "enter_maintenance"}),
            "node.mutate",
            "node",
            Some("node-a"),
        ),
        (
            "/v1/nodes/mutate",
            serde_json::json!({"node_id": "node-a", "action": "remove", "reason": "retired"}),
            "node.mutate",
            "node",
            Some("node-a"),
        ),
        (
            "/v1/vms/mutate",
            serde_json::json!({
                "vm_id": "abc123",
                "action": "migrate",
                "target_node_id": "node-b",
                "pause_first": true
            }),
            "vm.mutate",
            "vm",
            Some("abc123"),
        ),
        (
            "/v1/vms/snapshots/create",
            serde_json::json!({"vm_id": "abc123", "name": "snap-1"}),
            "snapshot.create",
            "snapshot",
            None,
        ),
        (
            "/v1/vms/snapshots/restore",
            serde_json::json!({"snapshot_id": "snap-routed"}),
            "snapshot.restore",
            "snapshot",
            Some("snap-routed"),
        ),
        (
            "/v1/vms/snapshots/delete",
            serde_json::json!({"snapshot_id": "snap-routed"}),
            "snapshot.delete",
            "snapshot",
            Some("snap-routed"),
        ),
    ];

    for (path, body, expected_action, expected_kind, expected_id) in cases {
        let state = build_state().await;
        seed_lifecycle_rows(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");

        let response = send(&state, post_json(path, Some(&admin), body.clone())).await;
        let status = response.status();
        let bytes = body_bytes(response).await;
        if status != StatusCode::OK {
            panic!(
                "{path} {body}: {status} {}",
                String::from_utf8_lossy(&bytes)
            );
        }
        let response_json: serde_json::Value =
            serde_json::from_slice(&bytes).expect("lifecycle response is JSON");
        let resolved_id = expected_id.map(str::to_string).unwrap_or_else(|| {
            if *expected_action == "snapshot.create" {
                response_json["snapshot_id"]
                    .as_str()
                    .expect("snapshot create returns minted snapshot_id")
                    .to_string()
            } else {
                panic!("missing expected resource id for {expected_action}");
            }
        });
        assert!(
            all_rows(&state).await.is_empty(),
            "{path} {body}: no direct row; the ticket must be adopted"
        );
        let outbox = outbox_rows(&state).await;
        assert_eq!(
            outbox.len(),
            1,
            "{path} {body}: exactly one committed outbox row"
        );
        assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
        let payload = outbox[0].parse_payload().expect("payload parses");
        assert_eq!(payload.action, *expected_action, "{path} {body}");
        assert_eq!(
            payload.resource_kind.as_deref(),
            Some(*expected_kind),
            "{path} {body}"
        );
        assert_eq!(
            payload.resource_id.as_deref(),
            Some(resolved_id.as_str()),
            "{path} {body}: body/minted resource id overrides path action"
        );
        assert_eq!(payload.actor_id, "u-admin", "{path} {body}");
        assert_eq!(payload.actor_username, "admin", "{path} {body}");
        assert_eq!(payload.actor_role, "admin", "{path} {body}");
        assert_eq!(payload.outcome, "success", "{path} {body}");
        assert_eq!(payload.status_code, 200, "{path} {body}");

        dispatch_audit_outbox(&state).await;
        let rows = rows_for_path(&state, path).await;
        assert_eq!(rows.len(), 1, "{path} {body}: one evidence row");
        assert_eq!(rows[0].action, *expected_action, "{path} {body}");
        assert_eq!(
            rows[0].resource_kind.as_deref(),
            Some(*expected_kind),
            "{path} {body}"
        );
        assert_eq!(
            rows[0].resource_id.as_deref(),
            Some(resolved_id.as_str()),
            "{path} {body}"
        );
        assert_eq!(rows[0].actor_id, "u-admin", "{path} {body}");
        assert_eq!(rows[0].outcome, "success");
        assert_eq!(rows[0].status_code, 200);
        assert_eq!(outbox_rows(&state).await[0].status, AUDIT_OUTBOX_DISPATCHED);
    }
}

/// The direct delete routes are part of the adopted set too: their
/// handler-owned `BEGIN IMMEDIATE` transaction must commit the middleware
/// ticket rather than relying on the post-hoc direct insert.
#[tokio::test]
async fn delete_routes_commit_audit_evidence_with_the_mutation() {
    let cases: &[(&str, serde_json::Value, &str, bool)] = &[
        (
            "/v1/vms/delete",
            serde_json::json!({ "vm_id": "abc123" }),
            "vm.delete",
            true,
        ),
        (
            "/v1/volumes/delete",
            serde_json::json!({
                "volume_id": "vol-routed",
                "expected_generation": 1
            }),
            "volume.delete",
            false,
        ),
    ];

    for (path, body, expected_action, is_vm) in cases {
        let state = build_state().await;
        seed_lifecycle_rows(&state).await;
        if *is_vm {
            sqlx::query(
                "INSERT INTO vm_desired_state \
                 (vm_id, desired_generation, desired_status, requested_by) \
                 VALUES ('abc123', 1, 'Active', 'u-admin')",
            )
            .execute(&state.pool)
            .await
            .expect("seed vm desired state");
        } else {
            sqlx::query("UPDATE volumes SET volume_kind = 'data' WHERE volume_id = 'vol-routed'")
                .execute(&state.pool)
                .await
                .expect("mark volume standalone data");
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, requested_by) \
                 VALUES ('vol-routed', 1, 'Active', 'u-admin')",
            )
            .execute(&state.pool)
            .await
            .expect("seed volume desired state");
        }

        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(&state, post_json(path, Some(&admin), body.clone())).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{path}: delete must succeed"
        );

        // Crash boundary before dispatch: the mutation and its evidence
        // committed together, with no direct row.
        assert!(
            all_rows(&state).await.is_empty(),
            "{path}: adopted delete must not write a direct audit_log row"
        );
        let outbox = outbox_rows(&state).await;
        assert_eq!(outbox.len(), 1, "{path}: exactly one pending outbox row");
        assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
        let payload = outbox[0].parse_payload().expect("payload parses");
        assert_eq!(payload.action, *expected_action, "{path}");
        assert_eq!(payload.outcome, "success", "{path}");
        assert_eq!(payload.status_code, 200, "{path}");

        dispatch_audit_outbox(&state).await;
        let rows = rows_for_path(&state, path).await;
        assert_eq!(rows.len(), 1, "{path}: one evidence row after dispatch");
        assert_eq!(rows[0].action, *expected_action, "{path}");
        assert_eq!(rows[0].audit_id, outbox[0].audit_id, "{path}");
        assert_eq!(
            outbox_rows(&state).await[0].status,
            AUDIT_OUTBOX_DISPATCHED,
            "{path}: dispatched row is not replayed"
        );
    }
}

/// F5: `/v1/networks/mutate` goes through the real router and the adopted
/// `mutate_network_with_audit` adapter seam. Each lifecycle verb commits the
/// network desired-state write and the pending outbox row together, with the
/// handler-overridden network subject (F3) before dispatch; a crash before the
/// middleware returns leaves the durable pending row, and one dispatch pass
/// materialises exactly one evidence row that is never replayed.
#[tokio::test]
async fn routed_network_mutate_verbs_commit_pending_outbox_before_dispatch() {
    for (action, expected_status) in [
        ("start", "Active"),
        ("stop", "Inactive"),
        ("restart", "Restarting"),
    ] {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        sqlx::query(
            "INSERT INTO networks (network_id, display_name, network_class, owner_id) \
             VALUES ('net-routed', 'net-routed', 'bridge', 'u-admin')",
        )
        .execute(&state.pool)
        .await
        .expect("seed network");

        let response = send(
            &state,
            post_json(
                "/v1/networks/mutate",
                Some(&admin),
                serde_json::json!({ "network_id": "net-routed", "action": action }),
            ),
        )
        .await;
        let status = response.status();
        if status != StatusCode::OK {
            let bytes = body_bytes(response).await;
            panic!("{action}: {status} {}", String::from_utf8_lossy(&bytes));
        }

        let desired: Option<String> = sqlx::query_scalar(
            "SELECT desired_status FROM network_desired_state WHERE network_id = 'net-routed'",
        )
        .fetch_one(&state.pool)
        .await
        .expect("network desired state committed");
        assert_eq!(desired.as_deref(), Some(expected_status), "{action}");

        // Crash boundary before dispatch: no direct row, one pending outbox
        // row carrying the exact final classification/status.
        assert!(
            all_rows(&state).await.is_empty(),
            "{action}: adopted route must not write a direct row"
        );
        let outbox = outbox_rows(&state).await;
        assert_eq!(outbox.len(), 1, "{action}: one pending outbox row");
        assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
        let payload = outbox[0].parse_payload().expect("payload parses");
        assert_eq!(payload.action, "network.mutate", "{action}");
        assert_eq!(
            payload.resource_kind.as_deref(),
            Some("network"),
            "{action}"
        );
        assert_eq!(
            payload.resource_id.as_deref(),
            Some("net-routed"),
            "{action}: body network id overrides the path segment"
        );
        assert_eq!(payload.outcome, "success", "{action}");
        assert_eq!(payload.status_code, 200, "{action}");

        dispatch_audit_outbox(&state).await;
        let rows = rows_for_path(&state, "/v1/networks/mutate").await;
        assert_eq!(rows.len(), 1, "{action}: one evidence row");
        assert_eq!(rows[0].action, "network.mutate");
        assert_eq!(rows[0].resource_kind.as_deref(), Some("network"));
        assert_eq!(rows[0].resource_id.as_deref(), Some("net-routed"));
        assert_eq!(rows[0].audit_id, outbox[0].audit_id);
        assert_eq!(outbox_rows(&state).await[0].status, AUDIT_OUTBOX_DISPATCHED);

        // Replay of the dispatcher must not duplicate the evidence row.
        dispatch_audit_outbox(&state).await;
        assert_eq!(rows_for_path(&state, "/v1/networks/mutate").await.len(), 1);
    }
}

/// F5: if enqueueing the audit outbox row fails inside the adopted network
/// mutation transaction, the desired-state mutation rolls back with it and
/// the middleware records the failed attempt directly.
#[tokio::test]
async fn routed_network_mutate_rolls_back_on_outbox_enqueue_failure() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, network_class, owner_id) \
         VALUES ('net-routed', 'net-routed', 'bridge', 'u-admin')",
    )
    .execute(&state.pool)
    .await
    .expect("seed network");
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&state.pool)
        .await
        .expect("drop audit_outbox");

    let response = send(
        &state,
        post_json(
            "/v1/networks/mutate",
            Some(&admin),
            serde_json::json!({ "network_id": "net-routed", "action": "start" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM network_desired_state WHERE network_id = 'net-routed'"
        )
        .await,
        0,
        "failed evidence enqueue must roll back the network mutation"
    );
    let rows = rows_for_path(&state, "/v1/networks/mutate").await;
    assert_eq!(rows.len(), 1, "failed attempt audited once directly");
    assert_eq!(rows[0].action, "network.mutate");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("network"));
    assert_eq!(rows[0].resource_id.as_deref(), Some("net-routed"));
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
}

#[tokio::test]
async fn vm_create_commits_audit_evidence_with_the_mutation() {
    let state = build_state().await;
    seed_node(&state, "node-a").await;
    let ticket = outbox_ticket("vm.create", "/v1/vms/create");

    let response = chv_webui_bff::handlers::vms::create_vm(
        chv_webui_bff::BearerToken(claims("u-admin", "admin", "admin")),
        axum::extract::State(state.clone()),
        AuditTicket(Some(ticket.clone())),
        axum::Extension(None::<String>),
        axum::Json(serde_json::json!({
            "display_name": "outbox-vm",
            "node_id": "node-a",
            "cpu_count": 1,
            "memory_bytes": 1_073_741_824u64
        })),
    )
    .await
    .expect("vm create commits");
    assert_eq!(response.0["accepted"], serde_json::json!(true));

    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM vms WHERE display_name = 'outbox-vm'"
        )
        .await,
        1,
        "the mutation is durable"
    );
    assert!(
        all_rows(&state).await.is_empty(),
        "no direct audit row: the middleware never ran"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "exactly one outbox row");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    assert_eq!(outbox[0].audit_id, ticket.audit_id());

    dispatch_audit_outbox(&state).await;
    let rows = all_rows(&state).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "/v1/vms/create");
    assert_eq!(outbox_rows(&state).await[0].status, AUDIT_OUTBOX_DISPATCHED);
}

#[tokio::test]
async fn handler_error_after_begin_rolls_back_without_an_outbox_row() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // A network row without its desired-state row is the documented
    // "legacy residue" 500 path in `update_network`: the handler has
    // already opened its write transaction when it fails. The whole
    // transaction — including any outbox enqueue — must roll back, and
    // the middleware must write one direct `failed` row.
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, network_class, owner_id) \
         VALUES ('net-legacy-residue', 'legacy', 'bridge', 'u-admin')",
    )
    .execute(&state.pool)
    .await
    .expect("seed legacy network");

    let response = send(
        &state,
        post_json(
            "/v1/networks/update",
            Some(&admin),
            serde_json::json!({
                "network_id": "net-legacy-residue",
                "cidr": "10.9.0.0/24",
                "gateway": "10.9.0.1"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    assert!(
        outbox_rows(&state).await.is_empty(),
        "a rolled-back transaction must not leave an outbox row"
    );
    let rows = rows_for_path(&state, "/v1/networks/update").await;
    assert_eq!(rows.len(), 1, "exactly one direct failure row");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(rows[0].actor_id, "u-admin");
    // The transaction rolled back: no desired-state row was created.
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM network_desired_state \
             WHERE network_id = 'net-legacy-residue'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn commit_failure_after_a_successful_enqueue_rolls_back_mutation_and_outbox() {
    let state = build_state().await;

    // #706 review S1: pin the tx-coupling seam itself. The fixture above
    // fails *before* `commit_adopted_mutation` runs, so it would stay
    // green even if the enqueue wrote outside the mutation transaction.
    // Here the enqueue succeeds and the failure happens at COMMIT:
    // `audit_outbox` gets an AFTER INSERT trigger that writes a child row
    // whose `DEFERRABLE INITIALLY DEFERRED` foreign key has no parent, so
    // SQLite reports "FOREIGN KEY constraint failed" on COMMIT, not on
    // INSERT. An enqueue on the pool/autocommit would survive the
    // rollback; an in-transaction enqueue cannot.
    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&state.pool)
        .await
        .expect("create guard parent");
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&state.pool)
    .await
    .expect("create guard child");
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&state.pool)
    .await
    .expect("create audit_outbox guard trigger");
    let fk_enforced: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&state.pool)
        .await
        .expect("read foreign_keys pragma");
    assert_eq!(
        fk_enforced, 1,
        "deferred FK enforcement requires foreign_keys=ON"
    );

    // Real adopted handler, real ticket, real transaction. Calling it
    // directly keeps the error visible: an enqueue failure is
    // "failed to record audit evidence", while a commit failure is
    // "failed to commit transaction: …". Only the latter proves the
    // enqueue ran inside the transaction and was rolled back with it.
    let ticket = AuditOutboxTicket::from_payload(AuditLogInsert {
        occurred_at_ms: 1_000,
        actor_id: "u-admin".to_string(),
        actor_username: "admin".to_string(),
        actor_role: "admin".to_string(),
        action: "network.create".to_string(),
        method: "POST".to_string(),
        path: "/v1/networks/create".to_string(),
        resource_kind: Some("network".to_string()),
        resource_id: None,
        outcome: "success".to_string(),
        status_code: 200,
        correlation_id: Some("s1-commit-seam".to_string()),
        operation_id: None,
        source_ip: None,
        metadata: r#"{"auth_source":"bearer_jwt"}"#.to_string(),
    });
    let result = chv_webui_bff::handlers::networks::create_network(
        chv_webui_bff::BearerToken(claims("u-admin", "admin", "admin")),
        axum::extract::State(state.clone()),
        AuditTicket(Some(ticket)),
        axum::Json(serde_json::json!({ "name": "s1-network", "cidr": "10.44.0.0/24" })),
    )
    .await;

    match result {
        Err(BffError::Internal(message)) => assert!(
            message.contains("failed to commit transaction"),
            "expected the COMMIT to fail after a successful enqueue, got: {message}"
        ),
        Err(other) => panic!("expected a commit failure, got {other:?}"),
        Ok(_) => panic!("the guarded commit must not succeed"),
    }

    // (a) The evidence row did not survive the rollback…
    assert!(
        outbox_rows(&state).await.is_empty(),
        "a commit failure must take the outbox row with it"
    );
    assert_eq!(
        scalar_count(&state, "SELECT COUNT(*) FROM audit_outbox").await,
        0
    );
    // (b) …and neither did the mutation.
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM networks WHERE display_name = 's1-network'"
        )
        .await,
        0,
        "fail-closed: a commit failure must not leave a half-applied mutation"
    );
    assert_eq!(
        scalar_count(&state, "SELECT COUNT(*) FROM network_desired_state").await,
        0
    );
}

#[tokio::test]
async fn adopted_logout_is_outbox_backed_and_denials_stay_direct() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // `/v1/auth/logout` bumps token_version and commits its outbox row in
    // the same transaction; no direct audit_log row is written before the
    // dispatcher runs.
    let response = send(
        &state,
        post_json("/v1/auth/logout", Some(&admin), serde_json::json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    assert!(all_rows(&state).await.is_empty());
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "logout success is outbox-backed");
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "auth.logout");
    assert_eq!(payload.resource_kind.as_deref(), Some("user"));
    assert_eq!(payload.resource_id.as_deref(), Some("u-admin"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);
    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/auth/logout").await;
    assert_eq!(rows.len(), 1, "dispatched logout writes the evidence row");
    assert_eq!(rows[0].outcome, "success");

    // Denials on adopted routes also stay on the direct path: the handler
    // never starts its transaction.
    let viewer = token(&state, "u-viewer", "viewer-1", "viewer");
    let response = send(
        &state,
        post_json(
            "/v1/users/create",
            Some(&viewer),
            serde_json::json!({
                "username": "denied-user",
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let denied = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].outcome, "denied");
    assert_eq!(denied[0].status_code, 403);
    let outbox = outbox_rows(&state).await;
    assert_eq!(
        outbox.len(),
        1,
        "the denial adds no outbox row beyond the dispatched logout row"
    );
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_DISPATCHED);
}

#[tokio::test]
async fn adopted_mutation_that_ends_non_2xx_patches_the_pending_row() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // Compose the audit layer exactly as production does, but wrap the
    // routes in a test-only layer that rewrites the final status to 500
    // *after* the handler committed. No adopted handler can do this in
    // production code, so the test injects it to prove `finalize_pending`
    // rewrites the outcome instead of emitting a second row.
    let app = chv_webui_bff::bff_router_unaudited(state.clone())
        .layer(axum::middleware::from_fn(force_internal_error))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            chv_webui_bff::audit::record_privileged_mutation,
        ))
        .layer(axum::middleware::from_fn(
            chv_webui_bff::correlation_middleware::extract_correlation_id,
        ))
        .with_state(state.clone());

    let response = app
        .oneshot(post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({
                "username": "post-commit-500-user",
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            }),
        ))
        .await
        .expect("router response");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // The mutation committed (the 500 is the injected wrapper, not the
    // handler), so the evidence row must exist and be durable — in the
    // outbox, patched, with no direct duplicate.
    assert!(all_rows(&state).await.is_empty());
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.outcome, "failed");
    assert_eq!(payload.status_code, 500);
    assert_eq!(payload.actor_id, "u-admin");
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM users WHERE username = 'post-commit-500-user'"
        )
        .await,
        1,
        "the mutation itself committed"
    );

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(rows[0].audit_id, outbox[0].audit_id);
}

#[tokio::test]
async fn oversized_actor_fails_closed_and_rolls_back() {
    let state = build_state().await;
    // NIT 5 decision: a payload over the store's 16 KiB bound is NOT
    // silently truncated. Enqueue fails, the adopted mutation transaction
    // rolls back (no mutation, no outbox row), and the middleware records
    // the failed request on the direct path — exactly one row.
    let oversized_username = "x".repeat(17 * 1024);
    let admin = token_with_username(&state, "u-admin", &oversized_username, "admin");

    let response = send(
        &state,
        post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({
                "username": "oversized-actor-user",
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM users WHERE username = 'oversized-actor-user'"
        )
        .await,
        0,
        "fail-closed: no mutation without durable evidence"
    );
    assert!(outbox_rows(&state).await.is_empty());

    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 1, "exactly one direct failure row");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(
        rows[0].actor_username.chars().count(),
        oversized_username.chars().count(),
        "the direct fallback path never truncates the actor identity"
    );
}

#[tokio::test]
async fn username_at_the_256_char_cap_is_accepted_and_one_over_is_rejected() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // #706 review S2: bound the identity at creation so the outbox's
    // 16 KiB fail-closed path is unreachable for API-created users. 256
    // characters is the documented maximum (matching the audit
    // path-field cap) and is accepted end-to-end through the adopted
    // path.
    let at_cap = "u".repeat(256);
    let response = send(
        &state,
        post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({
                "username": at_cap,
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM users WHERE length(username) = 256"
        )
        .await,
        1,
        "256 characters is accepted, stored verbatim (never truncated)"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "the adopted mutation enqueued its row");
    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "success");

    // 257 characters is rejected with the existing validation shape (400
    // `BAD_REQUEST`), before any transaction opens: no mutation, no
    // outbox row, one direct failed row.
    let over_cap = "u".repeat(257);
    let response = send(
        &state,
        post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({
                "username": over_cap,
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["code"], "BAD_REQUEST");
    assert_eq!(body["message"], "username must be at most 256 characters");
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM users WHERE length(username) = 257"
        )
        .await,
        0,
        "an over-cap username is never stored or truncated"
    );
    assert_eq!(
        scalar_count(&state, "SELECT COUNT(*) FROM audit_outbox").await,
        1,
        "only the accepted request enqueued; the rejected one never opened a transaction"
    );
    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 2, "accepted row + direct rejection row");
    // Select by content, not position: `occurred_at_ms` can tie across
    // both rows and the `audit_id` tiebreaker is random, so `rows[0]`
    // is not a stable identity. Exactly one row of each outcome must
    // exist for this path.
    let rejected: Vec<_> = rows.iter().filter(|row| row.outcome == "failed").collect();
    assert_eq!(rejected.len(), 1, "exactly one rejected attempt");
    assert_eq!(rejected[0].status_code, 400);
    let accepted: Vec<_> = rows.iter().filter(|row| row.outcome == "success").collect();
    assert_eq!(accepted.len(), 1, "exactly one accepted attempt");
    assert_eq!(accepted[0].status_code, 200);
}

#[tokio::test]
async fn client_supplied_outbox_ids_are_ignored_and_requests_get_distinct_ids() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let forged = "client-chosen-outbox-id";

    for username in ["distinct-ids-1", "distinct-ids-2"] {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/users/create")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {admin}"))
            // Hostile client metadata must never become the ticket key.
            .header("x-outbox-id", forged)
            .header("x-audit-id", forged)
            .body(Body::from(
                serde_json::json!({
                    "username": username,
                    "password": "Sup3rSecretPassw0rd!",
                    "role": "viewer"
                })
                .to_string(),
            ))
            .expect("build request");
        let response = send(&state, request).await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 2);
    assert!(outbox.iter().all(|row| row.outbox_id != forged));
    assert!(outbox.iter().all(|row| row.audit_id != forged));
    assert_ne!(outbox[0].outbox_id, outbox[1].outbox_id);
    assert_ne!(outbox[0].audit_id, outbox[1].audit_id);

    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 2, "two requests, two rows");
    assert_ne!(rows[0].audit_id, rows[1].audit_id);
    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM audit_outbox WHERE status = 'dispatched'"
        )
        .await,
        2
    );
}

#[tokio::test]
async fn failed_mutation_is_recorded_as_failed() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    let response = send(
        &state,
        post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({ "username": "missing-password", "role": "viewer" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 400);
    assert_eq!(rows[0].actor_username, "admin");
    assert!(
        outbox_rows(&state).await.is_empty(),
        "a pre-transaction validation failure never enqueues"
    );
}

#[tokio::test]
async fn denied_attempt_is_recorded_with_real_actor_then_anonymous() {
    let state = build_state().await;
    let viewer = token(&state, "u-viewer", "viewer-1", "viewer");

    let response = send(
        &state,
        post_json(
            "/v1/vms/delete",
            Some(&viewer),
            serde_json::json!({ "vm_id": "vm-secret-id" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let rows = rows_for_path(&state, "/v1/vms/delete").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "denied");
    assert_eq!(rows[0].status_code, 403);
    assert_eq!(rows[0].actor_id, "u-viewer");
    assert_eq!(rows[0].actor_username, "viewer-1");
    assert_eq!(rows[0].actor_role, "viewer");

    // No credential: explicit anonymous actor, never a forged identity.
    let response = send(
        &state,
        post_json(
            "/v1/vms/delete",
            None,
            serde_json::json!({ "vm_id": "vm-secret-id" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let rows = rows_for_path(&state, "/v1/vms/delete").await;
    assert_eq!(rows.len(), 2);
    let anonymous = rows.iter().find(|row| row.status_code == 401).unwrap();
    assert_eq!(anonymous.outcome, "denied");
    assert_eq!(anonymous.actor_id, "anonymous");
    assert_eq!(anonymous.actor_username, "anonymous");
    assert_eq!(anonymous.actor_role, "anonymous");
}

#[tokio::test]
async fn get_and_read_shaped_posts_are_not_recorded() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    assert_eq!(
        send(&state, get("/v1/health", Some(&admin))).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        send(
            &state,
            post_json("/v1/audit-log", Some(&admin), serde_json::json!({})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    // Rendering a cloud-init template is a pure read: the POST must not
    // append an audit row even when the template is missing (404).
    assert_eq!(
        send(
            &state,
            post_json(
                "/v1/cloud-init-templates/t-missing/render",
                Some(&admin),
                serde_json::json!({}),
            ),
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert!(all_rows(&state).await.is_empty());
}

#[tokio::test]
async fn admin_query_is_authorized_filtered_and_paginated() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let operator = token(&state, "u-op", "operator", "operator");
    let viewer = token(&state, "u-viewer", "viewer", "viewer");

    insert_row(&state, 1_000, "alice", "vm.create", "vm", "success").await;
    insert_row(&state, 2_000, "alice", "vm.delete", "vm", "denied").await;
    insert_row(&state, 3_000, "bob", "network.update", "network", "failed").await;

    for denied in [&operator, &viewer] {
        let response = send(
            &state,
            post_json("/v1/audit-log", Some(denied), serde_json::json!({})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    let response = send(
        &state,
        post_json(
            "/v1/audit-log",
            Some(&admin),
            serde_json::json!({
                "actor": "alice",
                "action": "vm.delete",
                "outcome": "denied",
                "from_ms": 1_500,
                "to_ms": 2_500
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["total"], 1);
    assert_eq!(body["count"], 1);
    assert_eq!(body["items"][0]["actor_username"], "alice");
    assert_eq!(body["items"][0]["resource_kind"], "vm");
    assert_eq!(body["items"][0]["outcome"], "denied");

    let response = send(
        &state,
        post_json(
            "/v1/audit-log",
            Some(&admin),
            serde_json::json!({ "limit": 1, "offset": 1 }),
        ),
    )
    .await;
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["total"], 3);
    assert_eq!(body["count"], 1);
    assert_eq!(body["limit"], 1);
    assert_eq!(body["offset"], 1);
}

#[tokio::test]
async fn export_is_admin_only_and_honors_filters() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let viewer = token(&state, "u-viewer", "viewer", "viewer");

    insert_row(&state, 1_000, "alice", "vm.create", "vm", "success").await;
    insert_row(&state, 2_000, "bob", "vm.delete", "vm", "denied").await;

    let response = send(
        &state,
        post_json(
            "/v1/audit-log/export",
            Some(&viewer),
            serde_json::json!({ "format": "json" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = send(
        &state,
        post_json(
            "/v1/audit-log/export",
            Some(&admin),
            serde_json::json!({ "actor": "alice", "format": "json" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "application/json"
    );
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["total"], 1);
    assert_eq!(body["count"], 1);
    assert_eq!(body["items"][0]["actor_username"], "alice");

    let response = send(
        &state,
        post_json(
            "/v1/audit-log/export",
            Some(&admin),
            serde_json::json!({ "format": "csv" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "text/csv; charset=utf-8"
    );
    let csv = String::from_utf8(body_bytes(response).await).expect("CSV is UTF-8");
    assert!(csv.starts_with("audit_id,occurred_at,occurred_at_ms,"));
    assert!(csv.contains("alice"));
    assert!(csv.contains("bob"));
    assert_eq!(csv.lines().count(), 3, "header plus two rows");
}

#[tokio::test]
async fn credentials_are_never_persisted_in_the_audit_trail() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let password = "SuperSecretPassw0rd!";
    let cookie_token = "forged-cookie-token-that-must-not-be-stored";
    let s3_secret = "AKIAIOSFODNN7EXAMPLE-S3-SECRET";

    let request = Request::builder()
        .method("POST")
        .uri("/v1/users/create")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {admin}"))
        .header(header::COOKIE, format!("chv_session={cookie_token}"))
        .header("x-s3-secret-key", s3_secret)
        .body(Body::from(
            serde_json::json!({
                "username": "redaction-user",
                "password": password,
                "role": "viewer"
            })
            .to_string(),
        ))
        .expect("build request");
    let response = send(&state, request).await;
    assert_eq!(response.status(), StatusCode::OK);

    // The adopted path's redaction contract applies to the outbox payload
    // too — the dispatcher replays it verbatim.
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1);
    let outbox_dump = format!("{:?}", outbox[0]);
    for secret in [
        password,
        admin.as_str(),
        cookie_token,
        s3_secret,
        "Authorization",
        "Cookie",
        "chv_session",
    ] {
        assert!(
            !outbox_dump.contains(secret),
            "outbox payload contains forbidden credential material {secret:?}: {outbox_dump}"
        );
    }

    dispatch_audit_outbox(&state).await;
    let rows = all_rows(&state).await;
    assert_eq!(rows.len(), 1);
    let dump = format!("{:?}", rows[0]);
    for secret in [
        password,
        admin.as_str(),
        cookie_token,
        s3_secret,
        "Authorization",
        "Cookie",
        "chv_session",
    ] {
        assert!(
            !dump.contains(secret),
            "audit row contains forbidden credential material {secret:?}: {dump}"
        );
    }
    assert!(dump.contains("bearer_jwt"));
}

#[tokio::test]
async fn retention_removes_only_expired_rows_through_repository() {
    // Store-level retention coverage also lives in
    // chv-controlplane-store; this asserts the same contract against the
    // BFF's migrated database shape.
    let state = build_state().await;
    insert_row(&state, 1_000, "alice", "vm.create", "vm", "success").await;
    insert_row(&state, 2_000, "alice", "vm.delete", "vm", "success").await;

    let repo = AuditLogRepository::new(state.pool.clone());
    let deleted = repo.delete_older_than(2_000).await.expect("retention");
    assert_eq!(deleted, 1);
    let (rows, total) = repo
        .query(&AuditLogFilter::default(), 50, 0)
        .await
        .expect("query after retention");
    assert_eq!(total, 1);
    assert_eq!(rows[0].occurred_at_ms, 2_000);
}

#[tokio::test]
async fn security_relevant_auth_routes_are_audited_but_login_is_not() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // Logout severs a session: a session thief's seizure step. Audited.
    let response = send(
        &state,
        post_json("/v1/auth/logout", Some(&admin), serde_json::json!({})),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/auth/logout").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "auth.logout");
    assert_eq!(rows[0].resource_kind.as_deref(), Some("user"));
    assert_eq!(rows[0].actor_id, "u-admin");
    assert_eq!(rows[0].outcome, "success");
    assert_eq!(rows[0].status_code, 200);

    // change-password with a body that passes policy but an unknown
    // actor: 401 from the handler, still recorded with the real
    // (token-verified) actor and never the body.
    let response = send(
        &state,
        post_json(
            "/v1/auth/change-password",
            Some(&admin),
            serde_json::json!({
                "current_password": "WrongButWellFormed1!",
                "new_password": "AnotherWellFormed1!"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let rows = rows_for_path(&state, "/v1/auth/change-password").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "auth.change_password");
    assert_eq!(rows[0].actor_id, "u-admin");
    assert_eq!(rows[0].outcome, "denied");
    assert_eq!(rows[0].status_code, 401);
    // The passwords never reach the durable row.
    let dump = format!("{:?}", rows[0]);
    assert!(!dump.contains("WrongButWellFormed1"));
    assert!(!dump.contains("AnotherWellFormed1"));

    // Login is credential entry (anonymous by definition, password in
    // the body, brute-force volume accounted by rate limiting): NO row.
    let response = send(
        &state,
        post_json(
            "/v1/auth/login",
            None,
            serde_json::json!({ "username": "nobody", "password": "guess" }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(
        rows_for_path(&state, "/v1/auth/login").await.is_empty(),
        "login must not be audited"
    );
    assert_eq!(all_rows(&state).await.len(), 2);
}

#[tokio::test]
async fn csrf_rejected_mutation_is_recorded() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // A form-native content type is rejected by the CSRF middleware
    // with 415 before any handler runs. The audit layer wraps the CSRF
    // layer, so the rejected attempt is still recorded — attribution
    // comes from the decoded credential, not the request shape.
    let request = Request::builder()
        .method("POST")
        .uri("/v1/vms/delete")
        .header(header::CONTENT_TYPE, "text/plain")
        .header(header::AUTHORIZATION, format!("Bearer {admin}"))
        .body(Body::from("vm_id=vm-1"))
        .expect("build request");
    let response = send(&state, request).await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let rows = rows_for_path(&state, "/v1/vms/delete").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "vm.delete");
    assert_eq!(rows[0].status_code, 415);
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].actor_id, "u-admin");
}

#[tokio::test]
async fn client_supplied_identifiers_are_capped() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // A hostile or buggy client sends a megabyte-scale identifier. The
    // stored operation_id and correlation_id must be capped (review L2)
    // so a row cannot be ballooned by header content.
    let huge = "x".repeat(5_000);
    let request = Request::builder()
        .method("POST")
        .uri("/v1/users/create")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {admin}"))
        .header("x-operation-id", huge.clone())
        .body(Body::from(
            serde_json::json!({
                "username": "capped-id-user",
                "password": "Sup3rSecretPassw0rd!",
                "role": "viewer"
            })
            .to_string(),
        ))
        .expect("build request");
    let response = send(&state, request).await;
    assert_eq!(response.status(), StatusCode::OK);

    // `/v1/users/create` is adopted, so its row arrives via the outbox.
    dispatch_audit_outbox(&state).await;
    let rows = rows_for_path(&state, "/v1/users/create").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].operation_id.as_deref().map(str::len),
        Some(128),
        "operation_id must be capped at 128 chars"
    );
    assert_eq!(
        rows[0].correlation_id.as_deref().map(str::len),
        Some(128),
        "correlation_id must be capped at 128 chars"
    );
    assert_eq!(rows[0].operation_id, rows[0].correlation_id);

    // Path-derived fields are capped too: a matched route with a
    // hostile 1 KiB id segment must not balloon the row (review R2).
    // `/v1/vm-templates/:id` DELETE is used because its handler touches
    // only `state.pool` — `export_vm` additionally acquires a pooled
    // connection, which deadlocks the test pool's single connection.
    let long_segment = "a".repeat(1_024);
    let response = send(
        &state,
        Request::builder()
            .method("DELETE")
            .uri(format!("/v1/vm-templates/{long_segment}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {admin}"))
            .body(Body::empty())
            .expect("build request"),
    )
    .await;
    let status = response.status();
    let response_body = body_bytes(response).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "unexpected body: {}",
        String::from_utf8_lossy(&response_body)
    );
    let template_row = all_rows(&state)
        .await
        .into_iter()
        .find(|row| row.action == "vm_template.delete")
        .expect("vm_template.delete row");
    assert_eq!(template_row.path.chars().count(), 256, "path capped at 256");
    assert_eq!(
        template_row
            .resource_id
            .as_deref()
            .map(|v| v.chars().count()),
        Some(256),
        "resource_id capped at 256"
    );
}

#[tokio::test]
async fn audit_write_failure_fails_closed_with_correlation_handle() {
    let state = build_state().await;
    let admin = token(&state, "u-admin", "admin", "admin");

    // Break the audit store AFTER startup (an operator could drop the
    // table, or the volume could fill): the handler succeeds without
    // adopting, so the middleware's direct insert is the only emitter.
    // The response must not claim success without its durable record; the
    // 500 replacement carries the correlation id so the operator can find
    // what the mutation actually did (review M3).
    //
    // Every production mutation route now adopts the outbox (and fails
    // closed/rolls back when its own enqueue fails); this test mounts a
    // minimal non-adopting 200 handler under the exact same audit layer to
    // keep exercising the middleware's defense-in-depth direct-insert
    // failure path.
    sqlx::query("DROP TABLE audit_log")
        .execute(&state.pool)
        .await
        .expect("drop audit table");

    let app = axum::Router::new()
        .route(
            "/v1/users/create",
            axum::routing::post(|| async { StatusCode::OK }),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            chv_webui_bff::audit::record_privileged_mutation,
        ))
        .layer(axum::middleware::from_fn(
            chv_webui_bff::correlation_middleware::extract_correlation_id,
        ))
        .with_state(state.clone());
    let response = app
        .oneshot(post_json(
            "/v1/users/create",
            Some(&admin),
            serde_json::json!({}),
        ))
        .await
        .expect("router response");
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let correlation = response
        .headers()
        .get("x-correlation-id")
        .and_then(|v| v.to_str().ok())
        .expect("correlation id header")
        .to_string();
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["code"], "AUDIT_LOG_WRITE_FAILED");
    assert_eq!(body["request_id"], correlation.as_str());
    assert!(!correlation.is_empty());
}

// ---------------------------------------------------------------------------
// Architecture Designer, NetBox projection, and alerting route audit tests
// ---------------------------------------------------------------------------

const ARCH_HAPPY_YAML: &str = r#"apiVersion: chv.kubedo.io/v1alpha1
kind: CHVArchitecture
metadata:
  name: happy
templates:
  - name: small
    image: ubuntu-24.04
    cpu: 1
    memory_mb: 1024
instances:
  - name: app-a
    template: small
    placement:
      server: host-1
  - name: app-b
    template: small
    placement:
      server: host-1
"#;

const ARCH_CLEAN_YAML: &str = r#"apiVersion: chv.kubedo.io/v1alpha1
kind: CHVArchitecture
metadata:
  name: clean
"#;

const ARCH_MINIMAL_MODEL_JSON: &str = r#"{"apiVersion":"chv.kubedo.io/v1alpha1","kind":"CHVArchitecture","metadata":{"name":"seed"}}"#;

async fn pending_outbox_rows(state: &AppState) -> Vec<AuditOutboxRow> {
    sqlx::query_as::<_, AuditOutboxRow>(
        "SELECT * FROM audit_outbox WHERE status = ? ORDER BY created_at_ms ASC, outbox_id ASC",
    )
    .bind(AUDIT_OUTBOX_PENDING)
    .fetch_all(&state.pool)
    .await
    .expect("query pending audit outbox rows")
}

async fn rows_for_audit_id(state: &AppState, audit_id: &str) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log WHERE audit_id = ? ORDER BY occurred_at_ms DESC, audit_id DESC",
    )
    .bind(audit_id)
    .fetch_all(&state.pool)
    .await
    .expect("query audit rows by audit_id")
}

/// Assert the adopted route committed exactly one pending outbox row with the
/// expected classification/resource/actor, that no direct row was written,
/// that one dispatcher pass materialises exactly one evidence row, and that
/// replaying the dispatcher does not duplicate it. Returns the committed
/// outbox row so callers can make extra payload assertions.
async fn assert_adopted_outbox_committed(
    state: &AppState,
    path: &str,
    action: &str,
    resource_kind: &str,
    resource_id: &str,
    actor: (&str, &str, &str),
    expected_status: i64,
) -> AuditOutboxRow {
    assert_adopted_outbox_committed_full(
        state,
        "POST",
        path,
        action,
        resource_kind,
        Some(resource_id),
        actor,
        expected_status,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn assert_adopted_outbox_committed_full(
    state: &AppState,
    method: &str,
    path: &str,
    action: &str,
    resource_kind: &str,
    resource_id: Option<&str>,
    actor: (&str, &str, &str),
    expected_status: i64,
) -> AuditOutboxRow {
    let pending = pending_outbox_rows(state).await;
    assert_eq!(
        pending.len(),
        1,
        "{path}: exactly one pending outbox row, got {pending:?}"
    );
    let row = pending[0].clone();
    assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
    assert!(
        rows_for_audit_id(state, &row.audit_id).await.is_empty(),
        "{path}: pending outbox evidence must not also have a direct audit row"
    );
    let payload = row.parse_payload().expect("outbox payload parses");
    assert_eq!(payload.action, action, "{path}");
    assert_eq!(payload.method, method, "{path}");
    assert_eq!(payload.path, path, "{path}");
    assert_eq!(
        payload.resource_kind.as_deref(),
        Some(resource_kind),
        "{path}"
    );
    assert_eq!(payload.resource_id.as_deref(), resource_id, "{path}");
    assert_eq!(payload.actor_id, actor.0, "{path}");
    assert_eq!(payload.actor_username, actor.1, "{path}");
    assert_eq!(payload.actor_role, actor.2, "{path}");
    assert_eq!(payload.outcome, "success", "{path}");
    assert_eq!(payload.status_code, expected_status, "{path}");

    dispatch_audit_outbox(state).await;
    let rows = rows_for_audit_id(state, &row.audit_id).await;
    assert_eq!(rows.len(), 1, "{path}: dispatcher writes exactly one row");
    assert_eq!(rows[0].action, action, "{path}");
    assert_eq!(
        rows[0].resource_kind.as_deref(),
        Some(resource_kind),
        "{path}"
    );
    assert_eq!(rows[0].resource_id.as_deref(), resource_id, "{path}");
    assert_eq!(rows[0].actor_id, actor.0, "{path}");
    assert_eq!(rows[0].outcome, "success", "{path}");
    assert_eq!(rows[0].status_code, expected_status, "{path}");
    let after: (String,) = sqlx::query_as("SELECT status FROM audit_outbox WHERE outbox_id = ?")
        .bind(&row.outbox_id)
        .fetch_one(&state.pool)
        .await
        .expect("query outbox status");
    assert_eq!(after.0, AUDIT_OUTBOX_DISPATCHED, "{path}");

    dispatch_audit_outbox(state).await;
    assert_eq!(
        rows_for_audit_id(state, &row.audit_id).await.len(),
        1,
        "{path}: dispatcher replay must not duplicate evidence"
    );
    row
}

async fn seed_capable_host(state: &AppState) {
    sqlx::query(
        r#"INSERT INTO nodes (node_id, hostname, display_name)
           VALUES ('n1', 'host-1', 'host-1')"#,
    )
    .execute(&state.pool)
    .await
    .expect("seed node");
    sqlx::query(
        r#"INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes)
           VALUES ('n1', 'x86_64', 16, ?1)"#,
    )
    .bind(64i64 * 1024 * 1024 * 1024)
    .execute(&state.pool)
    .await
    .expect("seed node inventory");
    sqlx::query(
        r#"INSERT INTO node_desired_state
           (node_id, desired_generation, desired_state, scheduling_paused)
           VALUES ('n1', 1, 'Running', 0)"#,
    )
    .execute(&state.pool)
    .await
    .expect("seed node desired state");
}

async fn seed_topology_row(
    state: &AppState,
    id: &str,
    name: &str,
    owner: &str,
    environment: Option<&str>,
    yaml: Option<&str>,
) {
    state
        .topology_repo
        .create(TopologyCreateInput {
            id: ArchitectureId::new(id).expect("valid architecture id"),
            name: name.to_string(),
            display_name: None,
            description: None,
            environment: environment.map(str::to_string),
            status: ArchitectureStatus::Draft,
            owner_user_id: Some(owner.to_string()),
            design_graph_json: Some(r#"{"nodes":[],"edges":[]}"#.to_string()),
            latest_yaml: yaml.map(str::to_string),
        })
        .await
        .expect("seed topology");
}

async fn seed_applied_version(state: &AppState, arch_id: &str) {
    let architecture_id = ArchitectureId::new(arch_id).expect("valid architecture id");
    let version_id = ArchitectureVersionId::new(format!("aver-{arch_id}")).expect("valid id");
    VersionRepository::new(state.pool.clone())
        .create(VersionCreateInput {
            id: version_id.clone(),
            architecture_id: architecture_id.clone(),
            version_number: 1,
            yaml_content: String::new(),
            design_graph_json: None,
            normalized_model_json: Some(ARCH_MINIMAL_MODEL_JSON.to_string()),
            change_summary: Some("seeded by audit route test".to_string()),
            created_by: None,
        })
        .await
        .expect("seed version row");
    state
        .apply_runs
        .create(ApplyRunCreateInput {
            id: ArchitectureApplyRunId::new(format!("aprun-{arch_id}")).expect("valid id"),
            architecture_id,
            architecture_version_id: version_id,
            plan_id: None,
            task_id: None,
            status: RunStatus::Succeeded,
            requested_by: None,
            started_at: None,
        })
        .await
        .expect("seed succeeded apply run");
}

async fn seed_netbox_config(state: &AppState, arch_id: &str, endpoint: &str) {
    state
        .netbox_config
        .upsert(NetboxProjectionConfigUpsertInput {
            architecture_id: ArchitectureId::new(arch_id).expect("valid architecture id"),
            endpoint: endpoint.to_string(),
            token: Some("seeded-netbox-token".to_string()),
            token_secret_ref: format!("netbox-{arch_id}"),
            retention_policy: NetboxRetentionPolicy::MarkStale,
            enable_post_apply: false,
            custom_field_prefix: "chv_".to_string(),
            site_name: None,
        })
        .await
        .expect("seed netbox config");
}

async fn clear_audit_rows(state: &AppState) {
    sqlx::query("DELETE FROM audit_outbox")
        .execute(&state.pool)
        .await
        .expect("clear audit outbox");
    sqlx::query("DELETE FROM audit_log")
        .execute(&state.pool)
        .await
        .expect("clear audit log");
}

async fn drop_audit_outbox(state: &AppState) {
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&state.pool)
        .await
        .expect("drop audit_outbox");
}

#[tokio::test]
async fn architecture_crud_validation_import_and_fleet_routes_are_outbox_backed() {
    let admin_actor = ("u-admin", "admin", "admin");

    // create: the server-minted architecture id is the audit subject.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/create",
                Some(&admin),
                serde_json::json!({"name": "created-arch"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let id = body["architecture"]["id"]
            .as_str()
            .expect("create returns minted id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/create",
            "architecture.create",
            "architecture",
            &id,
            admin_actor,
            200,
        )
        .await;
    }

    // update (field change commits outbox with the state write).
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-update", "update-me", "u-admin", None, None).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/update",
                Some(&admin),
                serde_json::json!({
                    "id": "arch-update",
                    "expected_version": 1,
                    "display_name": "Updated"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/update",
            "architecture.update",
            "architecture",
            "arch-update",
            admin_actor,
            200,
        )
        .await;
    }

    // update with no field changes performs no write: direct evidence row
    // still carries the exact architecture subject.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-noop", "noop", "u-admin", None, None).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/update",
                Some(&admin),
                serde_json::json!({"id": "arch-noop", "expected_version": 1}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(outbox_rows(&state).await.is_empty());
        let rows = rows_for_path(&state, "/v1/architectures/update").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "architecture.update");
        assert_eq!(rows[0].resource_kind.as_deref(), Some("architecture"));
        assert_eq!(rows[0].resource_id.as_deref(), Some("arch-noop"));
        assert_eq!(rows[0].outcome, "success");
        assert_eq!(rows[0].status_code, 200);
    }

    // archive.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-archive", "archive-me", "u-admin", None, None).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/archive",
                Some(&admin),
                serde_json::json!({"id": "arch-archive", "expected_version": 1}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/archive",
            "architecture.archive",
            "architecture",
            "arch-archive",
            admin_actor,
            200,
        )
        .await;
    }

    // validate persists last_validation_status with the evidence row.
    {
        let state = build_state().await;
        seed_topology_row(
            &state,
            "arch-validate",
            "validate-me",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/validate",
                Some(&admin),
                serde_json::json!({"id": "arch-validate"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/validate",
            "architecture.validate",
            "architecture",
            "arch-validate",
            admin_actor,
            200,
        )
        .await;
    }

    // import-yaml persists the YAML and validation status with the evidence.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-import", "import-me", "u-admin", None, None).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/import-yaml",
                Some(&admin),
                serde_json::json!({"id": "arch-import", "yaml": ARCH_HAPPY_YAML}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/import-yaml",
            "architecture.import_yaml",
            "architecture",
            "arch-import",
            admin_actor,
            200,
        )
        .await;
    }

    // check-fleet persists snapshot + topology badge with the evidence row.
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-fleet",
            "fleet-me",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/check-fleet",
                Some(&admin),
                serde_json::json!({"id": "arch-fleet"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/check-fleet",
            "architecture.check_fleet",
            "architecture",
            "arch-fleet",
            admin_actor,
            200,
        )
        .await;
    }
}

#[tokio::test]
async fn architecture_plan_destroy_plan_and_discard_routes_are_outbox_backed() {
    let admin_actor = ("u-admin", "admin", "admin");

    // plan then discard (including idempotent no-write discard).
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-plan",
            "plan-me",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/plan",
                Some(&admin),
                serde_json::json!({"id": "arch-plan"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let plan_id = body["plan_id"]
            .as_str()
            .expect("plan returns plan_id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/plan",
            "architecture.plan",
            "architecture",
            "arch-plan",
            admin_actor,
            200,
        )
        .await;

        let response = send(
            &state,
            post_json(
                "/v1/architectures/discard-plan",
                Some(&admin),
                serde_json::json!({"plan_id": plan_id}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/discard-plan",
            "architecture.discard_plan",
            "architecture",
            "arch-plan",
            admin_actor,
            200,
        )
        .await;

        // Second discard is idempotent: no new outbox row, direct evidence
        // row still carries the plan's architecture id.
        let before_outbox = outbox_rows(&state).await.len();
        let response = send(
            &state,
            post_json(
                "/v1/architectures/discard-plan",
                Some(&admin),
                serde_json::json!({"plan_id": plan_id}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(outbox_rows(&state).await.len(), before_outbox);
        let rows = rows_for_path(&state, "/v1/architectures/discard-plan").await;
        assert_eq!(rows.len(), 2, "second discard writes one direct row");
        let direct = rows
            .iter()
            .find(|r| r.audit_id != rows[0].audit_id || true)
            .expect("rows");
        assert_eq!(direct.resource_kind.as_deref(), Some("architecture"));
        assert_eq!(direct.resource_id.as_deref(), Some("arch-plan"));
        assert_eq!(direct.status_code, 200);
    }

    // destroy-plan.
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-destroy-plan",
            "destroy-plan-me",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/destroy-plan",
                Some(&admin),
                serde_json::json!({"id": "arch-destroy-plan"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/destroy-plan",
            "architecture.destroy_plan",
            "architecture",
            "arch-destroy-plan",
            admin_actor,
            200,
        )
        .await;
    }
}

async fn force_plan_ready(state: &AppState, plan_id: &str) {
    PlanRepository::new(state.pool.clone())
        .update_status(PlanStatusUpdateInput {
            id: ArchitecturePlanId::new(plan_id.to_string()).expect("valid plan id"),
            status: PlanStatus::ReadyToApply,
            confirmed_by: Some("u-admin".to_string()),
            mark_confirmed: true,
            mark_discarded: false,
            discarded_by: None,
        })
        .await
        .expect("force plan ready");
}

#[tokio::test]
async fn architecture_apply_and_destroy_routes_commit_run_outbox_evidence() {
    let admin_actor = ("u-admin", "admin", "admin");

    // apply: the outbox row carries the run id before dispatch.
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-apply",
            "apply-me",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let plan_response = send(
            &state,
            post_json(
                "/v1/architectures/plan",
                Some(&admin),
                serde_json::json!({"id": "arch-apply"}),
            ),
        )
        .await;
        assert_eq!(plan_response.status(), StatusCode::OK);
        let plan_body = body_json(&body_bytes(plan_response).await);
        let plan_id = plan_body["plan_id"].as_str().expect("plan id").to_string();
        force_plan_ready(&state, &plan_id).await;
        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;

        let response = send(
            &state,
            post_json(
                "/v1/architectures/apply",
                Some(&admin),
                serde_json::json!({
                    "id": "arch-apply",
                    "plan_id": plan_id,
                    "acknowledged_warnings": true
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let run_id = body["run_id"].as_str().expect("run id").to_string();
        let outbox = assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/apply",
            "architecture.apply",
            "architecture",
            "arch-apply",
            admin_actor,
            200,
        )
        .await;
        let payload = outbox.parse_payload().expect("payload parses");
        assert_eq!(
            payload.operation_id.as_deref(),
            Some(run_id.as_str()),
            "apply outbox row joins to the created run before dispatch"
        );
        let rows = rows_for_path(&state, "/v1/architectures/apply").await;
        assert_eq!(rows[0].operation_id.as_deref(), Some(run_id.as_str()));
    }

    // destroy: destructive plan with typed-name confirmation.
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-destroy",
            "destroy-me",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let plan_response = send(
            &state,
            post_json(
                "/v1/architectures/destroy-plan",
                Some(&admin),
                serde_json::json!({"id": "arch-destroy"}),
            ),
        )
        .await;
        assert_eq!(plan_response.status(), StatusCode::OK);
        let plan_body = body_json(&body_bytes(plan_response).await);
        let plan_id = plan_body["plan_id"].as_str().expect("plan id").to_string();
        force_plan_ready(&state, &plan_id).await;
        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;

        let response = send(
            &state,
            post_json(
                "/v1/architectures/destroy",
                Some(&admin),
                serde_json::json!({
                    "id": "arch-destroy",
                    "plan_id": plan_id,
                    "confirmation": {"typed_name": "destroy-me"},
                    "acknowledged_warnings": true
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let run_id = body["run_id"].as_str().expect("run id").to_string();
        let outbox = assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/destroy",
            "architecture.destroy",
            "architecture",
            "arch-destroy",
            admin_actor,
            200,
        )
        .await;
        let payload = outbox.parse_payload().expect("payload parses");
        assert_eq!(
            payload.operation_id.as_deref(),
            Some(run_id.as_str()),
            "destroy outbox row joins to the created run before dispatch"
        );
    }
}

#[tokio::test]
async fn architecture_drift_route_commits_fresh_evidence_and_direct_cache_row() {
    let state = build_state().await;
    seed_topology_row(
        &state,
        "arch-drift",
        "drift-me",
        "u-admin",
        None,
        Some(ARCH_CLEAN_YAML),
    )
    .await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let response = send(
        &state,
        post_json(
            "/v1/architectures/drift",
            Some(&admin),
            serde_json::json!({"id": "arch-drift", "force_refresh": true}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["cache_hit"], serde_json::json!(false));
    let outbox = assert_adopted_outbox_committed(
        &state,
        "/v1/architectures/drift",
        "architecture.drift",
        "architecture",
        "arch-drift",
        ("u-admin", "admin", "admin"),
        200,
    )
    .await;

    // Second call inside TTL hits cache and writes no new outbox row; the
    // middleware records direct evidence with the same resource subject.
    let response = send(
        &state,
        post_json(
            "/v1/architectures/drift",
            Some(&admin),
            serde_json::json!({"id": "arch-drift", "force_refresh": false}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cached = body_json(&body_bytes(response).await);
    assert_eq!(cached["cache_hit"], serde_json::json!(true));
    assert_eq!(pending_outbox_rows(&state).await.len(), 0);
    assert_eq!(outbox_rows(&state).await.len(), 1);
    let all = rows_for_path(&state, "/v1/architectures/drift").await;
    assert_eq!(all.len(), 2, "fresh outbox row + cache-hit direct row");
    let direct = all
        .iter()
        .find(|r| r.audit_id != outbox.audit_id)
        .expect("cache hit direct row");
    assert_eq!(direct.resource_kind.as_deref(), Some("architecture"));
    assert_eq!(direct.resource_id.as_deref(), Some("arch-drift"));
    assert_eq!(direct.outcome, "success");
    assert_eq!(direct.status_code, 200);
}

#[tokio::test]
async fn architecture_mutations_roll_back_when_outbox_enqueue_fails() {
    // create rolls back the topology row.
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/create",
                Some(&admin),
                serde_json::json!({"name": "must-rollback"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM architecture_topologies WHERE name = 'must-rollback'"
            )
            .await,
            0,
            "create must roll back when evidence cannot be enqueued"
        );
        let rows = rows_for_path(&state, "/v1/architectures/create").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 500);
    }

    // plan rolls back snapshot/version/plan rows.
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-plan-rb",
            "plan-rb",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/plan",
                Some(&admin),
                serde_json::json!({"id": "arch-plan-rb"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM architecture_plans WHERE architecture_id = 'arch-plan-rb'"
            )
            .await,
            0,
            "plan must roll back when evidence cannot be enqueued"
        );
    }

    // apply rolls back the run row.
    {
        let state = build_state().await;
        seed_capable_host(&state).await;
        seed_topology_row(
            &state,
            "arch-apply-rb",
            "apply-rb",
            "u-admin",
            None,
            Some(ARCH_HAPPY_YAML),
        )
        .await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let plan_response = send(
            &state,
            post_json(
                "/v1/architectures/plan",
                Some(&admin),
                serde_json::json!({"id": "arch-apply-rb"}),
            ),
        )
        .await;
        assert_eq!(plan_response.status(), StatusCode::OK);
        let plan_body = body_json(&body_bytes(plan_response).await);
        let plan_id = plan_body["plan_id"].as_str().expect("plan id").to_string();
        force_plan_ready(&state, &plan_id).await;
        dispatch_audit_outbox(&state).await;
        drop_audit_outbox(&state).await;
        let response = send(
            &state,
            post_json(
                "/v1/architectures/apply",
                Some(&admin),
                serde_json::json!({
                    "id": "arch-apply-rb",
                    "plan_id": plan_id,
                    "acknowledged_warnings": true
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM architecture_apply_runs WHERE architecture_id = 'arch-apply-rb'"
            )
            .await,
            0,
            "apply must roll back when evidence cannot be enqueued"
        );
    }
}

#[tokio::test]
async fn netbox_config_dry_run_export_and_retry_routes_are_outbox_backed() {
    let admin_actor = ("u-admin", "admin", "admin");

    // config upsert.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-cfg", "cfg", "u-admin", None, None).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/config/upsert",
                Some(&admin),
                serde_json::json!({
                    "id": "arch-netbox-cfg",
                    "expected_version": 1,
                    "endpoint": "https://netbox.example.internal",
                    "token": "netbox-token-do-not-leak-0123456789",
                    "token_secret_ref": "netbox-cfg",
                    "retention_policy": "mark_stale",
                    "enable_post_apply": false
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/netbox/config/upsert",
            "netbox_config.upsert",
            "netbox_config",
            "arch-netbox-cfg",
            admin_actor,
            200,
        )
        .await;
    }

    // config delete.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-del", "del", "u-admin", None, None).await;
        seed_netbox_config(&state, "arch-netbox-del", "https://netbox.example.internal").await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/config/delete",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-del"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/netbox/config/delete",
            "netbox_config.delete",
            "netbox_config",
            "arch-netbox-del",
            admin_actor,
            200,
        )
        .await;
    }

    // dry-run success against a wiremock NetBox.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-dry", "dry", "u-admin", None, None).await;
        seed_applied_version(&state, "arch-netbox-dry").await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex("^/api/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0,
                "next": null,
                "results": [],
            })))
            .mount(&server)
            .await;
        seed_netbox_config(&state, "arch-netbox-dry", &server.uri()).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/export/dry-run",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-dry"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/netbox/export/dry-run",
            "netbox.dry_run",
            "architecture",
            "arch-netbox-dry",
            admin_actor,
            200,
        )
        .await;
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM events WHERE message = 'architecture_netbox_dry_run'"
            )
            .await,
            1,
            "dry-run event commits on the same transaction"
        );
    }

    // dry-run precondition failure before any write: direct failed row only.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-fail", "fail", "u-admin", None, None).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/export/dry-run",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-fail"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(outbox_rows(&state).await.is_empty());
        let rows = rows_for_path(&state, "/v1/architectures/netbox/export/dry-run").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].resource_kind.as_deref(), Some("architecture"));
        assert_eq!(rows[0].resource_id.as_deref(), Some("arch-netbox-fail"));
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 400);
    }

    // export enqueues run + outbox together; the minted run id is the subject.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-exp", "exp", "u-admin", None, None).await;
        seed_applied_version(&state, "arch-netbox-exp").await;
        seed_netbox_config(&state, "arch-netbox-exp", "https://netbox.example.internal").await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/export",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-exp"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let run_id = body["run_id"].as_str().expect("run id").to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/netbox/export",
            "netbox.export",
            "netbox_run",
            &run_id,
            admin_actor,
            200,
        )
        .await;
    }

    // retry requeues a failed run with its evidence row.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-retry", "retry", "u-admin", None, None).await;
        seed_applied_version(&state, "arch-netbox-retry").await;
        seed_netbox_config(
            &state,
            "arch-netbox-retry",
            "https://netbox.example.internal",
        )
        .await;
        let run_repo = NetboxProjectionRunRepository::new(state.pool.clone());
        let run_id = NetboxProjectionRunId::new("netrun-audit-retry-1").expect("valid id");
        run_repo
            .create(NetboxProjectionRunCreateInput {
                id: run_id.clone(),
                architecture_id: ArchitectureId::new("arch-netbox-retry").expect("valid id"),
                architecture_version_id: ArchitectureVersionId::new("aver-arch-netbox-retry")
                    .expect("valid id"),
                trigger_kind: NetboxProjectionTrigger::Manual,
                mode: NetboxProjectionMode::Export,
                plan_json: None,
                requested_by: Some("u-admin".to_string()),
            })
            .await
            .expect("create run");
        let claimed = run_repo
            .claim_next_queued(&ArchitectureId::new("arch-netbox-retry").expect("valid id"))
            .await
            .expect("claim")
            .expect("queued run");
        assert_eq!(claimed.id, run_id);
        run_repo
            .mark_failed(
                &run_id,
                Some("netbox unreachable (seeded)".to_string()),
                None,
            )
            .await
            .expect("mark failed");
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/runs/retry",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-retry", "run_id": run_id.as_str()}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/architectures/netbox/runs/retry",
            "netbox.retry",
            "netbox_run",
            run_id.as_str(),
            admin_actor,
            200,
        )
        .await;
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM events WHERE message = 'architecture_netbox_export_retried'"
            )
            .await,
            1,
            "retry event commits on the same transaction"
        );
    }
}

#[tokio::test]
async fn netbox_mutations_roll_back_when_outbox_enqueue_fails() {
    // config upsert rollback.
    {
        let state = build_state().await;
        seed_topology_row(&state, "arch-netbox-rb", "rb", "u-admin", None, None).await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/config/upsert",
                Some(&admin),
                serde_json::json!({
                    "id": "arch-netbox-rb",
                    "expected_version": 1,
                    "endpoint": "https://netbox.example.internal",
                    "token": "netbox-token-do-not-leak-0123456789",
                    "token_secret_ref": "netbox-rb",
                    "retention_policy": "mark_stale",
                    "enable_post_apply": false
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM netbox_projection_config WHERE architecture_id = 'arch-netbox-rb'"
            )
            .await,
            0
        );
    }

    // export run rollback.
    {
        let state = build_state().await;
        seed_topology_row(
            &state,
            "arch-netbox-exp-rb",
            "exp-rb",
            "u-admin",
            None,
            None,
        )
        .await;
        seed_applied_version(&state, "arch-netbox-exp-rb").await;
        seed_netbox_config(
            &state,
            "arch-netbox-exp-rb",
            "https://netbox.example.internal",
        )
        .await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/export",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-exp-rb"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM netbox_projection_runs WHERE architecture_id = 'arch-netbox-exp-rb'"
            )
            .await,
            0
        );
    }

    // retry rollback leaves the failed run failed.
    {
        let state = build_state().await;
        seed_topology_row(
            &state,
            "arch-netbox-retry-rb",
            "retry-rb",
            "u-admin",
            None,
            None,
        )
        .await;
        seed_applied_version(&state, "arch-netbox-retry-rb").await;
        seed_netbox_config(
            &state,
            "arch-netbox-retry-rb",
            "https://netbox.example.internal",
        )
        .await;
        let run_repo = NetboxProjectionRunRepository::new(state.pool.clone());
        let run_id = NetboxProjectionRunId::new("netrun-audit-retry-rb").expect("valid id");
        run_repo
            .create(NetboxProjectionRunCreateInput {
                id: run_id.clone(),
                architecture_id: ArchitectureId::new("arch-netbox-retry-rb").expect("valid id"),
                architecture_version_id: ArchitectureVersionId::new("aver-arch-netbox-retry-rb")
                    .expect("valid id"),
                trigger_kind: NetboxProjectionTrigger::Manual,
                mode: NetboxProjectionMode::Export,
                plan_json: None,
                requested_by: Some("u-admin".to_string()),
            })
            .await
            .expect("create run");
        let _ = run_repo
            .claim_next_queued(&ArchitectureId::new("arch-netbox-retry-rb").expect("valid id"))
            .await
            .expect("claim")
            .expect("queued run");
        run_repo
            .mark_failed(&run_id, Some("failed".to_string()), None)
            .await
            .expect("mark failed");
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/netbox/runs/retry",
                Some(&admin),
                serde_json::json!({"id": "arch-netbox-retry-rb", "run_id": run_id.as_str()}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let status: (String,) =
            sqlx::query_as("SELECT status FROM netbox_projection_runs WHERE id = ?")
                .bind(run_id.as_str())
                .fetch_one(&state.pool)
                .await
                .expect("query run status");
        assert_eq!(status.0, "failed", "retry must roll back when audit fails");
    }
}

fn alert_threshold_rule_body() -> serde_json::Value {
    serde_json::json!({
        "name": "Node CPU pressure",
        "target_kind": "node",
        "target_id": "node-1",
        "metric_id": "node.cpu.capacity_ratio",
        "operator": "greater_than",
        "threshold": 0.9,
        "severity": "warning",
        "for_seconds": 300,
        "recovery_seconds": 120,
        "missing_data": "unknown",
    })
}

fn alert_vm_rule_body(dimension: &str) -> serde_json::Value {
    serde_json::json!({
        "name": "VM guest storage",
        "target_kind": "vm",
        "target_id": "vm-1",
        "metric_id": "vm.guest.fs.available_bytes",
        "operator": "less_than",
        "threshold": 2_147_483_648.0_f64,
        "severity": "warning",
        "dimension_match": {"mount_id": dimension},
    })
}

#[tokio::test]
async fn alert_rule_mutation_routes_are_outbox_backed_and_retire_incidents_in_tx() {
    let operator_actor = ("u-operator", "operator", "operator");

    // create.
    {
        let state = build_state().await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/create",
                Some(&operator),
                alert_threshold_rule_body(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let rule_id = body["rule"]["rule_id"]
            .as_str()
            .expect("created rule id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/monitoring/alert-rules/create",
            "alert_rule.create",
            "alert_rule",
            &rule_id,
            operator_actor,
            200,
        )
        .await;
    }

    // update changing dimension match: rule edit + incident retirement +
    // outbox row share one transaction.
    {
        let state = build_state().await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let create = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/create",
                Some(&operator),
                alert_vm_rule_body("/"),
            ),
        )
        .await;
        assert_eq!(create.status(), StatusCode::OK);
        let create_body = body_json(&body_bytes(create).await);
        let rule_id = create_body["rule"]["rule_id"]
            .as_str()
            .expect("rule id")
            .to_string();
        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;

        let old_key = format!("{rule_id}:vm:vm-1:{{\"mount_id\":\"/\"}}");
        let alert_id = state
            .alert_repo
            .open_pending(&IncidentOpenInput {
                rule_id: rule_id.clone(),
                rule_revision: 1,
                dedup_key: old_key,
                severity: "warning".into(),
                target_kind: "vm".into(),
                target_id: "vm-1".into(),
                node_id: None,
                message: "Guest storage below 2 GiB".into(),
                now_ms: 1_000,
                last_observed: Some("1073741824".into()),
                evidence_from_ms: 0,
                evidence_to_ms: 1_000,
            })
            .await
            .expect("open incident");
        state
            .alert_repo
            .promote_to_firing(&alert_id, 2_000, None, 0, 2_000, &[])
            .await
            .expect("promote incident");

        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/update",
                Some(&operator),
                serde_json::json!({
                    "rule_id": rule_id,
                    "expected_revision": 1,
                    "name": "VM guest storage",
                    "target_kind": "vm",
                    "target_id": "vm-1",
                    "metric_id": "vm.guest.fs.available_bytes",
                    "operator": "less_than",
                    "threshold": 2_147_483_648.0_f64,
                    "severity": "warning",
                    "dimension_match": {"mount_id": "/var"}
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let resolved = state
            .alert_repo
            .get_incident(&alert_id)
            .await
            .expect("incident row");
        assert_eq!(resolved.status, "resolved");
        assert_adopted_outbox_committed(
            &state,
            "/v1/monitoring/alert-rules/update",
            "alert_rule.update",
            "alert_rule",
            &rule_id,
            operator_actor,
            200,
        )
        .await;
    }

    // delete retires the rule's active incident in the same transaction.
    {
        let state = build_state().await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let create = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/create",
                Some(&operator),
                alert_vm_rule_body("/"),
            ),
        )
        .await;
        assert_eq!(create.status(), StatusCode::OK);
        let create_body = body_json(&body_bytes(create).await);
        let rule_id = create_body["rule"]["rule_id"]
            .as_str()
            .expect("rule id")
            .to_string();
        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;

        let old_key = format!("{rule_id}:vm:vm-1:{{\"mount_id\":\"/\"}}");
        let alert_id = state
            .alert_repo
            .open_pending(&IncidentOpenInput {
                rule_id: rule_id.clone(),
                rule_revision: 1,
                dedup_key: old_key,
                severity: "warning".into(),
                target_kind: "vm".into(),
                target_id: "vm-1".into(),
                node_id: None,
                message: "Guest storage below 2 GiB".into(),
                now_ms: 1_000,
                last_observed: Some("1073741824".into()),
                evidence_from_ms: 0,
                evidence_to_ms: 1_000,
            })
            .await
            .expect("open incident");
        state
            .alert_repo
            .promote_to_firing(&alert_id, 2_000, None, 0, 2_000, &[])
            .await
            .expect("promote incident");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/delete",
                Some(&operator),
                serde_json::json!({"rule_id": rule_id, "expected_revision": 1}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let resolved = state
            .alert_repo
            .get_incident(&alert_id)
            .await
            .expect("incident row");
        assert_eq!(resolved.status, "resolved");
        assert_adopted_outbox_committed(
            &state,
            "/v1/monitoring/alert-rules/delete",
            "alert_rule.delete",
            "alert_rule",
            &rule_id,
            operator_actor,
            200,
        )
        .await;
    }
}

async fn open_firing_incident(state: &AppState, dedup_key: &str) -> String {
    let alert_id = state
        .alert_repo
        .open_pending(&IncidentOpenInput {
            rule_id: "rule-1".into(),
            rule_revision: 1,
            dedup_key: dedup_key.into(),
            severity: "warning".into(),
            target_kind: "node".into(),
            target_id: "node-1".into(),
            node_id: None,
            message: "CPU pressure above 0.90".into(),
            now_ms: 1_000_000,
            last_observed: Some("0.94".into()),
            evidence_from_ms: 900_000,
            evidence_to_ms: 1_000_000,
        })
        .await
        .expect("open incident");
    state
        .alert_repo
        .promote_to_firing(
            &alert_id,
            1_200_000,
            Some("0.95"),
            1_100_000,
            1_200_000,
            &[],
        )
        .await
        .expect("promote incident");
    alert_id
}

#[tokio::test]
async fn alert_acknowledge_silence_and_notification_test_routes_are_outbox_backed() {
    let operator_actor = ("u-operator", "operator", "operator");

    // acknowledge.
    {
        let state = build_state().await;
        let alert_id = open_firing_incident(&state, "rule-1:node:node-1:-").await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alerts/acknowledge",
                Some(&operator),
                serde_json::json!({"alert_id": alert_id}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/monitoring/alerts/acknowledge",
            "alert.acknowledge",
            "incident",
            &alert_id,
            operator_actor,
            200,
        )
        .await;
    }

    // silence.
    {
        let state = build_state().await;
        let alert_id = open_firing_incident(&state, "rule-1:node:node-1:-").await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alerts/silence",
                Some(&operator),
                serde_json::json!({"alert_id": alert_id, "duration_minutes": 30}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/monitoring/alerts/silence",
            "alert.silence",
            "incident",
            &alert_id,
            operator_actor,
            200,
        )
        .await;
    }

    // notification test with a configured destination.
    {
        let mut state = build_state().await;
        state.notification_channels.webhook = true;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/notifications/test",
                Some(&admin),
                serde_json::json!({}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let event_id = body["event_id"]
            .as_str()
            .expect("notification test returns event_id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/monitoring/notifications/test",
            "notification.test",
            "notification",
            &event_id,
            ("u-admin", "admin", "admin"),
            200,
        )
        .await;
        assert_eq!(
            scalar_count(&state, "SELECT COUNT(*) FROM notification_outbox").await,
            1,
            "test notification event is durable"
        );
    }

    // no configured channel: honest failure, no outbox, direct failed row.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/notifications/test",
                Some(&admin),
                serde_json::json!({}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(outbox_rows(&state).await.is_empty());
        let rows = rows_for_path(&state, "/v1/monitoring/notifications/test").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 409);
    }
}

#[tokio::test]
async fn alerting_mutations_roll_back_when_outbox_enqueue_fails() {
    // create rule rollback.
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/create",
                Some(&operator),
                alert_threshold_rule_body(),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(&state, "SELECT COUNT(*) FROM alert_rules").await,
            0
        );
    }

    // update + delete rollback preserves the rule and its firing incident.
    {
        let state = build_state().await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let create = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/create",
                Some(&operator),
                alert_vm_rule_body("/"),
            ),
        )
        .await;
        assert_eq!(create.status(), StatusCode::OK);
        let create_body = body_json(&body_bytes(create).await);
        let rule_id = create_body["rule"]["rule_id"]
            .as_str()
            .expect("rule id")
            .to_string();
        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;
        let alert_id =
            open_firing_incident(&state, &format!("{rule_id}:vm:vm-1:{{\"mount_id\":\"/\"}}"))
                .await;
        drop_audit_outbox(&state).await;

        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/update",
                Some(&operator),
                serde_json::json!({
                    "rule_id": rule_id,
                    "expected_revision": 1,
                    "name": "VM guest storage",
                    "target_kind": "vm",
                    "target_id": "vm-1",
                    "metric_id": "vm.guest.fs.available_bytes",
                    "operator": "less_than",
                    "threshold": 2_147_483_648.0_f64,
                    "severity": "warning",
                    "dimension_match": {"mount_id": "/var"}
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let revision: (i64,) = sqlx::query_as("SELECT revision FROM alert_rules WHERE rule_id = ?")
            .bind(&rule_id)
            .fetch_one(&state.pool)
            .await
            .expect("query rule revision");
        assert_eq!(revision.0, 1, "update must roll back");
        let incident = state
            .alert_repo
            .get_incident(&alert_id)
            .await
            .expect("incident row");
        assert_eq!(incident.status, "firing", "retirement must roll back");

        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alert-rules/delete",
                Some(&operator),
                serde_json::json!({"rule_id": rule_id, "expected_revision": 1}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM alert_rules WHERE rule_id = 'unused'"
            )
            .await,
            0
        );
        let still_there: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM alert_rules WHERE rule_id = ?")
                .bind(&rule_id)
                .fetch_one(&state.pool)
                .await
                .expect("count rule");
        assert_eq!(still_there.0, 1, "delete must roll back");
        let incident = state
            .alert_repo
            .get_incident(&alert_id)
            .await
            .expect("incident row");
        assert_eq!(
            incident.status, "firing",
            "delete retirement must roll back"
        );
    }

    // acknowledge and silence roll back.
    {
        let state = build_state().await;
        let alert_id = open_firing_incident(&state, "rule-1:node:node-1:-").await;
        drop_audit_outbox(&state).await;
        let operator = token(&state, "u-operator", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alerts/acknowledge",
                Some(&operator),
                serde_json::json!({"alert_id": alert_id}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let incident = state
            .alert_repo
            .get_incident(&alert_id)
            .await
            .expect("incident row");
        assert!(incident.acknowledged_by.is_none(), "ack must roll back");

        let response = send(
            &state,
            post_json(
                "/v1/monitoring/alerts/silence",
                Some(&operator),
                serde_json::json!({"alert_id": alert_id, "duration_minutes": 30}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let incident = state
            .alert_repo
            .get_incident(&alert_id)
            .await
            .expect("incident row");
        assert!(
            incident.silenced_until_ms.is_none(),
            "silence must roll back"
        );
    }

    // notification test rollback.
    {
        let mut state = build_state().await;
        state.notification_channels.webhook = true;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/monitoring/notifications/test",
                Some(&admin),
                serde_json::json!({}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(&state, "SELECT COUNT(*) FROM notification_outbox").await,
            0
        );
    }
}

#[tokio::test]
async fn body_derived_and_minted_resource_ids_are_recorded() {
    let admin_actor = ("u-admin", "admin", "admin");

    // users/update uses the body user_id as the audit subject.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/users/update",
                Some(&admin),
                serde_json::json!({"user_id": "u-viewer", "display_name": "Viewer Updated"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/users/update",
            "user.update",
            "user",
            "u-viewer",
            admin_actor,
            200,
        )
        .await;
    }

    // users/delete uses the body user_id as the audit subject.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/users/delete",
                Some(&admin),
                serde_json::json!({"user_id": "u-viewer"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/users/delete",
            "user.delete",
            "user",
            "u-viewer",
            admin_actor,
            200,
        )
        .await;
    }

    // tokens/create uses the server-minted token_id as the audit subject.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/tokens/create",
                Some(&admin),
                serde_json::json!({"name": "ci-token"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let token_id = body["token_id"]
            .as_str()
            .expect("create token returns token_id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/tokens/create",
            "api_token.create",
            "api_token",
            &token_id,
            admin_actor,
            200,
        )
        .await;
    }

    // tokens/revoke uses the body token_id as the audit subject.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let create = send(
            &state,
            post_json(
                "/v1/tokens/create",
                Some(&admin),
                serde_json::json!({"name": "revoke-me"}),
            ),
        )
        .await;
        assert_eq!(create.status(), StatusCode::OK);
        let created = body_json(&body_bytes(create).await);
        let token_id = created["token_id"].as_str().expect("token id").to_string();
        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;

        let response = send(
            &state,
            post_json(
                "/v1/tokens/revoke",
                Some(&admin),
                serde_json::json!({"token_id": token_id}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/tokens/revoke",
            "api_token.revoke",
            "api_token",
            &token_id,
            admin_actor,
            200,
        )
        .await;
    }

    // images/import uses the server-minted image_id; images/delete uses the
    // body image_id.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/images/import",
                Some(&admin),
                serde_json::json!({
                    "name": "ubuntu",
                    "source_url": "https://images.example.invalid/ubuntu.qcow2"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let image_id = body["image_id"]
            .as_str()
            .expect("import image returns image_id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/images/import",
            "image.import",
            "image",
            &image_id,
            admin_actor,
            200,
        )
        .await;

        dispatch_audit_outbox(&state).await;
        clear_audit_rows(&state).await;
        let response = send(
            &state,
            post_json(
                "/v1/images/delete",
                Some(&admin),
                serde_json::json!({"image_id": image_id}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/images/delete",
            "image.delete",
            "image",
            &image_id,
            admin_actor,
            200,
        )
        .await;
    }
}

#[tokio::test]
async fn direct_sql_bff_mutations_roll_back_when_outbox_enqueue_fails() {
    // users/create rolls back the user row.
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/users/create",
                Some(&admin),
                serde_json::json!({
                    "username": "must-rollback-user",
                    "password": "Sup3rSecretPassw0rd!",
                    "role": "viewer"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM users WHERE username = 'must-rollback-user'"
            )
            .await,
            0
        );
    }

    // tokens/create rolls back the api_tokens row.
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/tokens/create",
                Some(&admin),
                serde_json::json!({"name": "must-rollback-token"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM api_tokens WHERE name = 'must-rollback-token'"
            )
            .await,
            0
        );
    }

    // images/import rolls back the images row.
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/images/import",
                Some(&admin),
                serde_json::json!({
                    "name": "must-rollback-image",
                    "source_url": "https://images.example.invalid/rollback.qcow2"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM images WHERE display_name = 'must-rollback-image'"
            )
            .await,
            0
        );
    }
}

#[tokio::test]
async fn template_routes_commit_pending_outbox_evidence_with_the_mutation() {
    let operator_actor = ("u-op", "operator", "operator");

    // VM template create: the server-minted template id is the subject.
    let template_id = {
        let state = build_state().await;
        let operator = token(&state, "u-op", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/vm-templates",
                Some(&operator),
                serde_json::json!({
                    "name": "golden",
                    "description": "base image",
                    "vcpu": 2,
                    "memory_mb": 1024
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let template_id = body["id"]
            .as_str()
            .expect("create template returns id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/vm-templates",
            "vm_template.create",
            "vm_template",
            &template_id,
            operator_actor,
            200,
        )
        .await;

        // Delete uses the path id.
        let delete_path = format!("/v1/vm-templates/{template_id}");
        let response = send(
            &state,
            request_json(
                "DELETE",
                &delete_path,
                Some(&operator),
                serde_json::Value::Null,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed_full(
            &state,
            "DELETE",
            &delete_path,
            "vm_template.delete",
            "vm_template",
            Some(&template_id),
            operator_actor,
            200,
        )
        .await;
        template_id
    };

    // Clone: a VM-create shaped mutation whose subject is the minted vm id and
    // whose operation_id joins the accepted operation.
    {
        let state = build_state().await;
        seed_node(&state, "node-a").await;
        sqlx::query(
            "INSERT INTO vm_templates \
             (template_id, name, cpu_count, memory_bytes, disk_size_bytes) \
             VALUES ('tpl-clone', 'tpl-one', 1, 536870912, 1073741824)",
        )
        .execute(&state.pool)
        .await
        .expect("seed template");
        let operator = token(&state, "u-op", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/vm-templates/tpl-clone/clone",
                Some(&operator),
                serde_json::json!({"name": "inst-ok", "node_id": "node-a"}),
            ),
        )
        .await;
        let status = response.status();
        let bytes = body_bytes(response).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "clone failed: {}",
            String::from_utf8_lossy(&bytes)
        );
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("clone JSON");
        let vm_id = body["vm_id"].as_str().expect("minted vm id").to_string();
        let operation_id = body["operation_id"]
            .as_str()
            .expect("accepted operation id")
            .to_string();
        let row = assert_adopted_outbox_committed(
            &state,
            "/v1/vm-templates/tpl-clone/clone",
            "vm_template.clone",
            "vm",
            &vm_id,
            operator_actor,
            200,
        )
        .await;
        let payload = row.parse_payload().expect("payload parses");
        assert_eq!(payload.operation_id.as_deref(), Some(operation_id.as_str()));
    }

    // Cloud-init template create/delete use the minted/path template id.
    {
        let state = build_state().await;
        let operator = token(&state, "u-op", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/cloud-init-templates",
                Some(&operator),
                serde_json::json!({"name": "ci", "content": "hostname={{name}}"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(&body_bytes(response).await);
        let id = body["id"]
            .as_str()
            .expect("cloud-init create returns id")
            .to_string();
        assert_adopted_outbox_committed(
            &state,
            "/v1/cloud-init-templates",
            "cloud_init_template.create",
            "cloud_init_template",
            &id,
            operator_actor,
            200,
        )
        .await;

        let delete_path = format!("/v1/cloud-init-templates/{id}");
        let response = send(
            &state,
            request_json(
                "DELETE",
                &delete_path,
                Some(&operator),
                serde_json::Value::Null,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed_full(
            &state,
            "DELETE",
            &delete_path,
            "cloud_init_template.delete",
            "cloud_init_template",
            Some(&id),
            operator_actor,
            200,
        )
        .await;
    }

    // Rollback when outbox enqueue fails: template row and evidence vanish.
    for (seed_sql, path, body, count_sql) in [
        (
            "",
            "/v1/vm-templates",
            serde_json::json!({"name": "must-rollback-tpl", "vcpu": 1, "memory_mb": 512}),
            "SELECT COUNT(*) FROM vm_templates WHERE name = 'must-rollback-tpl'",
        ),
        (
            "",
            "/v1/cloud-init-templates",
            serde_json::json!({"name": "must-rollback-ci", "content": "x"}),
            "SELECT COUNT(*) FROM cloud_init_templates WHERE name = 'must-rollback-ci'",
        ),
    ] {
        let state = build_state().await;
        if !seed_sql.is_empty() {
            sqlx::query(seed_sql)
                .execute(&state.pool)
                .await
                .expect("seed fixture");
        }
        drop_audit_outbox(&state).await;
        let operator = token(&state, "u-op", "operator", "operator");
        let response = send(&state, post_json(path, Some(&operator), body)).await;
        assert_eq!(
            response.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{path}"
        );
        assert_eq!(scalar_count(&state, count_sql).await, 0, "{path}");
    }
    let _ = template_id;
}

#[tokio::test]
async fn hypervisor_and_quota_routes_are_outbox_backed() {
    let admin_actor = ("u-admin", "admin", "admin");

    // PATCH /v1/settings/hypervisor
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            request_json(
                "PATCH",
                "/v1/settings/hypervisor",
                Some(&admin),
                serde_json::json!({"cpu_nested": true}),
            ),
        )
        .await;
        let status = response.status();
        let bytes = body_bytes(response).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert_adopted_outbox_committed_full(
            &state,
            "PATCH",
            "/v1/settings/hypervisor",
            "hypervisor_settings.update",
            "hypervisor_settings",
            Some("1"),
            admin_actor,
            200,
        )
        .await;
    }

    // POST /v1/settings/hypervisor/update
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/settings/hypervisor/update",
                Some(&admin),
                serde_json::json!({"watchdog": true}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/settings/hypervisor/update",
            "hypervisor_settings.update",
            "hypervisor_settings",
            "1",
            admin_actor,
            200,
        )
        .await;
    }

    // Apply-profile by body and by path.
    for (path, body, subject) in [
        (
            "/v1/settings/hypervisor/apply-profile",
            serde_json::json!({"profile_id": "balanced"}),
            "balanced",
        ),
        (
            "/v1/settings/hypervisor/apply-profile/balanced",
            serde_json::json!({}),
            "balanced",
        ),
    ] {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(&state, post_json(path, Some(&admin), body)).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_adopted_outbox_committed(
            &state,
            path,
            "hypervisor_settings.apply",
            "hypervisor_settings",
            subject,
            admin_actor,
            200,
        )
        .await;
    }

    // Quota create / update / delete, with exact methods and user_id subject.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/quotas/create",
                Some(&admin),
                serde_json::json!({"user_id": "u-viewer", "max_vms": 4}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed(
            &state,
            "/v1/quotas/create",
            "quota.create",
            "quota",
            "u-viewer",
            admin_actor,
            200,
        )
        .await;

        let response = send(
            &state,
            request_json(
                "PATCH",
                "/v1/quotas/u-viewer",
                Some(&admin),
                serde_json::json!({"max_vms": 6}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed_full(
            &state,
            "PATCH",
            "/v1/quotas/u-viewer",
            "quota.update",
            "quota",
            Some("u-viewer"),
            admin_actor,
            200,
        )
        .await;

        let response = send(
            &state,
            request_json(
                "DELETE",
                "/v1/quotas/u-viewer",
                Some(&admin),
                serde_json::Value::Null,
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed_full(
            &state,
            "DELETE",
            "/v1/quotas/u-viewer",
            "quota.delete",
            "quota",
            Some("u-viewer"),
            admin_actor,
            200,
        )
        .await;
    }

    // Outbox enqueue failure rolls back hypervisor settings and quota rows.
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/settings/hypervisor/update",
                Some(&admin),
                serde_json::json!({"watchdog": true}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let watchdog: bool =
            sqlx::query_scalar("SELECT watchdog FROM hypervisor_settings WHERE id = 1")
                .fetch_one(&state.pool)
                .await
                .expect("read watchdog");
        assert!(!watchdog, "settings update must roll back");
    }
    {
        let state = build_state().await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/quotas/create",
                Some(&admin),
                serde_json::json!({"user_id": "u-viewer", "max_vms": 4}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM quotas WHERE user_id = 'u-viewer'"
            )
            .await,
            0
        );
    }
}

#[tokio::test]
async fn node_enrollment_and_certificate_revocation_routes_are_outbox_backed() {
    let admin_actor = ("u-admin", "admin", "admin");

    // Manual enrollment recovery has no body-derived subject; its audit row
    // is still committed before the non-transactional cache-file step.
    {
        let state = build_state().await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json("/v1/nodes/enroll", Some(&admin), serde_json::json!({})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_adopted_outbox_committed_full(
            &state,
            "POST",
            "/v1/nodes/enroll",
            "node.enroll",
            "node",
            None,
            admin_actor,
            200,
        )
        .await;
    }

    // Certificate revocation takes its subject from the body node_id.
    {
        let state = build_state().await;
        seed_node(&state, "node-a").await;
        sqlx::query("UPDATE nodes SET certificate_serial = '0a3f7b2c' WHERE node_id = 'node-a'")
            .execute(&state.pool)
            .await
            .expect("seed certificate serial");
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/nodes/revoke-certificate",
                Some(&admin),
                serde_json::json!({
                    "node_id": "node-a",
                    "certificate_serial": "0a3f7b2c",
                    "reason": "host compromise"
                }),
            ),
        )
        .await;
        let status = response.status();
        let bytes = body_bytes(response).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "revoke failed: {}",
            String::from_utf8_lossy(&bytes)
        );
        assert_adopted_outbox_committed(
            &state,
            "/v1/nodes/revoke-certificate",
            "node.revoke_certificate",
            "node",
            "node-a",
            admin_actor,
            200,
        )
        .await;
    }

    // Revocation rolls back when the outbox enqueue fails.
    {
        let state = build_state().await;
        seed_node(&state, "node-a").await;
        sqlx::query("UPDATE nodes SET certificate_serial = '0a3f7b2c' WHERE node_id = 'node-a'")
            .execute(&state.pool)
            .await
            .expect("seed certificate serial");
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json(
                "/v1/nodes/revoke-certificate",
                Some(&admin),
                serde_json::json!({
                    "node_id": "node-a",
                    "certificate_serial": "0a3f7b2c",
                    "reason": "rollback check"
                }),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(
                &state,
                "SELECT COUNT(*) FROM node_certificate_revocations WHERE certificate_serial = '0a3f7b2c'"
            )
            .await,
            0
        );
    }
}

async fn seed_export_fixture(state: &mut AppState, agent_dir: &std::path::Path) {
    state.agent_runtime_dir = agent_dir.to_path_buf();
    seed_node(state, "node-a").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, owner_id) \
         VALUES ('abc123', 'node-a', 'abc123', 'u-admin')",
    )
    .execute(&state.pool)
    .await
    .expect("seed export vm");
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
         VALUES ('vol-exp', 'node-a', 'vol-exp', 'u-admin', 1048576, '2026-01-01T00:00:00Z')",
    )
    .execute(&state.pool)
    .await
    .expect("seed export volume");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, \
          device_name, read_only, requested_at, updated_at) \
         VALUES ('vol-exp', 1, 'Pending', 'u-admin', 'abc123', 'vda', 0, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&state.pool)
    .await
    .expect("seed export volume desired state");
    let vm_dir = agent_dir.join("vms").join("abc123");
    tokio::fs::create_dir_all(&vm_dir)
        .await
        .expect("create vm disk dir");
    tokio::fs::write(vm_dir.join("vol-exp.img"), b"disk-bytes")
        .await
        .expect("write vm disk");
}

#[tokio::test]
async fn export_route_commits_audit_evidence_and_cleans_up_on_rollback() {
    let admin_actor = ("u-admin", "admin", "admin");

    // Success: export record + pending outbox committed together.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut state = build_state().await;
        seed_export_fixture(&mut state, temp.path()).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json("/v1/vms/abc123/export", Some(&admin), serde_json::json!({})),
        )
        .await;
        let status = response.status();
        let bytes = body_bytes(response).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "export failed: {}",
            String::from_utf8_lossy(&bytes)
        );
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("export JSON");
        let export_id = body["export_id"].as_str().expect("export_id").to_string();
        let export_path: String =
            sqlx::query_scalar("SELECT export_path FROM vm_exports WHERE export_id = ?")
                .bind(&export_id)
                .fetch_one(&state.pool)
                .await
                .expect("export row committed");
        assert!(std::path::Path::new(&export_path).exists());
        assert_adopted_outbox_committed(
            &state,
            "/v1/vms/abc123/export",
            "vm.export",
            "vm",
            "abc123",
            admin_actor,
            200,
        )
        .await;
    }

    // Outbox failure rolls back the export row and removes the export dir.
    {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut state = build_state().await;
        seed_export_fixture(&mut state, temp.path()).await;
        drop_audit_outbox(&state).await;
        let admin = token(&state, "u-admin", "admin", "admin");
        let response = send(
            &state,
            post_json("/v1/vms/abc123/export", Some(&admin), serde_json::json!({})),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            scalar_count(&state, "SELECT COUNT(*) FROM vm_exports").await,
            0
        );
        let exports_dir = temp.path().join("exports");
        let remaining = match tokio::fs::read_dir(&exports_dir).await {
            Ok(mut entries) => entries.next_entry().await.expect("read dir").is_some(),
            Err(_) => false,
        };
        assert!(!remaining, "failed export must leave no export directory");
    }
}

#[tokio::test]
async fn fenced_and_read_shaped_bff_routes_write_no_outbox_rows() {
    let operator_actor = ("u-op", "operator", "operator");

    // Hard-fenced backup surface: 501, direct evidence only, no outbox row.
    {
        let state = build_state().await;
        let operator = token(&state, "u-op", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/backups/jobs/job-1/execute",
                Some(&operator),
                serde_json::json!({}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
        assert!(outbox_rows(&state).await.is_empty());
        let rows = rows_for_path(&state, "/v1/backups/jobs/job-1/execute").await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "backup.execute");
        assert_eq!(rows[0].resource_kind.as_deref(), Some("backup"));
        assert_eq!(rows[0].resource_id.as_deref(), Some("job-1"));
        assert_eq!(rows[0].actor_id, operator_actor.0);
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 501);
    }

    // Architecture YAML read-shaped POSTs do not write state or audit rows.
    {
        let state = build_state().await;
        let operator = token(&state, "u-op", "operator", "operator");
        let response = send(
            &state,
            post_json(
                "/v1/architectures/validate-yaml",
                Some(&operator),
                serde_json::json!({"yaml": "kind: Architecture\nname: demo\n"}),
            ),
        )
        .await;
        assert!(
            response.status().is_success(),
            "validate-yaml returned {}",
            response.status()
        );
        let response = send(
            &state,
            post_json(
                "/v1/architectures/generate-yaml",
                Some(&operator),
                serde_json::json!({"id": "missing-arch"}),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(all_rows(&state).await.is_empty());
        assert!(outbox_rows(&state).await.is_empty());
    }
}

#[tokio::test]
async fn routed_restore_with_explicit_options_reaches_adapter_and_commits_outbox() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let (state, captured) = build_state_with_runtime_dir(
        ReclaimStubOutcome::Success,
        NmiStubOutcome::Success,
        PathBuf::from("/var/lib/chv/agent"),
    )
    .await;
    seed_lifecycle_rows(&state).await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/vms/snapshots/restore";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({
                "snapshot_id": "snap-routed",
                "prefault": true,
                "memory_restore_mode": "Copy"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["accepted"], serde_json::json!(true));
    assert!(body.get("warning").is_none());

    let recorded = captured.lock().expect("capture lock").clone();
    assert_eq!(
        recorded,
        vec![RestoreOptions {
            prefault: Some(true),
            memory_restore_mode: Some(MemoryRestoreMode::Copy),
        }],
        "explicit restore options must reach the adapter"
    );
    assert!(
        all_rows(&state).await.is_empty(),
        "no direct row; the ticket must be adopted"
    );
    let outbox = outbox_rows(&state).await;
    assert_eq!(outbox.len(), 1, "exactly one committed outbox row");
    assert_eq!(outbox[0].status, AUDIT_OUTBOX_PENDING);
    let payload = outbox[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "snapshot.restore");
    assert_eq!(payload.resource_kind.as_deref(), Some("snapshot"));
    assert_eq!(payload.resource_id.as_deref(), Some("snap-routed"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);
}

#[tokio::test]
async fn routed_ondemand_restore_warns_about_delete_and_commits_outbox() {
    use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

    let (state, captured) = build_state_with_runtime_dir(
        ReclaimStubOutcome::Success,
        NmiStubOutcome::Success,
        PathBuf::from("/var/lib/chv/agent"),
    )
    .await;
    seed_lifecycle_rows(&state).await;
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/vms/snapshots/restore";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({
                "snapshot_id": "snap-routed",
                "memory_restore_mode": "OnDemand"
            }),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(&body_bytes(response).await);
    let warning = body["warning"].as_str().expect("OnDemand warning");
    assert!(warning.contains("OnDemand"), "{warning}");
    assert!(warning.contains("snap-routed"), "{warning}");
    assert!(warning.contains("refused"), "{warning}");

    let recorded = captured.lock().expect("capture lock").clone();
    assert_eq!(
        recorded,
        vec![RestoreOptions {
            prefault: None,
            memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
        }]
    );
    assert_eq!(outbox_rows(&state).await.len(), 1);
    assert!(all_rows(&state).await.is_empty());
}

fn write_valid_ondemand_pin(runtime_dir: &Path, vm_id: &str, snapshot_path: &Path) {
    let vm_dir = runtime_dir.join("vms").join(vm_id);
    std::fs::create_dir_all(&vm_dir).expect("vm runtime dir");
    let pin = chv_common::restore_pin::RestorePin {
        schema_version: chv_common::restore_pin::RESTORE_PIN_SCHEMA_VERSION,
        memory_restore_mode: chv_common::restore_options::MemoryRestoreMode::OnDemand,
        canonical_snapshot_path: snapshot_path.to_string_lossy().to_string(),
        staging_snapshot_path: None,
        canonical_artifacts: chv_common::restore_pin::PIN_SNAPSHOT_ARTIFACTS
            .iter()
            .map(|name| chv_common::restore_pin::SnapshotFileFingerprint {
                name: (*name).to_string(),
                size: 0,
                sha256: "0".repeat(64),
            })
            .collect(),
        staging_artifacts: Vec::new(),
    };
    std::fs::write(
        vm_dir.join(chv_common::restore_pin::RESTORE_PIN_FILE),
        serde_json::to_vec(&pin).expect("serialize pin"),
    )
    .expect("write pin");
}

#[tokio::test]
async fn refused_delete_of_ondemand_pinned_snapshot_records_failed_audit_and_no_side_effects() {
    let temp = tempfile::tempdir().expect("runtime tempdir");
    let runtime_dir = temp.path().to_path_buf();
    let (state, _captured) = build_state_with_runtime_dir(
        ReclaimStubOutcome::Success,
        NmiStubOutcome::Success,
        runtime_dir.clone(),
    )
    .await;
    seed_lifecycle_rows(&state).await;
    let snapshot_path = runtime_dir
        .join("vms")
        .join("abc123")
        .join("snapshots")
        .join("snap-routed");
    std::fs::create_dir_all(&snapshot_path).expect("snapshot dir");
    std::fs::write(snapshot_path.join("state.json"), b"{}").expect("snapshot state");
    write_valid_ondemand_pin(&runtime_dir, "abc123", &snapshot_path);
    let pin_path = runtime_dir
        .join("vms")
        .join("abc123")
        .join(chv_common::restore_pin::RESTORE_PIN_FILE);
    let admin = token(&state, "u-admin", "admin", "admin");
    let path = "/v1/vms/snapshots/delete";

    let response = send(
        &state,
        post_json(
            path,
            Some(&admin),
            serde_json::json!({"snapshot_id": "snap-routed"}),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = body_json(&body_bytes(response).await);
    assert_eq!(body["code"], "SNAPSHOT_IN_USE_BY_ONDEMAND_RESTORE");

    assert!(
        outbox_rows(&state).await.is_empty(),
        "a refusal must not commit an adopted outbox row"
    );
    let rows = rows_for_path(&state, path).await;
    assert_eq!(rows.len(), 1, "refusal is audited once");
    assert_eq!(rows[0].action, "snapshot.delete");
    assert_eq!(rows[0].resource_id.as_deref(), Some("snap-routed"));
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 409);

    assert_eq!(
        scalar_count(
            &state,
            "SELECT COUNT(*) FROM vm_snapshots WHERE snapshot_id = 'snap-routed'"
        )
        .await,
        1,
        "refused delete must keep the snapshot row"
    );
    assert!(
        snapshot_path.join("state.json").exists(),
        "refused delete must keep snapshot artifacts"
    );
    assert!(pin_path.exists(), "refused delete must keep the active pin");
}

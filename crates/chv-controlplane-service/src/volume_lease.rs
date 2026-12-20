//! gRPC-facing volume lease authority (D-CL1, E07.3/E07.4).
//!
//! This module is the only place an agent can obtain a write grant. The store
//! ([`chv_controlplane_store::VolumeLeaseRepository`]) owns the transaction;
//! this layer validates wire input, supplies the clock, maps typed refusals to
//! the contract's gRPC codes, and logs the authority decision.
//!
//! Enforcement in the other layers is landed, not pending here:
//! * stord compares and writes the export-side witness and refuses a grant
//!   behind a higher witness epoch (`NFS_LEASE_FENCED`);
//! * the agent acquires before every class-`nfs` open, releases after a
//!   confirmed close, and pauses attached VMs after a failed renewal;
//! * volume destroy is gated on the live claim in three layers: the BFF
//!   accept route inside the `Deleting` tombstone transaction, the
//!   orchestrator's dispatch re-check, and the agent's fail-closed release
//!   confirmation (CP release accepted, no local live open remains, no cached
//!   hint survives). The tombstone (`desired_status = 'Deleting'`) also
//!   refuses any new acquisition in the same store transaction as the grant;
//! * attach acquires the write lease before opening the volume and detach
//!   closes then releases that same epoch, so a conflicting live writer is
//!   refused before the volume is opened;
//! * the admin-only force-release route clears only `suspect`/`fenced` rows
//!   with holder/epoch/second-confirmation evidence; healthy live rows refuse.
//!
//! Activation of a prepared handoff is intentionally absent from this agent
//! RPC surface: it is a control-plane-internal store operation for the E09
//! orchestrator once it has verified the source stopped. A destination must
//! never be able to self-declare that its source is down.

use crate::error::{ControlPlaneServiceError, LeaseRefusalClass};
use async_trait::async_trait;
use chv_common::now_unix_ms;
use chv_controlplane_store::{
    Lease, LeasePurpose, LeaseState, VolumeLeaseError, VolumeLeaseRepository,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};
use control_plane_node_api::control_plane_node_api as proto;

/// Upper bound for the agent-supplied violation `kind`, in UTF-8 bytes.
const VIOLATION_KIND_MAX_BYTES: usize = 64;
/// Upper bound for the agent-supplied violation `reason`, in UTF-8 bytes.
const VIOLATION_REASON_MAX_BYTES: usize = 512;

#[async_trait]
pub trait VolumeLeaseService: Send + Sync {
    async fn acquire_volume_lease(
        &self,
        request: proto::AcquireVolumeLeaseRequest,
    ) -> Result<proto::AcquireVolumeLeaseResponse, ControlPlaneServiceError>;

    async fn renew_volume_lease(
        &self,
        request: proto::RenewVolumeLeaseRequest,
    ) -> Result<proto::RenewVolumeLeaseResponse, ControlPlaneServiceError>;

    async fn release_volume_lease(
        &self,
        request: proto::ReleaseVolumeLeaseRequest,
    ) -> Result<proto::ReleaseVolumeLeaseResponse, ControlPlaneServiceError>;

    async fn get_volume_lease(
        &self,
        request: proto::GetVolumeLeaseRequest,
    ) -> Result<proto::GetVolumeLeaseResponse, ControlPlaneServiceError>;

    async fn report_volume_lease_violation(
        &self,
        request: proto::ReportVolumeLeaseViolationRequest,
    ) -> Result<proto::ReportVolumeLeaseViolationResponse, ControlPlaneServiceError>;
}

#[derive(Clone)]
pub struct VolumeLeaseServiceImplementation {
    lease_repo: VolumeLeaseRepository,
}

impl VolumeLeaseServiceImplementation {
    pub fn new(lease_repo: VolumeLeaseRepository) -> Self {
        Self { lease_repo }
    }

    fn volume_id(raw: &str) -> Result<ResourceId, ControlPlaneServiceError> {
        ResourceId::new(raw.to_string())
            .map_err(|error| ControlPlaneServiceError::InvalidArgument(error.to_string()))
    }

    fn node_id(raw: &str) -> Result<NodeId, ControlPlaneServiceError> {
        NodeId::new(raw.to_string())
            .map_err(|error| ControlPlaneServiceError::InvalidArgument(error.to_string()))
    }

    fn purpose(raw: i32) -> Result<LeasePurpose, ControlPlaneServiceError> {
        match proto::VolumeLeasePurpose::try_from(raw) {
            Ok(proto::VolumeLeasePurpose::Write) => Ok(LeasePurpose::Write),
            Ok(proto::VolumeLeasePurpose::HandoffPrepare) => Ok(LeasePurpose::HandoffPrepare),
            Ok(proto::VolumeLeasePurpose::Unspecified) | Err(_) => {
                Err(ControlPlaneServiceError::InvalidArgument(
                    "volume lease purpose must be WRITE or HANDOFF_PREPARE".into(),
                ))
            }
        }
    }
}

fn lease_state(state: LeaseState) -> proto::VolumeLeaseState {
    match state {
        LeaseState::Held => proto::VolumeLeaseState::Held,
        LeaseState::HandoffPrepared => proto::VolumeLeaseState::HandoffPrepared,
        LeaseState::HandoffActive => proto::VolumeLeaseState::HandoffActive,
        LeaseState::Fenced => proto::VolumeLeaseState::Fenced,
        LeaseState::Suspect => proto::VolumeLeaseState::Suspect,
    }
}

fn lease_purpose(purpose: LeasePurpose) -> proto::VolumeLeasePurpose {
    match purpose {
        LeasePurpose::Write => proto::VolumeLeasePurpose::Write,
        LeasePurpose::HandoffPrepare => proto::VolumeLeasePurpose::HandoffPrepare,
    }
}

fn lease_to_proto(lease: &Lease) -> proto::VolumeLease {
    // The store reports handoff metadata only for a live ticket (state
    // handoff_prepared); an aborted ticket is audit history, not authority.
    let ticket_is_live = lease.state == LeaseState::HandoffPrepared;
    proto::VolumeLease {
        volume_id: lease.volume_id.to_string(),
        owner_node_id: lease.owner_node_id.to_string(),
        epoch: lease.epoch,
        state: lease_state(lease.state) as i32,
        operation_id: lease.operation_id.clone(),
        purpose: lease_purpose(lease.purpose) as i32,
        acquired_unix_ms: lease.acquired_unix_ms,
        renewed_unix_ms: lease.renewed_unix_ms,
        expires_unix_ms: lease.expires_unix_ms,
        handoff_destination_node_id: if ticket_is_live {
            lease
                .handoff_destination_node_id
                .as_ref()
                .map(ToString::to_string)
        } else {
            None
        },
        handoff_epoch: if ticket_is_live {
            lease.handoff_epoch
        } else {
            None
        },
        violation_reason: lease.violation_reason.clone(),
    }
}

impl From<VolumeLeaseError> for ControlPlaneServiceError {
    fn from(error: VolumeLeaseError) -> Self {
        match error {
            VolumeLeaseError::Held {
                ref volume_id,
                ref holder,
                epoch,
            } => {
                tracing::info!(
                    volume_id = %volume_id,
                    epoch,
                    holder = %holder,
                    code = "NFS_LEASE_HELD",
                    "volume lease refused"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::Conflict,
                }
            }
            VolumeLeaseError::Stale {
                ref volume_id,
                expected,
                current,
            } => {
                tracing::info!(
                    volume_id = %volume_id,
                    epoch = expected,
                    current_epoch = current,
                    code = "NFS_LEASE_STALE",
                    "volume lease refused"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::FailedPrecondition,
                }
            }
            VolumeLeaseError::Fenced {
                ref volume_id,
                ref holder,
                epoch,
            } => {
                tracing::info!(
                    volume_id = %volume_id,
                    epoch,
                    holder = %holder,
                    code = "NFS_LEASE_FENCED",
                    "volume lease fenced"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::FailedPrecondition,
                }
            }
            VolumeLeaseError::Suspect {
                ref volume_id,
                ref holder,
                epoch,
            } => {
                tracing::info!(
                    volume_id = %volume_id,
                    epoch,
                    holder = %holder,
                    code = "NFS_LEASE_SUSPECT",
                    "volume lease suspect"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::FailedPrecondition,
                }
            }
            VolumeLeaseError::NotPrepared { ref volume_id } => {
                tracing::info!(
                    volume_id = %volume_id,
                    code = "NFS_LEASE_NOT_PREPARED",
                    "volume lease activation refused"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::FailedPrecondition,
                }
            }
            VolumeLeaseError::NotDestination {
                ref volume_id,
                ref node,
            } => {
                tracing::info!(
                    volume_id = %volume_id,
                    holder = %node,
                    code = "NFS_LEASE_NOT_DESTINATION",
                    "volume lease activation refused"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::FailedPrecondition,
                }
            }
            VolumeLeaseError::SourceNotStopped { ref volume_id } => {
                tracing::info!(
                    volume_id = %volume_id,
                    code = "NFS_LEASE_SOURCE_RUNNING",
                    "volume lease activation refused"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::FailedPrecondition,
                }
            }
            VolumeLeaseError::VolumeDeleting { ref volume_id } => {
                tracing::info!(
                    volume_id = %volume_id,
                    code = "NFS_VOLUME_DELETING",
                    "volume lease refused: the volume is tombstoned for deletion"
                );
                ControlPlaneServiceError::LeaseRefused {
                    message: error.to_string(),
                    class: LeaseRefusalClass::Conflict,
                }
            }
            VolumeLeaseError::Invalid { .. } => {
                ControlPlaneServiceError::InvalidArgument(error.to_string())
            }
            VolumeLeaseError::NotFound { .. } => {
                ControlPlaneServiceError::NotFound(error.to_string())
            }
            // Corruption and database failures log through the Status mapping
            // and never leak SQL details to the caller.
            VolumeLeaseError::Corrupt { .. }
            | VolumeLeaseError::Database(_)
            | VolumeLeaseError::Audit(_) => ControlPlaneServiceError::Internal(error.to_string()),
        }
    }
}

#[async_trait]
impl VolumeLeaseService for VolumeLeaseServiceImplementation {
    async fn acquire_volume_lease(
        &self,
        request: proto::AcquireVolumeLeaseRequest,
    ) -> Result<proto::AcquireVolumeLeaseResponse, ControlPlaneServiceError> {
        let volume_id = Self::volume_id(&request.volume_id)?;
        let node_id = Self::node_id(&request.node_id)?;
        let purpose = Self::purpose(request.purpose)?;
        let lease = self
            .lease_repo
            .acquire(
                &volume_id,
                &node_id,
                &request.operation_id,
                purpose,
                now_unix_ms(),
            )
            .await?;
        tracing::info!(
            volume_id = %lease.volume_id,
            epoch = lease.epoch,
            holder = %lease.owner_node_id,
            state = lease.state.as_str(),
            "volume lease acquired"
        );
        Ok(proto::AcquireVolumeLeaseResponse {
            lease: Some(lease_to_proto(&lease)),
        })
    }

    async fn renew_volume_lease(
        &self,
        request: proto::RenewVolumeLeaseRequest,
    ) -> Result<proto::RenewVolumeLeaseResponse, ControlPlaneServiceError> {
        let volume_id = Self::volume_id(&request.volume_id)?;
        let node_id = Self::node_id(&request.node_id)?;
        let lease = self
            .lease_repo
            .renew(&volume_id, &node_id, request.epoch, now_unix_ms())
            .await?;
        tracing::info!(
            volume_id = %lease.volume_id,
            epoch = lease.epoch,
            holder = %lease.owner_node_id,
            "volume lease renewed"
        );
        Ok(proto::RenewVolumeLeaseResponse {
            lease: Some(lease_to_proto(&lease)),
        })
    }

    async fn release_volume_lease(
        &self,
        request: proto::ReleaseVolumeLeaseRequest,
    ) -> Result<proto::ReleaseVolumeLeaseResponse, ControlPlaneServiceError> {
        let volume_id = Self::volume_id(&request.volume_id)?;
        let node_id = Self::node_id(&request.node_id)?;
        self.lease_repo
            .release(
                &volume_id,
                &node_id,
                request.epoch,
                now_unix_ms(),
                &request.reason,
            )
            .await?;
        tracing::info!(
            volume_id = %volume_id,
            epoch = request.epoch,
            holder = %node_id,
            "volume lease released"
        );
        Ok(proto::ReleaseVolumeLeaseResponse { released: true })
    }

    async fn get_volume_lease(
        &self,
        request: proto::GetVolumeLeaseRequest,
    ) -> Result<proto::GetVolumeLeaseResponse, ControlPlaneServiceError> {
        let volume_id = Self::volume_id(&request.volume_id)?;
        let lease = self.lease_repo.get(&volume_id).await?;
        Ok(proto::GetVolumeLeaseResponse {
            // Absent means free. Never invent a healthy lease.
            lease: lease.map(|lease| lease_to_proto(&lease)),
        })
    }

    async fn report_volume_lease_violation(
        &self,
        request: proto::ReportVolumeLeaseViolationRequest,
    ) -> Result<proto::ReportVolumeLeaseViolationResponse, ControlPlaneServiceError> {
        let volume_id = Self::volume_id(&request.volume_id)?;
        let node_id = Self::node_id(&request.node_id)?;
        if request.kind.trim().is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "volume lease violation kind must not be empty".into(),
            ));
        }
        if request.kind.len() > VIOLATION_KIND_MAX_BYTES {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "volume lease violation kind must be at most {VIOLATION_KIND_MAX_BYTES} bytes \
                 (got {})",
                request.kind.len()
            )));
        }
        if request.reason.len() > VIOLATION_REASON_MAX_BYTES {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "volume lease violation reason must be at most {VIOLATION_REASON_MAX_BYTES} bytes \
                 (got {})",
                request.reason.len()
            )));
        }
        let recorded = self
            .lease_repo
            .report_write_unfenced(
                &volume_id,
                &node_id,
                request.epoch,
                &request.kind,
                &request.reason,
                now_unix_ms(),
            )
            .await?;
        if recorded {
            // The volume is now fail-closed. This is the durable operator
            // signal: the holder could neither pause nor stop its writer.
            tracing::error!(
                marker = "NFS_WRITE_UNFENCED",
                volume_id = %volume_id,
                node_id = %node_id,
                epoch = request.epoch,
                kind = %request.kind,
                reason = %request.reason,
                "volume lease violation recorded; volume closed as suspect and every new grant is refused"
            );
        } else {
            // Idempotent replay: the same violation is already durable. Do
            // not emit a second error-level event.
            tracing::warn!(
                volume_id = %volume_id,
                node_id = %node_id,
                epoch = request.epoch,
                kind = %request.kind,
                "volume lease violation replay; volume is already suspect"
            );
        }
        Ok(proto::ReportVolumeLeaseViolationResponse { recorded })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_controlplane_store::test_util::TestDb;
    use chv_controlplane_store::StorePool;
    use tonic::Code;

    async fn seed_node(pool: &StorePool, id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(id)
            .bind(format!("host-{id}"))
            .bind(format!("node-{id}"))
            .execute(pool)
            .await
            .expect("seed node");
    }

    async fn seed_volume(pool: &StorePool, id: &str) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES (?, ?, ?)",
        )
        .bind(id)
        .bind(format!("volume-{id}"))
        .bind(1_048_576_i64)
        .execute(pool)
        .await
        .expect("seed volume");
    }

    fn meta() -> Option<proto::RequestMeta> {
        Some(proto::RequestMeta {
            operation_id: "op-test".into(),
            requested_by: "test".into(),
            target_node_id: String::new(),
            desired_state_version: String::new(),
            request_unix_ms: 1_000,
        })
    }

    fn acquire_request(
        node_id: &str,
        volume_id: &str,
        purpose: proto::VolumeLeasePurpose,
    ) -> proto::AcquireVolumeLeaseRequest {
        proto::AcquireVolumeLeaseRequest {
            meta: meta(),
            node_id: node_id.into(),
            volume_id: volume_id.into(),
            operation_id: "op-acquire".into(),
            purpose: purpose as i32,
        }
    }

    fn report_request(
        node_id: &str,
        volume_id: &str,
        epoch: u64,
        kind: &str,
        reason: &str,
    ) -> proto::ReportVolumeLeaseViolationRequest {
        proto::ReportVolumeLeaseViolationRequest {
            meta: meta(),
            node_id: node_id.into(),
            volume_id: volume_id.into(),
            epoch,
            kind: kind.into(),
            reason: reason.into(),
        }
    }

    async fn fixture() -> (TestDb, VolumeLeaseServiceImplementation) {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let service =
            VolumeLeaseServiceImplementation::new(VolumeLeaseRepository::new(db.pool.clone()));
        (db, service)
    }

    #[tokio::test]
    async fn volume_lease_acquire_and_get_report_the_committed_grant() {
        let (_db, service) = fixture().await;
        let response = service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");
        let lease = response.lease.expect("lease");
        assert_eq!(lease.volume_id, "vol-1");
        assert_eq!(lease.owner_node_id, "node-a");
        assert_eq!(lease.epoch, 1);
        assert_eq!(lease.state, proto::VolumeLeaseState::Held as i32);
        assert_eq!(lease.purpose, proto::VolumeLeasePurpose::Write as i32);
        assert!(lease.handoff_destination_node_id.is_none());

        let fetched = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("live lease");
        assert_eq!(fetched.epoch, 1);
        assert_eq!(fetched.owner_node_id, "node-a");
    }

    #[tokio::test]
    async fn volume_lease_get_absent_is_unknown_not_a_free_healthy_lease() {
        let (_db, service) = fixture().await;
        let response = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get");
        assert!(
            response.lease.is_none(),
            "an unleased volume must not invent a FREE lease"
        );
    }

    #[tokio::test]
    async fn volume_lease_held_conflict_maps_to_already_exists_and_names_the_holder() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("first acquire");
        let error = service
            .acquire_volume_lease(acquire_request(
                "node-b",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect_err("second node must be refused");
        let status = tonic::Status::from(error);
        assert_eq!(status.code(), Code::AlreadyExists);
        assert!(
            status.message().contains("NFS_LEASE_HELD"),
            "{}",
            status.message()
        );
        assert!(status.message().contains("node-a"), "{}", status.message());
        assert!(status.message().contains("epoch 1"), "{}", status.message());
    }

    #[tokio::test]
    async fn volume_lease_stale_epoch_maps_to_failed_precondition() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");
        let error = service
            .renew_volume_lease(proto::RenewVolumeLeaseRequest {
                meta: meta(),
                node_id: "node-a".into(),
                volume_id: "vol-1".into(),
                epoch: 9,
            })
            .await
            .expect_err("stale renew");
        let status = tonic::Status::from(error);
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert!(
            status.message().contains("NFS_LEASE_STALE"),
            "{}",
            status.message()
        );
    }

    #[tokio::test]
    async fn volume_lease_fenced_and_suspect_map_to_failed_precondition() {
        let (db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");

        for (state, code) in [
            ("fenced", "NFS_LEASE_FENCED"),
            ("suspect", "NFS_LEASE_SUSPECT"),
        ] {
            sqlx::query("UPDATE volume_lease SET state = ? WHERE volume_id = ?")
                .bind(state)
                .bind("vol-1")
                .execute(&db.pool)
                .await
                .expect("force state");
            let error = service
                .acquire_volume_lease(acquire_request(
                    "node-b",
                    "vol-1",
                    proto::VolumeLeasePurpose::Write,
                ))
                .await
                .expect_err("state refusal");
            let status = tonic::Status::from(error);
            assert_eq!(status.code(), Code::FailedPrecondition);
            assert!(status.message().contains(code), "{}", status.message());
        }
    }

    // Activation is intentionally absent from this surface: the E09
    // orchestrator drives the store's `activate` after it verifies the source
    // stopped. This test only proves the agent-facing ticket is not authority.
    #[tokio::test]
    async fn volume_lease_handoff_prepare_returns_a_non_writable_ticket() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("source acquire");
        let prepared = service
            .acquire_volume_lease(acquire_request(
                "node-b",
                "vol-1",
                proto::VolumeLeasePurpose::HandoffPrepare,
            ))
            .await
            .expect("prepare")
            .lease
            .expect("ticket");
        assert_eq!(
            prepared.state,
            proto::VolumeLeaseState::HandoffPrepared as i32
        );
        assert_eq!(prepared.owner_node_id, "node-a");
        assert_eq!(prepared.epoch, 1);
        assert_eq!(
            prepared.handoff_destination_node_id.as_deref(),
            Some("node-b")
        );
        assert_eq!(prepared.handoff_epoch, Some(2));

        // The ticket holder cannot write or renew write authority.
        let write = service
            .acquire_volume_lease(acquire_request(
                "node-b",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect_err("a ticket is not a write lease");
        assert_eq!(tonic::Status::from(write).code(), Code::AlreadyExists);
        let renew = service
            .renew_volume_lease(proto::RenewVolumeLeaseRequest {
                meta: meta(),
                node_id: "node-b".into(),
                volume_id: "vol-1".into(),
                epoch: 2,
            })
            .await
            .expect_err("a ticket cannot renew");
        assert_eq!(tonic::Status::from(renew).code(), Code::FailedPrecondition);
    }

    #[tokio::test]
    async fn volume_lease_release_is_idempotent_at_the_service_boundary() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");
        for _ in 0..2 {
            let response = service
                .release_volume_lease(proto::ReleaseVolumeLeaseRequest {
                    meta: meta(),
                    node_id: "node-a".into(),
                    volume_id: "vol-1".into(),
                    epoch: 1,
                    reason: "detach".into(),
                })
                .await
                .expect("release");
            assert!(response.released);
        }
    }

    #[tokio::test]
    async fn volume_lease_rpc_requires_a_peer_identity() {
        use proto::volume_lease_service_server::VolumeLeaseService as _;
        let (_db, service) = fixture().await;
        let server = crate::server::VolumeLeaseServer::new(std::sync::Arc::new(service));

        // No mTLS peer extension and no insecure-mode marker: the wrapper must
        // fail closed before the store is reached.
        let status = server
            .acquire_volume_lease(tonic::Request::new(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            )))
            .await
            .expect_err("unauthenticated acquire must be refused");
        assert_eq!(status.code(), Code::PermissionDenied);
        assert!(
            status.message().contains("peer mTLS identity required"),
            "{}",
            status.message()
        );
    }

    #[tokio::test]
    async fn volume_lease_invalid_purpose_and_missing_parents_do_not_leak_internals() {
        let (_db, service) = fixture().await;
        let error = service
            .acquire_volume_lease(proto::AcquireVolumeLeaseRequest {
                meta: meta(),
                node_id: "node-a".into(),
                volume_id: "vol-1".into(),
                operation_id: "op-bad".into(),
                purpose: proto::VolumeLeasePurpose::Unspecified as i32,
            })
            .await
            .expect_err("unspecified purpose");
        let status = tonic::Status::from(error);
        assert_eq!(status.code(), Code::InvalidArgument);

        let missing = service
            .acquire_volume_lease(proto::AcquireVolumeLeaseRequest {
                meta: meta(),
                node_id: "node-a".into(),
                volume_id: "vol-missing".into(),
                operation_id: "op-missing".into(),
                purpose: proto::VolumeLeasePurpose::Write as i32,
            })
            .await
            .expect_err("missing volume");
        let status = tonic::Status::from(missing);
        assert_eq!(status.code(), Code::NotFound);
        assert!(!status.message().contains("SELECT"), "{}", status.message());
    }

    #[tokio::test]
    async fn write_unfenced_report_closes_the_volume_and_get_surfaces_the_reason() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");

        let response = service
            .report_volume_lease_violation(report_request(
                "node-a",
                "vol-1",
                1,
                "write_unfenced",
                "pause and stop both unconfirmed",
            ))
            .await
            .expect("report");
        assert!(response.recorded);

        let fetched = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("live suspect row");
        assert_eq!(fetched.state, proto::VolumeLeaseState::Suspect as i32);
        assert_eq!(
            fetched.violation_reason.as_deref(),
            Some("write_unfenced: pause and stop both unconfirmed")
        );

        // Replay is idempotent at the service boundary too.
        let replay = service
            .report_volume_lease_violation(report_request(
                "node-a",
                "vol-1",
                1,
                "write_unfenced",
                "pause and stop both unconfirmed",
            ))
            .await
            .expect("replay");
        assert!(!replay.recorded);

        // The closed volume refuses a new grant with the contract code.
        let refused = service
            .acquire_volume_lease(acquire_request(
                "node-b",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect_err("suspect must refuse a grant");
        let status = tonic::Status::from(refused);
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert!(
            status.message().contains("NFS_LEASE_SUSPECT"),
            "{}",
            status.message()
        );
    }

    /// D-CL1 rule 3 data-safety regression, control-plane half: the reason the
    /// agent now produces for a realistically oversized runtime error (the
    /// Cloud Hypervisor adapter embeds a `vm.info` body of up to 8 MiB) is
    /// accepted by the real service validation and leaves the volume durably
    /// `suspect`. The same error pre-fix produced an unbounded reason that this
    /// boundary refused with `INVALID_ARGUMENT`, so the fail-closed signal was
    /// lost; this test pins both halves without relaxing the bound.
    #[tokio::test]
    async fn bounded_agent_reason_for_oversized_runtime_errors_closes_the_volume_suspect() {
        use chv_agent_core::volume_lease_renewal::write_unfenced_reason;

        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");

        // A malformed `vm.info` body is embedded verbatim in the adapter's
        // parse error; 8 KiB already exceeds the 512-byte reason contract. The
        // multibyte payload also proves truncation lands on a UTF-8 boundary
        // (an invalid split would not be a valid protobuf string).
        let body = format!("{{\"state\":\"Runn{}END-OF-BODY", "é".repeat(4 * 1024));
        let pause_error = format!("failed to parse vm.info response: EOF while parsing: {body}");
        let stop_error = format!("vmm gone while stopping: {body}");

        // The pre-fix ladder composed this unbounded string and the CP refused
        // it, so no violation was ever recorded.
        let unbounded = format!("pause failed: {pause_error}; stop failed: {stop_error}");
        assert!(unbounded.len() > VIOLATION_REASON_MAX_BYTES);
        let refused = service
            .report_volume_lease_violation(report_request(
                "node-a",
                "vol-1",
                1,
                "write_unfenced",
                &unbounded,
            ))
            .await
            .expect_err("the control-plane bound must stay in force");
        assert_eq!(tonic::Status::from(refused).code(), Code::InvalidArgument);
        let held = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("live row");
        assert_eq!(held.state, proto::VolumeLeaseState::Held as i32);
        assert!(
            held.violation_reason.is_none(),
            "a refused report must not write a reason"
        );

        // The bounded reason the ladder actually produces is accepted and the
        // volume reaches the durable fail-closed state.
        let bounded = write_unfenced_reason(&format!("pause failed: {pause_error}"), &stop_error);
        assert!(bounded.len() <= VIOLATION_REASON_MAX_BYTES);
        assert!(bounded.contains("pause failed"), "{bounded}");
        assert!(bounded.contains("stop failed"), "{bounded}");
        let recorded = service
            .report_volume_lease_violation(report_request(
                "node-a",
                "vol-1",
                1,
                "write_unfenced",
                &bounded,
            ))
            .await
            .expect("the bounded reason must be accepted");
        assert!(recorded.recorded);

        let fetched = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("suspect row");
        assert_eq!(fetched.state, proto::VolumeLeaseState::Suspect as i32);
        let reason = fetched.violation_reason.expect("violation reason recorded");
        assert!(
            reason.contains("pause failed") && reason.contains("stop failed"),
            "the durable reason must keep both stage markers: {reason}"
        );

        // Durable fail-closed: the volume refuses every new grant.
        let refused = service
            .acquire_volume_lease(acquire_request(
                "node-b",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect_err("a suspect volume must refuse a new grant");
        let status = tonic::Status::from(refused);
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert!(
            status.message().contains("NFS_LEASE_SUSPECT"),
            "{}",
            status.message()
        );
    }

    #[tokio::test]
    async fn write_unfenced_report_rejects_an_empty_kind() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");

        let error = service
            .report_volume_lease_violation(report_request("node-a", "vol-1", 1, "   ", "detail"))
            .await
            .expect_err("empty kind must be rejected");
        assert_eq!(tonic::Status::from(error).code(), Code::InvalidArgument);

        // The volume was not closed by the malformed request.
        let lease = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("live row");
        assert_eq!(lease.state, proto::VolumeLeaseState::Held as i32);
        assert!(lease.violation_reason.is_none());
    }

    #[tokio::test]
    async fn write_unfenced_report_rejects_over_long_kind_and_reason_without_writing() {
        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");

        let over_long_kind = "k".repeat(VIOLATION_KIND_MAX_BYTES + 1);
        let error = service
            .report_volume_lease_violation(report_request(
                "node-a",
                "vol-1",
                1,
                &over_long_kind,
                "detail",
            ))
            .await
            .expect_err("over-long kind must be rejected");
        let status = tonic::Status::from(error);
        assert_eq!(status.code(), Code::InvalidArgument);
        assert!(
            status.message().contains("kind") && status.message().contains("64"),
            "the refusal must name the field and its limit: {}",
            status.message()
        );

        let over_long_reason = "r".repeat(VIOLATION_REASON_MAX_BYTES + 1);
        let error = service
            .report_volume_lease_violation(report_request(
                "node-a",
                "vol-1",
                1,
                "write_unfenced",
                &over_long_reason,
            ))
            .await
            .expect_err("over-long reason must be rejected");
        let status = tonic::Status::from(error);
        assert_eq!(status.code(), Code::InvalidArgument);
        assert!(
            status.message().contains("reason") && status.message().contains("512"),
            "the refusal must name the field and its limit: {}",
            status.message()
        );

        // Neither refusal reached the store: the volume is still held and
        // carries no violation reason.
        let lease = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("live row");
        assert_eq!(lease.state, proto::VolumeLeaseState::Held as i32);
        assert!(lease.violation_reason.is_none());
    }

    #[tokio::test]
    async fn write_unfenced_report_binds_the_asserted_node_to_the_peer_identity() {
        use crate::peer_identity::PeerNodeId;
        use chv_controlplane_types::domain::NodeId;
        use proto::volume_lease_service_server::VolumeLeaseService as _;

        let (_db, service) = fixture().await;
        service
            .acquire_volume_lease(acquire_request(
                "node-a",
                "vol-1",
                proto::VolumeLeasePurpose::Write,
            ))
            .await
            .expect("acquire");
        let server = crate::server::VolumeLeaseServer::new(std::sync::Arc::new(service.clone()));

        // The peer is node-b but the request asserts node-a: reject before the
        // store is reached, and leave the row untouched.
        let mut forged = tonic::Request::new(report_request(
            "node-a",
            "vol-1",
            1,
            "write_unfenced",
            "forged",
        ));
        forged
            .extensions_mut()
            .insert(PeerNodeId(NodeId::new("node-b").expect("valid node id")));
        let status = server
            .report_volume_lease_violation(forged)
            .await
            .expect_err("a mismatched peer must be refused");
        assert_eq!(status.code(), Code::PermissionDenied);
        assert!(
            status.message().contains("does not match"),
            "{}",
            status.message()
        );
        let untouched = service
            .get_volume_lease(proto::GetVolumeLeaseRequest {
                meta: meta(),
                volume_id: "vol-1".into(),
            })
            .await
            .expect("get")
            .lease
            .expect("live row");
        assert_eq!(untouched.state, proto::VolumeLeaseState::Held as i32);

        // The matching peer identity is accepted and records the violation.
        let mut allowed = tonic::Request::new(report_request(
            "node-a",
            "vol-1",
            1,
            "write_unfenced",
            "pause and stop both unconfirmed",
        ));
        allowed
            .extensions_mut()
            .insert(PeerNodeId(NodeId::new("node-a").expect("valid node id")));
        let response = server
            .report_volume_lease_violation(allowed)
            .await
            .expect("matching peer")
            .into_inner();
        assert!(response.recorded);
    }
}

//! Durable gRPC audit coverage for the node-facing lifecycle and
//! enrollment boundaries (#658). These tests drive the real server
//! adapters against a `TestDb`, with synthetic peer-identity extensions.

use crate::audit_coupling::AdoptedAudit;
use crate::audit_outbox_dispatcher::AuditOutboxDispatcher;
use crate::enrollment::{
    CertificateIssuer, EnrollmentService, EnrollmentServiceImplementation, IssuedCertificate,
    IssuedNodeIdentities,
};
use crate::error::ControlPlaneServiceError;
use crate::lifecycle::{LifecycleService, ReclaimCloneTargetReport};
use crate::peer_identity::{InsecurePeer, PeerCertificateSerial, PeerNodeId};
use crate::reconcile::{ReconcileService, ReconcileServiceImplementation};
use crate::revocation::RevocationSnapshot;
use crate::server::{EnrollmentServer, LifecycleServer, ReconcileServer};
use chv_controlplane_store::{
    test_util::{test_credential_encryption, TestDb},
    AuditLogInsert, AuditLogRepository, AuditLogRow, AuditOutboxInsert, AuditOutboxRepository,
    AuditOutboxRow, BootstrapTokenRepository, DesiredStateRepository, EventRepository,
    NodeAgentCredentialRepository, NodeRepository, NodeUpsertInput, ObservedStateRepository,
    OperationRepository, StoreError, StorePool, VtepRepository, AUDIT_OUTBOX_DISPATCHED,
    AUDIT_OUTBOX_PENDING,
};
use chv_controlplane_types::domain::NodeId;
use control_plane_node_api::control_plane_node_api as proto;
use control_plane_node_api::control_plane_node_api::enrollment_service_server::EnrollmentService as EnrollmentServiceApi;
use control_plane_node_api::control_plane_node_api::lifecycle_service_server::LifecycleService as LifecycleServiceApi;
use control_plane_node_api::control_plane_node_api::reconcile_service_server::ReconcileService as ReconcileServiceApi;
use std::sync::Arc;
use tonic::{Code, Request, Response, Status};

#[derive(Default)]
struct MockLifecycle {
    fail_start: bool,
    /// When set, the adopted `pause_node_scheduling` path enqueues the row,
    /// commits it, marks the coupling, and then fails anyway — the
    /// forward-compatible shape the patch path must survive.
    enqueue_then_fail: Option<StorePool>,
}

fn ok_ack() -> proto::AckResponse {
    proto::AckResponse {
        result: Some(proto::ResultMeta {
            operation_id: "op-mock".into(),
            status: "OK".into(),
            ..Default::default()
        }),
    }
}

macro_rules! mock_lifecycle_impl {
    ($($name:ident($ty:ty)),* $(,)?; adopted: $($aname:ident($aty:ty)),* $(,)?) => {
        #[tonic::async_trait]
        impl LifecycleService for MockLifecycle {
            async fn start_vm(
                &self,
                _request: proto::StartVmRequest,
                _audit: Option<&AdoptedAudit<'_>>,
            ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
                if self.fail_start {
                    Err(ControlPlaneServiceError::Internal(
                        "mock start failure".into(),
                    ))
                } else {
                    Ok(ok_ack())
                }
            }

            $(
                async fn $name(
                    &self,
                    _request: $ty,
                ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
                    Err(ControlPlaneServiceError::Unsupported(
                        "unused in audit tests".into(),
                    ))
                }
            )*

            // The adopted `SnapshotVolume` arm mirrors the
            // `EnqueueThenFail` shape: commit the outbox row with the
            // intent transaction, mark the coupling, then fail anyway, so
            // the adapter's patch path is exercised on the real wire
            // macro.
            async fn snapshot_volume(
                &self,
                _request: proto::SnapshotVolumeRequest,
                audit: Option<&AdoptedAudit<'_>>,
            ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
                let Some(pool) = &self.enqueue_then_fail else {
                    return Err(ControlPlaneServiceError::Unsupported(
                        "unused in audit tests".into(),
                    ));
                };
                let audit = audit.expect("the adapter passes the coupling");
                let mut tx = pool
                    .begin_with("BEGIN IMMEDIATE;")
                    .await
                    .expect("begin adopted tx");
                chv_controlplane_store::audit_outbox::enqueue_on_tx(&mut tx, audit.insert())
                    .await
                    .expect("enqueue evidence");
                tx.commit().await.expect("commit evidence");
                audit.mark_committed();
                Err(ControlPlaneServiceError::Internal(
                    "post-commit failure".into(),
                ))
            }

            // The five adopted node-transition RPCs take the coupling; the
            // mock never enqueues, so the adapter falls through to the
            // direct path (the shape an adopted call without a ticket has).
            $(
                async fn $aname(
                    &self,
                    _request: $aty,
                    _audit: Option<&AdoptedAudit<'_>>,
                ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
                    Err(ControlPlaneServiceError::Unsupported(
                        "unused in audit tests".into(),
                    ))
                }
            )*

            async fn pause_node_scheduling(
                &self,
                _request: proto::PauseNodeSchedulingRequest,
                audit: Option<&AdoptedAudit<'_>>,
            ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
                let Some(pool) = &self.enqueue_then_fail else {
                    return Err(ControlPlaneServiceError::Unsupported(
                        "unused in audit tests".into(),
                    ));
                };
                let audit = audit.expect("the adapter passes the coupling");
                let mut tx = pool
                    .begin_with("BEGIN IMMEDIATE;")
                    .await
                    .expect("begin adopted tx");
                chv_controlplane_store::audit_outbox::enqueue_on_tx(&mut tx, audit.insert())
                    .await
                    .expect("enqueue evidence");
                tx.commit().await.expect("commit evidence");
                audit.mark_committed();
                Err(ControlPlaneServiceError::Internal(
                    "post-commit failure".into(),
                ))
            }

            async fn reclaim_clone_target(
                &self,
                _volume_id: &str,
                _requested_by: &str,
            ) -> Result<ReclaimCloneTargetReport, ControlPlaneServiceError> {
                Err(ControlPlaneServiceError::Unsupported(
                    "unused in audit tests".into(),
                ))
            }
        }
    };
}

mock_lifecycle_impl! {
    create_vm(proto::CreateVmRequest),
    resize_vm(proto::ResizeVmRequest),
    power_button_vm(proto::PowerButtonVmRequest),
    add_disk(proto::AddDiskRequest),
    remove_device(proto::RemoveDeviceRequest),
    add_net(proto::AddNetRequest),
    resize_disk(proto::ResizeDiskRequest),
    coredump_vm(proto::CoredumpVmRequest),
    start_network(proto::StartNetworkRequest),
    stop_network(proto::StopNetworkRequest),
    restart_network(proto::RestartNetworkRequest),
    update_overlay(proto::UpdateOverlayRequest),
    send_gratuitous_arp(proto::SendGratuitousArpRequest),
    resolve_inspect_required_operation(proto::ResolveInspectRequiredOperationRequest),
    ; adopted:
    attach_volume(proto::AttachVolumeRequest),
    detach_volume(proto::DetachVolumeRequest),
    resize_volume(proto::ResizeVolumeRequest),
    clone_volume(proto::CloneVolumeRequest),
    snapshot_vm(proto::SnapshotVmRequest),
    restore_snapshot(proto::RestoreSnapshotRequest),
    migrate_vm(proto::MigrateVmRequest),
    stop_vm(proto::StopVmRequest),
    reboot_vm(proto::RebootVmRequest),
    delete_vm(proto::DeleteVmRequest),
    pause_vm(proto::PauseVmRequest),
    resume_vm(proto::ResumeVmRequest),
    restore_volume(proto::RestoreVolumeRequest),
    delete_volume_snapshot(proto::DeleteVolumeSnapshotRequest),
    resume_node_scheduling(proto::ResumeNodeSchedulingRequest),
    drain_node(proto::DrainNodeRequest),
    enter_maintenance(proto::EnterMaintenanceRequest),
    exit_maintenance(proto::ExitMaintenanceRequest),
    remove_node(proto::RemoveNodeRequest),
}

#[derive(Default)]
struct MockEnrollment {
    fail_enroll: bool,
}

#[tonic::async_trait]
impl EnrollmentService for MockEnrollment {
    async fn enroll_node(
        &self,
        request: proto::EnrollmentRequest,
        _peer_addr: Option<std::net::SocketAddr>,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError> {
        if self.fail_enroll {
            return Err(ControlPlaneServiceError::Unauthorized(
                "invalid bootstrap token".into(),
            ));
        }
        let issued_node_id = request
            .inventory
            .as_ref()
            .map(|inventory| inventory.node_id.clone())
            .unwrap_or_default();
        Ok(proto::EnrollmentResponse {
            result: Some(proto::ResultMeta {
                status: "OK".into(),
                ..Default::default()
            }),
            issued_node_id,
            ..Default::default()
        })
    }

    async fn rotate_node_certificate(
        &self,
        request: proto::RotateNodeCertificateRequest,
        _presented_serial: Option<String>,
        _allow_insecure: bool,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::RotateNodeCertificateResponse, ControlPlaneServiceError> {
        Ok(proto::RotateNodeCertificateResponse {
            result: Some(proto::ResultMeta {
                operation_id: request
                    .meta
                    .as_ref()
                    .map(|meta| meta.operation_id.clone())
                    .unwrap_or_default(),
                status: "OK".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    async fn report_bootstrap_result(
        &self,
        _request: proto::ReportBootstrapResultRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        Ok(ok_ack())
    }
}

/// A service that commits its audit evidence and then fails anyway — the
/// forward-compatible shape the check-or-insert fallback must survive.
/// It drives the adapter's patch path: the row exists and the response is
/// a failure, so `finalize_pending` must rewrite outcome/status instead of
/// writing a second row.
struct EnqueueThenFail {
    pool: StorePool,
}

#[tonic::async_trait]
impl EnrollmentService for EnqueueThenFail {
    async fn enroll_node(
        &self,
        _request: proto::EnrollmentRequest,
        _peer_addr: Option<std::net::SocketAddr>,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::EnrollmentResponse, ControlPlaneServiceError> {
        unreachable!("only report_bootstrap_result is exercised")
    }

    async fn rotate_node_certificate(
        &self,
        _request: proto::RotateNodeCertificateRequest,
        _presented_serial: Option<String>,
        _allow_insecure: bool,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::RotateNodeCertificateResponse, ControlPlaneServiceError> {
        unreachable!("only report_bootstrap_result is exercised")
    }

    async fn report_bootstrap_result(
        &self,
        _request: proto::ReportBootstrapResultRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let audit = audit.expect("the adapter passes the coupling");
        // The enqueue commits in its own transaction before the failure,
        // which is all this mock needs: the adapter sees a durable outbox
        // row and a failed status. `BEGIN IMMEDIATE` is used here because
        // the row must be durable before the simulated failure; the
        // production enrollment path (`upsert_bootstrap_result`) still
        // opens a deferred `begin()`.
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE;")
            .await
            .expect("begin adopted tx");
        chv_controlplane_store::audit_outbox::enqueue_on_tx(&mut tx, audit.insert())
            .await
            .expect("enqueue evidence");
        tx.commit().await.expect("commit evidence");
        audit.mark_committed();
        // Deliberately breaks "enqueue is the last fallible operation".
        Err(ControlPlaneServiceError::Internal(
            "post-commit failure".into(),
        ))
    }
}

struct MockReconcile;

#[tonic::async_trait]
impl ReconcileService for MockReconcile {
    async fn apply_node_desired_state(
        &self,
        _request: proto::ApplyNodeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        Ok(ok_ack())
    }

    async fn apply_vm_desired_state(
        &self,
        _request: proto::ApplyVmDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        Ok(ok_ack())
    }

    async fn apply_volume_desired_state(
        &self,
        _request: proto::ApplyVolumeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        Ok(ok_ack())
    }

    async fn apply_network_desired_state(
        &self,
        _request: proto::ApplyNetworkDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        Ok(ok_ack())
    }

    async fn acknowledge_desired_state_version(
        &self,
        _request: proto::AcknowledgeDesiredStateVersionRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        Ok(ok_ack())
    }
}

fn meta(operation_id: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: operation_id.to_string(),
        ..Default::default()
    }
}

fn peer_request<T>(message: T, peer_node_id: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.extensions_mut().insert(PeerNodeId(
        NodeId::new(peer_node_id.to_string()).expect("valid test node id"),
    ));
    request
}

async fn audit_rows(pool: &StorePool) -> Vec<AuditLogRow> {
    sqlx::query_as::<_, AuditLogRow>(
        "SELECT * FROM audit_log ORDER BY occurred_at_ms ASC, audit_id ASC",
    )
    .fetch_all(pool)
    .await
    .expect("query audit rows")
}

fn assert_metadata_is_allowlisted(metadata: &str, auth_source: &str) {
    let value: serde_json::Value = serde_json::from_str(metadata).expect("metadata json");
    let object = value.as_object().expect("metadata object");
    const ALLOWED: &[&str] = &[
        "transport",
        "auth_source",
        "peer_node_id",
        "certificate_serial",
        "node_credential_id",
        "node_credential_node",
        "node_credential_audience",
        "node_credential_epoch",
    ];
    for key in object.keys() {
        assert!(
            ALLOWED.contains(&key.as_str()),
            "metadata key {key:?} is not on the audit allowlist"
        );
    }
    assert!(!metadata.contains("credential_secret"));
    assert!(!metadata.contains("x-chv-node-credential-secret"));
    assert_eq!(value["transport"], "grpc");
    assert_eq!(value["auth_source"], auth_source);
    assert!(
        object.len() >= 2,
        "metadata must always carry transport and auth_source"
    );
}

#[tokio::test]
async fn server_audit_lifecycle_success_writes_one_row() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let mut request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-start")),
            node_id: "node-a".into(),
            vm_id: "vm-1".into(),
        },
        "node-a",
    );
    request.metadata_mut().insert(
        chv_common::OPERATION_ID_METADATA_KEY,
        "op-start".parse().expect("metadata value"),
    );
    server.start_vm(request).await.expect("start vm succeeds");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one row per mutation");
    let row = &rows[0];
    assert_eq!(row.action, "StartVm");
    assert_eq!(row.method, "gRPC");
    assert_eq!(
        row.path,
        "chv.controlplane.node.v1.LifecycleService/StartVm"
    );
    assert_eq!(row.actor_id, "node-a");
    assert_eq!(row.actor_username, "node-a");
    assert_eq!(row.actor_role, "node");
    assert_eq!(row.resource_kind.as_deref(), Some("vm"));
    assert_eq!(row.resource_id.as_deref(), Some("vm-1"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_eq!(row.operation_id.as_deref(), Some("op-start"));
    assert_eq!(row.correlation_id, None);
    assert!(row.source_ip.is_none());
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
}

async fn upsert_audit_test_node(pool: &StorePool, node_id: &str) {
    NodeRepository::new(pool.clone())
        .upsert_node(&NodeUpsertInput {
            node_id: NodeId::new(node_id.to_string()).expect("valid node id"),
            hostname: "host".into(),
            display_name: node_id.to_string(),
            certificate_serial: Some("0a3f7b2c".into()),
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .expect("upsert audit test node");
}

fn set_spoofed_credential_headers<T>(request: &mut Request<T>, secret: &str) {
    for (key, value) in [
        (
            chv_common::NODE_CREDENTIAL_ID_METADATA_KEY,
            "chv-cred-forged",
        ),
        (chv_common::NODE_CREDENTIAL_SECRET_METADATA_KEY, secret),
        (chv_common::NODE_CREDENTIAL_NODE_METADATA_KEY, "node-a"),
        (
            chv_common::NODE_CREDENTIAL_AUDIENCE_METADATA_KEY,
            "chv:agent:node-a",
        ),
        (chv_common::NODE_CREDENTIAL_EPOCH_METADATA_KEY, "999"),
    ] {
        request
            .metadata_mut()
            .insert(key, value.parse().expect("metadata value"));
    }
}

#[tokio::test]
async fn server_audit_records_node_certificate_and_server_derived_credential_evidence_without_secret(
) {
    let db = TestDb::new().await;
    upsert_audit_test_node(&db.pool, "node-a").await;
    let repo =
        NodeAgentCredentialRepository::with_crypto(db.pool.clone(), test_credential_encryption());
    let active = repo
        .issue_or_rotate("node-a", Some("test"))
        .await
        .expect("issue active credential");
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let mut request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-start-evidence")),
            node_id: "node-a".into(),
            vm_id: "vm-evidence".into(),
        },
        "node-a",
    );
    request
        .extensions_mut()
        .insert(PeerCertificateSerial(Some("0a3f7b2c".into())));
    // Client-supplied credential metadata is untrusted and must neither
    // override nor forge the server-derived evidence.
    let forged_secret = "secret-credential-value-must-never-be-audited";
    set_spoofed_credential_headers(&mut request, forged_secret);
    server
        .start_vm(request)
        .await
        .expect("start vm succeeds with credential evidence");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
    let metadata: serde_json::Value = serde_json::from_str(&row.metadata).expect("metadata json");
    assert_eq!(metadata["peer_node_id"], "node-a");
    assert_eq!(metadata["certificate_serial"], "0a3f7b2c");
    assert_eq!(
        metadata["node_credential_id"],
        active.credential.credential_id
    );
    assert_eq!(metadata["node_credential_node"], "node-a");
    assert_eq!(metadata["node_credential_audience"], "chv:agent:node-a");
    assert_eq!(metadata["node_credential_epoch"], "1");
    assert_ne!(metadata["node_credential_id"], "chv-cred-forged");
    assert_ne!(metadata["node_credential_epoch"], "999");
    assert!(
        !row.metadata.contains(&active.credential.secret),
        "active credential secret must never appear in an audit row: {}",
        row.metadata
    );
    assert!(
        !row.metadata.contains(forged_secret),
        "spoofed credential secret must never appear in an audit row: {}",
        row.metadata
    );
    assert!(
        metadata.get("node_credential_secret").is_none(),
        "the secret has no audit metadata key"
    );
}

#[tokio::test]
async fn client_credential_headers_cannot_fabricate_verified_audit_evidence() {
    let db = TestDb::new().await;
    // Node has never been issued a credential: spoofed client headers must
    // not create node_credential_* metadata in the durable audit row.
    upsert_audit_test_node(&db.pool, "node-a").await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let mut request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-forged-evidence")),
            node_id: "node-a".into(),
            vm_id: "vm-forged".into(),
        },
        "node-a",
    );
    let forged_secret = "forged-secret-must-never-be-audited";
    set_spoofed_credential_headers(&mut request, forged_secret);
    server.start_vm(request).await.expect("start vm succeeds");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
    let metadata: serde_json::Value = serde_json::from_str(&row.metadata).expect("metadata json");
    assert_eq!(metadata["peer_node_id"], "node-a");
    for key in [
        "node_credential_id",
        "node_credential_node",
        "node_credential_audience",
        "node_credential_epoch",
    ] {
        assert!(
            metadata.get(key).is_none(),
            "spoofed client headers must not fabricate {key}: {}",
            row.metadata
        );
    }
    assert!(!row.metadata.contains(forged_secret));
    assert!(!row.metadata.contains("chv-cred-forged"));
}

#[tokio::test]
async fn server_audit_lifecycle_peer_mismatch_writes_denied_row() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    // Actor is node-a; the wire claims node-b. Validation denies before
    // the service call, and the attempt is still recorded.
    let request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-denied")),
            node_id: "node-b".into(),
            vm_id: "vm-2".into(),
        },
        "node-a",
    );
    let status = server
        .start_vm(request)
        .await
        .expect_err("peer mismatch must be denied");
    assert_eq!(status.code(), Code::PermissionDenied);

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "StartVm");
    assert_eq!(row.actor_id, "node-a", "actor is the certificate identity");
    assert_eq!(row.actor_role, "node");
    assert_eq!(row.resource_id.as_deref(), Some("vm-2"));
    assert_eq!(row.outcome, "denied");
    assert_eq!(row.status_code, 403);
}

#[tokio::test]
async fn server_audit_lifecycle_audit_write_failure_returns_internal() {
    let db = TestDb::new().await;
    // Make only the audit table unavailable; the lifecycle mutation itself
    // still succeeds, so the adapter must fail closed.
    sqlx::query("DROP TABLE audit_log")
        .execute(&db.pool)
        .await
        .expect("drop audit table");
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-no-audit")),
            node_id: "node-a".into(),
            vm_id: "vm-3".into(),
        },
        "node-a",
    );
    let status = server
        .start_vm(request)
        .await
        .expect_err("successful mutation without an audit row must fail closed");
    assert_eq!(status.code(), Code::Internal);
    assert!(
        status.message().contains("AUDIT_LOG_WRITE_FAILED"),
        "message must be operator-greppable, got: {}",
        status.message()
    );
}

#[tokio::test]
async fn server_audit_enrollment_certificate_rotation_writes_row() {
    let db = TestDb::new().await;
    let server = EnrollmentServer::new(Arc::new(MockEnrollment::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::RotateNodeCertificateRequest {
            meta: Some(meta("op-rotate")),
            node_id: "node-a".into(),
        },
        "node-a",
    );
    server
        .rotate_node_certificate(request)
        .await
        .expect("rotation succeeds");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "RotateNodeCertificate");
    assert_eq!(row.method, "gRPC");
    assert_eq!(
        row.path,
        "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate"
    );
    assert_eq!(row.actor_id, "node-a");
    assert_eq!(row.actor_role, "node");
    assert_eq!(row.resource_kind.as_deref(), Some("node"));
    assert_eq!(row.resource_id.as_deref(), Some("node-a"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
}

#[tokio::test]
async fn server_audit_enroll_node_is_anonymous_and_uses_issued_id() {
    let db = TestDb::new().await;
    let server = EnrollmentServer::new(Arc::new(MockEnrollment::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    // Bootstrap enrollment is token-authenticated: even with a matching
    // peer extension, the actor must be the explicit anonymous marker,
    // never the peer/inventory node id.
    let request = peer_request(
        proto::EnrollmentRequest {
            bootstrap_token: "bootstrap-secret-token".into(),
            inventory: Some(proto::NodeInventory {
                node_id: "node-enrolled".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        "node-enrolled",
    );
    server
        .enroll_node(request)
        .await
        .expect("enrollment succeeds");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "EnrollNode");
    assert_eq!(row.method, "gRPC");
    assert_eq!(
        row.path,
        "chv.controlplane.node.v1.EnrollmentService/EnrollNode"
    );
    assert_eq!(row.actor_id, "anonymous");
    assert_eq!(row.actor_username, "anonymous");
    assert_eq!(row.actor_role, "anonymous");
    assert_eq!(row.resource_kind.as_deref(), Some("node"));
    assert_eq!(row.resource_id.as_deref(), Some("node-enrolled"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_metadata_is_allowlisted(&row.metadata, "bootstrap_token");
    assert!(
        !row.metadata.contains("bootstrap-secret-token"),
        "token must never reach the audit row"
    );
}

fn insecure_request<T>(message: T) -> Request<T> {
    let mut request = Request::new(message);
    request.extensions_mut().insert(InsecurePeer);
    request
}

#[tokio::test]
async fn server_audit_rotation_rejected_for_revoked_peer_writes_denied_row() {
    let db = TestDb::new().await;
    let server = EnrollmentServer::new(Arc::new(MockEnrollment::default()))
        .with_revocation(RevocationSnapshot::from_serials(["revoked-serial"]))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let mut request = peer_request(
        proto::RotateNodeCertificateRequest {
            meta: Some(meta("op-rotate-revoked")),
            node_id: "node-a".into(),
        },
        "node-a",
    );
    request
        .extensions_mut()
        .insert(PeerCertificateSerial(Some("revoked-serial".into())));
    let status = server
        .rotate_node_certificate(request)
        .await
        .expect_err("revoked peer must not rotate");
    assert_eq!(status.code(), Code::Unauthenticated);

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "denial must still be recorded");
    let row = &rows[0];
    assert_eq!(row.action, "RotateNodeCertificate");
    assert_eq!(row.actor_id, "node-a");
    assert_eq!(row.outcome, "denied");
    assert_eq!(row.status_code, 401);
    assert_eq!(row.resource_id.as_deref(), Some("node-a"));
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
}

#[tokio::test]
async fn server_audit_unimplemented_shim_writes_failed_row() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::CreateVolumeRequest {
            meta: Some(meta("op-unimplemented")),
            node_id: "node-a".into(),
            volume: Some(proto::VolumeMutationSpec {
                volume_id: "vol-shim".into(),
                ..Default::default()
            }),
        },
        "node-a",
    );
    let status = server
        .create_volume(request)
        .await
        .expect_err("shim always returns Unimplemented");
    assert_eq!(status.code(), Code::Unimplemented);

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "shim attempts are audited");
    let row = &rows[0];
    assert_eq!(row.action, "CreateVolume");
    assert_eq!(row.resource_kind.as_deref(), Some("volume"));
    assert_eq!(row.resource_id.as_deref(), Some("vol-shim"));
    assert_eq!(row.outcome, "failed");
    assert_eq!(row.status_code, 501);
    assert_eq!(row.actor_id, "node-a");
}

#[tokio::test]
async fn server_audit_service_failure_preserves_status_and_records_failed_row() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle {
        fail_start: true,
        ..Default::default()
    }))
    .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-service-fail")),
            node_id: "node-a".into(),
            vm_id: "vm-fail".into(),
        },
        "node-a",
    );
    let mut request = request;
    request.metadata_mut().insert(
        chv_common::OPERATION_ID_METADATA_KEY,
        "op-service-fail".parse().expect("metadata value"),
    );
    let status = server
        .start_vm(request)
        .await
        .expect_err("mock service fails");
    assert_eq!(status.code(), Code::Internal);
    assert!(
        !status.message().contains("AUDIT_LOG_WRITE_FAILED"),
        "a handler failure must not be masked as an audit-write failure: {}",
        status.message()
    );

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "StartVm");
    assert_eq!(row.outcome, "failed");
    assert_eq!(row.status_code, 500);
    assert_eq!(row.operation_id.as_deref(), Some("op-service-fail"));
}

#[tokio::test]
async fn server_audit_report_bootstrap_result_writes_row() {
    let db = TestDb::new().await;
    let server = EnrollmentServer::new(Arc::new(MockEnrollment::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::ReportBootstrapResultRequest {
            meta: Some(meta("op-bootstrap")),
            node_id: "node-a".into(),
            bootstrap_status: "ok".into(),
            message: String::new(),
        },
        "node-a",
    );
    server
        .report_bootstrap_result(request)
        .await
        .expect("bootstrap report succeeds");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "ReportBootstrapResult");
    assert_eq!(row.actor_id, "node-a");
    assert_eq!(row.resource_kind.as_deref(), Some("node"));
    assert_eq!(row.resource_id.as_deref(), Some("node-a"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
}

#[tokio::test]
async fn server_audit_failed_enroll_is_anonymous_with_inventory_fallback() {
    let db = TestDb::new().await;
    let server = EnrollmentServer::new(Arc::new(MockEnrollment { fail_enroll: true }))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::EnrollmentRequest {
            bootstrap_token: "bootstrap-secret-token".into(),
            inventory: Some(proto::NodeInventory {
                node_id: "node-claimed".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        "node-claimed",
    );
    let status = server
        .enroll_node(request)
        .await
        .expect_err("enrollment fails");
    assert_eq!(status.code(), Code::Unauthenticated);

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "EnrollNode");
    assert_eq!(row.actor_id, "anonymous");
    assert_eq!(
        row.resource_id.as_deref(),
        Some("node-claimed"),
        "a failed enrollment falls back to the wire-asserted inventory id"
    );
    assert_eq!(row.outcome, "denied");
    assert_eq!(row.status_code, 401);
    assert_metadata_is_allowlisted(&row.metadata, "bootstrap_token");
    assert!(!row.metadata.contains("bootstrap-secret-token"));
}

#[tokio::test]
async fn server_audit_insecure_lifecycle_is_anonymous_auth_source_insecure() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = insecure_request(proto::StartVmRequest {
        meta: Some(meta("op-insecure")),
        node_id: "node-dev".into(),
        vm_id: "vm-dev".into(),
    });
    server
        .start_vm(request)
        .await
        .expect("insecure dev mode accepts the asserted node id");

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.actor_id, "anonymous");
    assert_eq!(row.actor_role, "anonymous");
    assert_eq!(row.resource_id.as_deref(), Some("vm-dev"));
    assert_metadata_is_allowlisted(&row.metadata, "insecure");
}

#[tokio::test]
async fn server_audit_reconcile_apply_node_desired_state_writes_row() {
    let db = TestDb::new().await;
    let server = ReconcileServer::new(Arc::new(MockReconcile))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::ApplyNodeDesiredStateRequest {
            meta: Some(meta("op-reconcile")),
            node_id: "node-a".into(),
            fragment: Some(proto::DesiredStateFragment {
                id: "node-a".into(),
                kind: "node".into(),
                ..Default::default()
            }),
        },
        "node-a",
    );
    server
        .apply_node_desired_state(request)
        .await
        .expect("apply node desired state succeeds");

    // `MockReconcile` ignores the ticket the adapter hands it, so this is
    // the "service did not adopt" shape: the row is absent and today's
    // direct insert runs unchanged.
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "an unadopted reconcile RPC never touches the outbox"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "ApplyNodeDesiredState");
    assert_eq!(
        row.path,
        "chv.controlplane.node.v1.ReconcileService/ApplyNodeDesiredState"
    );
    assert_eq!(row.actor_id, "node-a");
    assert_eq!(row.resource_kind.as_deref(), Some("node"));
    assert_eq!(row.resource_id.as_deref(), Some("node-a"));
    assert_eq!(row.outcome, "success");
    assert_eq!(row.status_code, 200);
    assert_metadata_is_allowlisted(&row.metadata, "mtls");
}

#[tokio::test]
async fn server_audit_reconcile_acknowledge_accepts_capitalized_kind() {
    let db = TestDb::new().await;
    let server = ReconcileServer::new(Arc::new(MockReconcile))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::AcknowledgeDesiredStateVersionRequest {
            meta: Some(meta("op-ack")),
            node_id: "node-a".into(),
            fragment_kind: "Vm".into(),
            fragment_id: "vm-ack".into(),
            observed_generation: "2".into(),
            apply_status: "applied".into(),
        },
        "node-a",
    );
    server
        .acknowledge_desired_state_version(request)
        .await
        .expect("acknowledge succeeds");

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "an unadopted reconcile RPC never touches the outbox"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.action, "AcknowledgeDesiredStateVersion");
    assert_eq!(
        row.resource_kind.as_deref(),
        Some("vm"),
        "the audit kind must mirror the service's accepted parser"
    );
    assert_eq!(row.resource_id.as_deref(), Some("vm-ack"));
    assert_eq!(row.outcome, "success");
}

// ---------------------------------------------------------------------------
// #706 PR 3a — enrollment RPCs coupled to the transactional audit outbox.
//
// These tests drive the *real* `EnrollmentServiceImplementation` (not a
// mock), so the outbox row is enqueued inside the service's own mutation
// transaction exactly as in production. Mocks above still cover the
// unadopted fallback shape (a service that ignores the ticket).
// ---------------------------------------------------------------------------

/// Multi-use bootstrap token seeded for the adopted-enrollment tests
/// (`sha256("123")`, the fixture used by the enrollment unit tests).
const TEST_TOKEN: &str = "123";
const TEST_TOKEN_HASH: &str = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";

struct FixedSerialIssuer;

#[async_trait::async_trait]
impl CertificateIssuer for FixedSerialIssuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        Ok(IssuedNodeIdentities {
            client: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "serial-adopted".into(),
            },
            server: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "serial-adopted-server".into(),
            },
        })
    }
}

fn adopted_service(db: &TestDb) -> EnrollmentServiceImplementation {
    EnrollmentServiceImplementation::new(
        NodeRepository::new(db.pool.clone()),
        BootstrapTokenRepository::new(db.pool.clone()),
        Some(Arc::new(FixedSerialIssuer)),
        VtepRepository::new(db.pool.clone()),
    )
}

fn adopted_server(db: &TestDb) -> EnrollmentServer {
    EnrollmentServer::new(Arc::new(adopted_service(db)))
        .with_audit(AuditLogRepository::new(db.pool.clone()))
}

async fn seed_bootstrap_token(pool: &StorePool) {
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, false)")
        .bind(TEST_TOKEN_HASH)
        .execute(pool)
        .await
        .expect("seed bootstrap token");
}

async fn seed_node(db: &TestDb, node_id: &str, serial: Option<&str>) {
    NodeRepository::new(db.pool.clone())
        .upsert_node(&NodeUpsertInput {
            node_id: NodeId::new(node_id).expect("valid node id"),
            hostname: node_id.into(),
            display_name: node_id.into(),
            certificate_serial: serial.map(str::to_string),
            server_certificate_serial: None,
            agent_version: Some("0.1.0".into()),
            control_plane_version: Some("0.1.0".into()),
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 1_000,
            last_seen_unix_ms: 1_000,
        })
        .await
        .expect("seed node");
}

async fn outbox_rows(pool: &StorePool) -> Vec<AuditOutboxRow> {
    sqlx::query_as::<_, AuditOutboxRow>(
        "SELECT * FROM audit_outbox ORDER BY created_at_ms ASC, outbox_id ASC",
    )
    .fetch_all(pool)
    .await
    .expect("query outbox rows")
}

fn dispatcher(pool: &StorePool) -> AuditOutboxDispatcher {
    AuditOutboxDispatcher::new(
        AuditOutboxRepository::new(pool.clone()),
        7 * 24 * 60 * 60 * 1_000,
    )
}

fn enrollment_request(node_id: &str, wireguard_public_key: &str) -> proto::EnrollmentRequest {
    proto::EnrollmentRequest {
        bootstrap_token: TEST_TOKEN.into(),
        inventory: Some(proto::NodeInventory {
            node_id: node_id.into(),
            hostname: format!("{node_id}-host"),
            architecture: "x86_64".into(),
            cpu_threads: 4,
            memory_bytes: 8 * 1024 * 1024 * 1024,
            vtep_ip: String::new(),
            wireguard_public_key: wireguard_public_key.into(),
            underlay_mtu: 1400,
            ..Default::default()
        }),
        versions: Some(proto::ServiceVersions {
            node_id: node_id.into(),
            chv_agent_version: "1.2.3".into(),
            chv_stord_version: "1.2.3".into(),
            chv_nwd_version: "1.2.3".into(),
            cloud_hypervisor_version: "40.0.0".into(),
            host_bundle_version: "1.2.3".into(),
        }),
    }
}

/// Drive one dispatch pass at or after the row's due time and assert it
/// converted exactly one row.
async fn dispatch_one(db: &TestDb, due_at_ms: i64) -> Vec<AuditLogRow> {
    let dispatched = dispatcher(&db.pool)
        .dispatch_pass(due_at_ms + 1)
        .await
        .expect("dispatch pass");
    assert_eq!(dispatched, 1, "exactly one outbox row dispatches");
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "dispatch inserts exactly one evidence row");
    rows
}

#[tokio::test]
async fn server_audit_enroll_node_adopts_outbox_and_dispatches_exactly_once() {
    let db = TestDb::new().await;
    seed_bootstrap_token(&db.pool).await;
    let server = adopted_server(&db);

    let request = peer_request(
        enrollment_request("node-enrolled", "cHViLWVucm9sbGVk"),
        "node-enrolled",
    );
    server
        .enroll_node(request)
        .await
        .expect("enrollment succeeds");

    // The adapter must not write the direct row: the evidence committed
    // with the fabric-identity transaction (the final fail-closed write).
    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "adopted success skips the post-hoc direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row per mutation");
    let row = &rows[0];
    assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
    assert!(
        !row.audit_id.is_empty() && row.audit_id != row.outbox_id,
        "a separate audit_id was pre-minted"
    );
    let payload = row.parse_payload().expect("payload parses");
    assert_eq!(payload.action, "EnrollNode");
    assert_eq!(
        payload.path,
        "chv.controlplane.node.v1.EnrollmentService/EnrollNode"
    );
    assert_eq!(payload.actor_id, "anonymous");
    assert_eq!(payload.actor_role, "anonymous");
    assert_eq!(payload.resource_kind.as_deref(), Some("node"));
    assert_eq!(payload.resource_id.as_deref(), Some("node-enrolled"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);
    assert_metadata_is_allowlisted(&payload.metadata, "bootstrap_token");

    let dispatched = dispatch_one(&db, row.created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, row.audit_id, "audit_id is reused");
    assert_eq!(dispatched[0].action, "EnrollNode");
    assert_eq!(dispatched[0].outcome, "success");
    assert_eq!(
        AuditOutboxRepository::new(db.pool.clone())
            .get(&row.outbox_id)
            .await
            .expect("get outbox row")
            .expect("row exists")
            .status,
        AUDIT_OUTBOX_DISPATCHED
    );
}

#[tokio::test]
async fn server_audit_enroll_node_without_fabric_identity_couples_version_append() {
    let db = TestDb::new().await;
    seed_bootstrap_token(&db.pool).await;
    let server = adopted_server(&db);

    // No fabric identity: the version-history append is the final
    // fail-closed write of the sequence, so the ticket rides that tx.
    let request = peer_request(enrollment_request("node-no-fabric", ""), "node-no-fabric");
    server
        .enroll_node(request)
        .await
        .expect("enrollment succeeds");

    assert!(audit_rows(&db.pool).await.is_empty());
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(
        rows.len(),
        1,
        "the evidence still commits with the mutation"
    );
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].action, "EnrollNode");
    assert_eq!(dispatched[0].resource_id.as_deref(), Some("node-no-fabric"));
}

#[tokio::test]
async fn server_audit_rotate_node_certificate_adopts_outbox_and_dispatches_exactly_once() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", Some("old-serial")).await;
    let server = adopted_server(&db);

    let mut request = peer_request(
        proto::RotateNodeCertificateRequest {
            meta: Some(meta("op-rotate-adopted")),
            node_id: "node-a".into(),
        },
        "node-a",
    );
    request
        .extensions_mut()
        .insert(PeerCertificateSerial(Some("old-serial".into())));
    server
        .rotate_node_certificate(request)
        .await
        .expect("rotation succeeds");

    // The compare-and-swap really committed and the audit row did not.
    assert_eq!(
        NodeRepository::new(db.pool.clone())
            .get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .expect("read serial")
            .as_deref(),
        Some("serial-adopted")
    );
    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "RotateNodeCertificate");
    assert_eq!(
        payload.path,
        "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate"
    );
    assert_eq!(payload.actor_id, "node-a");
    assert_eq!(payload.actor_role, "node");
    assert_eq!(payload.resource_id.as_deref(), Some("node-a"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);
    assert_metadata_is_allowlisted(&payload.metadata, "mtls");

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].action, "RotateNodeCertificate");
}

#[tokio::test]
async fn server_audit_report_bootstrap_result_adopts_outbox_and_dispatches_exactly_once() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", Some("old-serial")).await;
    let server = adopted_server(&db);

    let request = peer_request(
        proto::ReportBootstrapResultRequest {
            meta: Some(meta("op-bootstrap-adopted")),
            node_id: "node-a".into(),
            bootstrap_status: "ok".into(),
            message: String::new(),
        },
        "node-a",
    );
    server
        .report_bootstrap_result(request)
        .await
        .expect("bootstrap report succeeds");

    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "ReportBootstrapResult");
    assert_eq!(
        payload.path,
        "chv.controlplane.node.v1.EnrollmentService/ReportBootstrapResult"
    );
    assert_eq!(payload.actor_id, "node-a");
    assert_eq!(payload.resource_id.as_deref(), Some("node-a"));
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.status_code, 200);

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].action, "ReportBootstrapResult");
}

#[tokio::test]
async fn server_audit_rotate_mismatched_serial_writes_no_outbox_row_and_one_denied_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", Some("old-serial")).await;
    let server = adopted_server(&db);

    let mut request = peer_request(
        proto::RotateNodeCertificateRequest {
            meta: Some(meta("op-rotate-lost")),
            node_id: "node-a".into(),
        },
        "node-a",
    );
    request
        .extensions_mut()
        .insert(PeerCertificateSerial(Some("stale-serial".into())));
    let status = server
        .rotate_node_certificate(request)
        .await
        .expect_err("a mismatched presented serial must fail closed");
    assert_eq!(status.code(), Code::PermissionDenied);

    // The mutation never ran: no certificate was minted, nothing was
    // enqueued, and the serial did not move. The adapter records exactly
    // one denied row on the direct path.
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a rejected rotation enqueues nothing"
    );
    assert_eq!(
        NodeRepository::new(db.pool.clone())
            .get_certificate_serial(&NodeId::new("node-a").unwrap())
            .await
            .expect("read serial")
            .as_deref(),
        Some("old-serial"),
        "the rotation must not commit"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct denied row");
    assert_eq!(rows[0].action, "RotateNodeCertificate");
    assert_eq!(rows[0].outcome, "denied");
    assert_eq!(rows[0].status_code, 403);
    assert_eq!(rows[0].actor_id, "node-a");
}

#[tokio::test]
async fn server_audit_failed_adopted_enroll_writes_only_the_direct_denied_row() {
    let db = TestDb::new().await;
    // No token seeded: the mutation fails before any store write.
    let server = adopted_server(&db);

    let request = peer_request(enrollment_request("node-claimed", "cHVi"), "node-claimed");
    let status = server
        .enroll_node(request)
        .await
        .expect_err("invalid bootstrap token is denied");
    assert_eq!(status.code(), Code::PermissionDenied);
    assert!(
        status.message().starts_with("ENROLLMENT_TOKEN_INVALID:"),
        "got: {}",
        status.message()
    );

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a rejected enrollment enqueues nothing"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct failed/denied row");
    assert_eq!(rows[0].action, "EnrollNode");
    assert_eq!(rows[0].outcome, "denied");
    assert_eq!(rows[0].status_code, 403);
    assert_eq!(rows[0].actor_id, "anonymous");
    assert_eq!(rows[0].resource_id.as_deref(), Some("node-claimed"));
}

#[tokio::test]
async fn server_audit_adopted_crash_replay_writes_exactly_one_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", Some("old-serial")).await;
    let service = adopted_service(&db);

    // Deterministic crash: commit the mutation + outbox row, then never run
    // the adapter's `finish_audited` (the process died before it).
    let now = chv_common::now_unix_ms();
    let insert = AuditOutboxInsert {
        outbox_id: "ob-crash-replay".into(),
        audit_id: "audit-crash-replay".into(),
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "ReportBootstrapResult".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/ReportBootstrapResult".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-a".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("op-crash".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms: now,
    };
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&insert, &committed);
    service
        .report_bootstrap_result(
            proto::ReportBootstrapResultRequest {
                meta: Some(meta("op-crash")),
                node_id: "node-a".into(),
                bootstrap_status: "ok".into(),
                message: String::new(),
            },
            Some(&coupling),
        )
        .await
        .expect("mutation commits with its outbox row");
    assert!(
        coupling.was_committed(),
        "the service marks the enqueue committed"
    );

    assert!(audit_rows(&db.pool).await.is_empty(), "no post-hoc row yet");
    let pending = outbox_rows(&db.pool).await;
    assert_eq!(pending.len(), 1);

    // The startup dispatcher pass replays the durable row exactly once.
    // Dispatch at the row's actual (enqueue-stamped) due time.
    let rows = dispatch_one(&db, pending[0].created_at_ms).await;
    assert_eq!(rows[0].audit_id, "audit-crash-replay");
    assert_eq!(rows[0].action, "ReportBootstrapResult");
    assert_eq!(rows[0].operation_id.as_deref(), Some("op-crash"));

    // A second pass is a no-op: still exactly one evidence row.
    let again = dispatcher(&db.pool)
        .dispatch_pass(pending[0].created_at_ms + 60_000)
        .await
        .expect("second pass");
    assert_eq!(again, 0);
    assert_eq!(audit_rows(&db.pool).await.len(), 1);
}

// ---------------------------------------------------------------------------
// #706 PR 3c — node lifecycle transitions coupled to the transactional
// audit outbox.
//
// These drive the *real* `LifecycleServiceImplementation`, so the outbox
// row is enqueued inside the intent write's transaction exactly as in
// production. The coupling is intent-anchored: the privileged state change
// (`set_scheduling_paused`, `set_drain_intent`,
// `set_state_preserving_policy`) and its audit row share one commit. The
// operation row and `OperationStarted` event are earlier, separate commits
// and remain outside the coupled unit.
// ---------------------------------------------------------------------------

fn node_transition_meta(node_id: &str, operation_id: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: operation_id.into(),
        requested_by: "test-user".into(),
        target_node_id: node_id.into(),
        desired_state_version: "1".into(),
        request_unix_ms: 1_000,
    }
}

fn node_transition_request<T>(message: T, node_id: &str, operation_id: &str) -> Request<T> {
    let mut request = peer_request(message, node_id);
    request.metadata_mut().insert(
        chv_common::OPERATION_ID_METADATA_KEY,
        operation_id.parse().expect("metadata value"),
    );
    request
}

fn lifecycle_impl(db: &TestDb) -> crate::lifecycle::LifecycleServiceImplementation {
    crate::lifecycle::LifecycleServiceImplementation::new(
        NodeRepository::new(db.pool.clone()),
        OperationRepository::new(db.pool.clone()),
        EventRepository::new(db.pool.clone()),
        DesiredStateRepository::new(db.pool.clone()),
    )
}

fn adopted_lifecycle_server(db: &TestDb) -> LifecycleServer {
    LifecycleServer::new(Arc::new(lifecycle_impl(db)))
        .with_audit(AuditLogRepository::new(db.pool.clone()))
}

async fn seed_node_desired_state(
    pool: &StorePool,
    node_id: &str,
    state: &str,
    generation: i64,
    scheduling_paused: bool,
    state_reason: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, state_reason, requested_at, updated_at, \
          scheduling_paused) \
         VALUES ($1, $2, $3, $4, strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), $5)",
    )
    .bind(node_id)
    .bind(generation)
    .bind(state)
    .bind(state_reason)
    .bind(scheduling_paused)
    .execute(pool)
    .await
    .expect("seed node desired state");
}

#[tokio::test]
async fn server_audit_node_transitions_adopt_outbox_per_rpc() {
    #[derive(Clone, Copy, Debug)]
    enum Rpc {
        Pause,
        Resume,
        Drain,
        EnterMaintenance,
        ExitMaintenance,
    }

    impl Rpc {
        fn action(self) -> &'static str {
            match self {
                Rpc::Pause => "PauseNodeScheduling",
                Rpc::Resume => "ResumeNodeScheduling",
                Rpc::Drain => "DrainNode",
                Rpc::EnterMaintenance => "EnterMaintenance",
                Rpc::ExitMaintenance => "ExitMaintenance",
            }
        }

        /// The pre-state each arm must transition *from*. Seeding a single
        /// `TenantReady` row for every arm would make the applied assertions
        /// below read back the seed instead of a transition (the exit arm
        /// asserts `TenantReady`, which would then hold even if the exit
        /// patch were a no-op).
        fn seed(self) -> (&'static str, bool, Option<&'static str>) {
            match self {
                Rpc::Pause | Rpc::Resume | Rpc::Drain | Rpc::EnterMaintenance => {
                    ("TenantReady", matches!(self, Rpc::Resume), None)
                }
                Rpc::ExitMaintenance => ("Maintenance", false, Some("upgrade")),
            }
        }
    }

    /// Read back the applied intent. Asserting only the outbox row would
    /// keep passing if the store's intent statement were deleted: the
    /// enqueue still commits on its own.
    async fn assert_desired_state_applied(pool: &StorePool, rpc: Rpc) {
        let (state, reason, paused, allow_stop): (String, Option<String>, i64, Option<i64>) =
            sqlx::query_as(
                "SELECT desired_state, state_reason, scheduling_paused, allow_workload_stop \
                 FROM node_desired_state WHERE node_id = 'node-a'",
            )
            .fetch_one(pool)
            .await
            .expect("read applied desired state");

        match rpc {
            Rpc::Pause => assert_eq!(paused, 1, "{rpc:?}: pause must apply"),
            Rpc::Resume => assert_eq!(paused, 0, "{rpc:?}: resume must apply"),
            Rpc::Drain => {
                assert_eq!(state, "Draining", "{rpc:?}: drain must apply");
                assert_eq!(
                    allow_stop,
                    Some(1),
                    "{rpc:?}: drain must record allow_workload_stop"
                );
            }
            Rpc::EnterMaintenance => {
                assert_eq!(state, "Maintenance", "{rpc:?}: maintenance must apply");
                assert_eq!(
                    reason.as_deref(),
                    Some("upgrade"),
                    "{rpc:?}: maintenance reason must apply"
                );
            }
            Rpc::ExitMaintenance => {
                assert_eq!(state, "TenantReady", "{rpc:?}: exit must apply");
                assert_eq!(
                    reason, None,
                    "{rpc:?}: exit must clear the maintenance reason"
                );
            }
        }
    }

    for rpc in [
        Rpc::Pause,
        Rpc::Resume,
        Rpc::Drain,
        Rpc::EnterMaintenance,
        Rpc::ExitMaintenance,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        // Each iteration owns a fresh `TestDb`, so the per-arm pre-state
        // cannot leak into another arm and each applied assertion tests a
        // real transition.
        let (seed_state, seed_paused, seed_reason) = rpc.seed();
        seed_node_desired_state(&db.pool, "node-a", seed_state, 1, seed_paused, seed_reason).await;
        // Exit-maintenance requires fresh heartbeat + inventory evidence
        // (D-CL3); give every arm current observation/inventory so the
        // transition is tested rather than the freshness guard.
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES ('node-a', 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&db.pool)
        .await
        .expect("seed node observed state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
             VALUES ('node-a', 'x86_64', 8, 8192, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&db.pool)
        .await
        .expect("seed node inventory");
        let server = adopted_lifecycle_server(&db);
        let op = format!("op-{rpc:?}");

        match rpc {
            Rpc::Pause => server
                .pause_node_scheduling(node_transition_request(
                    proto::PauseNodeSchedulingRequest {
                        meta: Some(node_transition_meta("node-a", &op)),
                        node_id: "node-a".into(),
                    },
                    "node-a",
                    &op,
                ))
                .await
                .expect("pause succeeds"),
            Rpc::Resume => server
                .resume_node_scheduling(node_transition_request(
                    proto::ResumeNodeSchedulingRequest {
                        meta: Some(node_transition_meta("node-a", &op)),
                        node_id: "node-a".into(),
                    },
                    "node-a",
                    &op,
                ))
                .await
                .expect("resume succeeds"),
            Rpc::Drain => server
                .drain_node(node_transition_request(
                    proto::DrainNodeRequest {
                        meta: Some(node_transition_meta("node-a", &op)),
                        node_id: "node-a".into(),
                        allow_workload_stop: true,
                    },
                    "node-a",
                    &op,
                ))
                .await
                .expect("drain succeeds"),
            Rpc::EnterMaintenance => server
                .enter_maintenance(node_transition_request(
                    proto::EnterMaintenanceRequest {
                        meta: Some(node_transition_meta("node-a", &op)),
                        node_id: "node-a".into(),
                        reason: "upgrade".into(),
                        force: false,
                    },
                    "node-a",
                    &op,
                ))
                .await
                .expect("enter maintenance succeeds"),
            Rpc::ExitMaintenance => server
                .exit_maintenance(node_transition_request(
                    proto::ExitMaintenanceRequest {
                        meta: Some(node_transition_meta("node-a", &op)),
                        node_id: "node-a".into(),
                    },
                    "node-a",
                    &op,
                ))
                .await
                .expect("exit maintenance succeeds"),
        };

        assert_desired_state_applied(&db.pool, rpc).await;

        assert!(
            audit_rows(&db.pool).await.is_empty(),
            "{rpc:?}: adopted success skips the post-hoc direct insert"
        );
        let rows = outbox_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{rpc:?}: exactly one outbox row");
        let row = &rows[0];
        assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
        assert!(
            !row.audit_id.is_empty() && row.audit_id != row.outbox_id,
            "{rpc:?}: a separate audit_id was pre-minted"
        );
        let payload = row.parse_payload().expect("payload parses");
        let action = rpc.action();
        assert_eq!(payload.action, action);
        assert_eq!(
            payload.path,
            format!("chv.controlplane.node.v1.LifecycleService/{action}")
        );
        assert_eq!(payload.actor_id, "node-a");
        assert_eq!(payload.actor_role, "node");
        assert_eq!(payload.resource_kind.as_deref(), Some("node"));
        assert_eq!(payload.resource_id.as_deref(), Some("node-a"));
        assert_eq!(payload.operation_id.as_deref(), Some(op.as_str()));
        assert_eq!(payload.outcome, "success");
        assert_eq!(payload.status_code, 200);
        assert_metadata_is_allowlisted(&payload.metadata, "mtls");

        let dispatched = dispatch_one(&db, row.created_at_ms).await;
        assert_eq!(
            dispatched[0].audit_id, row.audit_id,
            "{rpc:?}: dispatch reuses the pre-minted audit_id"
        );
        assert_eq!(dispatched[0].action, action);

        let again = dispatcher(&db.pool)
            .dispatch_pass(row.created_at_ms + 60_000)
            .await
            .expect("second pass");
        assert_eq!(again, 0, "{rpc:?}: a dispatched row is never replayed");
        assert_eq!(
            audit_rows(&db.pool).await.len(),
            1,
            "{rpc:?}: no double write"
        );
    }
}

#[tokio::test]
async fn server_audit_node_transition_intent_failure_keeps_failed_journal_and_one_direct_row() {
    let db = TestDb::new().await;
    // No node_desired_state row: the pause UPDATE matches nothing and the
    // store returns NotFound, so the intent transaction (and the enqueue)
    // rolls back.
    seed_node(&db, "node-a", None).await;
    let server = adopted_lifecycle_server(&db);

    let status = server
        .pause_node_scheduling(peer_request(
            proto::PauseNodeSchedulingRequest {
                meta: Some(node_transition_meta("node-a", "op-pause-intent-failure")),
                node_id: "node-a".into(),
            },
            "node-a",
        ))
        .await
        .expect_err("a missing desired-state row must fail the pause");
    assert_eq!(status.code(), Code::NotFound);

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a rolled-back intent enqueues nothing"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct failed row");
    assert_eq!(rows[0].action, "PauseNodeScheduling");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 404);

    // The existing failure path is untouched: the operation is journaled
    // Failed and the OperationFailed event still exists.
    let (operation_status, error_code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_type = 'PauseNodeScheduling'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("operation row exists");
    assert_eq!(operation_status, "Failed");
    assert_eq!(error_code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    let (failed_events,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM events WHERE event_type = 'OperationFailed'")
            .fetch_one(&db.pool)
            .await
            .expect("count failed events");
    assert_eq!(failed_events, 1, "the Failed journal keeps its event");
}

#[tokio::test]
async fn server_audit_node_transition_crash_replay_writes_exactly_one_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_node_desired_state(&db.pool, "node-a", "TenantReady", 1, false, None).await;
    let service = lifecycle_impl(&db);

    // Deterministic crash: commit the intent + outbox row, then never run
    // the adapter's `finish_audited` (the process died before it).
    let now = chv_common::now_unix_ms();
    let insert = AuditOutboxInsert {
        outbox_id: "ob-node-crash".into(),
        audit_id: "audit-node-crash".into(),
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "PauseNodeScheduling".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/PauseNodeScheduling".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-a".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("op-node-crash".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms: now,
    };
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&insert, &committed);
    service
        .pause_node_scheduling(
            proto::PauseNodeSchedulingRequest {
                meta: Some(node_transition_meta("node-a", "op-node-crash")),
                node_id: "node-a".into(),
            },
            Some(&coupling),
        )
        .await
        .expect("intent commits with its outbox row");
    assert!(
        coupling.was_committed(),
        "the service marks the enqueue committed"
    );

    assert!(audit_rows(&db.pool).await.is_empty(), "no post-hoc row yet");
    let pending = outbox_rows(&db.pool).await;
    assert_eq!(pending.len(), 1);

    let rows = dispatch_one(&db, pending[0].created_at_ms).await;
    assert_eq!(rows[0].audit_id, "audit-node-crash");
    assert_eq!(rows[0].action, "PauseNodeScheduling");
    assert_eq!(rows[0].operation_id.as_deref(), Some("op-node-crash"));

    let again = dispatcher(&db.pool)
        .dispatch_pass(pending[0].created_at_ms + 60_000)
        .await
        .expect("second pass");
    assert_eq!(again, 0);
    assert_eq!(audit_rows(&db.pool).await.len(), 1);
}

#[tokio::test]
async fn server_audit_node_transition_post_commit_failure_patches_the_committed_row() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle {
        enqueue_then_fail: Some(db.pool.clone()),
        ..Default::default()
    }))
    .with_audit(AuditLogRepository::new(db.pool.clone()));

    let status = server
        .pause_node_scheduling(peer_request(
            proto::PauseNodeSchedulingRequest {
                meta: Some(node_transition_meta("node-a", "op-node-post-commit")),
                node_id: "node-a".into(),
            },
            "node-a",
        ))
        .await
        .expect_err("the service failure must be preserved");
    assert_eq!(status.code(), Code::Internal);

    // The committed row is the only evidence: no direct row was added.
    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "a present outbox row suppresses the direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(
        payload.outcome, "failed",
        "the commit-time success prediction is patched"
    );
    assert_eq!(payload.status_code, 500);
    assert_eq!(payload.action, "PauseNodeScheduling");

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].outcome, "failed");
    assert_eq!(dispatched[0].status_code, 500);
}

#[tokio::test]
async fn server_audit_node_transition_oversized_payload_rolls_back_the_intent() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_node_desired_state(&db.pool, "node-a", "TenantReady", 1, false, None).await;
    let service = lifecycle_impl(&db);

    let now = chv_common::now_unix_ms();
    let oversized = AuditOutboxInsert {
        outbox_id: "ob-node-oversized".into(),
        audit_id: "audit-node-oversized".into(),
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "PauseNodeScheduling".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/PauseNodeScheduling".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-a".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            // > the 16 KiB payload bound enforced by `enqueue_on_tx`.
            metadata: "x".repeat(16 * 1024 + 1),
        },
        created_at_ms: now,
    };
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&oversized, &committed);
    let error = service
        .pause_node_scheduling(
            proto::PauseNodeSchedulingRequest {
                meta: Some(node_transition_meta("node-a", "op-node-oversized")),
                node_id: "node-a".into(),
            },
            Some(&coupling),
        )
        .await
        .expect_err("oversized evidence must fail the mutation closed");
    assert!(
        matches!(
            error,
            ControlPlaneServiceError::Store(StoreError::InvalidConfiguration { .. })
        ),
        "expected the store's payload validation error, got {error:?}"
    );

    let (paused,): (i64,) =
        sqlx::query_as("SELECT scheduling_paused FROM node_desired_state WHERE node_id = 'node-a'")
            .fetch_one(&db.pool)
            .await
            .expect("read desired state");
    assert_eq!(paused, 0, "the intent must roll back with the evidence");
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "no outbox row survives the rollback"
    );
    assert!(!coupling.was_committed());
}

#[tokio::test]
async fn server_audit_adopted_mock_without_enqueue_writes_one_direct_row_and_no_outbox() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::StartVmRequest {
            meta: Some(meta("op-unadopted")),
            node_id: "node-a".into(),
            vm_id: "vm-unadopted".into(),
        },
        "node-a",
    );
    server.start_vm(request).await.expect("start vm succeeds");

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a mock that ignores the ticket enqueues nothing"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct row, as before");
    assert_eq!(rows[0].action, "StartVm");
    assert_eq!(rows[0].outcome, "success");
    assert_eq!(rows[0].status_code, 200);
}

#[tokio::test]
async fn server_audit_post_commit_failure_patches_the_committed_row_exactly_once() {
    let db = TestDb::new().await;
    // The service enqueues + commits, then fails. This is not reachable
    // through the current implementations (enqueue is their last fallible
    // step); the test pins the composition's defensive contract.
    let server = EnrollmentServer::new(Arc::new(EnqueueThenFail {
        pool: db.pool.clone(),
    }))
    .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::ReportBootstrapResultRequest {
            meta: Some(meta("op-post-commit-failure")),
            node_id: "node-a".into(),
            bootstrap_status: "ok".into(),
            message: String::new(),
        },
        "node-a",
    );
    let status = server
        .report_bootstrap_result(request)
        .await
        .expect_err("the service failure must be preserved");
    assert_eq!(status.code(), Code::Internal);

    // The committed row is the only evidence: no direct row was added.
    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "a present outbox row must suppress the direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(
        payload.outcome, "failed",
        "the commit-time success prediction is patched"
    );
    assert_eq!(payload.status_code, 500);
    assert_eq!(payload.action, "ReportBootstrapResult");

    // Dispatch replays the patched row once; no second row appears.
    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].outcome, "failed");
    assert_eq!(dispatched[0].status_code, 500);
}

// ---------------------------------------------------------------------------
// #706 PR 4 — volume snapshot-family RPCs coupled to the audit outbox.
//
// These drive the *real* `LifecycleServiceImplementation` through the real
// `LifecycleServer` adapter, so the outbox row is enqueued inside the
// volume-desired-state write's transaction exactly as in production.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum SnapshotRpc {
    Snapshot,
    Restore,
    Delete,
}

impl SnapshotRpc {
    fn action(self) -> &'static str {
        match self {
            SnapshotRpc::Snapshot => "SnapshotVolume",
            SnapshotRpc::Restore => "RestoreVolume",
            SnapshotRpc::Delete => "DeleteVolumeSnapshot",
        }
    }

    /// The `snapshot_op` value each arm must write.
    fn op(self) -> &'static str {
        match self {
            SnapshotRpc::Snapshot => "create",
            SnapshotRpc::Restore => "restore",
            SnapshotRpc::Delete => "delete",
        }
    }
}

async fn seed_snapshot_volume(
    pool: &StorePool,
    volume_id: &str,
    node_id: &str,
    generation: i64,
    status: Option<&str>,
    snapshot_op: Option<&str>,
    snapshot_name: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES ($1, $2, $1, 1024)",
    )
    .bind(volume_id)
    .bind(node_id)
    .execute(pool)
    .await
    .expect("seed volume row");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(volume_id)
    .bind(generation)
    .bind(status)
    .bind(snapshot_op)
    .bind(snapshot_name)
    .execute(pool)
    .await
    .expect("seed volume desired state");
}

async fn snapshot_state(
    pool: &StorePool,
    volume_id: &str,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
) {
    sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id, desired_status, \
                desired_generation \
         FROM volume_desired_state WHERE volume_id = $1",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .expect("read volume desired state")
}

/// A node whose inventory reports `core-managed` authority — the #378
/// accept-time rejection this test pins (mirrors
/// `tests::seed_node_with_authority_mode`).
async fn seed_core_managed_node(db: &TestDb, node_id: &str) {
    seed_node(db, node_id, None).await;
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES ($1, 'x86_64', 1, 1024, 'core-managed')",
    )
    .bind(node_id)
    .execute(&db.pool)
    .await
    .expect("seed core-managed inventory");
}

async fn call_snapshot_rpc(
    server: &LifecycleServer,
    rpc: SnapshotRpc,
    operation_id: &str,
) -> Result<tonic::Response<proto::AckResponse>, tonic::Status> {
    let operation = operation_id.to_string();
    let meta = Some(node_transition_meta("node-a", &operation));
    match rpc {
        SnapshotRpc::Snapshot => {
            server
                .snapshot_volume(node_transition_request(
                    proto::SnapshotVolumeRequest {
                        meta,
                        node_id: "node-a".into(),
                        volume_id: "vol-a".into(),
                        snapshot_name: "snap-1".into(),
                    },
                    "node-a",
                    &operation,
                ))
                .await
        }
        SnapshotRpc::Restore => {
            server
                .restore_volume(node_transition_request(
                    proto::RestoreVolumeRequest {
                        meta,
                        node_id: "node-a".into(),
                        volume_id: "vol-a".into(),
                        snapshot_name: "snap-1".into(),
                    },
                    "node-a",
                    &operation,
                ))
                .await
        }
        SnapshotRpc::Delete => {
            server
                .delete_volume_snapshot(node_transition_request(
                    proto::DeleteVolumeSnapshotRequest {
                        meta,
                        node_id: "node-a".into(),
                        volume_id: "vol-a".into(),
                        snapshot_name: "snap-1".into(),
                    },
                    "node-a",
                    &operation,
                ))
                .await
        }
    }
}

fn snapshot_audit_insert(
    outbox_id: &str,
    audit_id: &str,
    action: &str,
    created_at_ms: i64,
) -> AuditOutboxInsert {
    AuditOutboxInsert {
        outbox_id: outbox_id.into(),
        audit_id: audit_id.into(),
        payload: AuditLogInsert {
            occurred_at_ms: created_at_ms,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: action.into(),
            method: "gRPC".into(),
            path: format!("chv.controlplane.node.v1.LifecycleService/{action}"),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-a".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("op-snapshot-crash".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms,
    }
}

/// #706 review: a replayed VM snapshot must not claim a second outbox row.
/// The first request accepts the operation and commits its evidence in the
/// acceptance transaction; the replay finds the operation already
/// `Accepted`, so the store enqueues nothing and the adapter records that
/// request on the direct path. The replay's ticket must stay uncommitted:
/// otherwise the committed-but-missing check logs a false error, and an
/// outbox lookup error would drop that replay's evidence entirely.
#[tokio::test]
async fn server_audit_snapshot_vm_replay_records_direct_row_only() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_vm(&db.pool, "vm-a", "node-a").await;
    let server = adopted_lifecycle_server(&db);

    let call = || {
        node_transition_request(
            proto::SnapshotVmRequest {
                meta: Some(node_transition_meta("node-a", "req-snapshot-replay")),
                node_id: "node-a".into(),
                vm_id: "vm-a".into(),
                destination: "lab-snap".into(),
            },
            "node-a",
            "req-snapshot-replay",
        )
    };

    server
        .snapshot_vm(call())
        .await
        .expect("the fresh snapshot is accepted");
    server
        .snapshot_vm(call())
        .await
        .expect("the idempotent replay is accepted");

    let outbox = outbox_rows(&db.pool).await;
    assert_eq!(outbox.len(), 1, "the replay must not enqueue a second row");
    assert_eq!(outbox[0].parse_payload().unwrap().action, "SnapshotVm");

    let direct = audit_rows(&db.pool).await;
    assert_eq!(
        direct.len(),
        1,
        "the replay is recorded on the direct path, not the outbox"
    );
    assert_eq!(direct[0].action, "SnapshotVm");
}

/// The VM power/lifecycle RPCs whose intent write is outbox-coupled:
/// start/stop/reboot from #706 PR 6, and pause/resume/delete from the
/// follow-up that adopted the rest of the VM power family.
#[derive(Clone, Copy, Debug)]
enum PowerRpc {
    Start,
    Stop,
    Reboot,
    Pause,
    Resume,
    Delete,
}

impl PowerRpc {
    fn action(self) -> &'static str {
        match self {
            PowerRpc::Start => "StartVm",
            PowerRpc::Stop => "StopVm",
            PowerRpc::Reboot => "RebootVm",
            PowerRpc::Pause => "PauseVm",
            PowerRpc::Resume => "ResumeVm",
            PowerRpc::Delete => "DeleteVm",
        }
    }

    /// The desired power state each RPC writes at acceptance.
    fn desired_power(self) -> &'static str {
        match self {
            PowerRpc::Start | PowerRpc::Reboot | PowerRpc::Resume => "Running",
            PowerRpc::Stop => "Stopped",
            PowerRpc::Pause => "Paused",
            PowerRpc::Delete => "Deleted",
        }
    }
}

fn power_request_meta(operation_id: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: operation_id.to_string(),
        requested_by: "test".into(),
        desired_state_version: "1".into(),
        request_unix_ms: 1000,
        ..Default::default()
    }
}

async fn call_power_rpc(
    server: &LifecycleServer,
    rpc: PowerRpc,
    vm_id: &str,
    operation_id: &str,
) -> Result<Response<proto::AckResponse>, Status> {
    let meta = Some(power_request_meta(operation_id));
    let node_id = "node-a".to_string();
    let vm_id = vm_id.to_string();
    // The adapter stamps the audit row's operation id from request metadata
    // (the same header the control plane sends on every dispatch).
    fn with_op<T>(mut request: Request<T>, operation_id: &str) -> Request<T> {
        request.metadata_mut().insert(
            chv_common::OPERATION_ID_METADATA_KEY,
            operation_id.parse().expect("metadata value"),
        );
        request
    }
    match rpc {
        PowerRpc::Start => {
            server
                .start_vm(with_op(
                    peer_request(
                        proto::StartVmRequest {
                            meta,
                            node_id,
                            vm_id,
                        },
                        "node-a",
                    ),
                    operation_id,
                ))
                .await
        }
        PowerRpc::Stop => {
            server
                .stop_vm(with_op(
                    peer_request(
                        proto::StopVmRequest {
                            meta,
                            node_id,
                            vm_id,
                            force: false,
                        },
                        "node-a",
                    ),
                    operation_id,
                ))
                .await
        }
        PowerRpc::Reboot => {
            server
                .reboot_vm(with_op(
                    peer_request(
                        proto::RebootVmRequest {
                            meta,
                            node_id,
                            vm_id,
                            force: false,
                        },
                        "node-a",
                    ),
                    operation_id,
                ))
                .await
        }
        PowerRpc::Pause => {
            server
                .pause_vm(with_op(
                    peer_request(
                        proto::PauseVmRequest {
                            meta,
                            node_id,
                            vm_id,
                        },
                        "node-a",
                    ),
                    operation_id,
                ))
                .await
        }
        PowerRpc::Resume => {
            server
                .resume_vm(with_op(
                    peer_request(
                        proto::ResumeVmRequest {
                            meta,
                            node_id,
                            vm_id,
                        },
                        "node-a",
                    ),
                    operation_id,
                ))
                .await
        }
        PowerRpc::Delete => {
            server
                .delete_vm(with_op(
                    peer_request(
                        proto::DeleteVmRequest {
                            meta,
                            node_id,
                            vm_id,
                            force: false,
                        },
                        "node-a",
                    ),
                    operation_id,
                ))
                .await
        }
    }
}

async fn seed_vm(pool: &StorePool, vm_id: &str, node_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(node_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("seed vm");
}

async fn vm_desired_power_state(pool: &StorePool, vm_id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT desired_power_state FROM vm_desired_state WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(pool)
        .await
        .expect("query vm desired power state")
}

/// #706 PR 6: the VM power RPCs commit the request's pre-minted outbox row
/// inside the same transaction as the power-state intent. The evidence is
/// therefore durable exactly when the state change is, and the adapter must
/// not write a second (direct) row.
#[tokio::test]
async fn server_audit_vm_power_rpcs_adopt_outbox_per_rpc() {
    for rpc in [
        PowerRpc::Start,
        PowerRpc::Stop,
        PowerRpc::Reboot,
        PowerRpc::Pause,
        PowerRpc::Resume,
        PowerRpc::Delete,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        seed_vm(&db.pool, "vm-a", "node-a").await;
        let server = adopted_lifecycle_server(&db);
        let op = format!("op-{rpc:?}");

        call_power_rpc(&server, rpc, "vm-a", &op)
            .await
            .expect("the adopted power RPC succeeds");

        assert_eq!(
            vm_desired_power_state(&db.pool, "vm-a").await.as_deref(),
            Some(rpc.desired_power()),
            "{rpc:?}: the intent must apply the RPC's desired power state"
        );

        assert!(
            audit_rows(&db.pool).await.is_empty(),
            "{rpc:?}: adopted success skips the post-hoc direct insert"
        );
        let rows = outbox_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{rpc:?}: exactly one outbox row");
        let row = &rows[0];
        assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
        assert!(
            !row.audit_id.is_empty() && row.audit_id != row.outbox_id,
            "{rpc:?}: a separate audit_id was pre-minted"
        );
        let payload = row.parse_payload().expect("payload parses");
        let action = rpc.action();
        assert_eq!(payload.action, action);
        assert_eq!(
            payload.path,
            format!("chv.controlplane.node.v1.LifecycleService/{action}")
        );
        assert_eq!(payload.actor_id, "node-a");
        assert_eq!(payload.actor_role, "node");
        assert_eq!(payload.resource_kind.as_deref(), Some("vm"));
        assert_eq!(payload.resource_id.as_deref(), Some("vm-a"));
        assert_eq!(payload.operation_id.as_deref(), Some(op.as_str()));
        assert_eq!(payload.outcome, "success");
        assert_eq!(payload.status_code, 200);
        assert_metadata_is_allowlisted(&payload.metadata, "mtls");

        let dispatched = dispatch_one(&db, row.created_at_ms).await;
        assert_eq!(
            dispatched[0].audit_id, row.audit_id,
            "{rpc:?}: dispatch reuses the pre-minted audit_id"
        );
        assert_eq!(dispatched[0].action, action);
        let again = dispatcher(&db.pool)
            .dispatch_pass(row.created_at_ms + 60_000)
            .await
            .expect("second pass");
        assert_eq!(again, 0, "{rpc:?}: a dispatched row is never replayed");
        assert_eq!(
            audit_rows(&db.pool).await.len(),
            1,
            "{rpc:?}: no double write"
        );
    }
}

/// #706 PR 6: the intent patch and the outbox enqueue are one transaction.
/// When the enqueue fails, the power-state write must roll back — no state
/// change without its evidence — and the failed request is recorded by the
/// adapter's direct fallback exactly once.
#[tokio::test]
async fn server_audit_vm_power_rpc_rolls_back_intent_when_outbox_enqueue_fails() {
    for rpc in [
        PowerRpc::Start,
        PowerRpc::Stop,
        PowerRpc::Reboot,
        PowerRpc::Pause,
        PowerRpc::Resume,
        PowerRpc::Delete,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        seed_vm(&db.pool, "vm-a", "node-a").await;
        // Make only the outbox unavailable: the power-state patch itself would
        // still succeed, so only the shared transaction can prevent the write.
        sqlx::query("DROP TABLE audit_outbox")
            .execute(&db.pool)
            .await
            .expect("drop outbox table");
        let server = adopted_lifecycle_server(&db);

        let status = call_power_rpc(&server, rpc, "vm-a", "op-rollback")
            .await
            .expect_err("a failed evidence enqueue must fail the RPC");
        assert_eq!(status.code(), Code::Internal, "{rpc:?}");

        let intent_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state WHERE vm_id = 'vm-a'")
                .fetch_one(&db.pool)
                .await
                .expect("count desired-state rows");
        assert_eq!(
            intent_rows, 0,
            "{rpc:?}: the power-state intent must roll back with the failed enqueue"
        );

        let rows = audit_rows(&db.pool).await;
        assert_eq!(
            rows.len(),
            1,
            "{rpc:?}: the failed request is still recorded exactly once"
        );
        assert_eq!(rows[0].action, rpc.action());
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 500);
    }
}

/// #706 PR 6: a refusal before the intent (here the VM row is missing, so
/// the desired-state FK refuses) leaves no outbox row; the adapter's direct
/// path records the failure once.
#[tokio::test]
async fn server_audit_vm_power_rpc_failure_writes_one_direct_row_and_no_outbox() {
    for rpc in [
        PowerRpc::Start,
        PowerRpc::Stop,
        PowerRpc::Reboot,
        PowerRpc::Pause,
        PowerRpc::Resume,
        PowerRpc::Delete,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        let server = adopted_lifecycle_server(&db);

        let status = call_power_rpc(&server, rpc, "vm-missing", "op-missing")
            .await
            .expect_err("a VM lifecycle RPC for an unknown VM must fail");
        assert_eq!(status.code(), Code::NotFound, "{rpc:?}: got {status:?}");

        assert!(
            outbox_rows(&db.pool).await.is_empty(),
            "{rpc:?}: a rolled-back intent must not leave outbox evidence"
        );
        let rows = audit_rows(&db.pool).await;
        assert_eq!(
            rows.len(),
            1,
            "{rpc:?}: the failed request is still recorded exactly once"
        );
        assert_eq!(rows[0].action, rpc.action());
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 404);
        assert_eq!(rows[0].operation_id.as_deref(), Some("op-missing"));
    }
}

#[tokio::test]
async fn server_audit_volume_snapshot_family_adopts_outbox_per_rpc() {
    for rpc in [
        SnapshotRpc::Snapshot,
        SnapshotRpc::Restore,
        SnapshotRpc::Delete,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        // No pre-existing marker: the apply below proves the intent write
        // (and the per-volume single-owner rule is satisfied).
        let op = format!("op-{rpc:?}");
        seed_snapshot_volume(&db.pool, "vol-a", "node-a", 1, None, None, None).await;
        let server = adopted_lifecycle_server(&db);

        call_snapshot_rpc(&server, rpc, &op)
            .await
            .expect("the adopted snapshot-family RPC succeeds");

        let owner: String =
            sqlx::query_scalar("SELECT operation_id FROM operations WHERE idempotency_key = ?1")
                .bind(format!("request:{op}"))
                .fetch_one(&db.pool)
                .await
                .expect("read the accepted operation id");
        let (snapshot_op, snapshot_name, snapshot_operation_id, status, _generation) =
            snapshot_state(&db.pool, "vol-a").await;
        assert_eq!(
            snapshot_op.as_deref(),
            Some(rpc.op()),
            "{rpc:?}: the intent must apply the RPC's snapshot op"
        );
        assert_eq!(
            snapshot_name.as_deref(),
            Some("snap-1"),
            "{rpc:?}: the intent must apply the request's snapshot name"
        );
        assert_eq!(
            snapshot_operation_id.as_deref(),
            Some(owner.as_str()),
            "{rpc:?}: the intent must record the accepting operation as the marker owner"
        );
        assert_eq!(status, None, "{rpc:?}: the desired status is untouched");

        assert!(
            audit_rows(&db.pool).await.is_empty(),
            "{rpc:?}: adopted success skips the post-hoc direct insert"
        );
        let rows = outbox_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{rpc:?}: exactly one outbox row");
        let row = &rows[0];
        assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
        assert!(
            !row.audit_id.is_empty() && row.audit_id != row.outbox_id,
            "{rpc:?}: a separate audit_id was pre-minted"
        );
        let payload = row.parse_payload().expect("payload parses");
        let action = rpc.action();
        assert_eq!(payload.action, action);
        assert_eq!(
            payload.path,
            format!("chv.controlplane.node.v1.LifecycleService/{action}")
        );
        assert_eq!(payload.actor_id, "node-a");
        assert_eq!(payload.actor_role, "node");
        assert_eq!(payload.resource_kind.as_deref(), Some("volume"));
        assert_eq!(payload.resource_id.as_deref(), Some("vol-a"));
        assert_eq!(payload.operation_id.as_deref(), Some(op.as_str()));
        assert_eq!(payload.outcome, "success");
        assert_eq!(payload.status_code, 200);
        assert_metadata_is_allowlisted(&payload.metadata, "mtls");

        let dispatched = dispatch_one(&db, row.created_at_ms).await;
        assert_eq!(
            dispatched[0].audit_id, row.audit_id,
            "{rpc:?}: dispatch reuses the pre-minted audit_id"
        );
        assert_eq!(dispatched[0].action, action);

        let again = dispatcher(&db.pool)
            .dispatch_pass(row.created_at_ms + 60_000)
            .await
            .expect("second pass");
        assert_eq!(again, 0, "{rpc:?}: a dispatched row is never replayed");
        assert_eq!(
            audit_rows(&db.pool).await.len(),
            1,
            "{rpc:?}: no double write"
        );
    }
}

#[tokio::test]
async fn server_audit_volume_snapshot_tombstone_writes_one_direct_row_and_no_outbox() {
    for rpc in [
        SnapshotRpc::Snapshot,
        SnapshotRpc::Restore,
        SnapshotRpc::Delete,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        // A `Deleting` tombstone blocks the patch at the SQL level; the
        // generation guard would allow the write, so this exercises the
        // tombstone arm (and its in-transaction check) specifically.
        seed_snapshot_volume(&db.pool, "vol-a", "node-a", 1, Some("Deleting"), None, None).await;
        let server = adopted_lifecycle_server(&db);

        let status = call_snapshot_rpc(&server, rpc, "op-tombstone")
            .await
            .expect_err("a snapshot-family intent over a tombstone must fail");
        assert_eq!(
            status.code(),
            Code::AlreadyExists,
            "{rpc:?}: the tombstone refusal is the loud Conflict"
        );
        assert!(
            status.message().contains("volume is deleting"),
            "{rpc:?}: the refusal must be the tombstone arm, got: {}",
            status.message()
        );

        assert!(
            outbox_rows(&db.pool).await.is_empty(),
            "{rpc:?}: the rolled-back intent enqueues nothing"
        );
        let rows = audit_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{rpc:?}: exactly one direct failed row");
        assert_eq!(rows[0].action, rpc.action());
        assert_eq!(rows[0].outcome, "failed");
        assert_eq!(rows[0].status_code, 409);
        assert_eq!(rows[0].resource_kind.as_deref(), Some("volume"));
        assert_eq!(rows[0].resource_id.as_deref(), Some("vol-a"));

        let state = snapshot_state(&db.pool, "vol-a").await;
        assert_eq!(
            state,
            (None, None, None, Some("Deleting".into()), 1),
            "{rpc:?}: the tombstone must survive the refused patch byte-for-byte"
        );

        // The existing failure machinery still journals the intent failure.
        let (operation_status, error_code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_type = $1")
                .bind(rpc.action())
                .fetch_one(&db.pool)
                .await
                .expect("operation row exists");
        assert_eq!(operation_status, "Failed");
        assert_eq!(error_code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    }
}

#[tokio::test]
async fn server_audit_snapshot_restore_capability_denial_writes_one_direct_row_and_no_outbox() {
    let db = TestDb::new().await;
    // E04 moved snapshot-create and clone onto the Core journal path, so
    // the remaining pre-journaling core-managed refusals are restore and
    // delete-snapshot (`ensure_volume_snapshot_family_supported`). Restore
    // is representative of that shared pre-check.
    seed_core_managed_node(&db, "node-a").await;
    seed_snapshot_volume(
        &db.pool,
        "vol-a",
        "node-a",
        1,
        None,
        Some("seed"),
        Some("seed-name"),
    )
    .await;
    let server = adopted_lifecycle_server(&db);

    let status = call_snapshot_rpc(&server, SnapshotRpc::Restore, "op-capability-denied")
        .await
        .expect_err("a core-managed node must refuse the restore before journaling");
    assert_eq!(
        status.code(),
        Code::InvalidArgument,
        "the accept-time capability rejection is a 400"
    );
    assert!(
        status.message().contains("core-managed"),
        "got: {}",
        status.message()
    );

    // The rejection is recorded exactly once on the direct path: the
    // pre-check runs before the operation row and before any adopted
    // enqueue, so there is no ticket and no outbox row.
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct failed row");
    assert_eq!(rows[0].action, "RestoreVolume");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 400);
    assert_eq!(rows[0].resource_kind.as_deref(), Some("volume"));
    assert_eq!(rows[0].resource_id.as_deref(), Some("vol-a"));
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a pre-journaling rejection enqueues nothing"
    );

    // No operation row and no intent: the journaling half is pinned in
    // `tests.rs`; here we prove the volume row survives byte-for-byte.
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&db.pool)
        .await
        .expect("count operations");
    assert_eq!(operations, 0, "the rejection must not journal an operation");
    assert_eq!(
        snapshot_state(&db.pool, "vol-a").await,
        (Some("seed".into()), Some("seed-name".into()), None, None, 1),
        "the rejected request must leave the volume row unchanged"
    );
}

/// #988 round 2 (medium 3): the intent write commits the `snapshot_op` marker,
/// then the guarded `Pending -> Accepted` transition errors. The operation must
/// not be left `Pending` (unclaimable) with a live marker: the failure cleanup
/// terminalises it and clears the marker atomically.
#[tokio::test]
async fn accept_failure_terminalises_the_operation_and_clears_its_snapshot_marker() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_snapshot_volume(&db.pool, "vol-a", "node-a", 1, None, None, None).await;
    let service = lifecycle_impl(&db);

    // Deterministically fail only the `Accepted` transition, after the intent
    // (marker + operation row) committed.
    sqlx::query(
        "CREATE TRIGGER force_accept_failure \
         BEFORE UPDATE ON operations \
         WHEN NEW.status = 'Accepted' \
         BEGIN SELECT RAISE(ABORT, 'forced accept failure'); END",
    )
    .execute(&db.pool)
    .await
    .expect("install accept-failure trigger");

    let result = service
        .restore_volume(
            proto::RestoreVolumeRequest {
                meta: Some(node_transition_meta("node-a", "op-988-accept-fail")),
                node_id: "node-a".into(),
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
            None,
        )
        .await;
    assert!(result.is_err(), "the accept error must propagate");

    // The operation id is derived from the request's idempotency key; there is
    // exactly one row in this database.
    let (operation_id, status, code): (String, String, Option<String>) =
        sqlx::query_as("SELECT operation_id, status, error_code FROM operations")
            .fetch_one(&db.pool)
            .await
            .expect("read operation");
    assert_eq!(
        status, "Failed",
        "an accept failure must not leave an unclaimable Pending row ({operation_id})"
    );
    assert_eq!(code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));

    let (snapshot_op, snapshot_name, snapshot_operation_id, _status, _generation) =
        snapshot_state(&db.pool, "vol-a").await;
    assert_eq!(
        (snapshot_op, snapshot_name, snapshot_operation_id),
        (None, None, None),
        "the terminal failure must clear the marker the intent write committed"
    );
}

/// #988 round 3 (medium 2): a tombstone can commit a terminal
/// `Failed/NODE_REMOVED` row between the intent write and the accept
/// transition. The accept-failure cleanup is active-only, so it must leave
/// that outcome (and its error code) authoritative instead of overwriting it
/// with `INTENT_PERSISTENCE_FAILED`. The simulated tombstone also clears the
/// snapshot marker in its own transaction (as the real removal does); the
/// losing cleanup must leave that alone rather than re-clearing. `RAISE(FAIL)`
/// keeps the trigger's own updates while failing the outer statement, which
/// deterministically models "removal committed first, accept then errored".
#[tokio::test]
async fn accept_failure_does_not_overwrite_a_concurrent_node_removal() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_snapshot_volume(&db.pool, "vol-a", "node-a", 1, None, None, None).await;
    let service = lifecycle_impl(&db);

    sqlx::query(
        "CREATE TRIGGER force_accept_failure_after_removal \
         BEFORE UPDATE ON operations \
         WHEN NEW.status = 'Accepted' \
         BEGIN \
           UPDATE operations \
           SET status = 'Failed', \
               error_code = 'NODE_REMOVED', \
               error_message = 'node removed', \
               completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') \
           WHERE operation_id = NEW.operation_id; \
           UPDATE volume_desired_state \
           SET snapshot_op = NULL, snapshot_name = NULL, \
               snapshot_operation_id = NULL \
           WHERE volume_id = 'vol-a'; \
           SELECT RAISE(FAIL, 'forced accept failure after removal'); \
         END",
    )
    .execute(&db.pool)
    .await
    .expect("install removal-race trigger");

    let result = service
        .restore_volume(
            proto::RestoreVolumeRequest {
                meta: Some(node_transition_meta("node-a", "op-988-accept-removed")),
                node_id: "node-a".into(),
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
            None,
        )
        .await;
    assert!(result.is_err(), "the accept error must propagate unchanged");

    let (status, code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, error_code, completed_at FROM operations")
            .fetch_one(&db.pool)
            .await
            .expect("read operation");
    assert_eq!(status, "Failed");
    assert_eq!(
        code.as_deref(),
        Some("NODE_REMOVED"),
        "the accept-failure cleanup must not overwrite the removal outcome"
    );
    assert!(
        completed_at.is_some(),
        "the removal's terminal stamp must be kept"
    );

    let (snapshot_op, snapshot_name, snapshot_operation_id, _status, _generation) =
        snapshot_state(&db.pool, "vol-a").await;
    assert_eq!(
        (snapshot_op, snapshot_name, snapshot_operation_id),
        (None, None, None),
        "the cleanup still clears the marker its intent write committed"
    );
}

#[tokio::test]
async fn server_audit_volume_snapshot_crash_replay_writes_exactly_one_row() {
    for rpc in [
        SnapshotRpc::Snapshot,
        SnapshotRpc::Restore,
        SnapshotRpc::Delete,
    ] {
        let db = TestDb::new().await;
        seed_node(&db, "node-a", None).await;
        seed_snapshot_volume(&db.pool, "vol-a", "node-a", 1, None, None, None).await;
        let service = lifecycle_impl(&db);

        // Deterministic crash: commit the intent + outbox row, then never
        // run the adapter's `finish_audited` (the process died before it).
        let now = chv_common::now_unix_ms();
        let outbox_id = format!("ob-snapshot-crash-{rpc:?}");
        let audit_id = format!("audit-snapshot-crash-{rpc:?}");
        let insert = snapshot_audit_insert(&outbox_id, &audit_id, rpc.action(), now);
        let committed = std::sync::atomic::AtomicBool::new(false);
        let coupling = AdoptedAudit::new(&insert, &committed);
        let meta = Some(node_transition_meta("node-a", "op-snapshot-crash"));

        match rpc {
            SnapshotRpc::Snapshot => service
                .snapshot_volume(
                    proto::SnapshotVolumeRequest {
                        meta,
                        node_id: "node-a".into(),
                        volume_id: "vol-a".into(),
                        snapshot_name: "snap-1".into(),
                    },
                    Some(&coupling),
                )
                .await
                .expect("intent commits with its outbox row"),
            SnapshotRpc::Restore => service
                .restore_volume(
                    proto::RestoreVolumeRequest {
                        meta,
                        node_id: "node-a".into(),
                        volume_id: "vol-a".into(),
                        snapshot_name: "snap-1".into(),
                    },
                    Some(&coupling),
                )
                .await
                .expect("intent commits with its outbox row"),
            SnapshotRpc::Delete => service
                .delete_volume_snapshot(
                    proto::DeleteVolumeSnapshotRequest {
                        meta,
                        node_id: "node-a".into(),
                        volume_id: "vol-a".into(),
                        snapshot_name: "snap-1".into(),
                    },
                    Some(&coupling),
                )
                .await
                .expect("intent commits with its outbox row"),
        };
        assert!(
            coupling.was_committed(),
            "{rpc:?}: the service marks the enqueue committed"
        );
        let owner: String =
            sqlx::query_scalar("SELECT operation_id FROM operations WHERE idempotency_key = ?1")
                .bind("request:op-snapshot-crash")
                .fetch_one(&db.pool)
                .await
                .expect("read the journaled operation id");
        let (snapshot_op, snapshot_name, snapshot_operation_id, _status, _generation) =
            snapshot_state(&db.pool, "vol-a").await;
        assert_eq!(snapshot_op.as_deref(), Some(rpc.op()));
        assert_eq!(
            snapshot_name.as_deref(),
            Some("snap-1"),
            "{rpc:?}: the patch persists the request's snapshot_name"
        );
        assert_eq!(
            snapshot_operation_id.as_deref(),
            Some(owner.as_str()),
            "{rpc:?}: the patch persists the accepting operation as the marker owner"
        );

        assert!(audit_rows(&db.pool).await.is_empty(), "no post-hoc row yet");
        let pending = outbox_rows(&db.pool).await;
        assert_eq!(pending.len(), 1);

        let rows = dispatch_one(&db, pending[0].created_at_ms).await;
        assert_eq!(rows[0].audit_id, audit_id);
        assert_eq!(rows[0].action, rpc.action());
        assert_eq!(rows[0].operation_id.as_deref(), Some("op-snapshot-crash"));

        let again = dispatcher(&db.pool)
            .dispatch_pass(pending[0].created_at_ms + 60_000)
            .await
            .expect("second pass");
        assert_eq!(again, 0);
        assert_eq!(audit_rows(&db.pool).await.len(), 1);
    }
}

#[tokio::test]
async fn server_audit_volume_snapshot_post_commit_failure_patches_the_committed_row() {
    let db = TestDb::new().await;
    // Only `SnapshotVolume` is exercised: all three snapshot-family RPCs
    // reach the same `finish_audited` patch path (PR 3c), so one arm
    // covers the behaviour.
    // The mock commits the outbox row and then fails. The real wire macro
    // must patch that row instead of inserting a second one.
    let server = LifecycleServer::new(Arc::new(MockLifecycle {
        enqueue_then_fail: Some(db.pool.clone()),
        ..Default::default()
    }))
    .with_audit(AuditLogRepository::new(db.pool.clone()));

    let status = server
        .snapshot_volume(node_transition_request(
            proto::SnapshotVolumeRequest {
                meta: Some(node_transition_meta("node-a", "op-snapshot-post-commit")),
                node_id: "node-a".into(),
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
            "node-a",
            "op-snapshot-post-commit",
        ))
        .await
        .expect_err("the service failure must be preserved");
    assert_eq!(status.code(), Code::Internal);

    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "a present outbox row suppresses the direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(
        payload.outcome, "failed",
        "the commit-time success prediction is patched"
    );
    assert_eq!(payload.status_code, 500);
    assert_eq!(payload.action, "SnapshotVolume");
    assert_eq!(payload.resource_kind.as_deref(), Some("volume"));
    assert_eq!(payload.resource_id.as_deref(), Some("vol-a"));

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].outcome, "failed");
    assert_eq!(dispatched[0].status_code, 500);
}

#[tokio::test]
async fn server_audit_volume_snapshot_oversized_payload_rolls_back_the_intent() {
    let db = TestDb::new().await;
    // Only `SnapshotVolume` is exercised: all three snapshot-family RPCs
    // enqueue through the same `enqueue_on_tx::validate` bound, so one arm
    // covers the behaviour.
    seed_node(&db, "node-a", None).await;
    seed_snapshot_volume(&db.pool, "vol-a", "node-a", 1, None, None, None).await;
    let service = lifecycle_impl(&db);

    let now = chv_common::now_unix_ms();
    let mut oversized = snapshot_audit_insert(
        "ob-snapshot-oversized",
        "audit-snapshot-oversized",
        "SnapshotVolume",
        now,
    );
    // > the 16 KiB payload bound enforced by `enqueue_on_tx`.
    oversized.payload.metadata = "x".repeat(16 * 1024 + 1);
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&oversized, &committed);

    let error = service
        .snapshot_volume(
            proto::SnapshotVolumeRequest {
                meta: Some(node_transition_meta("node-a", "op-snapshot-oversized")),
                node_id: "node-a".into(),
                volume_id: "vol-a".into(),
                snapshot_name: "snap-1".into(),
            },
            Some(&coupling),
        )
        .await
        .expect_err("oversized evidence must fail the mutation closed");
    assert!(
        matches!(
            error,
            ControlPlaneServiceError::Store(StoreError::InvalidConfiguration { .. })
        ),
        "expected the store's payload validation error, got {error:?}"
    );

    let state = snapshot_state(&db.pool, "vol-a").await;
    assert_eq!(
        state,
        (None, None, None, None, 1),
        "the intent must roll back with the evidence"
    );
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "no outbox row survives the rollback"
    );
    assert!(!coupling.was_committed());
}

#[tokio::test]
async fn server_audit_unadopted_create_vm_writes_one_direct_row_and_no_outbox() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::CreateVmRequest {
            meta: Some(meta("op-create-unadopted")),
            node_id: "node-a".into(),
            vm: None,
        },
        "node-a",
    );
    // `CreateVm` stays post-hoc: the mock returns Unsupported, and the
    // adapter records that one direct row without touching the outbox.
    // (The clone/attach/snapshot/migrate family is adopted; its coupling
    // is pinned at the store tier and by the routed BFF test.)
    server
        .create_vm(request)
        .await
        .expect_err("the mock create is unimplemented");

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "unadopted RPCs never touch the outbox"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct row, as before");
    assert_eq!(rows[0].action, "CreateVm");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 501);
    assert_eq!(rows[0].resource_kind.as_deref(), Some("vm"));
}

// ---------------------------------------------------------------------------
// #706 PR 3b — reconcile RPCs coupled to the transactional audit outbox.
//
// These drive the *real* `ReconcileServiceImplementation`, so the outbox
// row is enqueued inside the desired-state write's transaction exactly as
// in production. `MockReconcile` above still covers the unadopted shape.
// ---------------------------------------------------------------------------

fn reconcile_impl(db: &TestDb) -> ReconcileServiceImplementation {
    ReconcileServiceImplementation::new(
        NodeRepository::new(db.pool.clone()),
        DesiredStateRepository::new(db.pool.clone()),
        EventRepository::new(db.pool.clone()),
        ObservedStateRepository::new(db.pool.clone()),
        OperationRepository::new(db.pool.clone()),
    )
}

fn adopted_reconcile_server(db: &TestDb) -> ReconcileServer {
    ReconcileServer::new(Arc::new(reconcile_impl(db)))
        .with_audit(AuditLogRepository::new(db.pool.clone()))
}

fn reconcile_meta(node_id: &str, operation_id: &str) -> proto::RequestMeta {
    proto::RequestMeta {
        operation_id: operation_id.into(),
        requested_by: "test-user".into(),
        target_node_id: node_id.into(),
        desired_state_version: "1".into(),
        request_unix_ms: 1_000,
    }
}

fn desired_state_fragment(
    resource_id: &str,
    kind: &str,
    generation: &str,
    spec_json: &str,
) -> proto::DesiredStateFragment {
    proto::DesiredStateFragment {
        id: resource_id.into(),
        kind: kind.into(),
        generation: generation.into(),
        spec_json: spec_json.as_bytes().to_vec(),
        policy_json: vec![],
        updated_at: String::new(),
        updated_by: String::new(),
    }
}

async fn seed_operation(
    pool: &StorePool,
    operation_id: &str,
    resource_kind: &str,
    resource_id: &str,
) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_at) \
         VALUES (?, ?, ?, ?, 'Test', 'Pending', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(resource_kind)
    .bind(resource_id)
    .execute(pool)
    .await
    .expect("seed operation");
}

async fn assert_single_dispatch(db: &TestDb, action: &str) -> AuditLogRow {
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    let row = &rows[0];
    assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
    let dispatched = dispatch_one(db, row.created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, row.audit_id, "audit_id is reused");
    assert_eq!(dispatched[0].action, action);
    assert_eq!(dispatched[0].outcome, "success");
    assert_eq!(dispatched[0].status_code, 200);

    // Replay is a no-op: the full path wrote exactly one evidence row.
    let again = dispatcher(&db.pool)
        .dispatch_pass(row.created_at_ms + 60_000)
        .await
        .expect("second pass");
    assert_eq!(again, 0, "a dispatched row is never replayed");
    assert_eq!(audit_rows(&db.pool).await.len(), 1, "no double write");
    dispatched[0].clone()
}

#[tokio::test]
async fn server_audit_reconcile_apply_node_desired_state_adopts_outbox() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_operation(&db.pool, "op-node-adopted", "node", "node-a").await;
    let server = adopted_reconcile_server(&db);

    let mut request = peer_request(
        proto::ApplyNodeDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "op-node-adopted")),
            node_id: "node-a".into(),
            fragment: Some(desired_state_fragment(
                "node-a",
                "node",
                "1",
                r#"{"desired_state":"TenantReady"}"#,
            )),
        },
        "node-a",
    );
    request.metadata_mut().insert(
        chv_common::OPERATION_ID_METADATA_KEY,
        "op-node-adopted".parse().expect("metadata value"),
    );
    server
        .apply_node_desired_state(request)
        .await
        .expect("apply node desired state succeeds");

    // The desired-state write committed and the adapter wrote no direct row.
    let (state,): (String,) =
        sqlx::query_as("SELECT desired_state FROM node_desired_state WHERE node_id = 'node-a'")
            .fetch_one(&db.pool)
            .await
            .expect("read node desired state");
    assert_eq!(state, "TenantReady");
    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");

    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "ApplyNodeDesiredState");
    assert_eq!(
        payload.path,
        "chv.controlplane.node.v1.ReconcileService/ApplyNodeDesiredState"
    );
    assert_eq!(payload.actor_id, "node-a");
    assert_eq!(payload.actor_role, "node");
    assert_eq!(payload.resource_kind.as_deref(), Some("node"));
    assert_eq!(payload.resource_id.as_deref(), Some("node-a"));
    assert_eq!(payload.operation_id.as_deref(), Some("op-node-adopted"));
    assert_metadata_is_allowlisted(&payload.metadata, "mtls");

    assert_single_dispatch(&db, "ApplyNodeDesiredState").await;
}

#[tokio::test]
async fn server_audit_reconcile_apply_vm_desired_state_adopts_outbox() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_operation(&db.pool, "op-vm-adopted", "vm", "vm-1").await;
    let server = adopted_reconcile_server(&db);

    let request = peer_request(
        proto::ApplyVmDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "op-vm-adopted")),
            node_id: "node-a".into(),
            vm_id: "vm-1".into(),
            fragment: Some(desired_state_fragment(
                "vm-1",
                "vm",
                "2",
                r#"{"cpu_count":2,"memory_bytes":4294967296,"image_ref":"ubuntu"}"#,
            )),
        },
        "node-a",
    );
    server
        .apply_vm_desired_state(request)
        .await
        .expect("apply vm desired state succeeds");

    let (generation,): (i64,) =
        sqlx::query_as("SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-1'")
            .fetch_one(&db.pool)
            .await
            .expect("read vm desired state");
    assert_eq!(generation, 2);
    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");

    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "ApplyVmDesiredState");
    assert_eq!(payload.resource_kind.as_deref(), Some("vm"));
    assert_eq!(payload.resource_id.as_deref(), Some("vm-1"));
    assert_eq!(payload.outcome, "success");

    assert_single_dispatch(&db, "ApplyVmDesiredState").await;
}

#[tokio::test]
async fn server_audit_reconcile_apply_volume_desired_state_adopts_outbox() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_operation(&db.pool, "op-vol-adopted", "volume", "vol-1").await;
    let server = adopted_reconcile_server(&db);

    let request = peer_request(
        proto::ApplyVolumeDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "op-vol-adopted")),
            node_id: "node-a".into(),
            volume_id: "vol-1".into(),
            fragment: Some(desired_state_fragment(
                "vol-1",
                "volume",
                "3",
                r#"{"capacity_bytes":1073741824,"volume_kind":"disk"}"#,
            )),
        },
        "node-a",
    );
    server
        .apply_volume_desired_state(request)
        .await
        .expect("apply volume desired state succeeds");

    let (generation,): (i64,) = sqlx::query_as(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-1'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read volume desired state");
    assert_eq!(generation, 3);
    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");

    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "ApplyVolumeDesiredState");
    assert_eq!(payload.resource_kind.as_deref(), Some("volume"));
    assert_eq!(payload.resource_id.as_deref(), Some("vol-1"));

    assert_single_dispatch(&db, "ApplyVolumeDesiredState").await;
}

#[tokio::test]
async fn server_audit_reconcile_apply_network_desired_state_adopts_outbox() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_operation(&db.pool, "op-net-adopted", "network", "net-1").await;
    let server = adopted_reconcile_server(&db);

    let request = peer_request(
        proto::ApplyNetworkDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "op-net-adopted")),
            node_id: "node-a".into(),
            network_id: "net-1".into(),
            fragment: Some(desired_state_fragment(
                "net-1",
                "network",
                "4",
                r#"{"network_class":"overlay"}"#,
            )),
        },
        "node-a",
    );
    server
        .apply_network_desired_state(request)
        .await
        .expect("apply network desired state succeeds");

    let (generation,): (i64,) = sqlx::query_as(
        "SELECT desired_generation FROM network_desired_state WHERE network_id = 'net-1'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read network desired state");
    assert_eq!(generation, 4);
    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");

    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "ApplyNetworkDesiredState");
    assert_eq!(payload.resource_kind.as_deref(), Some("network"));
    assert_eq!(payload.resource_id.as_deref(), Some("net-1"));

    assert_single_dispatch(&db, "ApplyNetworkDesiredState").await;
}

#[tokio::test]
async fn server_audit_reconcile_acknowledge_adopts_outbox() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    sqlx::query(
        "INSERT INTO node_observed_state (node_id, observed_generation, observed_state) \
         VALUES ('node-a', 1, 'TenantReady')",
    )
    .execute(&db.pool)
    .await
    .expect("seed observed state");
    seed_operation(&db.pool, "op-ack-adopted", "node", "node-a").await;
    let server = adopted_reconcile_server(&db);

    let request = peer_request(
        proto::AcknowledgeDesiredStateVersionRequest {
            meta: Some(reconcile_meta("node-a", "op-ack-adopted")),
            node_id: "node-a".into(),
            fragment_kind: "node".into(),
            fragment_id: "node-a".into(),
            observed_generation: "5".into(),
            apply_status: "ok".into(),
        },
        "node-a",
    );
    server
        .acknowledge_desired_state_version(request)
        .await
        .expect("acknowledge succeeds");

    let (generation,): (i64,) = sqlx::query_as(
        "SELECT observed_generation FROM node_observed_state WHERE node_id = 'node-a'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read observed state");
    assert_eq!(generation, 5);
    assert!(audit_rows(&db.pool).await.is_empty(), "no direct insert");

    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "AcknowledgeDesiredStateVersion");
    assert_eq!(
        payload.path,
        "chv.controlplane.node.v1.ReconcileService/AcknowledgeDesiredStateVersion"
    );
    assert_eq!(payload.resource_kind.as_deref(), Some("node"));
    assert_eq!(payload.resource_id.as_deref(), Some("node-a"));

    assert_single_dispatch(&db, "AcknowledgeDesiredStateVersion").await;
}

#[tokio::test]
async fn server_audit_reconcile_stale_generation_rolls_back_and_writes_one_failed_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-stale', 'vm-stale')")
        .execute(&db.pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, requested_at, updated_at) \
         VALUES ('vm-stale', 10, strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&db.pool)
    .await
    .expect("seed desired state");
    let server = adopted_reconcile_server(&db);

    let request = peer_request(
        proto::ApplyVmDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "")),
            node_id: "node-a".into(),
            vm_id: "vm-stale".into(),
            fragment: Some(desired_state_fragment(
                "vm-stale",
                "vm",
                "1",
                r#"{"cpu_count":2}"#,
            )),
        },
        "node-a",
    );
    let status = server
        .apply_vm_desired_state(request)
        .await
        .expect_err("a stale fragment must be refused");
    assert_eq!(status.code(), Code::Internal);

    // The stale-generation error rolled the whole transaction back: no
    // desired-state write, no outbox row. The adapter records the failed
    // request exactly once on the direct path.
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a rolled-back mutation enqueues nothing"
    );
    let (generation,): (i64,) =
        sqlx::query_as("SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-stale'")
            .fetch_one(&db.pool)
            .await
            .expect("read desired state");
    assert_eq!(generation, 10, "the stale write must not commit");
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct failed row");
    assert_eq!(rows[0].action, "ApplyVmDesiredState");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(rows[0].resource_id.as_deref(), Some("vm-stale"));
}

#[tokio::test]
async fn server_audit_reconcile_acknowledge_missing_observed_row_writes_one_failed_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    let server = adopted_reconcile_server(&db);

    let request = peer_request(
        proto::AcknowledgeDesiredStateVersionRequest {
            meta: Some(reconcile_meta("node-a", "")),
            node_id: "node-a".into(),
            fragment_kind: "node".into(),
            fragment_id: "node-a".into(),
            observed_generation: "5".into(),
            apply_status: "ok".into(),
        },
        "node-a",
    );
    let status = server
        .acknowledge_desired_state_version(request)
        .await
        .expect_err("no observed-state row means NotFound");
    assert_eq!(status.code(), Code::NotFound);

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a rejected acknowledgement enqueues nothing"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct failed row");
    assert_eq!(rows[0].action, "AcknowledgeDesiredStateVersion");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 404);
}

#[tokio::test]
async fn server_audit_reconcile_adopted_crash_replay_writes_exactly_one_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    let service = reconcile_impl(&db);

    // Deterministic crash: commit the desired-state write + outbox row,
    // then never run the adapter's `finish_audited` (the process died).
    let now = chv_common::now_unix_ms();
    let insert = AuditOutboxInsert {
        outbox_id: "ob-reconcile-crash".into(),
        audit_id: "audit-reconcile-crash".into(),
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "ApplyVolumeDesiredState".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.ReconcileService/ApplyVolumeDesiredState".into(),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-crash".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some("op-reconcile-crash".into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms: now,
    };
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&insert, &committed);
    service
        .apply_volume_desired_state(
            proto::ApplyVolumeDesiredStateRequest {
                meta: Some(reconcile_meta("node-a", "")),
                node_id: "node-a".into(),
                volume_id: "vol-crash".into(),
                fragment: Some(desired_state_fragment(
                    "vol-crash",
                    "volume",
                    "1",
                    r#"{"capacity_bytes":1024}"#,
                )),
            },
            Some(&coupling),
        )
        .await
        .expect("mutation commits with its outbox row");
    assert!(
        coupling.was_committed(),
        "the service marks the enqueue committed"
    );

    assert!(audit_rows(&db.pool).await.is_empty(), "no post-hoc row yet");
    let pending = outbox_rows(&db.pool).await;
    assert_eq!(pending.len(), 1);

    // The startup dispatcher pass replays the durable row exactly once.
    let rows = dispatch_one(&db, pending[0].created_at_ms).await;
    assert_eq!(rows[0].audit_id, "audit-reconcile-crash");
    assert_eq!(rows[0].action, "ApplyVolumeDesiredState");
    assert_eq!(rows[0].operation_id.as_deref(), Some("op-reconcile-crash"));

    let again = dispatcher(&db.pool)
        .dispatch_pass(pending[0].created_at_ms + 60_000)
        .await
        .expect("second pass");
    assert_eq!(again, 0);
    assert_eq!(audit_rows(&db.pool).await.len(), 1);
}

/// Reconcile service that enqueues + commits and then fails anyway. Not
/// reachable through the real implementation (the enqueue is its last
/// fallible step before the convergence event, which is a *later*
/// commit); the fixture pins the composition's patch contract.
struct ReconcileEnqueueThenFail {
    pool: StorePool,
}

#[tonic::async_trait]
impl ReconcileService for ReconcileEnqueueThenFail {
    async fn apply_node_desired_state(
        &self,
        _request: proto::ApplyNodeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn apply_vm_desired_state(
        &self,
        _request: proto::ApplyVmDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let audit = audit.expect("the adapter passes the coupling");
        let mut tx = self.pool.begin().await.expect("begin adopted tx");
        chv_controlplane_store::audit_outbox::enqueue_on_tx(&mut tx, audit.insert())
            .await
            .expect("enqueue evidence");
        tx.commit().await.expect("commit evidence");
        audit.mark_committed();
        Err(ControlPlaneServiceError::Internal(
            "post-commit failure".into(),
        ))
    }

    async fn apply_volume_desired_state(
        &self,
        _request: proto::ApplyVolumeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn apply_network_desired_state(
        &self,
        _request: proto::ApplyNetworkDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn acknowledge_desired_state_version(
        &self,
        _request: proto::AcknowledgeDesiredStateVersionRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }
}

#[tokio::test]
async fn server_audit_reconcile_post_commit_failure_patches_the_committed_row() {
    let db = TestDb::new().await;
    let server = ReconcileServer::new(Arc::new(ReconcileEnqueueThenFail {
        pool: db.pool.clone(),
    }))
    .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::ApplyVmDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "")),
            node_id: "node-a".into(),
            vm_id: "vm-post-commit".into(),
            fragment: Some(desired_state_fragment("vm-post-commit", "vm", "1", "{}")),
        },
        "node-a",
    );
    let status = server
        .apply_vm_desired_state(request)
        .await
        .expect_err("the service failure must be preserved");
    assert_eq!(status.code(), Code::Internal);

    // The committed row is the only evidence: no direct row was added.
    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "a present outbox row suppresses the direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(
        payload.outcome, "failed",
        "the commit-time success prediction is patched"
    );
    assert_eq!(payload.status_code, 500);
    assert_eq!(payload.action, "ApplyVmDesiredState");

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].outcome, "failed");
    assert_eq!(dispatched[0].status_code, 500);
}

/// An adopted reconcile write whose audit payload exceeds the store's
/// 16 KiB bound must fail closed: neither the desired-state row nor the
/// outbox row survives.
#[tokio::test]
async fn server_audit_reconcile_oversized_payload_rolls_back_the_adopted_write() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    let service = reconcile_impl(&db);

    let now = chv_common::now_unix_ms();
    let oversized = AuditOutboxInsert {
        outbox_id: "ob-reconcile-oversized".into(),
        audit_id: "audit-reconcile-oversized".into(),
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "ApplyVmDesiredState".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.ReconcileService/ApplyVmDesiredState".into(),
            resource_kind: Some("vm".into()),
            resource_id: Some("vm-oversized".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            // > the 16 KiB payload bound enforced by `enqueue_on_tx`.
            metadata: "x".repeat(16 * 1024 + 1),
        },
        created_at_ms: now,
    };
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&oversized, &committed);
    let error = service
        .apply_vm_desired_state(
            proto::ApplyVmDesiredStateRequest {
                meta: Some(reconcile_meta("node-a", "")),
                node_id: "node-a".into(),
                vm_id: "vm-oversized".into(),
                fragment: Some(desired_state_fragment("vm-oversized", "vm", "1", "{}")),
            },
            Some(&coupling),
        )
        .await
        .expect_err("oversized evidence must fail the mutation closed");
    assert!(
        matches!(
            &error,
            ControlPlaneServiceError::Internal(message)
                if message.contains("audit outbox payload")
        ),
        "expected the store's payload validation error, got {error:?}"
    );

    let (vms,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM vm_desired_state WHERE vm_id = 'vm-oversized'")
            .fetch_one(&db.pool)
            .await
            .expect("count desired state");
    assert_eq!(vms, 0, "the desired-state write must roll back");
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "no outbox row survives the rollback"
    );
    assert!(!coupling.was_committed());
}

// ---------------------------------------------------------------------------
// #706 review — the two check-error branches of `finish_adopted_grpc_audit`.
//
// The outbox lookup is made to fail deterministically by renaming the table
// inside the service fake (no sleeps, no race). This exercises exactly the
// `Err(error)` arm: a committed enqueue must not be duplicated on the direct
// path, and an uncommitted one must not vanish from the trail.
// ---------------------------------------------------------------------------

/// Reconcile fake that commits the evidence through the real store, then
/// hides `audit_outbox` so the adapter's check-or-insert `get` fails.
struct ReconcileCommitThenHideOutbox {
    pool: StorePool,
    audit_id: std::sync::Mutex<Option<String>>,
}

#[tonic::async_trait]
impl ReconcileService for ReconcileCommitThenHideOutbox {
    async fn apply_node_desired_state(
        &self,
        _request: proto::ApplyNodeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn apply_vm_desired_state(
        &self,
        _request: proto::ApplyVmDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let audit = audit.expect("the adapter passes the coupling");
        let audit_id = audit.insert().audit_id.clone();
        let mut tx = self.pool.begin().await.expect("begin adopted tx");
        chv_controlplane_store::audit_outbox::enqueue_on_tx(&mut tx, audit.insert())
            .await
            .expect("enqueue evidence");
        tx.commit().await.expect("commit evidence");
        audit.mark_committed();
        *self.audit_id.lock().expect("audit id lock") = Some(audit_id);
        sqlx::query("ALTER TABLE audit_outbox RENAME TO audit_outbox_hidden")
            .execute(&self.pool)
            .await
            .expect("hide outbox table");
        Ok(ok_ack())
    }

    async fn apply_volume_desired_state(
        &self,
        _request: proto::ApplyVolumeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn apply_network_desired_state(
        &self,
        _request: proto::ApplyNetworkDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn acknowledge_desired_state_version(
        &self,
        _request: proto::AcknowledgeDesiredStateVersionRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }
}

#[tokio::test]
async fn server_audit_reconcile_check_error_after_committed_enqueue_skips_direct_insert() {
    let db = TestDb::new().await;
    let fake = Arc::new(ReconcileCommitThenHideOutbox {
        pool: db.pool.clone(),
        audit_id: std::sync::Mutex::new(None),
    });
    let server =
        ReconcileServer::new(fake.clone()).with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::ApplyVmDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "")),
            node_id: "node-a".into(),
            vm_id: "vm-check-error".into(),
            fragment: Some(desired_state_fragment("vm-check-error", "vm", "1", "{}")),
        },
        "node-a",
    );
    // The adapter's `get` fails ("no such table"); `was_committed()` is
    // true, so it must skip the direct insert and preserve the 2xx.
    server
        .apply_vm_desired_state(request)
        .await
        .expect("a committed mutation stays successful when the check fails");

    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "a committed enqueue must not be double-written on the direct path"
    );

    // Restore the table: the durable row is still there for replay.
    sqlx::query("ALTER TABLE audit_outbox_hidden RENAME TO audit_outbox")
        .execute(&db.pool)
        .await
        .expect("restore outbox table");
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "the committed row survives the failed check");
    let expected_audit_id = fake
        .audit_id
        .lock()
        .expect("audit id lock")
        .clone()
        .expect("fake captured the ticket audit id");
    assert_eq!(rows[0].audit_id, expected_audit_id);

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(
        dispatched[0].audit_id, expected_audit_id,
        "replay reuses the pre-minted audit id"
    );
    assert_eq!(dispatched[0].action, "ApplyVmDesiredState");
    assert_eq!(dispatched[0].outcome, "success");
    assert_eq!(audit_rows(&db.pool).await.len(), 1, "exactly one row");
}

/// Reconcile fake that hides the outbox table and fails before enqueueing.
struct ReconcileHideOutboxThenFail {
    pool: StorePool,
}

#[tonic::async_trait]
impl ReconcileService for ReconcileHideOutboxThenFail {
    async fn apply_node_desired_state(
        &self,
        _request: proto::ApplyNodeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn apply_vm_desired_state(
        &self,
        _request: proto::ApplyVmDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        // No enqueue: the failure happens before any evidence is written.
        sqlx::query("ALTER TABLE audit_outbox RENAME TO audit_outbox_hidden")
            .execute(&self.pool)
            .await
            .expect("hide outbox table");
        Err(ControlPlaneServiceError::Internal(
            "pre-commit failure".into(),
        ))
    }

    async fn apply_volume_desired_state(
        &self,
        _request: proto::ApplyVolumeDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn apply_network_desired_state(
        &self,
        _request: proto::ApplyNetworkDesiredStateRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }

    async fn acknowledge_desired_state_version(
        &self,
        _request: proto::AcknowledgeDesiredStateVersionRequest,
        _audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        unreachable!("only apply_vm_desired_state is exercised")
    }
}

#[tokio::test]
async fn server_audit_reconcile_check_error_before_enqueue_falls_back_to_direct_insert() {
    let db = TestDb::new().await;
    let server = ReconcileServer::new(Arc::new(ReconcileHideOutboxThenFail {
        pool: db.pool.clone(),
    }))
    .with_audit(AuditLogRepository::new(db.pool.clone()));

    let request = peer_request(
        proto::ApplyVmDesiredStateRequest {
            meta: Some(reconcile_meta("node-a", "")),
            node_id: "node-a".into(),
            vm_id: "vm-check-error-uncommitted".into(),
            fragment: Some(desired_state_fragment(
                "vm-check-error-uncommitted",
                "vm",
                "1",
                "{}",
            )),
        },
        "node-a",
    );
    // The adapter's `get` fails; `was_committed()` is false, so the direct
    // insert must run and the service error must be preserved (no panic).
    let status = server
        .apply_vm_desired_state(request)
        .await
        .expect_err("the service failure must be preserved");
    assert_eq!(status.code(), Code::Internal);

    let rows = audit_rows(&db.pool).await;
    assert_eq!(
        rows.len(),
        1,
        "an uncommitted check error must fall back to exactly one direct row"
    );
    assert_eq!(rows[0].action, "ApplyVmDesiredState");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(
        rows[0].resource_id.as_deref(),
        Some("vm-check-error-uncommitted")
    );

    sqlx::query("ALTER TABLE audit_outbox_hidden RENAME TO audit_outbox")
        .execute(&db.pool)
        .await
        .expect("restore outbox table");
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "nothing was enqueued, so the outbox stays empty"
    );
}

/// #972: `DESIRED_GENERATION_AUTO` is an in-process BFF→lifecycle handoff,
/// not a wire value. The server adapter rejects it with `INVALID_ARGUMENT`
/// before the lifecycle service runs, so the gRPC surface journals nothing;
/// the same sentinel on the in-process path still reserves a real generation.
#[tokio::test]
async fn lifecycle_wire_rejects_reserved_auto_generation_but_in_process_reserves() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-auto', 'vm-auto')")
        .execute(&db.pool)
        .await
        .expect("seed vm");

    let auto_meta = proto::RequestMeta {
        operation_id: "op-wire-auto".into(),
        requested_by: "test-user".into(),
        target_node_id: "node-a".into(),
        desired_state_version: chv_controlplane_store::DESIRED_GENERATION_AUTO.into(),
        request_unix_ms: 1_000,
    };

    // Wire path: the adapter rejects before the service can divert the
    // sentinel to the allocator.
    let server = LifecycleServer::new(Arc::new(lifecycle_impl(&db)));
    let mut request = peer_request(
        proto::StartVmRequest {
            meta: Some(auto_meta.clone()),
            node_id: "node-a".into(),
            vm_id: "vm-auto".into(),
        },
        "node-a",
    );
    request.metadata_mut().insert(
        chv_common::OPERATION_ID_METADATA_KEY,
        "op-wire-auto".parse().expect("metadata value"),
    );
    let status = server
        .start_vm(request)
        .await
        .expect_err("the gRPC surface must reject the reserved sentinel");
    assert_eq!(
        status.code(),
        Code::InvalidArgument,
        "auto must be INVALID_ARGUMENT on the wire: {}",
        status.message()
    );
    let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&db.pool)
        .await
        .expect("count operations");
    assert_eq!(
        operations, 0,
        "the refused wire request must journal no operation"
    );

    // In-process BFF path: the lifecycle service is called directly, so the
    // sentinel reaches the allocator and the operation carries a real
    // generation.
    let service = lifecycle_impl(&db);
    service
        .start_vm(
            proto::StartVmRequest {
                meta: Some(proto::RequestMeta {
                    operation_id: String::new(),
                    ..auto_meta
                }),
                node_id: "node-a".into(),
                vm_id: "vm-auto".into(),
            },
            None,
        )
        .await
        .expect("the in-process auto handoff must reserve");
    let generation: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM operations \
         WHERE operation_type = 'StartVm' AND resource_id = 'vm-auto'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read the auto operation");
    assert!(
        generation.unwrap_or(0) > 0,
        "the in-process auto path must reserve a real generation"
    );
}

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
                _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
            ) -> Result<ReclaimCloneTargetReport, ControlPlaneServiceError> {
                Err(ControlPlaneServiceError::Unsupported(
                    "unused in audit tests".into(),
                ))
            }
        }
    };
}

mock_lifecycle_impl! {
    resolve_inspect_required_operation(proto::ResolveInspectRequiredOperationRequest),
    ; adopted:
    create_vm(proto::CreateVmRequest),
    resize_vm(proto::ResizeVmRequest),
    power_button_vm(proto::PowerButtonVmRequest),
    inject_nmi_vm(proto::InjectNmiVmRequest),
    add_disk(proto::AddDiskRequest),
    remove_device(proto::RemoveDeviceRequest),
    add_net(proto::AddNetRequest),
    attach_network(proto::AttachNetworkRequest),
    detach_network(proto::DetachNetworkRequest),
    replace_network_attachment(proto::ReplaceNetworkAttachmentRequest),
    attach_iso_media(proto::AttachIsoMediaRequest),
    detach_iso_media(proto::DetachIsoMediaRequest),
    update_boot_order(proto::UpdateBootOrderRequest),
    resize_disk(proto::ResizeDiskRequest),
    coredump_vm(proto::CoredumpVmRequest),
    start_network(proto::StartNetworkRequest),
    stop_network(proto::StopNetworkRequest),
    restart_network(proto::RestartNetworkRequest),
    update_overlay(proto::UpdateOverlayRequest),
    send_gratuitous_arp(proto::SendGratuitousArpRequest),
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
            migration_tls: None,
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
            migration_tls: None,
            bootstrap_token: "bootstrap-secret-token".into(),
            inventory: Some(proto::NodeInventory {
                live_compute_update_support: false,
                migration_tls: None,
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
            migration_tls: None,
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
            ..Default::default()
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
            migration_tls: None,
            bootstrap_token: "bootstrap-secret-token".into(),
            inventory: Some(proto::NodeInventory {
                live_compute_update_support: false,
                migration_tls: None,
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

/// Certificate issuer that counts issuance attempts, to prove refused
/// enrollments never mint key material.
#[derive(Default)]
struct CountingEnrollmentIssuer {
    calls: std::sync::atomic::AtomicUsize,
}

impl CountingEnrollmentIssuer {
    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl CertificateIssuer for CountingEnrollmentIssuer {
    async fn issue_node_identities(
        &self,
        _node_id: &NodeId,
        _advertise_addr: Option<std::net::IpAddr>,
    ) -> Result<IssuedNodeIdentities, ControlPlaneServiceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(IssuedNodeIdentities {
            client: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "counting-client-serial".into(),
            },
            server: IssuedCertificate {
                certificate_pem: vec![],
                private_key_pem: vec![],
                ca_pem: vec![],
                serial: "counting-server-serial".into(),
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

async fn row_count_for_node(pool: &StorePool, table: &str, node_id: &str) -> i64 {
    let sql = match table {
        "nodes" => "SELECT COUNT(*) FROM nodes WHERE node_id = ?",
        "node_inventory" => "SELECT COUNT(*) FROM node_inventory WHERE node_id = ?",
        "node_versions" => "SELECT COUNT(*) FROM node_versions WHERE node_id = ?",
        "vtep_registry" => "SELECT COUNT(*) FROM vtep_registry WHERE node_id = ?",
        other => panic!("unknown table {other}"),
    };
    sqlx::query_scalar(sql)
        .bind(node_id)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("count {table}: {e}"))
}

async fn table_row_count(pool: &StorePool, table: &str) -> i64 {
    let sql = match table {
        "nodes" => "SELECT COUNT(*) FROM nodes",
        "node_inventory" => "SELECT COUNT(*) FROM node_inventory",
        "node_versions" => "SELECT COUNT(*) FROM node_versions",
        "vtep_registry" => "SELECT COUNT(*) FROM vtep_registry",
        other => panic!("unknown table {other}"),
    };
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|e| panic!("count {table}: {e}"))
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
        migration_tls: None,
        bootstrap_token: TEST_TOKEN.into(),
        inventory: Some(proto::NodeInventory {
            live_compute_update_support: false,
            migration_tls: None,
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
            feature_capabilities: Vec::new(),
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
async fn server_audit_enroll_node_keeps_legacy_vtep_best_effort_inside_tx() {
    let db = TestDb::new().await;
    seed_bootstrap_token(&db.pool).await;
    // The legacy VTEP write is best-effort (historical behavior): a failure
    // is warned, not fatal to enrollment, and must not block the transaction
    // from committing the node state and its outbox evidence.
    sqlx::query("DROP TABLE vtep_registry")
        .execute(&db.pool)
        .await
        .expect("drop vtep registry");
    let server = adopted_server(&db);

    let mut request = enrollment_request("node-legacy-vtep", "");
    request.inventory.as_mut().expect("inventory").vtep_ip = "10.9.9.11".into();
    server
        .enroll_node(peer_request(request, "node-legacy-vtep"))
        .await
        .expect("legacy VTEP failure remains non-fatal");

    for table in ["nodes", "node_inventory", "node_versions"] {
        assert_eq!(
            row_count_for_node(&db.pool, table, "node-legacy-vtep").await,
            1,
            "{table} committed despite VTEP failure"
        );
    }
    assert!(audit_rows(&db.pool).await.is_empty());
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);
    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(
        dispatched[0].resource_id.as_deref(),
        Some("node-legacy-vtep")
    );
}

#[tokio::test]
async fn server_audit_enroll_node_commits_all_state_and_outbox_before_crash() {
    let db = TestDb::new().await;
    // One-time token: consumption must be part of the same atomic commit.
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(TEST_TOKEN_HASH)
        .execute(&db.pool)
        .await
        .expect("seed one-time bootstrap token");
    let service = adopted_service(&db);

    let mut request = enrollment_request("node-atomic", "cHViLWF0b21pYw==");
    request.inventory.as_mut().expect("inventory").vtep_ip = "10.9.9.9".into();

    let now = chv_common::now_unix_ms();
    let insert = AuditOutboxInsert {
        outbox_id: "ob-enroll-crash".into(),
        audit_id: "audit-enroll-crash".into(),
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: "anonymous".into(),
            actor_username: "anonymous".into(),
            actor_role: "anonymous".into(),
            action: "EnrollNode".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/EnrollNode".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"bootstrap_token"}"#.into(),
        },
        created_at_ms: now,
    };
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&insert, &committed);

    // Deterministic crash: the service commits every enrollment write plus
    // the outbox row, then the adapter's `finish_audited` never runs.
    service
        .enroll_node(
            request,
            Some("192.0.2.40:50000".parse().expect("peer addr")),
            Some(&coupling),
        )
        .await
        .expect("enrollment commits atomically");
    assert!(coupling.was_committed());

    let (used_at, consumed_by): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT used_at, consumed_by_node_id FROM bootstrap_tokens WHERE token_hash = ?",
    )
    .bind(TEST_TOKEN_HASH)
    .fetch_one(&db.pool)
    .await
    .expect("read bootstrap token");
    assert!(used_at.is_some(), "one-time token consumed in the tx");
    assert_eq!(consumed_by.as_deref(), Some("node-atomic"));

    for table in ["nodes", "node_inventory", "node_versions", "vtep_registry"] {
        assert_eq!(
            row_count_for_node(&db.pool, table, "node-atomic").await,
            1,
            "{table} row committed"
        );
    }
    let (vtep_ip, public_key): (String, Option<String>) = sqlx::query_as(
        "SELECT vtep_ip, public_key FROM vtep_registry WHERE node_id = 'node-atomic'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read vtep identity");
    assert_eq!(vtep_ip, "10.9.9.9", "legacy VTEP write kept");
    assert_eq!(
        public_key.as_deref(),
        Some("cHViLWF0b21pYw=="),
        "fabric identity write kept"
    );

    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "no post-hoc row before dispatch"
    );
    let pending = outbox_rows(&db.pool).await;
    assert_eq!(pending.len(), 1, "pending evidence survives the crash");
    assert_eq!(pending[0].status, AUDIT_OUTBOX_PENDING);
    assert_eq!(pending[0].audit_id, "audit-enroll-crash");

    let rows = dispatch_one(&db, pending[0].created_at_ms).await;
    assert_eq!(rows[0].audit_id, "audit-enroll-crash");
    assert_eq!(rows[0].action, "EnrollNode");
    assert_eq!(rows[0].resource_id.as_deref(), Some("node-atomic"));

    let again = dispatcher(&db.pool)
        .dispatch_pass(pending[0].created_at_ms + 60_000)
        .await
        .expect("second dispatch pass");
    assert_eq!(again, 0, "the dispatched row is never replayed");
    assert_eq!(audit_rows(&db.pool).await.len(), 1);
}

#[tokio::test]
async fn server_audit_enroll_node_outbox_failure_rolls_back_token_and_state() {
    let db = TestDb::new().await;
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(TEST_TOKEN_HASH)
        .execute(&db.pool)
        .await
        .expect("seed one-time bootstrap token");
    let server = adopted_server(&db);

    // Only the outbox is unavailable; every enrollment write would succeed
    // on its own, so only the shared transaction can roll them all back.
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&db.pool)
        .await
        .expect("drop outbox table");

    let mut request = enrollment_request("node-rollback", "cHViLXJvbGxiYWNr");
    request.inventory.as_mut().expect("inventory").vtep_ip = "10.9.9.10".into();
    let status = server
        .enroll_node(peer_request(request, "node-rollback"))
        .await
        .expect_err("a failed evidence enqueue must fail enrollment closed");
    assert_eq!(status.code(), Code::Internal, "{status}");

    let (used_at, consumed_by): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT used_at, consumed_by_node_id FROM bootstrap_tokens WHERE token_hash = ?",
    )
    .bind(TEST_TOKEN_HASH)
    .fetch_one(&db.pool)
    .await
    .expect("read bootstrap token");
    assert_eq!(used_at, None, "token consumption rolled back");
    assert_eq!(consumed_by, None, "consumer attribution rolled back");

    for table in ["nodes", "node_inventory", "node_versions", "vtep_registry"] {
        assert_eq!(
            table_row_count(&db.pool, table).await,
            0,
            "{table} must roll back with the failed enqueue"
        );
    }

    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "failed enrollment audited once directly");
    assert_eq!(rows[0].action, "EnrollNode");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 500);
    assert_eq!(rows[0].resource_id.as_deref(), Some("node-rollback"));
}

#[tokio::test]
async fn server_audit_enroll_node_reused_token_is_refused_before_issuance() {
    let db = TestDb::new().await;
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(TEST_TOKEN_HASH)
        .execute(&db.pool)
        .await
        .expect("seed one-time bootstrap token");
    let issuer = Arc::new(CountingEnrollmentIssuer::default());
    let service = EnrollmentServiceImplementation::new(
        NodeRepository::new(db.pool.clone()),
        BootstrapTokenRepository::new(db.pool.clone()),
        Some(issuer.clone()),
        VtepRepository::new(db.pool.clone()),
    );
    let server = EnrollmentServer::new(Arc::new(service))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    server
        .enroll_node(peer_request(
            enrollment_request("node-first", "cHViLWZpcnN0"),
            "node-first",
        ))
        .await
        .expect("the first consumer enrolls");
    assert_eq!(issuer.calls(), 1, "first enrollment mints one identity");

    let status = server
        .enroll_node(peer_request(
            enrollment_request("node-second", "cHViLXNlY29uZA=="),
            "node-second",
        ))
        .await
        .expect_err("a different node identity may not reuse the token");
    assert_eq!(status.code(), Code::PermissionDenied, "{status}");
    assert!(
        status.message().starts_with("ENROLLMENT_TOKEN_REUSED:"),
        "got: {}",
        status.message()
    );
    assert_eq!(
        issuer.calls(),
        1,
        "a refused reuse must not mint certificates"
    );

    for table in ["nodes", "node_inventory", "node_versions", "vtep_registry"] {
        assert_eq!(
            row_count_for_node(&db.pool, table, "node-second").await,
            0,
            "{table} must not be written for refused reuse"
        );
    }

    assert!(
        outbox_rows(&db.pool).await.iter().all(|row| row
            .parse_payload()
            .expect("payload")
            .resource_id
            .as_deref()
            == Some("node-first")),
        "only the successful enrollment has outbox evidence"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(
        rows.len(),
        1,
        "the refused reuse writes one direct denied row"
    );
    assert_eq!(rows[0].action, "EnrollNode");
    assert_eq!(rows[0].outcome, "denied");
    assert_eq!(rows[0].status_code, 403);
    assert_eq!(rows[0].resource_id.as_deref(), Some("node-second"));
}

#[tokio::test]
async fn server_audit_enroll_node_invalid_and_expired_tokens_refused_before_issuance() {
    // (label, seed SQL, expected status detail). `None` seed means no token
    // row exists at all.
    let cases: [(&str, Option<&str>, &str); 3] = [
        ("unknown", None, "ENROLLMENT_TOKEN_INVALID:"),
        (
            "expired",
            Some(
                "INSERT INTO bootstrap_tokens (token_hash, one_time_use, expires_at) \
                 VALUES ('a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3', \
                         true, strftime('%Y-%m-%dT%H:%M:%SZ', strftime('%s','now') - 3600, \
                                         'unixepoch'))",
            ),
            "ENROLLMENT_TOKEN_INVALID:",
        ),
        (
            "consumed-same-identity",
            Some(
                "INSERT INTO bootstrap_tokens (token_hash, one_time_use, used_at, consumed_by_node_id) \
                 VALUES ('a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3', \
                         true, strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'node-denied')",
            ),
            "ENROLLMENT_TOKEN_INVALID:",
        ),
    ];

    for (label, seed_sql, expected) in cases {
        let db = TestDb::new().await;
        if let Some(sql) = seed_sql {
            sqlx::query(sql)
                .execute(&db.pool)
                .await
                .unwrap_or_else(|e| panic!("{label}: seed token: {e}"));
        }
        let issuer = Arc::new(CountingEnrollmentIssuer::default());
        let service = EnrollmentServiceImplementation::new(
            NodeRepository::new(db.pool.clone()),
            BootstrapTokenRepository::new(db.pool.clone()),
            Some(issuer.clone()),
            VtepRepository::new(db.pool.clone()),
        );
        let server = EnrollmentServer::new(Arc::new(service))
            .with_audit(AuditLogRepository::new(db.pool.clone()));

        let status = server
            .enroll_node(peer_request(
                enrollment_request("node-denied", "cHViLWRlbmllZA=="),
                "node-denied",
            ))
            .await
            .expect_err("invalid token must be refused");
        assert_eq!(status.code(), Code::PermissionDenied, "{label}: {status}");
        assert!(
            status.message().starts_with(expected),
            "{label}: got {}",
            status.message()
        );
        assert_eq!(
            issuer.calls(),
            0,
            "{label}: preflight must refuse before certificate issuance"
        );
        let node_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM nodes WHERE node_id = 'node-denied'")
                .fetch_one(&db.pool)
                .await
                .expect("count nodes");
        assert_eq!(node_rows, 0, "{label}: no node state written");
        assert!(
            outbox_rows(&db.pool).await.is_empty(),
            "{label}: no outbox row written"
        );
        let rows = audit_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{label}: one direct denied row");
        assert_eq!(rows[0].outcome, "denied");
        assert_eq!(rows[0].status_code, 403);
    }
}

#[tokio::test]
async fn server_audit_rotate_node_certificate_adopts_outbox_and_dispatches_exactly_once() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", Some("old-serial")).await;
    let server = adopted_server(&db);

    let mut request = peer_request(
        proto::RotateNodeCertificateRequest {
            migration_tls: None,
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
            migration_tls: None,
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

        let response = match rpc {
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
        let operation_id = response
            .into_inner()
            .result
            .expect("ack result")
            .operation_id;

        assert_desired_state_applied(&db.pool, rpc).await;

        // The synchronous CP-only control must terminalize its operation row
        // truthfully and never leave an Accepted row for agent dispatch.
        let (status, error_code, error_message, completed_at, dispatch_attempts): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        ) = sqlx::query_as(
            "SELECT status, error_code, error_message, completed_at, dispatch_attempts \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&operation_id)
        .fetch_one(&db.pool)
        .await
        .expect("operation row exists");
        assert_eq!(status, "Succeeded", "{rpc:?}: operation status");
        assert_eq!(error_code, None, "{rpc:?}: no error_code");
        assert_eq!(error_message, None, "{rpc:?}: no error_message");
        assert!(
            completed_at.is_some(),
            "{rpc:?}: completed_at must be stamped"
        );
        assert_eq!(
            dispatch_attempts, 0,
            "{rpc:?}: no agent dispatch attempt may be recorded"
        );
        let failed_events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
        )
        .bind(&operation_id)
        .fetch_one(&db.pool)
        .await
        .expect("count failed events");
        assert_eq!(
            failed_events, 0,
            "{rpc:?}: truthful CP-only success emits no OperationFailed"
        );
        let claimable: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations \
             WHERE resource_kind = 'node' AND resource_id = 'node-a' AND operation_type = ? \
               AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')",
        )
        .bind(rpc.action())
        .fetch_one(&db.pool)
        .await
        .expect("count claimable rows");
        assert_eq!(
            claimable, 0,
            "{rpc:?}: no row may remain claimable for agent dispatch"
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
async fn server_audit_legacy_failed_dispatch_node_control_retry_completes_and_adopts_outbox() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    sqlx::query("UPDATE nodes SET membership_state = 'cordoned' WHERE node_id = 'node-a'")
        .execute(&db.pool)
        .await
        .expect("seed cordoned membership");
    // The legacy accept-for-dispatch request already applied the pause, then
    // failed as DISPATCH_FAILED because there was no agent action to dispatch.
    seed_node_desired_state(&db.pool, "node-a", "TenantReady", 1, true, None).await;
    let op = "op-legacy-pause";
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          error_code, error_message, requested_by, completed_at, requested_at, created_at, \
          updated_at) \
         VALUES (?, ?, 'node', 'node-a', 'PauseNodeScheduling', 'Failed', 'DISPATCH_FAILED', \
                 'legacy dispatch failure', 'legacy', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(op)
    .bind(format!("request:{op}"))
    .execute(&db.pool)
    .await
    .expect("seed legacy failed dispatch operation");

    let server = adopted_lifecycle_server(&db);
    let response = server
        .pause_node_scheduling(node_transition_request(
            proto::PauseNodeSchedulingRequest {
                meta: Some(node_transition_meta("node-a", op)),
                node_id: "node-a".into(),
            },
            "node-a",
            op,
        ))
        .await
        .expect("legacy failed-dispatch retry succeeds");
    let ack = response.into_inner().result.expect("ack result");
    assert_eq!(ack.operation_id, op);
    assert_eq!(ack.status, "OK");

    let (status, error_code, error_message, completed_at, dispatch_attempts): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
    ) = sqlx::query_as(
        "SELECT status, error_code, error_message, completed_at, dispatch_attempts \
         FROM operations WHERE operation_id = ?",
    )
    .bind(op)
    .fetch_one(&db.pool)
    .await
    .expect("legacy operation row exists");
    assert_eq!(status, "Succeeded");
    assert_eq!(error_code, None);
    assert_eq!(error_message, None);
    assert_ne!(
        completed_at.as_deref(),
        Some("2026-01-01T00:00:00Z"),
        "retry refreshes completed_at"
    );
    assert_eq!(dispatch_attempts, 0, "no agent dispatch was attempted");
    let failed_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM events WHERE operation_id = ? AND event_type = 'OperationFailed'",
    )
    .bind(op)
    .fetch_one(&db.pool)
    .await
    .expect("count failed events");
    assert_eq!(failed_events, 0, "no fabricated failure event");

    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "adopted retry enqueues instead of direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "PauseNodeScheduling");
    assert_eq!(payload.outcome, "success");
    assert_eq!(payload.operation_id.as_deref(), Some(op));

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0].operation_id.as_deref(), Some(op));
    assert_eq!(dispatched[0].outcome, "success");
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
async fn server_audit_enter_maintenance_membership_failure_patches_adopted_outbox_row() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_node_desired_state(&db.pool, "node-a", "TenantReady", 1, false, None).await;
    sqlx::query(
        "CREATE TRIGGER fail_grpc_membership_update \
         BEFORE UPDATE OF membership_state ON nodes \
         WHEN OLD.node_id = 'node-a' \
         BEGIN \
             SELECT RAISE(ABORT, 'simulated membership write failure'); \
         END",
    )
    .execute(&db.pool)
    .await
    .expect("install membership failure trigger");

    let server = adopted_lifecycle_server(&db);
    let op = "op-maint-membership-failure";
    let status = server
        .enter_maintenance(node_transition_request(
            proto::EnterMaintenanceRequest {
                meta: Some(node_transition_meta("node-a", op)),
                node_id: "node-a".into(),
                reason: "upgrade".into(),
                force: false,
            },
            "node-a",
            op,
        ))
        .await
        .expect_err("membership write failure must fail the RPC");
    assert_eq!(status.code(), Code::Internal);

    // The intent committed (state + evidence) before the membership write
    // failed; the operation must be failed truthfully, not left Pending.
    let desired_state: String =
        sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = 'node-a'")
            .fetch_one(&db.pool)
            .await
            .expect("read desired state");
    assert_eq!(desired_state, "Maintenance");
    let operation_rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT status, error_code, completed_at FROM operations \
         WHERE operation_type = 'EnterMaintenance' AND resource_kind = 'node' \
           AND resource_id = 'node-a'",
    )
    .fetch_all(&db.pool)
    .await
    .expect("operation rows query");
    assert_eq!(
        operation_rows.len(),
        1,
        "exactly one EnterMaintenance operation row"
    );
    let (operation_status, error_code, completed_at) = &operation_rows[0];
    assert_eq!(operation_status.as_str(), "Failed");
    assert_eq!(error_code.as_deref(), Some("INTENT_PERSISTENCE_FAILED"));
    assert!(completed_at.is_some());

    // The committed outbox row is the only evidence (no direct duplicate) and
    // the adapter patches its commit-time success prediction to failed/500.
    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "a committed outbox row suppresses the direct insert"
    );
    let rows = outbox_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one outbox row");
    assert_eq!(rows[0].status, AUDIT_OUTBOX_PENDING);
    let payload = rows[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "EnterMaintenance");
    assert_eq!(payload.outcome, "failed");
    assert_eq!(payload.status_code, 500);
    assert_eq!(payload.operation_id.as_deref(), Some(op));

    let dispatched = dispatch_one(&db, rows[0].created_at_ms).await;
    assert_eq!(dispatched.len(), 1, "dispatch writes exactly one audit row");
    assert_eq!(dispatched[0].audit_id, rows[0].audit_id);
    assert_eq!(dispatched[0].outcome, "failed");
    assert_eq!(dispatched[0].status_code, 500);
}

#[tokio::test]
async fn server_audit_drain_already_draining_stop_journal_failure_fails_recorded_row_and_audits_directly(
) {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_node_desired_state(&db.pool, "node-a", "Draining", 1, false, None).await;
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-a', 'node-a', 'vm-a')")
        .execute(&db.pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, target_node_id) \
         VALUES ('vm-a', 1, 'Running', 'node-a')",
    )
    .execute(&db.pool)
    .await
    .expect("seed vm desired state");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status, node_id) \
         VALUES ('vm-a', 1, 'Running', 'healthy', 'node-a')",
    )
    .execute(&db.pool)
    .await
    .expect("seed vm observed state");
    let op = "op-drain-already-fail";
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, requested_at, created_at, updated_at) \
         VALUES (?, ?, 'node', 'node-a', 'DrainNode', 'Pending', 'test-user', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(op)
    .bind(format!("request:{op}"))
    .execute(&db.pool)
    .await
    .expect("seed pending drain operation");
    sqlx::query(
        "CREATE TRIGGER fail_grpc_drain_stop_journal \
         BEFORE INSERT ON operations \
         WHEN NEW.operation_type = 'StopVm' AND NEW.resource_id = 'vm-a' \
         BEGIN \
             SELECT RAISE(ABORT, 'simulated StopVm journal failure'); \
         END",
    )
    .execute(&db.pool)
    .await
    .expect("install StopVm journal failure trigger");

    let server = adopted_lifecycle_server(&db);
    let status = server
        .drain_node(node_transition_request(
            proto::DrainNodeRequest {
                meta: Some(node_transition_meta("node-a", op)),
                node_id: "node-a".into(),
                allow_workload_stop: true,
            },
            "node-a",
            op,
        ))
        .await
        .expect_err("failed StopVm journal must block the already-draining retry");
    assert_eq!(status.code(), Code::FailedPrecondition);
    assert!(status.message().contains("DRAIN_BLOCKED"));

    // The recorded row is failed truthfully instead of staying claimable.
    let (operation_status, error_code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
        )
        .bind(op)
        .fetch_one(&db.pool)
        .await
        .expect("operation row exists");
    assert_eq!(operation_status, "Failed");
    assert_eq!(error_code.as_deref(), Some("DRAIN_BLOCKED"));
    assert!(completed_at.is_some());

    // This branch does not adopt the audit ticket (no state changed), so the
    // adapter records exactly one direct failed row and enqueues nothing.
    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "no outbox row exists for an already-draining failure"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct failed audit row");
    assert_eq!(rows[0].action, "DrainNode");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(
        rows[0].status_code, 412,
        "gRPC FailedPrecondition maps to 412 (non-2xx)"
    );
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

/// A node whose inventory explicitly selects the historical direct-stord
/// authority. Snapshot delete no longer treats missing inventory as legacy.
async fn seed_legacy_authority_node(db: &TestDb, node_id: &str) {
    seed_node(db, node_id, None).await;
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES ($1, 'x86_64', 1, 1024, 'legacy')",
    )
    .bind(node_id)
    .execute(&db.pool)
    .await
    .expect("seed legacy inventory");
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
                        expected_generation: 0,
                        backend_class: String::new(),
                        volume_spec_json: Vec::new(),
                        owner_id: String::new(),
                        volume_kind: String::new(),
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
                        expected_generation: 1,
                        backend_class: String::new(),
                        volume_spec_json: Vec::new(),
                        owner_id: String::new(),
                        volume_kind: String::new(),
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

/// F2: a MigrateVm replay whose operation is still `Pending` performs a
/// real `Pending -> Accepted` transition. It must go through the same
/// atomic accept + outbox transaction as a fresh accept, so a crash before
/// dispatch leaves a durable pending audit row that replays exactly once.
#[tokio::test]
async fn server_audit_migrate_vm_pending_replay_commits_outbox_and_survives_crash() {
    let db = TestDb::new().await;
    seed_adopted_lifecycle_rpc_fixture(&db, AdoptedLifecycleRpc::MigrateVm).await;
    sqlx::query(
        r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, correlation_id, requested_at)
           VALUES ('MigrateVm-replay-pending', 'request:op-replay-pending', 'vm', 'vm-a',
                   'MigrateVm', 'Pending',
                   'source=node-a:dest=node-b:pause_first=true',
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&db.pool)
    .await
    .expect("seed pending migration operation");
    let service = lifecycle_impl(&db);
    let now = chv_common::now_unix_ms();
    let insert = adopted_lifecycle_audit_insert(
        "ob-migrate-replay-pending",
        "audit-migrate-replay-pending",
        "MigrateVm",
        "vm",
        "vm-a",
        "MigrateVm-replay-pending",
        now,
    );
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&insert, &committed);
    let ack = service
        .migrate_vm(
            proto::MigrateVmRequest {
                meta: Some(node_transition_meta("node-a", "op-replay-pending")),
                node_id: "node-a".into(),
                vm_id: "vm-a".into(),
                source_node_id: "node-a".into(),
                destination_node_id: "node-b".into(),
                config: Some(proto::MigrationConfig {
                    pause_first: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            Some(&coupling),
        )
        .await
        .expect("pending replay is accepted");
    assert_eq!(
        ack.result.as_ref().map(|r| r.operation_id.as_str()),
        Some("MigrateVm-replay-pending")
    );
    assert!(
        coupling.was_committed(),
        "pending replay must mark its evidence committed"
    );
    let status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE operation_id = 'MigrateVm-replay-pending'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("operation row");
    assert_eq!(status, "Accepted");

    assert!(
        audit_rows(&db.pool).await.is_empty(),
        "no direct row: evidence committed with the transition"
    );
    let pending = outbox_rows(&db.pool).await;
    assert_eq!(pending.len(), 1, "one pending outbox row survives crash");
    assert_eq!(pending[0].status, AUDIT_OUTBOX_PENDING);
    let payload = pending[0].parse_payload().expect("payload parses");
    assert_eq!(payload.action, "MigrateVm");
    assert_eq!(payload.resource_kind.as_deref(), Some("vm"));
    assert_eq!(payload.resource_id.as_deref(), Some("vm-a"));
    assert_eq!(
        payload.operation_id.as_deref(),
        Some("MigrateVm-replay-pending")
    );

    let rows = dispatch_one(&db, pending[0].created_at_ms).await;
    assert_eq!(rows[0].audit_id, "audit-migrate-replay-pending");
    assert_eq!(rows[0].action, "MigrateVm");
    let again = dispatcher(&db.pool)
        .dispatch_pass(pending[0].created_at_ms + 60_000)
        .await
        .expect("second dispatch pass");
    assert_eq!(again, 0, "a dispatched row is never replayed");
    assert_eq!(audit_rows(&db.pool).await.len(), 1);
}

/// F2: if the outbox enqueue fails during a Pending MigrateVm replay, the
/// guarded `Pending -> Accepted` update rolls back with it: the operation
/// remains Pending, no outbox row exists, and the coupling is uncommitted.
#[tokio::test]
async fn server_audit_migrate_vm_pending_replay_rolls_back_status_when_enqueue_fails() {
    let db = TestDb::new().await;
    seed_adopted_lifecycle_rpc_fixture(&db, AdoptedLifecycleRpc::MigrateVm).await;
    sqlx::query(
        r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, correlation_id, requested_at)
           VALUES ('MigrateVm-replay-rollback', 'request:op-replay-rollback', 'vm', 'vm-a',
                   'MigrateVm', 'Pending',
                   'source=node-a:dest=node-b:pause_first=true',
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&db.pool)
    .await
    .expect("seed pending migration operation");
    sqlx::query("DROP TABLE audit_outbox")
        .execute(&db.pool)
        .await
        .expect("drop outbox table");
    let service = lifecycle_impl(&db);
    let insert = adopted_lifecycle_audit_insert(
        "ob-migrate-replay-rollback",
        "audit-migrate-replay-rollback",
        "MigrateVm",
        "vm",
        "vm-a",
        "MigrateVm-replay-rollback",
        chv_common::now_unix_ms(),
    );
    let committed = std::sync::atomic::AtomicBool::new(false);
    let coupling = AdoptedAudit::new(&insert, &committed);
    let error = service
        .migrate_vm(
            proto::MigrateVmRequest {
                meta: Some(node_transition_meta("node-a", "op-replay-rollback")),
                node_id: "node-a".into(),
                vm_id: "vm-a".into(),
                source_node_id: "node-a".into(),
                destination_node_id: "node-b".into(),
                config: Some(proto::MigrationConfig {
                    pause_first: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            Some(&coupling),
        )
        .await
        .expect_err("failed evidence enqueue must fail the replay closed");
    assert!(
        matches!(&error, ControlPlaneServiceError::Internal(message)
            if message.contains("failed to update operation status")),
        "expected the store failure, got {error:?}"
    );
    assert!(!coupling.was_committed());
    let status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE operation_id = 'MigrateVm-replay-rollback'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("operation row");
    assert_eq!(
        status, "Pending",
        "enqueue failure must roll back the Accepted transition"
    );
    assert!(audit_rows(&db.pool).await.is_empty());
}

/// F2: replaying an already-`Accepted` MigrateVm is a pure no-op. It must
/// not enqueue a second outbox row; the request's evidence comes from the
/// adapter's direct path (the coupling stays uncommitted).
#[tokio::test]
async fn server_audit_migrate_vm_accepted_replay_records_direct_row_only() {
    let db = TestDb::new().await;
    seed_adopted_lifecycle_rpc_fixture(&db, AdoptedLifecycleRpc::MigrateVm).await;
    let server = adopted_lifecycle_server(&db);
    let call = || {
        node_transition_request(
            proto::MigrateVmRequest {
                meta: Some(node_transition_meta("node-a", "req-migrate-replay")),
                node_id: "node-a".into(),
                vm_id: "vm-a".into(),
                source_node_id: "node-a".into(),
                destination_node_id: "node-b".into(),
                config: Some(proto::MigrationConfig {
                    pause_first: true,
                    // ADR-056: this audit-replay fixture is not about TCP/TLS
                    // admission; a caller-supplied unix endpoint keeps the
                    // fresh request admissible without a migration CA/CIDR.
                    receiver_url: "unix:///tmp/chv-migrate-replay.sock".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            "node-a",
            "req-migrate-replay",
        )
    };
    server
        .migrate_vm(call())
        .await
        .expect("fresh migration accepted");
    let first_outbox = outbox_rows(&db.pool).await;
    assert_eq!(first_outbox.len(), 1);

    server
        .migrate_vm(call())
        .await
        .expect("already-accepted replay succeeds without state change");
    let outbox = outbox_rows(&db.pool).await;
    assert_eq!(
        outbox.len(),
        1,
        "an already-Accepted replay must not enqueue a second row"
    );
    let direct = audit_rows(&db.pool).await;
    assert_eq!(
        direct.len(),
        1,
        "the already-Accepted replay is recorded on the direct path"
    );
    assert_eq!(direct[0].action, "MigrateVm");
    let status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE idempotency_key = 'request:req-migrate-replay'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("operation row");
    assert_eq!(status, "Accepted");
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
        seed_legacy_authority_node(&db, "node-a").await;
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
        seed_legacy_authority_node(&db, "node-a").await;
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
async fn server_audit_snapshot_restore_pre_journal_refusal_writes_one_direct_row_and_no_outbox() {
    let db = TestDb::new().await;
    // Row 3: core-managed restore is qualified only for detached local raw
    // `data` volumes with a positive caller-observed generation. This
    // legacy-shaped request (expected_generation = 0) must fail closed
    // before journaling and leave one direct failed audit row with no
    // outbox entry.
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
        .expect_err(
            "a core-managed restore without a positive generation must refuse before journaling",
        );
    assert_eq!(
        status.code(),
        Code::InvalidArgument,
        "the accept-time qualification rejection is a 400"
    );
    assert!(
        status.message().contains("positive expected_generation"),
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

#[tokio::test]
async fn server_audit_core_managed_undispatchable_lifecycle_rpcs_refuse_before_journaling() {
    let undispatchable = [
        AdoptedLifecycleRpc::AddDisk,
        AdoptedLifecycleRpc::RemoveDevice,
        AdoptedLifecycleRpc::AddNet,
        AdoptedLifecycleRpc::ResizeDisk,
        AdoptedLifecycleRpc::SendGratuitousArp,
    ];
    for rpc in undispatchable {
        let db = TestDb::new().await;
        seed_adopted_lifecycle_rpc_fixture(&db, rpc).await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES ('node-a', 'x86_64', 1, 1024, 'core-managed')",
        )
        .execute(&db.pool)
        .await
        .expect("seed core-managed inventory");
        let server = adopted_lifecycle_server(&db);
        let operation_id = format!("op-cm-refused-{rpc:?}");
        let expected_message = match rpc {
            AdoptedLifecycleRpc::AddDisk => "add_disk is unsupported in core-managed mode",
            // B1 (#1201): AddNet/RemoveDevice are admitted on core-managed
            // nodes only when the VM durably proves stopped. This fixture
            // carries no observed power state, so the strict gate fails
            // closed with the exact stopped-VM Unsupported message.
            AdoptedLifecycleRpc::RemoveDevice | AdoptedLifecycleRpc::AddNet => {
                "stop the VM or wait for live NIC hot-plug"
            }
            AdoptedLifecycleRpc::ResizeDisk => "resize_disk is unsupported in core-managed mode",
            AdoptedLifecycleRpc::SendGratuitousArp => {
                "send_gratuitous_arp is unsupported in core-managed mode"
            }
            other => panic!("unexpected RPC in core-managed refusal loop: {other:?}"),
        };

        let status = call_adopted_lifecycle_rpc(&server, rpc, &operation_id)
            .await
            .expect_err("core-managed request must fail closed before journaling");
        assert_eq!(
            status.code(),
            Code::Unimplemented,
            "{rpc:?}: unsupported surfaces map to gRPC UNIMPLEMENTED"
        );
        assert!(status.message().contains(expected_message));

        let rows = audit_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{rpc:?}: exactly one direct failed row");
        let row = &rows[0];
        assert_eq!(row.action, rpc.action());
        assert_eq!(row.outcome, "failed");
        assert_eq!(row.status_code, 501);
        assert_eq!(
            row.resource_kind.as_deref(),
            Some(rpc.resource_kind()),
            "{rpc:?}: resource kind"
        );
        assert_eq!(
            row.resource_id.as_deref(),
            Some(rpc.resource_id()),
            "{rpc:?}: resource id"
        );
        assert_eq!(row.operation_id.as_deref(), Some(operation_id.as_str()));
        assert!(
            outbox_rows(&db.pool).await.is_empty(),
            "{rpc:?}: a pre-journal refusal enqueues no outbox row"
        );

        let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&db.pool)
            .await
            .expect("count operations");
        assert_eq!(operations, 0, "{rpc:?}: no operation row");
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(&db.pool)
            .await
            .expect("count events");
        assert_eq!(events, 0, "{rpc:?}: no operation event");
    }
}

/// #988 round 2 (medium 3): the intent write commits the `snapshot_op` marker,
/// then the guarded `Pending -> Accepted` transition errors. The operation must
/// not be left `Pending` (unclaimable) with a live marker: the failure cleanup
/// terminalises it and clears the marker atomically.
#[tokio::test]
async fn accept_failure_terminalises_the_operation_and_clears_its_snapshot_marker() {
    let db = TestDb::new().await;
    seed_legacy_authority_node(&db, "node-a").await;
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
                expected_generation: 0,
                backend_class: String::new(),
                volume_spec_json: Vec::new(),
                owner_id: String::new(),
                volume_kind: String::new(),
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
    seed_legacy_authority_node(&db, "node-a").await;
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
                expected_generation: 0,
                backend_class: String::new(),
                volume_spec_json: Vec::new(),
                owner_id: String::new(),
                volume_kind: String::new(),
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
        seed_legacy_authority_node(&db, "node-a").await;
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
                        expected_generation: 0,
                        backend_class: String::new(),
                        volume_spec_json: Vec::new(),
                        owner_id: String::new(),
                        volume_kind: String::new(),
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
                        expected_generation: 1,
                        backend_class: String::new(),
                        volume_spec_json: Vec::new(),
                        owner_id: String::new(),
                        volume_kind: String::new(),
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
    seed_legacy_authority_node(&db, "node-a").await;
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

// ---------------------------------------------------------------------------
// #1056 — remaining adopted lifecycle RPCs coupled to the audit outbox.
//
// `CreateVm`, `ResizeVm`, `PowerButtonVm`, `InjectNmiVm`, `AddDisk`,
// `RemoveDevice`, `AddNet`, `ResizeDisk`, `CoredumpVm`, the network lifecycle
// family, `UpdateOverlay`, `SendGratuitousArp` and `MigrateVm` all mint an
// audit ticket in the adapter and commit it inside the service's own mutation
// transaction. These tests pin that coupling through the real service and
// adapter against `TestDb`.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum AdoptedLifecycleRpc {
    CreateVm,
    ResizeVm,
    PowerButtonVm,
    InjectNmiVm,
    AddDisk,
    RemoveDevice,
    AddNet,
    ResizeDisk,
    CoredumpVm,
    StartNetwork,
    StopNetwork,
    RestartNetwork,
    UpdateOverlay,
    SendGratuitousArp,
    MigrateVm,
}

impl AdoptedLifecycleRpc {
    const ALL: [Self; 15] = [
        Self::CreateVm,
        Self::ResizeVm,
        Self::PowerButtonVm,
        Self::InjectNmiVm,
        Self::AddDisk,
        Self::RemoveDevice,
        Self::AddNet,
        Self::ResizeDisk,
        Self::CoredumpVm,
        Self::StartNetwork,
        Self::StopNetwork,
        Self::RestartNetwork,
        Self::UpdateOverlay,
        Self::SendGratuitousArp,
        Self::MigrateVm,
    ];

    fn action(self) -> &'static str {
        match self {
            Self::CreateVm => "CreateVm",
            Self::ResizeVm => "ResizeVm",
            Self::PowerButtonVm => "PowerButtonVm",
            Self::InjectNmiVm => "InjectNmiVm",
            Self::AddDisk => "AddDisk",
            Self::RemoveDevice => "RemoveDevice",
            Self::AddNet => "AddNet",
            Self::ResizeDisk => "ResizeDisk",
            Self::CoredumpVm => "CoredumpVm",
            Self::StartNetwork => "StartNetwork",
            Self::StopNetwork => "StopNetwork",
            Self::RestartNetwork => "RestartNetwork",
            Self::UpdateOverlay => "UpdateOverlay",
            Self::SendGratuitousArp => "SendGratuitousArp",
            Self::MigrateVm => "MigrateVm",
        }
    }

    fn resource_kind(self) -> &'static str {
        match self {
            Self::StartNetwork
            | Self::StopNetwork
            | Self::RestartNetwork
            | Self::UpdateOverlay
            | Self::SendGratuitousArp => "network",
            _ => "vm",
        }
    }

    fn resource_id(self) -> &'static str {
        if self.resource_kind() == "network" {
            "network-a"
        } else {
            "vm-a"
        }
    }
}

async fn seed_network(pool: &StorePool, network_id: &str, node_id: &str) {
    sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(network_id)
        .bind(node_id)
        .bind(network_id)
        .execute(pool)
        .await
        .expect("seed network");
}

async fn seed_adopted_lifecycle_rpc_fixture(db: &TestDb, rpc: AdoptedLifecycleRpc) {
    seed_node(db, "node-a", None).await;
    if rpc.action() == "MigrateVm" {
        seed_node(db, "node-b", None).await;
    }
    match rpc {
        AdoptedLifecycleRpc::CreateVm => {}
        AdoptedLifecycleRpc::ResizeVm => {
            seed_vm(&db.pool, "vm-a", "node-a").await;
            sqlx::query(
                "INSERT INTO vm_desired_state \
                 (vm_id, desired_generation, desired_power_state, cpu_count, memory_bytes) \
                 VALUES ('vm-a', 1, 'Stopped', 1, 1024)",
            )
            .execute(&db.pool)
            .await
            .expect("seed vm desired state");
        }
        AdoptedLifecycleRpc::InjectNmiVm => {
            seed_vm(&db.pool, "vm-a", "node-a").await;
            sqlx::query(
                "INSERT INTO node_inventory \
                 (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
                 VALUES ('node-a', 'x86_64', 1, 1024, 'legacy')",
            )
            .execute(&db.pool)
            .await
            .expect("seed legacy inventory for NMI admission");
            sqlx::query(
                "INSERT INTO vm_desired_state \
                 (vm_id, desired_generation, desired_power_state, cpu_count, memory_bytes) \
                 VALUES ('vm-a', 1, 'Running', 1, 1024)",
            )
            .execute(&db.pool)
            .await
            .expect("seed vm desired state");
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, health_status, node_id, \
                  observed_power_state) \
                 VALUES ('vm-a', 1, 'Running', 'healthy', 'node-a', 'Running')",
            )
            .execute(&db.pool)
            .await
            .expect("seed vm observed state");
        }
        AdoptedLifecycleRpc::StartNetwork
        | AdoptedLifecycleRpc::StopNetwork
        | AdoptedLifecycleRpc::RestartNetwork
        | AdoptedLifecycleRpc::UpdateOverlay
        | AdoptedLifecycleRpc::SendGratuitousArp => {
            seed_network(&db.pool, "network-a", "node-a").await;
        }
        _ => {
            seed_vm(&db.pool, "vm-a", "node-a").await;
        }
    }
}

fn adopted_lifecycle_audit_insert(
    outbox_id: &str,
    audit_id: &str,
    action: &str,
    resource_kind: &str,
    resource_id: &str,
    operation_id: &str,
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
            resource_kind: Some(resource_kind.into()),
            resource_id: Some(resource_id.into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: Some(operation_id.into()),
            source_ip: None,
            metadata: r#"{"transport":"grpc","auth_source":"mtls"}"#.into(),
        },
        created_at_ms,
    }
}

async fn call_adopted_lifecycle_rpc(
    server: &LifecycleServer,
    rpc: AdoptedLifecycleRpc,
    operation_id: &str,
) -> Result<Response<proto::AckResponse>, Status> {
    let meta = Some(node_transition_meta("node-a", operation_id));
    match rpc {
        AdoptedLifecycleRpc::CreateVm => {
            server
                .create_vm(node_transition_request(
                    proto::CreateVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm: Some(proto::VmMutationSpec {
                            vm_id: "vm-a".into(),
                            vm_spec_json: Vec::new(),
                        }),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::ResizeVm => {
            server
                .resize_vm(node_transition_request(
                    proto::ResizeVmRequest {
                        expected_generation: None,
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        desired_vcpus: Some(4),
                        desired_memory_bytes: Some(8 * 1024 * 1024 * 1024),
                        desired_balloon_bytes: None,
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::PowerButtonVm => {
            server
                .power_button_vm(node_transition_request(
                    proto::PowerButtonVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::InjectNmiVm => {
            server
                .inject_nmi_vm(node_transition_request(
                    proto::InjectNmiVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::AddDisk => {
            server
                .add_disk(node_transition_request(
                    proto::AddDiskRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        disk_path: "/var/lib/chv/disks/data.raw".into(),
                        read_only: false,
                        disk_id: "disk-1".into(),
                        image_type: Some("raw".into()),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::RemoveDevice => {
            server
                .remove_device(node_transition_request(
                    proto::RemoveDeviceRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        device_id: "dev-1".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::AddNet => {
            server
                .add_net(node_transition_request(
                    proto::AddNetRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        tap_name: "tap0".into(),
                        mac_address: "02:00:00:00:00:01".into(),
                        net_id: "net-1".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::ResizeDisk => {
            server
                .resize_disk(node_transition_request(
                    proto::ResizeDiskRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        disk_id: "disk-1".into(),
                        new_size_bytes: 2 * 1024 * 1024 * 1024,
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::CoredumpVm => {
            server
                .coredump_vm(node_transition_request(
                    proto::CoredumpVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        destination: "/var/crash/vm-a.dump".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::StartNetwork => {
            server
                .start_network(node_transition_request(
                    proto::StartNetworkRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::StopNetwork => {
            server
                .stop_network(node_transition_request(
                    proto::StopNetworkRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                        force: false,
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::RestartNetwork => {
            server
                .restart_network(node_transition_request(
                    proto::RestartNetworkRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::UpdateOverlay => {
            server
                .update_overlay(node_transition_request(
                    proto::UpdateOverlayRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                        vni: 42,
                        ..Default::default()
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::SendGratuitousArp => {
            server
                .send_gratuitous_arp(node_transition_request(
                    proto::SendGratuitousArpRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                        vm_ip: "10.0.0.5".into(),
                        bridge_name: "br0".into(),
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
        AdoptedLifecycleRpc::MigrateVm => {
            server
                .migrate_vm(node_transition_request(
                    proto::MigrateVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        source_node_id: "node-a".into(),
                        destination_node_id: "node-b".into(),
                        config: Some(proto::MigrationConfig {
                            pause_first: true,
                            // ADR-056: audit-outbox coupling is orthogonal to
                            // TCP/TLS admission; unix keeps this fixture
                            // admissible without a migration CA/CIDR.
                            receiver_url: "unix:///tmp/chv-adopted-lifecycle.sock".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    "node-a",
                    operation_id,
                ))
                .await
        }
    }
}

async fn call_adopted_lifecycle_rpc_service(
    service: &crate::lifecycle::LifecycleServiceImplementation,
    rpc: AdoptedLifecycleRpc,
    operation_id: &str,
    audit: Option<&AdoptedAudit<'_>>,
) -> Result<proto::AckResponse, ControlPlaneServiceError> {
    let meta = Some(node_transition_meta("node-a", operation_id));
    match rpc {
        AdoptedLifecycleRpc::CreateVm => {
            service
                .create_vm(
                    proto::CreateVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm: Some(proto::VmMutationSpec {
                            vm_id: "vm-a".into(),
                            vm_spec_json: Vec::new(),
                        }),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::ResizeVm => {
            service
                .resize_vm(
                    proto::ResizeVmRequest {
                        expected_generation: None,
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        desired_vcpus: Some(4),
                        desired_memory_bytes: Some(8 * 1024 * 1024 * 1024),
                        desired_balloon_bytes: None,
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::PowerButtonVm => {
            service
                .power_button_vm(
                    proto::PowerButtonVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::InjectNmiVm => {
            service
                .inject_nmi_vm(
                    proto::InjectNmiVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::AddDisk => {
            service
                .add_disk(
                    proto::AddDiskRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        disk_path: "/var/lib/chv/disks/data.raw".into(),
                        read_only: false,
                        disk_id: "disk-1".into(),
                        image_type: Some("raw".into()),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::RemoveDevice => {
            service
                .remove_device(
                    proto::RemoveDeviceRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        device_id: "dev-1".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::AddNet => {
            service
                .add_net(
                    proto::AddNetRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        tap_name: "tap0".into(),
                        mac_address: "02:00:00:00:00:01".into(),
                        net_id: "net-1".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::ResizeDisk => {
            service
                .resize_disk(
                    proto::ResizeDiskRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        disk_id: "disk-1".into(),
                        new_size_bytes: 2 * 1024 * 1024 * 1024,
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::CoredumpVm => {
            service
                .coredump_vm(
                    proto::CoredumpVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        destination: "/var/crash/vm-a.dump".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::StartNetwork => {
            service
                .start_network(
                    proto::StartNetworkRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::StopNetwork => {
            service
                .stop_network(
                    proto::StopNetworkRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                        force: false,
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::RestartNetwork => {
            service
                .restart_network(
                    proto::RestartNetworkRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::UpdateOverlay => {
            service
                .update_overlay(
                    proto::UpdateOverlayRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                        vni: 42,
                        ..Default::default()
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::SendGratuitousArp => {
            service
                .send_gratuitous_arp(
                    proto::SendGratuitousArpRequest {
                        meta,
                        node_id: "node-a".into(),
                        network_id: "network-a".into(),
                        vm_ip: "10.0.0.5".into(),
                        bridge_name: "br0".into(),
                    },
                    audit,
                )
                .await
        }
        AdoptedLifecycleRpc::MigrateVm => {
            service
                .migrate_vm(
                    proto::MigrateVmRequest {
                        meta,
                        node_id: "node-a".into(),
                        vm_id: "vm-a".into(),
                        source_node_id: "node-a".into(),
                        destination_node_id: "node-b".into(),
                        config: Some(proto::MigrationConfig {
                            pause_first: true,
                            // ADR-056: audit-outbox coupling is orthogonal to
                            // TCP/TLS admission; unix keeps this fixture
                            // admissible without a migration CA/CIDR.
                            receiver_url: "unix:///tmp/chv-adopted-lifecycle.sock".into(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    audit,
                )
                .await
        }
    }
}

async fn assert_adopted_lifecycle_rpc_state(
    db: &TestDb,
    rpc: AdoptedLifecycleRpc,
    operation_id: &str,
) {
    let (operation_type, status): (String, String) =
        sqlx::query_as("SELECT operation_type, status FROM operations WHERE idempotency_key = ?")
            .bind(format!("request:{operation_id}"))
            .fetch_one(&db.pool)
            .await
            .expect("read journaled operation");
    assert_eq!(operation_type, rpc.action(), "{rpc:?}: operation type");
    assert_eq!(status, "Accepted", "{rpc:?}: operation accepted");

    match rpc {
        AdoptedLifecycleRpc::CreateVm => {
            let power: Option<String> = sqlx::query_scalar(
                "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-a'",
            )
            .fetch_one(&db.pool)
            .await
            .expect("create vm desired state");
            assert_eq!(power.as_deref(), Some("Created"));
        }
        AdoptedLifecycleRpc::ResizeVm => {
            let (cpu, memory): (Option<i64>, Option<i64>) = sqlx::query_as(
                "SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = 'vm-a'",
            )
            .fetch_one(&db.pool)
            .await
            .expect("resize vm desired state");
            assert_eq!(cpu, Some(4));
            assert_eq!(memory, Some(8 * 1024 * 1024 * 1024));
        }
        AdoptedLifecycleRpc::PowerButtonVm => {
            let power: Option<String> = sqlx::query_scalar(
                "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-a'",
            )
            .fetch_one(&db.pool)
            .await
            .expect("power button desired state");
            assert_eq!(power.as_deref(), Some("Stopped"));
        }
        AdoptedLifecycleRpc::InjectNmiVm => {
            let (desired_generation, desired_power): (i64, Option<String>) = sqlx::query_as(
                "SELECT desired_generation, desired_power_state \
                 FROM vm_desired_state WHERE vm_id = 'vm-a'",
            )
            .fetch_one(&db.pool)
            .await
            .expect("nmi vm desired state");
            assert_eq!(
                desired_generation, 1,
                "NMI must not advance desired generation"
            );
            assert_eq!(
                desired_power.as_deref(),
                Some("Running"),
                "NMI must not mutate desired power state"
            );
            let observed: String = sqlx::query_scalar(
                "SELECT runtime_status FROM vm_observed_state WHERE vm_id = 'vm-a'",
            )
            .fetch_one(&db.pool)
            .await
            .expect("nmi vm observed state");
            assert_eq!(observed, "Running", "NMI must not rewrite observed state");
        }
        AdoptedLifecycleRpc::StartNetwork
        | AdoptedLifecycleRpc::StopNetwork
        | AdoptedLifecycleRpc::RestartNetwork => {
            let status: Option<String> = sqlx::query_scalar(
                "SELECT desired_status FROM network_desired_state WHERE network_id = 'network-a'",
            )
            .fetch_one(&db.pool)
            .await
            .expect("network desired state");
            let expected = match rpc {
                AdoptedLifecycleRpc::StartNetwork => "Active",
                AdoptedLifecycleRpc::StopNetwork => "Inactive",
                AdoptedLifecycleRpc::RestartNetwork => "Restarting",
                _ => unreachable!(),
            };
            assert_eq!(status.as_deref(), Some(expected));
        }
        _ => {}
    }
}

/// Row 7: compute resize is refused before journaling an operation or
/// mutating desired state while the VM is not proven stopped.
#[tokio::test]
async fn adopted_resize_vm_refuses_non_stopped_or_unknown_power_state_before_journaling() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_vm(&db.pool, "vm-a", "node-a").await;
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, cpu_count, memory_bytes) \
         VALUES ('vm-a', 1, 'Running', 1, 1024)",
    )
    .execute(&db.pool)
    .await
    .expect("seed vm desired state");
    let service = lifecycle_impl(&db);
    let request = || proto::ResizeVmRequest {
        expected_generation: None,
        meta: Some(node_transition_meta("node-a", "op-resize-refused")),
        node_id: "node-a".into(),
        vm_id: "vm-a".into(),
        desired_vcpus: Some(4),
        desired_memory_bytes: Some(8 * 1024 * 1024 * 1024),
        desired_balloon_bytes: None,
    };
    let assert_refused = || async {
        let before: (i64, Option<String>, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, desired_power_state, cpu_count, memory_bytes \
             FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&db.pool)
        .await
        .expect("read desired state before refusal");
        let err = service
            .resize_vm(request(), None)
            .await
            .expect_err("non-stopped or unknown power state must be refused");
        assert!(
            matches!(
                err,
                ControlPlaneServiceError::FailedPrecondition(ref message)
                    if message.contains("must be stopped before resize")
            ),
            "unexpected error: {err:?}"
        );
        let operation_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-a' AND operation_type = 'ResizeVm'",
        )
        .fetch_one(&db.pool)
        .await
        .expect("count resize operations");
        assert_eq!(operation_count, 0);
        let after: (i64, Option<String>, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, desired_power_state, cpu_count, memory_bytes \
             FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&db.pool)
        .await
        .expect("read desired state after refusal");
        assert_eq!(after, before, "refusal must not mutate desired state");
    };

    // Desired Running with no observation.
    assert_refused().await;

    // Desired Stopped but observed Running.
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-a'")
        .execute(&db.pool)
        .await
        .expect("set desired stopped");
    sqlx::query(
        "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status) \
         VALUES ('vm-a', 1, 'Running')",
    )
    .execute(&db.pool)
    .await
    .expect("seed observed running");
    assert_refused().await;

    // Unrecognized observed state fails closed.
    sqlx::query("UPDATE vm_observed_state SET runtime_status = 'Exploded' WHERE vm_id = 'vm-a'")
        .execute(&db.pool)
        .await
        .expect("set unknown observed");
    assert_refused().await;

    // Missing desired power state fails closed even with observed Stopped.
    sqlx::query("UPDATE vm_observed_state SET runtime_status = 'Stopped' WHERE vm_id = 'vm-a'")
        .execute(&db.pool)
        .await
        .expect("set observed stopped");
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = NULL WHERE vm_id = 'vm-a'")
        .execute(&db.pool)
        .await
        .expect("clear desired power state");
    assert_refused().await;
}

#[tokio::test]
async fn server_audit_adopted_lifecycle_rpcs_adopt_outbox_per_rpc() {
    for rpc in AdoptedLifecycleRpc::ALL {
        let db = TestDb::new().await;
        seed_adopted_lifecycle_rpc_fixture(&db, rpc).await;
        let server = adopted_lifecycle_server(&db);
        let operation_id = format!("op-{rpc:?}");

        call_adopted_lifecycle_rpc(&server, rpc, &operation_id)
            .await
            .expect("the adopted lifecycle RPC succeeds");

        assert_adopted_lifecycle_rpc_state(&db, rpc, &operation_id).await;

        assert!(
            audit_rows(&db.pool).await.is_empty(),
            "{rpc:?}: adopted success skips the post-hoc direct insert"
        );
        let rows = outbox_rows(&db.pool).await;
        assert_eq!(rows.len(), 1, "{rpc:?}: exactly one outbox row");
        let row = &rows[0];
        assert_eq!(row.status, AUDIT_OUTBOX_PENDING);
        let payload = row.parse_payload().expect("payload parses");
        assert_eq!(payload.action, rpc.action());
        assert_eq!(
            payload.path,
            format!("chv.controlplane.node.v1.LifecycleService/{}", rpc.action())
        );
        assert_eq!(payload.resource_kind.as_deref(), Some(rpc.resource_kind()));
        assert_eq!(payload.resource_id.as_deref(), Some(rpc.resource_id()));
        assert_eq!(payload.operation_id.as_deref(), Some(operation_id.as_str()));
        assert_eq!(payload.outcome, "success");
        assert_eq!(payload.status_code, 200);
        assert_metadata_is_allowlisted(&payload.metadata, "mtls");

        let dispatched = dispatch_one(&db, row.created_at_ms).await;
        assert_eq!(dispatched[0].audit_id, row.audit_id);
        assert_eq!(dispatched[0].action, rpc.action());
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
async fn server_audit_adopted_lifecycle_crash_replay_writes_exactly_one_row() {
    for rpc in AdoptedLifecycleRpc::ALL {
        let db = TestDb::new().await;
        seed_adopted_lifecycle_rpc_fixture(&db, rpc).await;
        let service = lifecycle_impl(&db);

        // Deterministic crash: commit the mutation + outbox row, then never
        // run the adapter's `finish_audited` (the process died before it).
        let now = chv_common::now_unix_ms();
        let outbox_id = format!("ob-lifecycle-crash-{rpc:?}");
        let audit_id = format!("audit-lifecycle-crash-{rpc:?}");
        let insert = adopted_lifecycle_audit_insert(
            &outbox_id,
            &audit_id,
            rpc.action(),
            rpc.resource_kind(),
            rpc.resource_id(),
            "op-lifecycle-crash",
            now,
        );
        let committed = std::sync::atomic::AtomicBool::new(false);
        let coupling = AdoptedAudit::new(&insert, &committed);
        call_adopted_lifecycle_rpc_service(&service, rpc, "op-lifecycle-crash", Some(&coupling))
            .await
            .expect("mutation commits with its outbox row");
        assert!(
            coupling.was_committed(),
            "{rpc:?}: the service marks the enqueue committed"
        );
        assert_adopted_lifecycle_rpc_state(&db, rpc, "op-lifecycle-crash").await;

        assert!(
            audit_rows(&db.pool).await.is_empty(),
            "{rpc:?}: no post-hoc row yet"
        );
        let pending = outbox_rows(&db.pool).await;
        assert_eq!(pending.len(), 1, "{rpc:?}: pending row survives crash");

        let rows = dispatch_one(&db, pending[0].created_at_ms).await;
        assert_eq!(rows[0].audit_id, audit_id);
        assert_eq!(rows[0].action, rpc.action());
        assert_eq!(rows[0].operation_id.as_deref(), Some("op-lifecycle-crash"));

        let again = dispatcher(&db.pool)
            .dispatch_pass(pending[0].created_at_ms + 60_000)
            .await
            .expect("second pass");
        assert_eq!(again, 0, "{rpc:?}: a dispatched row is never replayed");
        assert_eq!(audit_rows(&db.pool).await.len(), 1);
    }
}

#[tokio::test]
async fn server_audit_adopted_lifecycle_rpc_rolls_back_mutation_when_outbox_enqueue_fails() {
    for rpc in AdoptedLifecycleRpc::ALL {
        let db = TestDb::new().await;
        seed_adopted_lifecycle_rpc_fixture(&db, rpc).await;
        // Make only the outbox unavailable: every mutation below would still
        // apply on its own, so only the shared transaction can roll it back.
        sqlx::query("DROP TABLE audit_outbox")
            .execute(&db.pool)
            .await
            .expect("drop outbox table");
        let server = adopted_lifecycle_server(&db);
        let operation_id = format!("op-rollback-{rpc:?}");

        let status = call_adopted_lifecycle_rpc(&server, rpc, &operation_id)
            .await
            .expect_err("a failed evidence enqueue must fail the RPC");
        assert_eq!(status.code(), Code::Internal, "{rpc:?}");

        match rpc {
            AdoptedLifecycleRpc::CreateVm => {
                let vms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms WHERE vm_id = 'vm-a'")
                    .fetch_one(&db.pool)
                    .await
                    .expect("count vms");
                assert_eq!(vms, 0, "{rpc:?}: created VM must roll back");
            }
            AdoptedLifecycleRpc::ResizeVm => {
                let (cpu, memory): (Option<i64>, Option<i64>) = sqlx::query_as(
                    "SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = 'vm-a'",
                )
                .fetch_one(&db.pool)
                .await
                .expect("read vm desired state");
                assert_eq!(cpu, Some(1), "{rpc:?}: resize must roll back");
                assert_eq!(memory, Some(1024), "{rpc:?}: resize must roll back");
            }
            AdoptedLifecycleRpc::PowerButtonVm => {
                let rows: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM vm_desired_state WHERE vm_id = 'vm-a'",
                )
                .fetch_one(&db.pool)
                .await
                .expect("count vm desired state");
                assert_eq!(rows, 0, "{rpc:?}: power-button intent must roll back");
            }
            AdoptedLifecycleRpc::StartNetwork
            | AdoptedLifecycleRpc::StopNetwork
            | AdoptedLifecycleRpc::RestartNetwork => {
                let rows: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM network_desired_state WHERE network_id = 'network-a'",
                )
                .fetch_one(&db.pool)
                .await
                .expect("count network desired state");
                assert_eq!(rows, 0, "{rpc:?}: network intent must roll back");
            }
            _ => {
                let status: String =
                    sqlx::query_scalar("SELECT status FROM operations WHERE idempotency_key = ?")
                        .bind(format!("request:{operation_id}"))
                        .fetch_one(&db.pool)
                        .await
                        .expect("read operation status");
                assert_eq!(
                    status, "Pending",
                    "{rpc:?}: operation acceptance must roll back"
                );
            }
        }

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

#[tokio::test]
async fn server_audit_adopted_mock_create_vm_without_enqueue_writes_one_direct_row_and_no_outbox() {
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
    // A service that ignores the ticket still composes safely: the adapter
    // records one direct row and never touches the outbox.
    server
        .create_vm(request)
        .await
        .expect_err("the mock create is unimplemented");

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "a mock that ignores the ticket enqueues nothing"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(rows.len(), 1, "exactly one direct row, as before");
    assert_eq!(rows[0].action, "CreateVm");
    assert_eq!(rows[0].outcome, "failed");
    assert_eq!(rows[0].status_code, 501);
    assert_eq!(rows[0].resource_kind.as_deref(), Some("vm"));
}

#[tokio::test]
async fn server_audit_unadopted_shims_and_relays_write_direct_rows_without_outbox() {
    let db = TestDb::new().await;
    let server = LifecycleServer::new(Arc::new(MockLifecycle::default()))
        .with_audit(AuditLogRepository::new(db.pool.clone()));

    let create_volume = server
        .create_volume(peer_request(
            proto::CreateVolumeRequest {
                meta: Some(meta("op-create-volume-shim")),
                node_id: "node-a".into(),
                volume: Some(proto::VolumeMutationSpec {
                    volume_id: "vol-shim".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            "node-a",
        ))
        .await
        .expect_err("CreateVolume is a no-mutation shim");
    assert_eq!(create_volume.code(), Code::Unimplemented);

    let delete_volume = server
        .delete_volume(peer_request(
            proto::DeleteVolumeRequest {
                meta: Some(meta("op-delete-volume-shim")),
                node_id: "node-a".into(),
                volume_id: "vol-shim".into(),
                ..Default::default()
            },
            "node-a",
        ))
        .await
        .expect_err("DeleteVolume is a no-mutation shim");
    assert_eq!(delete_volume.code(), Code::Unimplemented);

    let apply_policy = server
        .apply_network_policy(peer_request(
            proto::ApplyNetworkPolicyRequest {
                meta: Some(meta("op-apply-policy-shim")),
                node_id: "node-a".into(),
                network_id: "network-a".into(),
                policy_json: Vec::new(),
            },
            "node-a",
        ))
        .await
        .expect_err("ApplyNetworkPolicy is a no-mutation shim");
    assert_eq!(apply_policy.code(), Code::Unimplemented);

    let resolve = server
        .resolve_inspect_required_operation(node_transition_request(
            proto::ResolveInspectRequiredOperationRequest {
                meta: Some(proto::RequestMeta {
                    target_node_id: "node-a".into(),
                    ..node_transition_meta("node-a", "op-resolve-relay")
                }),
                vm_id: "vm-a".into(),
                operation_id: "agent-op-1".into(),
                disposition: "succeeded".into(),
                note: "inspected".into(),
            },
            "node-a",
            "op-resolve-relay",
        ))
        .await
        .expect_err("the relay has no node egress in this fixture");
    assert_eq!(resolve.code(), Code::Unimplemented);

    let ping = server
        .ping_vmm(Request::new(proto::PingVmmRequest {
            node_id: "node-a".into(),
            vm_id: "vm-a".into(),
        }))
        .await
        .expect_err("ping_vmm is not served");
    assert_eq!(ping.code(), Code::Unimplemented);

    let probe = server
        .probe_volume_artifact(Request::new(proto::ProbeVolumeArtifactRequest {
            meta: Some(meta("op-probe")),
            node_id: "node-a".into(),
            volume_id: "vol-a".into(),
            locator: "vol-a.img".into(),
            backend_class: String::new(),
        }))
        .await
        .expect_err("probe_volume_artifact is not served");
    assert_eq!(probe.code(), Code::Unimplemented);

    let status = server
        .get_operation_status(Request::new(proto::GetOperationStatusRequest::default()))
        .await
        .expect_err("get_operation_status is not served");
    assert_eq!(status.code(), Code::Unimplemented);

    assert!(
        outbox_rows(&db.pool).await.is_empty(),
        "non-mutating shims and relays never touch the outbox"
    );
    let rows = audit_rows(&db.pool).await;
    assert_eq!(
        rows.len(),
        4,
        "the three audited shims and the relay each record one direct row"
    );
    let actions: Vec<&str> = rows.iter().map(|row| row.action.as_str()).collect();
    for expected in [
        "CreateVolume",
        "DeleteVolume",
        "ApplyNetworkPolicy",
        "ResolveInspectRequiredOperation",
    ] {
        assert!(
            actions.contains(&expected),
            "missing {expected}: {actions:?}"
        );
    }
    for row in rows {
        assert_eq!(row.outcome, "failed");
        assert_eq!(row.status_code, 501);
    }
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

#[tokio::test]
async fn balloon_resize_persists_target_is_live_and_replay_is_fenced() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_vm(&db.pool, "vm-a", "node-a").await;
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, target_node_id, cpu_count, \
          memory_bytes, balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
          balloon_free_page_reporting) \
         VALUES ('vm-a', 1, 'Running', 'node-a', 2, 4096, 1, 0, 0, 1)",
    )
    .execute(&db.pool)
    .await
    .expect("seed balloon desired state");
    // Balloon-only resize requires explicit desired+observed Running evidence.
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, observed_power_state) \
         VALUES ('vm-a', 1, 'Running', 'Running')",
    )
    .execute(&db.pool)
    .await
    .expect("seed observed running");
    let service = lifecycle_impl(&db);
    let request = |op_id: &str, target: u64| {
        let mut meta = node_transition_meta("node-a", op_id);
        meta.desired_state_version = "auto".into();
        proto::ResizeVmRequest {
            expected_generation: None,
            meta: Some(meta),
            node_id: "node-a".into(),
            vm_id: "vm-a".into(),
            desired_vcpus: None,
            desired_memory_bytes: None,
            desired_balloon_bytes: Some(target),
        }
    };

    service
        .resize_vm(request("op-balloon-target-1", 1024), None)
        .await
        .expect("balloon-only resize accepted while running");
    let row: (i64, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, balloon_size_bytes, balloon_deflate_on_oom, \
                balloon_free_page_reporting FROM vm_desired_state WHERE vm_id = 'vm-a'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read balloon desired state");
    assert!(row.0 > 1, "balloon target must advance desired generation");
    assert_eq!((row.1, row.2, row.3), (Some(1024), Some(0), Some(1)));
    let (operation_type, correlation): (String, Option<String>) = sqlx::query_as(
        "SELECT operation_type, correlation_id FROM operations WHERE resource_id = 'vm-a' \
         AND operation_type = 'ResizeVm' LIMIT 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read resize operation");
    assert_eq!(operation_type, "ResizeVm");
    assert_eq!(correlation.as_deref(), Some("balloon_bytes=1024"));

    // Exact replay with the same operation id is idempotent (no second row).
    service
        .resize_vm(request("op-balloon-target-1", 1024), None)
        .await
        .expect("exact replay accepted");
    let op_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-a' AND operation_type = 'ResizeVm'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count resize operations");
    assert_eq!(op_count, 1, "replay must not journal a second operation");

    // Same id with a different target is a conflict and leaves state intact.
    let err = service
        .resize_vm(request("op-balloon-target-1", 2048), None)
        .await
        .expect_err("mismatched replay must conflict");
    assert!(
        matches!(err, ControlPlaneServiceError::Conflict(_)),
        "unexpected replay error: {err:?}"
    );

    // Combined compute+balloon is refused before journaling.
    let err = service
        .resize_vm(
            {
                let mut meta = node_transition_meta("node-a", "op-combined");
                meta.desired_state_version = "auto".into();
                proto::ResizeVmRequest {
                    expected_generation: None,
                    meta: Some(meta),
                    node_id: "node-a".into(),
                    vm_id: "vm-a".into(),
                    desired_vcpus: Some(4),
                    desired_memory_bytes: None,
                    desired_balloon_bytes: Some(512),
                }
            },
            None,
        )
        .await
        .expect_err("combined resize must be refused");
    assert!(matches!(err, ControlPlaneServiceError::InvalidArgument(_)));

    // Out-of-bounds target (>= configured memory) is refused before journaling.
    let err = service
        .resize_vm(request("op-balloon-oob", 4096), None)
        .await
        .expect_err("target at RAM must be refused");
    assert!(matches!(err, ControlPlaneServiceError::InvalidArgument(_)));
    let op_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-a' AND operation_type = 'ResizeVm'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count resize operations");
    assert_eq!(op_count, 1);

    // VM without a balloon device refuses with FailedPrecondition.
    sqlx::query(
        "UPDATE vm_desired_state SET balloon_enabled = NULL, balloon_size_bytes = NULL, \
         balloon_deflate_on_oom = NULL, balloon_free_page_reporting = NULL WHERE vm_id = 'vm-a'",
    )
    .execute(&db.pool)
    .await
    .expect("clear balloon state");
    let err = service
        .resize_vm(request("op-balloon-absent", 512), None)
        .await
        .expect_err("lacks-balloon VM must refuse");
    assert!(matches!(
        err,
        ControlPlaneServiceError::FailedPrecondition(_)
    ));
}

#[tokio::test]
async fn balloon_resize_refuses_non_running_power_states_before_journaling() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_vm(&db.pool, "vm-a", "node-a").await;
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, target_node_id, cpu_count, \
          memory_bytes, balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
          balloon_free_page_reporting) \
         VALUES ('vm-a', 1, 'Running', 'node-a', 2, 4096, 1, 0, 0, 1)",
    )
    .execute(&db.pool)
    .await
    .expect("seed balloon desired state");
    let service = lifecycle_impl(&db);

    for (label, desired, observed, expected_code) in [
        (
            "stopped",
            "Stopped",
            Some("Stopped"),
            "BALLOON_TARGET_VM_NOT_RUNNING",
        ),
        (
            "paused",
            "Running",
            Some("Paused"),
            "BALLOON_TARGET_VM_NOT_RUNNING",
        ),
        (
            "unknown",
            "Running",
            Some("Unknown"),
            "BALLOON_TARGET_VM_STATE_UNOBSERVED",
        ),
        (
            "desired-unknown",
            "Unknown",
            Some("Running"),
            "BALLOON_TARGET_VM_STATE_UNOBSERVED",
        ),
        (
            "missing-observed",
            "Running",
            None,
            "BALLOON_TARGET_VM_STATE_UNOBSERVED",
        ),
    ] {
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = ? WHERE vm_id = 'vm-a'")
            .bind(desired)
            .execute(&db.pool)
            .await
            .expect("set desired power state");
        sqlx::query("DELETE FROM vm_observed_state WHERE vm_id = 'vm-a'")
            .execute(&db.pool)
            .await
            .expect("clear observed state");
        if let Some(observed) = observed {
            sqlx::query(
                "INSERT INTO vm_observed_state \
                 (vm_id, observed_generation, runtime_status, observed_power_state) \
                 VALUES ('vm-a', 1, 'Running', ?)",
            )
            .bind(observed)
            .execute(&db.pool)
            .await
            .expect("seed observed power state");
        }
        let mut meta = node_transition_meta("node-a", &format!("op-balloon-{label}"));
        meta.desired_state_version = "auto".into();
        let error = service
            .resize_vm(
                proto::ResizeVmRequest {
                    expected_generation: None,
                    meta: Some(meta),
                    node_id: "node-a".into(),
                    vm_id: "vm-a".into(),
                    desired_vcpus: None,
                    desired_memory_bytes: None,
                    desired_balloon_bytes: Some(1024),
                },
                None,
            )
            .await
            .expect_err("non-running VM must refuse balloon target");
        match error {
            ControlPlaneServiceError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 409, "{label}");
                assert_eq!(code, expected_code, "{label}");
            }
            other => panic!("{label}: expected typed ClusterApi refusal, got {other:?}"),
        }
        let op_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-a'")
                .fetch_one(&db.pool)
                .await
                .expect("count operations");
        assert_eq!(op_count, 0, "{label}: refusal must journal nothing");
        let (generation, target): (i64, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes \
             FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&db.pool)
        .await
        .expect("read desired state");
        assert_eq!((generation, target), (1, Some(0)), "{label}: target intact");
    }
}

/// #1254 review (finding 1): an accepted balloon resize retried with the same
/// caller operation id remains an idempotent readback after the VM stops or
/// pauses. The early replay path must not re-run the Running gate, journal a
/// new operation/event, change the target/generation, or commit the replay
/// audit ticket. Mismatched id reuse is Conflict and a fresh non-Running
/// request still refuses with typed 409 and journals nothing.
#[tokio::test]
async fn balloon_resize_exact_replay_survives_stop_and_pause_without_journaling() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_vm(&db.pool, "vm-a", "node-a").await;
    sqlx::query(
        "INSERT INTO vm_desired_state \
     (vm_id, desired_generation, desired_power_state, target_node_id, cpu_count, \
      memory_bytes, balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
      balloon_free_page_reporting) \
     VALUES ('vm-a', 1, 'Running', 'node-a', 2, 4096, 1, 0, 0, 1)",
    )
    .execute(&db.pool)
    .await
    .expect("seed balloon desired state");
    sqlx::query(
        "INSERT INTO vm_observed_state \
     (vm_id, observed_generation, runtime_status, observed_power_state) \
     VALUES ('vm-a', 1, 'Running', 'Running')",
    )
    .execute(&db.pool)
    .await
    .expect("seed observed running");
    let service = lifecycle_impl(&db);
    let request = |op_id: &str, vm_id: &str, target: u64| {
        let mut meta = node_transition_meta("node-a", op_id);
        meta.desired_state_version = "auto".into();
        proto::ResizeVmRequest {
            expected_generation: None,
            meta: Some(meta),
            node_id: "node-a".into(),
            vm_id: vm_id.into(),
            desired_vcpus: None,
            desired_memory_bytes: None,
            desired_balloon_bytes: Some(target),
        }
    };

    let now = chv_common::now_unix_ms();
    let first_insert = adopted_lifecycle_audit_insert(
        "ob-balloon-replay-first",
        "audit-balloon-replay-first",
        "ResizeVm",
        "vm",
        "vm-a",
        "ResizeVm-balloon-replay",
        now,
    );
    let first_committed = std::sync::atomic::AtomicBool::new(false);
    let first_coupling = AdoptedAudit::new(&first_insert, &first_committed);
    let first_ack = service
        .resize_vm(
            request("op-balloon-replay", "vm-a", 1024),
            Some(&first_coupling),
        )
        .await
        .expect("fresh balloon resize accepted while Running");
    assert!(
        first_coupling.was_committed(),
        "fresh accept commits its audit ticket"
    );
    let stored_operation_id = first_ack
        .result
        .as_ref()
        .expect("ack result")
        .operation_id
        .clone();
    assert!(
        stored_operation_id.starts_with("ResizeVm-"),
        "CP mints the operation id: {stored_operation_id}"
    );
    assert_eq!(
        outbox_rows(&db.pool).await.len(),
        1,
        "fresh accept enqueues one audit outbox row"
    );
    let operations_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&db.pool)
        .await
        .expect("count operations");
    let (generation_before, target_before): (i64, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, balloon_size_bytes \
     FROM vm_desired_state WHERE vm_id = 'vm-a'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read desired state after accept");
    assert_eq!(operations_before, 1);
    assert_eq!(target_before, Some(1024));

    // Seed an unrelated operation-type row to prove reuse across operation
    // types still conflicts before any gate or write.
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, correlation_id, requested_at)
       VALUES ('StopVm-type-conflict', 'request:op-balloon-wrong-type', 'vm', 'vm-a',
               'StopVm', 'Accepted', NULL,
               strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&db.pool)
    .await
    .expect("seed unrelated operation for type-conflict check");
    let operations_before_checks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&db.pool)
        .await
        .expect("count operations after unrelated seed");
    let events_before_checks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
        .fetch_one(&db.pool)
        .await
        .expect("count events after unrelated seed");

    for (label, desired, observed) in [
        ("stopped", "Stopped", "Stopped"),
        ("paused", "Running", "Paused"),
    ] {
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = ? WHERE vm_id = 'vm-a'")
            .bind(desired)
            .execute(&db.pool)
            .await
            .expect("set desired power state");
        sqlx::query("DELETE FROM vm_observed_state WHERE vm_id = 'vm-a'")
            .execute(&db.pool)
            .await
            .expect("clear observed state");
        sqlx::query(
            "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, observed_power_state) \
         VALUES ('vm-a', 1, 'Running', ?)",
        )
        .bind(observed)
        .execute(&db.pool)
        .await
        .expect("seed observed power state");

        let replay_insert = adopted_lifecycle_audit_insert(
            &format!("ob-balloon-replay-{label}"),
            &format!("audit-balloon-replay-{label}"),
            "ResizeVm",
            "vm",
            "vm-a",
            &stored_operation_id,
            now + 1,
        );
        let replay_committed = std::sync::atomic::AtomicBool::new(false);
        let replay_coupling = AdoptedAudit::new(&replay_insert, &replay_committed);
        let replay_ack = service
            .resize_vm(
                request("op-balloon-replay", "vm-a", 1024),
                Some(&replay_coupling),
            )
            .await
            .unwrap_or_else(|e| panic!("{label}: exact replay must succeed, got {e:?}"));
        assert_eq!(
            replay_ack.result.as_ref().expect("ack result").operation_id,
            stored_operation_id,
            "{label}: replay returns the stored operation id"
        );
        assert!(
            !replay_coupling.was_committed(),
            "{label}: replay must leave its audit ticket uncommitted"
        );
        assert_eq!(
            outbox_rows(&db.pool).await.len(),
            1,
            "{label}: replay must not enqueue an audit row"
        );
        let operations_now: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&db.pool)
            .await
            .expect("count operations");
        assert_eq!(
            operations_now, operations_before_checks,
            "{label}: replay must not journal an operation"
        );
        let events_now: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(&db.pool)
            .await
            .expect("count events");
        assert_eq!(
            events_now, events_before_checks,
            "{label}: replay must not emit events"
        );
        let (generation_now, target_now): (i64, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = 'vm-a'",
        )
        .fetch_one(&db.pool)
        .await
        .expect("read desired state");
        assert_eq!(
            (generation_now, target_now),
            (generation_before, target_before),
            "{label}: replay leaves target/generation unchanged"
        );

        // Mismatched target, VM, and operation type all conflict before gates.
        for (conflict_label, vm_id, target) in
            [("target", "vm-a", 2048u64), ("vm", "vm-b", 1024u64)]
        {
            let error = service
                .resize_vm(request("op-balloon-replay", vm_id, target), None)
                .await
                .expect_err("mismatched replay must conflict");
            assert!(
                matches!(error, ControlPlaneServiceError::Conflict(_)),
                "{label}/{conflict_label}: expected Conflict, got {error:?}"
            );
        }
        let error = service
            .resize_vm(request("op-balloon-wrong-type", "vm-a", 1024), None)
            .await
            .expect_err("operation-type mismatch must conflict");
        assert!(
            matches!(error, ControlPlaneServiceError::Conflict(_)),
            "{label}/type: expected Conflict, got {error:?}"
        );
        assert_eq!(
            outbox_rows(&db.pool).await.len(),
            1,
            "{label}: conflicts must not enqueue audit"
        );
        let operations_after_conflicts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&db.pool)
            .await
            .expect("count operations after conflicts");
        assert_eq!(operations_after_conflicts, operations_before_checks);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events")
                .fetch_one(&db.pool)
                .await
                .expect("count events after conflicts"),
            events_before_checks
        );
    }

    // Fresh non-Running request with a new operation id still hits the typed
    // gate and journals/commits nothing.
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-a'")
        .execute(&db.pool)
        .await
        .expect("set stopped desired state");
    sqlx::query(
        "UPDATE vm_observed_state SET observed_power_state = 'Stopped' WHERE vm_id = 'vm-a'",
    )
    .execute(&db.pool)
    .await
    .expect("set stopped observed state");
    let fresh_insert = adopted_lifecycle_audit_insert(
        "ob-balloon-fresh-stopped",
        "audit-balloon-fresh-stopped",
        "ResizeVm",
        "vm",
        "vm-a",
        "ResizeVm-fresh-stopped",
        now + 2,
    );
    let fresh_committed = std::sync::atomic::AtomicBool::new(false);
    let fresh_coupling = AdoptedAudit::new(&fresh_insert, &fresh_committed);
    let error = service
        .resize_vm(
            request("op-balloon-fresh-stopped", "vm-a", 1024),
            Some(&fresh_coupling),
        )
        .await
        .expect_err("fresh stopped request must refuse");
    match error {
        ControlPlaneServiceError::ClusterApi { status, code, .. } => {
            assert_eq!(status, 409);
            assert_eq!(code, "BALLOON_TARGET_VM_NOT_RUNNING");
        }
        other => panic!("expected typed ClusterApi refusal, got {other:?}"),
    }
    assert!(!fresh_coupling.was_committed());
    assert_eq!(outbox_rows(&db.pool).await.len(), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM operations")
            .fetch_one(&db.pool)
            .await
            .expect("count operations after fresh refusal"),
        operations_before_checks
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events")
            .fetch_one(&db.pool)
            .await
            .expect("count events after fresh refusal"),
        events_before_checks
    );
    let (generation_final, target_final): (i64, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, balloon_size_bytes \
     FROM vm_desired_state WHERE vm_id = 'vm-a'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read final desired state");
    assert_eq!(
        (generation_final, target_final),
        (generation_before, target_before)
    );
}

/// #1254 / ADR-054: compute resize setting memory must keep an enabled balloon
/// target strictly below the requested memory and reject at/below before
/// journaling; growth above the target succeeds, and a vCPU-only resize (memory
/// omitted) or an absent/disabled balloon is unaffected.
#[tokio::test]
async fn compute_resize_enforces_persisted_balloon_below_memory_boundary() {
    let db = TestDb::new().await;
    seed_node(&db, "node-a", None).await;
    seed_vm(&db.pool, "vm-balloon-compute", "node-a").await;
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_power_state, target_node_id, cpu_count, \
          memory_bytes, balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
          balloon_free_page_reporting) \
         VALUES ('vm-balloon-compute', 1, 'Stopped', 'node-a', 2, 4096, 1, 1024, 1, 1)",
    )
    .execute(&db.pool)
    .await
    .expect("seed balloon desired state");
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, observed_power_state) \
         VALUES ('vm-balloon-compute', 1, 'Stopped', 'Stopped')",
    )
    .execute(&db.pool)
    .await
    .expect("seed observed stopped");
    let service = lifecycle_impl(&db);
    let request = |op_id: &str, vcpus: Option<u32>, memory: Option<u64>| {
        let mut meta = node_transition_meta("node-a", op_id);
        meta.desired_state_version = "auto".into();
        proto::ResizeVmRequest {
            expected_generation: None,
            meta: Some(meta),
            node_id: "node-a".into(),
            vm_id: "vm-balloon-compute".into(),
            desired_vcpus: vcpus,
            desired_memory_bytes: memory,
            desired_balloon_bytes: None,
        }
    };

    for (label, memory) in [("equal", 1024u64), ("below", 512u64)] {
        let err = service
            .resize_vm(
                request(&format!("op-compute-balloon-{label}"), None, Some(memory)),
                None,
            )
            .await
            .expect_err("memory at/below balloon target must be refused");
        assert!(
            matches!(err, ControlPlaneServiceError::InvalidArgument(_)),
            "{label}: expected InvalidArgument, got {err:?}"
        );
    }
    let (generation, memory, size): (i64, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, memory_bytes, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = 'vm-balloon-compute'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read desired state after refusals");
    assert_eq!((generation, memory, size), (1, Some(4096), Some(1024)));
    let op_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-balloon-compute'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count operations after refusals");
    assert_eq!(op_count, 0, "refusals must journal nothing");

    // Growth above the balloon target is accepted.
    service
        .resize_vm(request("op-compute-balloon-grow", None, Some(8192)), None)
        .await
        .expect("memory above balloon target must be accepted");
    let (memory, size): (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT memory_bytes, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = 'vm-balloon-compute'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read desired state after growth");
    assert_eq!((memory, size), (Some(8192), Some(1024)));
    let op_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-balloon-compute'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count operations after growth");
    assert_eq!(op_count, 1);

    // Exact replay of the accepted compute resize remains idempotent.
    service
        .resize_vm(request("op-compute-balloon-grow", None, Some(8192)), None)
        .await
        .expect("exact compute resize replay must be accepted");
    let op_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-balloon-compute'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count operations after replay");
    assert_eq!(
        op_count, 1,
        "compute replay must not journal a second operation"
    );

    // vCPU-only resize omits memory and leaves memory/balloon untouched.
    service
        .resize_vm(request("op-compute-balloon-vcpu", Some(4), None), None)
        .await
        .expect("vCPU-only resize must not be blocked by balloon bound");
    let (cpu, memory, size): (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT cpu_count, memory_bytes, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = 'vm-balloon-compute'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("read desired state after vCPU resize");
    assert_eq!((cpu, memory, size), (Some(4), Some(8192), Some(1024)));

    // Absent/disabled balloon state allows shrinking memory.
    for (vm_id, balloon_enabled, balloon_size) in [
        ("vm-no-balloon", None, None),
        ("vm-disabled-balloon", Some(0i64), Some(2048i64)),
    ] {
        seed_vm(&db.pool, vm_id, "node-a").await;
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id, cpu_count, \
              memory_bytes, balloon_enabled, balloon_size_bytes) \
             VALUES (?, 1, 'Stopped', 'node-a', 2, 4096, ?, ?)",
        )
        .bind(vm_id)
        .bind(balloon_enabled)
        .bind(balloon_size)
        .execute(&db.pool)
        .await
        .expect("seed no/disabled balloon desired state");
        let mut meta = node_transition_meta("node-a", &format!("op-{vm_id}-shrink"));
        meta.desired_state_version = "auto".into();
        service
            .resize_vm(
                proto::ResizeVmRequest {
                    expected_generation: None,
                    meta: Some(meta),
                    node_id: "node-a".into(),
                    vm_id: vm_id.into(),
                    desired_vcpus: None,
                    desired_memory_bytes: Some(512),
                    desired_balloon_bytes: None,
                },
                None,
            )
            .await
            .unwrap_or_else(|err| panic!("{vm_id}: shrink must be allowed: {err:?}"));
        let stored_memory: Option<i64> =
            sqlx::query_scalar("SELECT memory_bytes FROM vm_desired_state WHERE vm_id = ?")
                .bind(vm_id)
                .fetch_one(&db.pool)
                .await
                .expect("read memory after shrink");
        assert_eq!(stored_memory, Some(512), "{vm_id}");
    }
}

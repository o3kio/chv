use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use tonic::transport::Channel;

pub struct EnrollmentClient {
    inner: proto::enrollment_service_client::EnrollmentServiceClient<Channel>,
}

/// Node identity issued for the *client* direction (agent → control plane),
/// plus the node-server identity the control plane dials (ADR-029 §3).
///
/// The server fields are empty when the control plane predates E01.3a: an
/// older control plane does not mint the second identity, and an agent must
/// then keep whatever node-server identity it already holds.
pub struct BootstrapResponse {
    pub node_id: String,
    pub certificate_pem: Vec<u8>,
    pub private_key_pem: Vec<u8>,
    pub ca_pem: Vec<u8>,
    pub server_certificate_pem: Vec<u8>,
    pub server_private_key_pem: Vec<u8>,
    /// Per-node control-plane -> agent credential issued once with this
    /// enrollment (#1054). `None` when talking to a control plane that
    /// predates per-node credentials (single-host legacy compatibility).
    pub node_credential: Option<chv_common::NodeAgentCredential>,
    /// CP-signed public migration TLS identity (ADR-056). `None` when talking
    /// to a control plane that predates migration TLS or has no migration CA.
    pub migration_tls: Option<proto::MigrationTlsIdentity>,
}

/// Both identities rotated in one commit. `server_*` is empty when the control
/// plane predates E01.3a.
pub struct RotatedCertificate {
    pub certificate_pem: Vec<u8>,
    pub private_key_pem: Vec<u8>,
    pub ca_pem: Vec<u8>,
    pub server_certificate_pem: Vec<u8>,
    pub server_private_key_pem: Vec<u8>,
    /// Fresh per-node agent credential rotated atomically with the certs
    /// (#1054). `None` from a legacy control plane.
    pub node_credential: Option<chv_common::NodeAgentCredential>,
    /// CP-signed public migration TLS identity (ADR-056), if issued.
    pub migration_tls: Option<proto::MigrationTlsIdentity>,
}

/// Convert the additive per-node credential fields from a proto response.
/// All-or-nothing: a partially populated response is refused rather than
/// silently downgrading the node to the legacy shared token.
fn node_credential_from_proto(
    credential_id: String,
    secret: String,
    audience: String,
    epoch: u64,
) -> Result<Option<chv_common::NodeAgentCredential>, ChvError> {
    if credential_id.is_empty() && secret.is_empty() && audience.is_empty() && epoch == 0 {
        return Ok(None);
    }
    if credential_id.trim().is_empty()
        || secret.trim().is_empty()
        || audience.trim().is_empty()
        || epoch == 0
    {
        return Err(ChvError::Internal {
            reason: "control plane returned a partial or malformed node credential".to_string(),
        });
    }
    Ok(Some(chv_common::NodeAgentCredential {
        credential_id,
        secret,
        node_id: String::new(),
        audience,
        epoch,
    }))
}

/// Whether the enrollment dial must speak TLS. A trust anchor or a client
/// identity is enough: the CA-only case is a real configuration (the
/// enrollment bootstrap credential is optional, but server verification is
/// not), and dropping to plaintext there would silently skip it.
fn tls_requested(
    tls_cert_path: Option<&std::path::Path>,
    tls_key_path: Option<&std::path::Path>,
    ca_cert_path: Option<&std::path::Path>,
) -> bool {
    tls_cert_path.is_some() || tls_key_path.is_some() || ca_cert_path.is_some()
}

impl EnrollmentClient {
    pub async fn connect(endpoint: impl Into<String>) -> Result<Self, ChvError> {
        Self::connect_with_tls(endpoint, None, None, None).await
    }

    pub async fn connect_with_tls(
        endpoint: impl Into<String>,
        tls_cert_path: Option<&std::path::Path>,
        tls_key_path: Option<&std::path::Path>,
        ca_cert_path: Option<&std::path::Path>,
    ) -> Result<Self, ChvError> {
        let endpoint_str: String = endpoint.into();
        let server_name = crate::tls::control_plane_server_name(&endpoint_str)?;
        let mut endpoint = tonic::transport::Endpoint::try_from(endpoint_str).map_err(|e| {
            ChvError::InvalidArgument {
                field: "enrollment_endpoint".to_string(),
                reason: e.to_string(),
            }
        })?;

        // A configured trust anchor alone still has to *use* TLS: the CA is
        // what verifies the control-plane server certificate, and a client
        // without an identity is a valid TLS client. Only the historical
        // no-TLS single-host call (`connect`) has neither.
        if tls_requested(tls_cert_path, tls_key_path, ca_cert_path) {
            let mut tls = tonic::transport::ClientTlsConfig::new().domain_name(server_name);
            if let (Some(cert), Some(key)) = (tls_cert_path, tls_key_path) {
                let cert_pem = tokio::fs::read(cert).await.map_err(|e| ChvError::Io {
                    path: cert.to_string_lossy().to_string(),
                    source: e,
                })?;
                let key_pem = tokio::fs::read(key).await.map_err(|e| ChvError::Io {
                    path: key.to_string_lossy().to_string(),
                    source: e,
                })?;
                tls = tls.identity(tonic::transport::Identity::from_pem(cert_pem, key_pem));
            } else if tls_cert_path.is_some() || tls_key_path.is_some() {
                // A half-configured identity would silently connect without a
                // client certificate and turn into an unauthenticated dial.
                return Err(ChvError::InvalidArgument {
                    field: "enrollment_tls".to_string(),
                    reason: "tls_cert_path and tls_key_path must be set together".to_string(),
                });
            }
            if let Some(ca) = ca_cert_path {
                let ca_pem = tokio::fs::read(ca).await.map_err(|e| ChvError::Io {
                    path: ca.to_string_lossy().to_string(),
                    source: e,
                })?;
                tls = tls.ca_certificate(tonic::transport::Certificate::from_pem(ca_pem));
            }
            endpoint = endpoint.tls_config(tls).map_err(|e| {
                let mut reason = e.to_string();
                let mut source: Option<&dyn std::error::Error> = std::error::Error::source(&e);
                while let Some(s) = source {
                    reason.push_str(": ");
                    reason.push_str(&s.to_string());
                    source = s.source();
                }
                ChvError::InvalidArgument {
                    field: "tls_config".to_string(),
                    reason,
                }
            })?;
        }

        let channel = endpoint
            .connect()
            .await
            .map_err(|e| ChvError::ControlPlaneUnavailable {
                reason: e.to_string(),
            })?;
        Ok(Self {
            inner: proto::enrollment_service_client::EnrollmentServiceClient::new(channel),
        })
    }

    pub async fn enroll_node(
        &mut self,
        bootstrap_token: &str,
        inventory: proto::NodeInventory,
        versions: proto::ServiceVersions,
        migration_tls: Option<proto::MigrationIdentityRequest>,
    ) -> Result<BootstrapResponse, ChvError> {
        let req = proto::EnrollmentRequest {
            bootstrap_token: bootstrap_token.to_string(),
            inventory: Some(inventory),
            versions: Some(versions),
            migration_tls,
        };
        let resp =
            self.inner
                .enroll_node(req)
                .await
                .map_err(|e| ChvError::ControlPlaneUnavailable {
                    reason: e.to_string(),
                })?;
        let inner = resp.into_inner();
        let result = inner.result.ok_or_else(|| ChvError::Internal {
            reason: "missing result meta".to_string(),
        })?;
        if result.status != "ok" {
            return Err(ChvError::ControlPlaneUnavailable {
                reason: result.human_summary,
            });
        }
        let mut node_credential = node_credential_from_proto(
            inner.node_credential_id,
            inner.node_credential_secret,
            inner.node_credential_audience,
            inner.node_credential_epoch,
        )?;
        if let Some(credential) = node_credential.as_mut() {
            let expected_audience = chv_common::node_agent_audience(&inner.issued_node_id);
            if credential.audience != expected_audience {
                return Err(ChvError::Internal {
                    reason: format!(
                        "control plane issued a node credential for audience {:?}, expected {:?}",
                        credential.audience, expected_audience
                    ),
                });
            }
            credential.node_id = inner.issued_node_id.clone();
        }
        Ok(BootstrapResponse {
            node_id: inner.issued_node_id,
            certificate_pem: inner.certificate_pem,
            private_key_pem: inner.private_key_pem,
            ca_pem: inner.ca_pem,
            server_certificate_pem: inner.server_certificate_pem,
            server_private_key_pem: inner.server_private_key_pem,
            node_credential,
            migration_tls: inner.migration_tls,
        })
    }

    pub async fn rotate_node_certificate(
        &mut self,
        meta: proto::RequestMeta,
        node_id: &str,
        migration_tls: Option<proto::MigrationIdentityRequest>,
    ) -> Result<RotatedCertificate, ChvError> {
        let req = proto::RotateNodeCertificateRequest {
            meta: Some(meta),
            node_id: node_id.to_string(),
            migration_tls,
        };
        let resp = self.inner.rotate_node_certificate(req).await.map_err(|e| {
            ChvError::ControlPlaneUnavailable {
                reason: e.to_string(),
            }
        })?;
        let inner = resp.into_inner();
        let result = inner.result.ok_or_else(|| ChvError::Internal {
            reason: "missing result meta".to_string(),
        })?;
        if result.status != "ok" {
            return Err(ChvError::ControlPlaneUnavailable {
                reason: result.human_summary,
            });
        }
        let mut node_credential = node_credential_from_proto(
            inner.node_credential_id,
            inner.node_credential_secret,
            inner.node_credential_audience,
            inner.node_credential_epoch,
        )?;
        if let Some(credential) = node_credential.as_mut() {
            let expected_audience = chv_common::node_agent_audience(node_id);
            if credential.audience != expected_audience {
                return Err(ChvError::Internal {
                    reason: format!(
                        "control plane issued a rotated node credential for audience {:?}, expected {:?}",
                        credential.audience, expected_audience
                    ),
                });
            }
            credential.node_id = node_id.to_string();
        }
        Ok(RotatedCertificate {
            certificate_pem: inner.certificate_pem,
            private_key_pem: inner.private_key_pem,
            ca_pem: inner.ca_pem,
            server_certificate_pem: inner.server_certificate_pem,
            server_private_key_pem: inner.server_private_key_pem,
            node_credential,
            migration_tls: inner.migration_tls,
        })
    }

    pub async fn report_bootstrap_result(
        &mut self,
        meta: proto::RequestMeta,
        node_id: &str,
        bootstrap_status: &str,
        message: &str,
    ) -> Result<(), ChvError> {
        let req = proto::ReportBootstrapResultRequest {
            meta: Some(meta),
            node_id: node_id.to_string(),
            bootstrap_status: bootstrap_status.to_string(),
            message: message.to_string(),
        };
        let resp = self.inner.report_bootstrap_result(req).await.map_err(|e| {
            ChvError::ControlPlaneUnavailable {
                reason: e.to_string(),
            }
        })?;
        let inner = resp.into_inner();
        let result = inner.result.ok_or_else(|| ChvError::Internal {
            reason: "missing result meta".to_string(),
        })?;
        if result.status != "ok" {
            return Err(ChvError::ControlPlaneUnavailable {
                reason: result.human_summary,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::enrollment_service_server::{EnrollmentService, EnrollmentServiceServer};
    use std::net::SocketAddr;
    use tokio::sync::oneshot;
    use tonic::{Request, Response, Status};

    /// E01.5b regression: a CA-only enrollment dial must still configure TLS.
    /// Before this fix only a client cert+key entered the TLS branch, so a
    /// node with a trust anchor but no bootstrap identity connected in
    /// plaintext and the server certificate was never verified.
    #[test]
    fn a_configured_ca_alone_requests_tls() {
        let ca = std::path::Path::new("/etc/chv/pki/cp-server-ca.crt");
        assert!(tls_requested(None, None, Some(ca)));
        assert!(tls_requested(Some(ca), Some(ca), None));
        assert!(!tls_requested(None, None, None));
    }

    /// A half-configured identity is refused before dialling; silently
    /// proceeding would turn the enrollment into an unauthenticated call.
    #[tokio::test]
    async fn half_configured_client_identity_is_refused() {
        let error = EnrollmentClient::connect_with_tls(
            "https://127.0.0.1:1",
            Some(std::path::Path::new("/nonexistent/agent.crt")),
            None,
            None,
        )
        .await
        .err()
        .expect("a cert without a key must be refused");
        match error {
            ChvError::InvalidArgument { field, .. } => assert_eq!(field, "enrollment_tls"),
            other => panic!("expected InvalidArgument(enrollment_tls), got {other:?}"),
        }
    }

    struct MockEnrollmentService;

    #[tonic::async_trait]
    impl EnrollmentService for MockEnrollmentService {
        async fn enroll_node(
            &self,
            _request: Request<proto::EnrollmentRequest>,
        ) -> Result<Response<proto::EnrollmentResponse>, Status> {
            Ok(Response::new(proto::EnrollmentResponse {
                result: Some(proto::ResultMeta {
                    operation_id: "".to_string(),
                    status: "ok".to_string(),
                    node_observed_generation: "".to_string(),
                    error_code: "".to_string(),
                    human_summary: "enrolled".to_string(),
                    receiver_url: String::new(),
                }),
                issued_node_id: "node-123".to_string(),
                certificate_pem: b"cert-pem".to_vec(),
                private_key_pem: b"key-pem".to_vec(),
                ca_pem: b"ca-pem".to_vec(),
                server_certificate_pem: b"server-cert-pem".to_vec(),
                server_private_key_pem: b"server-key-pem".to_vec(),
                node_credential_id: "chv-cred-0123456789abcdef0123456789abcdef".to_string(),
                node_credential_secret:
                    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string(),
                node_credential_audience: "chv:agent:node-123".to_string(),
                node_credential_epoch: 1,
                migration_tls: None,
            }))
        }

        async fn rotate_node_certificate(
            &self,
            _request: Request<proto::RotateNodeCertificateRequest>,
        ) -> Result<Response<proto::RotateNodeCertificateResponse>, Status> {
            Ok(Response::new(proto::RotateNodeCertificateResponse {
                result: Some(proto::ResultMeta {
                    operation_id: "rotate-op".to_string(),
                    status: "ok".to_string(),
                    node_observed_generation: "".to_string(),
                    error_code: "".to_string(),
                    human_summary: "rotated".to_string(),
                    receiver_url: String::new(),
                }),
                certificate_pem: b"rotated-cert".to_vec(),
                private_key_pem: b"rotated-key".to_vec(),
                ca_pem: b"rotated-ca".to_vec(),
                server_certificate_pem: b"rotated-server-cert".to_vec(),
                server_private_key_pem: b"rotated-server-key".to_vec(),
                node_credential_id: "chv-cred-fedcba9876543210fedcba9876543210".to_string(),
                node_credential_secret:
                    "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210".to_string(),
                node_credential_audience: "chv:agent:node-123".to_string(),
                node_credential_epoch: 2,
                migration_tls: None,
            }))
        }

        async fn get_enrollment_trust(
            &self,
            _request: Request<proto::EnrollmentTrustRequest>,
        ) -> Result<Response<proto::EnrollmentTrustResponse>, Status> {
            Err(Status::unimplemented("not used by this test"))
        }

        async fn join_node(
            &self,
            _request: Request<proto::JoinNodeRequest>,
        ) -> Result<Response<proto::JoinNodeResponse>, Status> {
            Err(Status::unimplemented("not used by this test"))
        }

        async fn report_bootstrap_result(
            &self,
            _request: Request<proto::ReportBootstrapResultRequest>,
        ) -> Result<Response<proto::AckResponse>, Status> {
            Ok(Response::new(proto::AckResponse {
                result: Some(proto::ResultMeta {
                    operation_id: "bootstrap-op".to_string(),
                    status: "ok".to_string(),
                    node_observed_generation: "".to_string(),
                    error_code: "".to_string(),
                    human_summary: "reported".to_string(),
                    receiver_url: String::new(),
                }),
            }))
        }
    }

    #[tokio::test]
    async fn mock_enroll_success() {
        let service = MockEnrollmentService;
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let bound_addr = listener.local_addr().unwrap();

        let (tx, rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let server = tonic::transport::Server::builder()
                .add_service(EnrollmentServiceServer::new(service))
                .serve_with_incoming_shutdown(
                    tokio_stream::wrappers::TcpListenerStream::new(listener),
                    async {
                        rx.await.ok();
                    },
                );
            server.await.unwrap();
        });

        let mut client = EnrollmentClient::connect(format!("http://{}", bound_addr))
            .await
            .unwrap();

        let inventory = proto::NodeInventory {
            live_compute_update_support: false,
            node_id: "node-123".to_string(),
            hostname: "test-host".to_string(),
            architecture: "x86_64".to_string(),
            cpu_threads: 4,
            memory_bytes: 8589934592,
            storage_classes: vec![],
            network_capabilities: vec![],
            hypervisor_capabilities: vec![],
            labels: std::collections::HashMap::new(),
            vtep_ip: String::new(),
            wireguard_public_key: String::new(),
            underlay_mtu: 0,
            authority_mode: Default::default(),
            agent_transport: Default::default(),
            agent_advertise_addr: String::new(),
            agent_grpc_port: 0,
            nfs_mount: None,
            migration_advertise_addr: String::new(),
            legacy_copy_replay_v1: false,
            migration_tls: None,
            hugepage_inventory: None,
            cpu_topology_inventory: None,
            compute_reservation_support: false,
        };
        let versions = proto::ServiceVersions {
            node_id: "node-123".to_string(),
            chv_agent_version: env!("CARGO_PKG_VERSION").to_string(),
            chv_stord_version: "".to_string(),
            chv_nwd_version: "".to_string(),
            cloud_hypervisor_version: "".to_string(),
            host_bundle_version: "".to_string(),
            feature_capabilities: Vec::new(),
        };

        let resp = client
            .enroll_node("token", inventory, versions, None)
            .await
            .unwrap();
        assert_eq!(resp.node_id, "node-123");
        assert_eq!(resp.certificate_pem, b"cert-pem");
        assert_eq!(resp.private_key_pem, b"key-pem");
        assert_eq!(resp.ca_pem, b"ca-pem");
        assert_eq!(resp.server_certificate_pem, b"server-cert-pem");
        assert_eq!(resp.server_private_key_pem, b"server-key-pem");
        let credential = resp.node_credential.expect("per-node credential");
        assert_eq!(
            credential.credential_id,
            "chv-cred-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(credential.node_id, "node-123");
        assert_eq!(credential.audience, "chv:agent:node-123");
        assert_eq!(credential.epoch, 1);

        let _ = tx.send(());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    }

    #[tokio::test]
    async fn mock_rotate_certificate_success() {
        let service = MockEnrollmentService;
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let bound_addr = listener.local_addr().unwrap();

        let (tx, rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let server = tonic::transport::Server::builder()
                .add_service(EnrollmentServiceServer::new(service))
                .serve_with_incoming_shutdown(
                    tokio_stream::wrappers::TcpListenerStream::new(listener),
                    async {
                        rx.await.ok();
                    },
                );
            server.await.unwrap();
        });

        let mut client = EnrollmentClient::connect(format!("http://{}", bound_addr))
            .await
            .unwrap();
        let meta = proto::RequestMeta {
            operation_id: "rotate-op".to_string(),
            requested_by: "agent".to_string(),
            target_node_id: "node-123".to_string(),
            desired_state_version: "".to_string(),
            request_unix_ms: 0,
        };

        let resp = client
            .rotate_node_certificate(meta, "node-123", None)
            .await
            .unwrap();
        assert_eq!(resp.certificate_pem, b"rotated-cert");
        assert_eq!(resp.private_key_pem, b"rotated-key");
        assert_eq!(resp.ca_pem, b"rotated-ca");
        assert_eq!(resp.server_certificate_pem, b"rotated-server-cert");
        assert_eq!(resp.server_private_key_pem, b"rotated-server-key");
        let credential = resp.node_credential.expect("rotated per-node credential");
        assert_eq!(
            credential.credential_id,
            "chv-cred-fedcba9876543210fedcba9876543210"
        );
        assert_eq!(credential.node_id, "node-123");
        assert_eq!(credential.audience, "chv:agent:node-123");
        assert_eq!(credential.epoch, 2);

        let _ = tx.send(());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    }

    #[test]
    fn node_credential_proto_conversion_is_all_or_nothing() {
        assert!(
            node_credential_from_proto(String::new(), String::new(), String::new(), 0)
                .expect("all-empty legacy response is valid")
                .is_none()
        );

        for (id, secret, audience, epoch) in [
            ("chv-cred-x", "", "chv:agent:node-123", 1),
            ("chv-cred-x", "secret", "", 1),
            ("", "secret", "chv:agent:node-123", 1),
            ("chv-cred-x", "secret", "chv:agent:node-123", 0),
            ("   ", "secret", "chv:agent:node-123", 1),
        ] {
            let error = node_credential_from_proto(
                id.to_string(),
                secret.to_string(),
                audience.to_string(),
                epoch,
            )
            .expect_err("partial/malformed credential must be refused");
            assert!(error.to_string().contains("partial or malformed"));
        }
    }

    #[tokio::test]
    async fn mock_report_bootstrap_result_success() {
        let service = MockEnrollmentService;
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let bound_addr = listener.local_addr().unwrap();

        let (tx, rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let server = tonic::transport::Server::builder()
                .add_service(EnrollmentServiceServer::new(service))
                .serve_with_incoming_shutdown(
                    tokio_stream::wrappers::TcpListenerStream::new(listener),
                    async {
                        rx.await.ok();
                    },
                );
            server.await.unwrap();
        });

        let mut client = EnrollmentClient::connect(format!("http://{}", bound_addr))
            .await
            .unwrap();
        let meta = proto::RequestMeta {
            operation_id: "bootstrap-op".to_string(),
            requested_by: "agent".to_string(),
            target_node_id: "node-123".to_string(),
            desired_state_version: "".to_string(),
            request_unix_ms: 0,
        };

        client
            .report_bootstrap_result(meta, "node-123", "ok", "bootstrap complete")
            .await
            .unwrap();

        let _ = tx.send(());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    }
}

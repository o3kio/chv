#![allow(clippy::unwrap_used, reason = "integration test code")]

use async_trait::async_trait;
use chv_errors::ChvError;
use chv_nwd_api::chv_nwd_api::{
    network_service_client::NetworkServiceClient, AttachVmNicRequest, DeleteNetworkTopologyRequest,
    DetachVmNicRequest, DhcpScope, DnsScope, EnsureDhcpScopeRequest, EnsureDnsScopeRequest,
    EnsureNetworkTopologyRequest, ExposeServiceRequest, ExposureSpec, FabricPlan, FirewallPolicy,
    ListNamespaceStateRequest, NatPolicy, NetworkHealthRequest, NicSpec, SetFirewallPolicyRequest,
    SetNatPolicyRequest, TopologySpec, WithdrawServiceExposureRequest,
};
use chv_nwd_core::executor::{
    DeleteOutcome, FabricOwnership, NetworkExecutor, OverlayStatusInfo, TopologyApplyResult,
};
use chv_nwd_core::fabric::{AppliedFabric, ApplyReport, FabricIdentity};
use chv_nwd_core::handlers::NetworkServiceImpl;
use chv_nwd_core::policy_store::{PolicyStore, StoredPolicies};
use chv_nwd_core::topology_store::TopologyStore;
use chv_nwd_core::{NetworkServer, TopologyState, TopologyTable};
use chv_observability::Metrics;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tonic::Request as TonicRequest;
use tower::service_fn;

struct MockExecutor;

#[async_trait]
impl NetworkExecutor for MockExecutor {
    async fn ensure_topology(
        &self,
        spec: &chv_nwd_api::chv_nwd_api::TopologySpec,
    ) -> Result<TopologyApplyResult, ChvError> {
        Ok(TopologyApplyResult {
            namespace_handle: spec.namespace_name.clone(),
            bridge_handle: spec.bridge_name.clone(),
            tenant_mtu: None,
            fabric_plan_generation: None,
            binding_generation: None,
            vlan_device_owned: false,
        })
    }

    async fn delete_topology(
        &self,
        _network_id: &str,
        _state: &TopologyState,
    ) -> Result<DeleteOutcome, ChvError> {
        Ok(DeleteOutcome {
            fabric_removed: None,
        })
    }

    async fn delete_local_topology_by_derived_names(
        &self,
        _network_id: &str,
        _fallback_l2: Option<&chv_nwd_core::state::TopologyL2>,
    ) {
    }

    async fn health(&self, _network_id: &str, _state: &TopologyState) -> Result<String, ChvError> {
        Ok("healthy".to_string())
    }

    async fn attach_vm_nic(
        &self,
        network_id: &str,
        nic_id: &str,
        _vm_id: &str,
        _bridge_name: &str,
        _tenant_mtu: Option<u32>,
        _mac_address: &str,
        _ip_address: &str,
    ) -> Result<(String, String), ChvError> {
        Ok((format!("ns-{}", network_id), format!("tap-{}", nic_id)))
    }

    async fn detach_vm_nic(
        &self,
        _nic_id: &str,
        _ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn apply_fabric_overlay(
        &self,
        network_id: &str,
        _vni: u32,
        _plan: &FabricPlan,
        _bridge_name: &str,
    ) -> Result<AppliedFabric, ChvError> {
        Ok(AppliedFabric {
            report: ApplyReport::default(),
            plan_generation: 1,
            binding_generation: 1,
            tenant_mtu: 1380,
            consumer_veth: format!("chv-{}-a", network_id),
        })
    }

    async fn remove_fabric_overlay(&self, _network_id: &str) -> Result<(), ChvError> {
        Ok(())
    }

    async fn fabric_owned(&self, _network_id: &str) -> Result<FabricOwnership, ChvError> {
        Ok(FabricOwnership::NotOwned)
    }

    async fn fabric_identity(&self) -> Result<FabricIdentity, ChvError> {
        Ok(FabricIdentity {
            public_key: "K7XbF9cV2mQpT3nZ8sL4dW6yH1jR5uA0eG9iO2pS7kM=".to_string(),
            underlay_mtu: 1500,
        })
    }

    async fn fabric_overlay_status(
        &self,
        _network_id: &str,
    ) -> Result<OverlayStatusInfo, ChvError> {
        Ok(OverlayStatusInfo {
            vxlan_interface_up: true,
            fdb_entry_count: 1,
        })
    }

    async fn reassert_tenant_mtu(
        &self,
        _network_id: &str,
        _bridge_name: &str,
        _subnet_cidr: &str,
        _gateway_ip: &str,
        _tenant_mtu: Option<u32>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn set_firewall_policy(
        &self,
        _network_id: &str,
        _policy_version: &str,
        _policy_json: &[u8],
        _bridge_name: &str,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn set_nat_policy(
        &self,
        _network_id: &str,
        _policy_version: &str,
        _policy_json: &[u8],
        _bridge_name: &str,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn ensure_dhcp_scope(
        &self,
        _network_id: &str,
        _cidr: &str,
        _range_start: &str,
        _range_end: &str,
        _dns_servers: &[String],
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn ensure_dns_scope(
        &self,
        _network_id: &str,
        _forwarders: &[&str],
        _static_records: &std::collections::HashMap<String, String>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn expose_service(
        &self,
        _network_id: &str,
        _exposure_id: &str,
        _protocol: &str,
        _external_port: u32,
        _target_ip: &str,
        _target_port: u32,
        _mode: &str,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn withdraw_service_exposure(
        &self,
        _network_id: &str,
        _exposure_id: &str,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn send_gratuitous_arp(
        &self,
        _namespace: &str,
        _bridge_name: &str,
        _vm_ip: &str,
    ) -> Result<(), ChvError> {
        Ok(())
    }
}

/// Wraps `MockExecutor` and records `set_firewall_policy` / `set_nat_policy`
/// invocations so tests can assert that VM-NIC attach refreshes the CHV-owned
/// guard scope with the previously applied policy.
#[derive(Clone)]
struct RecordingExecutor {
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    /// Eligible sets passed to `recover_exposures`, kept separate from
    /// `calls` so policy/teardown assertions are unaffected by server startup.
    recover_calls: Arc<std::sync::Mutex<Vec<String>>>,
    /// Simulate an executor that cannot apply a valid-looking firewall
    /// payload (used to exercise the actionable recovery error).
    reject_firewall: bool,
}

#[async_trait]
impl NetworkExecutor for RecordingExecutor {
    async fn ensure_topology(
        &self,
        spec: &chv_nwd_api::chv_nwd_api::TopologySpec,
    ) -> Result<TopologyApplyResult, ChvError> {
        MockExecutor.ensure_topology(spec).await
    }

    async fn delete_topology(
        &self,
        network_id: &str,
        _state: &TopologyState,
    ) -> Result<DeleteOutcome, ChvError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("state_teardown:{network_id}"));
        Ok(DeleteOutcome {
            fabric_removed: None,
        })
    }

    async fn delete_local_topology_by_derived_names(
        &self,
        network_id: &str,
        fallback_l2: Option<&chv_nwd_core::state::TopologyL2>,
    ) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("derived_teardown:{network_id}"));
        if let Some(l2) = fallback_l2 {
            self.calls.lock().unwrap().push(format!(
                "derived_teardown_l2:{network_id}:owned={}:vlan={:?}:uplink={:?}",
                l2.vlan_device_owned, l2.vlan_id, l2.uplink_iface
            ));
        }
    }

    async fn health(&self, _network_id: &str, _state: &TopologyState) -> Result<String, ChvError> {
        Ok("healthy".to_string())
    }

    async fn attach_vm_nic(
        &self,
        network_id: &str,
        nic_id: &str,
        _vm_id: &str,
        _bridge_name: &str,
        _tenant_mtu: Option<u32>,
        _mac_address: &str,
        _ip_address: &str,
    ) -> Result<(String, String), ChvError> {
        Ok((format!("ns-{}", network_id), format!("tap-{}", nic_id)))
    }

    async fn detach_vm_nic(
        &self,
        _nic_id: &str,
        _ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn apply_fabric_overlay(
        &self,
        network_id: &str,
        _vni: u32,
        _plan: &FabricPlan,
        _bridge_name: &str,
    ) -> Result<AppliedFabric, ChvError> {
        Ok(AppliedFabric {
            report: ApplyReport::default(),
            plan_generation: 1,
            binding_generation: 1,
            tenant_mtu: 1380,
            consumer_veth: format!("chv-{}-a", network_id),
        })
    }

    async fn remove_fabric_overlay(&self, _network_id: &str) -> Result<(), ChvError> {
        Ok(())
    }

    async fn fabric_owned(&self, _network_id: &str) -> Result<FabricOwnership, ChvError> {
        Ok(FabricOwnership::NotOwned)
    }

    async fn fabric_identity(&self) -> Result<FabricIdentity, ChvError> {
        Ok(FabricIdentity {
            public_key: "K7XbF9cV2mQpT3nZ8sL4dW6yH1jR5uA0eG9iO2pS7kM=".to_string(),
            underlay_mtu: 1500,
        })
    }

    async fn fabric_overlay_status(
        &self,
        _network_id: &str,
    ) -> Result<OverlayStatusInfo, ChvError> {
        Ok(OverlayStatusInfo {
            vxlan_interface_up: true,
            fdb_entry_count: 1,
        })
    }

    async fn reassert_tenant_mtu(
        &self,
        _network_id: &str,
        _bridge_name: &str,
        _subnet_cidr: &str,
        _gateway_ip: &str,
        _tenant_mtu: Option<u32>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    async fn set_firewall_policy(
        &self,
        network_id: &str,
        _policy_version: &str,
        _policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("fw:{network_id}:{bridge_name}"));
        if self.reject_firewall {
            return Err(ChvError::InvalidArgument {
                field: "policy_json".to_string(),
                reason: "simulated executor rejection".to_string(),
            });
        }
        Ok(())
    }

    async fn set_nat_policy(
        &self,
        network_id: &str,
        _policy_version: &str,
        _policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("nat:{network_id}:{bridge_name}"));
        Ok(())
    }

    async fn ensure_dhcp_scope(
        &self,
        network_id: &str,
        cidr: &str,
        range_start: &str,
        range_end: &str,
        dns_servers: &[String],
    ) -> Result<(), ChvError> {
        MockExecutor
            .ensure_dhcp_scope(network_id, cidr, range_start, range_end, dns_servers)
            .await
    }

    async fn ensure_dns_scope(
        &self,
        network_id: &str,
        forwarders: &[&str],
        static_records: &std::collections::HashMap<String, String>,
    ) -> Result<(), ChvError> {
        MockExecutor
            .ensure_dns_scope(network_id, forwarders, static_records)
            .await
    }

    async fn expose_service(
        &self,
        network_id: &str,
        exposure_id: &str,
        protocol: &str,
        external_port: u32,
        target_ip: &str,
        target_port: u32,
        mode: &str,
    ) -> Result<(), ChvError> {
        MockExecutor
            .expose_service(
                network_id,
                exposure_id,
                protocol,
                external_port,
                target_ip,
                target_port,
                mode,
            )
            .await
    }

    async fn withdraw_service_exposure(
        &self,
        network_id: &str,
        exposure_id: &str,
    ) -> Result<(), ChvError> {
        MockExecutor
            .withdraw_service_exposure(network_id, exposure_id)
            .await
    }

    async fn recover_exposures(
        &self,
        recoverable: &std::collections::HashSet<String>,
    ) -> Result<(), ChvError> {
        let mut networks: Vec<String> = recoverable.iter().cloned().collect();
        networks.sort();
        self.recover_calls
            .lock()
            .unwrap()
            .push(format!("recover_exposures:{}", networks.join(",")));
        Ok(())
    }

    async fn send_gratuitous_arp(
        &self,
        namespace: &str,
        bridge_name: &str,
        vm_ip: &str,
    ) -> Result<(), ChvError> {
        MockExecutor
            .send_gratuitous_arp(namespace, bridge_name, vm_ip)
            .await
    }
}

fn recovered_topology_state(network_id: &str, fabric_backed: bool) -> TopologyState {
    TopologyState {
        network_id: network_id.to_string(),
        tenant_id: "t1".to_string(),
        bridge_name: chv_common::bridge_name_for_network(network_id),
        namespace_name: format!("ns-{network_id}"),
        subnet_cidr: "10.0.9.0/24".to_string(),
        gateway_ip: "10.0.9.1".to_string(),
        runtime_status: "ensured".to_string(),
        vni: fabric_backed.then_some(100),
        tenant_mtu: fabric_backed.then_some(1380),
        fabric_plan_generation: fabric_backed.then_some(1),
        binding_generation: fabric_backed.then_some(1),
        l2: chv_nwd_core::TopologyL2::default(),
    }
}

/// The handler, not the executor, owns eligibility: only recovered
/// bridge-only topologies may receive journaled DNAT. A fabric-backed
/// topology is present in the table but its overlay is not recovered here,
/// so it must be excluded from the set handed to `recover_exposures`.
#[tokio::test]
async fn handler_recover_exposures_excludes_fabric_backed_topology() {
    let recover_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let table = Arc::new(TopologyTable::new());
    table.upsert(recovered_topology_state("net-bridge", false));
    table.upsert(recovered_topology_state("net-fabric", true));

    let service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            recover_calls: recover_calls.clone(),
        }),
        table,
        Arc::new(Metrics::new()),
    );
    service.recover_exposures().await.unwrap();

    let recovery_calls = recover_calls.lock().unwrap();
    assert_eq!(
        recovery_calls.len(),
        1,
        "only the recovered bridge-only topology may be eligible: {recovery_calls:?}"
    );
    assert_eq!(recovery_calls[0], "recover_exposures:net-bridge");
}

/// E03 low (round 2): a direct/legacy caller must not be able to start a CHV
/// dnsmasq or DNS scope for a network resolved to external/none DHCP, even
/// though the agent normally gates it. Defence in depth on the handler.
#[tokio::test]
async fn dhcp_and_dns_scope_refuse_when_topology_dhcp_mode_is_not_chv() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService as _;

    let table = Arc::new(TopologyTable::new());
    let mut external = recovered_topology_state("net-external", false);
    external.l2.dhcp_mode = "external".to_string();
    table.upsert(external);
    let mut chv = recovered_topology_state("net-chv", false);
    chv.l2.dhcp_mode = "chv".to_string();
    table.upsert(chv);

    let service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        table,
        Arc::new(Metrics::new()),
    );

    let dhcp = |network_id: &str| EnsureDhcpScopeRequest {
        meta: None,
        scope: Some(DhcpScope {
            network_id: network_id.to_string(),
            cidr: "10.0.9.0/24".to_string(),
            range_start: "10.0.9.50".to_string(),
            range_end: "10.0.9.100".to_string(),
            dns_servers: vec!["10.0.9.1".to_string()],
            mtu: 0,
        }),
    };
    let dns = |network_id: &str| EnsureDnsScopeRequest {
        meta: None,
        scope: Some(DnsScope {
            network_id: network_id.to_string(),
            forwarders: vec!["8.8.8.8".to_string()],
            static_records: Default::default(),
        }),
    };

    let refused = service
        .ensure_dhcp_scope(TonicRequest::new(dhcp("net-external")))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(refused.status, "OK");
    assert!(refused.human_summary.contains("dhcp_mode"), "{refused:?}");

    let refused = service
        .ensure_dns_scope(TonicRequest::new(dns("net-external")))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(refused.status, "OK");
    assert!(refused.human_summary.contains("dhcp_mode"), "{refused:?}");

    // A CHV-mode topology still passes the guard and reaches the executor.
    let allowed = service
        .ensure_dhcp_scope(TonicRequest::new(dhcp("net-chv")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(allowed.status, "OK", "{allowed:?}");
    let allowed_dns = service
        .ensure_dns_scope(TonicRequest::new(dns("net-chv")))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(allowed_dns.status, "OK", "{allowed_dns:?}");

    // An absent topology is refused rather than silently accepted: there is
    // no applied network that could own a scope.
    let unknown = service
        .ensure_dhcp_scope(TonicRequest::new(dhcp("net-unknown")))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(unknown.status, "OK");
    assert_eq!(unknown.error_code, "NOT_FOUND", "{unknown:?}");
    assert!(unknown.human_summary.contains("not found"), "{unknown:?}");

    let unknown_dns = service
        .ensure_dns_scope(TonicRequest::new(dns("net-unknown")))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(unknown_dns.status, "OK");
    assert_eq!(unknown_dns.error_code, "NOT_FOUND", "{unknown_dns:?}");
    assert!(
        unknown_dns.human_summary.contains("not found"),
        "{unknown_dns:?}"
    );
}

async fn make_channel(socket: PathBuf) -> tonic::transport::Channel {
    Endpoint::try_from("http://[::]:50051")
        .unwrap()
        .connect_with_connector(service_fn(move |_: Uri| {
            let s = socket.clone();
            async move {
                let stream = UnixStream::connect(s).await?;
                Ok::<_, std::io::Error>(hyper_util::rt::tokio::TokioIo::new(stream))
            }
        }))
        .await
        .unwrap()
}

async fn make_client(socket: PathBuf) -> NetworkServiceClient<tonic::transport::Channel> {
    NetworkServiceClient::new(make_channel(socket).await)
}

/// **gRPC health endpoint answers after the tonic 0.14 stack bump**
/// (#235): the server composes `health + NetworkService` through
/// tonic 0.14's axum-backed `Router` (`Server::add_service`), and the
/// health reporter's methods changed to `&self` in tonic-health 0.14 —
/// startup alone does not prove that the composed health service still
/// *answers*. This pins both the overall (`""`) status and the
/// service-specific status the server sets
/// (`chv.node.nwd.v1.NetworkService`) as `SERVING` over the same UDS
/// endpoint the daemon tests already exercise.
#[tokio::test]
async fn grpc_health_endpoint_reports_serving() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let server = NetworkServer::new(MockExecutor, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let channel = make_channel(socket).await;
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel);

    use tonic_health::pb::{
        health_check_response::ServingStatus, HealthCheckRequest, HealthCheckResponse,
    };

    // Overall health (the empty service name).
    let resp: HealthCheckResponse = health
        .check(HealthCheckRequest {
            service: String::new(),
        })
        .await
        .expect("overall health Check must answer")
        .into_inner();
    assert_eq!(
        resp.status,
        ServingStatus::Serving as i32,
        "overall health must be SERVING"
    );

    // The service-specific status the server sets via
    // `set_serving::<NetworkServiceServer<..>>()`.
    let resp: HealthCheckResponse = health
        .check(HealthCheckRequest {
            service: "chv.node.nwd.v1.NetworkService".to_string(),
        })
        .await
        .expect("service-specific health Check must answer")
        .into_inner();
    assert_eq!(
        resp.status,
        ServingStatus::Serving as i32,
        "chv.node.nwd.v1.NetworkService health must be SERVING"
    );
}

/// **nwd records gRPC RED metrics (#657 review M3)**: the server builder must
/// compose `GrpcMetricsLayer` like stord/agent/control plane. A health RPC is
/// the cheapest call that proves the layer is installed and records the
/// terminal status from the response headers.
#[tokio::test]
async fn grpc_metrics_layer_records_health_check() {
    chv_observability::install_prometheus_recorder().expect("install prometheus recorder");

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let server = NetworkServer::new(MockExecutor, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let channel = make_channel(socket).await;
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel);
    health
        .check(tonic_health::pb::HealthCheckRequest {
            service: String::new(),
        })
        .await
        .expect("health Check must answer");

    let text = chv_observability::prometheus_handle()
        .expect("prometheus recorder installed")
        .render();
    assert!(
        text.lines().any(|line| {
            line.starts_with("chv_grpc_server_requests_total{")
                && line.contains("service=\"grpc.health.v1.Health\"")
                && line.contains("method=\"Check\"")
                && line.contains("grpc_status=\"0\"")
        }),
        "nwd must install GrpcMetricsLayer; exposition was:\n{text}"
    );
}

#[tokio::test]
async fn ensure_and_delete_topology_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let server = NetworkServer::new(MockExecutor, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    let req = EnsureNetworkTopologyRequest {
        meta: None,
        topology: Some(TopologySpec {
            network_id: "net-1".to_string(),
            tenant_id: "t1".to_string(),
            bridge_name: "br-net1".to_string(),
            namespace_name: "ns-net1".to_string(),
            subnet_cidr: "10.0.1.0/24".to_string(),
            gateway_ip: "10.0.1.1".to_string(),
            options: Default::default(),
            vni: 0,
            vtep_endpoints: vec![],
            overlay_type: 0,
            fabric: None,
            ..Default::default()
        }),
    };

    // First ensure
    let resp1 = client
        .ensure_network_topology(req.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp1.status, "OK");

    // Idempotent ensure
    let resp2 = client
        .ensure_network_topology(req.clone())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(resp2.status, "OK");

    // Health
    let health = client
        .get_network_health(NetworkHealthRequest {
            network_id: "net-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health.network_id, "net-1");
    assert_eq!(health.health_status, "healthy");

    // List
    let list = client
        .list_namespace_state(ListNamespaceStateRequest {})
        .await
        .unwrap()
        .into_inner();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].network_id, "net-1");

    // Delete
    let del1 = client
        .delete_network_topology(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(del1.status, "OK");

    // Idempotent delete
    let del2 = client
        .delete_network_topology(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(del2.status, "OK");

    // Health after delete
    let health2 = client
        .get_network_health(NetworkHealthRequest {
            network_id: "net-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(health2.health_status, "unknown");
}

#[tokio::test]
async fn all_network_handlers_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let server = NetworkServer::new(MockExecutor, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    // Ensure topology first
    let ensure = client
        .ensure_network_topology(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(TopologySpec {
                network_id: "net-1".to_string(),
                tenant_id: "t1".to_string(),
                bridge_name: "br-net1".to_string(),
                namespace_name: "ns-net1".to_string(),
                subnet_cidr: "10.0.1.0/24".to_string(),
                gateway_ip: "10.0.1.1".to_string(),
                options: Default::default(),
                vni: 0,
                vtep_endpoints: vec![],
                overlay_type: 0,
                fabric: None,
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensure.status, "OK");

    // attach_vm_nic
    let attach = client
        .attach_vm_nic(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-1".to_string(),
                vm_id: "vm-1".to_string(),
                network_id: "net-1".to_string(),
                mac_address: "02:00:00:00:00:01".to_string(),
                tap_name: "tap-nic-1".to_string(),
                ip_address: "10.0.1.10".to_string(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attach.result.as_ref().unwrap().status, "OK");
    assert_eq!(attach.namespace_handle, "ns-net-1");
    assert_eq!(attach.tap_handle, "tap-nic-1");

    // detach_vm_nic
    let detach = client
        .detach_vm_nic(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-1".to_string(),
            nic_id: "nic-1".to_string(),
            network_id: "net-1".to_string(),
            vm_mac: "02:00:00:00:00:01".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(detach.status, "OK");

    // set_firewall_policy
    let fw = client
        .set_firewall_policy(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-1".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(fw.status, "OK");

    // set_nat_policy
    let nat = client
        .set_nat_policy(chv_nwd_api::chv_nwd_api::SetNatPolicyRequest {
            meta: None,
            network_id: "net-1".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(nat.status, "OK");

    // ensure_dhcp_scope
    let dhcp = client
        .ensure_dhcp_scope(EnsureDhcpScopeRequest {
            meta: None,
            scope: Some(DhcpScope {
                network_id: "net-1".to_string(),
                cidr: "10.0.1.0/24".to_string(),
                range_start: "10.0.1.50".to_string(),
                range_end: "10.0.1.100".to_string(),
                dns_servers: vec!["10.0.1.1".to_string()],
                mtu: 0,
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(dhcp.status, "OK");

    // ensure_dns_scope
    let dns = client
        .ensure_dns_scope(EnsureDnsScopeRequest {
            meta: None,
            scope: Some(DnsScope {
                network_id: "net-1".to_string(),
                forwarders: vec!["8.8.8.8".to_string()],
                static_records: Default::default(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(dns.status, "OK");

    // expose_service
    let expose = client
        .expose_service(ExposeServiceRequest {
            meta: None,
            exposure: Some(ExposureSpec {
                network_id: "net-1".to_string(),
                exposure_id: "exp-1".to_string(),
                protocol: "tcp".to_string(),
                external_port: 8080,
                target_ip: "10.0.1.10".to_string(),
                target_port: 80,
                mode: "dnat".to_string(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(expose.status, "OK");

    // withdraw_service_exposure
    let withdraw = client
        .withdraw_service_exposure(WithdrawServiceExposureRequest {
            meta: None,
            exposure_id: "exp-1".to_string(),
            network_id: "net-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(withdraw.status, "OK");

    // Cleanup
    let del = client
        .delete_network_topology(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-1".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(del.status, "OK");
}

#[tokio::test]
async fn attach_vm_nic_missing_topology_returns_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let server = NetworkServer::new(MockExecutor, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    let result = client
        .attach_vm_nic(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-1".to_string(),
                vm_id: "vm-1".to_string(),
                network_id: "net-not-ensured".to_string(),
                mac_address: "02:00:00:00:00:01".to_string(),
                tap_name: "tap-nic-1".to_string(),
                ip_address: "10.0.1.10".to_string(),
            }),
        })
        .await
        .unwrap()
        .into_inner();

    assert_eq!(result.result.as_ref().unwrap().status, "error");
    assert_eq!(result.result.as_ref().unwrap().error_code, "NOT_FOUND");
}

#[tokio::test]
async fn firewall_nat_and_exposure_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");

    let server = NetworkServer::new(MockExecutor, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    // Ensure topology first
    let _ = client
        .ensure_network_topology(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(TopologySpec {
                network_id: "net-fw".to_string(),
                tenant_id: "t1".to_string(),
                bridge_name: "br-fw".to_string(),
                namespace_name: "ns-fw".to_string(),
                subnet_cidr: "10.0.99.0/24".to_string(),
                gateway_ip: "10.0.99.1".to_string(),
                options: Default::default(),
                vni: 0,
                vtep_endpoints: vec![],
                overlay_type: 0,
                fabric: None,
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();

    let fw = client
        .set_firewall_policy(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-fw".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(fw.status, "OK");

    let nat = client
        .set_nat_policy(chv_nwd_api::chv_nwd_api::SetNatPolicyRequest {
            meta: None,
            network_id: "net-fw".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(nat.status, "OK");

    let exp = client
        .expose_service(ExposeServiceRequest {
            meta: None,
            exposure: Some(chv_nwd_api::chv_nwd_api::ExposureSpec {
                network_id: "net-fw".to_string(),
                exposure_id: "exp1".to_string(),
                protocol: "tcp".to_string(),
                external_port: 8080,
                target_ip: "10.0.99.10".to_string(),
                target_port: 80,
                mode: "dnat".to_string(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(exp.status, "OK");

    let wd = client
        .withdraw_service_exposure(WithdrawServiceExposureRequest {
            meta: None,
            exposure_id: "exp1".to_string(),
            network_id: "net-fw".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(wd.status, "OK");
}

#[tokio::test]
async fn attach_refreshes_policy_guard_scope() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rec = RecordingExecutor {
        calls: calls.clone(),
        reject_firewall: false,
        recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let server = NetworkServer::new(rec, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    // Ensure topology with the authoritative bridge "br-rec".
    let ensure = client
        .ensure_network_topology(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(TopologySpec {
                network_id: "net-rec".to_string(),
                tenant_id: "t1".to_string(),
                bridge_name: "br-rec".to_string(),
                namespace_name: "ns-rec".to_string(),
                subnet_cidr: "10.0.7.0/24".to_string(),
                gateway_ip: "10.0.7.1".to_string(),
                options: Default::default(),
                vni: 0,
                vtep_endpoints: vec![],
                overlay_type: 0,
                fabric: None,
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensure.status, "OK");

    // Apply firewall+nat once -> both are recorded (stored) exactly once.
    let fw = client
        .set_firewall_policy(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-rec".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(fw.status, "OK");

    let nat = client
        .set_nat_policy(chv_nwd_api::chv_nwd_api::SetNatPolicyRequest {
            meta: None,
            network_id: "net-rec".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(nat.status, "OK");
    assert_eq!(calls.lock().unwrap().len(), 2);

    // Attach a NIC -> the apply-time guard set can no longer see the new
    // interface, so the handler must re-assert (refresh) the stored policy
    // against the authoritative topology bridge. This proves a NIC attached
    // after policy application is still inside the CHV default-deny boundary.
    let attach = client
        .attach_vm_nic(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-rec".to_string(),
                vm_id: "vm-rec".to_string(),
                network_id: "net-rec".to_string(),
                mac_address: "02:00:00:00:00:0a".to_string(),
                tap_name: "tap-rec".to_string(),
                ip_address: "10.0.7.10".to_string(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attach.result.as_ref().unwrap().status, "OK");

    let recorded = calls.lock().unwrap();
    assert_eq!(
        recorded.len(),
        4,
        "attach must refresh both firewall and nat guard scopes"
    );
    assert_eq!(recorded[2], "fw:net-rec:br-rec");
    assert_eq!(recorded[3], "nat:net-rec:br-rec");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_fw_nat_applies_persist_both_halves() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rec = RecordingExecutor {
        calls: calls.clone(),
        reject_firewall: false,
        recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let server = NetworkServer::new(rec, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    let ensure = client
        .ensure_network_topology(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(TopologySpec {
                network_id: "net-race".to_string(),
                tenant_id: "t-race".to_string(),
                bridge_name: "br-race".to_string(),
                namespace_name: "ns-race".to_string(),
                subnet_cidr: "10.0.8.0/24".to_string(),
                gateway_ip: "10.0.8.1".to_string(),
                options: Default::default(),
                vni: 0,
                vtep_endpoints: vec![],
                overlay_type: 0,
                fabric: None,
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensure.status, "OK");

    // Fire the firewall + NAT RPCs CONCURRENTLY on a multi-thread runtime so
    // the two handler tasks can genuinely run in parallel and both records must
    // survive: after the join, BOTH halves must still be present and re-asserted
    // on attach. Round-4 made this atomic by mutating the policy_state entry in
    // place under the DashMap shard lock (the pre-fix read-clone-modify-insert
    // could lose one half of the fw+nat pair under overlap, leaving a
    // later-attached NIC outside the default-deny boundary).
    //
    // NOTE: this is an invariant-under-concurrency test, not a deterministic
    // race reproducer. The policy_state critical section has no await points,
    // so on the default single-thread `#[tokio::test]` runtime the handlers can
    // never interleave (the test would pass even against the buggy code); even
    // here the pre-fix lost-update only manifests if the OS schedules the two
    // non-yielding sections to interleave, which is probabilistic per run.
    let mut fw_client = client.clone();
    let fw_fut = async move {
        fw_client
            .set_firewall_policy(SetFirewallPolicyRequest {
                meta: None,
                network_id: "net-race".to_string(),
                policy: Some(FirewallPolicy {
                    policy_version: "race-v1".to_string(),
                    policy_json: b"[]".to_vec(),
                }),
            })
            .await
            .unwrap()
            .into_inner()
    };
    let mut nat_client = client.clone();
    let nat_fut = async move {
        nat_client
            .set_nat_policy(SetNatPolicyRequest {
                meta: None,
                network_id: "net-race".to_string(),
                policy: Some(NatPolicy {
                    policy_version: "race-v1".to_string(),
                    policy_json: b"[]".to_vec(),
                }),
            })
            .await
            .unwrap()
            .into_inner()
    };
    let (fw, nat) = tokio::join!(fw_fut, nat_fut);
    assert_eq!(fw.status, "OK");
    assert_eq!(nat.status, "OK");

    // Attach a NIC -> refresh must re-assert BOTH halves for the network.
    let attach = client
        .attach_vm_nic(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-race".to_string(),
                vm_id: "vm-race".to_string(),
                network_id: "net-race".to_string(),
                mac_address: "02:00:00:00:00:0b".to_string(),
                tap_name: "tap-race".to_string(),
                ip_address: "10.0.8.10".to_string(),
            }),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attach.result.as_ref().unwrap().status, "OK");

    let recorded = calls.lock().unwrap();
    let fw_calls = recorded
        .iter()
        .filter(|c| c.starts_with("fw:net-race:"))
        .count();
    let nat_calls = recorded
        .iter()
        .filter(|c| c.starts_with("nat:net-race:"))
        .count();
    assert_eq!(
        fw_calls, 2,
        "firewall: 1 concurrent apply + 1 attach re-scope (a lost record would leave only 1)"
    );
    assert_eq!(
        nat_calls, 2,
        "nat: 1 concurrent apply + 1 attach re-scope (a lost record would leave only 1)"
    );
}

#[tokio::test]
async fn delete_without_state_row_runs_derived_names_local_teardown() {
    // #356 N5: a delete arriving with no in-memory TopologyTable row (an
    // nwd restart wiped it) used to silently SKIP the local half of the
    // teardown — bridge / namespace / dnsmasq / nft residue survived
    // forever (the M4.4 qualification's restart-residue finding). The
    // derived-names fallback must run exactly in that case, and ONLY in
    // that case: a delete with a state row uses the authoritative
    // state-row path.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rec = RecordingExecutor {
        calls: calls.clone(),
        reject_firewall: false,
        recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let server = NetworkServer::new(rec, Metrics::new());
    let socket_clone = socket.clone();
    tokio::spawn(async move {
        server.serve(&socket_clone).await.ok();
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let mut client = make_client(socket).await;

    // Delete a network that was never ensured on this nwd instance: no
    // state row, so the derived-names fallback runs (a no-op against
    // non-existent host objects, but the executor is invoked).
    let del = client
        .delete_network_topology(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-gone".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(del.status, "OK");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "derived_teardown:net-gone"),
        "a delete with no state row must run the derived-names local teardown"
    );

    // Ensure a topology so its delete takes the state-row path instead.
    client
        .ensure_network_topology(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(TopologySpec {
                network_id: "net-live".to_string(),
                tenant_id: "t1".to_string(),
                bridge_name: "br-netlive".to_string(),
                namespace_name: "ns-netlive".to_string(),
                subnet_cidr: "10.0.9.0/24".to_string(),
                gateway_ip: "10.0.9.1".to_string(),
                options: Default::default(),
                vni: 0,
                vtep_endpoints: vec![],
                overlay_type: 0,
                fabric: None,
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .into_inner();
    let del = client
        .delete_network_topology(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-live".to_string(),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(del.status, "OK");
    let recorded = calls.lock().unwrap();
    assert!(
        recorded.iter().any(|c| c == "state_teardown:net-live"),
        "a delete with a state row must use the state-row teardown path"
    );
    assert!(
        !recorded.iter().any(|c| c == "derived_teardown:net-live"),
        "the state-row path must not double-run the derived-names fallback"
    );
}

// ---------------------------------------------------------------------------
// rc.8 blocker B9: durable topology journal / restart recovery
// ---------------------------------------------------------------------------

/// An access-mode journal entry carries the L2 identity and the ownership bit
/// even when the in-memory state row is gone. A journal-backed delete must
/// pass that fallback to the local teardown so the VLAN subinterface CHV
/// created is not leaked (E03 review M5).
#[tokio::test]
async fn journaled_access_topology_delete_passes_owned_l2_to_the_fallback() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let mut spec = bridge_only_spec("net-gone-l2");
    spec.vlan_id = Some(100);
    spec.uplink_iface = "eno1".to_string();
    spec.vlan_device_owned = true;
    spec.mtu = 9000;
    spec.dhcp_mode = "external".to_string();
    store.persist(&spec).await.unwrap();

    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(store.clone()));

    let deleted = service
        .delete_network_topology(TonicRequest::new(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-gone-l2".to_string(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(deleted.status, "OK");
    assert!(
        calls.lock().unwrap().iter().any(|call| {
            call.starts_with("derived_teardown_l2:net-gone-l2:owned=true:vlan=Some(100)")
        }),
        "the journaled ownership must reach the derived-names teardown: {:?}",
        calls.lock().unwrap()
    );
    assert!(
        !store.path_for("net-gone-l2").exists(),
        "a successful delete must still remove the journal entry"
    );
}

/// E03 review H4: when the gate is off and a journaled policy cannot be
/// re-applied (for example the host namespace/policy surface is gone), the
/// daemon must still not abort into a respawn loop. It warns, preserves the
/// topology record, and keeps serving.
#[tokio::test]
async fn gate_off_replay_does_not_abort_on_policy_recovery_failure() {
    let dir = tempfile::tempdir().unwrap();
    let topologies = TopologyStore::new(dir.path().join("topologies"));
    let policies = PolicyStore::new(dir.path().join("policies"));
    let mut spec = bridge_only_spec("net-gate-off-poison");
    spec.vlan_id = Some(100);
    spec.uplink_iface = "eno1".to_string();
    spec.vlan_device_owned = true;
    spec.mtu = 9000;
    spec.dhcp_mode = "external".to_string();
    topologies.persist(&spec).await.unwrap();
    policies
        .persist(
            "net-gate-off-poison",
            &StoredPolicies {
                firewall: Some(b"[]".to_vec()),
                firewall_version: Some("v1".to_string()),
                nat: None,
                nat_version: None,
            },
        )
        .await
        .unwrap();

    let table = Arc::new(TopologyTable::new());
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: true,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        table.clone(),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(topologies));
    service.set_policy_store(Arc::new(policies));
    service.set_network_features(chv_config::NetworkFeatures::default());

    service
        .recover_topologies()
        .await
        .expect("gate-off replay must not abort on a policy recovery failure");
    assert!(
        table.get("net-gate-off-poison").is_some(),
        "the preserved topology row must still be present"
    );
}

/// E03 review H4: disabling `network.vlan` must not turn a restart into a
/// crash/respawn loop. A journaled access-mode topology is preserved from the
/// journal (no re-apply), warned about, and the daemon keeps serving.
#[tokio::test]
async fn gate_off_replay_preserves_an_access_topology_without_reapplying() {
    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let mut spec = bridge_only_spec("net-gate-off");
    spec.vlan_id = Some(100);
    spec.uplink_iface = "eno1".to_string();
    spec.vlan_device_owned = true;
    spec.mtu = 9000;
    spec.dhcp_mode = "external".to_string();
    store.persist(&spec).await.unwrap();

    let table = Arc::new(TopologyTable::new());
    let mut service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        table.clone(),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(store.clone()));
    service.set_network_features(chv_config::NetworkFeatures::default());

    service
        .recover_topologies()
        .await
        .expect("gate-off replay must warn/preserve, never abort startup");

    let recovered = table
        .get("net-gate-off")
        .expect("the existing journaled topology must be preserved");
    assert_eq!(recovered.l2.vlan_id, Some(100));
    assert_eq!(recovered.l2.uplink_iface.as_deref(), Some("eno1"));
    assert!(
        recovered.l2.vlan_device_owned,
        "the state must be rebuilt from the journal, not from an ensure that \
         does not know the ownership bit"
    );
}

fn bridge_only_spec(network_id: &str) -> TopologySpec {
    TopologySpec {
        network_id: network_id.to_string(),
        tenant_id: "t1".to_string(),
        bridge_name: chv_common::bridge_name_for_network(network_id),
        namespace_name: format!("ns-{network_id}"),
        subnet_cidr: "10.0.7.0/24".to_string(),
        gateway_ip: "10.0.7.1".to_string(),
        options: Default::default(),
        vni: 0,
        vtep_endpoints: vec![],
        overlay_type: 0,
        fabric: None,
        ..Default::default()
    }
}

/// The rc.7 field failure in one test: a topology is applied, nwd restarts
/// (the in-memory table is empty), and the next policy update used to fail
/// `not found: topology <id>`. The journal must rebuild the table and the
/// update must apply.
#[tokio::test]
async fn topology_journal_recovers_after_restart_and_reopens_policy_updates() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let spec = bridge_only_spec("net-restart");

    // First process lifetime: ensure the topology through the real handler.
    let mut first = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    first.set_topology_store(Arc::new(store.clone()));
    let ensured = first
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(spec.clone()),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    assert!(
        store.path_for("net-restart").exists(),
        "a successful ensure must journal the topology spec"
    );

    // Restart: a fresh in-memory table (exactly what a new nwd process has)
    // and the same durable journal.
    let table = Arc::new(TopologyTable::new());
    let mut second = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        table.clone(),
        Arc::new(Metrics::new()),
    );
    second.set_topology_store(Arc::new(store.clone()));
    second
        .recover_topologies()
        .await
        .expect("the journal must replay cleanly");
    assert!(
        table.get("net-restart").is_some(),
        "recovery must rebuild the in-memory topology table"
    );

    // The exact failing RPC from the field drill.
    let fw = second
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-restart".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        fw.status, "OK",
        "a policy update after a restart must find the recovered topology: {}",
        fw.human_summary
    );
}

/// §6.4 requires policy AND bridge to re-materialize after an nwd restart or
/// network disruption. The topology journal alone restores ownership; the
/// policy journal must restore the guard set, or a NIC attached after the
/// restart would sit outside CHV default-deny (the base hooks are
/// `policy accept`; only the guard dispatches into the policy chains).
#[tokio::test]
async fn policy_recovers_and_rescopes_the_guard_after_a_restart() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let topologies = TopologyStore::new(dir.path().join("topologies"));
    let policies = PolicyStore::new(dir.path().join("policies"));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));

    // First process lifetime: ensure the topology and apply a policy.
    let mut first = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    first.set_topology_store(Arc::new(topologies.clone()));
    first.set_policy_store(Arc::new(policies.clone()));
    first
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-policy")),
        }))
        .await
        .unwrap();
    let applied = first
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-policy".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "policy-9".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(applied.status, "OK");
    assert!(
        policies.path_for("net-policy").exists(),
        "a firewall policy must be journaled for restart recovery"
    );

    // Restart: fresh in-memory state, same durable journals.
    calls.lock().unwrap().clear();
    let table = Arc::new(TopologyTable::new());
    let mut second = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        table.clone(),
        Arc::new(Metrics::new()),
    );
    second.set_topology_store(Arc::new(topologies));
    second.set_policy_store(Arc::new(policies));
    second
        .recover_topologies()
        .await
        .expect("the journals must replay cleanly");
    assert!(table.get("net-policy").is_some());
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "fw:net-policy:br-net-policy"),
        "recovery must re-apply the journaled firewall policy: {:?}",
        calls.lock().unwrap()
    );

    // A NIC attach after the restart must re-scope the guard from the
    // recovered policy, not silently skip because policy_state was lost.
    calls.lock().unwrap().clear();
    let attached = second
        .attach_vm_nic(TonicRequest::new(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                network_id: "net-policy".to_string(),
                nic_id: "nic-1".to_string(),
                vm_id: "vm-1".to_string(),
                mac_address: "52:54:00:00:00:01".to_string(),
                tap_name: "tap-nic-1".to_string(),
                ip_address: "10.0.7.10".to_string(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attached.result.unwrap().status, "OK");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call == "fw:net-policy:br-net-policy"),
        "attach after recovery must re-apply the recovered policy guard: {:?}",
        calls.lock().unwrap()
    );
}

/// The RPC boundary must reject a payload the engine can never apply BEFORE
/// journaling it as desired state. The journal is replayed fail-closed at
/// startup, so a persisted unapplicable entry would turn the next documented
/// restart into a permanent crash loop.
#[tokio::test]
async fn invalid_policy_is_rejected_without_being_journaled() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let topologies = TopologyStore::new(dir.path().join("topologies"));
    let policies = PolicyStore::new(dir.path().join("policies"));

    let mut service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(topologies.clone()));
    service.set_policy_store(Arc::new(policies.clone()));
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-bad")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    // Malformed firewall JSON: the handler rejects it and nothing is journaled.
    let fw = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-bad".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"{".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(
        fw.status, "OK",
        "an unapplicable firewall payload must fail"
    );
    assert!(
        !policies.path_for("net-bad").exists(),
        "an unapplicable firewall payload must not be journaled"
    );

    // Invalid CIDR in the NAT payload: BFF stores nat_rules verbatim, so the
    // nwd handler is the only validation on that path.
    let nat = service
        .set_nat_policy(TonicRequest::new(SetNatPolicyRequest {
            meta: None,
            network_id: "net-bad".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v1".to_string(),
                policy_json: br#"[{"source_cidr":"10.0.0.1"}]"#.to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(nat.status, "OK", "an unapplicable NAT payload must fail");
    assert!(
        !policies.path_for("net-bad").exists(),
        "an unapplicable NAT payload must not be journaled"
    );

    // A valid empty policy still applies and is journaled.
    let ok = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-bad".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ok.status, "OK");
    assert!(
        policies.path_for("net-bad").exists(),
        "a valid policy must still be journaled for restart recovery"
    );
}

/// A rejected policy must leave a fail-closed marker in memory (never in the
/// journal) so the attach-time guard refresh refuses the NIC, and a later valid
/// save must clear it. The attach seam drops nwd's semantic error; without the
/// marker, a stored rc.7 ruleset that cannot be rendered would leave the tap
/// outside the policy chains (fail-open).
#[tokio::test]
async fn rejected_policy_blocks_attach_until_a_valid_save_clears_it() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-reject")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    // IPv6 can never be rendered by the IPv4 engine, so this payload is
    // rejected before journaling. It must still set the in-memory marker.
    let fw = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-reject".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json:
                    br#"[{"direction":"inbound","protocol":"tcp","action":"accept","source_cidr":"fd00::/8"}]"#
                        .to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(fw.status, "OK");

    let attach_request = || {
        TonicRequest::new(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-reject".to_string(),
                vm_id: "vm-reject".to_string(),
                network_id: "net-reject".to_string(),
                mac_address: "02:00:00:00:00:0b".to_string(),
                tap_name: "tap-reject".to_string(),
                ip_address: "10.0.9.10".to_string(),
            }),
        })
    };
    let attach = service
        .attach_vm_nic(attach_request())
        .await
        .unwrap()
        .into_inner();
    assert_ne!(
        attach.result.as_ref().unwrap().status,
        "OK",
        "a rejected policy must refuse the attach, not proceed unguarded"
    );

    // A valid save clears the marker; the attach must now succeed and re-scope
    // the guard set to the new policy.
    let valid = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-reject".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v2".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(valid.status, "OK");

    calls.lock().unwrap().clear();
    let attach = service
        .attach_vm_nic(attach_request())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        attach.result.as_ref().unwrap().status,
        "OK",
        "a valid save must clear the marker and allow the attach"
    );
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("fw:net-reject:")),
        "the attach must re-scope the guard set with the new policy"
    );
}

/// A rejected NAT half must also refuse the attach; NAT is not the isolation
/// boundary, but silently skipping its re-scope would hide the rejection.
#[tokio::test]
async fn rejected_nat_policy_blocks_attach_until_a_valid_save_clears_it() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-nat-reject")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    let nat = service
        .set_nat_policy(TonicRequest::new(SetNatPolicyRequest {
            meta: None,
            network_id: "net-nat-reject".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v1".to_string(),
                policy_json: br#"[{"source_cidr":"not-a-cidr"}]"#.to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(nat.status, "OK");

    let attach = service
        .attach_vm_nic(TonicRequest::new(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-nat-reject".to_string(),
                vm_id: "vm-nat-reject".to_string(),
                network_id: "net-nat-reject".to_string(),
                mac_address: "02:00:00:00:00:0c".to_string(),
                tap_name: "tap-nat-reject".to_string(),
                ip_address: "10.0.9.11".to_string(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(
        attach.result.as_ref().unwrap().status,
        "OK",
        "a rejected NAT policy must refuse the attach until a valid save lands"
    );

    let valid = service
        .set_nat_policy(TonicRequest::new(SetNatPolicyRequest {
            meta: None,
            network_id: "net-nat-reject".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v2".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(valid.status, "OK");

    let attach = service
        .attach_vm_nic(TonicRequest::new(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-nat-reject-2".to_string(),
                vm_id: "vm-nat-reject".to_string(),
                network_id: "net-nat-reject".to_string(),
                mac_address: "02:00:00:00:00:0d".to_string(),
                tap_name: "tap-nat-reject-2".to_string(),
                ip_address: "10.0.9.12".to_string(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        attach.result.as_ref().unwrap().status,
        "OK",
        "a valid NAT save must clear the marker and allow the attach"
    );
}

/// A rejected half is kept in memory for fail-closed attach but must never
/// leak into the journal when the *other* half is updated: recovery replays the
/// journal fail-closed, so a poison entry would crash-loop nwd at startup.
#[tokio::test]
async fn rejected_half_does_not_leak_into_the_journal_via_the_other_half() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let topologies = TopologyStore::new(dir.path().join("topologies"));
    let policies = PolicyStore::new(dir.path().join("policies"));

    let mut service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(topologies.clone()));
    service.set_policy_store(Arc::new(policies.clone()));
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-leak")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    // A valid firewall policy is journaled first.
    let p1 = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-leak".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(p1.status, "OK");

    // A rejected firewall update must not overwrite the last valid entry.
    let fw = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-leak".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v2".to_string(),
                policy_json:
                    br#"[{"direction":"inbound","protocol":"tcp","action":"accept","source_cidr":"fd00::/8"}]"#
                        .to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(fw.status, "OK");

    // A valid NAT update snapshots the pair. The rejected firewall half must be
    // filtered out of the durable snapshot, and the last valid P1 must survive
    // so post-restart attaches are still re-scoped.
    let nat = service
        .set_nat_policy(TonicRequest::new(SetNatPolicyRequest {
            meta: None,
            network_id: "net-leak".to_string(),
            policy: Some(NatPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(nat.status, "OK");

    let raw = tokio::fs::read(policies.path_for("net-leak"))
        .await
        .expect("a valid NAT half must be journaled");
    let stored: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    // Policy JSON is stored as raw bytes: `[]` is [0x5b, 0x5d].
    assert_eq!(
        stored["firewall"],
        serde_json::json!([91, 93]),
        "the last valid firewall policy must survive a rejected update: {stored}"
    );
    assert_eq!(stored["firewall_version"], "v1");
    assert_eq!(stored["nat"], serde_json::json!([91, 93]));

    // A restart must recover P1 and re-apply it, so a later attach is scoped.
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let mut restarted = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            reject_firewall: false,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    restarted.set_topology_store(Arc::new(topologies));
    restarted.set_policy_store(Arc::new(policies));
    restarted.recover_topologies().await.unwrap();
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("fw:net-leak:")),
        "recovery must re-apply the surviving validated firewall policy"
    );
}

/// If a journal entry can no longer be applied (corruption/tampering after the
/// RPC began rejecting unapplicable payloads), recovery must fail closed with
/// an error that names the exact file. An opaque crash loop is a documented
/// recovery failure (plan §6.9).
#[tokio::test]
async fn recovery_names_the_journal_file_when_a_policy_cannot_be_reapplied() {
    let dir = tempfile::tempdir().unwrap();
    let topologies = TopologyStore::new(dir.path().join("topologies"));
    let policies = PolicyStore::new(dir.path().join("policies"));

    topologies
        .persist(&bridge_only_spec("net-poison"))
        .await
        .unwrap();
    policies
        .persist(
            "net-poison",
            &StoredPolicies {
                firewall: Some(b"[]".to_vec()),
                firewall_version: Some("v1".to_string()),
                nat: None,
                nat_version: None,
            },
        )
        .await
        .unwrap();

    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: true,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(topologies));
    service.set_policy_store(Arc::new(policies.clone()));

    let expected = policies.path_for("net-poison").display().to_string();
    match service.recover_topologies().await {
        Err(ChvError::Internal { reason }) => assert!(
            reason.contains(&expected),
            "the recovery error must name {expected}: {reason}"
        ),
        other => panic!("recovery must fail closed, got {other:?}"),
    }
}

/// A topology delete must remove the journal entry, or the next restart would
/// resurrect the network the operator just deleted.
#[tokio::test]
async fn topology_delete_removes_the_journal_entry() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let policies = PolicyStore::new(dir.path().join("policies"));

    let service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    let mut service = service;
    service.set_topology_store(Arc::new(store.clone()));
    service.set_policy_store(Arc::new(policies.clone()));

    service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-delete")),
        }))
        .await
        .unwrap();
    assert!(store.path_for("net-delete").exists());
    service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-delete".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap();
    assert!(policies.path_for("net-delete").exists());

    // A rejected save leaves an in-memory marker. Deleting the topology must
    // clear it, or a re-created network with the same id would refuse attaches
    // forever (a fail-closed availability failure).
    let rejected = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-delete".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v2".to_string(),
                policy_json:
                    br#"[{"direction":"inbound","protocol":"tcp","action":"accept","source_cidr":"fd00::/8"}]"#
                        .to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(rejected.status, "OK");

    let deleted = service
        .delete_network_topology(TonicRequest::new(DeleteNetworkTopologyRequest {
            meta: None,
            network_id: "net-delete".to_string(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(deleted.status, "OK");
    assert!(
        !store.path_for("net-delete").exists(),
        "a successful delete must remove the durable journal entry"
    );
    assert!(
        !policies.path_for("net-delete").exists(),
        "a successful delete must remove the durable policy entry"
    );

    // A restart after the delete must not recover anything.
    let table = Arc::new(TopologyTable::new());
    let mut restarted = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        table.clone(),
        Arc::new(Metrics::new()),
    );
    restarted.set_topology_store(Arc::new(store.clone()));
    restarted.set_policy_store(Arc::new(policies.clone()));
    restarted.recover_topologies().await.unwrap();
    assert!(table.get("net-delete").is_none());

    // Re-ensure the same network id: the deleted rejection marker must not
    // refuse an attach on the fresh topology.
    service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-delete")),
        }))
        .await
        .unwrap();
    let attach = service
        .attach_vm_nic(TonicRequest::new(AttachVmNicRequest {
            meta: None,
            nic: Some(NicSpec {
                nic_id: "nic-delete".to_string(),
                vm_id: "vm-delete".to_string(),
                network_id: "net-delete".to_string(),
                mac_address: "02:00:00:00:00:0e".to_string(),
                tap_name: "tap-delete".to_string(),
                ip_address: "10.0.9.13".to_string(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        attach.result.as_ref().unwrap().status,
        "OK",
        "deleting the topology must clear a rejection marker"
    );
}

/// The idempotent ensure path is what core-native reconciliation calls every
/// tick. When the in-memory table still holds the topology but the journal
/// entry is missing (an operator cleaned it, or a persist failed after the
/// apply), the next ensure must repair the durable record instead of returning
/// OK with no journal.
#[tokio::test]
async fn idempotent_ensure_repairs_a_deleted_journal_entry() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let mut service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(store.clone()));

    let spec = bridge_only_spec("net-repair");
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(spec.clone()),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    assert!(store.path_for("net-repair").exists());

    // Simulate journal loss while the in-memory topology survives.
    store.remove("net-repair").await.unwrap();
    assert!(!store.path_for("net-repair").exists());

    // The idempotent short-circuit must heal the journal.
    let again = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(spec),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(again.status, "OK");
    assert!(
        store.path_for("net-repair").exists(),
        "the idempotent ensure path must repair a missing journal entry"
    );
}

/// Fabric topologies are design-only and have a separate durable ownership
/// surface; they must never leave a bridge-only journal entry behind that a
/// restart would replay with the wrong shape.
#[tokio::test]
async fn fabric_topology_is_not_journaled_as_bridge_only() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let mut service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(store.clone()));

    let mut spec = bridge_only_spec("net-fabric");
    spec.vni = 100;
    spec.overlay_type = chv_nwd_api::chv_nwd_api::OverlayType::OverlayVxlan as i32;
    spec.fabric = Some(FabricPlan::default());

    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(spec),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    assert!(
        !store.path_for("net-fabric").exists(),
        "fabric specs are not journaled by the bridge-only journal"
    );
}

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
use chv_nwd_core::dhcp::DhcpStore;
use chv_nwd_core::ebpf::{EbpfManager, EbpfRateLimit, EbpfRule};
use chv_nwd_core::executor::{
    AttachVmNicOutcome, DeleteOutcome, FabricOwnership, NetworkExecutor, OverlayStatusInfo,
    TopologyApplyResult,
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
        _replace_mac_address: &str,
        _multi_queue: bool,
    ) -> Result<AttachVmNicOutcome, ChvError> {
        Ok(AttachVmNicOutcome::simple(
            format!("ns-{}", network_id),
            format!("tap-{}", nic_id),
        ))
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
        _mtu: Option<u32>,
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
#[derive(Default)]
struct ExecutorGates {
    /// Pause the next firewall apply after it records its policy version so a
    /// concurrent policy/attach/delete test can prove serialization.
    pause_fw: std::sync::atomic::AtomicBool,
    fw_entered: tokio::sync::Notify,
    fw_release: tokio::sync::Notify,
    /// Pause the next topology delete inside the executor while the handler
    /// holds network_op_lock.
    pause_delete: std::sync::atomic::AtomicBool,
    delete_entered: tokio::sync::Notify,
    delete_release: tokio::sync::Notify,
    /// Applied firewall/NAT policy versions in call order.
    policy_applies: std::sync::Mutex<Vec<String>>,
}

#[derive(Clone)]
struct RecordingExecutor {
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    /// Eligible sets passed to `recover_exposures`, kept separate from
    /// `calls` so policy/teardown assertions are unaffected by server startup.
    recover_calls: Arc<std::sync::Mutex<Vec<String>>>,
    /// `multi_queue` flag passed to each attach, kept separate from `calls`
    /// so existing recorded-string assertions are unaffected.
    attach_multi_queue: Arc<std::sync::Mutex<Vec<bool>>>,
    /// Simulate an executor that cannot apply a valid-looking firewall
    /// payload (used to exercise the actionable recovery error).
    reject_firewall: bool,
    /// Simulate an executor that cannot apply a valid-looking NAT payload.
    reject_nat: bool,
    /// Whether the synthetic attach reports that it created a fresh tap
    /// (`true`) or reused an existing same-port tap (`false`).
    attach_tap_created: bool,
    /// Make handler rollback fail so the refusal message truthfulness is
    /// testable.
    rollback_fails: bool,
    /// Optional DHCP store used to model the executor's attach-time DHCP
    /// reservation transaction in handler/IPC tests.
    dhcp: Option<DhcpStore>,
    /// Concurrency instrumentation for the per-network handler lock.
    active_mutations: Arc<std::sync::atomic::AtomicUsize>,
    max_active_mutations: Arc<std::sync::atomic::AtomicUsize>,
    mutation_delay_ms: u64,
    gates: Arc<ExecutorGates>,
}

impl RecordingExecutor {
    async fn begin_slow_mutation(&self) {
        let active = self
            .active_mutations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.max_active_mutations
            .fetch_max(active, std::sync::atomic::Ordering::SeqCst);
        if self.mutation_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.mutation_delay_ms)).await;
        }
    }

    fn end_slow_mutation(&self) {
        self.active_mutations
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl NetworkExecutor for RecordingExecutor {
    async fn ensure_topology(
        &self,
        spec: &chv_nwd_api::chv_nwd_api::TopologySpec,
    ) -> Result<TopologyApplyResult, ChvError> {
        self.begin_slow_mutation().await;
        let result = MockExecutor.ensure_topology(spec).await;
        self.end_slow_mutation();
        result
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
        if self
            .gates
            .pause_delete
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.gates.delete_entered.notify_one();
            self.gates.delete_release.notified().await;
        }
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
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
        multi_queue: bool,
    ) -> Result<AttachVmNicOutcome, ChvError> {
        self.begin_slow_mutation().await;
        let mut outcome =
            AttachVmNicOutcome::simple(format!("ns-{}", network_id), format!("tap-{}", nic_id));
        outcome.tap_created = self.attach_tap_created;
        if let Some(dhcp) = &self.dhcp {
            outcome.dhcp_undo = Some(
                dhcp.attach_host(network_id, mac_address, ip_address, replace_mac_address)
                    .await?,
            );
        }
        self.attach_multi_queue.lock().unwrap().push(multi_queue);
        self.calls
            .lock()
            .unwrap()
            .push(format!("attach_nic:{nic_id}:{network_id}"));
        self.end_slow_mutation();
        Ok(outcome)
    }

    async fn rollback_attach_vm_nic(
        &self,
        nic_id: &str,
        outcome: &AttachVmNicOutcome,
        _ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        self.calls.lock().unwrap().push(format!(
            "rollback:{nic_id}:tap_created={}:dhcp_undo={}",
            outcome.tap_created,
            outcome.dhcp_undo.is_some()
        ));
        if self.rollback_fails {
            return Err(ChvError::Internal {
                reason: "simulated rollback failure".to_string(),
            });
        }
        Ok(())
    }

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        _ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        self.begin_slow_mutation().await;
        self.calls
            .lock()
            .unwrap()
            .push(format!("detach_nic:{nic_id}"));
        self.end_slow_mutation();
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
        policy_version: &str,
        _policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError> {
        self.gates
            .policy_applies
            .lock()
            .unwrap()
            .push(format!("fw:{network_id}:{policy_version}"));
        self.calls
            .lock()
            .unwrap()
            .push(format!("fw:{network_id}:{bridge_name}"));
        if self
            .gates
            .pause_fw
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            self.gates.fw_entered.notify_one();
            self.gates.fw_release.notified().await;
        }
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
        policy_version: &str,
        _policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError> {
        self.gates
            .policy_applies
            .lock()
            .unwrap()
            .push(format!("nat:{network_id}:{policy_version}"));
        self.calls
            .lock()
            .unwrap()
            .push(format!("nat:{network_id}:{bridge_name}"));
        if self.reject_nat {
            return Err(ChvError::InvalidArgument {
                field: "policy_json".to_string(),
                reason: "simulated executor NAT rejection".to_string(),
            });
        }
        Ok(())
    }

    async fn ensure_dhcp_scope(
        &self,
        network_id: &str,
        cidr: &str,
        range_start: &str,
        range_end: &str,
        dns_servers: &[String],
        mtu: Option<u32>,
    ) -> Result<(), ChvError> {
        MockExecutor
            .ensure_dhcp_scope(network_id, cidr, range_start, range_end, dns_servers, mtu)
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: recover_calls.clone(),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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

    let server = NetworkServer::new(MockExecutor, Metrics::new()).with_dhcp_store(DhcpStore::new(
        dir.path().join("dhcp-state"),
        dir.path().join("run"),
    ));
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
            preserve_tap: false,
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
    let attach_multi_queue = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
    let rec = RecordingExecutor {
        calls: calls.clone(),
        reject_firewall: false,
        reject_nat: false,
        attach_tap_created: true,
        rollback_fails: false,
        dhcp: None,
        active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        mutation_delay_ms: 0,
        recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        attach_multi_queue: attach_multi_queue.clone(),
        gates: Arc::new(ExecutorGates::default()),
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
            replace_mac_address: String::new(),
            multi_queue: true,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(attach.result.as_ref().unwrap().status, "OK");

    let recorded = calls.lock().unwrap();
    assert_eq!(
        recorded.len(),
        5,
        "attach must record attach plus refresh both firewall and nat guard scopes"
    );
    assert_eq!(recorded[2], "attach_nic:nic-rec:net-rec");
    assert_eq!(recorded[3], "fw:net-rec:br-rec");
    assert_eq!(recorded[4], "nat:net-rec:br-rec");
    assert_eq!(
        *attach_multi_queue.lock().unwrap(),
        vec![true],
        "handler must forward AttachVmNicRequest.multi_queue to the executor"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_fw_nat_applies_persist_both_halves() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nwd.sock");
    let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let rec = RecordingExecutor {
        calls: calls.clone(),
        reject_firewall: false,
        reject_nat: false,
        attach_tap_created: true,
        rollback_fails: false,
        dhcp: None,
        active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        mutation_delay_ms: 0,
        recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
        gates: Arc::new(ExecutorGates::default()),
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
        reject_nat: false,
        attach_tap_created: true,
        rollback_fails: false,
        dhcp: None,
        active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        mutation_delay_ms: 0,
        recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
        attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
        gates: Arc::new(ExecutorGates::default()),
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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

/// #1398: a host whose kernel cannot realize 8021q VLAN links must refuse a
/// tagged topology pre-staging with a typed precondition and leave no
/// topology/journal residue. Once support is proven, the same ensure applies.
#[tokio::test]
async fn tagged_topology_refuses_unsupported_8021q_before_staging() {
    use chv_config::{FeatureGate, NetworkFeatures, NetworkUplinkConfig};
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let table = Arc::new(TopologyTable::new());
    let mut service = NetworkServiceImpl::new(
        Arc::new(MockExecutor),
        table.clone(),
        Arc::new(Metrics::new()),
    );
    service.set_topology_store(Arc::new(store.clone()));
    service.set_network_features(NetworkFeatures {
        vlan: FeatureGate { enabled: true },
        uplinks: vec![NetworkUplinkConfig {
            name: "eno1".to_string(),
            roles: vec!["tenant".to_string()],
            mtu: Some(9000),
        }],
        default_uplink: None,
        reserved_interfaces: Vec::new(),
    });
    service.set_vlan_support_probe(|| false);

    let network_id = "net-vlan-unsupported";
    let request = || {
        TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(TopologySpec {
                network_id: network_id.to_string(),
                tenant_id: "t1".to_string(),
                bridge_name: chv_common::bridge_name_for_network(network_id),
                namespace_name: format!("ns-{network_id}"),
                subnet_cidr: "10.30.0.0/24".to_string(),
                gateway_ip: "10.30.0.1".to_string(),
                vlan_id: Some(120),
                uplink_iface: "eno1".to_string(),
                l2_segment_id: "rack-a/leaf1".to_string(),
                mtu: 9000,
                dhcp_mode: "external".to_string(),
                ..Default::default()
            }),
        })
    };

    let refusal = service
        .ensure_network_topology(request())
        .await
        .unwrap()
        .into_inner();
    assert_ne!(refusal.status, "OK");
    assert_eq!(refusal.error_code, "FAILED_PRECONDITION");
    assert!(
        refusal.human_summary.contains("VLAN_UNSUPPORTED"),
        "{refusal:?}"
    );
    assert!(refusal.human_summary.contains("8021q"), "{refusal:?}");
    assert!(
        table.get(network_id).is_none(),
        "refusal must not leave a staged topology state"
    );
    assert!(
        store.load(network_id).await.unwrap().is_none(),
        "refusal must not journal a staged topology"
    );

    service.set_vlan_support_probe(|| true);
    let accepted = service
        .ensure_network_topology(request())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(accepted.status, "OK", "{accepted:?}");
    assert!(table.get(network_id).is_some());
    assert!(store.load(network_id).await.unwrap().is_some());
}

fn vlan_features() -> chv_config::NetworkFeatures {
    use chv_config::{FeatureGate, NetworkFeatures, NetworkUplinkConfig};
    NetworkFeatures {
        vlan: FeatureGate { enabled: true },
        uplinks: vec![NetworkUplinkConfig {
            name: "eno1".to_string(),
            roles: vec!["tenant".to_string()],
            mtu: Some(9000),
        }],
        default_uplink: None,
        reserved_interfaces: Vec::new(),
    }
}

fn tagged_access_spec(network_id: &str) -> TopologySpec {
    TopologySpec {
        network_id: network_id.to_string(),
        tenant_id: "t1".to_string(),
        bridge_name: chv_common::bridge_name_for_network(network_id),
        namespace_name: format!("ns-{network_id}"),
        subnet_cidr: "10.30.0.0/24".to_string(),
        gateway_ip: "10.30.0.1".to_string(),
        vlan_id: Some(120),
        uplink_iface: "eno1".to_string(),
        l2_segment_id: "rack-a/leaf1".to_string(),
        migratable: true,
        mtu: 9000,
        dhcp_mode: "external".to_string(),
        ..Default::default()
    }
}

fn recording_service_with_probe(
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    active_mutations: Arc<std::sync::atomic::AtomicUsize>,
    max_active_mutations: Arc<std::sync::atomic::AtomicUsize>,
    table: Arc<TopologyTable>,
    probe: impl Fn() -> bool + Send + Sync + 'static,
) -> NetworkServiceImpl<RecordingExecutor> {
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations,
            max_active_mutations,
            mutation_delay_ms: 0,
            gates: Arc::new(ExecutorGates::default()),
        }),
        table,
        Arc::new(Metrics::new()),
    );
    service.set_network_features(vlan_features());
    service.set_vlan_support_probe(probe);
    service
}

/// #1398: an already-applied tagged topology remains idempotently
/// re-ensurable even if the host probe currently reports false. The refusal
/// is for new staging, not for confirming durable state that already exists.
#[tokio::test]
async fn existing_tagged_topology_replay_succeeds_when_probe_false() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut service = recording_service_with_probe(
        calls.clone(),
        active.clone(),
        max_active.clone(),
        Arc::new(TopologyTable::new()),
        || true,
    );
    service.set_topology_store(Arc::new(store.clone()));
    let spec = tagged_access_spec("net-replay-tagged");
    let request = || {
        TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(spec.clone()),
        })
    };

    let first = service
        .ensure_network_topology(request())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(first.status, "OK", "{first:?}");
    assert!(store.load("net-replay-tagged").await.unwrap().is_some());
    max_active.store(0, std::sync::atomic::Ordering::SeqCst);

    service.set_vlan_support_probe(|| false);
    let replay = service
        .ensure_network_topology(request())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(replay.status, "OK", "{replay:?}");
    assert_eq!(
        max_active.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "idempotent replay must not invoke the executor"
    );
    assert!(store.load("net-replay-tagged").await.unwrap().is_some());
    assert!(calls.lock().unwrap().is_empty());
}

/// #1398: the probe gates only 8021q VLAN creation. Bridge-only and untagged
/// access-mode topologies do not need `ip link add ... type vlan` and remain
/// accepted when the probe reports false.
#[tokio::test]
async fn bridge_only_and_untagged_access_topologies_accept_when_probe_false() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut service = recording_service_with_probe(
        calls.clone(),
        active,
        max_active,
        Arc::new(TopologyTable::new()),
        || false,
    );
    service.set_topology_store(Arc::new(store.clone()));

    let bridge = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-bridge-probe-false")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(bridge.status, "OK", "{bridge:?}");
    assert!(store
        .load("net-bridge-probe-false")
        .await
        .unwrap()
        .is_some());

    let untagged = TopologySpec {
        vlan_id: None,
        uplink_iface: "eno1".to_string(),
        l2_segment_id: "rack-a/leaf1".to_string(),
        migratable: true,
        mtu: 9000,
        dhcp_mode: "external".to_string(),
        role: "tenant".to_string(),
        ..bridge_only_spec("net-untagged-probe-false")
    };
    let untagged_result = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(untagged),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(untagged_result.status, "OK", "{untagged_result:?}");
    assert!(store
        .load("net-untagged-probe-false")
        .await
        .unwrap()
        .is_some());
    assert!(calls.lock().unwrap().is_empty());
}

/// #1398: recovery must not touch the host for a journaled tagged topology
/// when 8021q support is unproven. It returns the typed precondition before
/// any executor call, leaves the journal intact, and does not rebuild the
/// in-memory table as if the topology had been applied.
#[tokio::test]
async fn recovery_refuses_tagged_topology_without_8021q_probe_before_executor() {
    let dir = tempfile::tempdir().unwrap();
    let store = TopologyStore::new(dir.path().join("topologies"));
    let spec = tagged_access_spec("net-recover-tagged");
    store.persist(&spec).await.unwrap();
    let table = Arc::new(TopologyTable::new());
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut service = recording_service_with_probe(
        calls.clone(),
        active,
        max_active.clone(),
        table.clone(),
        || false,
    );
    service.set_topology_store(Arc::new(store.clone()));

    match service.recover_topologies().await {
        Err(ChvError::Precondition { code, reason }) => {
            assert_eq!(code, "VLAN_UNSUPPORTED");
            assert!(reason.contains("net-recover-tagged"), "{reason}");
            assert!(reason.contains("8021q"), "{reason}");
        }
        other => panic!("expected VLAN_UNSUPPORTED recovery refusal, got {other:?}"),
    }
    assert!(
        table.get("net-recover-tagged").is_none(),
        "refused recovery must not publish a partially staged topology"
    );
    assert_eq!(
        store.load("net-recover-tagged").await.unwrap(),
        Some(spec.clone()),
        "refused recovery must leave the journal intact"
    );
    assert_eq!(
        max_active.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "refusal must happen before any host executor mutation"
    );
    assert!(calls.lock().unwrap().is_empty());

    service.set_vlan_support_probe(|| true);
    service
        .recover_topologies()
        .await
        .expect("probe-proven recovery applies the journaled tagged topology");
    assert!(table.get("net-recover-tagged").is_some());
    assert!(max_active.load(std::sync::atomic::Ordering::SeqCst) >= 1);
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
            replace_mac_address: String::new(),
            multi_queue: false,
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            gates: Arc::new(ExecutorGates::default()),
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
            replace_mac_address: String::new(),
            multi_queue: false,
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

struct FailingEbpf {
    fail_policy: bool,
    fail_ingress: bool,
    calls: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait]
impl EbpfManager for FailingEbpf {
    async fn load_policy_program(&self, tap_name: &str) -> Result<(), ChvError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("policy:{tap_name}"));
        if self.fail_policy {
            return Err(ChvError::Internal {
                reason: "simulated eBPF policy load failure".to_string(),
            });
        }
        Ok(())
    }

    async fn load_ingress_program(&self, bridge_name: &str) -> Result<(), ChvError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ingress:{bridge_name}"));
        if self.fail_ingress {
            return Err(ChvError::Internal {
                reason: "simulated eBPF ingress load failure".to_string(),
            });
        }
        Ok(())
    }

    async fn update_rules(&self, _vm_id: &str, _rules: &[EbpfRule]) -> Result<(), ChvError> {
        Ok(())
    }

    async fn set_default_action(&self, _vm_id: &str, _action: u8) -> Result<(), ChvError> {
        Ok(())
    }

    async fn update_rate_limit(
        &self,
        _vm_id: &str,
        _rate_limit: &EbpfRateLimit,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    fn is_available(&self) -> bool {
        false
    }

    fn loaded_program_count(&self) -> u32 {
        0
    }
}

fn attach_request(
    network_id: &str,
    nic_id: &str,
    vm_id: &str,
    mac: &str,
    ip: &str,
    replace_mac: &str,
) -> AttachVmNicRequest {
    AttachVmNicRequest {
        meta: None,
        nic: Some(NicSpec {
            nic_id: nic_id.to_string(),
            vm_id: vm_id.to_string(),
            network_id: network_id.to_string(),
            mac_address: mac.to_string(),
            tap_name: format!("tap-{nic_id}"),
            ip_address: ip.to_string(),
        }),
        replace_mac_address: replace_mac.to_string(),
        multi_queue: false,
    }
}

#[tokio::test]
async fn attach_ebpf_policy_and_ingress_failures_roll_back_via_executor() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    for (fail_policy, fail_ingress, expected) in [
        (true, false, "eBPF policy program failed to load"),
        (false, true, "eBPF ingress program failed to load"),
    ] {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ebpf_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut service = NetworkServiceImpl::new(
            Arc::new(RecordingExecutor {
                calls: calls.clone(),
                recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
                reject_firewall: false,
                reject_nat: false,
                attach_tap_created: false,
                rollback_fails: false,
                dhcp: None,
                active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                mutation_delay_ms: 0,
                gates: Arc::new(ExecutorGates::default()),
            }),
            Arc::new(TopologyTable::new()),
            Arc::new(Metrics::new()),
        );
        service.set_ebpf_manager(Arc::new(FailingEbpf {
            fail_policy,
            fail_ingress,
            calls: ebpf_calls.clone(),
        }));
        let ensured = service
            .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
                meta: None,
                topology: Some(bridge_only_spec("net-ebpf")),
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(ensured.status, "OK");
        calls.lock().unwrap().clear();

        let response = service
            .attach_vm_nic(TonicRequest::new(attach_request(
                "net-ebpf",
                "nic-ebpf",
                "vm-ebpf",
                "02:00:00:00:00:21",
                "10.0.7.21",
                "",
            )))
            .await
            .unwrap()
            .into_inner();
        let result = response.result.as_ref().expect("result");
        assert_ne!(result.status, "OK", "{response:?}");
        assert!(
            result.human_summary.contains(expected),
            "expected {expected:?}, got {:?}",
            result.human_summary
        );
        let recorded = calls.lock().unwrap().clone();
        assert!(
            recorded
                .iter()
                .any(|call| call == "rollback:nic-ebpf:tap_created=false:dhcp_undo=false"),
            "failed eBPF step must invoke transactional rollback with the reused-tap outcome: {recorded:?}"
        );
        assert!(
            !recorded
                .iter()
                .any(|call| call.starts_with("fw:") || call.starts_with("nat:")),
            "policy refresh must not run after eBPF failure: {recorded:?}"
        );
        let ebpf = ebpf_calls.lock().unwrap().clone();
        if fail_policy {
            assert_eq!(ebpf, vec!["policy:tap-nic-ebpf".to_string()]);
        } else {
            assert_eq!(
                ebpf,
                vec![
                    "policy:tap-nic-ebpf".to_string(),
                    "ingress:br-net-ebpf".to_string()
                ]
            );
        }
    }
}

#[tokio::test]
async fn attach_policy_refresh_failure_rolls_back_and_reports_rollback_failure() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: true,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            gates: Arc::new(ExecutorGates::default()),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-policy-rollback")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    let rejected = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-policy-rollback".to_string(),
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
    assert_ne!(rejected.status, "OK");
    calls.lock().unwrap().clear();

    let response = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-policy-rollback",
            "nic-policy-rollback",
            "vm-policy-rollback",
            "02:00:00:00:00:22",
            "10.0.7.22",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    let result = response.result.expect("result");
    assert_ne!(result.status, "OK");
    assert!(
        result
            .human_summary
            .contains("CHV policy guard refresh failed on attach"),
        "{result:?}"
    );
    assert!(
        result.human_summary.contains("rollback also failed"),
        "rollback failure must be reported truthfully: {:?}",
        result.human_summary
    );
    let recorded = calls.lock().unwrap().clone();
    assert!(
        recorded
            .iter()
            .any(|call| call == "rollback:nic-policy-rollback:tap_created=true:dhcp_undo=false"),
        "policy refresh failure must roll back the created-tap outcome: {recorded:?}"
    );
}

#[tokio::test]
async fn attach_dhcp_write_failure_returns_error_and_preserves_prior_reservation() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let dhcp = DhcpStore::new(dir.path().join("state"), dir.path().join("run"));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: Some(dhcp.clone()),
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            gates: Arc::new(ExecutorGates::default()),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_dhcp_store(dhcp.clone());
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-dhcp-fail")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    let first = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-dhcp-fail",
            "nic-dhcp-a",
            "vm-dhcp",
            "02:00:00:00:00:31",
            "10.0.7.31",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(first.result.unwrap().status, "OK");
    let hosts_path = dhcp.hosts_path("net-dhcp-fail");
    let before = tokio::fs::read_to_string(&hosts_path).await.unwrap();
    assert!(before.contains("02:00:00:00:00:31,10.0.7.31"));

    dhcp.fail_next_hosts_write();
    let failed = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-dhcp-fail",
            "nic-dhcp-b",
            "vm-dhcp",
            "02:00:00:00:00:32",
            "10.0.7.32",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    let failed_result = failed.result.expect("result");
    assert_ne!(
        failed_result.status, "OK",
        "DHCP write failure must fail the attach, not log and continue: {failed_result:?}"
    );
    assert_eq!(
        tokio::fs::read_to_string(&hosts_path).await.unwrap(),
        before,
        "failed attach must not add a partial reservation"
    );
    assert!(
        !before.contains("02:00:00:00:00:32"),
        "prior reservation must be intact"
    );

    // Retry after the transient failure succeeds and preserves both entries.
    let retried = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-dhcp-fail",
            "nic-dhcp-b",
            "vm-dhcp",
            "02:00:00:00:00:32",
            "10.0.7.32",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(retried.result.unwrap().status, "OK");
    let after = tokio::fs::read_to_string(&hosts_path).await.unwrap();
    assert_eq!(after.lines().count(), 2, "{after}");
    assert!(after.contains("02:00:00:00:00:31,10.0.7.31"), "{after}");
    assert!(after.contains("02:00:00:00:00:32,10.0.7.32"), "{after}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_ensure_and_attach_are_serialized_by_network_op_lock() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let service = Arc::new(NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: calls.clone(),
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: active,
            max_active_mutations: max_active.clone(),
            mutation_delay_ms: 30,
            gates: Arc::new(ExecutorGates::default()),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    ));
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-ensure-race")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    max_active.store(0, std::sync::atomic::Ordering::SeqCst);

    let attach_task = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .attach_vm_nic(TonicRequest::new(attach_request(
                    "net-ensure-race",
                    "nic-ensure-race",
                    "vm-ensure-race",
                    "02:00:00:00:09:01",
                    "10.0.7.91",
                    "",
                )))
                .await
                .unwrap()
                .into_inner()
                .result
                .expect("result")
        })
    };
    let ensure_task = {
        let service = service.clone();
        tokio::spawn(async move {
            let mut spec = bridge_only_spec("net-ensure-race");
            spec.subnet_cidr = "10.0.9.0/24".to_string();
            spec.gateway_ip = "10.0.9.1".to_string();
            service
                .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
                    meta: None,
                    topology: Some(spec),
                }))
                .await
                .unwrap()
                .into_inner()
        })
    };
    assert_eq!(attach_task.await.unwrap().status, "OK");
    assert_eq!(ensure_task.await.unwrap().status, "OK");
    assert_eq!(
        max_active.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "ensure_network_topology must serialize with attach_vm_nic on the same network"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_policy_save_waits_behind_attach_refresh_without_stale_reversion() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let policies = PolicyStore::new(dir.path().join("policies"));
    let gates = Arc::new(ExecutorGates::default());
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            gates: gates.clone(),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_policy_store(Arc::new(policies));
    let service = Arc::new(service);
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-policy-attach")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    let baseline = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-policy-attach".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(baseline.status, "OK");
    gates.policy_applies.lock().unwrap().clear();

    // Pause attach's guard refresh (firewall v1) inside the executor while the
    // handler holds network_op_lock.
    gates
        .pause_fw
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let attach_task = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .attach_vm_nic(TonicRequest::new(attach_request(
                    "net-policy-attach",
                    "nic-policy-attach",
                    "vm-policy-attach",
                    "02:00:00:00:09:11",
                    "10.0.7.91",
                    "",
                )))
                .await
                .unwrap()
                .into_inner()
                .result
                .expect("result")
        })
    };
    gates.fw_entered.notified().await;

    // Newer policy v2 arrives while attach's stale refresh is paused.
    let policy_task = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
                    meta: None,
                    network_id: "net-policy-attach".to_string(),
                    policy: Some(FirewallPolicy {
                        policy_version: "v2".to_string(),
                        policy_json: b"[]".to_vec(),
                    }),
                }))
                .await
                .unwrap()
                .into_inner()
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    {
        let applied = gates.policy_applies.lock().unwrap();
        assert_eq!(
            *applied,
            vec!["fw:net-policy-attach:v1".to_string()],
            "policy v2 must block behind attach's network_op_lock, not apply concurrently: {applied:?}"
        );
    }

    gates.fw_release.notify_one();
    assert_eq!(attach_task.await.unwrap().status, "OK");
    let policy = policy_task.await.unwrap();
    assert_eq!(policy.status, "OK");

    let applied = gates.policy_applies.lock().unwrap();
    assert_eq!(
        *applied,
        vec![
            "fw:net-policy-attach:v1".to_string(),
            "fw:net-policy-attach:v2".to_string(),
        ],
        "attach refresh must finish before the newer policy applies (no stale guard reversion): {applied:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_policy_save_waits_behind_delete_and_cannot_resurrect_journal() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let policies = PolicyStore::new(dir.path().join("policies"));
    let gates = Arc::new(ExecutorGates::default());
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: None,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            gates: gates.clone(),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_policy_store(Arc::new(policies.clone()));
    let service = Arc::new(service);
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-policy-delete")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    let baseline = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-policy-delete".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(baseline.status, "OK");
    gates.policy_applies.lock().unwrap().clear();

    // Pause delete inside the executor while the handler holds
    // network_op_lock and before the topology row/journal are removed.
    gates
        .pause_delete
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let delete_task = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .delete_network_topology(TonicRequest::new(DeleteNetworkTopologyRequest {
                    meta: None,
                    network_id: "net-policy-delete".to_string(),
                }))
                .await
                .unwrap()
                .into_inner()
        })
    };
    gates.delete_entered.notified().await;

    let policy_task = {
        let service = service.clone();
        tokio::spawn(async move {
            service
                .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
                    meta: None,
                    network_id: "net-policy-delete".to_string(),
                    policy: Some(FirewallPolicy {
                        policy_version: "v2".to_string(),
                        policy_json: b"[]".to_vec(),
                    }),
                }))
                .await
                .unwrap()
                .into_inner()
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        gates.policy_applies.lock().unwrap().is_empty(),
        "policy save must wait behind delete's network_op_lock: {:?}",
        gates.policy_applies.lock().unwrap()
    );
    assert_eq!(
        policies
            .load("net-policy-delete")
            .await
            .unwrap()
            .unwrap()
            .firewall_version
            .as_deref(),
        Some("v1"),
        "the queued policy v2 must not be journaled before delete completes"
    );

    gates.delete_release.notify_one();
    let deleted = delete_task.await.unwrap();
    assert_eq!(deleted.status, "OK");
    let policy = policy_task.await.unwrap();
    assert_eq!(
        policy.error_code, "NOT_FOUND",
        "after delete, the queued policy save must fail closed as NotFound: {policy:?}"
    );
    assert!(
        gates.policy_applies.lock().unwrap().is_empty(),
        "a policy save serialized behind delete must never apply to the deleted network"
    );
    assert!(
        policies.load("net-policy-delete").await.unwrap().is_none(),
        "a policy save serialized behind delete must not resurrect the durable journal"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_attach_detach_replace_ipc_is_serialized_and_preserves_dhcp_state() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let dhcp = DhcpStore::new(dir.path().join("state"), dir.path().join("run"));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut service = NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall: false,
            reject_nat: false,
            attach_tap_created: true,
            rollback_fails: false,
            dhcp: Some(dhcp.clone()),
            active_mutations: active,
            max_active_mutations: max_active.clone(),
            mutation_delay_ms: 25,
            gates: Arc::new(ExecutorGates::default()),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    );
    service.set_dhcp_store(dhcp.clone());
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-concurrent-ipc")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    let service = Arc::new(service);

    // Phase 1: six concurrent attaches (nic-0..nic-5).
    let mut tasks = Vec::new();
    for i in 0..6u8 {
        let service = service.clone();
        tasks.push(tokio::spawn(async move {
            let mac = format!("02:00:00:00:02:{i:02x}");
            let ip = format!("10.0.8.{}", i + 10);
            service
                .attach_vm_nic(TonicRequest::new(attach_request(
                    "net-concurrent-ipc",
                    &format!("nic-{i}"),
                    "vm-concurrent",
                    &mac,
                    &ip,
                    "",
                )))
                .await
                .unwrap()
                .into_inner()
                .result
                .expect("result")
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().status, "OK");
    }
    assert_eq!(
        max_active.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "per-network handler lock must serialize concurrent attach mutations"
    );
    let path = dhcp.hosts_path("net-concurrent-ipc");
    let content = tokio::fs::read_to_string(&path).await.unwrap();
    assert_eq!(content.lines().count(), 6, "{content}");

    // Phase 2: concurrent detach (nic-0 + nic-1), same-port replace (nic-2
    // changes MAC/IP), and fresh attach (nic-6..nic-8). All target the same
    // network and share the DHCP hosts file.
    max_active.store(0, std::sync::atomic::Ordering::SeqCst);
    let mut tasks = Vec::new();
    for i in 0..2u8 {
        let service = service.clone();
        tasks.push(tokio::spawn(async move {
            let mac = format!("02:00:00:00:02:{i:02x}");
            service
                .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
                    meta: None,
                    vm_id: "vm-concurrent".to_string(),
                    nic_id: format!("nic-{i}"),
                    network_id: "net-concurrent-ipc".to_string(),
                    vm_mac: mac,
                    preserve_tap: false,
                }))
                .await
                .unwrap()
                .into_inner()
        }));
    }
    {
        let service = service.clone();
        tasks.push(tokio::spawn(async move {
            service
                .attach_vm_nic(TonicRequest::new(attach_request(
                    "net-concurrent-ipc",
                    "nic-2",
                    "vm-concurrent",
                    "02:00:00:00:02:ff",
                    "10.0.8.50",
                    "02:00:00:00:02:02",
                )))
                .await
                .unwrap()
                .into_inner()
                .result
                .expect("result")
        }));
    }
    for i in 6..9u8 {
        let service = service.clone();
        tasks.push(tokio::spawn(async move {
            let mac = format!("02:00:00:00:02:{i:02x}");
            let ip = format!("10.0.8.{}", i + 10);
            service
                .attach_vm_nic(TonicRequest::new(attach_request(
                    "net-concurrent-ipc",
                    &format!("nic-{i}"),
                    "vm-concurrent",
                    &mac,
                    &ip,
                    "",
                )))
                .await
                .unwrap()
                .into_inner()
                .result
                .expect("result")
        }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().status, "OK");
    }
    assert_eq!(
        max_active.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "attach/detach/replace on one network must not interleave"
    );
    let content = tokio::fs::read_to_string(&path).await.unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(
        lines.len(),
        7,
        "expected 6 - 2 detaches + 3 attaches: {content}"
    );
    for removed in [
        "02:00:00:00:02:00",
        "02:00:00:00:02:01",
        "02:00:00:00:02:02",
    ] {
        assert!(
            !lines.iter().any(|line| line.starts_with(removed)),
            "stale reservation {removed} survived: {content}"
        );
    }
    for expected in [
        "02:00:00:00:02:03",
        "02:00:00:00:02:04",
        "02:00:00:00:02:05",
        "02:00:00:00:02:06",
        "02:00:00:00:02:07",
        "02:00:00:00:02:08",
        "02:00:00:00:02:ff",
    ] {
        assert!(
            lines.iter().any(|line| line.starts_with(expected)),
            "missing reservation {expected} in {content}"
        );
    }
    assert!(content.contains("02:00:00:00:02:ff,10.0.8.50"), "{content}");
}

fn recording_service(
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    reject_firewall: bool,
    reject_nat: bool,
) -> NetworkServiceImpl<RecordingExecutor> {
    recording_service_with_tap_policy(calls, reject_firewall, reject_nat, true, None)
}

fn recording_service_with_tap_policy(
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    reject_firewall: bool,
    reject_nat: bool,
    attach_tap_created: bool,
    dhcp: Option<DhcpStore>,
) -> NetworkServiceImpl<RecordingExecutor> {
    NetworkServiceImpl::new(
        Arc::new(RecordingExecutor {
            calls,
            recover_calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_multi_queue: Arc::new(std::sync::Mutex::new(Vec::new())),
            reject_firewall,
            reject_nat,
            attach_tap_created,
            rollback_fails: false,
            dhcp,
            active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_active_mutations: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mutation_delay_ms: 0,
            gates: Arc::new(ExecutorGates::default()),
        }),
        Arc::new(TopologyTable::new()),
        Arc::new(Metrics::new()),
    )
}

#[tokio::test]
async fn direct_attach_validates_nonempty_mac_ip_and_replace_mac_before_side_effects() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let cases = [
        ("02:00:00:00:00:01 ", "10.0.8.10", "", "mac_address"),
        ("not-a-mac", "10.0.8.10", "", "mac_address"),
        ("02:00:00:00:00:01", "010.0.8.10", "", "ip_address"),
        ("02:00:00:00:00:01", "10.0.8.10 ", "", "ip_address"),
        ("02:00:00:00:00:01", "fd00::1", "", "ip_address"),
        (
            "02:00:00:00:00:01",
            "10.0.8.10",
            "not-a-mac",
            "replace_mac_address",
        ),
    ];
    for (mac, ip, replace_mac, expected_field) in cases {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = recording_service(calls.clone(), false, false);
        let response = service
            .attach_vm_nic(TonicRequest::new(attach_request(
                "net-n1-validation",
                "nic-n1",
                "vm-n1",
                mac,
                ip,
                replace_mac,
            )))
            .await
            .unwrap()
            .into_inner();
        let result = response.result.expect("result");
        assert_eq!(result.error_code, "INVALID_ARGUMENT", "{result:?}");
        assert!(
            result.human_summary.contains(expected_field),
            "expected field {expected_field:?} in {result:?}"
        );
        assert!(response.tap_handle.is_empty());
        assert!(!response.tap_created);
        assert!(
            calls.lock().unwrap().is_empty(),
            "invalid fields must fail before executor/DHCP mutation: {:?}",
            calls.lock().unwrap()
        );
    }
}

#[tokio::test]
async fn direct_attach_empty_mac_and_ip_remain_legacy_noop() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = recording_service(calls.clone(), false, false);
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-n1-empty")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    calls.lock().unwrap().clear();

    let response = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-n1-empty",
            "nic-n1-empty",
            "vm-n1-empty",
            "",
            "",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        response.result.as_ref().expect("result").status,
        "OK",
        "{response:?}"
    );
}

#[tokio::test]
async fn attach_nat_refresh_failure_rolls_back_nic_and_keeps_successful_firewall_policy() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let service = recording_service(calls.clone(), false, true);
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-n2-policy")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    let fw = service
        .set_firewall_policy(TonicRequest::new(SetFirewallPolicyRequest {
            meta: None,
            network_id: "net-n2-policy".to_string(),
            policy: Some(FirewallPolicy {
                policy_version: "fw-v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(fw.status, "OK", "{fw:?}");
    let nat = service
        .set_nat_policy(TonicRequest::new(SetNatPolicyRequest {
            meta: None,
            network_id: "net-n2-policy".to_string(),
            policy: Some(NatPolicy {
                policy_version: "nat-v1".to_string(),
                policy_json: b"[]".to_vec(),
            }),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_ne!(
        nat.status, "OK",
        "simulated NAT rejection must surface on the policy RPC"
    );
    calls.lock().unwrap().clear();

    let response = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-n2-policy",
            "nic-n2",
            "vm-n2",
            "02:00:00:00:00:41",
            "10.0.8.41",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    let result = response.result.expect("result");
    assert_ne!(result.status, "OK");
    assert!(
        result
            .human_summary
            .contains("CHV policy guard refresh failed on attach"),
        "{result:?}"
    );
    let recorded = calls.lock().unwrap().clone();
    let fw_calls: Vec<_> = recorded
        .iter()
        .filter(|call| call.starts_with("fw:"))
        .collect();
    assert_eq!(
        fw_calls.len(),
        1,
        "sequential refresh applies firewall once before NAT: {recorded:?}"
    );
    let nat_pos = recorded
        .iter()
        .position(|call| call.starts_with("nat:"))
        .expect("NAT refresh attempted");
    let fw_pos = recorded
        .iter()
        .position(|call| call.starts_with("fw:"))
        .expect("firewall refresh attempted");
    assert!(fw_pos < nat_pos, "{recorded:?}");
    assert!(
        recorded
            .iter()
            .any(|call| call == "rollback:nic-n2:tap_created=true:dhcp_undo=false"),
        "NAT refresh failure must roll back the attached NIC: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .all(|call| call != "rollback_fw:net-n2-policy"),
        "successful network-scoped firewall refresh is intentionally retained: {recorded:?}"
    );
}

#[tokio::test]
async fn preserve_tap_detach_rolls_back_reused_tap_without_legacy_detach() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let dhcp = DhcpStore::new(dir.path().join("dhcp-state"), dir.path().join("run"));
    let mut service =
        recording_service_with_tap_policy(calls.clone(), false, false, false, Some(dhcp.clone()));
    service.set_dhcp_store(dhcp.clone());
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-o2c")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");

    let encoded = "nic-o2c::net-o2c";
    let mac = "02:00:00:00:00:61";
    let attached = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-o2c",
            encoded,
            "vm-o2c",
            mac,
            "10.0.8.61",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        attached.result.as_ref().expect("result").status,
        "OK",
        "{attached:?}"
    );
    let hosts_path = dhcp.hosts_path("net-o2c");
    let hosts = tokio::fs::read_to_string(&hosts_path).await.unwrap();
    assert!(hosts.contains(mac), "{hosts}");
    calls.lock().unwrap().clear();

    // preserve_tap=true replays the retained attach outcome through the
    // executor's rollback path, preserving the pre-existing tap, and removes
    // the attachment metadata.
    let rolled_back = service
        .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-o2c".to_string(),
            nic_id: encoded.to_string(),
            network_id: "net-o2c".to_string(),
            vm_mac: mac.to_string(),
            preserve_tap: true,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(rolled_back.status, "OK", "{rolled_back:?}");
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["rollback:nic-o2c::net-o2c:tap_created=false:dhcp_undo=true"]
    );

    // A retry after the retained outcome was consumed (or after an nwd
    // restart) has no transactional rollback evidence. Fail closed with a
    // typed error: the prior tap state and DHCP undo are unknown, so neither
    // a blind DHCP removal nor deleting attachment metadata is safe.
    let fallback = service
        .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-o2c".to_string(),
            nic_id: encoded.to_string(),
            network_id: "net-o2c".to_string(),
            vm_mac: mac.to_string(),
            preserve_tap: true,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(fallback.status, "error", "{fallback:?}");
    assert_eq!(fallback.error_code, "FAILED_PRECONDITION", "{fallback:?}");
    assert!(
        fallback
            .human_summary
            .contains("NETWORK_ATTACHMENT_ROLLBACK_UNAVAILABLE"),
        "missing rollback evidence must be a typed refusal: {fallback:?}"
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    let hosts_after_fallback = tokio::fs::read_to_string(&hosts_path)
        .await
        .unwrap_or_default();
    assert!(
        hosts_after_fallback.contains(mac),
        "failed-closed preserve_tap fallback must not blind-remove the DHCP reservation: \
         {hosts_after_fallback}"
    );

    // Legacy preserve_tap=false still invokes normal detach_vm_nic.
    let reattached = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-o2c",
            encoded,
            "vm-o2c",
            mac,
            "10.0.8.61",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(reattached.result.as_ref().expect("result").status, "OK");
    calls.lock().unwrap().clear();
    let legacy = service
        .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-o2c".to_string(),
            nic_id: encoded.to_string(),
            network_id: "net-o2c".to_string(),
            vm_mac: mac.to_string(),
            preserve_tap: false,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(legacy.status, "OK", "{legacy:?}");
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["detach_nic:nic-o2c::net-o2c"]
    );
    let hosts_after_legacy = tokio::fs::read_to_string(&hosts_path)
        .await
        .unwrap_or_default();
    assert!(!hosts_after_legacy.contains(mac), "{hosts_after_legacy}");
}

#[tokio::test]
async fn detach_validates_encoded_port_network_and_resolved_metadata() {
    use chv_nwd_api::chv_nwd_api::network_service_server::NetworkService;

    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut service = recording_service(calls.clone(), false, false);
    service.set_dhcp_store(DhcpStore::new(
        dir.path().join("dhcp-state"),
        dir.path().join("run"),
    ));
    let ensured = service
        .ensure_network_topology(TonicRequest::new(EnsureNetworkTopologyRequest {
            meta: None,
            topology: Some(bridge_only_spec("net-n3")),
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ensured.status, "OK");
    calls.lock().unwrap().clear();

    // Encoded port network mismatches are rejected before executor effects.
    for bad_nic in [
        "nic-a::net-other",
        "nic-a::",
        "::net-n3",
        "a:b::net-n3",
        "a::net::n3",
    ] {
        let response = service
            .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
                meta: None,
                vm_id: "vm-n3".to_string(),
                nic_id: bad_nic.to_string(),
                network_id: "net-n3".to_string(),
                vm_mac: "02:00:00:00:00:51".to_string(),
                preserve_tap: false,
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            response.error_code, "INVALID_ARGUMENT",
            "{bad_nic}: {response:?}"
        );
        assert!(
            calls.lock().unwrap().is_empty(),
            "{bad_nic} must not reach executor: {:?}",
            calls.lock().unwrap()
        );
    }

    // Attach records resolved metadata for the encoded port.
    let encoded = "nic-n3::net-n3";
    let attached = service
        .attach_vm_nic(TonicRequest::new(attach_request(
            "net-n3",
            encoded,
            "vm-n3",
            "02:00:00:00:00:51",
            "10.0.8.51",
            "",
        )))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        attached.result.as_ref().expect("result").status,
        "OK",
        "{attached:?}"
    );
    calls.lock().unwrap().clear();

    let mismatch = service
        .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-n3".to_string(),
            nic_id: encoded.to_string(),
            network_id: "net-n3".to_string(),
            vm_mac: "02:00:00:00:00:ff".to_string(),
            preserve_tap: false,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(mismatch.error_code, "INVALID_ARGUMENT", "{mismatch:?}");
    assert!(calls.lock().unwrap().is_empty());

    let ok = service
        .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-n3".to_string(),
            nic_id: encoded.to_string(),
            network_id: "net-n3".to_string(),
            vm_mac: "02:00:00:00:00:51".to_string(),
            preserve_tap: false,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ok.status, "OK", "{ok:?}");
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(calls.lock().unwrap()[0], format!("detach_nic:{encoded}"));

    // Successful detach clears metadata; genuine already-gone retry stays
    // idempotent (even with a stale/empty MAC), matching legacy behavior.
    let retry = service
        .detach_vm_nic(TonicRequest::new(DetachVmNicRequest {
            meta: None,
            vm_id: "vm-n3".to_string(),
            nic_id: encoded.to_string(),
            network_id: "net-n3".to_string(),
            vm_mac: "02:00:00:00:00:ff".to_string(),
            preserve_tap: false,
        }))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(retry.status, "OK", "{retry:?}");
    assert_eq!(calls.lock().unwrap().len(), 2);
}

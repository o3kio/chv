use crate::error::ControlPlaneServiceError;
use async_trait::async_trait;
use chv_common::cpu_topology::{
    validate_cpu_topology_facts, CpuTopologyCpuFacts, CpuTopologyFacts,
};
use chv_config::DeploymentTopology;
use chv_controlplane_store::{
    CpuInventoryRepository, CpuTopologyProbeStatus, HugepageInventoryInput,
    HugepageInventoryRepository, HugepagePoolInput, HugepageProbeStatus, MigrationEndpointInput,
    MigrationEndpointRepository, MigrationTlsMetadataRepository, NfsMountInput, NfsMountRepository,
    NfsMountStatus, NodeCpuInventoryInput, NodeCpuTopologyCpuInput, NodeInventoryInput,
    NodeRepository, NodeVersionInput, VtepRepository, NFS_MOUNT_FUTURE_SKEW_MS,
};
use chv_controlplane_types::domain::NodeId;
use chv_controlplane_types::transport::{NodeEndpoint, NodeTransport};
use control_plane_node_api::control_plane_node_api as proto;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::compute_reservation::{
    NodeComputeReservationSupportCache, NodeLiveComputeUpdateSupportCache,
};
use crate::enrollment::derive_underlay_endpoint;

#[async_trait]
pub trait InventoryService: Send + Sync {
    /// `peer_addr` is the transport-level remote address of the gRPC call
    /// (from `tonic::Request::remote_addr`). It is used to derive the
    /// node's fabric underlay endpoint when the request does not carry
    /// one explicitly.
    async fn report_node_inventory(
        &self,
        request: proto::ReportNodeInventoryRequest,
        peer_addr: Option<SocketAddr>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn report_service_versions(
        &self,
        request: proto::ReportServiceVersionsRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;
}

#[derive(Clone)]
pub struct InventoryServiceImplementation {
    node_repo: NodeRepository,
    vtep_repo: VtepRepository,
    nfs_mount_repo: NfsMountRepository,
    migration_endpoint_repo: MigrationEndpointRepository,
    migration_tls_metadata_repo: MigrationTlsMetadataRepository,
    hugepage_inventory_repo: HugepageInventoryRepository,
    cpu_inventory_repo: CpuInventoryRepository,
    deployment_topology: DeploymentTopology,
    /// #1204 B4.1 internal support fence, process-local only. Absent keeps
    /// reservation admission fail-closed (tests/embedders default unproven).
    compute_reservation_support_cache: Option<Arc<NodeComputeReservationSupportCache>>,
    /// #1204 B4.2 internal live-compute support fence, process-local only.
    /// Absent keeps live-compute admission/dispatch fail-closed.
    live_compute_update_support_cache: Option<Arc<NodeLiveComputeUpdateSupportCache>>,
}

impl InventoryServiceImplementation {
    pub fn new(
        node_repo: NodeRepository,
        vtep_repo: VtepRepository,
        nfs_mount_repo: NfsMountRepository,
    ) -> Self {
        let migration_endpoint_repo = MigrationEndpointRepository::new(node_repo.pool().clone());
        let migration_tls_metadata_repo =
            MigrationTlsMetadataRepository::new(node_repo.pool().clone());
        let hugepage_inventory_repo = HugepageInventoryRepository::new(node_repo.pool().clone());
        let cpu_inventory_repo = CpuInventoryRepository::new(node_repo.pool().clone());
        Self {
            node_repo,
            vtep_repo,
            nfs_mount_repo,
            migration_endpoint_repo,
            migration_tls_metadata_repo,
            hugepage_inventory_repo,
            cpu_inventory_repo,
            deployment_topology: DeploymentTopology::SingleHost,
            compute_reservation_support_cache: None,
            live_compute_update_support_cache: None,
        }
    }

    /// Declare the control plane's shape. A multi-host inventory service
    /// refuses a node's Unix advertisement before writing anything: the fleet
    /// can never dial that endpoint (ADR-029 §1, §5). Matching the enrollment
    /// service's builder keeps both ingest paths on one rule.
    pub fn with_deployment_topology(mut self, topology: DeploymentTopology) -> Self {
        self.deployment_topology = topology;
        self
    }

    /// Wire the shared process-local compute-reservation support cache. Every
    /// accepted inventory report replaces the node's entry using CP receipt
    /// time; without this builder all reservation admission stays unproven.
    pub fn with_compute_reservation_support_cache(
        mut self,
        cache: Arc<NodeComputeReservationSupportCache>,
    ) -> Self {
        self.compute_reservation_support_cache = Some(cache);
        self
    }

    /// Wire the shared process-local live-compute support cache. Every fresh
    /// accepted inventory report replaces the node entry using CP receipt
    /// time; absent/withdrawn/stale stays unproven.
    pub fn with_live_compute_update_support_cache(
        mut self,
        cache: Arc<NodeLiveComputeUpdateSupportCache>,
    ) -> Self {
        self.live_compute_update_support_cache = Some(cache);
        self
    }

    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }
}

use chv_controlplane_types::constants::{
    COMPONENT_AGENT, COMPONENT_CHV, COMPONENT_HOST, COMPONENT_NWD, COMPONENT_STORD,
    SOURCE_PERIODIC, STATUS_OK, SUMMARY_INVENTORY_REPORTED, SUMMARY_VERSIONS_REPORTED,
};

/// Map a reported `AuthorityMode` onto the store's kebab-case spelling
/// (#378). `UNSPECIFIED` — pre-field agents — and any unrecognized value
/// map to `None` so the `node_inventory.authority_mode` column keeps its
/// fail-open NULL semantics for nodes that have not reported a mode.
pub(crate) fn authority_mode_text(mode: i32) -> Option<String> {
    match proto::AuthorityMode::try_from(mode) {
        Ok(proto::AuthorityMode::Legacy) => {
            Some(chv_controlplane_store::AUTHORITY_MODE_LEGACY.into())
        }
        Ok(proto::AuthorityMode::CoreManaged) => {
            Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED.into())
        }
        Ok(proto::AuthorityMode::CoreNative) => {
            Some(chv_controlplane_store::AUTHORITY_MODE_CORE_NATIVE.into())
        }
        _ => None,
    }
}

/// Map a reported proto status onto the store enum. An unknown enum integer
/// (newer agent than this control plane, or corrupt input) persists as
/// `Unspecified`: inventory ingestion fails open, while `is_eligible()`
/// fails closed because only `Ok` is eligible.
pub(crate) fn nfs_mount_status(mode: i32) -> NfsMountStatus {
    match proto::NfsMountStatus::try_from(mode) {
        Ok(proto::NfsMountStatus::Ok) => NfsMountStatus::Ok,
        Ok(proto::NfsMountStatus::Unmounted) => NfsMountStatus::Unmounted,
        Ok(proto::NfsMountStatus::WrongFstype) => NfsMountStatus::WrongFstype,
        Ok(proto::NfsMountStatus::VersionUnsupported) => NfsMountStatus::VersionUnsupported,
        Ok(proto::NfsMountStatus::SoftMount) => NfsMountStatus::SoftMount,
        Ok(proto::NfsMountStatus::ReadOnly) => NfsMountStatus::ReadOnly,
        Ok(proto::NfsMountStatus::SparseUnsupported) => NfsMountStatus::SparseUnsupported,
        Ok(proto::NfsMountStatus::ProbeHung) => NfsMountStatus::ProbeHung,
        Ok(proto::NfsMountStatus::ProbeIo) => NfsMountStatus::ProbeIo,
        Ok(proto::NfsMountStatus::Unspecified) | Err(_) => NfsMountStatus::Unspecified,
    }
}

pub(crate) fn hugepage_probe_status(mode: i32) -> HugepageProbeStatus {
    match proto::HugepageProbeStatus::try_from(mode) {
        Ok(proto::HugepageProbeStatus::Ok) => HugepageProbeStatus::Ok,
        Ok(proto::HugepageProbeStatus::Partial) => HugepageProbeStatus::Partial,
        Ok(proto::HugepageProbeStatus::Unavailable) => HugepageProbeStatus::Unavailable,
        Ok(proto::HugepageProbeStatus::Unspecified) | Err(_) => HugepageProbeStatus::Unspecified,
    }
}

pub(crate) fn cpu_topology_probe_status(mode: i32) -> CpuTopologyProbeStatus {
    match proto::CpuTopologyProbeStatus::try_from(mode) {
        Ok(proto::CpuTopologyProbeStatus::Ok) => CpuTopologyProbeStatus::Ok,
        Ok(proto::CpuTopologyProbeStatus::Partial) => CpuTopologyProbeStatus::Partial,
        Ok(proto::CpuTopologyProbeStatus::Unavailable) => CpuTopologyProbeStatus::Unavailable,
        Ok(proto::CpuTopologyProbeStatus::Unspecified) | Err(_) => {
            CpuTopologyProbeStatus::Unspecified
        }
    }
}

/// Validate a reported `OK` CPU topology inventory and convert it to the
/// bounded store input. Any mismatch, missing/duplicate/out-of-range id,
/// incomplete offline-CPU record set, asymmetric SMT group, contradiction, or
/// oversized fact is rejected before persistence.
pub(crate) fn cpu_inventory_input_from_report(
    node_id: &NodeId,
    inventory_architecture: &str,
    reported: &proto::CpuTopologyInventory,
) -> Result<NodeCpuInventoryInput, String> {
    if reported.architecture != inventory_architecture {
        return Err(format!(
            "architecture {:?} does not match inventory architecture {:?}",
            reported.architecture, inventory_architecture
        ));
    }
    if reported.probed_unix_ms < 0 {
        return Err("probed_unix_ms must be non-negative".into());
    }
    let cpu_facts: Vec<CpuTopologyCpuFacts> = reported
        .cpus
        .iter()
        .map(|cpu| CpuTopologyCpuFacts {
            cpu_id: cpu.cpu_id,
            online: cpu.online,
            isolated: cpu.isolated,
            package_id: cpu.package_id,
            die_id: cpu.die_id,
            core_id: cpu.core_id,
            smt_siblings: cpu.smt_siblings.clone(),
        })
        .collect();
    let facts = CpuTopologyFacts {
        architecture: reported.architecture.clone(),
        probed_unix_ms: reported.probed_unix_ms,
        detail: non_empty(&reported.detail),
        possible_cpu_ids: reported.possible_cpu_ids.clone(),
        online_cpu_ids: reported.online_cpu_ids.clone(),
        offline_cpu_ids: reported.offline_cpu_ids.clone(),
        isolated_cpu_ids: reported.isolated_cpu_ids.clone(),
        cpus: cpu_facts,
    };
    validate_cpu_topology_facts(&facts)?;
    Ok(NodeCpuInventoryInput {
        node_id: node_id.clone(),
        architecture: reported.architecture.clone(),
        probed_unix_ms: reported.probed_unix_ms,
        status: CpuTopologyProbeStatus::Ok,
        detail: non_empty(&reported.detail),
        cpus: reported
            .cpus
            .iter()
            .map(|cpu| NodeCpuTopologyCpuInput {
                host_cpu: cpu.cpu_id,
                online: cpu.online,
                isolated: cpu.isolated,
                package_id: cpu.package_id,
                die_id: cpu.die_id,
                core_id: cpu.core_id,
                smt_siblings: cpu.smt_siblings.clone(),
            })
            .collect(),
    })
}

/// Clamp an absurdly-future probe timestamp (clock skew) to now. The
/// inventory report still succeeds; the original `detail` is preserved.
fn clamp_validated_unix_ms(reported_unix_ms: i64, now_ms: i64) -> i64 {
    if reported_unix_ms > now_ms.saturating_add(NFS_MOUNT_FUTURE_SKEW_MS) {
        now_ms
    } else {
        reported_unix_ms
    }
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Endpoint columns carried by a reported [`proto::NodeInventory`] (ADR-029
/// §4). `transport == None` means the agent is pre-E01 and reported no
/// advertisement: the persisted endpoint must be left untouched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReportedEndpoint {
    pub transport: Option<NodeTransport>,
    pub address: Option<String>,
    pub port: Option<u16>,
    pub advertise_addr: Option<String>,
}

/// Parse and validate the agent's endpoint advertisement.
///
/// `UNSPECIFIED` preserves any already-persisted endpoint (back-compatible
/// with pre-E01 agents). `UNIX` is the supported single-host default. `TCP`
/// is validated as a unicast IP literal with a non-zero `u16` port; the node
/// id is used as the TLS server name (ADR-029 §4).
/// Every endpoint-advertisement validation failure carries this stable
/// prefix so operators and tests can classify the refusal without parsing the
/// free-form detail (ADR-029 §4).
const NODE_ENDPOINT_INVALID_PREFIX: &str = "NODE_ENDPOINT_INVALID: ";

fn invalid_endpoint(reason: impl std::fmt::Display) -> ControlPlaneServiceError {
    ControlPlaneServiceError::InvalidArgument(format!("{NODE_ENDPOINT_INVALID_PREFIX}{reason}"))
}

pub(crate) fn reported_endpoint(
    inventory: &proto::NodeInventory,
    node_id: &NodeId,
) -> Result<ReportedEndpoint, ControlPlaneServiceError> {
    let transport = proto::AgentTransport::try_from(inventory.agent_transport).map_err(|_| {
        invalid_endpoint(format_args!(
            "agent_transport: unknown value {}",
            inventory.agent_transport
        ))
    })?;

    match transport {
        proto::AgentTransport::Unspecified => Ok(ReportedEndpoint::default()),
        proto::AgentTransport::Unix => Ok(ReportedEndpoint {
            transport: Some(NodeTransport::Unix),
            address: None,
            port: None,
            advertise_addr: None,
        }),
        proto::AgentTransport::Tcp => {
            let advertise_addr = inventory.agent_advertise_addr.trim();
            if advertise_addr.is_empty() {
                return Err(invalid_endpoint(
                    "agent_advertise_addr: must not be empty for the tcp transport",
                ));
            }
            let port = u16::try_from(inventory.agent_grpc_port).map_err(|_| {
                invalid_endpoint(format_args!(
                    "agent_grpc_port: {} is out of range (must be 1..=65535)",
                    inventory.agent_grpc_port
                ))
            })?;
            if port == 0 {
                return Err(invalid_endpoint(
                    "agent_grpc_port: must not be zero for the tcp transport",
                ));
            }

            // The node id is the TLS server name. The constructor enforces a
            // unicast IP literal, which is exactly the ADR-029 §4 rule.
            NodeEndpoint::tcp(advertise_addr, port, node_id.as_str())
                .map_err(|error| invalid_endpoint(format_args!("agent_advertise_addr: {error}")))?;

            Ok(ReportedEndpoint {
                transport: Some(NodeTransport::Tcp),
                address: Some(advertise_addr.to_string()),
                port: Some(port),
                advertise_addr: Some(advertise_addr.to_string()),
            })
        }
    }
}

#[async_trait]
impl InventoryService for InventoryServiceImplementation {
    async fn report_node_inventory(
        &self,
        request: proto::ReportNodeInventoryRequest,
        peer_addr: Option<SocketAddr>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let inventory = request
            .inventory
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing inventory".into()))?;

        let meta = request
            .meta
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))?;

        let node_id = NodeId::new(inventory.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        // Validate the endpoint advertisement before any write: an invalid TCP
        // claim must not leave a stale inventory row behind (ADR-029 §4).
        let endpoint = reported_endpoint(&inventory, &node_id)?;
        // A multi-host control plane can never reach a Unix socket. Rejecting
        // the advertisement here (before `ensure_node_record` or any inventory
        // write) keeps a relabelled single-host node from being persisted as
        // healthy-but-undialable and matches the enrollment rule (ADR-029 §1).
        if self.deployment_topology == DeploymentTopology::MultiHost
            && endpoint.transport == Some(NodeTransport::Unix)
        {
            return Err(invalid_endpoint(format_args!(
                "node {node_id} advertised unix; a multi-host control plane requires a \
                 unicast TCP agent endpoint (agent_grpc_address/agent_grpc_port/\
                 agent_advertise_addr in [agent.grpc], ADR-029 §1). Nothing was written."
            )));
        }

        // #1256 slice 3b: validate a reported OK CPU topology inventory
        // before any write. A malformed/inconsistent OK report is rejected
        // and withdraws any previously accepted CPU facts; absent/non-OK
        // reports are withdrawn after the inventory row is accepted.
        let cpu_inventory = match inventory.cpu_topology_inventory.as_ref() {
            None => None,
            Some(reported) => match cpu_topology_probe_status(reported.status) {
                CpuTopologyProbeStatus::Ok => match cpu_inventory_input_from_report(
                    &node_id,
                    &inventory.architecture,
                    reported,
                ) {
                    Ok(input) => Some(input),
                    Err(reason) => {
                        self.cpu_inventory_repo.delete(&node_id).await?;
                        return Err(ControlPlaneServiceError::InvalidArgument(format!(
                            "invalid cpu_topology_inventory: {reason}"
                        )));
                    }
                },
                CpuTopologyProbeStatus::Partial
                | CpuTopologyProbeStatus::Unavailable
                | CpuTopologyProbeStatus::Unspecified => None,
            },
        };

        let now = self.now_ms();

        self.node_repo
            .ensure_node_record(
                &node_id,
                Some(inventory.hostname.as_str()),
                Some(inventory.hostname.as_str()),
                now,
            )
            .await?;

        // Convert lists to JSONB
        let storage_classes = if inventory.storage_classes.is_empty() {
            None
        } else {
            Some(
                serde_json::to_value(&inventory.storage_classes).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize storage_classes: {}",
                        e
                    ))
                })?,
            )
        };

        let network_capabilities = if inventory.network_capabilities.is_empty() {
            None
        } else {
            Some(
                serde_json::to_value(&inventory.network_capabilities).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize network_capabilities: {}",
                        e
                    ))
                })?,
            )
        };

        let hypervisor_capabilities = if inventory.hypervisor_capabilities.is_empty() {
            None
        } else {
            Some(
                serde_json::to_value(&inventory.hypervisor_capabilities).map_err(|e| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize hypervisor_capabilities: {}",
                        e
                    ))
                })?,
            )
        };

        let labels = if inventory.labels.is_empty() {
            None
        } else {
            Some(serde_json::to_value(&inventory.labels).map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to serialize labels: {}", e))
            })?)
        };

        self.node_repo
            .upsert_inventory(&NodeInventoryInput {
                node_id: node_id.clone(),
                architecture: inventory.architecture.clone(),
                kernel_version: None,
                os_release: None,
                cpu_count: inventory.cpu_threads as i32,
                memory_bytes: inventory.memory_bytes as i64,
                disk_bytes: None,
                cloud_hypervisor_version: None,
                chv_agent_version: None,
                chv_stord_version: None,
                chv_nwd_version: None,
                host_bundle_version: None,
                inventory_status: Some(SOURCE_PERIODIC.into()),
                storage_classes,
                network_capabilities,
                labels,
                hypervisor_capabilities,
                authority_mode: authority_mode_text(inventory.authority_mode),
                legacy_copy_replay_v1: inventory.legacy_copy_replay_v1,
                agent_transport: endpoint.transport,
                agent_grpc_address: endpoint.address,
                agent_grpc_port: endpoint.port,
                agent_advertise_addr: endpoint.advertise_addr,
                reported_unix_ms: now,
            })
            .await?;

        // NFS facts are written only after the inventory row is accepted.
        // This is deliberately an ordered write, not a shared transaction:
        // an inventory failure must never let facts succeed on their own,
        // while a facts failure fails the report (the agent retries) and
        // leaves the previously accepted facts in place rather than
        // deleting them. A transaction would also couple two independent
        // authoritative rows for no rollback benefit.
        match inventory.nfs_mount.as_ref() {
            Some(facts) => {
                self.nfs_mount_repo
                    .upsert(&NfsMountInput {
                        node_id: node_id.clone(),
                        mount_path: facts.mount_path.clone(),
                        export_source: facts.export_source.clone(),
                        fsid: facts.fsid.clone(),
                        fstype: facts.fstype.clone(),
                        version: facts.version.clone(),
                        options: non_empty(&facts.options),
                        writable: facts.writable,
                        sparse_capable: facts.sparse_capable,
                        uid: facts.uid.map(i64::from),
                        gid: facts.gid.map(i64::from),
                        capacity_bytes: u64_to_i64(facts.capacity_bytes),
                        available_bytes: u64_to_i64(facts.available_bytes),
                        validated_unix_ms: clamp_validated_unix_ms(facts.validated_unix_ms, now),
                        status: nfs_mount_status(facts.status),
                        detail: non_empty(&facts.detail),
                    })
                    .await?;
            }
            // Withdrawal is a delete: stale facts must never outlive the
            // report that stopped carrying them.
            None => self.nfs_mount_repo.delete(&node_id).await?,
        }

        // Hugepage inventory facts are ordered after the inventory row too.
        // Only an accepted OK probe persists rows; absent/non-OK withdraws.
        match inventory.hugepage_inventory.as_ref() {
            Some(reported) if hugepage_probe_status(reported.status) == HugepageProbeStatus::Ok => {
                self.hugepage_inventory_repo
                    .replace(&HugepageInventoryInput {
                        node_id: node_id.clone(),
                        default_page_size_bytes: u64_to_i64(reported.default_page_size_bytes),
                        probed_unix_ms: clamp_validated_unix_ms(reported.probed_unix_ms, now),
                        status: HugepageProbeStatus::Ok,
                        detail: non_empty(&reported.detail),
                        pools: reported
                            .pools
                            .iter()
                            .map(|pool| HugepagePoolInput {
                                page_size_bytes: u64_to_i64(pool.page_size_bytes),
                                total_pages: u64_to_i64(pool.total_pages),
                                free_pages: u64_to_i64(pool.free_pages),
                                reserved_pages: u64_to_i64(pool.reserved_pages),
                                surplus_pages: u64_to_i64(pool.surplus_pages),
                            })
                            .collect(),
                    })
                    .await?;
            }
            _ => self.hugepage_inventory_repo.delete(&node_id).await?,
        }

        // #1256 slice 3b: CPU topology facts follow the same ordered-write
        // discipline. Only a validated OK report persists rows; absent,
        // non-OK, or malformed/withdrawn reports delete prior rows.
        match cpu_inventory {
            Some(input) => self.cpu_inventory_repo.replace(&input).await?,
            None => self.cpu_inventory_repo.delete(&node_id).await?,
        }

        // E09 §5.7: the migration-network proof input. Written only after the
        // inventory row is accepted, exactly like the NFS facts. Empty means
        // "not reported" and withdraws any previous address — a node without a
        // dedicated migration address must be refused for every shared
        // migration, never silently fall back to a management address.
        if inventory.migration_advertise_addr.is_empty() {
            self.migration_endpoint_repo.delete(&node_id).await?;
        } else {
            let address = inventory
                .migration_advertise_addr
                .parse::<std::net::Ipv4Addr>()
                .map_err(|_| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "invalid migration_advertise_addr {:?}: must be an IPv4 literal",
                        inventory.migration_advertise_addr
                    ))
                })?;
            self.migration_endpoint_repo
                .upsert(&MigrationEndpointInput {
                    node_id: node_id.clone(),
                    advertise_address: address,
                    // No agent-supplied timestamp on the wire: the control
                    // plane's receipt time is the freshness anchor, so a
                    // delayed report cannot look fresh forever.
                    validated_unix_ms: now,
                })
                .await?;
        }

        // ADR-056: persist only public migration identity/material metadata
        // for preflight. Withdrawal is a delete so stale material never
        // outlives the report that stopped carrying it. Never stores PEM,
        // private keys, or CSR bodies.
        match inventory.migration_tls.as_ref() {
            Some(reported) => {
                let metadata = crate::migration_tls::migration_tls_metadata_from_proto(reported);
                let json = serde_json::to_string(&metadata).map_err(|error| {
                    ControlPlaneServiceError::Internal(format!(
                        "failed to serialize migration TLS metadata: {error}"
                    ))
                })?;
                self.migration_tls_metadata_repo
                    .upsert(&node_id, &json)
                    .await?;
            }
            None => {
                self.migration_tls_metadata_repo.delete(&node_id).await?;
            }
        }

        // Re-sync the node's fabric identity (ADR-021 §5) on every periodic
        // inventory report — the agent re-reports every 30 s, so a key
        // rotation or a fabric-IP wipe converges without re-enrollment.
        // Fails closed like the rest of this handler's store writes; the
        // agent retries the report.
        if !inventory.wireguard_public_key.is_empty() {
            self.vtep_repo
                .register_fabric_identity(
                    node_id.as_str(),
                    &inventory.wireguard_public_key,
                    inventory.underlay_mtu,
                    // The inventory report carries no explicit underlay
                    // endpoint, so derive one from the transport-level peer
                    // address the control plane actually observed, pinned
                    // to the fabric WireGuard port. First registration
                    // wins at the store layer, so the endpoint derived at
                    // enrollment (or the first report) is never rotated by
                    // a later re-report. NAT / LB / proxy caveat: behind
                    // NAT this is the NAT's mapped address — usually
                    // exactly what remote peers must dial — but a NAT,
                    // load balancer, or proxy that maps the gRPC
                    // connection differently from the node's WireGuard
                    // listener yields an unreachable endpoint; in
                    // particular, a transient LB/proxy/VPN reconnection
                    // must not replace a previously-good endpoint (that
                    // is exactly what the first-registration-wins policy
                    // prevents). The fabric plan compiler surfaces
                    // unreachable peers (fail closed) instead of guessing.
                    peer_addr.map(derive_underlay_endpoint).as_deref(),
                    // Inventory reports are not audited mutations: no
                    // outbox coupling on this path (#706).
                    None,
                )
                .await?;
        }

        // #1204 B4.1: record the internal support-report fence only after the
        // whole inventory report is accepted. Every fresh report replaces the
        // prior entry (a fresh false withdraws support); CP
        // restart/absence/staleness stays fail-closed. This is in-memory only —
        // no CP durable column.
        if let Some(cache) = &self.compute_reservation_support_cache {
            cache.record_report(node_id.as_str(), inventory.compute_reservation_support, now);
        }
        if let Some(cache) = &self.live_compute_update_support_cache {
            cache.record_report(node_id.as_str(), inventory.live_compute_update_support, now);
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_INVENTORY_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn report_service_versions(
        &self,
        request: proto::ReportServiceVersionsRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let versions = request
            .versions
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing versions".into()))?;

        let meta = request
            .meta
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))?;

        let node_id = NodeId::new(versions.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let now = self.now_ms();

        self.node_repo
            .ensure_node_record(&node_id, None, None, now)
            .await?;
        // ADR-053 O2a: durably replace the node's compatibility feature
        // capability report. Empty/absent tokens withdraw any stale
        // advertisement so capability-gated admission fails closed.
        self.node_repo
            .set_feature_capabilities(&node_id, &versions.feature_capabilities, now)
            .await?;

        let components = [
            (COMPONENT_AGENT, versions.chv_agent_version),
            (COMPONENT_STORD, versions.chv_stord_version),
            (COMPONENT_NWD, versions.chv_nwd_version),
            (COMPONENT_CHV, versions.cloud_hypervisor_version),
            (COMPONENT_HOST, versions.host_bundle_version),
        ];

        for (name, version) in components {
            if !version.is_empty() {
                // The node row's `agent_version` is what the node API and
                // cluster summary display. Enrollment is otherwise its only
                // writer, so an in-place upgrade would keep showing the
                // enrollment version until the next enrollment. The agent's
                // own periodic version report is the current truth.
                //
                // The `node_inventory.chv_*_version` columns remain
                // enrollment-time values (periodic inventory sends `None`
                // and the upsert preserves them). Nothing reads those
                // columns today; if something starts to, refresh them here
                // too rather than reintroducing the same lag.
                if name == COMPONENT_AGENT {
                    self.node_repo
                        .refresh_agent_version(&node_id, &version, now)
                        .await?;
                }

                self.node_repo
                    .append_version(
                        &NodeVersionInput {
                            node_id: node_id.clone(),
                            component_name: name.into(),
                            version,
                            source: Some(SOURCE_PERIODIC.into()),
                            reported_unix_ms: now,
                        },
                        None,
                    )
                    .await?;
            }
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_VERSIONS_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }
}

#[cfg(test)]
mod reported_endpoint_tests {
    use super::*;

    fn inventory_with(
        transport: proto::AgentTransport,
        advertise_addr: &str,
        port: u32,
    ) -> proto::NodeInventory {
        proto::NodeInventory {
            node_id: "node-endpoint-validation".into(),
            agent_transport: transport as i32,
            agent_advertise_addr: advertise_addr.into(),
            agent_grpc_port: port,
            ..Default::default()
        }
    }

    fn assert_invalid(report: proto::NodeInventory, detail: &str) {
        let node_id = NodeId::new(report.node_id.clone()).unwrap();
        let error =
            reported_endpoint(&report, &node_id).expect_err("the advertisement must be refused");
        match error {
            ControlPlaneServiceError::InvalidArgument(message) => {
                assert!(
                    message.starts_with(NODE_ENDPOINT_INVALID_PREFIX),
                    "every endpoint refusal must carry the stable prefix: {message}"
                );
                assert!(
                    message.contains(detail),
                    "expected {detail:?} in {message:?}"
                );
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
    }

    #[test]
    fn unknown_transport_is_endpoint_invalid() {
        let mut report = inventory_with(proto::AgentTransport::Unix, "", 0);
        report.agent_transport = 99;
        assert_invalid(report, "agent_transport: unknown value 99");
    }

    #[test]
    fn empty_advertise_addr_is_endpoint_invalid() {
        assert_invalid(
            inventory_with(proto::AgentTransport::Tcp, "   ", 9443),
            "agent_advertise_addr: must not be empty",
        );
    }

    #[test]
    fn out_of_range_port_is_endpoint_invalid() {
        assert_invalid(
            inventory_with(proto::AgentTransport::Tcp, "192.168.10.20", 70_000),
            "agent_grpc_port: 70000 is out of range",
        );
    }

    #[test]
    fn zero_port_is_endpoint_invalid() {
        assert_invalid(
            inventory_with(proto::AgentTransport::Tcp, "192.168.10.20", 0),
            "agent_grpc_port: must not be zero",
        );
    }

    #[test]
    fn non_unicast_advertise_addr_is_endpoint_invalid() {
        assert_invalid(
            inventory_with(proto::AgentTransport::Tcp, "0.0.0.0", 9443),
            "agent_advertise_addr:",
        );
    }
}

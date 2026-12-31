use chv_config::{AgentAuthorityMode, AgentGrpcConfig};
use control_plane_node_api::control_plane_node_api as proto;
use std::path::Path;
use std::sync::{Arc, RwLock};
use tracing::{debug, warn};

use crate::stord_backend::StordBackendInfo;

/// Node fabric identity reported by nwd's `GetFabricIdentity` RPC
/// (ADR-021). An empty public key / zero MTU means "no identity yet"
/// (nwd not up or fabric disabled); the agent re-reports on the next
/// inventory cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FabricIdentity {
    pub wireguard_public_key: String,
    pub underlay_mtu: u32,
}

/// Best-effort fetch of the node's fabric identity from the local nwd
/// daemon over its UDS socket.
///
/// Never fails: when nwd is unreachable or the RPC errors (e.g. during
/// enrollment, before nwd is up), a `warn!` is emitted and the empty
/// identity is returned so callers can keep building inventory.
pub async fn fetch_fabric_identity(nwd_socket: &Path) -> FabricIdentity {
    let mut nwd = match crate::daemon_clients::NwdClient::connect(nwd_socket).await {
        Ok(nwd) => nwd,
        Err(e) => {
            warn!(
                error = %e,
                "nwd unavailable for fabric identity; reporting empty fabric identity"
            );
            return FabricIdentity::default();
        }
    };
    match nwd.get_fabric_identity().await {
        Ok((wireguard_public_key, underlay_mtu)) => FabricIdentity {
            wireguard_public_key,
            underlay_mtu,
        },
        Err(e) => {
            warn!(
                error = %e,
                "failed to fetch fabric identity from nwd; reporting empty fabric identity"
            );
            FabricIdentity::default()
        }
    }
}

pub struct InventoryReporter {
    node_id: String,
    hostname: String,
    /// #379 DP4: the node's ACTUAL stord backend class, learned from the
    /// operator's `stord.toml` via `AgentConfig.stord_config_path` —
    /// never directory probing (the pre-#379 probe reported
    /// `["localdisk"]` on LVM nodes and listed a non-existent `nfs`;
    /// design §2.5). Defaults to `local` (the supervisor-managed stord's
    /// generated config never sets `backend_type`).
    stord_backend: StordBackendInfo,
    /// #378: the agent's authority mode (a static per-process config
    /// fact), reported on every inventory so the control plane can
    /// reject volume snapshot-family requests at accept time. Follows the
    /// config default (`core-managed`, fail-closed); callers that own the
    /// configured mode override it with [`Self::with_authority_mode`].
    authority_mode: AgentAuthorityMode,
    /// The parsed `[agent.grpc]` listener declaration (ADR-029 §4). `None`
    /// means the agent serves only the Unix socket, so inventory advertises
    /// the Unix transport. Set once at construction, so every tick reports
    /// the same advertisement.
    agent_grpc: Option<AgentGrpcConfig>,
    /// The parsed `[migration] advertise_address` (E09 §5.7). `None` reports
    /// an empty string, which makes every shared-storage migration involving
    /// this node refuse with `MIGRATION_NETWORK_UNISOLATED`; the management
    /// address is never substituted.
    migration_advertise_addr: Option<std::net::Ipv4Addr>,
    /// E03 `[network]` declaration. Advertised as `vlan-access` in
    /// `network_capabilities` only when enabled, at least one uplink is
    /// declared, and the host kernel can actually realize 8021q VLAN links, so
    /// placement can schedule VLAN networks only on nodes whose nwd realizes
    /// them.
    network_features: chv_config::NetworkFeatures,
    /// Read-only probe of kernel 8021q VLAN support (#1398). Production uses
    /// [`probe_vlan_8021q_support`]; tests inject a deterministic answer so
    /// capability assertions do not depend on the CI host's kernel modules.
    vlan_support_probe: Arc<dyn Fn() -> bool + Send + Sync>,
    /// ADR-056 migration TLS identity paths for the active generation. Shared
    /// so rotation can update the paths without rebuilding the reporter;
    /// inventory reads and reports only public certificate metadata.
    migration_tls_paths: Arc<RwLock<Option<crate::migration_tls::MigrationIdentityPaths>>>,
    /// #1204 B4.1 internal support-report fence. Default false: only the
    /// production agent composition that carries reservation-aware spec,
    /// adapter, Core runtime and CH payload carriage reports true. This is
    /// not a public compatibility-matrix token and is withdrawn immediately
    /// on downgrade/absence because every inventory replaces the cached fact.
    compute_reservation_support: bool,
    /// #1204 B4.2 internal default-false live-compute update support report.
    /// Not a public compatibility-matrix token; every inventory replaces the
    /// cached admission fact and absence/false withdraws support.
    live_compute_update_support: bool,
    /// Whether this process actually serves the console/boot-log RPCs
    /// (#1348). Default false so callers cannot advertise `console.rpc-v1`
    /// without explicitly enabling a configured console service.
    console_rpc_available: bool,
    /// #1256 slice 3b internal default-off CPU topology probe gate. Production
    /// default is false and emits `cpu_topology_inventory` absent; automated
    /// tests opt in through the internal builder. No capability token is
    /// advertised by this gate.
    cpu_topology_inventory_enabled: bool,
}

impl InventoryReporter {
    pub fn new(node_id: impl Into<String>, hostname: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            hostname: hostname.into(),
            stord_backend: StordBackendInfo::default(),
            authority_mode: AgentAuthorityMode::default(),
            agent_grpc: None,
            migration_advertise_addr: None,
            network_features: chv_config::NetworkFeatures::default(),
            vlan_support_probe: Arc::new(chv_common::vlan_support::probe_vlan_8021q_support),
            migration_tls_paths: Arc::new(RwLock::new(None)),
            compute_reservation_support: false,
            live_compute_update_support: false,
            console_rpc_available: false,
            cpu_topology_inventory_enabled: false,
        }
    }

    /// Attach the migration identity paths of the active identity generation
    /// (ADR-056). Inventory reports public metadata (state, fingerprints,
    /// windows, serials, server IP SANs) only — never private keys or PEM.
    pub fn with_migration_tls_paths(
        mut self,
        paths: Option<crate::migration_tls::MigrationIdentityPaths>,
    ) -> Self {
        self.migration_tls_paths = Arc::new(RwLock::new(paths));
        self
    }

    /// Update the migration identity paths after enrollment or rotation.
    pub fn set_migration_tls_paths(
        &self,
        paths: Option<crate::migration_tls::MigrationIdentityPaths>,
    ) {
        if let Ok(mut guard) = self.migration_tls_paths.write() {
            *guard = paths;
        }
    }

    /// Set the agent's `[network]` declaration (E03). When VLAN access mode is
    /// enabled, an uplink is declared, and the kernel probe proves 8021q VLAN
    /// support, the inventory advertises `vlan-access`; otherwise it does not,
    /// so a VLAN-scoped network is never placed on a node that cannot realize
    /// it.
    pub fn with_network_features(mut self, features: chv_config::NetworkFeatures) -> Self {
        self.network_features = features;
        self
    }

    /// Override the host 8021q VLAN support probe (#1398). Production uses the
    /// read-only host probe; tests inject a deterministic result.
    pub fn with_vlan_support_probe(
        mut self,
        probe: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.vlan_support_probe = Arc::new(probe);
        self
    }

    /// Set the parsed `[migration] advertise_address` (E09 §5.7) reported to
    /// the control plane. `None` reports "not reported" (empty string).
    pub fn with_migration_advertise_addr(
        mut self,
        advertise_addr: Option<std::net::Ipv4Addr>,
    ) -> Self {
        self.migration_advertise_addr = advertise_addr;
        self
    }

    /// Set the reported stord backend info (#379 DP4) — the class the
    /// node's stord actually serves, from the same
    /// `stord_config_path`-parsed source the DP5 locator shaping uses.
    pub fn with_stord_backend(mut self, stord_backend: StordBackendInfo) -> Self {
        self.stord_backend = stord_backend;
        self
    }

    /// Set the reported authority mode from the agent's local config
    /// (#378).
    pub fn with_authority_mode(mut self, authority_mode: AgentAuthorityMode) -> Self {
        self.authority_mode = authority_mode;
        self
    }

    /// Set the parsed `[agent.grpc]` listener declaration (ADR-029 §4).
    /// Passing `None` advertises the Unix transport; passing `Some` advertises
    /// the configured unicast address and port over TCP.
    pub fn with_agent_grpc(mut self, agent_grpc: Option<AgentGrpcConfig>) -> Self {
        self.agent_grpc = agent_grpc;
        self
    }

    /// Set the internal #1204 B4.1 compute-reservation support report. Only
    /// production composition that actually carries reservation-aware spec,
    /// adapter, Core runtime and CH payload carriage may pass `true`.
    pub fn with_compute_reservation_support(mut self, supported: bool) -> Self {
        self.compute_reservation_support = supported;
        self
    }

    /// Set the internal #1204 B4.2 live-compute update support report. Only a
    /// runtime composition that actually carries the gated live seam, durable
    /// progress and CAS handling may pass `true`; production leaves this false
    /// in B4.2. Never a public capability token.
    pub fn with_live_compute_update_support(mut self, supported: bool) -> Self {
        self.live_compute_update_support = supported;
        self
    }

    /// Set whether this process actually serves console/boot-log RPCs
    /// (#1348). Only callers that install a configured `ConsoleServer` may
    /// pass `true`; the resulting inventory advertises `console.rpc-v1`.
    pub fn with_console_rpc_available(mut self, available: bool) -> Self {
        self.console_rpc_available = available;
        self
    }

    /// Enable the internal #1256 slice 3b CPU topology probe report. Default
    /// false so production inventory omits the additive field; tests use this
    /// gate to exercise the field without advertising `cpu-allocation`.
    pub fn with_cpu_topology_inventory(mut self, enabled: bool) -> Self {
        self.cpu_topology_inventory_enabled = enabled;
        self
    }

    fn probe_kvm_available() -> bool {
        std::path::Path::new("/dev/kvm").exists()
    }

    pub fn build_inventory(&self) -> proto::NodeInventory {
        self.build_inventory_with_fabric_identity(FabricIdentity::default())
    }

    /// Build inventory carrying the node's fabric identity (ADR-021).
    /// Callers obtain it via [`fetch_fabric_identity`], which is
    /// best-effort and returns the empty identity when nwd is not up.
    pub fn build_inventory_with_fabric_identity(
        &self,
        fabric: FabricIdentity,
    ) -> proto::NodeInventory {
        self.build_inventory_inner(fabric, None)
    }

    /// Build inventory carrying the cycle's NFS report (E07.1c).
    ///
    /// The report's facts are always attached when present; `nfs` is
    /// appended to `storage_classes` only when the report says the mount
    /// qualifies *and* this node's stord backend is the file backend that
    /// can serve it. A `None` report (feature disabled) reports no facts,
    /// so the control plane deletes any persisted row.
    pub fn build_inventory_with_nfs_and_fabric_identity(
        &self,
        fabric: FabricIdentity,
        nfs_report: Option<&crate::nfs_advertisement::NfsInventoryReport>,
    ) -> proto::NodeInventory {
        self.build_inventory_inner(fabric, nfs_report)
    }

    fn build_inventory_inner(
        &self,
        fabric: FabricIdentity,
        nfs_report: Option<&crate::nfs_advertisement::NfsInventoryReport>,
    ) -> proto::NodeInventory {
        let mut hypervisor_capabilities = Vec::new();
        if Self::probe_kvm_available() {
            hypervisor_capabilities.push("kvm".to_string());
        }

        let mut storage_classes = self.stord_backend.offered_storage_classes();
        let nfs_mount = nfs_report.map(|report| {
            if report.advertise_class && !storage_classes.iter().any(|class| class == "nfs") {
                storage_classes.push("nfs".to_string());
            }
            crate::nfs_advertisement::to_proto_facts(&report.facts)
        });

        // ADR-029 §4: advertise the parsed listener declaration verbatim. The
        // endpoint is never derived from the node id or socket path.
        let (agent_transport, agent_advertise_addr, agent_grpc_port) = match &self.agent_grpc {
            Some(grpc) => (
                proto::AgentTransport::Tcp,
                grpc.advertise_addr.to_string(),
                u32::from(grpc.port),
            ),
            None => (proto::AgentTransport::Unix, String::new(), 0),
        };

        // A node always realizes ordinary bridge networks (nwd has done so
        // since before E03), so advertise that truthfully instead of leaving
        // placement to guess. `vlan-access` is advertised only when the
        // operator both enabled the gate, declared at least one uplink, AND
        // the host kernel can actually create 8021q VLAN links (#1398): with
        // no uplink nwd has nowhere to realize a VLAN network, and without
        // 8021q `ip link add ... type vlan` fails with "Unknown device type",
        // so advertising the class would let placement schedule it and fail
        // after commit. A declared uplink also advertises its name so the
        // control plane can refuse a network that names an uplink this node
        // does not have.
        let mut network_capabilities = vec!["bridge".to_string()];
        let vlan_declared =
            self.network_features.vlan.enabled && !self.network_features.uplinks.is_empty();
        let vlan_supported = vlan_declared && (self.vlan_support_probe)();
        if vlan_declared && !vlan_supported {
            debug!(
                "network.vlan is enabled with declared uplinks but host 8021q VLAN support \
                 could not be proven; withholding vlan-access capability"
            );
        }
        if vlan_supported {
            network_capabilities.push("vlan-access".to_string());
            for uplink in &self.network_features.uplinks {
                network_capabilities.push(format!("vlan-uplink:{}", uplink.name.trim()));
            }
            // Declared uplink MTUs are the node's authoritative migration
            // fact (ADR-032 §7): preflight compares them against every
            // migratable network's MTU. Only declared values are advertised;
            // an undeclared MTU is never guessed.
            for uplink in &self.network_features.uplinks {
                if let Some(mtu) = uplink.mtu {
                    network_capabilities
                        .push(format!("vlan-uplink:{}:mtu={mtu}", uplink.name.trim()));
                }
            }
        }

        let migration_tls = {
            let guard = self.migration_tls_paths.read().ok();
            let paths = guard.as_deref().and_then(|paths| paths.as_ref());
            let inspection = match paths {
                Some(paths) => crate::migration_tls::inspect_migration_tls_paths(
                    paths,
                    &self.node_id,
                    chv_common::now_unix_ms(),
                ),
                None => crate::migration_tls::missing_migration_tls_inspection(
                    "no migration TLS identity generation is recorded",
                ),
            };
            Some(crate::migration_tls::migration_tls_metadata_to_proto(
                inspection.status,
                &inspection.metadata,
            ))
        };

        proto::NodeInventory {
            node_id: self.node_id.clone(),
            hostname: self.hostname.clone(),
            architecture: std::env::consts::ARCH.to_string(),
            cpu_threads: std::thread::available_parallelism()
                .map(|n| n.get() as u64)
                .unwrap_or(0),
            memory_bytes: probe_memory_bytes(),
            // #379 DP4: the node's actual backend class (the stord
            // `backend_type` vocabulary — `local`/`iscsi`/`ceph`/`lvm`),
            // from the parsed stord config. The pre-#379 directory probe
            // is gone: it reported "localdisk" on LVM nodes and invented
            // an "nfs" class no stord backend serves.
            storage_classes,
            network_capabilities,
            labels: std::collections::HashMap::new(),
            hypervisor_capabilities,
            vtep_ip: "".to_string(),
            wireguard_public_key: fabric.wireguard_public_key,
            underlay_mtu: fabric.underlay_mtu,
            authority_mode: authority_mode_proto(self.authority_mode.clone()).into(),
            agent_transport: agent_transport as i32,
            agent_advertise_addr,
            agent_grpc_port,
            nfs_mount,
            migration_advertise_addr: self
                .migration_advertise_addr
                .map(|addr| addr.to_string())
                .unwrap_or_default(),
            // #959 / #1050 row 10: the legacy-copy replay fence and
            // supervised legacy-copy lane are compatibility-only for explicit
            // `legacy` authority. Core-managed/core-native nodes execute copy
            // operations through the Core journal and must not advertise the
            // legacy lane capability, so a mixed-version control plane cannot
            // route their copies through legacy replay.
            legacy_copy_replay_v1: matches!(self.authority_mode, AgentAuthorityMode::Legacy),
            migration_tls,
            hugepage_inventory: Some(probe_hugepage_inventory()),
            compute_reservation_support: self.compute_reservation_support,
            live_compute_update_support: self.live_compute_update_support,
            cpu_topology_inventory: if self.cpu_topology_inventory_enabled {
                Some(crate::cpu_topology::probe_cpu_topology_inventory())
            } else {
                None
            },
        }
    }

    pub fn build_versions(&self) -> proto::ServiceVersions {
        // Compatibility-matrix v1 §3.1/§3.3: absence of `live-migration` is a
        // refusal, never a silent downgrade. Only Core-managed/core-native
        // agents serve the Core migration lane; explicit `legacy` authority
        // advertises no migration token so a CP that understands shared mode
        // refuses dispatch instead of falling back to legacy pause-first.
        // The console/boot-log gRPC `ConsoleService` is served by the shared
        // agent listener (#1348) only when this process actually installed
        // console trust. Advertising the token lets the control-plane BFF
        // route remote consoles and boot logs over the existing mTLS/UDS
        // listener; disabled/untrusted agents must not advertise it and old
        // agents without the token fail closed instead of falling back to a
        // node console port.
        let mut feature_capabilities = Vec::new();
        if self.console_rpc_available {
            feature_capabilities
                .push(chv_common::console_ticket::CONSOLE_RPC_CAPABILITY.to_string());
        }
        if matches!(
            self.authority_mode,
            AgentAuthorityMode::CoreManaged | AgentAuthorityMode::CoreNative
        ) {
            feature_capabilities.extend([
                "live-migration".to_string(),
                "live-migration.shared-storage".to_string(),
                chv_common::migration_tls::MIGRATION_TLS_CAPABILITY.to_string(),
                chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY.to_string(),
            ]);
        }
        proto::ServiceVersions {
            node_id: self.node_id.clone(),
            chv_agent_version: env!("CARGO_PKG_VERSION").to_string(),
            chv_stord_version: "".to_string(),
            chv_nwd_version: "".to_string(),
            cloud_hypervisor_version: "".to_string(),
            host_bundle_version: "".to_string(),
            feature_capabilities,
        }
    }
}

/// Map the agent config's authority mode onto the inventory proto enum
/// (#378). The control plane persists the reported mode on the node's
/// inventory row and uses it for accept-time policy checks.
fn authority_mode_proto(mode: AgentAuthorityMode) -> proto::AuthorityMode {
    match mode {
        AgentAuthorityMode::Legacy => proto::AuthorityMode::Legacy,
        AgentAuthorityMode::CoreManaged => proto::AuthorityMode::CoreManaged,
        AgentAuthorityMode::CoreNative => proto::AuthorityMode::CoreNative,
    }
}

fn parse_meminfo_total(content: &str) -> u64 {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let rest = rest.trim();
            if let Some(kb_str) = rest.strip_suffix("kB") {
                if let Ok(kb) = kb_str.trim().parse::<u64>() {
                    return kb * 1024;
                }
            }
        }
    }
    0
}

fn probe_memory_bytes() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .map(|c| parse_meminfo_total(&c))
        .unwrap_or(0)
}

/// Strictly parse an unsigned decimal sysfs integer: ASCII digits only,
/// optionally followed by a single trailing newline. Signs, whitespace,
/// suffixes, and empty content are malformed.
fn parse_strict_decimal_u64(content: &str) -> Result<u64, String> {
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "expected strict decimal integer, got {:?}",
            content
        ));
    }
    trimmed
        .parse::<u64>()
        .map_err(|error| format!("decimal integer out of range: {error}"))
}

fn parse_meminfo_hugepagesize(content: &str) -> Option<u64> {
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Hugepagesize:") {
            let rest = rest.trim();
            if let Some(kb_str) = rest.strip_suffix("kB") {
                let kb_str = kb_str.trim();
                if kb_str.is_empty() || !kb_str.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let kb = kb_str.parse::<u64>().ok()?;
                return kb.checked_mul(1024);
            }
            return None;
        }
    }
    None
}

/// Pure parser for `/sys/kernel/mm/hugepages` plus `/proc/meminfo`
/// `Hugepagesize`. Directory presence proves kernel support even when
/// `nr_hugepages=0`; any unreadable/malformed fact makes the probe non-OK
/// and never fabricates a pool.
pub fn parse_hugepage_inventory(
    sysfs_root: &Path,
    meminfo_path: &Path,
    probed_unix_ms: i64,
) -> proto::HugepageInventory {
    use std::fmt::Write as _;

    let mut detail = String::new();
    let mut status = proto::HugepageProbeStatus::Ok;
    let mut pools = Vec::new();
    let degraded = |detail: &mut String, message: String| {
        if !detail.is_empty() {
            detail.push_str("; ");
        }
        let _ = write!(detail, "{message}");
    };

    match std::fs::read_dir(sysfs_root) {
        Ok(entries) => {
            let mut pool_dirs: Vec<(u64, std::path::PathBuf)> = Vec::new();
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        status = proto::HugepageProbeStatus::Partial;
                        degraded(
                            &mut detail,
                            format!("hugepages directory entry unreadable: {error}"),
                        );
                        continue;
                    }
                };
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let Some(kb) = name
                    .strip_prefix("hugepages-")
                    .and_then(|rest| rest.strip_suffix("kB"))
                else {
                    continue;
                };
                if kb.is_empty() || !kb.bytes().all(|b| b.is_ascii_digit()) {
                    status = proto::HugepageProbeStatus::Partial;
                    degraded(
                        &mut detail,
                        format!("malformed hugepage hstate directory {name:?}"),
                    );
                    continue;
                }
                let Ok(kb) = kb.parse::<u64>() else {
                    status = proto::HugepageProbeStatus::Partial;
                    degraded(
                        &mut detail,
                        format!("hugepage hstate size out of range in {name:?}"),
                    );
                    continue;
                };
                let Some(size_bytes) = kb.checked_mul(1024) else {
                    status = proto::HugepageProbeStatus::Partial;
                    degraded(
                        &mut detail,
                        format!("hugepage hstate byte size overflow in {name:?}"),
                    );
                    continue;
                };
                if kb == 0 || !entry.path().is_dir() {
                    status = proto::HugepageProbeStatus::Partial;
                    degraded(
                        &mut detail,
                        format!("invalid hugepage hstate entry {name:?}"),
                    );
                    continue;
                }
                if pool_dirs
                    .iter()
                    .any(|(existing, _)| *existing == size_bytes)
                {
                    status = proto::HugepageProbeStatus::Partial;
                    degraded(
                        &mut detail,
                        format!("duplicate hugepage hstate {size_bytes} bytes"),
                    );
                    continue;
                }
                pool_dirs.push((size_bytes, entry.path()));
            }
            pool_dirs.sort_by_key(|(size, _)| *size);
            for (size_bytes, dir) in pool_dirs {
                let mut fields = [0u64; 4];
                let mut pool_ok = true;
                for (index, name) in [
                    "nr_hugepages",
                    "free_hugepages",
                    "resv_hugepages",
                    "surplus_hugepages",
                ]
                .into_iter()
                .enumerate()
                {
                    let path = dir.join(name);
                    match std::fs::read_to_string(&path)
                        .map_err(|error| format!("{} unreadable: {error}", path.display()))
                        .and_then(|content| parse_strict_decimal_u64(&content))
                    {
                        Ok(value) => fields[index] = value,
                        Err(error) => {
                            pool_ok = false;
                            status = proto::HugepageProbeStatus::Partial;
                            degraded(
                                &mut detail,
                                format!("hugepage pool {size_bytes} bytes {error}"),
                            );
                        }
                    }
                }
                if pool_ok {
                    pools.push(proto::HugepagePool {
                        page_size_bytes: size_bytes,
                        total_pages: fields[0],
                        free_pages: fields[1],
                        reserved_pages: fields[2],
                        surplus_pages: fields[3],
                    });
                }
            }
        }
        Err(error) => {
            status = proto::HugepageProbeStatus::Unavailable;
            degraded(
                &mut detail,
                format!(
                    "hugepages sysfs {} unreadable: {error}",
                    sysfs_root.display()
                ),
            );
        }
    }

    let default_page_size_bytes = match std::fs::read_to_string(meminfo_path) {
        Ok(content) => match parse_meminfo_hugepagesize(&content) {
            Some(size) if pools.iter().any(|pool| pool.page_size_bytes == size) => size,
            Some(size) => {
                if status != proto::HugepageProbeStatus::Unavailable {
                    status = proto::HugepageProbeStatus::Partial;
                }
                degraded(
                    &mut detail,
                    format!(
                        "meminfo Hugepagesize {size} bytes does not match any reported hugepage pool"
                    ),
                );
                0
            }
            None => {
                if status != proto::HugepageProbeStatus::Unavailable {
                    status = proto::HugepageProbeStatus::Partial;
                }
                degraded(
                    &mut detail,
                    format!(
                        "{} Hugepagesize missing or malformed; default hugepage size unknown",
                        meminfo_path.display()
                    ),
                );
                0
            }
        },
        Err(error) => {
            if status != proto::HugepageProbeStatus::Unavailable {
                status = proto::HugepageProbeStatus::Partial;
            }
            degraded(
                &mut detail,
                format!(
                    "{} unreadable: {error}; default hugepage size unknown",
                    meminfo_path.display()
                ),
            );
            0
        }
    };

    proto::HugepageInventory {
        pools,
        default_page_size_bytes,
        probed_unix_ms,
        status: status as i32,
        detail,
    }
}

fn probe_hugepage_inventory() -> proto::HugepageInventory {
    parse_hugepage_inventory(
        Path::new("/sys/kernel/mm/hugepages"),
        Path::new("/proc/meminfo"),
        chv_common::now_unix_ms(),
    )
}

/// Snapshot the live host hugepage inventory in the transport-neutral Core
/// admission shape. Any probe degradation is preserved as a non-OK status so
/// Core admission fails closed instead of fabricating capacity.
pub fn probe_core_hugepage_snapshot() -> cellhv_core_operations::HugePageHostSnapshot {
    core_hugepage_snapshot_from_proto(&probe_hugepage_inventory())
}

/// Convert the proto wire inventory into the neutral Core admission snapshot.
pub fn core_hugepage_snapshot_from_proto(
    inventory: &proto::HugepageInventory,
) -> cellhv_core_operations::HugePageHostSnapshot {
    use cellhv_core_operations::{HugePagePoolSnapshot, HugePageProbeStatus};
    let status = match proto::HugepageProbeStatus::try_from(inventory.status) {
        Ok(proto::HugepageProbeStatus::Ok) => HugePageProbeStatus::Ok,
        Ok(proto::HugepageProbeStatus::Partial) => HugePageProbeStatus::Partial,
        _ => HugePageProbeStatus::Unavailable,
    };
    let probed_unix_ms = u64::try_from(inventory.probed_unix_ms).unwrap_or(0);
    let detail = if inventory.detail.trim().is_empty() {
        None
    } else {
        Some(inventory.detail.clone())
    };
    cellhv_core_operations::HugePageHostSnapshot {
        status,
        default_page_size_bytes: inventory.default_page_size_bytes,
        probed_unix_ms,
        pools: inventory
            .pools
            .iter()
            .map(|pool| HugePagePoolSnapshot {
                page_size_bytes: pool.page_size_bytes,
                total_pages: pool.total_pages,
                free_pages: pool.free_pages,
                reserved_pages: pool.reserved_pages,
                surplus_pages: pool.surplus_pages,
            })
            .collect(),
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn node_inventory_cpu_topology_round_trips_and_old_bytes_omit_field() {
        use prost::Message;

        let inventory = proto::CpuTopologyInventory {
            status: proto::CpuTopologyProbeStatus::Ok as i32,
            architecture: "x86_64".into(),
            probed_unix_ms: 42,
            detail: String::new(),
            possible_cpu_ids: vec![0, 1],
            online_cpu_ids: vec![0],
            offline_cpu_ids: vec![1],
            isolated_cpu_ids: vec![],
            cpus: vec![
                proto::CpuTopologyCpu {
                    cpu_id: 0,
                    online: true,
                    isolated: false,
                    package_id: 0,
                    die_id: Some(0),
                    core_id: 0,
                    smt_siblings: vec![0, 1],
                },
                proto::CpuTopologyCpu {
                    cpu_id: 1,
                    online: false,
                    isolated: false,
                    package_id: 0,
                    die_id: Some(0),
                    core_id: 0,
                    smt_siblings: vec![0, 1],
                },
            ],
        };
        let mut report = InventoryReporter::new("node-rt", "host-rt").build_inventory();
        report.cpu_topology_inventory = Some(inventory.clone());
        let encoded = report.encode_to_vec();
        let decoded = proto::NodeInventory::decode(encoded.as_slice()).unwrap();
        assert_eq!(decoded.cpu_topology_inventory, Some(inventory));

        // Old/absent-field bytes decode with the additive field absent; a
        // default production report emits it absent as well.
        let old = proto::NodeInventory::decode([].as_slice()).unwrap();
        assert!(old.cpu_topology_inventory.is_none());
        assert!(InventoryReporter::new("node-rt", "host-rt")
            .build_inventory()
            .cpu_topology_inventory
            .is_none());
    }

    #[test]
    fn inventory_has_node_id() {
        let reporter = InventoryReporter::new("node-abc", "host-1");
        let inventory = reporter.build_inventory();
        assert_eq!(inventory.node_id, "node-abc");
        assert_eq!(inventory.hostname, "host-1");
    }

    #[test]
    fn inventory_advertises_the_configured_grpc_listener() {
        let reporter =
            InventoryReporter::new("node-abc", "host-1").with_agent_grpc(Some(AgentGrpcConfig {
                bind: "0.0.0.0:9443".parse().expect("bind"),
                advertise_addr: "192.168.10.20".parse().expect("advertise"),
                port: 9443,
                allow_wildcard_bind: true,
                client_ca_path: "/etc/chv/tls/control-plane-client-ca.crt".into(),
                cert_path: None,
                key_path: None,
                allowed_client_identity: "chv-controlplane-client".to_string(),
            }));
        let inventory = reporter.build_inventory();
        assert_eq!(inventory.agent_transport, proto::AgentTransport::Tcp as i32);
        assert_eq!(inventory.agent_advertise_addr, "192.168.10.20");
        assert_eq!(inventory.agent_grpc_port, 9443);
    }

    #[test]
    fn inventory_advertises_unix_without_a_grpc_listener() {
        let reporter = InventoryReporter::new("node-abc", "host-1");
        let inventory = reporter.build_inventory();
        assert_eq!(
            inventory.agent_transport,
            proto::AgentTransport::Unix as i32
        );
        assert_eq!(inventory.agent_advertise_addr, "");
        assert_eq!(inventory.agent_grpc_port, 0);
    }

    #[test]
    fn inventory_reports_the_migration_advertise_address_verbatim() {
        // E09 §5.7: absent means an empty proof input (every shared
        // migration is refused); a configured literal is reported unchanged.
        let unset = InventoryReporter::new("node-abc", "host-1").build_inventory();
        assert_eq!(unset.migration_advertise_addr, "");

        let reporter = InventoryReporter::new("node-abc", "host-1")
            .with_migration_advertise_addr(Some("10.44.0.11".parse().unwrap()));
        assert_eq!(
            reporter.build_inventory().migration_advertise_addr,
            "10.44.0.11"
        );
    }

    #[test]
    fn inventory_reports_legacy_copy_replay_capability() {
        // #959 / #1050 row 10: only an explicit legacy-authority agent
        // advertises the legacy-copy replay fence capability. Core-managed and
        // core-native nodes execute copy operations through the Core journal
        // and must never advertise the legacy lane, so a mixed-version control
        // plane cannot route their copies through legacy replay.
        assert!(
            InventoryReporter::new("n", "h")
                .with_authority_mode(AgentAuthorityMode::Legacy)
                .build_inventory()
                .legacy_copy_replay_v1
        );
        for mode in [
            AgentAuthorityMode::CoreManaged,
            AgentAuthorityMode::CoreNative,
        ] {
            assert!(
                !InventoryReporter::new("n", "h")
                    .with_authority_mode(mode.clone())
                    .build_inventory()
                    .legacy_copy_replay_v1,
                "{mode:?} must not advertise legacy_copy_replay_v1"
            );
        }
    }

    #[test]
    fn inventory_advertises_live_migration_capabilities_only_for_core_modes() {
        // Compatibility-matrix v1 §3.1/§3.3: `live-migration` alone does not
        // imply `live-migration.shared-storage`, so Core modes advertise both
        // tokens explicitly. Explicit legacy advertises neither token, making
        // shared-storage dispatch refuse as FEATURE_UNAVAILABLE instead of
        // silently falling back to the legacy pause-first lane.
        for mode in [
            AgentAuthorityMode::CoreManaged,
            AgentAuthorityMode::CoreNative,
        ] {
            let versions = InventoryReporter::new("n", "h")
                .with_authority_mode(mode.clone())
                .with_console_rpc_available(true)
                .build_versions();
            assert_eq!(
                versions.feature_capabilities,
                vec![
                    chv_common::console_ticket::CONSOLE_RPC_CAPABILITY.to_string(),
                    "live-migration".to_string(),
                    "live-migration.shared-storage".to_string(),
                    chv_common::migration_tls::MIGRATION_TLS_CAPABILITY.to_string(),
                    chv_common::hypervisor::HUGE_PAGE_ACCOUNTING_CAPABILITY.to_string(),
                ],
                "{mode:?} must advertise both migration tokens and the TLS capability"
            );
        }
        assert_eq!(
            InventoryReporter::new("n", "h")
                .with_authority_mode(AgentAuthorityMode::Legacy)
                .with_console_rpc_available(true)
                .build_versions()
                .feature_capabilities,
            vec![chv_common::console_ticket::CONSOLE_RPC_CAPABILITY.to_string()],
            "legacy mode must advertise only the shared console RPC capability"
        );
    }

    #[test]
    fn inventory_advertises_console_rpc_only_when_console_service_is_available() {
        for mode in [
            AgentAuthorityMode::Legacy,
            AgentAuthorityMode::CoreManaged,
            AgentAuthorityMode::CoreNative,
        ] {
            let unavailable = InventoryReporter::new("n", "h")
                .with_authority_mode(mode.clone())
                .build_versions();
            assert!(
                unavailable
                    .feature_capabilities
                    .iter()
                    .all(|token| token != chv_common::console_ticket::CONSOLE_RPC_CAPABILITY),
                "{mode:?} must not advertise console.rpc-v1 when the console service is unavailable"
            );

            let available = InventoryReporter::new("n", "h")
                .with_authority_mode(mode.clone())
                .with_console_rpc_available(true)
                .build_versions();
            assert_eq!(
                available
                    .feature_capabilities
                    .iter()
                    .filter(|token| *token == chv_common::console_ticket::CONSOLE_RPC_CAPABILITY)
                    .count(),
                1,
                "{mode:?} must advertise console.rpc-v1 exactly once when the service is installed"
            );
        }
    }

    #[test]
    fn inventory_reports_authority_mode_from_config() {
        // #378: the agent reports its authority mode (a static per-process
        // config fact) on every inventory so the CP can reject the volume
        // snapshot family at accept time. Default construction now follows
        // the fail-closed config default (core-managed); legacy is explicit.
        assert_eq!(
            InventoryReporter::new("n", "h")
                .build_inventory()
                .authority_mode,
            proto::AuthorityMode::CoreManaged as i32
        );
        for (mode, expected) in [
            (AgentAuthorityMode::Legacy, proto::AuthorityMode::Legacy),
            (
                AgentAuthorityMode::CoreManaged,
                proto::AuthorityMode::CoreManaged,
            ),
            (
                AgentAuthorityMode::CoreNative,
                proto::AuthorityMode::CoreNative,
            ),
        ] {
            let reporter = InventoryReporter::new("n", "h").with_authority_mode(mode.clone());
            assert_eq!(
                reporter.build_inventory().authority_mode,
                expected as i32,
                "config mode {mode:?} must be reported verbatim"
            );
        }
    }

    #[test]
    fn storage_classes_default_to_the_local_backend() {
        // #379 DP4: with no stord backend info, the node reports exactly
        // ["local"] — the supervisor-managed stord's backend. This is the
        // truthful replacement for the pre-#379 directory probe (which
        // reported whatever subdirectories existed under storage_base_dir,
        // inventing classes no stord backend serves).
        let reporter = InventoryReporter::new("n", "h");
        let inventory = reporter.build_inventory();
        assert_eq!(inventory.storage_classes, vec!["local"]);
    }

    #[test]
    fn storage_classes_report_the_configured_stord_backend() {
        // #379 DP4: an LVM node reports exactly ["lvm"] — the daemon's
        // single backend, never a probed directory list.
        let reporter = InventoryReporter::new("n", "h").with_stord_backend(StordBackendInfo {
            backend_class: "lvm".to_string(),
            lvm_volume_group: Some("vg-0".to_string()),
        });
        let inventory = reporter.build_inventory();
        assert_eq!(inventory.storage_classes, vec!["lvm"]);
    }

    fn vlan_features(enabled: bool, with_uplinks: bool) -> chv_config::NetworkFeatures {
        use chv_config::{FeatureGate, NetworkFeatures, NetworkUplinkConfig};

        NetworkFeatures {
            vlan: FeatureGate { enabled },
            uplinks: if with_uplinks {
                vec![
                    NetworkUplinkConfig {
                        name: "bond0".to_string(),
                        roles: vec!["tenant".to_string()],
                        mtu: Some(9000),
                    },
                    NetworkUplinkConfig {
                        name: "eno2".to_string(),
                        roles: vec!["migration".to_string()],
                        mtu: None,
                    },
                ]
            } else {
                vec![]
            },
            default_uplink: None,
            reserved_interfaces: Vec::new(),
        }
    }

    #[test]
    fn network_capabilities_advertise_vlan_access_and_declared_uplink_mtus() {
        // A node always realizes bridge networks; access-mode is fail-closed
        // until the operator enables it.
        let off = InventoryReporter::new("n", "h")
            .with_vlan_support_probe(|| true)
            .build_inventory();
        assert_eq!(off.network_capabilities, vec!["bridge"]);

        // Gate on but no declared uplinks: access-mode is NOT advertised.
        // nwd has nowhere to realize a VLAN network, so advertising the class
        // would let placement schedule it and fail after commit (E03 M2).
        let on = InventoryReporter::new("n", "h")
            .with_network_features(vlan_features(true, false))
            .with_vlan_support_probe(|| true)
            .build_inventory();
        assert_eq!(on.network_capabilities, vec!["bridge"]);

        // Declared MTUs are advertised verbatim; an undeclared uplink MTU is
        // never invented (migration preflight fails closed on a missing fact).
        let advertised = InventoryReporter::new("n", "h")
            .with_network_features(vlan_features(true, true))
            .with_vlan_support_probe(|| true)
            .build_inventory();
        assert_eq!(
            advertised.network_capabilities,
            vec![
                "bridge",
                "vlan-access",
                "vlan-uplink:bond0",
                "vlan-uplink:eno2",
                "vlan-uplink:bond0:mtu=9000"
            ]
        );
    }

    #[test]
    fn network_capabilities_withhold_vlan_when_8021q_support_is_unproven() {
        // #1398: enabled gate + declared uplinks is not enough when the host
        // cannot create 8021q VLAN links; fail closed to bridge only.
        let unsupported = InventoryReporter::new("n", "h")
            .with_network_features(vlan_features(true, true))
            .with_vlan_support_probe(|| false)
            .build_inventory();
        assert_eq!(unsupported.network_capabilities, vec!["bridge"]);

        // Disabled gate stays bridge-only even when the kernel supports VLANs.
        let disabled = InventoryReporter::new("n", "h")
            .with_network_features(vlan_features(false, true))
            .with_vlan_support_probe(|| true)
            .build_inventory();
        assert_eq!(disabled.network_capabilities, vec!["bridge"]);
    }

    #[test]
    fn cpu_threads_is_nonzero() {
        let reporter = InventoryReporter::new("node-x", "host-x");
        let inventory = reporter.build_inventory();
        assert!(
            inventory.cpu_threads > 0,
            "cpu_threads should be > 0 on any real machine"
        );
    }

    #[test]
    fn probe_memory_bytes_format() {
        let mock_meminfo = "MemTotal:       16384000 kB\nMemFree:         8000000 kB\n";
        let bytes = parse_meminfo_total(mock_meminfo);
        assert_eq!(bytes, 16384000 * 1024);
    }

    #[test]
    fn probe_memory_bytes_missing_entry_returns_zero() {
        let mock_meminfo = "MemFree:         8000000 kB\nSwapTotal:       2048000 kB\n";
        let bytes = parse_meminfo_total(mock_meminfo);
        assert_eq!(bytes, 0);
    }

    #[test]
    fn inventory_defaults_to_empty_fabric_identity() {
        let reporter = InventoryReporter::new("node-abc", "host-1");
        let inventory = reporter.build_inventory();
        assert_eq!(inventory.wireguard_public_key, "");
        assert_eq!(inventory.underlay_mtu, 0);
        assert_eq!(inventory.vtep_ip, "");
    }

    #[test]
    fn inventory_carries_fabric_identity() {
        let reporter = InventoryReporter::new("node-abc", "host-1");
        let inventory = reporter.build_inventory_with_fabric_identity(FabricIdentity {
            wireguard_public_key: "pub-key-1".to_string(),
            underlay_mtu: 1500,
        });
        assert_eq!(inventory.wireguard_public_key, "pub-key-1");
        assert_eq!(inventory.underlay_mtu, 1500);
    }

    /// Best-effort contract: an unreachable nwd socket (e.g. during
    /// enrollment, before nwd is up) yields the empty identity instead of
    /// an error, so inventory construction never fails because of nwd.
    #[tokio::test]
    async fn fetch_fabric_identity_unreachable_nwd_returns_empty() {
        let dir = tempdir().unwrap();
        let identity = fetch_fabric_identity(&dir.path().join("no-such-nwd.sock")).await;
        assert_eq!(identity, FabricIdentity::default());
        assert_eq!(identity.wireguard_public_key, "");
        assert_eq!(identity.underlay_mtu, 0);
    }

    /// Best-effort contract: an nwd that answers the identity RPC with an
    /// in-band error (e.g. fabric disabled) also yields the empty identity.
    #[tokio::test]
    async fn fetch_fabric_identity_nwd_error_returns_empty() {
        use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

        let dir = tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        let service = MockFabricNwd {
            calls: std::sync::Arc::new(FabricNwdCalls::default()),
            public_key: String::new(),
            underlay_mtu: 0,
            identity_error: true,
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let identity = fetch_fabric_identity(&socket).await;
        assert_eq!(identity, FabricIdentity::default());
    }

    /// End-to-end identity reporting: a reachable nwd serving
    /// GetFabricIdentity populates the inventory fabric fields.
    #[tokio::test]
    async fn fetch_fabric_identity_populates_inventory_fields() {
        use crate::daemon_clients::fabric_test_support::{FabricNwdCalls, MockFabricNwd};

        let dir = tempdir().unwrap();
        let socket = dir.path().join("nwd.sock");

        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        let service = MockFabricNwd {
            calls: std::sync::Arc::new(FabricNwdCalls::default()),
            public_key: "wg-pub-key-1".to_string(),
            underlay_mtu: 1500,
            identity_error: false,
        };
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(
                    chv_nwd_api::chv_nwd_api::network_service_server::NetworkServiceServer::new(
                        service,
                    ),
                )
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .ok();
        });

        let identity = fetch_fabric_identity(&socket).await;
        assert_eq!(identity.wireguard_public_key, "wg-pub-key-1");
        assert_eq!(identity.underlay_mtu, 1500);

        let reporter = InventoryReporter::new("node-abc", "host-1");
        let inventory = reporter.build_inventory_with_fabric_identity(identity);
        assert_eq!(inventory.wireguard_public_key, "wg-pub-key-1");
        assert_eq!(inventory.underlay_mtu, 1500);
    }

    fn nfs_report(advertise_class: bool) -> crate::nfs_advertisement::NfsInventoryReport {
        crate::nfs_advertisement::NfsInventoryReport {
            facts: crate::nfs_mount::NfsMountFacts {
                mount_path: "/mnt/chv-shared".to_string(),
                validated_unix_ms: 1_700_000_000_000,
                ..crate::nfs_mount::NfsMountFacts::default()
            },
            advertise_class,
        }
    }

    #[test]
    fn inventory_without_report_reports_no_nfs_facts_or_class() {
        let reporter = InventoryReporter::new("n", "h");
        let inventory =
            reporter.build_inventory_with_nfs_and_fabric_identity(FabricIdentity::default(), None);
        assert_eq!(inventory.storage_classes, vec!["local"]);
        assert!(inventory.nfs_mount.is_none());
    }

    #[test]
    fn inventory_with_eligible_report_advertises_local_and_nfs() {
        let reporter = InventoryReporter::new("n", "h");
        let report = nfs_report(true);
        let inventory = reporter
            .build_inventory_with_nfs_and_fabric_identity(FabricIdentity::default(), Some(&report));
        assert_eq!(inventory.storage_classes, vec!["local", "nfs"]);
        let facts = inventory.nfs_mount.expect("facts must be reported");
        assert_eq!(facts.mount_path, "/mnt/chv-shared");
        assert_eq!(facts.validated_unix_ms, 1_700_000_000_000);
    }

    #[test]
    fn inventory_with_ineligible_report_reports_facts_without_class() {
        let reporter = InventoryReporter::new("n", "h");
        let report = nfs_report(false);
        let inventory = reporter
            .build_inventory_with_nfs_and_fabric_identity(FabricIdentity::default(), Some(&report));
        assert_eq!(inventory.storage_classes, vec!["local"]);
        assert!(inventory.nfs_mount.is_some(), "facts are still reported");
    }

    #[test]
    fn inventory_never_duplicates_nfs_class() {
        let reporter = InventoryReporter::new("n", "h").with_stord_backend(StordBackendInfo {
            backend_class: "nfs".to_string(),
            lvm_volume_group: None,
        });
        let report = nfs_report(true);
        let inventory = reporter
            .build_inventory_with_nfs_and_fabric_identity(FabricIdentity::default(), Some(&report));
        assert_eq!(inventory.storage_classes, vec!["nfs"]);
    }

    fn write_pool(
        root: &std::path::Path,
        kb: u64,
        nr: &str,
        free: &str,
        resv: &str,
        surplus: &str,
    ) {
        let dir = root.join(format!("hugepages-{kb}kB"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nr_hugepages"), nr).unwrap();
        std::fs::write(dir.join("free_hugepages"), free).unwrap();
        std::fs::write(dir.join("resv_hugepages"), resv).unwrap();
        std::fs::write(dir.join("surplus_hugepages"), surplus).unwrap();
    }

    #[test]
    fn hugepage_probe_parses_strict_pools_and_zero_total_support() {
        let dir = tempdir().unwrap();
        let sysfs = dir.path().join("hugepages");
        std::fs::create_dir_all(&sysfs).unwrap();
        write_pool(&sysfs, 2048, "4\n", "3\n", "0\n", "0\n");
        write_pool(&sysfs, 1048576, "0\n", "0\n", "0\n", "0\n");
        let meminfo = dir.path().join("meminfo");
        std::fs::write(&meminfo, "MemTotal: 1024 kB\nHugepagesize: 2048 kB\n").unwrap();
        let inventory = parse_hugepage_inventory(&sysfs, &meminfo, 1234);
        assert_eq!(inventory.status, proto::HugepageProbeStatus::Ok as i32);
        assert_eq!(inventory.default_page_size_bytes, 2_097_152);
        assert_eq!(inventory.probed_unix_ms, 1234);
        assert!(inventory.detail.is_empty(), "{}", inventory.detail);
        assert_eq!(inventory.pools.len(), 2);
        assert_eq!(inventory.pools[0].page_size_bytes, 2_097_152);
        assert_eq!(inventory.pools[0].total_pages, 4);
        assert_eq!(inventory.pools[0].free_pages, 3);
        assert_eq!(inventory.pools[1].page_size_bytes, 1_073_741_824);
        assert_eq!(
            inventory.pools[1].total_pages, 0,
            "directory presence proves support even nr=0"
        );
    }

    #[test]
    fn hugepage_probe_malformed_or_missing_facts_never_fabricate_pools() {
        let dir = tempdir().unwrap();
        let sysfs = dir.path().join("hugepages");
        std::fs::create_dir_all(&sysfs).unwrap();
        write_pool(&sysfs, 2048, "4\n", "garbage\n", "0\n", "0\n");
        let meminfo = dir.path().join("meminfo");
        std::fs::write(&meminfo, "Hugepagesize: 2048 kB\n").unwrap();
        let partial = parse_hugepage_inventory(&sysfs, &meminfo, 1);
        assert_eq!(partial.status, proto::HugepageProbeStatus::Partial as i32);
        assert!(
            partial.pools.is_empty(),
            "malformed pool must not be invented"
        );
        assert_eq!(partial.default_page_size_bytes, 0);
        assert!(
            !partial.detail.is_empty(),
            "degradation detail must be reported"
        );

        let missing_sysfs = dir.path().join("does-not-exist");
        let unavailable = parse_hugepage_inventory(&missing_sysfs, &meminfo, 1);
        assert_eq!(
            unavailable.status,
            proto::HugepageProbeStatus::Unavailable as i32
        );
        assert!(unavailable.pools.is_empty());

        let sysfs2 = dir.path().join("hugepages2");
        std::fs::create_dir_all(&sysfs2).unwrap();
        write_pool(&sysfs2, 2048, "+4\n", "1\n", "0\n", "0\n");
        let malformed_number = parse_hugepage_inventory(&sysfs2, &meminfo, 1);
        assert_eq!(
            malformed_number.status,
            proto::HugepageProbeStatus::Partial as i32
        );
        assert!(malformed_number.pools.is_empty());

        let bad_meminfo = dir.path().join("bad-meminfo");
        std::fs::write(&bad_meminfo, "Hugepagesize: 4096 kB\n").unwrap();
        let sysfs3 = dir.path().join("hugepages3");
        std::fs::create_dir_all(&sysfs3).unwrap();
        write_pool(&sysfs3, 2048, "4\n", "1\n", "0\n", "0\n");
        let mismatch = parse_hugepage_inventory(&sysfs3, &bad_meminfo, 1);
        assert_eq!(mismatch.status, proto::HugepageProbeStatus::Partial as i32);
        assert_eq!(mismatch.default_page_size_bytes, 0);
    }

    #[test]
    fn hugepage_proto_converts_to_neutral_core_snapshot() {
        let inventory = proto::HugepageInventory {
            pools: vec![proto::HugepagePool {
                page_size_bytes: 2_097_152,
                total_pages: 8,
                free_pages: 6,
                reserved_pages: 1,
                surplus_pages: 0,
            }],
            default_page_size_bytes: 2_097_152,
            probed_unix_ms: 99,
            status: proto::HugepageProbeStatus::Partial as i32,
            detail: "degraded".to_string(),
        };
        let snapshot = core_hugepage_snapshot_from_proto(&inventory);
        assert_eq!(
            snapshot.status,
            cellhv_core_operations::HugePageProbeStatus::Partial
        );
        assert_eq!(snapshot.default_page_size_bytes, 2_097_152);
        assert_eq!(snapshot.probed_unix_ms, 99);
        assert_eq!(snapshot.pools.len(), 1);
        assert_eq!(snapshot.pools[0].total_pages, 8);
        assert_eq!(snapshot.detail.as_deref(), Some("degraded"));
        let mut unknown = inventory.clone();
        unknown.status = 999;
        assert_eq!(
            core_hugepage_snapshot_from_proto(&unknown).status,
            cellhv_core_operations::HugePageProbeStatus::Unavailable
        );
    }
    #[test]
    fn inventory_reports_internal_reservation_support_without_advertising_a_token() {
        let default = InventoryReporter::new("n", "h").build_inventory();
        assert!(!default.compute_reservation_support);
        let capable = InventoryReporter::new("n", "h")
            .with_compute_reservation_support(true)
            .build_inventory();
        assert!(capable.compute_reservation_support);
        let explicit_false = InventoryReporter::new("n", "h")
            .with_compute_reservation_support(false)
            .build_inventory();
        assert!(!explicit_false.compute_reservation_support);

        // Internal support report is not a public capability token in any
        // authority mode.
        for mode in [
            AgentAuthorityMode::Legacy,
            AgentAuthorityMode::CoreManaged,
            AgentAuthorityMode::CoreNative,
        ] {
            let versions = InventoryReporter::new("n", "h")
                .with_authority_mode(mode)
                .with_compute_reservation_support(true)
                .build_versions();
            assert!(
                versions
                    .feature_capabilities
                    .iter()
                    .all(|token| !token.to_ascii_lowercase().contains("reservation")),
                "must not advertise a reservation token: {:?}",
                versions.feature_capabilities
            );
        }
    }

    #[test]
    fn inventory_cpu_topology_is_default_off_and_gate_emits_field_without_token() {
        let default = InventoryReporter::new("n", "h").build_inventory();
        assert!(
            default.cpu_topology_inventory.is_none(),
            "production default must omit cpu_topology_inventory"
        );
        let enabled = InventoryReporter::new("n", "h")
            .with_cpu_topology_inventory(true)
            .build_inventory();
        let report = enabled
            .cpu_topology_inventory
            .expect("internal gate must emit the field");
        assert_eq!(report.architecture, std::env::consts::ARCH);
        assert!(report.probed_unix_ms > 0);
        assert_ne!(
            report.status,
            proto::CpuTopologyProbeStatus::Unspecified as i32
        );
        let disabled = InventoryReporter::new("n", "h")
            .with_cpu_topology_inventory(false)
            .build_inventory();
        assert!(disabled.cpu_topology_inventory.is_none());

        assert_eq!(
            chv_common::hypervisor::CPU_ALLOCATION_CAPABILITY,
            "cpu-allocation"
        );
        for mode in [
            AgentAuthorityMode::Legacy,
            AgentAuthorityMode::CoreManaged,
            AgentAuthorityMode::CoreNative,
        ] {
            let versions = InventoryReporter::new("n", "h")
                .with_authority_mode(mode)
                .with_cpu_topology_inventory(true)
                .build_versions();
            assert!(
                versions
                    .feature_capabilities
                    .iter()
                    .all(|token| token != chv_common::hypervisor::CPU_ALLOCATION_CAPABILITY),
                "cpu-allocation must stay unadvertised: {:?}",
                versions.feature_capabilities
            );
        }
    }

    #[test]
    fn b4_2_additive_proto_fields_round_trip_and_default_off() {
        use prost::Message;

        // Default production inventory reports internal live-compute support
        // false; the typed builder test seam reports true and round-trips.
        let default_inventory =
            InventoryReporter::new("node-b42-proto", "host-b42").build_inventory();
        assert!(!default_inventory.live_compute_update_support);
        let enabled_inventory = InventoryReporter::new("node-b42-proto", "host-b42")
            .with_live_compute_update_support(true)
            .build_inventory();
        assert!(enabled_inventory.live_compute_update_support);
        let decoded_inventory =
            proto::NodeInventory::decode(enabled_inventory.encode_to_vec().as_slice()).unwrap();
        assert!(decoded_inventory.live_compute_update_support);
        // Old/absent-field bytes decode with the additive field absent/false.
        let old_inventory = proto::NodeInventory::decode([].as_slice()).unwrap();
        assert!(!old_inventory.live_compute_update_support);

        // Additive ResizeVmRequest.expected_generation round-trips and old
        // callers that omit it decode as absent.
        let request = proto::ResizeVmRequest {
            meta: None,
            node_id: "node-b42-proto".to_string(),
            vm_id: "vm-b42-proto".to_string(),
            desired_vcpus: Some(4),
            desired_memory_bytes: Some(2048),
            desired_balloon_bytes: None,
            expected_generation: Some(42),
        };
        let decoded_request =
            proto::ResizeVmRequest::decode(request.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded_request.expected_generation, Some(42));
        assert_eq!(decoded_request.desired_vcpus, Some(4));
        let old_request = proto::ResizeVmRequest::decode([].as_slice()).unwrap();
        assert_eq!(old_request.expected_generation, None);
    }
}

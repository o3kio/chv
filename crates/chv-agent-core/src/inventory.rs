use chv_config::{AgentAuthorityMode, AgentGrpcConfig};
use control_plane_node_api::control_plane_node_api as proto;
use std::path::Path;
use std::sync::{Arc, RwLock};
use tracing::warn;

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
    /// `network_capabilities` when enabled so placement can schedule VLAN
    /// networks only on nodes whose nwd realizes them.
    network_features: chv_config::NetworkFeatures,
    /// ADR-056 migration TLS identity paths for the active generation. Shared
    /// so rotation can update the paths without rebuilding the reporter;
    /// inventory reads and reports only public certificate metadata.
    migration_tls_paths: Arc<RwLock<Option<crate::migration_tls::MigrationIdentityPaths>>>,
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
            migration_tls_paths: Arc::new(RwLock::new(None)),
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
    /// enabled the inventory advertises `vlan-access`; otherwise it does not,
    /// so a VLAN-scoped network is never placed on a node that cannot realize
    /// it.
    pub fn with_network_features(mut self, features: chv_config::NetworkFeatures) -> Self {
        self.network_features = features;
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
        // operator both enabled the gate and declared at least one uplink:
        // with no uplink nwd has nowhere to realize a VLAN network, so
        // advertising the class would let placement schedule it and fail
        // after commit. A declared uplink also advertises its name so the
        // control plane can refuse a network that names an uplink this node
        // does not have.
        let mut network_capabilities = vec!["bridge".to_string()];
        if self.network_features.vlan.enabled && !self.network_features.uplinks.is_empty() {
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
        }
    }

    pub fn build_versions(&self) -> proto::ServiceVersions {
        // Compatibility-matrix v1 §3.1/§3.3: absence of `live-migration` is a
        // refusal, never a silent downgrade. Only Core-managed/core-native
        // agents serve the Core migration lane; explicit `legacy` authority
        // advertises no migration token so a CP that understands shared mode
        // refuses dispatch instead of falling back to legacy pause-first.
        let feature_capabilities = match self.authority_mode {
            AgentAuthorityMode::Legacy => Vec::new(),
            AgentAuthorityMode::CoreManaged | AgentAuthorityMode::CoreNative => vec![
                "live-migration".to_string(),
                "live-migration.shared-storage".to_string(),
                chv_common::migration_tls::MIGRATION_TLS_CAPABILITY.to_string(),
            ],
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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
                .build_versions();
            assert_eq!(
                versions.feature_capabilities,
                vec![
                    "live-migration".to_string(),
                    "live-migration.shared-storage".to_string(),
                    chv_common::migration_tls::MIGRATION_TLS_CAPABILITY.to_string(),
                ],
                "{mode:?} must advertise both migration tokens and the TLS capability"
            );
        }
        assert!(
            InventoryReporter::new("n", "h")
                .with_authority_mode(AgentAuthorityMode::Legacy)
                .build_versions()
                .feature_capabilities
                .is_empty(),
            "legacy mode must advertise no Core migration token"
        );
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

    #[test]
    fn network_capabilities_advertise_vlan_access_and_declared_uplink_mtus() {
        use chv_config::{FeatureGate, NetworkFeatures, NetworkUplinkConfig};

        // A node always realizes bridge networks; access-mode is fail-closed
        // until the operator enables it.
        let off = InventoryReporter::new("n", "h").build_inventory();
        assert_eq!(off.network_capabilities, vec!["bridge"]);

        // Gate on but no declared uplinks: access-mode is NOT advertised.
        // nwd has nowhere to realize a VLAN network, so advertising the class
        // would let placement schedule it and fail after commit (E03 M2).
        let enabled = NetworkFeatures {
            vlan: FeatureGate { enabled: true },
            uplinks: vec![],
            default_uplink: None,
            reserved_interfaces: Vec::new(),
        };
        let on = InventoryReporter::new("n", "h")
            .with_network_features(enabled)
            .build_inventory();
        assert_eq!(on.network_capabilities, vec!["bridge"]);

        // Declared MTUs are advertised verbatim; an undeclared uplink MTU is
        // never invented (migration preflight fails closed on a missing fact).
        let with_uplinks = NetworkFeatures {
            vlan: FeatureGate { enabled: true },
            uplinks: vec![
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
            ],
            default_uplink: None,
            reserved_interfaces: Vec::new(),
        };
        let advertised = InventoryReporter::new("n", "h")
            .with_network_features(with_uplinks)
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
}

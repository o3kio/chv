use rand::RngExt;
use serde::Deserialize;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

// ---------------------------------------------------------------------------
// Cluster feature gates (cluster-1.0, E00)
// ---------------------------------------------------------------------------
//
// Every cluster capability is OFF unless the operator explicitly enables it.
// A disabled feature is not a silent no-op: callers use `FeatureGate::require`
// (or the daemon route guards) to return a typed `FEATURE_DISABLED` refusal
// (HTTP 501 / gRPC `UNIMPLEMENTED`). Defaults are asserted in unit tests so a
// future change cannot turn one on by accident and alter single-host
// behaviour.

/// One on/off feature gate, expressed as a TOML table with an `enabled` key.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub struct FeatureGate {
    #[serde(default)]
    pub enabled: bool,
}

impl FeatureGate {
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Fail closed unless this feature was explicitly enabled.
    pub fn require(&self, feature: &'static str) -> Result<(), ConfigError> {
        if self.enabled {
            Ok(())
        } else {
            Err(ConfigError::FeatureDisabled { feature })
        }
    }
}

/// `[storage.nfs]` configuration for the interim NFS class (ADR-031/E07).
///
/// The field is still `enabled` so every existing `storage.nfs.enabled`
/// fixture keeps parsing. The mount is operator-provided: CHV validates it,
/// it never mounts, unmounts, or edits `fstab` (ADR-031 §1.1).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct NfsStorageConfig {
    /// Opt into the interim `nfs` storage class. Default off.
    #[serde(default)]
    pub enabled: bool,
    /// Absolute mount path, identical on every host (ADR-031 §1.1).
    #[serde(default)]
    pub mount_path: Option<PathBuf>,
    /// Bounded probe budget; a hung NFS mount must surface as unhealthy.
    #[serde(default = "default_nfs_probe_timeout_ms")]
    pub probe_timeout_ms: u64,
    /// v3 is a documented fallback only, never equally supported.
    #[serde(default)]
    pub allow_v3_fallback: bool,
    /// Reporting waiver only, never a qualification waiver (ADR-031 §1.1).
    /// When `false`, an export that materializes holes is reported as
    /// `status = Ok` with `sparse_capable = false` instead of an error status;
    /// class advertisement and placement eligibility still require
    /// `sparse_capable == true`.
    #[serde(default = "default_nfs_require_sparse")]
    pub require_sparse: bool,
}

fn default_nfs_probe_timeout_ms() -> u64 {
    2_000
}

fn default_nfs_require_sparse() -> bool {
    true
}

impl Default for NfsStorageConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mount_path: None,
            probe_timeout_ms: default_nfs_probe_timeout_ms(),
            allow_v3_fallback: false,
            require_sparse: default_nfs_require_sparse(),
        }
    }
}

impl NfsStorageConfig {
    /// Fail-closed validation of `[storage.nfs]`. A disabled section ignores
    /// every other key; enabling the class requires a usable mount path and a
    /// bounded probe budget (ADR-031 §1.1).
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.enabled {
            return Ok(());
        }
        let Some(mount_path) = self.mount_path.as_deref() else {
            return Err(ConfigError::Invalid(
                "storage.nfs.enabled requires storage.nfs.mount_path (the operator-provided \
                 NFS mount, identical on every host; ADR-031 §1.1)"
                    .to_string(),
            ));
        };
        if !mount_path.is_absolute() {
            return Err(ConfigError::Invalid(format!(
                "storage.nfs.mount_path must be absolute, got {}",
                mount_path.display()
            )));
        }
        if mount_path == Path::new("/") {
            return Err(ConfigError::Invalid(
                "storage.nfs.mount_path must not be /; it must name the NFS mountpoint \
                 (ADR-031 §1.1)"
                    .to_string(),
            ));
        }
        if !(100..=30_000).contains(&self.probe_timeout_ms) {
            return Err(ConfigError::Invalid(format!(
                "storage.nfs.probe_timeout_ms must be within 100..=30000, got {}",
                self.probe_timeout_ms
            )));
        }
        Ok(())
    }
}

/// `[storage]` feature gates. `[storage.nfs] enabled = true` opts into the
/// interim NFS storage class (ADR-031/E07).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct StorageFeatures {
    #[serde(default)]
    pub nfs: NfsStorageConfig,
}

impl StorageFeatures {
    /// Validate every `[storage]` section. Called by the three config loaders
    /// that already validate their feature/gate inputs.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.nfs.validate()
    }
}

/// One operator-declared uplink that may carry access-mode VLAN subinterfaces
/// (ADR-032 §2, E03). `roles` limits which network roles may use it: nwd
/// refuses a network whose role is not listed (an empty list means "any").
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct NetworkUplinkConfig {
    /// Host interface name (physical NIC or bond).
    pub name: String,
    #[serde(default)]
    pub roles: Vec<String>,
    /// Optional declared MTU. nwd measures the live MTU; this is an
    /// operator-intent assertion checked against it.
    #[serde(default)]
    pub mtu: Option<u32>,
}

/// `[network]` feature gates. `[network.vlan] enabled = true` opts into
/// access-mode VLAN networks (ADR-032/E03).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct NetworkFeatures {
    #[serde(default)]
    pub vlan: FeatureGate,
    /// Uplinks that may carry VLAN subinterfaces (`[[network.uplinks]]`).
    /// Empty is valid and means no VLAN network can be realized on this host
    /// (fail closed): the control plane still records intent, and nwd refuses
    /// realization with `UPLINK_MISSING`.
    #[serde(default)]
    pub uplinks: Vec<NetworkUplinkConfig>,
    /// Uplink used when a VLAN network does not name one. Optional; a tagged
    /// network that names neither this nor `uplink_iface` is refused.
    #[serde(default)]
    pub default_uplink: Option<String>,
    /// Interfaces reserved for host management/migration or otherwise never
    /// available to guest L2. This is deliberately explicit: CHV does not
    /// infer the management NIC from the default route or an address (ADR-032
    /// §5.2/§5.5). A name listed here cannot be declared as an uplink.
    #[serde(default)]
    pub reserved_interfaces: Vec<String>,
}

impl NetworkFeatures {
    /// Validate the `[network]` section: unique, non-empty uplink names,
    /// interface-name bounds, sane MTUs/roles, and reserved-interface
    /// exclusion. Called by every config loader that already validates its
    /// feature sections.
    pub fn validate(&self) -> Result<(), ConfigError> {
        // IFNAMSIZ includes the trailing NUL, so a Linux interface name is at
        // most 15 bytes. Enforcing this before nwd creates a bridge or
        // subinterface avoids a late `ip link` failure.
        fn validate_ifname(label: &str, name: &str) -> Result<(), ConfigError> {
            if name.is_empty() {
                return Err(ConfigError::Invalid(format!("{label} must not be empty")));
            }
            if name.len() > 15 {
                return Err(ConfigError::Invalid(format!(
                    "{label} {name:?} is longer than the 15-byte Linux interface-name limit"
                )));
            }
            if name.chars().any(|c| c.is_whitespace() || c == '/') {
                return Err(ConfigError::Invalid(format!(
                    "{label} {name:?} contains whitespace or '/'"
                )));
            }
            Ok(())
        }

        const ROLES: [&str; 4] = ["management", "migration", "storage", "tenant"];
        let mut reserved = std::collections::BTreeSet::new();
        for name in &self.reserved_interfaces {
            let name = name.trim();
            validate_ifname("network.reserved_interfaces[]", name)?;
            if !reserved.insert(name.to_string()) {
                return Err(ConfigError::Invalid(format!(
                    "network.reserved_interfaces declares {name:?} more than once"
                )));
            }
        }

        let mut seen = std::collections::BTreeSet::new();
        for uplink in &self.uplinks {
            let name = uplink.name.trim();
            validate_ifname("network.uplinks[].name", name)?;
            if !seen.insert(name.to_string()) {
                return Err(ConfigError::Invalid(format!(
                    "network.uplinks declares {name:?} more than once"
                )));
            }
            if reserved.contains(name) {
                return Err(ConfigError::Invalid(format!(
                    "network.uplinks[{name}] is also listed in network.reserved_interfaces; \
                     a reserved management/migration interface must never carry guest L2"
                )));
            }
            for role in &uplink.roles {
                let role = role.trim();
                if !ROLES.contains(&role) {
                    return Err(ConfigError::Invalid(format!(
                        "network.uplinks[{name}].roles contains unknown role {role:?}; expected \
                         management/migration/storage/tenant"
                    )));
                }
            }
            if let Some(mtu) = uplink.mtu {
                if !(1280..=9000).contains(&mtu) {
                    return Err(ConfigError::Invalid(format!(
                        "network.uplinks[{name}].mtu {mtu} is outside 1280-9000"
                    )));
                }
            }
        }
        if let Some(default) = self.default_uplink.as_deref().map(str::trim) {
            if default.is_empty() {
                return Err(ConfigError::Invalid(
                    "network.default_uplink must not be empty (omit it instead)".to_string(),
                ));
            }
            if !seen.contains(default) {
                return Err(ConfigError::Invalid(format!(
                    "network.default_uplink {default:?} is not declared in network.uplinks"
                )));
            }
        }
        Ok(())
    }

    /// Whether a declared uplink is explicitly reserved for host use.
    pub fn is_reserved(&self, iface: &str) -> bool {
        let iface = iface.trim();
        self.reserved_interfaces
            .iter()
            .any(|reserved| reserved.trim() == iface)
    }
}

/// `[migration]` feature gates for node-local consumers. The control plane
/// embeds the same `live` gate in `ControlPlaneMigrationConfig`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct MigrationFeatures {
    #[serde(default)]
    pub live: FeatureGate,
    /// The address the migration receiver binds and reports in inventory
    /// (E09, `live-migration-cluster-spec` §5.7). It is deliberately never
    /// derived from the management or public interface: shared-storage
    /// migration is refused unless both nodes advertise an address inside
    /// the control plane's `[migration] network_cidr`.
    ///
    /// Must be an IPv4 literal. `None`/empty means "not reported", and every
    /// shared-storage migration involving this node is refused with
    /// `MIGRATION_NETWORK_UNISOLATED`.
    #[serde(default)]
    pub advertise_address: Option<String>,
}

impl MigrationFeatures {
    /// Parse `[migration] advertise_address` into the IPv4 literal the agent
    /// binds and reports. `None`, absent, and empty are all "not reported";
    /// anything that is not an IPv4 literal (a hostname or IPv6 address) is a
    /// startup error rather than a silently guessed interface address.
    pub fn parsed_advertise_address(&self) -> Result<Option<std::net::Ipv4Addr>, ConfigError> {
        match self.advertise_address.as_deref().map(str::trim) {
            None | Some("") => Ok(None),
            Some(raw) => raw.parse::<std::net::Ipv4Addr>().map(Some).map_err(|_| {
                ConfigError::Invalid(format!(
                    "migration.advertise_address {raw:?} must be an IPv4 literal \
                     (hostnames and IPv6 addresses are not accepted); unset it to refuse \
                     every shared-storage migration involving this node"
                ))
            }),
        }
    }
}

/// The declared deployment shape (ADR-029 §7).
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DeploymentTopology {
    /// One host; Unix-socket agent transport only.
    #[default]
    SingleHost,
    /// Authenticated network transport between a control plane and nodes.
    MultiHost,
}

/// Online node enrollment (`[node_enrollment]`, #1350).
///
/// Capability is derived from runtime state: the deployment topology must be
/// `multi-host`, the node CA issuer must be configured, per-node credential
/// encryption must be available, and the public trust/URL fields below must
/// be present. Missing fields leave enrollment honestly unavailable rather
/// than failing control-plane startup.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct NodeEnrollmentConfig {
    /// HTTPS endpoint nodes and the installer dial for the control plane,
    /// e.g. `https://192.0.2.10:8443`. Never carries credentials, query, or
    /// fragment.
    #[serde(default)]
    pub public_url: Option<String>,
    /// Base URL used by generated one-liner download commands (defaults to
    /// `public_url` when unset).
    #[serde(default)]
    pub installer_base_url: Option<String>,
    /// Public CP server CA certificate (PEM path) nodes pin as their trust
    /// anchor for the control-plane TLS leaf.
    #[serde(default)]
    pub cp_server_ca_cert_path: Option<PathBuf>,
    /// Public CP client CA certificate (PEM path) nodes trust when accepting
    /// control-plane agent-listener connections.
    #[serde(default)]
    pub cp_client_ca_cert_path: Option<PathBuf>,
}

/// `[deployment]` declaration. The value is a declaration, not a switch:
/// startup validates it against the actual listener configuration.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub struct DeploymentConfig {
    #[serde(default)]
    pub topology: DeploymentTopology,
}

impl DeploymentConfig {
    /// Validate the control-plane half of the declaration. Multi-host needs a
    /// management (non-loopback) gRPC bind; E01 supplies the mTLS listener.
    pub fn validate_control_plane(&self, grpc_bind: SocketAddr) -> Result<(), ConfigError> {
        match self.topology {
            DeploymentTopology::SingleHost => Ok(()),
            DeploymentTopology::MultiHost => {
                if grpc_bind.ip().is_loopback() {
                    return Err(ConfigError::TopologyMismatch(
                        "deployment.topology = multi-host requires a non-loopback \
                         control-plane grpc_bind (ADR-029 §7)"
                            .to_string(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// Validate the node half of the declaration. A single-host node refuses
    /// an `[agent.grpc]` listener; a multi-host node requires one.
    pub fn validate_agent(&self, grpc: Option<&AgentGrpcConfig>) -> Result<(), ConfigError> {
        match (self.topology, grpc) {
            (DeploymentTopology::SingleHost, None) => Ok(()),
            (DeploymentTopology::SingleHost, Some(_)) => Err(ConfigError::TopologyMismatch(
                "deployment.topology = single-host refuses [agent.grpc]; \
                 declare multi-host or remove the listener"
                    .to_string(),
            )),
            (DeploymentTopology::MultiHost, None) => Err(ConfigError::TopologyMismatch(
                "deployment.topology = multi-host requires [agent.grpc] with \
                 bind and advertise_addr"
                    .to_string(),
            )),
            (DeploymentTopology::MultiHost, Some(grpc)) => grpc.validate(),
        }
    }
}

/// Selects how the control plane dials node agents (ADR-029 §5).
///
/// `Auto` follows the transport persisted per node; `Unix` and `Tcp` are
/// operator assertions that refuse a node advertised over the other
/// transport, so a declaration can never silently dial the network (or a
/// local socket) against its stated posture.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentTransportMode {
    #[default]
    Auto,
    Unix,
    Tcp,
}

/// The control plane's client identity for TCP agent dispatch
/// (`[agent_transport.tls]`, ADR-029 §3).
///
/// Trust directions are **not** symmetric and these files belong to different
/// CAs:
///
/// - `ca_cert_path` is the **node CA**: it verifies the agent's
///   `node-server` certificate (EKU `serverAuth`, first DNS SAN = node id).
/// - The agent's `[agent.grpc].client_ca_path` is the **control-plane client
///   CA**: it verifies this control plane's client certificate (EKU
///   `clientAuth`, CN `chv-controlplane-client`).
///
/// They must never point at the same file by accident: a node certificate
/// must not be accepted as a control-plane identity, and vice versa.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AgentTransportTlsConfig {
    /// Control-plane client certificate presented to agents
    /// (`chv-controlplane-client`, `clientAuth`).
    pub client_cert_path: PathBuf,
    /// Private key for `client_cert_path`.
    pub client_key_path: PathBuf,
    /// The **node CA**, used to verify agent `node-server` certificates.
    /// Never the control-plane client CA configured on the agent.
    pub ca_cert_path: PathBuf,
}

/// `[agent_transport]` (ADR-029 §5): how dispatch resolves a node's agent.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct AgentTransportConfig {
    #[serde(default)]
    pub mode: AgentTransportMode,
    /// Unix socket pattern. When unset, the deprecated flat
    /// `agent_socket_pattern` alias supplies it (see
    /// [`ControlPlaneConfig::effective_agent_transport`]); the built-in
    /// default applies if neither is set.
    #[serde(default)]
    pub socket_pattern: Option<String>,
    #[serde(default)]
    pub tls: Option<AgentTransportTlsConfig>,
    /// Fleet shape, derived rather than configured: `true` when the effective
    /// transport belongs to a `deployment.topology = multi-host` control plane.
    ///
    /// [`ControlPlaneConfig::effective_agent_transport`] sets it; the loaded
    /// config never accepts this key. Dispatch uses it to refuse a persisted
    /// non-TCP row even under `mode = auto`, because a multi-host control plane
    /// can never reach a Unix socket.
    #[serde(skip)]
    pub require_tcp: bool,
}

impl AgentTransportConfig {
    /// The Unix socket pattern this config resolves with, falling back to the
    /// daemon default when the loaded config supplied neither the section key
    /// nor the legacy alias.
    pub fn resolved_socket_pattern(&self) -> &str {
        self.socket_pattern
            .as_deref()
            .unwrap_or(DEFAULT_CONTROLPLANE_AGENT_SOCKET_PATTERN)
    }

    /// Validate dispatch posture against the declared topology (ADR-029 §3).
    ///
    /// Pure and topology-aware: `mode = tcp` and any multi-host control plane
    /// need the dispatch client identity, because a multi-host CP that cannot
    /// authenticate to its nodes cannot dispatch at all. `mode = unix` needs
    /// no TLS, but is a single-host-only posture and is refused when
    /// `deployment.topology = multi-host` (ADR-029 §1, §5). `mode = auto`
    /// stays valid on multi-host at declaration time: it follows each node's
    /// persisted advertisement, and dispatch refuses a persisted non-TCP row
    /// even in auto mode (see [`AgentTransportConfig::require_tcp`]).
    pub fn validate(&self, topology: DeploymentTopology) -> Result<(), ConfigError> {
        if topology == DeploymentTopology::MultiHost && self.mode == AgentTransportMode::Unix {
            return Err(ConfigError::TopologyMismatch(
                "agent_transport.mode = unix is a single-host dispatch posture and is refused \
                 by deployment.topology = multi-host: a Unix-only control plane leaves every \
                 remote node unreachable. Set agent_transport.mode = tcp, or \
                 agent_transport.mode = auto (which follows each node's persisted advertisement \
                 and refuses a persisted Unix row at dispatch), and configure \
                 [agent_transport.tls] (ADR-029 §1, ADR-029 §5)"
                    .to_string(),
            ));
        }

        if let Some(tls) = &self.tls {
            let missing: Vec<&str> = [
                ("client_cert_path", &tls.client_cert_path),
                ("client_key_path", &tls.client_key_path),
                ("ca_cert_path", &tls.ca_cert_path),
            ]
            .into_iter()
            .filter(|(_, path)| {
                path.as_os_str().is_empty() || path.to_string_lossy().trim().is_empty()
            })
            .map(|(key, _)| key)
            .collect();
            if !missing.is_empty() {
                return Err(ConfigError::TopologyMismatch(format!(
                    "[agent_transport.tls] requires client_cert_path, client_key_path, and \
                     ca_cert_path together; missing {}. TLS dispatch is all-or-nothing (ADR-029 §3)",
                    missing.join(", ")
                )));
            }
        }

        if self.mode == AgentTransportMode::Tcp && self.tls.is_none() {
            return Err(ConfigError::TopologyMismatch(
                "agent_transport.mode = tcp requires [agent_transport.tls] with \
                 client_cert_path, client_key_path, and ca_cert_path: the control plane must \
                 present its client identity to agents (ADR-029 §3)"
                    .to_string(),
            ));
        }

        if topology == DeploymentTopology::MultiHost && self.tls.is_none() {
            return Err(ConfigError::TopologyMismatch(
                "deployment.topology = multi-host requires [agent_transport.tls] with \
                 client_cert_path, client_key_path, and ca_cert_path: a multi-host control \
                 plane must authenticate to its nodes (ADR-029 §3)"
                    .to_string(),
            ));
        }

        Ok(())
    }
}

/// Accept a bare Unix socket pattern as an `Auto` transport config. This keeps
/// the legacy pattern injection points (and their tests) working while
/// production configuration comes from `[agent_transport]`.
impl From<String> for AgentTransportConfig {
    fn from(pattern: String) -> Self {
        Self {
            mode: AgentTransportMode::Auto,
            socket_pattern: Some(pattern),
            tls: None,
            require_tcp: false,
        }
    }
}

impl From<&str> for AgentTransportConfig {
    fn from(pattern: &str) -> Self {
        Self::from(pattern.to_string())
    }
}

/// Default agent gRPC port (ADR-029 §2): distinct from console 8444, CP gRPC
/// 8443, and the stord migration receiver.
pub const DEFAULT_AGENT_GRPC_PORT: u16 = 9443;

/// `[agent]` section. Only the `grpc` listener declaration exists today.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct AgentListenerSection {
    #[serde(default)]
    pub grpc: Option<AgentGrpcConfig>,
}

/// `[agent.grpc]`: the node listener declaration. E00 validates the
/// declaration; E01 implements the mTLS listener that consumes it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct AgentGrpcConfig {
    pub bind: SocketAddr,
    /// Unicast address the control plane dials. Never inferred from a hostname
    /// convention or the first non-loopback interface (ADR-029 §4).
    pub advertise_addr: IpAddr,
    #[serde(default = "default_agent_grpc_port")]
    pub port: u16,
    /// Wildcard binds are refused unless this is explicitly set (ADR-029 §2.2).
    #[serde(default)]
    pub allow_wildcard_bind: bool,
    /// REQUIRED: PEM bundle of the **control-plane client CA** used to verify
    /// control-plane client certificates on this node's TCP listener. It must
    /// never point at the node CA: a node certificate is not a control-plane
    /// identity, and trusting the node CA here would let any node impersonate
    /// the control plane (ADR-029 §3).
    pub client_ca_path: PathBuf,
    /// Deprecated and refused at agent startup. The TCP listener must serve
    /// the managed node-server identity issued by enrollment, because only
    /// that identity can be rotated and revoked by the control plane. The
    /// field remains parseable so an existing config produces a clear
    /// startup error instead of an unknown-key failure. The node-client
    /// (enrollment) credential and `[agent].tls_cert_path` are never used as a
    /// fallback (ADR-029 §3).
    #[serde(default)]
    pub cert_path: Option<PathBuf>,
    /// Deprecated and refused at agent startup. See `cert_path`. The
    /// node-client (enrollment) credential and `[agent].tls_key_path` are
    /// never used as a fallback (ADR-029 §3).
    #[serde(default)]
    pub key_path: Option<PathBuf>,
    /// Control-plane client certificate CN accepted on the TCP listener. The
    /// control plane's client identity is not a node identity; it must be
    /// non-empty and must not equal an enrolled node id.
    #[serde(default = "default_allowed_client_identity")]
    pub allowed_client_identity: String,
}

fn default_agent_grpc_port() -> u16 {
    DEFAULT_AGENT_GRPC_PORT
}

/// Default control-plane client certificate CN accepted by a node's TCP
/// listener (ADR-029 §3).
pub fn default_allowed_client_identity() -> String {
    "chv-controlplane-client".to_string()
}

impl AgentGrpcConfig {
    fn validate(&self) -> Result<(), ConfigError> {
        if self.port == 0 {
            return Err(ConfigError::TopologyMismatch(
                "[agent.grpc] port must be non-zero".to_string(),
            ));
        }
        if self.bind.ip().is_unspecified() && !self.allow_wildcard_bind {
            return Err(ConfigError::TopologyMismatch(
                "[agent.grpc] wildcard bind requires allow_wildcard_bind = true (ADR-029 §2.2)"
                    .to_string(),
            ));
        }
        if !is_valid_unicast_advertise(self.advertise_addr) {
            return Err(ConfigError::TopologyMismatch(format!(
                "[agent.grpc] advertise_addr {} is loopback, unspecified, link-local, or \
                 multicast; it must be a unicast management address (ADR-029 §4)",
                self.advertise_addr
            )));
        }
        if self.client_ca_path.as_os_str().is_empty()
            || self.client_ca_path.to_string_lossy().trim().is_empty()
        {
            return Err(ConfigError::TopologyMismatch(
                "[agent.grpc] client_ca_path is required: it must name the control-plane \
                 client CA (never the node CA) used to verify the control plane's mTLS \
                 client certificate (ADR-029 §3)"
                    .to_string(),
            ));
        }
        if self.allowed_client_identity.trim().is_empty() {
            return Err(ConfigError::TopologyMismatch(
                "[agent.grpc] allowed_client_identity must be a non-empty control-plane \
                 client certificate CN"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

fn is_valid_unicast_advertise(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            !v4.is_loopback()
                && !v4.is_unspecified()
                && !v4.is_link_local()
                && !v4.is_multicast()
                && !v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                // `is_unicast_link_local` is the RFC 4291 fe80::/10 check.
                && !v6.is_unicast_link_local()
        }
    }
}

// ---------------------------------------------------------------------------
// Multi-node configuration: Overlay and eBPF
// ---------------------------------------------------------------------------

/// VXLAN overlay network configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct OverlayConfig {
    /// Disable MAC learning on VXLAN interfaces (use explicit FDB entries only).
    #[serde(default = "default_nolearning")]
    pub nolearning: bool,

    /// Enable ARP suppression on the VXLAN interface.
    #[serde(default)]
    pub arp_suppress: bool,

    /// Inner MTU for VXLAN traffic. "auto" calculates from outer MTU minus overhead.
    #[serde(default = "default_inner_mtu")]
    pub inner_mtu: String,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            nolearning: default_nolearning(),
            arp_suppress: false,
            inner_mtu: default_inner_mtu(),
        }
    }
}

fn default_nolearning() -> bool {
    true
}
fn default_inner_mtu() -> String {
    "auto".to_string()
}

/// eBPF policy engine configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct EbpfConfig {
    /// Directory containing compiled eBPF object files (.o).
    #[serde(default = "default_ebpf_program_path")]
    pub program_path: PathBuf,

    /// Default action when no rule matches: "deny" or "allow".
    #[serde(default = "default_ebpf_action")]
    pub default_action: String,
}

impl Default for EbpfConfig {
    fn default() -> Self {
        Self {
            program_path: default_ebpf_program_path(),
            default_action: default_ebpf_action(),
        }
    }
}

fn default_ebpf_program_path() -> PathBuf {
    PathBuf::from("/usr/lib/chv/ebpf/")
}
fn default_ebpf_action() -> String {
    "deny".to_string()
}

fn generate_secure_secret() -> String {
    let bytes: [u8; 32] = rand::rng().random();
    hex::encode(bytes)
}

const SHARED_SECRET_PATH: &str = "/etc/chv/jwt_secret";

/// Creates/rewrites the shared secret file with owner-only permissions from
/// creation: a plain `fs::write` followed by a chmod leaves a umask-dependent
/// window where the fresh secret is group/world-readable.
#[cfg(unix)]
fn write_secret_private(path: &str, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents.as_bytes())
}

#[cfg(not(unix))]
fn write_secret_private(path: &str, contents: &str) -> std::io::Result<()> {
    std::fs::write(path, contents)
}

fn resolve_jwt_secret(current: &str, service_name: &str) -> String {
    if current != "chv-dev-secret-change-in-production" && current.len() >= 32 {
        return current.to_string();
    }
    // Check CHV_JWT_SECRET env var first
    if let Ok(env_secret) = std::env::var("CHV_JWT_SECRET") {
        if env_secret.len() >= 32 {
            tracing::info!("loaded jwt_secret from CHV_JWT_SECRET env var");
            return env_secret;
        }
    }
    if current == "chv-dev-secret-change-in-production" {
        tracing::error!(
            service = service_name,
            "SECURITY: jwt_secret is set to the known default value. \
             This is insecure — set a unique jwt_secret (>= 32 chars) in the {} config or CHV_JWT_SECRET env var. \
             Auto-generating a random secret for this session.",
            service_name
        );
    }
    if let Ok(secret) = std::fs::read_to_string(SHARED_SECRET_PATH) {
        let secret = secret.trim().to_string();
        if secret.len() >= 32 {
            tracing::info!("loaded jwt_secret from {}", SHARED_SECRET_PATH);
            return secret;
        }
    }
    let generated = generate_secure_secret();
    if write_secret_private(SHARED_SECRET_PATH, &generated).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                SHARED_SECRET_PATH,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        tracing::warn!(
            "auto-generated jwt_secret and saved to {} (shared by all CHV services). \
             For production, configure an explicit jwt_secret.",
            SHARED_SECRET_PATH
        );
    } else {
        tracing::error!(
            "auto-generated jwt_secret but could not write to {}. \
             Each service will generate its own secret — tokens will NOT be portable between services. \
             Set jwt_secret explicitly in {} config.",
            SHARED_SECRET_PATH, service_name
        );
    }
    generated
}

const DEV_SECRET: &str = "chv-dev-secret-change-in-production";

/// Domain-separate the per-purpose secrets that used to be the single
/// shared `jwt_secret`.
///
/// The derivation is HMAC-SHA256 keyed by the legacy master with a
/// versioned, purpose-specific label. It preserves existing single-host
/// installs (both the control plane and the agent derive the same console
/// key) while ensuring a user JWT, a console JWT, and the agent credential
/// are different cryptographic keys even before an operator configures the
/// new `[secrets]` fields. Independent rotation requires explicit values —
/// rotating the legacy master rotates every derived key together.
fn derive_domain_secret(master: &str, domain: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    #[allow(clippy::expect_used, reason = "HMAC-SHA256 accepts keys of any length")]
    let mut mac =
        Hmac::<Sha256>::new_from_slice(master.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(b"chv-secret-v1");
    mac.update(b"\0");
    mac.update(domain.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn explicit_secret(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|secret| !secret.is_empty())
}

fn secret_is_weak(secret: &str) -> bool {
    secret.trim().is_empty() || secret == DEV_SECRET || secret.len() < 32
}

/// Per-purpose credentials. Every field is optional: when omitted, the
/// legacy `jwt_secret` is expanded with domain separation (see
/// [`derive_domain_secret`]). Fields that are present must be strong and
/// must not duplicate another purpose (validation fails closed).
#[derive(Clone, Default, Deserialize)]
pub struct SecretsConfig {
    /// Signing key for end-user session JWTs (BFF/control-plane login).
    #[serde(default)]
    pub user_jwt: Option<String>,
    /// Signing key for short-lived serial-console JWTs. The agent must be
    /// configured with the same value as the control plane.
    #[serde(default)]
    pub console_jwt: Option<String>,
    /// Bearer token the control plane presents on every agent RPC today.
    /// The control plane holds one value and sends it to every agent it
    /// serves, so all of those agents must be configured with this same
    /// token. Per-node token selection is future ADR-029 (multi-host)
    /// work, not an implemented capability. Rotating one agent's token in
    /// isolation therefore requires re-keying the control plane or a
    /// maintenance window.
    #[serde(default)]
    pub agent_auth_token: Option<String>,
    /// Key used for credential encryption at rest (backup S3 secrets,
    /// NetBox API tokens). Takes precedence over
    /// `credential_encryption_file` and the environment key sources.
    #[serde(default)]
    pub credential_encryption: Option<String>,
    /// Path to a dedicated 0600 file containing the 64-hex-char credential
    /// encryption key (e.g. `/etc/chv/encryption.key`). Used when
    /// `credential_encryption` is unset. Takes precedence over
    /// `CHV_ENCRYPTION_KEY_FILE` / `CHV_ENCRYPTION_KEY`.
    #[serde(default)]
    pub credential_encryption_file: Option<PathBuf>,
    /// Control-plane-only Ed25519 PKCS#8 private key file (PEM) used to sign
    /// short-lived console and boot-log tickets (#1348). When set, the
    /// control plane mints `EdDSA` tickets bound to the owning node and the
    /// managed remote console relay becomes eligible to enable; when unset,
    /// single-host/loopback compatibility keeps using the legacy shared HS256
    /// `console_jwt` secret. Agents verify with `console_ticket_verify_key_path`
    /// and hold only the public key, never signing material.
    #[serde(default)]
    pub console_ticket_signing_key_path: Option<PathBuf>,
    /// Agent-side Ed25519 public key file (PEM) used to verify console and
    /// boot-log tickets minted by the control plane's
    /// `console_ticket_signing_key_path`. When set, the agent accepts only
    /// `EdDSA` tickets signed by that key and refuses legacy HS256 tickets.
    #[serde(default)]
    pub console_ticket_verify_key_path: Option<PathBuf>,
}

// `AgentConfig` and `ControlPlaneConfig` derive `Debug` and embed this
// struct, so a plain derive here would print every secret through `{:?}`.
// Report only whether a purpose is configured, never the value or length.
impl std::fmt::Debug for SecretsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn presence(value: &Option<String>) -> &'static str {
            if value.is_some() {
                "<redacted>"
            } else {
                "<unset>"
            }
        }

        fn presence_path(value: Option<&PathBuf>) -> &'static str {
            if value.is_some() {
                "<set>"
            } else {
                "<unset>"
            }
        }

        f.debug_struct("SecretsConfig")
            .field("user_jwt", &presence(&self.user_jwt))
            .field("console_jwt", &presence(&self.console_jwt))
            .field("agent_auth_token", &presence(&self.agent_auth_token))
            .field(
                "credential_encryption",
                &presence(&self.credential_encryption),
            )
            .field(
                "credential_encryption_file",
                &presence_path(self.credential_encryption_file.as_ref()),
            )
            .field(
                "console_ticket_signing_key_path",
                &presence_path(self.console_ticket_signing_key_path.as_ref()),
            )
            .field(
                "console_ticket_verify_key_path",
                &presence_path(self.console_ticket_verify_key_path.as_ref()),
            )
            .finish()
    }
}

/// Deployment-security switches shared by the control plane and agent.
#[derive(Debug, Clone, Deserialize)]
pub struct SecurityConfig {
    /// Declares a production deployment. The default is fail-closed: it
    /// refuses the insecure agent-auth bypass. Development setups must opt
    /// out explicitly (`production = false`) AND enable the bypass.
    #[serde(default = "default_production")]
    pub production: bool,
    /// Explicitly disables token authentication and the peer-UID gate on
    /// the agent's Unix socket. On the control plane this only relaxes
    /// config validation (it never changes the token the control plane
    /// sends). Logged loudly at startup; refused when `production = true`.
    /// Only for local development.
    #[serde(default)]
    pub allow_insecure_agent_auth: bool,
    /// Agent-only: Unix UIDs allowed to connect to the agent socket. Empty
    /// means "the agent's own effective UID" (the control plane normally
    /// runs as the same service user on a single host). Ignored by the
    /// control plane and when the insecure bypass is active.
    #[serde(default)]
    pub agent_auth_allowed_peer_uids: Vec<u32>,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            production: default_production(),
            allow_insecure_agent_auth: false,
            agent_auth_allowed_peer_uids: Vec::new(),
        }
    }
}

fn default_production() -> bool {
    true
}

impl SecretsConfig {
    fn user_jwt(&self, master: &str) -> String {
        explicit_secret(&self.user_jwt)
            .map(str::to_owned)
            .unwrap_or_else(|| derive_domain_secret(master, "user-jwt"))
    }

    fn console_jwt(&self, master: &str) -> String {
        explicit_secret(&self.console_jwt)
            .map(str::to_owned)
            .unwrap_or_else(|| derive_domain_secret(master, "console-jwt"))
    }

    fn agent_auth_token(&self, master: &str) -> String {
        explicit_secret(&self.agent_auth_token)
            .map(str::to_owned)
            .unwrap_or_else(|| derive_domain_secret(master, "agent-auth-token"))
    }

    fn credential_encryption(&self) -> Option<String> {
        // Only the explicit `[secrets] credential_encryption` value belongs
        // here. Environment and file lookup is owned by the store
        // (`CredentialEncryption::new`), so this crate never folds a shared
        // env secret into the config precedence chain and never consults the
        // JWT signing secret (#336).
        explicit_secret(&self.credential_encryption).map(str::to_owned)
    }

    fn credential_encryption_file(&self) -> Option<PathBuf> {
        self.credential_encryption_file
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
            .cloned()
    }

    fn console_ticket_signing_key_path(&self) -> Option<PathBuf> {
        self.console_ticket_signing_key_path
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
            .cloned()
    }

    fn console_ticket_verify_key_path(&self) -> Option<PathBuf> {
        self.console_ticket_verify_key_path
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
            .cloned()
    }

    fn validate_explicit(&self, include_control_plane_only: bool) -> Result<(), ConfigError> {
        let mut fields = vec![
            ("secrets.console_jwt", &self.console_jwt),
            ("secrets.agent_auth_token", &self.agent_auth_token),
        ];
        if include_control_plane_only {
            fields.push(("secrets.user_jwt", &self.user_jwt));
            fields.push(("secrets.credential_encryption", &self.credential_encryption));
        }
        for (name, value) in fields {
            if let Some(secret) = explicit_secret(value) {
                if secret_is_weak(secret) {
                    return Err(ConfigError::Invalid(format!(
                        "{name} must be at least 32 characters and must not be the \
                         development placeholder"
                    )));
                }
                // The agent token is carried as gRPC metadata. A non-ASCII
                // value would make `MetadataValue::try_from` fail at send
                // time and silently omit the header, so reject it at load
                // time with an actionable error instead.
                if name == "secrets.agent_auth_token"
                    && !secret.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
                {
                    return Err(ConfigError::Invalid(format!(
                        "{name} must contain only printable ASCII characters so it can be \
                         sent as gRPC metadata"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn ensure_distinct_secrets(secrets: &[(&str, &str)]) -> Result<(), ConfigError> {
    for (index, (left_name, left)) in secrets.iter().enumerate() {
        for (right_name, right) in secrets.iter().skip(index + 1) {
            if chv_common::constant_time_eq(left.as_bytes(), right.as_bytes()) {
                return Err(ConfigError::Invalid(format!(
                    "{left_name} and {right_name} must be distinct secrets; \
                     configure separate values under [secrets]"
                )));
            }
        }
    }
    Ok(())
}

fn validate_security_mode(security: &SecurityConfig) -> Result<(), ConfigError> {
    if security.production && security.allow_insecure_agent_auth {
        return Err(ConfigError::Invalid(
            "security.allow_insecure_agent_auth is forbidden when security.production = true; \
             it is a local-development bypass only"
                .to_string(),
        ));
    }
    if security.allow_insecure_agent_auth {
        tracing::warn!(
            "SECURITY: agent token authentication is DISABLED \
             (security.allow_insecure_agent_auth = true). Never use this in production."
        );
    }
    Ok(())
}

/// Fabric overlay (ADR-021) configuration for the network daemon.
///
/// When `enabled` is false (the default), `chv-nwd` runs bridge-only and every
/// fabric RPC fails closed. `state_dir` MUST be persistent (not under `/run`,
/// which is tmpfs): it holds the fabric ownership journal and the host's
/// WireGuard private key, which must survive reboots and fabric teardown.
#[derive(Debug, Clone, Deserialize)]
pub struct FabricNwdConfig {
    /// Master switch for the stretched-L2 fabric provider.
    #[serde(default)]
    pub enabled: bool,

    /// Durable state root (ownership journal, plan journal, WireGuard key).
    #[serde(default = "default_fabric_state_dir")]
    pub state_dir: PathBuf,

    /// Interface-name prefix for generated fabric objects (netns, WireGuard,
    /// veths). Bounded to 4 characters by the shared provider (IFNAMSIZ).
    #[serde(default = "default_fabric_name_prefix")]
    pub name_prefix: String,

    /// WireGuard listen port (shared Kubedo fabric convention).
    #[serde(default = "default_fabric_wireguard_port")]
    pub wireguard_port: u16,

    /// VXLAN destination port inside the tunnel.
    #[serde(default = "default_fabric_vxlan_port")]
    pub vxlan_port: u16,

    /// Tenant MTU used when a fabric plan omits it (underlay 1500 − 110 − 10).
    #[serde(default = "default_fabric_tenant_mtu")]
    pub default_tenant_mtu: u32,

    /// Fabric (WireGuard) MTU used when a fabric plan omits it.
    #[serde(default = "default_fabric_fabric_mtu")]
    pub default_fabric_mtu: u32,
}

impl Default for FabricNwdConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            state_dir: default_fabric_state_dir(),
            name_prefix: default_fabric_name_prefix(),
            wireguard_port: default_fabric_wireguard_port(),
            vxlan_port: default_fabric_vxlan_port(),
            default_tenant_mtu: default_fabric_tenant_mtu(),
            default_fabric_mtu: default_fabric_fabric_mtu(),
        }
    }
}

fn default_fabric_state_dir() -> PathBuf {
    PathBuf::from("/var/lib/chv/nwd/fabric")
}
fn default_fabric_name_prefix() -> String {
    "chv".to_string()
}
fn default_fabric_wireguard_port() -> u16 {
    65_001
}
fn default_fabric_vxlan_port() -> u16 {
    4789
}
fn default_fabric_tenant_mtu() -> u32 {
    1380
}
fn default_fabric_fabric_mtu() -> u32 {
    1440
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
    /// A cluster capability was requested while its feature gate is off.
    /// Mapped to `FEATURE_DISABLED` (HTTP 501 / gRPC `UNIMPLEMENTED`).
    #[error("feature disabled: {feature}")]
    FeatureDisabled { feature: &'static str },
    /// The declared `deployment.topology` does not match the actual listeners.
    /// Mapped to `TOPOLOGY_MISMATCH` (startup failure; runtime 409).
    #[error("topology mismatch: {0}")]
    TopologyMismatch(String),
}

/// Resolve the dedicated migration-signing secret from exactly one source:
/// an inline config value, a file, or an environment variable (in that
/// precedence after rejecting inline+file). Never logs the value.
///
/// A configured-but-empty source is a startup error, not "unset": silently
/// falling through would turn an operator typo into unauthenticated
/// migrations on the dev path or an opaque dispatch failure on the CP path.
pub fn resolve_migration_signing_secret(
    inline: Option<&str>,
    file: Option<&Path>,
    env_var: &str,
) -> Result<Option<Vec<u8>>, ConfigError> {
    if inline.is_some() && file.is_some() {
        return Err(ConfigError::Invalid(
            "migration signing_secret and signing_secret_file are mutually exclusive".to_string(),
        ));
    }

    let (secret, source) = if let Some(inline) = inline {
        (inline.to_string(), "config")
    } else if let Some(file) = file {
        let contents = std::fs::read_to_string(file)?;
        (contents.trim().to_string(), "file")
    } else {
        match std::env::var(env_var) {
            Ok(value) => (value, "environment"),
            Err(_) => return Ok(None),
        }
    };

    if secret.is_empty() {
        return Err(ConfigError::Invalid(format!(
            "migration signing secret from {source} is empty; refusing to start/run with \
             an unusable migration authorization secret"
        )));
    }
    if secret.len() < 32 {
        return Err(ConfigError::Invalid(format!(
            "migration signing secret from {source} is shorter than 32 bytes; use a \
             dedicated high-entropy secret (never the JWT/enrollment secret)"
        )));
    }
    Ok(Some(secret.into_bytes()))
}

#[derive(Debug, Clone, Deserialize)]
pub struct StordConfig {
    pub socket_path: PathBuf,
    pub runtime_dir: PathBuf,
    pub log_level: String,
    #[serde(default)]
    pub backend_allowlist: Vec<String>,
    #[serde(default)]
    pub path_allowlist: Vec<PathBuf>,
    #[serde(default)]
    pub device_allowlist: Vec<String>,
    pub metrics_bind: Option<String>,
    /// Storage backend type: "local" (default), "iscsi", "ceph", or "lvm".
    #[serde(default)]
    pub backend_type: Option<String>,
    /// Allowed migration destination hosts. Empty = allow all.
    #[serde(default)]
    pub migration_dest_allowlist: Vec<String>,
    /// iSCSI backend configuration (required when backend_type = "iscsi").
    #[serde(default)]
    pub iscsi: Option<StordIscsiConfig>,
    /// Ceph RBD backend configuration (required when backend_type = "ceph").
    #[serde(default)]
    pub ceph: Option<StordCephConfig>,
    /// LVM backend configuration (required when backend_type = "lvm").
    /// The value is the volume group name.
    #[serde(default)]
    pub lvm_volume_group: Option<String>,
    /// Storage migration configuration. `migration.enabled = true` requires
    /// at least one of the two halves — client identity fields and/or
    /// receiver fields — each all-or-nothing, validated at startup
    /// (fail-closed). Disabled (default) means migration actions are
    /// unavailable rather than downgraded. See `docs/specs` migration ADR
    /// and issues #232, #401.
    #[serde(default)]
    pub migration: StordMigrationConfig,
    /// Storage feature gates (`[storage.nfs] enabled = true`). E07 consumes
    /// this to expose the interim NFS class; default off.
    #[serde(default)]
    pub storage: StorageFeatures,
}

/// Storage migration configuration.
///
/// Explicitly distinguishes "migration disabled" (daemon may start without
/// credentials; migration actions fail unavailable) from "migration enabled but
/// broken" (missing/invalid TLS material is a startup error).
#[derive(Debug, Clone, Deserialize)]
pub struct StordMigrationConfig {
    /// Master switch. When `true`, at least one half below must be
    /// configured: the client identity fields (source half) and/or the
    /// receiver fields (destination half) — each half is all-or-nothing and
    /// validated at startup; neither half configured is a startup error
    /// (issue #401). When `false`, the daemon starts without migration
    /// credentials and any field set anywhere in this section is a startup
    /// error.
    #[serde(default)]
    pub enabled: bool,
    /// PEM client/node certificate path (issued by the CHV CA). Source
    /// (outbound-migration) half: the four client fields are all-or-nothing
    /// among themselves and independently optional as a set — omitting all
    /// four under `enabled = true` configures a destination-only stord that
    /// never initiates migrations (issue #401).
    #[serde(default)]
    pub client_cert_path: Option<PathBuf>,
    /// PEM client private key path (all-or-nothing with the other client
    /// fields).
    #[serde(default)]
    pub client_key_path: Option<PathBuf>,
    /// PEM CA bundle used to validate the migration destination
    /// (all-or-nothing with the other client fields).
    #[serde(default)]
    pub ca_cert_path: Option<PathBuf>,
    /// Expected destination server name used for certificate validation.
    /// Must match the destination certificate's DNS SAN / identity
    /// (all-or-nothing with the other client fields).
    #[serde(default)]
    pub dest_server_name: Option<String>,
    /// TCP address for the migration receiver mTLS listener (server half,
    /// issue #390), e.g. `"127.0.0.1:50052"`. Kept as a raw String here and
    /// parsed/validated by the fail-closed startup loader
    /// (`load_migration_server_tls`); no cross-field validation in this crate.
    /// Unset (default) means this stord is migration-source-only and never
    /// accepts inbound migrations. NOTE: the receiver fields take effect only
    /// when `migration.enabled = true`; setting any of them with
    /// `enabled = false` is a startup error (fail-closed) — `enabled` is the
    /// single master switch for both halves of migration TLS.
    #[serde(default)]
    pub listen_addr: Option<String>,
    /// PEM server certificate path for the migration receiver listener
    /// (validated at startup, all-or-nothing with the other receiver fields).
    #[serde(default)]
    pub server_cert_path: Option<PathBuf>,
    /// PEM server private key path for the migration receiver listener.
    #[serde(default)]
    pub server_key_path: Option<PathBuf>,
    /// PEM CA bundle used to authenticate migration peers (client
    /// certificates) on the receiver listener.
    #[serde(default)]
    pub client_ca_path: Option<PathBuf>,
    /// This stord's node id, used to verify that a migration authorization
    /// (issue #663) names THIS node as the destination. Required when a
    /// receiver half is configured and authorization is not explicitly
    /// disabled; must match the owning agent's `node_id`.
    #[serde(default)]
    pub node_id: Option<String>,
    /// Dedicated HMAC secret for migration authorizations (issue #663).
    /// Never the user JWT/enrollment secret. Prefer `signing_secret_file`;
    /// the value is never logged. With a receiver half configured, one of
    /// `signing_secret`, `signing_secret_file`, or the
    /// `CHV_MIGRATION_SIGNING_SECRET` environment variable is required
    /// unless `allow_insecure_unauthenticated = true` is set explicitly.
    #[serde(default)]
    pub signing_secret: Option<String>,
    /// File containing the dedicated migration-signing secret (trimmed).
    /// Mutually exclusive with `signing_secret`. The file should be
    /// root:chv 0640 (same posture as the TLS key material).
    #[serde(default)]
    pub signing_secret_file: Option<PathBuf>,
    /// Explicit development-only escape hatch (issue #663). When true,
    /// inbound migration streams do not require a control-plane token.
    /// NEVER enable this in production: any CA-certified peer could create
    /// receiving volumes. Default false = fail closed.
    #[serde(default)]
    pub allow_insecure_unauthenticated: bool,
    /// Maximum number of concurrently active inbound receiving migrations
    /// **on this destination node** (issue #663). Default 16 (enough for a
    /// VM with up to 16 attached volumes). The ceiling is aggregate across
    /// all peers, not per VM. Rejected migrations never reach
    /// `create_receiving_volume`.
    #[serde(default = "default_max_inflight_receiving")]
    pub max_inflight_receiving: usize,
    /// Maximum total bytes reserved by concurrently active inbound
    /// receiving migrations **on this destination node** (issue #663).
    /// Default 64 TiB; the sum of every stream's token-authorized size,
    /// not a per-VM limit. Still a hard DoS bound on receiving-volume
    /// creation.
    #[serde(default = "default_max_inflight_receiving_bytes")]
    pub max_inflight_receiving_bytes: u64,
}

fn default_max_inflight_receiving() -> usize {
    16
}

fn default_max_inflight_receiving_bytes() -> u64 {
    64 * 1024 * 1024 * 1024 * 1024
}

impl Default for StordMigrationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            client_cert_path: None,
            client_key_path: None,
            ca_cert_path: None,
            dest_server_name: None,
            listen_addr: None,
            server_cert_path: None,
            server_key_path: None,
            client_ca_path: None,
            node_id: None,
            signing_secret: None,
            signing_secret_file: None,
            allow_insecure_unauthenticated: false,
            max_inflight_receiving: default_max_inflight_receiving(),
            max_inflight_receiving_bytes: default_max_inflight_receiving_bytes(),
        }
    }
}

/// iSCSI backend configuration embedded in StordConfig.
#[derive(Debug, Clone, Deserialize)]
pub struct StordIscsiConfig {
    pub portal: String,
    pub target_iqn: String,
    pub initiator_name: String,
    pub chap_username: Option<String>,
    pub chap_secret: Option<String>,
}

/// Ceph RBD backend configuration embedded in StordConfig.
#[derive(Debug, Clone, Deserialize)]
pub struct StordCephConfig {
    #[serde(default = "default_ceph_cluster_name")]
    pub cluster_name: String,
    pub pool_name: String,
    pub user: String,
    pub keyring_path: String,
    pub monitors: String,
}

fn default_ceph_cluster_name() -> String {
    "ceph".to_string()
}

impl Default for StordConfig {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from("/run/chv/stord/api.sock"),
            runtime_dir: PathBuf::from("/var/lib/chv/storage/localdisk"),
            log_level: "info".to_string(),
            backend_allowlist: vec![],
            path_allowlist: vec![
                PathBuf::from("/var/lib/chv/storage/localdisk"),
                PathBuf::from("/var/lib/chv/storage/lvm"),
                PathBuf::from("/var/lib/chv/agent"),
            ],
            device_allowlist: vec!["/dev/dm-*".to_string(), "/dev/mapper/*".to_string()],
            metrics_bind: None,
            backend_type: None,
            migration_dest_allowlist: vec![],
            iscsi: None,
            ceph: None,
            lvm_volume_group: None,
            migration: StordMigrationConfig::default(),
            storage: StorageFeatures::default(),
        }
    }
}

pub fn load_stord_config(path: Option<&Path>) -> Result<StordConfig, ConfigError> {
    let mut cfg = StordConfig::default();
    if let Some(p) = path {
        let text = std::fs::read_to_string(p)?;
        cfg = toml::from_str(&text)?;
    }
    cfg.storage.validate()?;
    Ok(cfg)
}

#[derive(Debug, Clone, Deserialize)]
pub struct NwdConfig {
    pub socket_path: PathBuf,
    pub runtime_dir: PathBuf,
    pub log_level: String,
    pub metrics_bind: Option<String>,
    /// VXLAN overlay network settings.
    #[serde(default)]
    pub overlay: OverlayConfig,
    /// eBPF policy engine settings.
    #[serde(default)]
    pub ebpf: EbpfConfig,
    /// Stretched-L2 fabric (ADR-021) settings.
    #[serde(default)]
    pub fabric: FabricNwdConfig,
    /// Network feature gates (`[network.vlan] enabled = true`). E03 consumes
    /// this to permit access-mode VLAN realization; default off.
    #[serde(default)]
    pub network: NetworkFeatures,
}

impl Default for NwdConfig {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from("/run/chv/nwd/api.sock"),
            runtime_dir: PathBuf::from("/run/chv/nwd"),
            log_level: "info".to_string(),
            metrics_bind: None,
            overlay: OverlayConfig::default(),
            ebpf: EbpfConfig::default(),
            fabric: FabricNwdConfig::default(),
            network: NetworkFeatures::default(),
        }
    }
}

pub fn load_nwd_config(path: Option<&Path>) -> Result<NwdConfig, ConfigError> {
    let mut cfg = NwdConfig::default();
    if let Some(p) = path {
        let text = std::fs::read_to_string(p)?;
        cfg = toml::from_str(&text)?;
    }
    cfg.network.validate()?;
    Ok(cfg)
}

/// How `chv-agent` establishes lifecycle authority.
///
/// The compiled/serde default is [`AgentAuthorityMode::CoreManaged`] so that a
/// config which omits the key fails closed: `legacy` is the fail-open mutation
/// surface (network applies swallow errors) and must be an explicit opt-in.
/// Every shipped configuration already selects `core-managed`.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentAuthorityMode {
    Legacy,
    CoreNative,
    #[default]
    CoreManaged,
}

/// #1064: upper bound for `AgentConfig::boot_liveness_timeout_secs`.
/// The legacy agent RPC path awaits the gate synchronously, so the control
/// plane's dispatch deadline for start/reboot is sized from this value
/// (`LIFECYCLE_BOOT_RPC_TIMEOUT` in `chv-controlplane-service`).
pub const MAX_BOOT_LIVENESS_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Deserialize)]
pub struct AgentConfig {
    #[serde(default)]
    pub authority_mode: AgentAuthorityMode,
    pub socket_path: PathBuf,
    pub runtime_dir: PathBuf,
    /// Configured host firmware image registered into this node's managed
    /// boot-artifact store at startup (#1253, ADR-022). Defaults to the same
    /// path as the control plane's `firmware_path`, since a single-host
    /// install serves both roles on one host.
    #[serde(default = "default_agent_firmware_path")]
    pub firmware_path: PathBuf,
    pub log_level: String,
    pub control_plane_addr: String,
    pub stord_socket: PathBuf,
    pub nwd_socket: PathBuf,
    pub chv_binary_path: PathBuf,
    pub stord_binary_path: PathBuf,
    pub nwd_binary_path: PathBuf,
    pub cache_path: PathBuf,
    #[serde(default = "default_core_store_path")]
    pub core_store_path: PathBuf,
    #[serde(default = "default_core_api_socket_path")]
    pub core_api_socket_path: PathBuf,
    #[serde(default = "default_core_archive_path")]
    pub core_archive_path: PathBuf,
    pub node_id: String,
    pub metrics_bind: Option<String>,
    pub tls_cert_path: Option<PathBuf>,
    pub tls_key_path: Option<PathBuf>,
    pub ca_cert_path: Option<PathBuf>,
    /// Trust anchor for the control-plane TLS **server** certificate
    /// (ADR-029 §3). Must be the control-plane server CA, never the node CA.
    /// Required when `deployment.topology = multi-host`; when unset the
    /// agent falls back to the enrolled/bootstrap CA (single-host
    /// compatibility).
    #[serde(default)]
    pub control_plane_ca_cert_path: Option<PathBuf>,
    pub bootstrap_token_path: Option<PathBuf>,
    #[serde(default = "default_storage_base_dir")]
    pub storage_base_dir: PathBuf,
    /// Paths preserved in the supervisor-generated chv-stord.toml's
    /// `path_allowlist` when the agent respawns stord (#376). Empty omits
    /// the key — stord then allows all locator paths (the pre-#376
    /// behavior, kept as the default). Deployments relying on stord's
    /// path confinement set this to mirror their stord config (it must
    /// cover the volume locator dir, e.g. storage_base_dir, and any
    /// image/seed dirs the control plane references).
    #[serde(default)]
    pub stord_path_allowlist: Vec<PathBuf>,
    /// #1213: node-local allowlist of directories that may contain admin-
    /// approved ISO media source files. Empty (the default) fails closed for
    /// every ISO media attach until an operator configures at least one root.
    #[serde(default)]
    pub media_roots: Vec<PathBuf>,
    /// Operator's `stord.toml`, passed through verbatim when the
    /// supervisor must respawn stord (#385): the respawned daemon is
    /// exec'd with this file instead of a supervisor-generated config,
    /// so every operator key (`runtime_dir`, `backend_type`,
    /// `device_allowlist`, `[migration]`, …) survives respawn. The
    /// supervisor validates only that the file parses and its
    /// `socket_path` matches [`AgentConfig::stord_socket`] — on any
    /// mismatch or read/parse failure it falls back to today's
    /// generated config with a loud warn (never worse than status
    /// quo). `None` (default) keeps the historical generated-config
    /// respawn byte-exactly. Requires the agent user to be able to
    /// read the file (the standard install grants this via the
    /// `chv-stord` group).
    #[serde(default)]
    pub stord_config_path: Option<PathBuf>,
    /// Operator's `nwd.toml`, passed through verbatim when the
    /// supervisor must respawn nwd (#504, mirroring #385's stord
    /// pass-through): the respawned daemon is exec'd with this file
    /// instead of a supervisor-generated config, so every operator
    /// key (`metrics_bind`, the `[overlay]`, `[ebpf]` and `[fabric]`
    /// blocks, and future keys) survives respawn. The supervisor
    /// validates only that the file parses and its `socket_path`
    /// matches [`AgentConfig::nwd_socket`] — on any mismatch or
    /// read/parse failure it falls back to today's generated config
    /// with a loud warn (never worse than status quo). `None`
    /// (default) keeps the historical generated-config respawn
    /// byte-exactly. Requires the agent user to be able to read the
    /// file (the standard install grants this: nwd.toml is owned
    /// `root:chv 0640`).
    #[serde(default)]
    pub nwd_config_path: Option<PathBuf>,
    #[serde(default = "default_console_bind")]
    pub console_bind: String,
    /// Whether this agent serves the legacy VM serial-console WebSocket
    /// endpoint. Defaults to `true` for legacy/all-in-one installs. Joined
    /// compute nodes set this to `false`: they do not receive the shared
    /// console JWT secret, and the legacy listener/HS256 fallback stays
    /// unavailable. Hardened managed console/boot-log RPCs still require
    /// `[secrets] console_ticket_verify_key_path` (ADR-029 §6.1).
    #[serde(default = "default_console_enabled")]
    pub console_enabled: bool,
    #[serde(default = "default_agent_jwt_secret")]
    pub jwt_secret: String,
    /// Per-purpose secrets (#662). `console_jwt` must match the control
    /// plane's value; `agent_auth_token` is the legacy shared bearer token
    /// retained for single-host compatibility with nodes/agents that have no
    /// per-node credential (#1054). New/multi-host dispatch uses a per-node
    /// credential issued at enrollment/rotation instead. Both may instead be
    /// derived from the same legacy `jwt_secret` on a single-host install.
    #[serde(default)]
    pub secrets: SecretsConfig,
    /// Production/development security switches (#662). Production is the
    /// default: the unauthenticated agent bypass is refused.
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub watchdog: BootWatchdogAgentConfig,
    /// #1064: how long a fresh boot/reboot may wait for the Linux kernel
    /// banner (`Linux version`) on the serial console before the agent reports
    /// the typed `BOOT_DID_NOT_EXECUTE` failure. Default 60 s; accepted range
    /// `1..=MAX_BOOT_LIVENESS_TIMEOUT_SECS` (`1..=120`). Raise it for slower
    /// firmware or nested/virtualized hosts where a legitimate UEFI boot can
    /// print the banner after 15 s. Values outside the range are refused at
    /// startup rather than silently clamped; the gate stays fail-closed.
    #[serde(default = "default_boot_liveness_timeout_secs")]
    pub boot_liveness_timeout_secs: u64,
    /// Development-only gate for the control plane's explicit tokenless
    /// disk-migration marker (issue #663). The control plane must ALSO have
    /// `migration.allow_insecure_unauthenticated = true`, the destination
    /// stord must run its own insecure mode, and this agent must set this
    /// flag; otherwise a volume with no per-volume authorization is refused
    /// before `TriggerDiskMigration`. Never enable in production.
    #[serde(default)]
    pub allow_insecure_migration_dispatch: bool,
    /// Declared deployment shape (ADR-029 §7). Defaults to single-host.
    #[serde(default)]
    pub deployment: DeploymentConfig,
    /// `[agent.grpc]`: node TCP listener declaration. Refused unless
    /// `deployment.topology = multi-host`; E01 implements the listener.
    #[serde(default)]
    pub agent: AgentListenerSection,
    /// `[cluster] enabled = true`: the cluster-1.0 program master gate.
    #[serde(default)]
    pub cluster: FeatureGate,
    /// `[migration.live]` node-side gate (E09).
    #[serde(default)]
    pub migration: MigrationFeatures,
    /// Storage feature gates (`[storage.nfs]`).
    #[serde(default)]
    pub storage: StorageFeatures,
    /// Network feature gates (`[network.vlan]`).
    #[serde(default)]
    pub network: NetworkFeatures,
    /// `[ha] enabled = true`: HA-lite (E12).
    #[serde(default)]
    pub ha: FeatureGate,
    /// `[backup] enabled = true`: backup/restore v1 (E11).
    #[serde(default)]
    pub backup: FeatureGate,
}

/// Node-level guest-liveness (boot) watchdog settings, from the agent
/// config's `[watchdog]` section. The watchdog detects the frozen-guest
/// condition CH v43's serial-manager defect produces (§ evidence:
/// a mid-burst serial-client death silently kills the manager; the guest
/// freezes mid-boot while `vm.info` keeps reporting Running) and recovers
/// it with `vm.reboot`, which also re-creates the serial manager and
/// restores console capture.
///
/// Detection is marker-based: a boot is complete when `boot_marker`
/// (default `systemd-logind`) appears in the VM's console capture after
/// the current boot's kernel banner (a re-spawned VMM or an agent-driven
/// reboot starts a fresh boot at a recorded byte offset — earlier
/// boots' markers never count). A console that has stalled (no new
/// bytes) with no marker on a Running VM triggers the reboot; a console
/// that wraps or truncates (the 10 MiB capture cap, a graceful stop)
/// never looks frozen on its own.
///
/// OPT-IN by design: a marker-based detector cannot distinguish a frozen
/// boot from a legitimately quiet guest whose image never prints the
/// marker (non-systemd/minimal images — set `boot_marker` accordingly or
/// leave the watchdog disabled), nor from an adopted long-running guest
/// whose console wrapped past its banner. Reboots are bounded by
/// `max_reboots` per unhealthy episode, and a declined or failed reboot
/// never consumes budget it did not earn.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BootWatchdogAgentConfig {
    /// Master switch. Default: disabled.
    #[serde(default)]
    pub enabled: bool,
    /// The boot-complete marker string searched for in the console
    /// capture after the most recent kernel banner. Default
    /// `systemd-logind` (present exactly twice per systemd boot:
    /// Starting + Started lines).
    #[serde(default = "default_watchdog_boot_marker")]
    pub boot_marker: String,
    /// Seconds of no new console bytes (with the boot-complete marker
    /// absent and the VMM alive) before the reboot fires. Default 120 —
    /// far above a healthy boot's quiet gaps on the reference stack.
    #[serde(default = "default_watchdog_stall_secs")]
    pub stall_secs: u64,
    /// Maximum watchdog reboots per unhealthy episode before standing
    /// down (operator territory). Default 2.
    #[serde(default = "default_watchdog_max_reboots")]
    pub max_reboots: u32,
    /// Seconds of continuous marker-healthy state after which the
    /// reboot budget resets. Default 900 (15 minutes).
    #[serde(default = "default_watchdog_healthy_reset_secs")]
    pub healthy_reset_secs: u64,
}

impl Default for BootWatchdogAgentConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            boot_marker: default_watchdog_boot_marker(),
            stall_secs: default_watchdog_stall_secs(),
            max_reboots: default_watchdog_max_reboots(),
            healthy_reset_secs: default_watchdog_healthy_reset_secs(),
        }
    }
}

fn default_watchdog_boot_marker() -> String {
    "systemd-logind".to_string()
}

fn default_watchdog_stall_secs() -> u64 {
    120
}

fn default_watchdog_max_reboots() -> u32 {
    2
}

fn default_watchdog_healthy_reset_secs() -> u64 {
    900
}

fn default_boot_liveness_timeout_secs() -> u64 {
    60
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            authority_mode: AgentAuthorityMode::default(),
            socket_path: PathBuf::from("/run/chv/agent/api.sock"),
            runtime_dir: PathBuf::from("/var/lib/chv/agent"),
            firmware_path: default_agent_firmware_path(),
            log_level: "info".to_string(),
            control_plane_addr: "https://localhost:8443".to_string(),
            stord_socket: PathBuf::from("/run/chv/stord/api.sock"),
            nwd_socket: PathBuf::from("/run/chv/nwd/api.sock"),
            chv_binary_path: PathBuf::from("/usr/bin/cloud-hypervisor"),
            stord_binary_path: PathBuf::from("/usr/bin/chv-stord"),
            nwd_binary_path: PathBuf::from("/usr/bin/chv-nwd"),
            cache_path: PathBuf::from("/var/lib/chv/cache/agent-cache.json"),
            core_store_path: default_core_store_path(),
            core_api_socket_path: default_core_api_socket_path(),
            core_archive_path: default_core_archive_path(),
            node_id: String::new(),
            metrics_bind: None,
            tls_cert_path: None,
            tls_key_path: None,
            ca_cert_path: None,
            control_plane_ca_cert_path: None,
            bootstrap_token_path: None,
            storage_base_dir: PathBuf::from("/var/lib/chv/storage"),
            stord_path_allowlist: vec![],
            media_roots: vec![],
            stord_config_path: None,
            nwd_config_path: None,
            console_bind: default_console_bind(),
            console_enabled: default_console_enabled(),
            jwt_secret: default_agent_jwt_secret(),
            secrets: SecretsConfig::default(),
            security: SecurityConfig::default(),
            watchdog: BootWatchdogAgentConfig::default(),
            boot_liveness_timeout_secs: default_boot_liveness_timeout_secs(),
            allow_insecure_migration_dispatch: false,
            deployment: DeploymentConfig::default(),
            agent: AgentListenerSection::default(),
            cluster: FeatureGate::default(),
            migration: MigrationFeatures::default(),
            storage: StorageFeatures::default(),
            network: NetworkFeatures::default(),
            ha: FeatureGate::default(),
            backup: FeatureGate::default(),
        }
    }
}

fn default_core_store_path() -> PathBuf {
    PathBuf::from("/var/lib/chv/agent/core.db")
}

fn default_core_api_socket_path() -> PathBuf {
    PathBuf::from("/run/chv/core/core-v1.sock")
}

fn default_core_archive_path() -> PathBuf {
    PathBuf::from("/var/lib/chv/agent/node-cache-v1.archive")
}

fn default_storage_base_dir() -> PathBuf {
    PathBuf::from("/var/lib/chv/storage")
}

fn default_agent_firmware_path() -> PathBuf {
    PathBuf::from(DEFAULT_CONTROLPLANE_FIRMWARE_PATH)
}

fn default_console_bind() -> String {
    "127.0.0.1:8444".to_string()
}

fn default_console_enabled() -> bool {
    true
}

fn default_agent_jwt_secret() -> String {
    "chv-dev-secret-change-in-production".to_string()
}

pub fn load_agent_config(path: Option<&Path>) -> Result<AgentConfig, ConfigError> {
    let mut cfg = AgentConfig::default();
    if let Some(p) = path {
        let text = std::fs::read_to_string(p)?;
        cfg = toml::from_str(&text)?;
    }
    // Legacy mode is a frozen, single-host compatibility path (#1050, ADR-050).
    // Reject cluster-1.0 features before any secret materialization or other
    // startup validation side effects so a new feature can never be enabled on
    // the legacy authority path.
    cfg.validate_authority_mode_features()?;
    materialize_agent_jwt_secret(&mut cfg);
    cfg.validate_secrets()?;
    cfg.validate_deployment()?;
    cfg.storage.validate()?;
    cfg.network.validate()?;
    cfg.validate_migration()?;
    if !(1..=MAX_BOOT_LIVENESS_TIMEOUT_SECS).contains(&cfg.boot_liveness_timeout_secs) {
        return Err(ConfigError::Invalid(format!(
            "boot_liveness_timeout_secs must be within 1..={MAX_BOOT_LIVENESS_TIMEOUT_SECS}, \
             got {}; the boot-liveness gate is bounded and fail-closed, so zero is not a way \
             to disable it, and the maximum keeps the window inside the control plane's \
             start/reboot dispatch deadline",
            cfg.boot_liveness_timeout_secs
        )));
    }
    Ok(cfg)
}

impl AgentConfig {
    /// Enforce the #1050 feature freeze on the legacy authority path.
    ///
    /// New work is core-managed only. `legacy` remains available as a
    /// single-host compatibility adapter for existing nodes, but it MUST NOT
    /// compose cluster-1.0 features or multi-host transport. Run by
    /// [`load_agent_config`]; kept public so startup code can re-check a
    /// programmatically constructed config.
    pub fn validate_authority_mode_features(&self) -> Result<(), ConfigError> {
        if self.authority_mode != AgentAuthorityMode::Legacy {
            return Ok(());
        }
        let mut fenced = Vec::new();
        if self.cluster.enabled {
            fenced.push("cluster.enabled");
        }
        if self.migration.live.enabled {
            fenced.push("migration.live.enabled");
        }
        if self.storage.nfs.enabled {
            fenced.push("storage.nfs.enabled");
        }
        if self.network.vlan.enabled {
            fenced.push("network.vlan.enabled");
        }
        if self.ha.enabled {
            fenced.push("ha.enabled");
        }
        if self.backup.enabled {
            fenced.push("backup.enabled");
        }
        if self.deployment.topology != DeploymentTopology::SingleHost {
            fenced.push("deployment.topology = multi-host");
        }
        if fenced.is_empty() {
            return Ok(());
        }
        Err(ConfigError::Invalid(format!(
            "authority_mode = legacy is a frozen single-host compatibility path and refuses \
             cluster-1.0 features: {}; new features are core-managed only. Set \
             authority_mode = \"core-managed\" (or remove the legacy-only feature opt-in). \
             See ADR-050 and docs/specs/ops/mode-feature-matrix.md",
            fenced.join(", ")
        )))
    }

    /// Validate the agent's `[migration]` section. Run by
    /// [`load_agent_config`]; kept public so startup code can re-check a
    /// programmatically constructed config.
    ///
    /// An unset `advertise_address` is valid (it refuses every shared-storage
    /// migration at the control plane and at this agent's destination role),
    /// but a configured value must parse as an IPv4 literal.
    pub fn validate_migration(&self) -> Result<(), ConfigError> {
        self.migration.parsed_advertise_address().map(|_| ())
    }

    /// Console JWT signing key. Explicit `[secrets] console_jwt` wins;
    /// otherwise it is derived from the legacy `jwt_secret` with domain
    /// separation, matching the control plane's derived value on a
    /// single-host install.
    pub fn effective_console_jwt_secret(&self) -> String {
        self.secrets.console_jwt(&self.jwt_secret)
    }

    /// Optional path to the control-plane Ed25519 public key used to verify
    /// hardened console/boot-log tickets (#1348). `None` keeps the legacy
    /// shared HS256 loopback/single-host compatibility mode.
    pub fn console_ticket_verify_key_path(&self) -> Option<PathBuf> {
        self.secrets.console_ticket_verify_key_path()
    }

    /// Whether this agent serves console/boot-log RPCs and advertises
    /// `console.rpc-v1`.
    ///
    /// A configured per-node Ed25519 verification key enables the hardened
    /// managed console even when the legacy WebSocket listener
    /// (`console_enabled`) is disabled, which is the joined-node posture.
    /// Without a verification key, only the legacy HS256 compatibility path
    /// on an enabled single-host node is available; disabled and multi-host
    /// nodes fail closed with typed `CONSOLE_UNAVAILABLE` and never fall back
    /// to the shared or placeholder secret.
    pub fn console_rpc_available(&self) -> bool {
        self.console_ticket_verify_key_path().is_some()
            || (self.console_enabled && self.deployment.topology != DeploymentTopology::MultiHost)
    }

    /// Legacy shared bearer token retained for single-host compatibility
    /// with nodes/agents that have no per-node credential (#1054).
    /// Explicit `[secrets] agent_auth_token` wins; otherwise this is a
    /// distinct domain-separated derivation of the legacy master. New and
    /// multi-host dispatch uses a per-node credential minted at enrollment
    /// and rotated with the node certificate; the shared token is never sent
    /// on the multi-host path.
    pub fn effective_agent_auth_token(&self) -> String {
        self.secrets.agent_auth_token(&self.jwt_secret)
    }

    /// Fail-closed validation of the #662 secret split. Run by
    /// [`load_agent_config`]; kept public so startup code can re-check a
    /// programmatically constructed config.
    pub fn validate_secrets(&self) -> Result<(), ConfigError> {
        validate_security_mode(&self.security)?;
        // The agent never uses `user_jwt` or `credential_encryption`; skip
        // validating control-plane-only keys it would not consume, so a
        // weak value in agent.toml cannot block startup confusingly.
        self.secrets.validate_explicit(false)?;
        if self.security.allow_insecure_agent_auth || !self.console_enabled {
            // A join-mode node has no console endpoint and authenticates with
            // its per-node credential, so it neither requires nor derives a
            // shared JWT secret. Explicitly configured per-purpose secrets are
            // still shape-checked above.
            return Ok(());
        }
        let console = self.effective_console_jwt_secret();
        let agent = self.effective_agent_auth_token();
        if secret_is_weak(&console) || secret_is_weak(&agent) {
            return Err(ConfigError::Invalid(
                "console/agent secrets must be at least 32 characters".to_string(),
            ));
        }
        ensure_distinct_secrets(&[
            ("secrets.console_jwt (effective)", console.as_str()),
            ("secrets.agent_auth_token (effective)", agent.as_str()),
        ])
    }

    /// Validate the agent half of the ADR-029 deployment declaration,
    /// including the topology-dependent trust requirements: multi-host needs
    /// a dedicated control-plane server CA and refuses the development-only
    /// insecure authentication bypass.
    pub fn validate_deployment(&self) -> Result<(), ConfigError> {
        self.deployment.validate_agent(self.agent.grpc.as_ref())?;
        if self.deployment.topology != DeploymentTopology::MultiHost {
            return Ok(());
        }
        if self.control_plane_ca_cert_path.is_none() {
            return Err(ConfigError::TopologyMismatch(
                "deployment.topology = multi-host requires control_plane_ca_cert_path: the \
                 control-plane TLS server certificate must chain to a dedicated control-plane \
                 server CA that is never the node CA (ADR-029 §3)"
                    .to_string(),
            ));
        }
        if self.security.allow_insecure_agent_auth {
            return Err(ConfigError::TopologyMismatch(
                "deployment.topology = multi-host refuses security.allow_insecure_agent_auth = \
                 true; the bypass is local-development only and MUST NOT be used on a multi-host \
                 deployment (ADR-029 §1)"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

fn materialize_agent_jwt_secret(cfg: &mut AgentConfig) {
    // main.rs constructs ConsoleServer (the console_jwt consumer) in legacy
    // and core-managed modes, so a default or short secret must not survive
    // config load in either. Core-native returns into run_core_native before
    // the console exists: no in-process consumer, so the configured value is
    // left untouched and no secret is minted on disk.
    if cfg.authority_mode != AgentAuthorityMode::CoreNative
        && cfg.console_enabled
        && (cfg.jwt_secret == DEV_SECRET || cfg.jwt_secret.len() < 32)
    {
        cfg.jwt_secret = resolve_jwt_secret(&cfg.jwt_secret, "agent");
    }
}

const DEFAULT_CONTROLPLANE_GRPC_BIND: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 8443);
const DEFAULT_CONTROLPLANE_HTTP_BIND: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), 8080);
const DEFAULT_CONTROLPLANE_LOG_LEVEL: &str = "info";
const DEFAULT_CONTROLPLANE_RUNTIME_DIR: &str = "/run/chv/controlplane";
const DEFAULT_CONTROLPLANE_DATABASE_URL: &str = "sqlite:///var/lib/chv/controlplane.db";
const DEFAULT_CONTROLPLANE_MIGRATIONS_DIR: &str = "cmd/chv-controlplane/migrations";
const DEFAULT_CONTROLPLANE_DB_MAX_CONNECTIONS: u32 = 16;
const DEFAULT_CONTROLPLANE_DB_MIN_CONNECTIONS: u32 = 1;
const DEFAULT_CONTROLPLANE_DB_ACQUIRE_TIMEOUT_SECS: u64 = 5;
const DEFAULT_CONTROLPLANE_DB_IDLE_TIMEOUT_SECS: u64 = 300;
const DEFAULT_CONTROLPLANE_DB_MAX_LIFETIME_SECS: u64 = 1800;
const DEFAULT_CONTROLPLANE_AGENT_SOCKET_PATTERN: &str = "/run/chv/agent/api.sock";
const DEFAULT_CONTROLPLANE_KERNEL_PATH: &str = "/var/lib/chv/vmlinux";
const DEFAULT_CONTROLPLANE_FIRMWARE_PATH: &str = "/var/lib/chv/hypervisor-fw";
const DEFAULT_CONTROLPLANE_WEBUI_DIR: &str = "/usr/share/chv/ui";

/// Static Web UI serving (`[webui]`, issue #447 — decision D3 target,
/// `docs/DEPLOYMENT-ARCHITECTURE.md` §8 D3).
///
/// `enabled` defaults to `false` (fail-closed): the control plane serves
/// no static assets unless the operator opts in — no new serving surface
/// appears on the HTTP listener by default. `dir` defaults to the
/// packaged UI tree (`packaging/nfpm/chv-controlplane.yaml` installs
/// `ui/build/` at `/usr/share/chv/ui`; `scripts/install.sh` uses
/// `/opt/chv/ui` and enables the section for its own tree).
#[derive(Debug, Clone, Deserialize)]
pub struct WebUiConfig {
    /// Master switch. Default: disabled.
    #[serde(default)]
    pub enabled: bool,

    /// Root of the built UI tree (`index.html` at its root). When
    /// enabled, non-reserved request paths are served from this
    /// directory with an SPA fallback to `index.html`.
    #[serde(default = "default_webui_dir")]
    pub dir: PathBuf,
}

impl Default for WebUiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: default_webui_dir(),
        }
    }
}

fn default_webui_dir() -> PathBuf {
    PathBuf::from(DEFAULT_CONTROLPLANE_WEBUI_DIR)
}

/// Durable privileged-mutation audit log retention (`[audit]`, #658).
///
/// The audit table lives in the control-plane database and is swept by
/// a bounded periodic worker in the control plane. `retention_days`
/// defaults to 365 days: conservative (long enough for incident review)
/// but bounded. A retention value below one day is rejected by the
/// config loader so a typo cannot silently erase a day's trail.
#[derive(Debug, Clone, Deserialize)]
pub struct AuditConfig {
    #[serde(default = "default_audit_retention_days")]
    pub retention_days: u64,
    /// Sweep cadence. Floored at 60 seconds by the worker to keep a tiny
    /// interval from turning retention into a busy loop.
    #[serde(default = "default_audit_sweep_interval_secs")]
    pub sweep_interval_secs: u64,
    /// Hard ceiling on `audit_log` rows. After every age sweep the
    /// worker prunes the table down to its `max_rows` NEWEST rows, so
    /// a row flood that ages out slower than it arrives (e.g. an
    /// anonymous-denial flood — denials are always recorded) still
    /// cannot grow the SQLite database without bound (#658 review M2).
    #[serde(default = "default_audit_max_rows")]
    pub max_rows: u64,
    /// Transactional audit outbox dispatch cadence (#706 half 1).
    /// Default **1 second** — the bound on how long a committed
    /// mutation's row can stay invisible to the admin audit API once a
    /// path is adopted. Rejected below 1 s (a zero interval would busy
    /// loop). The worker itself is always mounted; with no adopted path
    /// the outbox stays empty and this setting changes nothing.
    #[serde(default = "default_audit_outbox_dispatch_interval_secs")]
    pub outbox_dispatch_interval_secs: u64,
    /// How long **dispatched** audit-outbox rows are kept for operator
    /// inspection before pruning (default **7 days**, validated
    /// 1..=365). Pending rows are never pruned; `audit_log` retention
    /// is separate and unchanged.
    #[serde(default = "default_audit_outbox_retention_days")]
    pub outbox_retention_days: u64,
}

impl Default for AuditConfig {
    fn default() -> Self {
        Self {
            retention_days: default_audit_retention_days(),
            sweep_interval_secs: default_audit_sweep_interval_secs(),
            max_rows: default_audit_max_rows(),
            outbox_dispatch_interval_secs: default_audit_outbox_dispatch_interval_secs(),
            outbox_retention_days: default_audit_outbox_retention_days(),
        }
    }
}

impl AuditConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.retention_days == 0 {
            return Err("audit.retention_days must be at least 1".to_string());
        }
        // Upper bound (#658 review L5): `retention_days` is multiplied
        // by 86_400_000 into an i64 millisecond cutoff — an absurd
        // value could overflow the cast and land the cutoff in the
        // future, which would delete everything. 36,500 days = 100
        // years is far past any compliance horizon.
        if self.retention_days > 36_500 {
            return Err("audit.retention_days must not exceed 36500 (100 years)".to_string());
        }
        if self.sweep_interval_secs < 60 {
            return Err("audit.sweep_interval_secs must be at least 60".to_string());
        }
        if self.max_rows < 1_000 {
            return Err("audit.max_rows must be at least 1000".to_string());
        }
        if self.max_rows > 1_000_000_000_000 {
            return Err("audit.max_rows must not exceed 1000000000000".to_string());
        }
        if self.outbox_dispatch_interval_secs < 1 {
            return Err("audit.outbox_dispatch_interval_secs must be at least 1".to_string());
        }
        if self.outbox_retention_days == 0 {
            return Err("audit.outbox_retention_days must be at least 1".to_string());
        }
        if self.outbox_retention_days > 365 {
            return Err("audit.outbox_retention_days must not exceed 365".to_string());
        }
        Ok(())
    }
}

fn default_audit_retention_days() -> u64 {
    365
}

fn default_audit_sweep_interval_secs() -> u64 {
    86_400
}

fn default_audit_max_rows() -> u64 {
    1_000_000
}

fn default_audit_outbox_dispatch_interval_secs() -> u64 {
    1
}

fn default_audit_outbox_retention_days() -> u64 {
    7
}

/// Native monitoring history configuration (`[monitoring]`, ADR-027,
/// campaign #602). Backs the isolated monitoring SQLite database; all
/// knobs are advisory budgets enforced by `chv-monitoring-store` — the
/// store treats its file as disposable telemetry and never lets a
/// budget breach block the control plane.
#[derive(Debug, Clone, Deserialize)]
pub struct MonitoringConfig {
    /// Master switch. Default: enabled. When disabled (or when the
    /// store cannot be opened) the control plane serves
    /// `monitoring_unavailable` and VM lifecycle is unaffected.
    #[serde(default = "default_monitoring_enabled")]
    pub enabled: bool,
    #[serde(default = "default_monitoring_database_url")]
    pub database_url: String,
    #[serde(default = "default_monitoring_migrations_dir")]
    pub migrations_dir: PathBuf,
    #[serde(default = "default_monitoring_max_connections")]
    pub max_connections: u32,
    /// Maintenance pass cadence (rollups, retention, WAL checkpoint).
    #[serde(default = "default_monitoring_maintenance_interval_secs")]
    pub maintenance_interval_secs: u64,
    /// Raw sample retention (ADR-027 first-release target: 48 hours).
    #[serde(default = "default_monitoring_raw_retention_hours")]
    pub raw_retention_hours: u64,
    /// Five-minute rollup retention (30 days).
    #[serde(default = "default_monitoring_rollup_5m_retention_days")]
    pub rollup_5m_retention_days: u64,
    /// One-hour rollup retention (180 days).
    #[serde(default = "default_monitoring_rollup_1h_retention_days")]
    pub rollup_1h_retention_days: u64,
    /// Per-target series cap (ingestion contract v1).
    #[serde(default = "default_monitoring_max_series_per_target")]
    pub max_series_per_target: i64,
    /// Filesystem headroom floor in MiB: ingestion stops and monitoring
    /// degrades below it (a separate file on the same filesystem does
    /// NOT isolate disk-full risk — ADR-027).
    #[serde(default = "default_monitoring_min_headroom_mib")]
    pub min_headroom_mib: u64,
    /// Hard database size budget in GiB; maintenance evicts oldest raw
    /// data first when exceeded.
    #[serde(default = "default_monitoring_max_db_gib")]
    pub max_db_gib: u64,
    /// Maximum node metric batches accepted per sender per minute
    /// (rate cap; the agent's 15 s cadence needs 4).
    #[serde(default = "default_monitoring_batches_per_minute")]
    pub batches_per_minute: u32,
    /// Optional guest agent ingestion (ADR-026, G3). Off by default:
    /// enabling it is an explicit deployment decision that also
    /// requires `[http_tls]` (the guest route MUST NOT be served on a
    /// plain-HTTP listener exposed to the VM network).
    #[serde(default)]
    pub guest_ingestion: MonitoringGuestIngestConfig,
    /// Native alerting (ADR-027, G4 part 2). On by default but a
    /// no-op with zero rules — the default install changes nothing.
    #[serde(default)]
    pub alerting: MonitoringAlertingConfig,
    /// Outbound notifications (ADR-027, G4 part 2). Unset by default:
    /// with no destination configured, incidents are UI-only and no
    /// outbox events are enqueued.
    #[serde(default)]
    pub notifications: MonitoringNotificationsConfig,
    /// Optional external export (ADR-027 decision 9, prompt-05 task 7).
    /// Off by default and inert without an explicit metric allowlist;
    /// never load-bearing for the native UI.
    #[serde(default)]
    pub export: MonitoringExportConfig,
}

/// Guest monitoring agent ingestion configuration
/// (`[monitoring.guest_ingestion]`). Every default follows the agent
/// security / ingestion contracts; the ceilings there are not raised
/// by configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct MonitoringGuestIngestConfig {
    #[serde(default)]
    pub enabled: bool,
    /// The base URL guest agents use to reach this manager, e.g.
    /// `https://manager.example.org:8080`. Shown in enrollment
    /// instructions; must be reachable from the VM network over TLS.
    #[serde(default)]
    pub public_base_url: Option<String>,
    /// Dedicated CA for guest monitoring agent certificates. Signs the
    /// agent CSRs at claim redemption and verifies client
    /// certificates on the HTTPS listener. Use a CA separate from the
    /// node-enrollment CA: agent certificates carry no node identity.
    #[serde(default)]
    pub agent_ca_cert_path: Option<PathBuf>,
    #[serde(default)]
    pub agent_ca_key_path: Option<PathBuf>,
    /// Agent certificate lifetime (security contract: short-lived
    /// credentials with rotation and revocation).
    #[serde(default = "default_guest_credential_ttl_days")]
    pub credential_ttl_days: u32,
    /// The agent must rotate once its credential enters this window.
    #[serde(default = "default_guest_renewal_window_days")]
    pub renewal_window_days: u32,
    /// How long the previous credential still authenticates after a
    /// rotation (in-flight batch retry tolerance).
    #[serde(default = "default_guest_rotation_grace_minutes")]
    pub rotation_grace_minutes: u32,
    /// Enrollment claim TTL (contract ceiling: 10 minutes).
    #[serde(default = "default_guest_claim_ttl_seconds")]
    pub claim_ttl_seconds: u32,
    /// Claim redemption attempts accepted per source IP per minute.
    #[serde(default = "default_guest_enroll_attempts_per_minute")]
    pub enroll_attempts_per_minute: u32,
    /// Guest batches accepted per agent per minute (the agent's 15 s
    /// cadence needs 4).
    #[serde(default = "default_guest_agent_batches_per_minute")]
    pub agent_batches_per_minute: u32,
    /// An agent is reported `offline` after this long without
    /// authenticated contact.
    #[serde(default = "default_guest_offline_after_seconds")]
    pub offline_after_seconds: u32,
    /// Fresh enrollment shows `active` for this long without a batch
    /// before flipping to `offline`.
    #[serde(default = "default_guest_enrollment_grace_seconds")]
    pub enrollment_grace_seconds: u32,
}

impl Default for MonitoringGuestIngestConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            public_base_url: None,
            agent_ca_cert_path: None,
            agent_ca_key_path: None,
            credential_ttl_days: default_guest_credential_ttl_days(),
            renewal_window_days: default_guest_renewal_window_days(),
            rotation_grace_minutes: default_guest_rotation_grace_minutes(),
            claim_ttl_seconds: default_guest_claim_ttl_seconds(),
            enroll_attempts_per_minute: default_guest_enroll_attempts_per_minute(),
            agent_batches_per_minute: default_guest_agent_batches_per_minute(),
            offline_after_seconds: default_guest_offline_after_seconds(),
            enrollment_grace_seconds: default_guest_enrollment_grace_seconds(),
        }
    }
}

impl MonitoringGuestIngestConfig {
    /// Whether the manager can serve guest ingestion: enabled, TLS on
    /// the HTTP listener, and the agent CA provisioned.
    pub fn is_ready(&self, http_tls_configured: bool) -> bool {
        self.enabled
            && http_tls_configured
            && self.agent_ca_cert_path.is_some()
            && self.agent_ca_key_path.is_some()
    }

    /// Contract ceilings that configuration must not raise (the
    /// security contract caps claim expiry at 10 minutes; the
    /// ingestion contract caps guest send frequency at one batch per
    /// 5 seconds). Violations are boot errors — loud, never silent.
    pub fn validate(&self) -> Result<(), String> {
        const MAX_CLAIM_TTL_SECONDS: u32 = 600;
        const MAX_AGENT_BATCHES_PER_MINUTE: u32 = 12;
        if self.claim_ttl_seconds == 0 || self.claim_ttl_seconds > MAX_CLAIM_TTL_SECONDS {
            return Err(format!(
                "monitoring.guest_ingestion.claim_ttl_seconds must be 1..={MAX_CLAIM_TTL_SECONDS} \
                 (the security contract caps claim expiry at 10 minutes), got {}",
                self.claim_ttl_seconds
            ));
        }
        if self.agent_batches_per_minute == 0
            || self.agent_batches_per_minute > MAX_AGENT_BATCHES_PER_MINUTE
        {
            return Err(format!(
                "monitoring.guest_ingestion.agent_batches_per_minute must be \
                 1..={MAX_AGENT_BATCHES_PER_MINUTE} (the ingestion contract caps guest send \
                 frequency at one batch per 5 seconds), got {}",
                self.agent_batches_per_minute
            ));
        }
        Ok(())
    }
}

fn default_guest_credential_ttl_days() -> u32 {
    30
}
fn default_guest_renewal_window_days() -> u32 {
    7
}
fn default_guest_rotation_grace_minutes() -> u32 {
    30
}
fn default_guest_claim_ttl_seconds() -> u32 {
    600
}
fn default_guest_enroll_attempts_per_minute() -> u32 {
    10
}
fn default_guest_agent_batches_per_minute() -> u32 {
    // The ingestion contract's ceiling: max guest send frequency of
    // one batch per 5 seconds (= 12/minute).
    12
}
fn default_guest_offline_after_seconds() -> u32 {
    90
}
fn default_guest_enrollment_grace_seconds() -> u32 {
    600
}

/// Native alerting configuration (`[monitoring.alerting]`, ADR-027,
/// campaign #602, prompt 05 / G4 part 2).
///
/// The evaluator is a no-op until rules exist: with zero rules (the
/// default install) it evaluates nothing, opens nothing and notifies
/// nobody — enabling alerting never changes a deployment that has not
/// asked for it. The evaluator only runs while the monitoring store
/// is connected (it reads samples from it).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitoringAlertingConfig {
    #[serde(default = "default_alerting_enabled")]
    pub enabled: bool,
    /// Evaluator tick. Bounded so hold-down windows in the tens of
    /// seconds stay honest.
    #[serde(default = "default_alerting_evaluation_interval_secs")]
    pub evaluation_interval_secs: u64,
    /// Ceiling on stored rules; creating beyond it fails loudly.
    /// Bounds per-tick evaluation work (rules are per-target in v1).
    #[serde(default = "default_alerting_max_rules")]
    pub max_rules: u32,
}

impl Default for MonitoringAlertingConfig {
    fn default() -> Self {
        Self {
            enabled: default_alerting_enabled(),
            evaluation_interval_secs: default_alerting_evaluation_interval_secs(),
            max_rules: default_alerting_max_rules(),
        }
    }
}

impl MonitoringAlertingConfig {
    pub fn validate(&self) -> Result<(), String> {
        const MIN_INTERVAL_SECS: u64 = 5;
        const MAX_INTERVAL_SECS: u64 = 60;
        const MIN_RULES: u32 = 1;
        const MAX_RULES_CEILING: u32 = 500;
        if self.evaluation_interval_secs < MIN_INTERVAL_SECS
            || self.evaluation_interval_secs > MAX_INTERVAL_SECS
        {
            return Err(format!(
                "monitoring.alerting.evaluation_interval_secs must be \
                 {MIN_INTERVAL_SECS}..={MAX_INTERVAL_SECS}, got {}",
                self.evaluation_interval_secs
            ));
        }
        if self.max_rules < MIN_RULES || self.max_rules > MAX_RULES_CEILING {
            return Err(format!(
                "monitoring.alerting.max_rules must be {MIN_RULES}..={MAX_RULES_CEILING}, got {}",
                self.max_rules
            ));
        }
        Ok(())
    }
}

fn default_alerting_enabled() -> bool {
    true
}
fn default_alerting_evaluation_interval_secs() -> u64 {
    15
}
fn default_alerting_max_rules() -> u32 {
    200
}

/// The webhook signing secret. Debug-redacted so a printed config can
/// never leak it.
#[derive(Clone, Default)]
pub struct NotificationSecret(String);

impl std::fmt::Debug for NotificationSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NotificationSecret([redacted])")
    }
}

impl<'de> Deserialize<'de> for NotificationSecret {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(NotificationSecret(raw))
    }
}

impl NotificationSecret {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Outbound notification configuration (`[monitoring.notifications]`).
///
/// Everything is optional and unset by default: with no destination
/// configured the evaluator still records incidents (the UI is always
/// a channel) but enqueues no webhook events — an unconfigured system
/// never accumulates outbox rows.
///
/// Destinations come ONLY from this operator section. That is the
/// allowlist: rules and the UI can never direct a notification
/// anywhere. The transport adds the remaining guardrails (HTTPS-only,
/// no redirects), and boot validation rejects credentials-in-URL and
/// link-local/unspecified IP literals (the cloud-metadata SSRF
/// hazard). Loopback and private ranges are allowed on purpose — an
/// internal receiver is a legitimate destination for an
/// operator-configured webhook.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitoringNotificationsConfig {
    /// Signed webhook destination (contract envelope, HMAC-SHA256).
    #[serde(default)]
    pub webhook_url: Option<String>,
    /// HMAC secret for `webhook_url` deliveries (`v1=` signatures).
    /// Required (>= 16 chars) whenever a destination is set.
    #[serde(default)]
    pub webhook_signing_secret: NotificationSecret,
    /// Optional Slack incoming-webhook destination (plain `{"text":…}`
    /// posts; the URL itself is Slack's secret).
    #[serde(default)]
    pub slack_webhook_url: Option<String>,
    /// Optional PEM CA bundle for internal destinations; system roots
    /// when unset.
    #[serde(default)]
    pub webhook_ca_path: Option<PathBuf>,
    /// Delivery attempts before an event is dead-lettered.
    #[serde(default = "default_notifications_max_attempts")]
    pub max_attempts: u32,
    /// Dispatcher tick.
    #[serde(default = "default_notifications_dispatch_interval_secs")]
    pub dispatch_interval_secs: u64,
    /// Events claimed per dispatch pass.
    #[serde(default = "default_notifications_max_batch")]
    pub max_batch: u32,
}

impl Default for MonitoringNotificationsConfig {
    fn default() -> Self {
        Self {
            webhook_url: None,
            webhook_signing_secret: NotificationSecret::default(),
            slack_webhook_url: None,
            webhook_ca_path: None,
            max_attempts: default_notifications_max_attempts(),
            dispatch_interval_secs: default_notifications_dispatch_interval_secs(),
            max_batch: default_notifications_max_batch(),
        }
    }
}

impl MonitoringNotificationsConfig {
    /// Whether any destination is configured (events are enqueued at
    /// all only when this is true).
    pub fn has_destination(&self) -> bool {
        self.webhook_url.is_some() || self.slack_webhook_url.is_some()
    }

    pub fn validate(&self) -> Result<(), String> {
        const MIN_SECRET_BYTES: usize = 16;
        const MAX_SECRET_BYTES: usize = 256;

        for (label, url) in [
            ("webhook_url", &self.webhook_url),
            ("slack_webhook_url", &self.slack_webhook_url),
        ] {
            let Some(url) = url else { continue };
            validate_notification_url(label, url)?;
        }

        if self.has_destination() {
            let secret = self.webhook_signing_secret.as_str();
            if secret.is_empty() {
                return Err(
                    "monitoring.notifications.webhook_signing_secret is required when a \
                     destination URL is set (HMAC-SHA256 webhook signatures)"
                        .to_string(),
                );
            }
            if secret.len() < MIN_SECRET_BYTES || secret.len() > MAX_SECRET_BYTES {
                return Err(format!(
                    "monitoring.notifications.webhook_signing_secret must be \
                     {MIN_SECRET_BYTES}..={MAX_SECRET_BYTES} bytes"
                ));
            }
        }

        if !(1..=20).contains(&self.max_attempts) {
            return Err(format!(
                "monitoring.notifications.max_attempts must be 1..=20, got {}",
                self.max_attempts
            ));
        }
        if !(1..=60).contains(&self.dispatch_interval_secs) {
            return Err(format!(
                "monitoring.notifications.dispatch_interval_secs must be 1..=60, got {}",
                self.dispatch_interval_secs
            ));
        }
        if !(1..=50).contains(&self.max_batch) {
            return Err(format!(
                "monitoring.notifications.max_batch must be 1..=50, got {}",
                self.max_batch
            ));
        }

        if let Some(ca_path) = &self.webhook_ca_path {
            if !ca_path.is_file() {
                return Err(format!(
                    "monitoring.notifications.webhook_ca_path is not a readable file: {}",
                    ca_path.display()
                ));
            }
        }
        Ok(())
    }
}

/// Structural destination-URL validation (boot-time, fail-loud):
/// HTTPS only, no credentials, and no link-local/unspecified IP
/// literal (the cloud-metadata SSRF hazard). Loopback and private
/// ranges are deliberately ALLOWED: the operator's config IS the
/// allowlist, and internal receivers on private networks are a
/// first-class deployment shape.
///
/// Hosts are parsed with the `url` crate — the SAME WHATWG parser
/// reqwest uses at send time — so every encoding form (integer and
/// hex IPv4, IPv4-mapped and IPv4-compatible IPv6, bracketed
/// literals) is seen exactly as the HTTP client will see it. A
/// string-prefix check would miss `https://2852039166/` (integer
/// 169.254.169.254) or `https://[::ffff:169.254.169.254]/`.
fn validate_notification_url(label: &str, url: &str) -> Result<(), String> {
    const MAX_URL_BYTES: usize = 2048;
    if url.len() > MAX_URL_BYTES {
        return Err(format!(
            "monitoring.notifications.{label} exceeds {MAX_URL_BYTES} bytes"
        ));
    }
    let parsed = url::Url::parse(url)
        .map_err(|e| format!("monitoring.notifications.{label} is not a valid URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "monitoring.notifications.{label} must use https://, got {url:?}"
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "monitoring.notifications.{label} must not carry credentials in the URL"
        ));
    }
    let is_bad_ipv4 =
        |v4: std::net::Ipv4Addr| v4.is_unspecified() || v4.is_link_local() || v4.is_broadcast();
    match parsed.host() {
        None => {
            return Err(format!("monitoring.notifications.{label} has no host"));
        }
        Some(url::Host::Ipv4(v4)) => {
            if is_bad_ipv4(v4) {
                return Err(rejected_ip(label));
            }
        }
        Some(url::Host::Ipv6(v6)) => {
            // Unspecified and the full fe80::/10 link-local range
            // (not just the exact fe80:: node), plus IPv4-mapped and
            // IPv4-compatible forms that hide a bad IPv4 literal.
            let mapped_bad = v6.to_ipv4().is_some_and(is_bad_ipv4);
            let link_local_v6 = v6.is_unspecified() || (v6.segments()[0] & 0xffc0) == 0xfe80;
            if mapped_bad || link_local_v6 {
                return Err(rejected_ip(label));
            }
        }
        Some(url::Host::Domain(_)) => {
            // A hostname is the operator's choice; it is not an IP
            // literal and DNS is outside this boot check's scope
            // (the config itself is the allowlist).
        }
    }
    Ok(())
}

fn rejected_ip(label: &str) -> String {
    format!(
        "monitoring.notifications.{label} must not use an unspecified, broadcast or \
         link-local address (cloud metadata services live there)"
    )
}

fn default_notifications_max_attempts() -> u32 {
    8
}
fn default_notifications_dispatch_interval_secs() -> u64 {
    5
}
fn default_notifications_max_batch() -> u32 {
    10
}

/// Optional external export configuration
/// (`[monitoring.export]`, ADR-027 decision 9 — prompt-05 task 7).
///
/// Off by default and inert without an explicit metric allowlist:
/// export is an egress surface, so "selected data" must be an operator
/// decision, never a default. The destination comes ONLY from this
/// operator section (the allowlist discipline the notifications
/// transport uses); the transport adds HTTPS-only, no-redirects and
/// the cloud-metadata IP rejections, and pushes Prometheus
/// remote-write v1 (VictoriaMetrics/Prometheus/Mimir-compatible).
///
/// The worker degrades, never blocks: ingest, queries, alerting and
/// VM lifecycle are unaffected by export failures (ADR-027 decision
/// 11 — export must never become load-bearing for the native UI).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitoringExportConfig {
    /// Master switch (explicit opt-in; default false).
    #[serde(default)]
    pub enabled: bool,
    /// Remote-write destination, e.g.
    /// `https://victoriametrics.internal:8428/api/v1/write`.
    /// Required when enabled; validated like a webhook destination
    /// (HTTPS-only, no URL credentials, no link-local/unspecified IP).
    #[serde(default)]
    pub destination_url: Option<String>,
    /// Optional bearer token file for the destination (read once at
    /// worker start; the token never lives in the config file or the
    /// logs). 1..=4096 bytes.
    #[serde(default)]
    pub bearer_token_path: Option<PathBuf>,
    /// Optional PEM CA bundle for internal destinations; system roots
    /// when unset.
    #[serde(default)]
    pub ca_cert_path: Option<PathBuf>,
    /// Export pass cadence.
    #[serde(default = "default_export_interval_secs")]
    pub interval_secs: u64,
    /// Bounded catch-up window on restart or destination outage:
    /// samples older than this are skipped with a time-range
    /// warning, never replayed unboundedly — monitoring.db is
    /// disposable telemetry (the exact skipped count is deliberately
    /// not reported: counting would mean reading the data being
    /// discarded).
    #[serde(default = "default_export_max_backfill_secs")]
    pub max_backfill_secs: u64,
    /// Beyond this lag the exporter is marked degraded (warn + gauge);
    /// never blocks anything.
    #[serde(default = "default_export_lag_degraded_secs")]
    pub lag_degraded_secs: u64,
    /// The data filter: metric ids to export (the closed v1 registry
    /// vocabulary). REQUIRED when enabled — an enabled export with no
    /// selection is a boot error. Unknown ids are rejected when the
    /// exporter is constructed (registry-validated, loud at boot).
    #[serde(default)]
    pub metric_ids: Vec<String>,
    /// Optional target-kind filter (vocabulary: `node`, `vm`); empty
    /// means both. Re-validated against the registry at boot.
    #[serde(default)]
    pub target_kinds: Vec<String>,
    /// Optional source filter (vocabulary: the ingestion contract's
    /// snake_case source strings, e.g. `node_os`, `vmm`, `guest_agent`,
    /// `derived`); empty means every source the metric allows.
    #[serde(default)]
    pub sources: Vec<String>,
}

impl Default for MonitoringExportConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            destination_url: None,
            bearer_token_path: None,
            ca_cert_path: None,
            interval_secs: default_export_interval_secs(),
            max_backfill_secs: default_export_max_backfill_secs(),
            lag_degraded_secs: default_export_lag_degraded_secs(),
            metric_ids: Vec::new(),
            target_kinds: Vec::new(),
            sources: Vec::new(),
        }
    }
}

/// The target-kind vocabulary the export filter accepts (mirrors
/// `chv_monitoring_core::model::TargetKind::as_str` for the kinds that
/// carry monitoring series; the worker re-validates authoritatively).
pub const EXPORT_TARGET_KINDS: &[&str] = &["node", "vm"];
/// The source-filter vocabulary (mirrors
/// `chv_monitoring_core::model::Source::as_str`; the worker
/// re-validates authoritatively against the registry).
pub const EXPORT_SOURCES: &[&str] = &[
    "node_os",
    "vmm",
    "vm_cgroup",
    "storage_provider",
    "network_provider",
    "guest_agent",
    "derived",
];

impl MonitoringExportConfig {
    pub fn validate(&self) -> Result<(), String> {
        const MAX_METRIC_IDS: usize = 64;

        if !self.enabled {
            // Structural checks only when disabled? No — an operator
            // PRE-configuring the section should get the same loud
            // feedback; but a disabled section with no destination is
            // the shipped default, so require nothing then.
            return Ok(());
        }
        let Some(url) = &self.destination_url else {
            return Err(
                "monitoring.export.destination_url is required when export is enabled".to_string(),
            );
        };
        validate_notification_url("export.destination_url", url)?;

        if self.metric_ids.is_empty() {
            return Err(
                "monitoring.export.metric_ids is required when export is enabled — export is \
                 an egress surface, the data selection must be explicit (unknown metric ids \
                 are rejected at startup against the v1 registry)"
                    .to_string(),
            );
        }
        if self.metric_ids.len() > MAX_METRIC_IDS {
            return Err(format!(
                "monitoring.export.metric_ids must have at most {MAX_METRIC_IDS} entries, got {}",
                self.metric_ids.len()
            ));
        }
        if let Some(dup) = first_duplicate(&self.metric_ids) {
            return Err(format!(
                "monitoring.export.metric_ids contains {dup:?} twice"
            ));
        }

        for kind in &self.target_kinds {
            if !EXPORT_TARGET_KINDS.contains(&kind.as_str()) {
                return Err(format!(
                    "monitoring.export.target_kinds entry {kind:?} is not one of \
                     {EXPORT_TARGET_KINDS:?}"
                ));
            }
        }
        if let Some(dup) = first_duplicate(&self.target_kinds) {
            return Err(format!(
                "monitoring.export.target_kinds contains {dup:?} twice"
            ));
        }

        for source in &self.sources {
            if !EXPORT_SOURCES.contains(&source.as_str()) {
                return Err(format!(
                    "monitoring.export.sources entry {source:?} is not one of {EXPORT_SOURCES:?}"
                ));
            }
        }
        if let Some(dup) = first_duplicate(&self.sources) {
            return Err(format!("monitoring.export.sources contains {dup:?} twice"));
        }

        if !(5..=60).contains(&self.interval_secs) {
            return Err(format!(
                "monitoring.export.interval_secs must be 5..=60, got {}",
                self.interval_secs
            ));
        }
        if !(60..=3600).contains(&self.max_backfill_secs) {
            return Err(format!(
                "monitoring.export.max_backfill_secs must be 60..=3600, got {}",
                self.max_backfill_secs
            ));
        }
        if !(30..=3600).contains(&self.lag_degraded_secs) {
            return Err(format!(
                "monitoring.export.lag_degraded_secs must be 30..=3600, got {}",
                self.lag_degraded_secs
            ));
        }
        // The degraded threshold must sit inside the backfill window:
        // a lag marker beyond what the exporter would ever replay
        // could never fire.
        if self.lag_degraded_secs > self.max_backfill_secs {
            return Err(
                "monitoring.export.lag_degraded_secs must not exceed max_backfill_secs — the \
                 degraded marker must be reachable inside the bounded catch-up window"
                    .to_string(),
            );
        }

        if let Some(token_path) = &self.bearer_token_path {
            if !token_path.is_file() {
                return Err(format!(
                    "monitoring.export.bearer_token_path is not a readable file: {}",
                    token_path.display()
                ));
            }
            let len = std::fs::metadata(token_path).map(|m| m.len()).unwrap_or(0);
            if !(1..=4096).contains(&len) {
                return Err(format!(
                    "monitoring.export.bearer_token_path must point at a 1..=4096 byte file, \
                     got {len} bytes"
                ));
            }
        }
        if let Some(ca_path) = &self.ca_cert_path {
            if !ca_path.is_file() {
                return Err(format!(
                    "monitoring.export.ca_cert_path is not a readable file: {}",
                    ca_path.display()
                ));
            }
        }
        Ok(())
    }
}

fn first_duplicate(items: &[String]) -> Option<&str> {
    let mut seen = std::collections::BTreeSet::new();
    items
        .iter()
        .find(|i| !seen.insert(i.as_str()))
        .map(|i| i.as_str())
}

fn default_export_interval_secs() -> u64 {
    15
}
fn default_export_max_backfill_secs() -> u64 {
    600
}
fn default_export_lag_degraded_secs() -> u64 {
    120
}

impl Default for MonitoringConfig {
    fn default() -> Self {
        Self {
            enabled: default_monitoring_enabled(),
            database_url: default_monitoring_database_url(),
            migrations_dir: default_monitoring_migrations_dir(),
            max_connections: default_monitoring_max_connections(),
            maintenance_interval_secs: default_monitoring_maintenance_interval_secs(),
            raw_retention_hours: default_monitoring_raw_retention_hours(),
            rollup_5m_retention_days: default_monitoring_rollup_5m_retention_days(),
            rollup_1h_retention_days: default_monitoring_rollup_1h_retention_days(),
            max_series_per_target: default_monitoring_max_series_per_target(),
            min_headroom_mib: default_monitoring_min_headroom_mib(),
            max_db_gib: default_monitoring_max_db_gib(),
            batches_per_minute: default_monitoring_batches_per_minute(),
            guest_ingestion: MonitoringGuestIngestConfig::default(),
            alerting: MonitoringAlertingConfig::default(),
            notifications: MonitoringNotificationsConfig::default(),
            export: MonitoringExportConfig::default(),
        }
    }
}

fn default_monitoring_enabled() -> bool {
    true
}
fn default_monitoring_database_url() -> String {
    "sqlite:///var/lib/chv/monitoring/monitoring.db".to_string()
}
fn default_monitoring_migrations_dir() -> PathBuf {
    PathBuf::from("cmd/chv-controlplane/monitoring-migrations")
}
fn default_monitoring_max_connections() -> u32 {
    4
}
fn default_monitoring_maintenance_interval_secs() -> u64 {
    60
}
fn default_monitoring_raw_retention_hours() -> u64 {
    48
}
fn default_monitoring_rollup_5m_retention_days() -> u64 {
    30
}
fn default_monitoring_rollup_1h_retention_days() -> u64 {
    180
}
fn default_monitoring_max_series_per_target() -> i64 {
    1024
}
fn default_monitoring_min_headroom_mib() -> u64 {
    256
}
fn default_monitoring_max_db_gib() -> u64 {
    2
}
fn default_monitoring_batches_per_minute() -> u32 {
    20
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ControlPlaneTlsConfig {
    #[serde(default)]
    pub server_cert_path: Option<PathBuf>,
    #[serde(default)]
    pub server_key_path: Option<PathBuf>,
    #[serde(default)]
    pub client_ca_path: Option<PathBuf>,
    #[serde(default)]
    pub ca_cert_path: Option<PathBuf>,
    #[serde(default)]
    pub ca_key_path: Option<PathBuf>,
}

/// Control-plane half of the stord migration-authorization configuration
/// (issue #663). The signing secret is dedicated to migration tokens and
/// is deliberately separate from `jwt_secret`.
#[derive(Debug, Clone, Deserialize)]
pub struct ControlPlaneMigrationConfig {
    /// Dedicated HMAC secret used to mint short-lived migration
    /// authorizations. Prefer `signing_secret_file`; the value is never
    /// logged.
    #[serde(default)]
    pub signing_secret: Option<String>,
    /// File containing the dedicated migration-signing secret (trimmed).
    /// Mutually exclusive with `signing_secret`.
    #[serde(default)]
    pub signing_secret_file: Option<PathBuf>,
    /// Lifetime of a minted authorization. Default 300 s, hard-capped by
    /// the stord verifier at 900 s.
    #[serde(default = "default_migration_token_ttl_seconds")]
    pub token_ttl_seconds: u64,
    /// Explicit development-only escape hatch: dispatch migrations without
    /// minting tokens. Requires the destination stord to set the matching
    /// insecure flag too. NEVER enable this in production (default false,
    /// fail closed: a migration dispatch without a configured secret
    /// errors before contacting the agent).
    #[serde(default)]
    pub allow_insecure_unauthenticated: bool,
    /// `[migration.live] enabled = true` opts into live migration (E09).
    #[serde(default)]
    pub live: FeatureGate,
    /// The exclusive migration segment (or the operator tunnel's address
    /// range), e.g. `10.44.0.0/30` (E09, `live-migration-cluster-spec` §5.7).
    ///
    /// Isolation is unconditional: **unset means every shared-storage
    /// migration is refused** with `MIGRATION_NETWORK_UNISOLATED`. There is no
    /// default and no disable switch. The control plane refuses a shared
    /// migration when the source or destination node's reported
    /// `[migration] advertise_address` is absent, outside this range, equal to
    /// the other node's address, or equal to that node's management endpoint.
    #[serde(default)]
    pub network_cidr: Option<String>,
    /// ADR-056: PEM certificate of the dedicated migration memory-stream CA
    /// (public trust anchor). Optional all-or-nothing pair with
    /// `ca_key_path`; both unset means TCP migration preflight refuses
    /// `MIGRATION_TLS_MATERIAL_MISSING`.
    #[serde(default)]
    pub ca_cert_path: Option<PathBuf>,
    /// ADR-056: PEM private key of the dedicated migration CA. Control-plane
    /// only; never copied to an agent, journal, or log. All-or-nothing pair
    /// with `ca_cert_path`.
    #[serde(default)]
    pub ca_key_path: Option<PathBuf>,
}

fn default_migration_token_ttl_seconds() -> u64 {
    300
}

impl ControlPlaneMigrationConfig {
    /// Parse `[migration] network_cidr`. Unset is valid (and refuses every
    /// shared migration at preflight); an unparseable value fails startup.
    pub fn parsed_network_cidr(&self) -> Result<Option<Ipv4Cidr>, ConfigError> {
        match self.network_cidr.as_deref() {
            None => Ok(None),
            Some(raw) => raw.trim().parse::<Ipv4Cidr>().map(Some).map_err(|e| {
                ConfigError::Invalid(format!("[migration] network_cidr {raw:?}: {e}"))
            }),
        }
    }

    /// Validate the migration section. Called by [`load_controlplane_config`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.parsed_network_cidr()?;
        match (&self.ca_cert_path, &self.ca_key_path) {
            (Some(_), Some(_)) | (None, None) => Ok(()),
            (Some(_), None) => Err(ConfigError::Invalid(
                "[migration] ca_cert_path is set without ca_key_path; the migration CA \
                 certificate and key must be configured together"
                    .to_string(),
            )),
            (None, Some(_)) => Err(ConfigError::Invalid(
                "[migration] ca_key_path is set without ca_cert_path; the migration CA \
                 certificate and key must be configured together"
                    .to_string(),
            )),
        }
    }
}

impl Default for ControlPlaneMigrationConfig {
    fn default() -> Self {
        Self {
            signing_secret: None,
            signing_secret_file: None,
            token_ttl_seconds: default_migration_token_ttl_seconds(),
            allow_insecure_unauthenticated: false,
            live: FeatureGate::default(),
            network_cidr: None,
            ca_cert_path: None,
            ca_key_path: None,
        }
    }
}

/// A parsed IPv4 CIDR used by the E09 migration-network proof.
///
/// The proof only needs "is this address inside the operator's exclusive
/// migration segment?", so a dependency-free mask comparison is enough. Host
/// bits in the configured network are ignored (masked off) so `10.0.0.5/24`
/// and `10.0.0.0/24` are the same segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Cidr {
    network: Ipv4Addr,
    prefix: u8,
}

impl Ipv4Cidr {
    pub fn new(network: Ipv4Addr, prefix: u8) -> Result<Self, String> {
        if prefix > 32 {
            return Err(format!("prefix length {prefix} is greater than 32"));
        }
        Ok(Self {
            network: Ipv4Addr::from(u32::from(network) & Self::mask(prefix)),
            prefix,
        })
    }

    fn mask(prefix: u8) -> u32 {
        if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - u32::from(prefix))
        }
    }

    pub fn contains(&self, address: Ipv4Addr) -> bool {
        (u32::from(address) & Self::mask(self.prefix)) == u32::from(self.network)
    }

    pub fn network(&self) -> Ipv4Addr {
        self.network
    }

    pub fn prefix(&self) -> u8 {
        self.prefix
    }
}

impl std::str::FromStr for Ipv4Cidr {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let (address, prefix) = raw
            .split_once('/')
            .ok_or_else(|| "expected <ipv4-address>/<prefix>".to_string())?;
        let address = address
            .trim()
            .parse::<Ipv4Addr>()
            .map_err(|e| format!("invalid IPv4 address {address:?}: {e}"))?;
        let prefix = prefix
            .trim()
            .parse::<u8>()
            .map_err(|e| format!("invalid prefix length {prefix:?}: {e}"))?;
        Self::new(address, prefix)
    }
}

impl std::fmt::Display for Ipv4Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix)
    }
}

/// `[orchestrator]`: control-plane dispatch scheduling.
///
/// Only the legacy-copy lane is configurable today. The orchestrator's
/// supervised copy lane reads `[orchestrator.legacy_copy]` at startup (#959):
/// it bounds the number of in-flight and queued legacy `SnapshotVolume` /
/// `RestoreVolume` / `CloneVolume` dispatches on explicit `legacy`-authority
/// nodes and supplies their capacity-scaled deadline. Since #1050 row 10,
/// core-managed copies dispatch directly to Core without entering that lane,
/// but reuse the same capacity-scaled deadline policy. Administrative RPCs
/// keep the fixed 30 s bound.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct OrchestratorConfig {
    #[serde(default)]
    pub legacy_copy: LegacyCopyConfig,
}

/// `[orchestrator.legacy_copy]`: budget and deadline policy for the legacy
/// (synchronous, agent-side) volume copy verbs — `SnapshotVolume`,
/// `RestoreVolume` and `CloneVolume` on `legacy`-authority nodes (#959).
///
/// `max_concurrent`, `max_concurrent_per_node`, `max_queued`, and
/// `queue_timeout_seconds` govern the legacy supervised lane only. Under
/// #1050 row 10, core-managed copy rows never enter that lane; they reuse
/// the capacity-scaled deadline formula below for their direct Core RPC.
/// Existing sections continue to parse with the same defaults and validation.
///
/// The control plane historically wrapped every dispatch in a fixed 30 s
/// timeout; a legitimate copy can take minutes. The copy deadline is scaled by
/// the target capacity instead:
///
/// ```text
/// deadline = min(timeout_max,
///                timeout_base + ceil(capacity_bytes / 1 GiB) * timeout_seconds_per_gib)
/// ```
///
/// with saturating arithmetic. Unknown, zero or negative capacity uses
/// `timeout_max` (never the base): an operator-configured ceiling is safer
/// than cutting a copy of unknown size off at the floor.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct LegacyCopyConfig {
    /// Maximum copy dispatches in flight control-plane-wide. `0` is refused.
    #[serde(default = "default_legacy_copy_max_concurrent")]
    pub max_concurrent: u32,
    /// Maximum copy dispatches in flight per node. Must be non-zero and no
    /// greater than `max_concurrent`.
    #[serde(default = "default_legacy_copy_max_concurrent_per_node")]
    pub max_concurrent_per_node: u32,
    /// Maximum queued copy dispatches. `0` is refused (a copy that cannot
    /// queue must be admitted immediately, which the lane does not support).
    #[serde(default = "default_legacy_copy_max_queued")]
    pub max_queued: u32,
    /// How long a queued copy may wait for admission before it is deferred.
    /// `0` is refused.
    #[serde(default = "default_legacy_copy_queue_timeout_seconds")]
    pub queue_timeout_seconds: u64,
    /// Fixed component of the copy deadline. `0` is refused.
    #[serde(default = "default_legacy_copy_timeout_base_seconds")]
    pub timeout_base_seconds: u64,
    /// Additional deadline per GiB of target capacity (0 is allowed: a flat
    /// `timeout_base_seconds` budget).
    #[serde(default = "default_legacy_copy_timeout_seconds_per_gib")]
    pub timeout_seconds_per_gib: u64,
    /// Hard ceiling for the copy deadline; never below `timeout_base_seconds`.
    #[serde(default = "default_legacy_copy_timeout_max_seconds")]
    pub timeout_max_seconds: u64,
}

const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;

fn default_legacy_copy_max_concurrent() -> u32 {
    4
}

fn default_legacy_copy_max_concurrent_per_node() -> u32 {
    1
}

fn default_legacy_copy_max_queued() -> u32 {
    64
}

fn default_legacy_copy_queue_timeout_seconds() -> u64 {
    3600
}

fn default_legacy_copy_timeout_base_seconds() -> u64 {
    300
}

fn default_legacy_copy_timeout_seconds_per_gib() -> u64 {
    120
}

fn default_legacy_copy_timeout_max_seconds() -> u64 {
    604_800
}

impl Default for LegacyCopyConfig {
    fn default() -> Self {
        Self {
            max_concurrent: default_legacy_copy_max_concurrent(),
            max_concurrent_per_node: default_legacy_copy_max_concurrent_per_node(),
            max_queued: default_legacy_copy_max_queued(),
            queue_timeout_seconds: default_legacy_copy_queue_timeout_seconds(),
            timeout_base_seconds: default_legacy_copy_timeout_base_seconds(),
            timeout_seconds_per_gib: default_legacy_copy_timeout_seconds_per_gib(),
            timeout_max_seconds: default_legacy_copy_timeout_max_seconds(),
        }
    }
}

impl LegacyCopyConfig {
    /// Validate the copy budget. Called by [`load_controlplane_config`].
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.max_concurrent == 0 {
            return Err(ConfigError::Invalid(
                "[orchestrator.legacy_copy] max_concurrent must be greater than 0".to_string(),
            ));
        }
        if self.max_concurrent_per_node == 0 {
            return Err(ConfigError::Invalid(
                "[orchestrator.legacy_copy] max_concurrent_per_node must be greater than 0"
                    .to_string(),
            ));
        }
        if self.max_concurrent_per_node > self.max_concurrent {
            return Err(ConfigError::Invalid(format!(
                "[orchestrator.legacy_copy] max_concurrent_per_node ({}) must not exceed \
                 max_concurrent ({})",
                self.max_concurrent_per_node, self.max_concurrent
            )));
        }
        if self.max_queued == 0 {
            return Err(ConfigError::Invalid(
                "[orchestrator.legacy_copy] max_queued must be greater than 0".to_string(),
            ));
        }
        if self.queue_timeout_seconds == 0 {
            return Err(ConfigError::Invalid(
                "[orchestrator.legacy_copy] queue_timeout_seconds must be greater than 0"
                    .to_string(),
            ));
        }
        if self.timeout_base_seconds == 0 {
            return Err(ConfigError::Invalid(
                "[orchestrator.legacy_copy] timeout_base_seconds must be greater than 0"
                    .to_string(),
            ));
        }
        if self.timeout_max_seconds < self.timeout_base_seconds {
            return Err(ConfigError::Invalid(format!(
                "[orchestrator.legacy_copy] timeout_max_seconds ({}) must not be below \
                 timeout_base_seconds ({})",
                self.timeout_max_seconds, self.timeout_base_seconds
            )));
        }
        Ok(())
    }

    /// Copy-scaled dispatch deadline for a target of `capacity_bytes` bytes
    /// (#959):
    ///
    /// ```text
    /// min(timeout_max, timeout_base + ceil(capacity / 1 GiB) * per_GiB)
    /// ```
    ///
    /// Unknown (`None`), zero or negative capacity yields `timeout_max`
    /// instead of the base: a copy of unknown size must get the widest budget
    /// the operator allowed, never the floor. Every step saturates, so an
    /// absurd capacity cannot overflow into a short deadline.
    ///
    /// This is the single policy entry point PR 3's supervised copy lane calls
    /// before it sends the RPC; the arithmetic lives beside the config that
    /// bounds it so validation and policy cannot drift apart.
    pub fn copy_deadline(&self, capacity_bytes: Option<i64>) -> Duration {
        let Some(capacity) = capacity_bytes
            .filter(|bytes| *bytes > 0)
            .and_then(|bytes| u64::try_from(bytes).ok())
        else {
            return Duration::from_secs(self.timeout_max_seconds);
        };
        // ceil(capacity / 1 GiB) without a division-by-zero or overflow trap.
        let gib_units = capacity.saturating_add(BYTES_PER_GIB - 1) / BYTES_PER_GIB;
        let scaled = self
            .timeout_seconds_per_gib
            .saturating_mul(gib_units)
            .saturating_add(self.timeout_base_seconds);
        Duration::from_secs(scaled.min(self.timeout_max_seconds))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ControlPlaneConfig {
    pub grpc_bind: SocketAddr,
    pub http_bind: SocketAddr,
    /// Dedicated, loopback-by-default Prometheus listener (issue #657).
    ///
    /// The admin-gated `/metrics` route on `http_bind` is retained for
    /// backward compatibility, but scrapers should use this listener: it is
    /// unauthenticated and non-public, so scraping never needs a rotating
    /// admin JWT. Unset selects the daemon's loopback default
    /// (`127.0.0.1:9103`); an explicit value is honored verbatim and a bad
    /// value fails startup.
    #[serde(default)]
    pub metrics_bind: Option<String>,
    pub log_level: String,
    pub runtime_dir: PathBuf,
    #[serde(default = "default_jwt_secret")]
    pub jwt_secret: String,
    /// Per-purpose secrets (#662): user JWT, console JWT, agent bearer
    /// token, and credential-encryption key. Omitted values are derived
    /// from `jwt_secret` with domain separation so existing single-host
    /// installations keep working; explicit values are required for
    /// independent rotation.
    #[serde(default)]
    pub secrets: SecretsConfig,
    /// Production/development security switches (#662). Production is the
    /// default; the unauthenticated agent bypass is refused there.
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub database: ControlPlaneDatabaseConfig,
    #[serde(default)]
    pub tls: ControlPlaneTlsConfig,
    /// Dedicated migration-authorization configuration (issue #663).
    #[serde(default)]
    pub migration: ControlPlaneMigrationConfig,
    /// Deprecated flat alias for `[agent_transport].socket_pattern`
    /// (ADR-029 §5). Honored only when the section key is unset; startup logs
    /// a warning naming this key. Kept for the P1 window.
    #[serde(default = "default_agent_socket_pattern")]
    pub agent_socket_pattern: String,
    /// Agent dispatch transport posture (`[agent_transport]`, ADR-029 §5).
    #[serde(default)]
    pub agent_transport: AgentTransportConfig,
    #[serde(default = "default_agent_runtime_dir")]
    pub agent_runtime_dir: PathBuf,
    #[serde(default = "default_kernel_path")]
    pub kernel_path: String,
    #[serde(default = "default_firmware_path")]
    pub firmware_path: String,
    /// VXLAN overlay network defaults for cluster-wide behavior.
    #[serde(default)]
    pub overlay: OverlayConfig,
    /// Static Web UI serving (issue #447, D3 target). Disabled by
    /// default — fail-closed.
    #[serde(default)]
    pub webui: WebUiConfig,
    /// Durable privileged-mutation audit log retention (#658).
    #[serde(default)]
    pub audit: AuditConfig,
    /// Native monitoring history (ADR-027, campaign #602 PR-2). The
    /// monitoring store is disposable telemetry in a separate SQLite
    /// file with its own pool; a failure to connect degrades monitoring
    /// and never aborts control-plane startup.
    #[serde(default)]
    pub monitoring: MonitoringConfig,
    /// Optional TLS on the HTTP (BFF + guest ingestion) listener
    /// (`[http_tls]`). When set, the listener serves HTTPS and may
    /// verify guest monitoring agent client certificates; when unset
    /// the listener is plain HTTP exactly as before, and guest
    /// ingestion stays disabled (the guest route requires TLS).
    #[serde(default)]
    pub http_tls: Option<HttpTlsConfig>,
    /// Declared deployment shape (ADR-029 §7). Defaults to single-host.
    #[serde(default)]
    pub deployment: DeploymentConfig,
    /// Online node enrollment surface (`[node_enrollment]`, #1350).
    #[serde(default)]
    pub node_enrollment: NodeEnrollmentConfig,
    /// `[cluster] enabled = true`: the cluster-1.0 program master gate.
    #[serde(default)]
    pub cluster: FeatureGate,
    /// Storage feature gates (`[storage.nfs]`).
    #[serde(default)]
    pub storage: StorageFeatures,
    /// Network feature gates (`[network.vlan]`).
    #[serde(default)]
    pub network: NetworkFeatures,
    /// `[ha] enabled = true`: HA-lite (E12).
    #[serde(default)]
    pub ha: FeatureGate,
    /// `[backup] enabled = true`: backup/restore v1 (E11).
    #[serde(default)]
    pub backup: FeatureGate,
    /// Dispatch scheduling (`[orchestrator]`). The supervised legacy-copy
    /// lane (#959) reads `legacy_copy` for its queue/concurrency budget and
    /// its capacity-scaled copy deadline; core-managed copies (#1050 row 10)
    /// bypass the lane but reuse the deadline policy.
    #[serde(default)]
    pub orchestrator: OrchestratorConfig,
    /// #1208 cluster-scoped streamed image storage budget (GiB). In-flight
    /// reservations are additionally bounded by the per-request 100 GiB cap
    /// and node-local free-space headroom in stord.
    #[serde(default)]
    pub image_storage: ImageStorageConfig,
    /// Explicit default-off operator opt-in for legacy direct browser→agent
    /// console URLs (`nodes.agent_ws_address` / `?proxied=false`, #1348).
    /// The default is fail-closed: the BFF never selects a direct `:8444`
    /// console URL unless this is enabled. When enabled, a direct URL is
    /// returned only for an explicit `?proxied=false` request or when the
    /// managed relay gate is unavailable, and only with a valid configured
    /// `agent_ws_address`; invalid/missing addresses still fail closed with
    /// typed `CONSOLE_ROUTE_UNAVAILABLE`. Managed same-origin BFF relay is
    /// preferred and never requires this opt-in.
    #[serde(default)]
    pub console_legacy_direct_enabled: bool,
}

/// #1208: cluster-scoped image storage budget configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct ImageStorageConfig {
    /// Maximum sum of committed uploaded image bytes across all nodes.
    #[serde(default = "default_image_global_budget_gib")]
    pub global_budget_gib: u64,
}

impl Default for ImageStorageConfig {
    fn default() -> Self {
        Self {
            global_budget_gib: default_image_global_budget_gib(),
        }
    }
}

impl ImageStorageConfig {
    pub fn global_budget_bytes(&self) -> u64 {
        self.global_budget_gib.saturating_mul(1024 * 1024 * 1024)
    }
}

fn default_image_global_budget_gib() -> u64 {
    1024
}

/// TLS configuration for the manager's HTTP listener (BFF + guest
/// monitoring agent routes). Server identity only; client-certificate
/// verification for guest agents uses the dedicated agent CA from
/// `[monitoring.guest_ingestion]`.
#[derive(Debug, Clone, Deserialize)]
pub struct HttpTlsConfig {
    pub server_cert_path: PathBuf,
    pub server_key_path: PathBuf,
}

fn default_jwt_secret() -> String {
    "chv-dev-secret-change-in-production".to_string()
}

fn default_agent_runtime_dir() -> PathBuf {
    PathBuf::from("/var/lib/chv/agent")
}

#[derive(Debug, Clone, Deserialize)]
pub struct ControlPlaneDatabaseConfig {
    pub url: String,
    pub migrations_dir: PathBuf,
    #[serde(default = "default_controlplane_db_max_connections")]
    pub max_connections: u32,
    #[serde(default = "default_controlplane_db_min_connections")]
    pub min_connections: u32,
    #[serde(default = "default_controlplane_db_acquire_timeout_secs")]
    pub acquire_timeout_secs: u64,
    #[serde(default = "default_controlplane_db_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    #[serde(default = "default_controlplane_db_max_lifetime_secs")]
    pub max_lifetime_secs: u64,
}

impl Default for ControlPlaneDatabaseConfig {
    fn default() -> Self {
        Self {
            url: DEFAULT_CONTROLPLANE_DATABASE_URL.to_string(),
            migrations_dir: PathBuf::from(DEFAULT_CONTROLPLANE_MIGRATIONS_DIR),
            max_connections: default_controlplane_db_max_connections(),
            min_connections: default_controlplane_db_min_connections(),
            acquire_timeout_secs: default_controlplane_db_acquire_timeout_secs(),
            idle_timeout_secs: default_controlplane_db_idle_timeout_secs(),
            max_lifetime_secs: default_controlplane_db_max_lifetime_secs(),
        }
    }
}

impl Default for ControlPlaneConfig {
    fn default() -> Self {
        Self {
            grpc_bind: DEFAULT_CONTROLPLANE_GRPC_BIND,
            http_bind: DEFAULT_CONTROLPLANE_HTTP_BIND,
            metrics_bind: None,
            log_level: DEFAULT_CONTROLPLANE_LOG_LEVEL.to_string(),
            runtime_dir: PathBuf::from(DEFAULT_CONTROLPLANE_RUNTIME_DIR),
            jwt_secret: default_jwt_secret(),
            secrets: SecretsConfig::default(),
            security: SecurityConfig::default(),
            database: ControlPlaneDatabaseConfig::default(),
            tls: ControlPlaneTlsConfig::default(),
            monitoring: MonitoringConfig::default(),
            http_tls: None,
            migration: ControlPlaneMigrationConfig::default(),
            agent_socket_pattern: default_agent_socket_pattern(),
            agent_transport: AgentTransportConfig::default(),
            agent_runtime_dir: default_agent_runtime_dir(),
            kernel_path: default_kernel_path(),
            firmware_path: default_firmware_path(),
            overlay: OverlayConfig::default(),
            webui: WebUiConfig::default(),
            audit: AuditConfig::default(),
            deployment: DeploymentConfig::default(),
            node_enrollment: NodeEnrollmentConfig::default(),
            cluster: FeatureGate::default(),
            storage: StorageFeatures::default(),
            network: NetworkFeatures::default(),
            ha: FeatureGate::default(),
            backup: FeatureGate::default(),
            orchestrator: OrchestratorConfig::default(),
            image_storage: ImageStorageConfig::default(),
            console_legacy_direct_enabled: false,
        }
    }
}

fn default_controlplane_db_max_connections() -> u32 {
    DEFAULT_CONTROLPLANE_DB_MAX_CONNECTIONS
}

fn default_controlplane_db_min_connections() -> u32 {
    DEFAULT_CONTROLPLANE_DB_MIN_CONNECTIONS
}

fn default_controlplane_db_acquire_timeout_secs() -> u64 {
    DEFAULT_CONTROLPLANE_DB_ACQUIRE_TIMEOUT_SECS
}

fn default_controlplane_db_idle_timeout_secs() -> u64 {
    DEFAULT_CONTROLPLANE_DB_IDLE_TIMEOUT_SECS
}

fn default_controlplane_db_max_lifetime_secs() -> u64 {
    DEFAULT_CONTROLPLANE_DB_MAX_LIFETIME_SECS
}

fn default_agent_socket_pattern() -> String {
    DEFAULT_CONTROLPLANE_AGENT_SOCKET_PATTERN.to_string()
}

fn default_kernel_path() -> String {
    DEFAULT_CONTROLPLANE_KERNEL_PATH.to_string()
}

fn default_firmware_path() -> String {
    DEFAULT_CONTROLPLANE_FIRMWARE_PATH.to_string()
}

pub fn load_controlplane_config(path: Option<&Path>) -> Result<ControlPlaneConfig, ConfigError> {
    let mut cfg = ControlPlaneConfig::default();
    // Whether the operator actually wrote the deprecated flat alias. The
    // field has a serde default, so after deserialization an unset key is
    // indistinguishable from `default_agent_socket_pattern()` — warning on
    // that would fire for every control plane and teach operators to ignore
    // the message. The raw TOML is the only place the distinction survives.
    let mut flat_alias_present = false;
    if let Some(p) = path {
        let text = std::fs::read_to_string(p)?;
        let value: toml::Value = toml::from_str(&text)?;
        flat_alias_present = value.get("agent_socket_pattern").is_some();
        cfg = ControlPlaneConfig::deserialize(value)?;
    }
    if cfg.jwt_secret == DEV_SECRET || cfg.jwt_secret.len() < 32 {
        cfg.jwt_secret = resolve_jwt_secret(&cfg.jwt_secret, "controlplane");
    }
    if cfg.apply_agent_transport_alias() && flat_alias_present {
        tracing::warn!(
            deprecated_key = "agent_socket_pattern",
            replacement = "[agent_transport].socket_pattern",
            "the flat agent_socket_pattern key is a deprecated alias; set \
             [agent_transport].socket_pattern instead (it will be removed in a documented \
             breaking change)"
        );
    }
    cfg.audit.validate().map_err(ConfigError::Invalid)?;
    cfg.validate_secrets()?;
    cfg.deployment.validate_control_plane(cfg.grpc_bind)?;
    cfg.storage.validate()?;
    cfg.network.validate()?;
    cfg.migration.validate()?;
    cfg.orchestrator.legacy_copy.validate()?;
    cfg.agent_transport.validate(cfg.deployment.topology)?;
    Ok(cfg)
}

impl ControlPlaneConfig {
    /// The dispatch transport actually used at runtime: `[agent_transport]`
    /// with `socket_pattern` filled from the deprecated flat
    /// `agent_socket_pattern` key when the section key is unset.
    pub fn effective_agent_transport(&self) -> AgentTransportConfig {
        let mut transport = self.agent_transport.clone();
        if transport.socket_pattern.is_none() {
            transport.socket_pattern = Some(self.agent_socket_pattern.clone());
        }
        transport.require_tcp = self.deployment.topology == DeploymentTopology::MultiHost;
        transport
    }

    /// Validate the dispatch posture against the declared topology. Called by
    /// [`load_controlplane_config`]; exposed for tests and for callers that
    /// assemble a `ControlPlaneConfig` without the loader.
    pub fn validate_agent_transport(&self) -> Result<(), ConfigError> {
        self.effective_agent_transport()
            .validate(self.deployment.topology)
    }

    /// Fill `[agent_transport].socket_pattern` from the deprecated flat key.
    /// Returns `true` when the alias was used (the loader warns once).
    fn apply_agent_transport_alias(&mut self) -> bool {
        if self.agent_transport.socket_pattern.is_some() {
            return false;
        }
        self.agent_transport.socket_pattern = Some(self.agent_socket_pattern.clone());
        true
    }

    /// End-user session JWT signing key.
    pub fn effective_user_jwt_secret(&self) -> String {
        self.secrets.user_jwt(&self.jwt_secret)
    }

    /// Short-lived console JWT signing key. The agent must be configured
    /// with the same effective value.
    pub fn effective_console_jwt_secret(&self) -> String {
        self.secrets.console_jwt(&self.jwt_secret)
    }

    /// Optional path to the control-plane-only Ed25519 private key used to
    /// sign hardened console/boot-log tickets (#1348). `None` keeps the
    /// legacy shared HS256 loopback/single-host compatibility mode and
    /// keeps the managed BFF console relay gated off.
    pub fn console_ticket_signing_key_path(&self) -> Option<PathBuf> {
        self.secrets.console_ticket_signing_key_path()
    }

    /// Legacy shared bearer token for single-host compatibility with
    /// nodes/agents that have no per-node credential (#1054). Explicit
    /// configuration wins; otherwise it is derived from the legacy master.
    /// New/multi-host dispatch uses the per-node credential minted at
    /// enrollment and rotated with the node certificate.
    pub fn effective_agent_auth_token(&self) -> String {
        self.secrets.agent_auth_token(&self.jwt_secret)
    }

    /// Explicit credential-encryption key from `[secrets]
    /// credential_encryption`. `None` means the store resolves
    /// `CHV_ENCRYPTION_KEY_FILE` / `CHV_ENCRYPTION_KEY` itself; the JWT
    /// signing secret is never used as a fallback (#336).
    pub fn effective_credential_encryption_key(&self) -> Option<String> {
        self.secrets.credential_encryption()
    }

    /// Explicit credential-encryption key file from `[secrets]
    /// credential_encryption_file`. Takes precedence over
    /// `CHV_ENCRYPTION_KEY_FILE` when the explicit key is unset.
    pub fn effective_credential_encryption_key_file(&self) -> Option<PathBuf> {
        self.secrets.credential_encryption_file()
    }

    /// Fail-closed validation of the #662 secret split. Run by
    /// [`load_controlplane_config`]; public for programmatic configs.
    pub fn validate_secrets(&self) -> Result<(), ConfigError> {
        validate_security_mode(&self.security)?;
        self.secrets.validate_explicit(true)?;
        let user = self.effective_user_jwt_secret();
        let console = self.effective_console_jwt_secret();
        let agent = self.effective_agent_auth_token();
        if !self.security.allow_insecure_agent_auth && secret_is_weak(&agent) {
            return Err(ConfigError::Invalid(
                "secrets.agent_auth_token (effective) must be at least 32 characters".to_string(),
            ));
        }
        let credential = self.effective_credential_encryption_key();
        let mut all = vec![
            ("secrets.user_jwt (effective)", user.as_str()),
            ("secrets.console_jwt (effective)", console.as_str()),
            ("secrets.agent_auth_token (effective)", agent.as_str()),
        ];
        if let Some(ref key) = credential {
            all.push(("secrets.credential_encryption (effective)", key.as_str()));
        }
        ensure_distinct_secrets(&all)?;
        if self.security.production
            && explicit_secret(&self.secrets.user_jwt).is_none()
            && explicit_secret(&self.secrets.console_jwt).is_none()
        {
            tracing::warn!(
                "user/console JWT keys are derived from the legacy jwt_secret; \
                 set [secrets] user_jwt/console_jwt for independent rotation"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_copy_config_defaults_and_validation() {
        let defaults = LegacyCopyConfig::default();
        assert_eq!(defaults.max_concurrent, 4);
        assert_eq!(defaults.max_concurrent_per_node, 1);
        assert_eq!(defaults.max_queued, 64);
        assert_eq!(defaults.queue_timeout_seconds, 3600);
        assert_eq!(defaults.timeout_base_seconds, 300);
        assert_eq!(defaults.timeout_seconds_per_gib, 120);
        assert_eq!(defaults.timeout_max_seconds, 604_800);
        defaults.validate().expect("defaults must validate");

        fn rejected(key: &str, mutate: impl FnOnce(&mut LegacyCopyConfig)) {
            let mut cfg = LegacyCopyConfig::default();
            mutate(&mut cfg);
            let err = cfg.validate().expect_err(&format!("{key} must be refused"));
            assert!(err.to_string().contains(key), "{err} must name {key}");
        }

        rejected("max_concurrent", |cfg| cfg.max_concurrent = 0);
        rejected("max_concurrent_per_node", |cfg| {
            cfg.max_concurrent_per_node = 0
        });
        rejected("max_concurrent_per_node", |cfg| {
            cfg.max_concurrent_per_node = cfg.max_concurrent + 1
        });
        rejected("max_queued", |cfg| cfg.max_queued = 0);
        rejected("queue_timeout_seconds", |cfg| cfg.queue_timeout_seconds = 0);
        rejected("timeout_base_seconds", |cfg| cfg.timeout_base_seconds = 0);
        rejected("timeout_max_seconds", |cfg| {
            cfg.timeout_max_seconds = cfg.timeout_base_seconds - 1
        });
    }

    /// The section is absent-safe (defaults), parses an explicit table
    /// verbatim, and the loader validates it. The supervised legacy-copy
    /// lane (#959) reads `[orchestrator.legacy_copy]` for its queue and
    /// concurrency budget and for the capacity-scaled copy deadline; after
    /// #1050 row 10 the deadline policy is also reused by direct Core copy
    /// dispatch while lane budget fields remain legacy-only.
    #[test]
    fn legacy_copy_config_parses_defaults_and_round_trips() {
        let absent: ControlPlaneConfig =
            toml::from_str(&minimal_cp_toml("")).expect("parse minimal config");
        assert_eq!(absent.orchestrator.legacy_copy, LegacyCopyConfig::default());

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("controlplane.toml");
        std::fs::write(
            &path,
            minimal_cp_toml(
                r#"
[orchestrator.legacy_copy]
max_concurrent = 8
max_concurrent_per_node = 2
max_queued = 16
queue_timeout_seconds = 1800
timeout_base_seconds = 60
timeout_seconds_per_gib = 30
timeout_max_seconds = 7200
"#,
            ),
        )
        .expect("write config");
        let cfg = load_controlplane_config(Some(&path)).expect("load config");
        assert_eq!(
            cfg.orchestrator.legacy_copy,
            LegacyCopyConfig {
                max_concurrent: 8,
                max_concurrent_per_node: 2,
                max_queued: 16,
                queue_timeout_seconds: 1800,
                timeout_base_seconds: 60,
                timeout_seconds_per_gib: 30,
                timeout_max_seconds: 7200,
            }
        );

        // Drift guard: the shipped example documents this section with the
        // documented defaults, and the loader validates it.
        let example = load_controlplane_config(Some(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/examples/controlplane.toml"
        ))))
        .expect("docs/examples/controlplane.toml must parse");
        assert_eq!(
            example.orchestrator.legacy_copy,
            LegacyCopyConfig::default()
        );
    }

    /// The loader must reject an invalid section, not merely the struct's
    /// `validate()`. Removing the `legacy_copy.validate()` call from
    /// `load_controlplane_config` fails this test.
    #[test]
    fn load_controlplane_config_rejects_invalid_legacy_copy_section() {
        let cases = [
            (
                "max_concurrent",
                "[orchestrator.legacy_copy]\nmax_concurrent = 0\n",
            ),
            (
                "timeout_max_seconds",
                "[orchestrator.legacy_copy]\ntimeout_base_seconds = 300\ntimeout_max_seconds = 60\n",
            ),
        ];
        for (key, section) in cases {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("controlplane.toml");
            std::fs::write(&path, minimal_cp_toml(section)).expect("write config");
            let err = load_controlplane_config(Some(&path))
                .expect_err("an invalid legacy_copy section must fail startup");
            assert!(
                err.to_string().contains(key),
                "the loader error must name {key}: {err}"
            );
        }
    }

    #[test]
    fn copy_deadline_scales_with_capacity() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let policy = LegacyCopyConfig::default();

        // 1 GiB -> base (300 s) + 120 s.
        assert_eq!(
            policy.copy_deadline(Some(GIB as i64)),
            Duration::from_secs(120 + 300)
        );
        // 10 GiB -> base + 10 * 120 s.
        assert_eq!(
            policy.copy_deadline(Some(10 * GIB as i64)),
            Duration::from_secs(1200 + 300)
        );
        // A partial GiB rounds up to a whole unit.
        assert_eq!(
            policy.copy_deadline(Some(1)),
            Duration::from_secs(120 + 300)
        );
        // The ceiling clamps 100 TiB well before the scaled value.
        assert_eq!(
            policy.copy_deadline(Some(100 * 1024 * GIB as i64)),
            Duration::from_secs(604_800)
        );
        // Unknown, zero and negative capacity use the ceiling, never the base.
        assert_eq!(policy.copy_deadline(None), Duration::from_secs(604_800));
        assert_eq!(policy.copy_deadline(Some(0)), Duration::from_secs(604_800));
        assert_eq!(policy.copy_deadline(Some(-1)), Duration::from_secs(604_800));
    }

    #[test]
    fn copy_deadline_arithmetic_saturates() {
        let policy = LegacyCopyConfig::default();
        assert_eq!(
            policy.copy_deadline(Some(i64::MAX)),
            Duration::from_secs(604_800),
            "an absurd capacity must saturate into the ceiling, not wrap into a short budget"
        );

        // A maximal per-GiB policy cannot wrap the multiply/add below the
        // configured ceiling either.
        let policy = LegacyCopyConfig {
            timeout_seconds_per_gib: u64::MAX,
            ..LegacyCopyConfig::default()
        };
        assert_eq!(
            policy.copy_deadline(Some(i64::MAX)),
            Duration::from_secs(604_800)
        );
    }

    #[test]
    fn migration_network_cidr_parses_masks_and_validates() {
        let cidr: Ipv4Cidr = "10.44.0.9/30".parse().expect("parse");
        assert_eq!(cidr.to_string(), "10.44.0.8/30");
        assert!(cidr.contains("10.44.0.8".parse().unwrap()));
        assert!(cidr.contains("10.44.0.11".parse().unwrap()));
        assert!(!cidr.contains("10.44.0.12".parse().unwrap()));

        let mut cfg = ControlPlaneMigrationConfig::default();
        assert_eq!(cfg.parsed_network_cidr().expect("unset"), None);
        cfg.network_cidr = Some("10.44.0.0/24".to_string());
        assert_eq!(
            cfg.parsed_network_cidr()
                .expect("valid")
                .expect("present")
                .prefix(),
            24
        );
        cfg.network_cidr = Some("10.44.0.0".to_string());
        assert!(
            cfg.parsed_network_cidr().is_err(),
            "a bare address is not a segment"
        );
        cfg.network_cidr = Some("10.44.0.0/33".to_string());
        assert!(
            cfg.validate().is_err(),
            "an impossible prefix fails startup"
        );
    }

    #[test]
    fn migration_tls_ca_paths_are_an_all_or_nothing_pair() {
        let mut cfg = ControlPlaneMigrationConfig::default();
        assert!(cfg.validate().is_ok(), "both unset is valid");

        cfg.ca_cert_path = Some(PathBuf::from("/etc/chv/migration/ca.crt"));
        assert!(cfg.validate().is_err(), "certificate without key fails");

        cfg.ca_key_path = Some(PathBuf::from("/etc/chv/migration/ca.key"));
        assert!(
            cfg.validate().is_ok(),
            "complete pair passes config validation"
        );

        cfg.ca_cert_path = None;
        assert!(cfg.validate().is_err(), "key without certificate fails");
    }

    #[test]
    fn audit_outbox_defaults_are_inert_and_validation_rejects_zero() {
        let cfg = AuditConfig::default();
        assert_eq!(cfg.outbox_dispatch_interval_secs, 1);
        assert_eq!(cfg.outbox_retention_days, 7);
        assert!(cfg.validate().is_ok());

        let zero_interval = AuditConfig {
            outbox_dispatch_interval_secs: 0,
            ..Default::default()
        };
        assert!(
            zero_interval.validate().is_err(),
            "a zero dispatch interval would busy-loop"
        );

        let zero_retention = AuditConfig {
            outbox_retention_days: 0,
            ..Default::default()
        };
        assert!(zero_retention.validate().is_err());

        let long_retention = AuditConfig {
            outbox_retention_days: 366,
            ..Default::default()
        };
        assert!(long_retention.validate().is_err());

        let max_retention = AuditConfig {
            outbox_retention_days: 365,
            ..Default::default()
        };
        assert!(max_retention.validate().is_ok());
    }

    #[test]
    fn alerting_and_notifications_default_to_no_op() {
        let monitoring = MonitoringConfig::default();
        // Alerting: on by default but inert with zero rules.
        assert!(monitoring.alerting.enabled);
        assert_eq!(monitoring.alerting.evaluation_interval_secs, 15);
        assert_eq!(monitoring.alerting.max_rules, 200);
        assert!(monitoring.alerting.validate().is_ok());
        // Notifications: nothing configured — no destination, no
        // secret requirement, valid.
        assert!(!monitoring.notifications.has_destination());
        assert!(monitoring.notifications.webhook_url.is_none());
        assert!(monitoring.notifications.webhook_signing_secret.is_empty());
        assert!(monitoring.notifications.validate().is_ok());
    }

    #[test]
    fn alerting_sections_parse_from_toml() {
        let raw = r#"
[monitoring.alerting]
enabled = false
evaluation_interval_secs = 30
max_rules = 50

[monitoring.notifications]
webhook_url = "https://alerts.example.internal/hooks/chv"
webhook_signing_secret = "0123456789abcdef0123456789abcdef"
max_attempts = 4
dispatch_interval_secs = 10
max_batch = 5
"#;
        let value: toml::Value = toml::from_str(raw).expect("parse toml");
        let alerting: MonitoringAlertingConfig = value
            .get("monitoring")
            .unwrap()
            .get("alerting")
            .map(|v| MonitoringAlertingConfig::deserialize(v.clone()).expect("alerting section"))
            .unwrap_or_default();
        assert!(!alerting.enabled);
        assert_eq!(alerting.evaluation_interval_secs, 30);
        assert_eq!(alerting.max_rules, 50);

        let notifications: MonitoringNotificationsConfig = value
            .get("monitoring")
            .unwrap()
            .get("notifications")
            .map(|v| {
                MonitoringNotificationsConfig::deserialize(v.clone())
                    .expect("notifications section")
            })
            .unwrap_or_default();
        assert!(notifications.has_destination());
        assert_eq!(
            notifications.webhook_url.as_deref(),
            Some("https://alerts.example.internal/hooks/chv")
        );
        assert_eq!(notifications.webhook_signing_secret.as_str().len(), 32);
        assert_eq!(notifications.max_attempts, 4);
        assert_eq!(notifications.dispatch_interval_secs, 10);
        assert_eq!(notifications.max_batch, 5);
        assert!(notifications.validate().is_ok());
    }

    #[test]
    fn notification_secret_is_debug_redacted() {
        let cfg = MonitoringNotificationsConfig {
            webhook_signing_secret: NotificationSecret(
                "super-secret-value-never-in-logs".to_string(),
            ),
            ..Default::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("super-secret-value"),
            "secret leaked: {rendered}"
        );
        assert!(rendered.contains("[redacted]"));
    }

    #[test]
    fn notifications_validation_rejects_bad_destinations() {
        let secret = NotificationSecret("0123456789abcdef0123456789abcdef".to_string());
        let base = || MonitoringNotificationsConfig {
            webhook_signing_secret: secret.clone(),
            ..Default::default()
        };

        // Plain HTTP is rejected.
        let mut cfg = base();
        cfg.webhook_url = Some("http://alerts.example.internal/hook".into());
        assert!(cfg.validate().is_err());

        // Credentials in the URL are rejected.
        let mut cfg = base();
        cfg.webhook_url = Some("https://user:pass@alerts.example.internal/hook".into());
        assert!(cfg.validate().is_err());

        // Link-local (cloud metadata) is rejected.
        let mut cfg = base();
        cfg.webhook_url = Some("https://169.254.169.254/latest/meta-data".into());
        assert!(cfg.validate().is_err());

        // …in every encoding form the WHATWG URL parser accepts: the
        // same parser reqwest uses at send time, so none of these
        // can slip past boot validation and still be dialed.
        for bypass in [
            "https://2852039166/hook",               // integer 169.254.169.254
            "https://0xa9fea9fe/hook",               // hex 169.254.169.254
            "https://[::ffff:169.254.169.254]/hook", // IPv4-mapped
            "https://[::169.254.169.254]/hook",      // IPv4-compatible
            "https://[fe80::1]/hook",                // link-local range, not just fe80::
            "https://[::]/hook",                     // unspecified v6
            "https://255.255.255.255/hook",          // broadcast
        ] {
            let mut cfg = base();
            cfg.webhook_url = Some(bypass.into());
            let err = cfg.validate().unwrap_err();
            assert!(
                err.contains("link-local") || err.contains("unspecified"),
                "{bypass} must be rejected as a metadata/SSRF hazard: {err}"
            );
        }

        // Unspecified address is rejected.
        let mut cfg = base();
        cfg.webhook_url = Some("https://0.0.0.0/hook".into());
        assert!(cfg.validate().is_err());

        // A destination without a signing secret is rejected.
        let cfg = MonitoringNotificationsConfig {
            webhook_url: Some("https://alerts.example.internal/hook".into()),
            ..Default::default()
        };
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("webhook_signing_secret"), "{err}");

        // A too-short secret is rejected.
        let cfg = MonitoringNotificationsConfig {
            webhook_url: Some("https://alerts.example.internal/hook".into()),
            webhook_signing_secret: NotificationSecret("short".to_string()),
            ..Default::default()
        };
        assert!(cfg.validate().is_err());

        // Loopback, private hosts and ports are legitimate internal
        // destinations for an operator-configured webhook.
        let mut cfg = base();
        cfg.webhook_url = Some("https://127.0.0.1:9443/hook".into());
        assert!(cfg.validate().is_ok());
        let mut cfg = base();
        cfg.webhook_url = Some("https://10.1.2.3/hook".into());
        assert!(cfg.validate().is_ok());
        let mut cfg = base();
        cfg.slack_webhook_url = Some("https://hooks.slack.com/services/T/B/X".into());
        assert!(cfg.validate().is_ok());

        // Range checks.
        let mut cfg = base();
        cfg.max_attempts = 21;
        assert!(cfg.validate().is_err());
        let mut cfg = base();
        cfg.dispatch_interval_secs = 0;
        assert!(cfg.validate().is_err());
        let mut cfg = base();
        cfg.max_batch = 51;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn alerting_validation_rejects_out_of_range() {
        let cfg = MonitoringAlertingConfig {
            evaluation_interval_secs: 4,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = MonitoringAlertingConfig {
            evaluation_interval_secs: 61,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = MonitoringAlertingConfig {
            evaluation_interval_secs: 60,
            ..Default::default()
        };
        assert!(cfg.validate().is_ok());
        let cfg = MonitoringAlertingConfig {
            max_rules: 0,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = MonitoringAlertingConfig {
            max_rules: 501,
            ..Default::default()
        };
        assert!(cfg.validate().is_err());
        let cfg = MonitoringAlertingConfig {
            max_rules: 500,
            ..Default::default()
        };
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn example_controlplane_toml_documents_alerting_sections() {
        // Drift guard: the shipped example documents the alerting and
        // notifications sections with their no-op-by-default contract.
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/examples/controlplane.toml"
        );
        let config = load_controlplane_config(Some(std::path::Path::new(path)))
            .expect("docs/examples/controlplane.toml must parse");
        assert!(config.monitoring.alerting.enabled);
        assert_eq!(config.monitoring.alerting.evaluation_interval_secs, 15);
        assert_eq!(config.monitoring.alerting.max_rules, 200);
        // No destination in the shipped example: notifications off.
        assert!(!config.monitoring.notifications.has_destination());
        assert!(config.monitoring.notifications.webhook_url.is_none());
        assert_eq!(config.monitoring.notifications.max_attempts, 8);
        assert!(config.monitoring.notifications.validate().is_ok());
        assert!(config.monitoring.alerting.validate().is_ok());
    }

    #[test]
    fn example_controlplane_toml_parses_with_guest_ingestion_sections() {
        // Drift guard for docs/examples/controlplane.toml: the shipped
        // example must stay loadable as the real control-plane config
        // (guest ingestion + http_tls sections included, ADR-026).
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/examples/controlplane.toml"
        );
        let config = load_controlplane_config(Some(std::path::Path::new(path)))
            .expect("docs/examples/controlplane.toml must parse");
        let guest = &config.monitoring.guest_ingestion;
        // The example documents the disabled-by-default contract.
        assert!(!guest.enabled);
        assert_eq!(guest.credential_ttl_days, 30);
        assert!(guest.agent_ca_cert_path.is_some());
        assert!(config.http_tls.is_some(), "example documents [http_tls]");
    }

    #[test]
    fn watchdog_section_parses_with_defaults_and_overrides() {
        let base = r#"
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://localhost:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
node_id = "test-node"
jwt_secret = "0123456789abcdef0123456789abcdef"
"#;
        // Without the section: disabled with the documented defaults —
        // existing agent.toml files are unaffected.
        let cfg = load_agent_config_from_str(base).expect("parse without section");
        assert!(!cfg.watchdog.enabled);
        assert_eq!(cfg.watchdog.boot_marker, "systemd-logind");
        assert_eq!(cfg.watchdog.stall_secs, 120);
        assert_eq!(cfg.watchdog.max_reboots, 2);
        assert_eq!(cfg.watchdog.healthy_reset_secs, 900);

        // With the section: every field overridable (a non-systemd
        // guest image needs a custom marker).
        let cfg = load_agent_config_from_str(&format!(
            "{base}\n[watchdog]\nenabled = true\nboot_marker = \"login:\"\nstall_secs = 45\nmax_reboots = 1\nhealthy_reset_secs = 300\n"
        ))
        .expect("parse with section");
        assert!(cfg.watchdog.enabled);
        assert_eq!(cfg.watchdog.boot_marker, "login:");
        assert_eq!(cfg.watchdog.stall_secs, 45);
        assert_eq!(cfg.watchdog.max_reboots, 1);
        assert_eq!(cfg.watchdog.healthy_reset_secs, 300);
    }

    #[test]
    fn agent_stord_config_path_defaults_none_and_parses() {
        // #385: stord_config_path is an explicit opt-in — absent means
        // today's generated-config respawn, byte-exactly.
        let base = r#"
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://localhost:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
node_id = "test-node"
jwt_secret = "0123456789abcdef0123456789abcdef"
"#;
        let cfg = load_agent_config_from_str(base).expect("parse without key");
        assert_eq!(cfg.stord_config_path, None);

        let cfg = load_agent_config_from_str(&format!(
            "{base}\nstord_config_path = \"/etc/chv/stord.toml\"\n"
        ))
        .expect("parse with key");
        assert_eq!(
            cfg.stord_config_path,
            Some(PathBuf::from("/etc/chv/stord.toml"))
        );
    }

    #[test]
    fn agent_nwd_config_path_defaults_none_and_parses() {
        // #504: nwd_config_path is an explicit opt-in — absent means
        // today's generated-config respawn, byte-exactly (mirrors the
        // #385 stord_config_path contract).
        let base = r#"
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://localhost:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
node_id = "test-node"
jwt_secret = "0123456789abcdef0123456789abcdef"
"#;
        let cfg = load_agent_config_from_str(base).expect("parse without key");
        assert_eq!(cfg.nwd_config_path, None);

        let cfg = load_agent_config_from_str(&format!(
            "{base}\nnwd_config_path = \"/etc/chv/nwd.toml\"\n"
        ))
        .expect("parse with key");
        assert_eq!(
            cfg.nwd_config_path,
            Some(PathBuf::from("/etc/chv/nwd.toml"))
        );
    }

    fn load_agent_config_from_str(
        contents: &str,
    ) -> Result<AgentConfig, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("agent.toml");
        std::fs::write(&config_path, contents).expect("write config");
        Ok(load_agent_config(Some(&config_path))?)
    }

    #[test]
    fn example_agent_toml_parses_stord_and_nwd_pass_through_fields() {
        // Drift guard for docs/examples/agent.toml: the shipped example is
        // copied verbatim into the package's /etc/chv/agent.toml, so these
        // top-level keys must actually deserialize (a stray `[security]`
        // header silently turns them into ignored sub-keys).
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/examples/agent.toml"
        );
        let config = load_agent_config(Some(std::path::Path::new(path)))
            .expect("docs/examples/agent.toml must parse");
        assert_eq!(
            config.stord_path_allowlist,
            vec![
                std::path::PathBuf::from("/var/lib/chv/storage"),
                std::path::PathBuf::from("/var/lib/chv/agent/vms"),
            ]
        );
        assert_eq!(
            config.stord_config_path.as_deref(),
            Some(std::path::Path::new("/etc/chv/stord.toml"))
        );
        assert_eq!(
            config.nwd_config_path.as_deref(),
            Some(std::path::Path::new("/etc/chv/nwd.toml"))
        );
    }

    #[test]
    fn load_agent_config_auto_generates_secret_when_default() {
        let cfg = load_agent_config(None).expect("should succeed with auto-generated secret");
        assert!(cfg.console_enabled);
        assert_ne!(cfg.jwt_secret, "chv-dev-secret-change-in-production");
        assert!(
            cfg.jwt_secret.len() >= 32,
            "auto-generated secret should be at least 32 chars"
        );
    }

    #[test]
    fn join_mode_agent_config_keeps_console_disabled_and_never_requires_shared_secret() {
        let cfg = load_agent_config_from_str(
            r#"
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://10.0.0.1:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
node_id = "node-a"
deployment.topology = "single-host"
authority_mode = "core-managed"
console_enabled = false
jwt_secret = ""
"#,
        )
        .expect("join-mode config must load without a shared JWT secret");
        assert!(!cfg.console_enabled);
        assert_eq!(
            cfg.jwt_secret, "",
            "join-mode config must not auto-generate or materialize a shared secret"
        );
    }

    #[test]
    fn load_agent_config_auto_generates_secret_when_short() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("agent.toml");
        std::fs::write(
            &config_path,
            r#"
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://localhost:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
node_id = "test-node"
jwt_secret = "tooshort"
"#,
        )
        .expect("write config");

        let cfg = load_agent_config(Some(&config_path))
            .expect("should succeed with auto-generated secret");
        assert_ne!(cfg.jwt_secret, "tooshort");
        assert!(cfg.jwt_secret.len() >= 32);
        assert_eq!(
            cfg.core_store_path,
            PathBuf::from("/var/lib/chv/agent/core.db")
        );
        assert_eq!(
            cfg.core_api_socket_path,
            PathBuf::from("/run/chv/core/core-v1.sock")
        );
    }

    #[test]
    fn controlplane_webui_section_defaults_disabled_and_parses_overrides() {
        // #447: the [webui] section is an explicit opt-in — absent
        // means disabled with the packaged-tree default dir, so every
        // existing controlplane.toml is unaffected (fail-closed).
        let cfg = load_controlplane_config(None).expect("default controlplane config");
        assert!(!cfg.webui.enabled);
        assert_eq!(cfg.webui.dir, PathBuf::from("/usr/share/chv/ui"));

        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("controlplane.toml");
        std::fs::write(
            &config_path,
            r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "a]Kx8v2mN!pR7qYsW3dF6gH9jL0nBcTe"

[webui]
enabled = true
dir = "/opt/chv/ui"
"#,
        )
        .expect("write config");

        let cfg = load_controlplane_config(Some(&config_path)).expect("parse with [webui] section");
        assert!(cfg.webui.enabled);
        assert_eq!(cfg.webui.dir, PathBuf::from("/opt/chv/ui"));

        // Invalid: a non-path value for `dir` is a parse error, not a
        // silent default (fail-closed on misconfiguration).
        std::fs::write(
            &config_path,
            r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "a]Kx8v2mN!pR7qYsW3dF6gH9jL0nBcTe"

[webui]
enabled = true
dir = 1234
"#,
        )
        .expect("write config");
        assert!(load_controlplane_config(Some(&config_path)).is_err());
    }

    #[test]
    fn load_controlplane_config_auto_generates_secret_when_default() {
        let cfg =
            load_controlplane_config(None).expect("should succeed with auto-generated secret");
        assert_ne!(cfg.jwt_secret, "chv-dev-secret-change-in-production");
        assert!(cfg.jwt_secret.len() >= 32);
    }

    #[test]
    fn load_controlplane_config_reads_explicit_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("controlplane.toml");
        std::fs::write(
            &config_path,
            r#"
grpc_bind = "0.0.0.0:9443"
http_bind = "0.0.0.0:9080"
log_level = "debug"
runtime_dir = "/tmp/chv-controlplane"
jwt_secret = "a]Kx8v2mN!pR7qYsW3dF6gH9jL0nBcTe"

[tls]
server_cert_path = "/tmp/server.crt"
server_key_path = "/tmp/server.key"
client_ca_path = "/tmp/ca.crt"

[database]
url = "sqlite:///tmp/test.db"
migrations_dir = "custom/migrations"
max_connections = 32
min_connections = 2
acquire_timeout_secs = 7
idle_timeout_secs = 90
max_lifetime_secs = 1200
"#,
        )
        .expect("write config");

        let config = load_controlplane_config(Some(&config_path)).expect("config should load");
        assert_eq!(
            config.grpc_bind,
            "0.0.0.0:9443".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            config.http_bind,
            "0.0.0.0:9080".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(config.log_level, "debug");
        assert_eq!(config.runtime_dir, PathBuf::from("/tmp/chv-controlplane"));
        assert_eq!(config.database.url, "sqlite:///tmp/test.db");
        assert_eq!(
            config.database.migrations_dir,
            PathBuf::from("custom/migrations")
        );
        assert_eq!(config.database.max_connections, 32);
        assert_eq!(config.database.min_connections, 2);
        assert_eq!(config.database.acquire_timeout_secs, 7);
        assert_eq!(config.database.idle_timeout_secs, 90);
        assert_eq!(config.database.max_lifetime_secs, 1200);
        assert_eq!(
            config.tls.server_cert_path,
            Some(PathBuf::from("/tmp/server.crt"))
        );
        assert_eq!(
            config.tls.server_key_path,
            Some(PathBuf::from("/tmp/server.key"))
        );
        assert_eq!(
            config.tls.client_ca_path,
            Some(PathBuf::from("/tmp/ca.crt"))
        );
    }

    #[test]
    fn agent_authority_mode_is_strict_and_defaults_core_managed() {
        #[derive(Deserialize)]
        struct Wrapper {
            #[serde(default)]
            authority_mode: AgentAuthorityMode,
        }
        let defaulted: Wrapper = toml::from_str("").unwrap();
        assert_eq!(defaulted.authority_mode, AgentAuthorityMode::CoreManaged);
        let legacy: Wrapper = toml::from_str("authority_mode = 'legacy'").unwrap();
        assert_eq!(legacy.authority_mode, AgentAuthorityMode::Legacy);
        let native: Wrapper = toml::from_str("authority_mode = 'core-native'").unwrap();
        assert_eq!(native.authority_mode, AgentAuthorityMode::CoreNative);
        assert!(toml::from_str::<Wrapper>("authority_mode = 'core'").is_err());
    }

    #[test]
    fn core_managed_also_materializes_console_jwt_secret() {
        // Core-managed agents run the console server on this secret; a
        // default or short secret must not survive config load.
        let mut config = AgentConfig {
            authority_mode: AgentAuthorityMode::CoreManaged,
            jwt_secret: "short".to_owned(),
            ..AgentConfig::default()
        };
        materialize_agent_jwt_secret(&mut config);
        assert_eq!(config.authority_mode, AgentAuthorityMode::CoreManaged);
        assert!(config.jwt_secret.len() >= 32);
        assert_ne!(config.jwt_secret, "short");
    }

    #[test]
    fn nwd_config_fabric_defaults_and_overrides() {
        let defaulted = load_nwd_config(None).expect("default nwd config");
        assert!(!defaulted.fabric.enabled);
        assert_eq!(
            defaulted.fabric.state_dir,
            PathBuf::from("/var/lib/chv/nwd/fabric")
        );
        assert_eq!(defaulted.fabric.name_prefix, "chv");
        assert_eq!(defaulted.fabric.wireguard_port, 65001);
        assert_eq!(defaulted.fabric.vxlan_port, 4789);
        assert_eq!(defaulted.fabric.default_tenant_mtu, 1380);
        assert_eq!(defaulted.fabric.default_fabric_mtu, 1440);

        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("nwd.toml");
        std::fs::write(
            &config_path,
            r#"
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"

[fabric]
enabled = true
state_dir = "/var/lib/chv/nwd/fabric"
name_prefix = "chv"
wireguard_port = 65002
vxlan_port = 4790
default_tenant_mtu = 1370
default_fabric_mtu = 1430
"#,
        )
        .expect("write config");

        let cfg = load_nwd_config(Some(&config_path)).expect("nwd config");
        assert!(cfg.fabric.enabled);
        assert_eq!(cfg.fabric.wireguard_port, 65002);
        assert_eq!(cfg.fabric.vxlan_port, 4790);
        assert_eq!(cfg.fabric.default_tenant_mtu, 1370);
        assert_eq!(cfg.fabric.default_fabric_mtu, 1430);
    }

    #[test]
    fn core_native_does_not_materialize_unused_jwt_secret() {
        // Core-native returns into run_core_native before the console server
        // is constructed: there is no in-process consumer, so the configured
        // value is stored untouched and nothing is minted on disk.
        let mut config = AgentConfig {
            authority_mode: AgentAuthorityMode::CoreNative,
            jwt_secret: "short".to_owned(),
            ..AgentConfig::default()
        };
        materialize_agent_jwt_secret(&mut config);
        assert_eq!(config.authority_mode, AgentAuthorityMode::CoreNative);
        assert_eq!(config.jwt_secret, "short");
    }

    #[test]
    fn stord_migration_receiver_fields_parse_with_defaults_and_overrides() {
        let base = r#"
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "/var/lib/chv/storage/localdisk"
log_level = "info"
"#;

        // Without any receiver fields (and even with the client half set):
        // the four receiver fields stay raw Option::None — validation is the
        // startup loader's job, not this crate's.
        let cfg = load_stord_config_from_str(base).expect("parse without receiver fields");
        assert!(!cfg.migration.enabled);
        assert_eq!(cfg.migration.listen_addr, None);
        assert_eq!(cfg.migration.server_cert_path, None);
        assert_eq!(cfg.migration.server_key_path, None);
        assert_eq!(cfg.migration.client_ca_path, None);
        // Issue #663 defaults: no authorization material, fail-closed
        // insecure flag off, and aggregate per-destination-node admission
        // limits sized for multi-volume VMs (16 streams / 64 TiB).
        assert_eq!(cfg.migration.node_id, None);
        assert_eq!(cfg.migration.signing_secret, None);
        assert_eq!(cfg.migration.signing_secret_file, None);
        assert!(!cfg.migration.allow_insecure_unauthenticated);
        assert_eq!(cfg.migration.max_inflight_receiving, 16);
        assert_eq!(
            cfg.migration.max_inflight_receiving_bytes,
            64 * 1024 * 1024 * 1024 * 1024
        );

        // With receiver fields set: every field round-trips as configured
        // (listen_addr stays a String; it is parsed by the fail-closed
        // startup loader, so even an invalid value must parse here).
        let cfg = load_stord_config_from_str(
            r#"
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "/var/lib/chv/storage/localdisk"
log_level = "info"

[migration]
enabled = true
client_cert_path = "/etc/chv/tls/stord-client.crt"
client_key_path = "/etc/chv/tls/stord-client.key"
ca_cert_path = "/etc/chv/tls/chv-ca.crt"
dest_server_name = "stord-peer.internal"
listen_addr = "127.0.0.1:50052"
server_cert_path = "/etc/chv/tls/stord-server.crt"
server_key_path = "/etc/chv/tls/stord-server.key"
client_ca_path = "/etc/chv/tls/chv-ca.crt"
node_id = "node-b"
signing_secret_file = "/etc/chv/migration/signing-secret"
max_inflight_receiving = 5
max_inflight_receiving_bytes = 1099511627776
"#,
        )
        .expect("parse with receiver fields");
        assert!(cfg.migration.enabled);
        assert_eq!(
            cfg.migration.listen_addr.as_deref(),
            Some("127.0.0.1:50052")
        );
        assert_eq!(
            cfg.migration.server_cert_path,
            Some(PathBuf::from("/etc/chv/tls/stord-server.crt"))
        );
        assert_eq!(
            cfg.migration.server_key_path,
            Some(PathBuf::from("/etc/chv/tls/stord-server.key"))
        );
        assert_eq!(
            cfg.migration.client_ca_path,
            Some(PathBuf::from("/etc/chv/tls/chv-ca.crt"))
        );
        assert_eq!(cfg.migration.node_id.as_deref(), Some("node-b"));
        assert_eq!(
            cfg.migration.signing_secret_file,
            Some(PathBuf::from("/etc/chv/migration/signing-secret"))
        );
        assert_eq!(cfg.migration.max_inflight_receiving, 5);
        assert_eq!(
            cfg.migration.max_inflight_receiving_bytes,
            1_099_511_627_776
        );
    }

    #[test]
    fn controlplane_migration_authorization_config_defaults_and_overrides() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("controlplane.toml");
        std::fs::write(
            &config_path,
            r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "a]Kx8v2mN!pR7qYsW3dF6gH9jL0nBcTe"

[database]
url = "sqlite:///tmp/test.db"
migrations_dir = "migrations"

[migration]
signing_secret_file = "/etc/chv/migration/signing-secret"
token_ttl_seconds = 120
allow_insecure_unauthenticated = false
"#,
        )
        .expect("write config");

        let config = load_controlplane_config(Some(&config_path)).expect("config should load");
        assert_eq!(
            config.migration.signing_secret_file,
            Some(PathBuf::from("/etc/chv/migration/signing-secret"))
        );
        assert_eq!(config.migration.token_ttl_seconds, 120);
        assert!(!config.migration.allow_insecure_unauthenticated);

        let defaults = ControlPlaneMigrationConfig::default();
        assert_eq!(defaults.signing_secret, None);
        assert_eq!(defaults.signing_secret_file, None);
        assert_eq!(defaults.token_ttl_seconds, 300);
        assert!(!defaults.allow_insecure_unauthenticated);
    }

    fn load_stord_config_from_str(
        contents: &str,
    ) -> Result<StordConfig, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("stord.toml");
        std::fs::write(&config_path, contents).expect("write config");
        Ok(load_stord_config(Some(&config_path))?)
    }

    #[test]
    fn export_defaults_to_off_and_valid() {
        let monitoring = MonitoringConfig::default();
        assert!(!monitoring.export.enabled);
        assert!(monitoring.export.destination_url.is_none());
        assert!(monitoring.export.metric_ids.is_empty());
        assert!(monitoring.export.validate().is_ok());
    }

    #[test]
    fn export_section_parses_from_toml() {
        let raw = r#"
[monitoring.export]
enabled = true
destination_url = "https://victoriametrics.internal:8428/api/v1/write"
interval_secs = 30
max_backfill_secs = 900
lag_degraded_secs = 180
metric_ids = ["vm.cpu.capacity_ratio", "vm.memory.guest_available_bytes"]
target_kinds = ["vm"]
sources = ["vmm", "derived"]
"#;
        let value: toml::Value = toml::from_str(raw).expect("parse toml");
        let export: MonitoringExportConfig = value
            .get("monitoring")
            .unwrap()
            .get("export")
            .map(|v| MonitoringExportConfig::deserialize(v.clone()).expect("export section"))
            .unwrap_or_default();
        assert!(export.enabled);
        assert_eq!(
            export.destination_url.as_deref(),
            Some("https://victoriametrics.internal:8428/api/v1/write")
        );
        assert_eq!(export.metric_ids.len(), 2);
        assert_eq!(export.target_kinds, vec!["vm".to_string()]);
        assert!(export.validate().is_ok());
    }

    #[test]
    fn export_rejects_unknown_fields() {
        let raw = r#"
[monitoring.export]
enabled = true
destination_url = "https://vm.internal:8428/api/v1/write"
metric_ids = ["vm.cpu.capacity_ratio"]
nonsense = true
"#;
        let value: toml::Value = toml::from_str(raw).expect("parse toml");
        let err = MonitoringExportConfig::deserialize(
            value
                .get("monitoring")
                .unwrap()
                .get("export")
                .unwrap()
                .clone(),
        )
        .expect_err("unknown field must be rejected");
        assert!(err.to_string().contains("nonsense"), "{err}");
    }

    fn export_config_for_validate() -> MonitoringExportConfig {
        MonitoringExportConfig {
            enabled: true,
            destination_url: Some("https://victoriametrics.internal:8428/api/v1/write".into()),
            metric_ids: vec!["vm.cpu.capacity_ratio".into()],
            ..Default::default()
        }
    }

    #[test]
    fn export_requires_destination_and_selection_when_enabled() {
        // No destination.
        let mut cfg = export_config_for_validate();
        cfg.destination_url = None;
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("destination_url"), "{err}");
        // No metric selection: an egress surface must be explicit.
        let mut cfg = export_config_for_validate();
        cfg.metric_ids = Vec::new();
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("metric_ids"), "{err}");
        // Disabled sections are exempt (the shipped default).
        let mut cfg = export_config_for_validate();
        cfg.enabled = false;
        cfg.destination_url = None;
        cfg.metric_ids = Vec::new();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn export_rejects_unsafe_destinations() {
        let mut cfg = export_config_for_validate();
        cfg.destination_url = Some("http://victoriametrics.internal:8428/api/v1/write".into());
        assert!(cfg.validate().unwrap_err().contains("https://"));
        // Cloud-metadata hazard, same rule as notifications.
        let mut cfg = export_config_for_validate();
        cfg.destination_url = Some("https://169.254.169.254/api/v1/write".into());
        assert!(cfg.validate().unwrap_err().contains("link-local"));
        // Credentials in the URL.
        let mut cfg = export_config_for_validate();
        cfg.destination_url =
            Some("https://user:secret@victoriametrics.internal:8428/api/v1/write".into());
        assert!(cfg.validate().unwrap_err().contains("credentials"));
        // Internal private/loopback receivers are legitimate.
        let mut cfg = export_config_for_validate();
        cfg.destination_url = Some("https://127.0.0.1:8428/api/v1/write".into());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn export_rejects_bad_filters_and_bounds() {
        let mut cfg = export_config_for_validate();
        cfg.target_kinds = vec!["volume".into()];
        assert!(cfg.validate().unwrap_err().contains("target_kinds"));
        let mut cfg = export_config_for_validate();
        cfg.sources = vec!["guest".into()];
        assert!(cfg.validate().unwrap_err().contains("sources"));
        let mut cfg = export_config_for_validate();
        cfg.metric_ids = vec!["a".into(), "a".into()];
        assert!(cfg.validate().unwrap_err().contains("twice"));
        let mut cfg = export_config_for_validate();
        cfg.interval_secs = 1;
        assert!(cfg.validate().unwrap_err().contains("interval_secs"));
        let mut cfg = export_config_for_validate();
        cfg.lag_degraded_secs = 3600;
        cfg.max_backfill_secs = 300;
        // The degraded marker must be reachable inside the catch-up
        // window, or it could never fire.
        assert!(cfg.validate().unwrap_err().contains("lag_degraded_secs"));
        let mut cfg = export_config_for_validate();
        cfg.metric_ids = (0..65).map(|i| format!("m{i}")).collect();
        assert!(cfg.validate().unwrap_err().contains("at most 64"));
    }

    #[test]
    fn export_bearer_token_and_ca_paths_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        std::fs::write(&token, "sufficiently-long-token-material").unwrap();

        let mut cfg = export_config_for_validate();
        cfg.bearer_token_path = Some(dir.path().join("missing"));
        assert!(cfg.validate().unwrap_err().contains("bearer_token_path"));

        cfg.bearer_token_path = Some(token.clone());
        assert!(cfg.validate().is_ok());

        // Empty token file: an empty Authorization header is never a
        // real deployment shape.
        std::fs::write(&token, "").unwrap();
        assert!(cfg.validate().unwrap_err().contains("bearer_token_path"));

        let mut cfg = export_config_for_validate();
        cfg.ca_cert_path = Some(dir.path().join("missing-ca.pem"));
        assert!(cfg.validate().unwrap_err().contains("ca_cert_path"));
    }

    // ---------------------------------------------------------------------
    // #662: per-purpose secrets and fail-closed agent authentication.
    // ---------------------------------------------------------------------

    const TEST_MASTER: &str = "legacy-master-0123456789abcdef0123456789abcdef";

    fn control_plane_with_master(master: &str) -> ControlPlaneConfig {
        ControlPlaneConfig {
            jwt_secret: master.to_string(),
            ..Default::default()
        }
    }

    fn agent_with_master(master: &str) -> AgentConfig {
        AgentConfig {
            jwt_secret: master.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn legacy_master_derives_distinct_stable_per_purpose_secrets() {
        let cfg = control_plane_with_master(TEST_MASTER);
        let user = cfg.effective_user_jwt_secret();
        let console = cfg.effective_console_jwt_secret();
        let agent = cfg.effective_agent_auth_token();
        assert_eq!(user, cfg.effective_user_jwt_secret());
        assert_eq!(console, cfg.effective_console_jwt_secret());
        assert_eq!(agent, cfg.effective_agent_auth_token());
        assert_ne!(user, console, "user and console keys must be distinct");
        assert_ne!(user, agent, "user and agent keys must be distinct");
        assert_ne!(console, agent, "console and agent keys must be distinct");
        // Not simply the legacy master re-used verbatim.
        assert_ne!(user, TEST_MASTER);
        assert!(cfg.validate_secrets().is_ok());

        // A single-host agent sharing the legacy master derives the same
        // console + agent keys, which is what keeps existing installs
        // working without new configuration.
        let agent_cfg = agent_with_master(TEST_MASTER);
        assert_eq!(agent_cfg.effective_console_jwt_secret(), console);
        assert_eq!(agent_cfg.effective_agent_auth_token(), agent);
    }

    #[test]
    fn explicit_secrets_override_derivations() {
        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.secrets.user_jwt = Some("user-key-0123456789abcdef0123456789aaaa".into());
        cfg.secrets.console_jwt = Some("console-key-0123456789abcdef0123456789".into());
        cfg.secrets.agent_auth_token = Some("agent-key-0123456789abcdef0123456789ab".into());
        cfg.secrets.credential_encryption =
            Some("credential-key-0123456789abcdef0123456789".into());
        cfg.secrets.credential_encryption_file = Some(PathBuf::from("/etc/chv/encryption.key"));
        assert_eq!(
            cfg.effective_user_jwt_secret(),
            "user-key-0123456789abcdef0123456789aaaa"
        );
        assert_eq!(
            cfg.effective_console_jwt_secret(),
            "console-key-0123456789abcdef0123456789"
        );
        assert_eq!(
            cfg.effective_agent_auth_token(),
            "agent-key-0123456789abcdef0123456789ab"
        );
        assert_eq!(
            cfg.effective_credential_encryption_key().as_deref(),
            Some("credential-key-0123456789abcdef0123456789")
        );
        // The explicit key wins; the file remains available as a lower-
        // precedence source for callers that inspect it.
        assert_eq!(
            cfg.effective_credential_encryption_key_file().as_deref(),
            Some(Path::new("/etc/chv/encryption.key"))
        );
        assert!(cfg.validate_secrets().is_ok());
    }

    #[test]
    fn credential_encryption_file_is_explicit_config_only() {
        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.secrets.credential_encryption_file = Some(PathBuf::from("/etc/chv/encryption.key"));
        assert_eq!(cfg.effective_credential_encryption_key(), None);
        assert_eq!(
            cfg.effective_credential_encryption_key_file(),
            Some(PathBuf::from("/etc/chv/encryption.key"))
        );
        // A blank path is treated as unset rather than a file named "".
        cfg.secrets.credential_encryption_file = Some(PathBuf::new());
        assert_eq!(cfg.effective_credential_encryption_key_file(), None);
        assert!(cfg.validate_secrets().is_ok());
    }

    #[test]
    fn duplicate_or_weak_explicit_secrets_fail_closed() {
        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.secrets.user_jwt = Some("same-key-0123456789abcdef0123456789abcd".into());
        cfg.secrets.console_jwt = Some("same-key-0123456789abcdef0123456789abcd".into());
        let err = cfg.validate_secrets().unwrap_err().to_string();
        assert!(err.contains("distinct"), "{err}");

        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.secrets.user_jwt = Some("short".into());
        let err = cfg.validate_secrets().unwrap_err().to_string();
        assert!(err.contains("at least 32"), "{err}");

        // The shipped development placeholder is never acceptable as an
        // explicit production secret.
        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.secrets.console_jwt = Some(DEV_SECRET.into());
        let err = cfg.validate_secrets().unwrap_err().to_string();
        assert!(err.contains("development placeholder"), "{err}");

        // The agent token is sent as gRPC metadata: non-printable/non-ASCII
        // values would be silently dropped at send time.
        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.secrets.agent_auth_token = Some("agent-token-0123456789abcdef0123456789é".into());
        let err = cfg.validate_secrets().unwrap_err().to_string();
        assert!(err.contains("printable ASCII"), "{err}");
    }

    #[test]
    fn secrets_config_is_debug_redacted() {
        let cfg = SecretsConfig {
            user_jwt: Some("user-secret-value-never-in-logs".into()),
            console_jwt: Some("console-secret-value-never-in-logs".into()),
            agent_auth_token: Some("agent-secret-value-never-in-logs".into()),
            credential_encryption: Some("credential-secret-value-never-in-logs".into()),
            credential_encryption_file: Some(PathBuf::from("/etc/chv/encryption.key")),
            console_ticket_signing_key_path: Some(PathBuf::from(
                "/etc/chv/certs/console-ticket-signing.key",
            )),
            console_ticket_verify_key_path: Some(PathBuf::from(
                "/etc/chv/certs/console-ticket-verify.pub",
            )),
        };
        let rendered = format!("{cfg:?}");
        for secret in [
            "user-secret-value-never-in-logs",
            "console-secret-value-never-in-logs",
            "agent-secret-value-never-in-logs",
            "credential-secret-value-never-in-logs",
        ] {
            assert!(!rendered.contains(secret), "secret leaked: {rendered}");
        }
        assert!(rendered.contains("<redacted>"));
        assert!(rendered.contains("user_jwt"));
        assert!(rendered.contains("credential_encryption"));
        assert!(rendered.contains("credential_encryption_file"));
        assert!(rendered.contains("console_ticket_signing_key_path"));
        assert!(rendered.contains("console_ticket_verify_key_path"));

        let rendered = format!("{:?}", SecretsConfig::default());
        assert!(rendered.contains("<unset>"));
        assert!(!rendered.contains("<redacted>"));
    }

    #[test]
    fn agent_ignores_control_plane_only_secrets() {
        // The agent never consumes `user_jwt` or `credential_encryption`;
        // values that are invalid for the control plane must not block
        // agent startup.
        let mut agent = agent_with_master(TEST_MASTER);
        agent.secrets.user_jwt = Some("short".into());
        agent.secrets.credential_encryption = Some("short".into());
        assert!(agent.validate_secrets().is_ok());

        let mut control_plane = control_plane_with_master(TEST_MASTER);
        control_plane.secrets.user_jwt = Some("short".into());
        assert!(control_plane.validate_secrets().is_err());

        let mut control_plane = control_plane_with_master(TEST_MASTER);
        control_plane.secrets.credential_encryption = Some("short".into());
        assert!(control_plane.validate_secrets().is_err());
    }

    #[test]
    fn production_refuses_the_insecure_agent_bypass() {
        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.security.production = true;
        cfg.security.allow_insecure_agent_auth = true;
        let err = cfg.validate_secrets().unwrap_err().to_string();
        assert!(err.contains("forbidden"), "{err}");

        let mut cfg = control_plane_with_master(TEST_MASTER);
        cfg.security.production = false;
        cfg.security.allow_insecure_agent_auth = true;
        assert!(
            cfg.validate_secrets().is_ok(),
            "explicit local-dev opt-out may disable agent auth"
        );

        // The agent side enforces the same polarity.
        let mut agent = agent_with_master(TEST_MASTER);
        agent.security.production = true;
        agent.security.allow_insecure_agent_auth = true;
        assert!(agent.validate_secrets().is_err());
        agent.security.production = false;
        assert!(agent.validate_secrets().is_ok());
    }

    #[test]
    fn agent_console_and_daemon_keys_must_differ() {
        let mut cfg = agent_with_master(TEST_MASTER);
        cfg.secrets.console_jwt = Some("shared-key-0123456789abcdef0123456789ab".into());
        cfg.secrets.agent_auth_token = Some("shared-key-0123456789abcdef0123456789ab".into());
        let err = cfg.validate_secrets().unwrap_err().to_string();
        assert!(err.contains("distinct"), "{err}");
    }

    #[test]
    fn console_ticket_key_paths_are_exposed_per_role_and_blank_is_unset() {
        let mut control_plane = control_plane_with_master(TEST_MASTER);
        assert_eq!(control_plane.console_ticket_signing_key_path(), None);
        control_plane.secrets.console_ticket_signing_key_path =
            Some(PathBuf::from("/etc/chv/certs/console-ticket-signing.key"));
        assert_eq!(
            control_plane.console_ticket_signing_key_path(),
            Some(PathBuf::from("/etc/chv/certs/console-ticket-signing.key"))
        );
        control_plane.secrets.console_ticket_signing_key_path = Some(PathBuf::new());
        assert_eq!(control_plane.console_ticket_signing_key_path(), None);

        let mut agent = agent_with_master(TEST_MASTER);
        assert_eq!(agent.console_ticket_verify_key_path(), None);
        agent.secrets.console_ticket_verify_key_path =
            Some(PathBuf::from("/etc/chv/certs/console-ticket-verify.pub"));
        assert_eq!(
            agent.console_ticket_verify_key_path(),
            Some(PathBuf::from("/etc/chv/certs/console-ticket-verify.pub"))
        );
        agent.secrets.console_ticket_verify_key_path = Some(PathBuf::new());
        assert_eq!(agent.console_ticket_verify_key_path(), None);
    }

    #[test]
    fn console_rpc_availability_fails_closed_without_hardened_key_or_single_host_enable() {
        // Legacy single-host default: loopback HS256 compatibility remains.
        let agent = agent_with_master(TEST_MASTER);
        assert!(agent.console_enabled);
        assert!(agent.console_ticket_verify_key_path().is_none());
        assert!(agent.console_rpc_available());

        // Disabled joined node without per-node console trust: no RPC, no
        // capability, and no fallback to the placeholder legacy secret.
        let mut disabled = agent_with_master(TEST_MASTER);
        disabled.console_enabled = false;
        disabled.jwt_secret = String::new();
        assert!(!disabled.console_rpc_available());

        // Multi-host is never allowed to use the shared compatibility secret.
        let mut multi_host_legacy = agent_with_master(TEST_MASTER);
        multi_host_legacy.deployment.topology = DeploymentTopology::MultiHost;
        assert!(multi_host_legacy.console_enabled);
        assert!(!multi_host_legacy.console_rpc_available());

        // Hardened per-node console trust enables the managed RPC path even
        // when the legacy loopback listener stays disabled.
        let mut hardened = agent_with_master(TEST_MASTER);
        hardened.console_enabled = false;
        hardened.jwt_secret = String::new();
        hardened.secrets.console_ticket_verify_key_path =
            Some(PathBuf::from("/etc/chv/certs/console-ticket-verify.pub"));
        assert!(hardened.console_rpc_available());

        let mut hardened_multi_host = hardened.clone();
        hardened_multi_host.deployment.topology = DeploymentTopology::MultiHost;
        assert!(hardened_multi_host.console_rpc_available());
        hardened.secrets.console_ticket_verify_key_path = Some(PathBuf::new());
        assert!(!hardened.console_rpc_available());
    }

    #[test]
    fn console_legacy_direct_opt_in_is_top_level_only() {
        let top_level: ControlPlaneConfig =
            toml::from_str(&minimal_cp_toml("console_legacy_direct_enabled = true"))
                .expect("top-level console_legacy_direct_enabled must parse");
        assert!(
            top_level.console_legacy_direct_enabled,
            "top-level key must enable legacy direct mode"
        );

        let nested: ControlPlaneConfig = toml::from_str(&minimal_cp_toml(
            "[secrets]\nconsole_legacy_direct_enabled = true\n",
        ))
        .expect("nested placement is ignored rather than failing unrelated config");
        assert!(
            !nested.console_legacy_direct_enabled,
            "console_legacy_direct_enabled is a top-level key and must not be enabled from [secrets]"
        );

        let example = load_controlplane_config(Some(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/examples/controlplane.toml"
        ))))
        .expect("docs/examples/controlplane.toml must parse");
        assert!(!example.console_legacy_direct_enabled);
    }

    #[test]
    fn secrets_and_security_sections_parse_from_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("controlplane.toml");
        std::fs::write(
            &config_path,
            r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "legacy-master-0123456789abcdef0123456789abcdef"

[secrets]
user_jwt = "user-key-0123456789abcdef0123456789aaaa"
console_jwt = "console-key-0123456789abcdef0123456789"
agent_auth_token = "agent-key-0123456789abcdef0123456789ab"

[security]
production = false
allow_insecure_agent_auth = true
agent_auth_allowed_peer_uids = [1000, 1001]
"#,
        )
        .expect("write config");
        let cfg = load_controlplane_config(Some(&config_path)).expect("load config");
        assert_eq!(
            cfg.effective_user_jwt_secret(),
            "user-key-0123456789abcdef0123456789aaaa"
        );
        assert!(!cfg.security.production);
        assert!(cfg.security.allow_insecure_agent_auth);
        assert_eq!(cfg.security.agent_auth_allowed_peer_uids, vec![1000, 1001]);
    }

    // -----------------------------------------------------------------------
    // cluster-1.0 E00: feature gates and topology declaration
    // -----------------------------------------------------------------------

    fn minimal_cp_toml(extra: &str) -> String {
        format!(
            r#"
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
{extra}
"#
        )
    }

    fn minimal_agent_toml(extra: &str) -> String {
        format!(
            r#"
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "/var/lib/chv/agent"
log_level = "info"
control_plane_addr = "https://10.0.0.1:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "/var/lib/chv/cache/agent-cache.json"
node_id = "node-a"
authority_mode = "core-native"
jwt_secret = "agent-legacy-master-0123456789abcdef0123456789"
{extra}
"#
        )
    }

    #[test]
    fn agent_firmware_path_defaults_to_the_controlplane_firmware_path() {
        let default = AgentConfig::default();
        assert_eq!(
            default.firmware_path,
            PathBuf::from("/var/lib/chv/hypervisor-fw")
        );
        assert_eq!(
            default.firmware_path,
            PathBuf::from(ControlPlaneConfig::default().firmware_path)
        );

        let loaded = load_agent_config_from_str(&minimal_agent_toml(""))
            .expect("agent config without firmware_path must load");
        assert_eq!(loaded.firmware_path, default.firmware_path);

        let configured = load_agent_config_from_str(&minimal_agent_toml(
            "firmware_path = \"/tmp/custom-firmware.fd\"\n",
        ))
        .expect("agent config with firmware_path must load");
        assert_eq!(
            configured.firmware_path,
            PathBuf::from("/tmp/custom-firmware.fd")
        );
    }

    #[test]
    fn cluster_feature_gates_default_off() {
        let cp = ControlPlaneConfig::default();
        assert!(!cp.cluster.enabled);
        assert!(!cp.migration.live.enabled);
        assert!(!cp.storage.nfs.enabled);
        assert!(!cp.network.vlan.enabled);
        assert!(!cp.ha.enabled);
        assert!(!cp.backup.enabled);
        assert_eq!(cp.deployment.topology, DeploymentTopology::SingleHost);

        let agent = AgentConfig::default();
        assert!(!agent.cluster.enabled);
        assert!(!agent.migration.live.enabled);
        assert!(!agent.storage.nfs.enabled);
        assert!(!agent.network.vlan.enabled);
        assert!(!agent.ha.enabled);
        assert!(!agent.backup.enabled);
        assert_eq!(agent.deployment.topology, DeploymentTopology::SingleHost);
        assert!(agent.agent.grpc.is_none());

        let stord = StordConfig::default();
        assert!(!stord.storage.nfs.enabled);
        let nwd = NwdConfig::default();
        assert!(!nwd.network.vlan.enabled);
    }

    /// E09 §5.7: `[migration] advertise_address` is an IPv4 literal or
    /// nothing at all. An absent key is valid and means "not reported".
    #[test]
    fn migration_advertise_address_is_absent_or_an_ipv4_literal() {
        let default = MigrationFeatures::default();
        assert_eq!(default.parsed_advertise_address().unwrap(), None);
        assert!(AgentConfig::default().validate_migration().is_ok());

        let mut features = MigrationFeatures {
            live: FeatureGate::default(),
            advertise_address: Some("192.168.122.11".to_string()),
        };
        assert_eq!(
            features.parsed_advertise_address().unwrap(),
            Some(std::net::Ipv4Addr::new(192, 168, 122, 11))
        );

        // Empty and whitespace-only are the same as unset.
        features.advertise_address = Some("  ".to_string());
        assert_eq!(features.parsed_advertise_address().unwrap(), None);

        // A hostname or an IPv6 literal is refused, never guessed.
        for bad in ["node-a", "node-a.example", "fd00::1", "2001:db8::1"] {
            features.advertise_address = Some(bad.to_string());
            let err = features
                .parsed_advertise_address()
                .expect_err("must refuse a non-IPv4 literal");
            assert!(
                err.to_string().contains("migration.advertise_address"),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn load_agent_config_validates_migration_advertise_address() {
        let err = load_agent_config_from_str(&minimal_agent_toml(
            "[migration]\nadvertise_address = \"node-a\"\n",
        ))
        .expect_err("a hostname must not load");
        assert!(
            err.to_string().contains("migration.advertise_address"),
            "{err}"
        );

        let cfg = load_agent_config_from_str(&minimal_agent_toml(
            "[migration]\nadvertise_address = \"10.44.0.2\"\n",
        ))
        .expect("a literal loads");
        assert_eq!(
            cfg.migration.parsed_advertise_address().unwrap(),
            Some(std::net::Ipv4Addr::new(10, 44, 0, 2))
        );
    }

    #[test]
    fn load_agent_config_boot_liveness_defaults_to_60_seconds() {
        let cfg = load_agent_config_from_str(&minimal_agent_toml(""))
            .expect("an absent boot_liveness_timeout_secs must default");
        assert_eq!(cfg.boot_liveness_timeout_secs, 60);
    }

    #[test]
    fn load_agent_config_parses_boot_liveness_timeout() {
        let cfg =
            load_agent_config_from_str(&minimal_agent_toml("boot_liveness_timeout_secs = 120\n"))
                .expect("an explicit boot_liveness_timeout_secs must parse");
        assert_eq!(cfg.boot_liveness_timeout_secs, 120);
    }

    #[test]
    fn load_agent_config_rejects_zero_boot_liveness_timeout() {
        let err =
            load_agent_config_from_str(&minimal_agent_toml("boot_liveness_timeout_secs = 0\n"))
                .expect_err("a zero boot-liveness window must not load");
        let config_err = err
            .downcast_ref::<ConfigError>()
            .expect("the rejection must be a typed ConfigError");
        assert!(
            matches!(config_err, ConfigError::Invalid(_)),
            "expected ConfigError::Invalid, got {config_err:?}"
        );
        let message = config_err.to_string();
        assert!(message.contains("boot_liveness_timeout_secs"), "{message}");
        assert!(message.contains("1..=120"), "{message}");
    }

    #[test]
    fn load_agent_config_rejects_boot_liveness_timeout_above_max() {
        let err =
            load_agent_config_from_str(&minimal_agent_toml("boot_liveness_timeout_secs = 121\n"))
                .expect_err("a boot-liveness window above the maximum must not load");
        let config_err = err
            .downcast_ref::<ConfigError>()
            .expect("the rejection must be a typed ConfigError");
        assert!(
            matches!(config_err, ConfigError::Invalid(_)),
            "expected ConfigError::Invalid, got {config_err:?}"
        );
        let message = config_err.to_string();
        assert!(message.contains("boot_liveness_timeout_secs"), "{message}");
        assert!(message.contains("1..=120"), "{message}");
    }

    #[test]
    fn network_uplinks_parse_and_validate() {
        let cfg: NwdConfig = toml::from_str(
            r#"
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"
[network]
default_uplink = "bond0"
[network.vlan]
enabled = true
[[network.uplinks]]
name = "bond0"
roles = ["tenant", "storage"]
mtu = 9000
[[network.uplinks]]
name = "eno2"
roles = ["migration"]
"#,
        )
        .expect("parse nwd config with uplinks");
        assert!(cfg.network.vlan.enabled);
        assert_eq!(cfg.network.default_uplink.as_deref(), Some("bond0"));
        assert_eq!(cfg.network.uplinks.len(), 2);
        assert_eq!(cfg.network.uplinks[0].name, "bond0");
        assert_eq!(cfg.network.uplinks[0].mtu, Some(9000));
        assert_eq!(cfg.network.uplinks[0].roles, vec!["tenant", "storage"]);
        assert_eq!(cfg.network.uplinks[1].mtu, None);

        // The default (fail-closed) section is valid and empty.
        NetworkFeatures::default().validate().unwrap();
    }

    #[test]
    fn network_uplink_config_validation_fails_closed() {
        let uplink = |name: &str, mtu: Option<u32>| NetworkUplinkConfig {
            name: name.to_string(),
            roles: Vec::new(),
            mtu,
        };
        let features = |uplinks: Vec<NetworkUplinkConfig>, default: Option<&str>| NetworkFeatures {
            vlan: FeatureGate { enabled: true },
            uplinks,
            default_uplink: default.map(str::to_string),
            reserved_interfaces: Vec::new(),
        };

        assert!(features(vec![uplink("eno1", Some(1500))], Some("eno1"))
            .validate()
            .is_ok());

        // Duplicate names (after trimming) are ambiguous.
        let err = features(vec![uplink("eno1", None), uplink(" eno1 ", None)], None)
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("more than once"), "{err}");

        // An empty name is not a host interface.
        let err = features(vec![uplink("  ", None)], None)
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("must not be empty"), "{err}");

        // MTU outside the supported range.
        for mtu in [1279, 9001] {
            let err = features(vec![uplink("eno1", Some(mtu))], None)
                .validate()
                .unwrap_err();
            assert!(err.to_string().contains("mtu"), "{err}");
        }

        // The default uplink must be declared; an empty value is not "unset".
        let err = features(vec![uplink("eno1", None)], Some("eno2"))
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("not declared"), "{err}");
        let err = features(vec![uplink("eno1", None)], Some("  "))
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("must not be empty"), "{err}");

        // A management/migration interface must never be declared as a guest
        // uplink (ADR-032 §5.2).
        let reserved = NetworkFeatures {
            vlan: FeatureGate { enabled: true },
            uplinks: vec![uplink("eno1", None)],
            default_uplink: None,
            reserved_interfaces: vec!["eno1".to_string()],
        };
        let err = reserved.validate().unwrap_err();
        assert!(err.to_string().contains("reserved"), "{err}");

        // Unknown roles are a definition-time error, not an accepted no-op.
        let mut bad_role = uplink("eno1", None);
        bad_role.roles = vec!["management".to_string(), "wan".to_string()];
        let err = features(vec![bad_role], None).validate().unwrap_err();
        assert!(err.to_string().contains("unknown role"), "{err}");

        // Linux interface names are 15 bytes at most, and a subinterface adds
        // `.<vlan>` on top of the uplink name.
        let err = features(vec![uplink("a-very-long-uplink-name", None)], None)
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("15-byte"), "{err}");
        let err = NetworkFeatures {
            vlan: FeatureGate { enabled: true },
            uplinks: vec![],
            default_uplink: None,
            reserved_interfaces: vec!["bad/name".to_string()],
        }
        .validate()
        .unwrap_err();
        assert!(err.to_string().contains("whitespace or '/'"), "{err}");
    }

    #[test]
    fn cluster_feature_gates_parse_when_enabled() {
        let cfg: ControlPlaneConfig = toml::from_str(&minimal_cp_toml(
            r#"
[cluster]
enabled = true
[storage.nfs]
enabled = true
[network.vlan]
enabled = true
[ha]
enabled = true
[backup]
enabled = true
[migration.live]
enabled = true
[deployment]
topology = "multi-host"
"#,
        ))
        .expect("parse control-plane config");

        assert!(cfg.cluster.enabled);
        assert!(cfg.storage.nfs.enabled);
        assert!(cfg.network.vlan.enabled);
        assert!(cfg.ha.enabled);
        assert!(cfg.backup.enabled);
        assert!(cfg.migration.live.enabled);
        assert_eq!(cfg.deployment.topology, DeploymentTopology::MultiHost);
    }

    #[test]
    fn agent_cluster_feature_gates_parse_when_enabled() {
        let cfg: AgentConfig = toml::from_str(&minimal_agent_toml(
            r#"
[cluster]
enabled = true
[migration.live]
enabled = true
[storage.nfs]
enabled = true
[network.vlan]
enabled = true
[ha]
enabled = true
[backup]
enabled = true
[deployment]
topology = "multi-host"
[agent.grpc]
bind = "0.0.0.0:9443"
advertise_addr = "10.0.0.11"
allow_wildcard_bind = true
client_ca_path = "/etc/chv/tls/control-plane-client-ca.crt"
"#,
        ))
        .expect("parse agent config");

        assert!(cfg.cluster.enabled);
        assert!(cfg.migration.live.enabled);
        assert!(cfg.storage.nfs.enabled);
        assert!(cfg.network.vlan.enabled);
        assert!(cfg.ha.enabled);
        assert!(cfg.backup.enabled);
        assert_eq!(cfg.deployment.topology, DeploymentTopology::MultiHost);
        let grpc = cfg.agent.grpc.expect("grpc block");
        assert_eq!(grpc.port, 9443);
        assert_eq!(
            grpc.allowed_client_identity,
            default_allowed_client_identity()
        );
    }

    fn legacy_agent_toml(extra: &str) -> String {
        minimal_agent_toml(extra).replace(
            "authority_mode = \"core-native\"",
            "authority_mode = \"legacy\"",
        )
    }

    #[test]
    fn legacy_single_host_config_still_loads() {
        let cfg = load_agent_config_from_str(&legacy_agent_toml(""))
            .expect("single-host legacy compatibility config must load");
        assert_eq!(cfg.authority_mode, AgentAuthorityMode::Legacy);
        assert_eq!(cfg.deployment.topology, DeploymentTopology::SingleHost);
    }

    #[test]
    fn legacy_authority_refuses_cluster_1_0_feature_gates_and_multi_host() {
        let cases = [
            ("cluster.enabled", "[cluster]\nenabled = true\n"),
            (
                "migration.live.enabled",
                "[migration.live]\nenabled = true\n",
            ),
            (
                "storage.nfs.enabled",
                "[storage.nfs]\nenabled = true\nmount_path = \"/mnt/nfs\"\n",
            ),
            ("network.vlan.enabled", "[network.vlan]\nenabled = true\n"),
            ("ha.enabled", "[ha]\nenabled = true\n"),
            ("backup.enabled", "[backup]\nenabled = true\n"),
            (
                "deployment.topology = multi-host",
                "[deployment]\ntopology = \"multi-host\"\n",
            ),
        ];
        for (feature, extra) in cases {
            let err = load_agent_config_from_str(&legacy_agent_toml(extra))
                .expect_err("legacy must fail closed on cluster-1.0 features");
            let msg = err.to_string();
            assert!(
                msg.contains("authority_mode = legacy is a frozen single-host compatibility path"),
                "unexpected error for {feature}: {msg}"
            );
            assert!(
                msg.contains(feature),
                "error for {feature} must name the fenced feature: {msg}"
            );
            assert!(
                msg.contains("core-managed"),
                "error for {feature} must name the remediation: {msg}"
            );
        }
    }

    #[test]
    fn legacy_authority_fence_reports_every_enabled_gate() {
        let mut cfg = AgentConfig {
            authority_mode: AgentAuthorityMode::Legacy,
            ..AgentConfig::default()
        };
        cfg.cluster.enabled = true;
        cfg.migration.live.enabled = true;
        cfg.storage.nfs.enabled = true;
        cfg.network.vlan.enabled = true;
        cfg.ha.enabled = true;
        cfg.backup.enabled = true;
        cfg.deployment.topology = DeploymentTopology::MultiHost;
        let msg = cfg
            .validate_authority_mode_features()
            .expect_err("legacy with every cluster-1.0 gate must be refused")
            .to_string();
        for feature in [
            "cluster.enabled",
            "migration.live.enabled",
            "storage.nfs.enabled",
            "network.vlan.enabled",
            "ha.enabled",
            "backup.enabled",
            "deployment.topology = multi-host",
        ] {
            assert!(msg.contains(feature), "missing {feature} in {msg}");
        }
    }

    #[test]
    fn core_managed_and_core_native_accept_cluster_feature_gates() {
        let gates = r#"
[cluster]
enabled = true
[migration.live]
enabled = true
[storage.nfs]
enabled = true
mount_path = "/mnt/nfs"
[network.vlan]
enabled = true
[ha]
enabled = true
[backup]
enabled = true
"#;
        let managed = load_agent_config_from_str(&minimal_agent_toml(gates).replace(
            "authority_mode = \"core-native\"",
            "authority_mode = \"core-managed\"",
        ))
        .expect("core-managed may enable cluster-1.0 features");
        assert_eq!(managed.authority_mode, AgentAuthorityMode::CoreManaged);
        assert!(managed.cluster.enabled);

        let native = load_agent_config_from_str(&minimal_agent_toml(gates))
            .expect("core-native may enable cluster-1.0 features");
        assert_eq!(native.authority_mode, AgentAuthorityMode::CoreNative);
        assert!(native.backup.enabled);
    }

    #[test]
    fn agent_grpc_requires_client_ca_path_in_toml() {
        let err = toml::from_str::<AgentConfig>(&minimal_agent_toml(
            r#"
[deployment]
topology = "multi-host"
[agent.grpc]
bind = "10.0.0.11:9443"
advertise_addr = "10.0.0.11"
"#,
        ))
        .expect_err("a missing client_ca_path must be a parse error");
        assert!(
            err.to_string().contains("client_ca_path"),
            "unexpected error: {err}"
        );
    }

    fn nfs_config(
        enabled: bool,
        mount_path: Option<&str>,
        probe_timeout_ms: u64,
    ) -> NfsStorageConfig {
        NfsStorageConfig {
            enabled,
            mount_path: mount_path.map(PathBuf::from),
            probe_timeout_ms,
            allow_v3_fallback: false,
            require_sparse: true,
        }
    }

    #[test]
    fn nfs_storage_defaults_are_off_and_valid() {
        let cfg = NfsStorageConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.mount_path, None);
        assert_eq!(cfg.probe_timeout_ms, 2_000);
        assert!(!cfg.allow_v3_fallback);
        assert!(cfg.require_sparse);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn nfs_enabled_requires_a_usable_mount_path() {
        let missing = nfs_config(true, None, 2_000);
        assert!(
            matches!(missing.validate(), Err(ConfigError::Invalid(msg)) if msg.contains("mount_path")),
            "enabled NFS without mount_path must be refused"
        );

        let relative = nfs_config(true, Some("mnt/chv-shared"), 2_000);
        assert!(
            matches!(relative.validate(), Err(ConfigError::Invalid(msg)) if msg.contains("absolute")),
            "a relative mount_path must be refused"
        );

        let root = nfs_config(true, Some("/"), 2_000);
        assert!(
            matches!(root.validate(), Err(ConfigError::Invalid(msg)) if msg.contains("must not be /")),
            "/ is the root filesystem, not an NFS mountpoint"
        );

        assert!(nfs_config(true, Some("/mnt/chv-shared"), 2_000)
            .validate()
            .is_ok());
    }

    #[test]
    fn nfs_probe_timeout_is_bounded() {
        for timeout in [99, 30_001] {
            assert!(
                nfs_config(true, Some("/mnt/chv-shared"), timeout)
                    .validate()
                    .is_err(),
                "timeout {timeout} must be outside the accepted 100..=30000 range"
            );
        }
        for timeout in [100, 30_000] {
            assert!(
                nfs_config(true, Some("/mnt/chv-shared"), timeout)
                    .validate()
                    .is_ok(),
                "timeout {timeout} is within bounds"
            );
        }
    }

    #[test]
    fn disabled_nfs_ignores_other_keys() {
        // The section is inert until enabled: a relative path or an
        // out-of-range timeout left behind in a lab file must not block
        // startup of the other storage classes.
        let cfg = nfs_config(false, Some("relative/path"), 0);
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn load_agent_config_validates_nfs_section() {
        let err =
            load_agent_config_from_str(&minimal_agent_toml("[storage.nfs]\nenabled = true\n"))
                .expect_err("enabled NFS without mount_path must be refused");
        assert!(err.to_string().contains("mount_path"), "{err}");
    }

    #[test]
    fn load_stord_config_validates_nfs_section() {
        let err = load_stord_config_from_str(
            r#"
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "/run/chv/stord"
log_level = "info"
metrics_bind = "127.0.0.1:9090"
[storage.nfs]
enabled = true
mount_path = "/mnt/chv-shared"
probe_timeout_ms = 50
"#,
        )
        .expect_err("an out-of-range probe timeout must be refused");
        assert!(err.to_string().contains("probe_timeout_ms"), "{err}");
    }

    #[test]
    fn load_controlplane_config_validates_nfs_section() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("controlplane.toml");
        std::fs::write(
            &path,
            minimal_cp_toml(
                r#"
jwt_secret = "legacy-master-0123456789abcdef0123456789abcdef"
[security]
production = false
allow_insecure_agent_auth = true
[storage.nfs]
enabled = true
mount_path = "/"
"#,
            ),
        )
        .expect("write config");
        let err = load_controlplane_config(Some(&path))
            .expect_err("storage.nfs.mount_path = / must be refused");
        assert!(err.to_string().contains("must not be /"), "{err}");
    }

    #[test]
    fn unknown_topology_is_a_parse_error() {
        let err = toml::from_str::<ControlPlaneConfig>(&minimal_cp_toml(
            "[deployment]\ntopology = \"galaxy\"\n",
        ))
        .expect_err("unknown topology must be refused");
        assert!(err.to_string().contains("unknown variant"), "{err}");
    }

    #[test]
    fn feature_gate_refuses_when_disabled() {
        let gate = FeatureGate::default();
        match gate.require("cluster") {
            Err(ConfigError::FeatureDisabled { feature }) => assert_eq!(feature, "cluster"),
            other => panic!("expected FeatureDisabled, got {other:?}"),
        }
        assert!(FeatureGate { enabled: true }.require("cluster").is_ok());
    }

    #[test]
    fn multi_host_control_plane_requires_non_loopback_bind() {
        let deployment = DeploymentConfig {
            topology: DeploymentTopology::MultiHost,
        };
        assert!(matches!(
            deployment.validate_control_plane("127.0.0.1:8443".parse().unwrap()),
            Err(ConfigError::TopologyMismatch(_))
        ));
        assert!(matches!(
            deployment.validate_control_plane("[::1]:8443".parse().unwrap()),
            Err(ConfigError::TopologyMismatch(_))
        ));
        assert!(deployment
            .validate_control_plane("10.0.0.1:8443".parse().unwrap())
            .is_ok());
    }

    #[test]
    fn single_host_refuses_agent_grpc_and_multi_host_requires_it() {
        let single = DeploymentConfig::default();
        let grpc = AgentGrpcConfig {
            bind: "10.0.0.11:9443".parse().unwrap(),
            advertise_addr: "10.0.0.11".parse().unwrap(),
            port: DEFAULT_AGENT_GRPC_PORT,
            allow_wildcard_bind: false,
            client_ca_path: "/etc/chv/tls/control-plane-client-ca.crt".into(),
            cert_path: None,
            key_path: None,
            allowed_client_identity: default_allowed_client_identity(),
        };
        assert!(matches!(
            single.validate_agent(Some(&grpc)),
            Err(ConfigError::TopologyMismatch(_))
        ));

        let multi = DeploymentConfig {
            topology: DeploymentTopology::MultiHost,
        };
        assert!(matches!(
            multi.validate_agent(None),
            Err(ConfigError::TopologyMismatch(_))
        ));
        assert!(multi.validate_agent(Some(&grpc)).is_ok());
    }

    #[test]
    fn agent_grpc_rejects_wildcard_and_bad_advertise_addresses() {
        let multi = DeploymentConfig {
            topology: DeploymentTopology::MultiHost,
        };
        let wildcard_without_opt_in = AgentGrpcConfig {
            bind: "0.0.0.0:9443".parse().unwrap(),
            advertise_addr: "10.0.0.11".parse().unwrap(),
            port: 9443,
            allow_wildcard_bind: false,
            client_ca_path: "/etc/chv/tls/control-plane-client-ca.crt".into(),
            cert_path: None,
            key_path: None,
            allowed_client_identity: default_allowed_client_identity(),
        };
        assert!(matches!(
            multi.validate_agent(Some(&wildcard_without_opt_in)),
            Err(ConfigError::TopologyMismatch(_))
        ));

        for bad in [
            "127.0.0.1",
            "0.0.0.0",
            "169.254.1.1",
            "224.0.0.1",
            "::1",
            "fe80::1",
            "ff02::1",
        ] {
            let grpc = AgentGrpcConfig {
                bind: "10.0.0.11:9443".parse().unwrap(),
                advertise_addr: bad.parse().unwrap(),
                port: 9443,
                allow_wildcard_bind: false,
                client_ca_path: "/etc/chv/tls/control-plane-client-ca.crt".into(),
                cert_path: None,
                key_path: None,
                allowed_client_identity: default_allowed_client_identity(),
            };
            assert!(
                matches!(
                    multi.validate_agent(Some(&grpc)),
                    Err(ConfigError::TopologyMismatch(_))
                ),
                "advertise_addr {bad} must be refused"
            );
        }
    }

    #[test]
    fn agent_grpc_requires_a_control_plane_client_ca_and_identity() {
        let multi = DeploymentConfig {
            topology: DeploymentTopology::MultiHost,
        };
        let valid = AgentGrpcConfig {
            bind: "10.0.0.11:9443".parse().unwrap(),
            advertise_addr: "10.0.0.11".parse().unwrap(),
            port: 9443,
            allow_wildcard_bind: false,
            client_ca_path: "/etc/chv/tls/control-plane-client-ca.crt".into(),
            cert_path: None,
            key_path: None,
            allowed_client_identity: default_allowed_client_identity(),
        };
        assert!(multi.validate_agent(Some(&valid)).is_ok());

        let mut missing_ca = valid.clone();
        missing_ca.client_ca_path = PathBuf::new();
        assert!(matches!(
            multi.validate_agent(Some(&missing_ca)),
            Err(ConfigError::TopologyMismatch(_))
        ));

        let mut blank_ca = valid.clone();
        blank_ca.client_ca_path = "   ".into();
        assert!(matches!(
            multi.validate_agent(Some(&blank_ca)),
            Err(ConfigError::TopologyMismatch(_))
        ));

        let mut blank_identity = valid;
        blank_identity.allowed_client_identity = "  ".into();
        assert!(matches!(
            multi.validate_agent(Some(&blank_identity)),
            Err(ConfigError::TopologyMismatch(_))
        ));
    }

    #[test]
    fn control_plane_loader_refuses_topology_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("controlplane.toml");
        std::fs::write(
            &path,
            minimal_cp_toml(
                r#"
jwt_secret = "legacy-master-0123456789abcdef0123456789abcdef"
[security]
production = false
allow_insecure_agent_auth = true
[deployment]
topology = "multi-host"
"#,
            ),
        )
        .expect("write config");

        let err = load_controlplane_config(Some(&path)).expect_err("must refuse");
        assert!(
            matches!(err, ConfigError::TopologyMismatch(_)),
            "expected TopologyMismatch, got {err:?}"
        );
    }

    #[test]
    fn agent_loader_refuses_multi_host_without_grpc_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.toml");
        std::fs::write(
            &path,
            minimal_agent_toml("[deployment]\ntopology = \"multi-host\"\n"),
        )
        .expect("write config");

        let err = load_agent_config(Some(&path)).expect_err("must refuse");
        assert!(
            matches!(err, ConfigError::TopologyMismatch(_)),
            "expected TopologyMismatch, got {err:?}"
        );
    }

    fn multi_host_agent() -> AgentConfig {
        let mut cfg = agent_with_master(TEST_MASTER);
        cfg.deployment.topology = DeploymentTopology::MultiHost;
        cfg.agent.grpc = Some(AgentGrpcConfig {
            bind: "10.0.0.11:9443".parse().unwrap(),
            advertise_addr: "10.0.0.11".parse().unwrap(),
            port: DEFAULT_AGENT_GRPC_PORT,
            allow_wildcard_bind: false,
            client_ca_path: "/etc/chv/tls/control-plane-client-ca.crt".into(),
            cert_path: None,
            key_path: None,
            allowed_client_identity: default_allowed_client_identity(),
        });
        cfg
    }

    #[test]
    fn multi_host_agent_requires_a_dedicated_control_plane_server_ca() {
        let mut cfg = multi_host_agent();
        let err = cfg.validate_deployment().unwrap_err().to_string();
        assert!(err.contains("control_plane_ca_cert_path"), "{err}");
        assert!(err.contains("ADR-029 §3"), "{err}");

        cfg.control_plane_ca_cert_path = Some("/etc/chv/tls/control-plane-server-ca.crt".into());
        assert!(cfg.validate_deployment().is_ok());
    }

    #[test]
    fn single_host_agent_loads_without_a_control_plane_server_ca() {
        let cfg = load_agent_config_from_str(&minimal_agent_toml(""))
            .expect("single-host agent without the CP server CA must load");
        assert_eq!(cfg.deployment.topology, DeploymentTopology::SingleHost);
        assert!(cfg.control_plane_ca_cert_path.is_none());
    }

    #[test]
    fn multi_host_agent_refuses_the_insecure_agent_auth_bypass() {
        let mut cfg = multi_host_agent();
        cfg.control_plane_ca_cert_path = Some("/etc/chv/tls/control-plane-server-ca.crt".into());
        cfg.security.production = false;
        cfg.security.allow_insecure_agent_auth = true;
        let err = cfg.validate_deployment().unwrap_err().to_string();
        assert!(err.contains("allow_insecure_agent_auth"), "{err}");
        assert!(err.contains("multi-host"), "{err}");
    }

    // -----------------------------------------------------------------------
    // ADR-029 §5: [agent_transport] resolution and validation
    // -----------------------------------------------------------------------

    fn test_dispatch_tls() -> AgentTransportTlsConfig {
        AgentTransportTlsConfig {
            client_cert_path: "/etc/chv/tls/chv-controlplane-client.crt".into(),
            client_key_path: "/etc/chv/tls/chv-controlplane-client.key".into(),
            ca_cert_path: "/etc/chv/tls/node-ca.crt".into(),
        }
    }

    fn cp_with_transport(transport: AgentTransportConfig) -> ControlPlaneConfig {
        ControlPlaneConfig {
            agent_transport: transport,
            ..ControlPlaneConfig::default()
        }
    }

    #[test]
    fn agent_transport_defaults_to_auto_without_tls() {
        let cfg: ControlPlaneConfig =
            toml::from_str(&minimal_cp_toml("")).expect("parse control-plane config");
        assert_eq!(cfg.agent_transport.mode, AgentTransportMode::Auto);
        assert!(cfg.agent_transport.tls.is_none());
        assert!(cfg.agent_transport.socket_pattern.is_none());
        assert!(cfg.validate_agent_transport().is_ok());
    }

    #[test]
    fn flat_socket_pattern_is_honored_as_the_deprecated_alias() {
        let mut cfg: ControlPlaneConfig = toml::from_str(&minimal_cp_toml(
            "agent_socket_pattern = \"/run/chv/agents/{node_id}.sock\"\n",
        ))
        .expect("parse control-plane config");
        assert!(cfg.agent_transport.socket_pattern.is_none());

        // The loader path: alias applied exactly once, then effective.
        assert!(cfg.apply_agent_transport_alias());
        assert_eq!(
            cfg.effective_agent_transport().resolved_socket_pattern(),
            "/run/chv/agents/{node_id}.sock"
        );
        // Second application is a no-op: the section key now wins.
        assert!(!cfg.apply_agent_transport_alias());
    }

    #[test]
    fn only_an_explicit_flat_alias_is_reported_as_deprecated() {
        // The deprecation warning must fire for an operator who wrote the
        // flat key and stay silent for every control plane that never did —
        // `agent_socket_pattern` has a serde default, so after
        // deserialization both look identical. The loader decides from the
        // raw TOML.
        let unset: toml::Value =
            toml::from_str(&minimal_cp_toml("")).expect("parse control-plane config");
        assert!(unset.get("agent_socket_pattern").is_none());

        let written: toml::Value = toml::from_str(&minimal_cp_toml(
            "agent_socket_pattern = \"/run/chv/agents/{node_id}.sock\"\n",
        ))
        .expect("parse control-plane config");
        assert!(written.get("agent_socket_pattern").is_some());

        // And the value still reaches the resolver through the loaded config.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("controlplane.toml");
        std::fs::write(
            &path,
            minimal_cp_toml("agent_socket_pattern = \"/run/chv/legacy/{node_id}.sock\"\n"),
        )
        .expect("write config");
        let cfg = load_controlplane_config(Some(&path)).expect("load config");
        assert_eq!(
            cfg.effective_agent_transport().resolved_socket_pattern(),
            "/run/chv/legacy/{node_id}.sock"
        );
    }

    #[test]
    fn agent_transport_socket_pattern_wins_over_the_flat_alias() {
        let cfg: ControlPlaneConfig = toml::from_str(&minimal_cp_toml(
            r#"
agent_socket_pattern = "/run/chv/legacy/{node_id}.sock"
[agent_transport]
socket_pattern = "/run/chv/current/{node_id}.sock"
"#,
        ))
        .expect("parse control-plane config");
        assert_eq!(
            cfg.effective_agent_transport().resolved_socket_pattern(),
            "/run/chv/current/{node_id}.sock"
        );
    }

    #[test]
    fn effective_agent_transport_derives_require_tcp_from_the_fleet_shape() {
        let mut cfg = ControlPlaneConfig::default();
        assert!(!cfg.effective_agent_transport().require_tcp);
        cfg.deployment.topology = DeploymentTopology::MultiHost;
        assert!(
            cfg.effective_agent_transport().require_tcp,
            "a multi-host control plane must refuse any persisted non-TCP endpoint"
        );
    }

    #[test]
    fn tcp_mode_requires_the_dispatch_tls_section() {
        let cfg = cp_with_transport(AgentTransportConfig {
            mode: AgentTransportMode::Tcp,
            socket_pattern: None,
            tls: None,
            require_tcp: false,
        });
        let err = cfg.validate_agent_transport().unwrap_err().to_string();
        assert!(err.contains("agent_transport.mode = tcp"), "{err}");
        assert!(err.contains("[agent_transport.tls]"), "{err}");
        assert!(err.contains("ADR-029 §3"), "{err}");
    }

    #[test]
    fn multi_host_requires_the_dispatch_tls_section() {
        let mut cfg = cp_with_transport(AgentTransportConfig::default());
        cfg.deployment.topology = DeploymentTopology::MultiHost;
        let err = cfg.validate_agent_transport().unwrap_err().to_string();
        assert!(err.contains("deployment.topology = multi-host"), "{err}");
        assert!(err.contains("[agent_transport.tls]"), "{err}");
        assert!(err.contains("ADR-029 §3"), "{err}");

        cfg.agent_transport.tls = Some(test_dispatch_tls());
        assert!(cfg.validate_agent_transport().is_ok());
    }

    #[test]
    fn multi_host_refuses_a_unix_only_dispatch_posture() {
        // Even a complete dispatch TLS section does not make `mode = unix`
        // meaningful in a fleet: the control plane would only ever dial local
        // sockets while startup claims multi-host success (ADR-029 §1, §5).
        let mut cfg = cp_with_transport(AgentTransportConfig {
            mode: AgentTransportMode::Unix,
            socket_pattern: Some("/run/chv/agent.sock".into()),
            tls: Some(test_dispatch_tls()),
            require_tcp: false,
        });
        cfg.deployment.topology = DeploymentTopology::MultiHost;

        let err = cfg.validate_agent_transport().unwrap_err().to_string();
        assert!(err.contains("agent_transport.mode = unix"), "{err}");
        assert!(err.contains("deployment.topology = multi-host"), "{err}");
        assert!(err.contains("ADR-029 §1"), "{err}");
        assert!(err.contains("ADR-029 §5"), "{err}");
        assert!(
            err.contains("mode = auto"),
            "the refusal must say auto remains valid at declaration time: {err}"
        );
    }

    #[test]
    fn multi_host_accepts_auto_dispatch_with_tls() {
        let mut cfg = cp_with_transport(AgentTransportConfig {
            mode: AgentTransportMode::Auto,
            socket_pattern: None,
            tls: Some(test_dispatch_tls()),
            require_tcp: false,
        });
        cfg.deployment.topology = DeploymentTopology::MultiHost;

        assert!(
            cfg.validate_agent_transport().is_ok(),
            "auto follows the persisted per-node transport and fails closed per node"
        );
    }

    #[test]
    fn dispatch_tls_fields_are_all_or_nothing() {
        for (cert, key, ca) in [
            (PathBuf::new(), PathBuf::from("/k"), PathBuf::from("/ca")),
            (PathBuf::from("/c"), PathBuf::new(), PathBuf::from("/ca")),
            (PathBuf::from("/c"), PathBuf::from("/k"), PathBuf::new()),
            (
                PathBuf::from("  "),
                PathBuf::from("/k"),
                PathBuf::from("/ca"),
            ),
        ] {
            let cfg = cp_with_transport(AgentTransportConfig {
                mode: AgentTransportMode::Tcp,
                socket_pattern: None,
                tls: Some(AgentTransportTlsConfig {
                    client_cert_path: cert,
                    client_key_path: key,
                    ca_cert_path: ca,
                }),
                require_tcp: false,
            });
            let err = cfg.validate_agent_transport().unwrap_err().to_string();
            assert!(err.contains("all-or-nothing"), "{err}");
        }
    }

    #[test]
    fn unix_mode_needs_no_dispatch_tls() {
        let cfg = cp_with_transport(AgentTransportConfig {
            mode: AgentTransportMode::Unix,
            socket_pattern: Some("/run/chv/agent.sock".into()),
            tls: None,
            require_tcp: false,
        });
        assert!(cfg.validate_agent_transport().is_ok());
    }

    #[test]
    fn control_plane_loader_refuses_tcp_mode_without_dispatch_tls() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("controlplane.toml");
        std::fs::write(
            &path,
            minimal_cp_toml(
                r#"
jwt_secret = "legacy-master-0123456789abcdef0123456789abcdef"
[security]
production = false
allow_insecure_agent_auth = true
[agent_transport]
mode = "tcp"
"#,
            ),
        )
        .expect("write config");

        let err = load_controlplane_config(Some(&path)).expect_err("must refuse");
        assert!(
            matches!(err, ConfigError::TopologyMismatch(_)),
            "expected TopologyMismatch, got {err:?}"
        );
        assert!(err.to_string().contains("[agent_transport.tls]"), "{err}");
    }
}

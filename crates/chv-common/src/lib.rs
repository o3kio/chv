use std::time::{SystemTime, UNIX_EPOCH};

pub const OPERATION_ID_METADATA_KEY: &str = "x-operation-id";

/// Status strings an agent returns in `AckResponse.result.status`.
///
/// Defined once so the agent producers and the control-plane consumer cannot
/// drift: `ok` is a completed (or, for submit-only lifecycle verbs, accepted)
/// dispatch, `in_progress` means a core-managed async operation is still
/// `Accepted`/`Running` and must be polled by re-dispatch, and `failed` is a
/// terminal executor failure whose journaled `error_code` the control plane
/// persists (#938).
pub const ACK_STATUS_OK: &str = "ok";
pub const ACK_STATUS_IN_PROGRESS: &str = "in_progress";
pub const ACK_STATUS_FAILED: &str = "failed";

/// Audience bound into every short-lived console ticket (#660, #662).
///
/// Domain separation between the console endpoint and the rest of the API:
/// a session JWT carries `chv:session` and is rejected by the console
/// validator, while a console ticket is rejected by the session extractor.
/// Defined once so the BFF mint path and the agent validator cannot drift.
pub const CONSOLE_AUDIENCE: &str = "chv:console";

/// Audience bound into short-lived read-only boot-log tickets.
///
/// Domain-separated from [`CONSOLE_AUDIENCE`]: a boot-log token (`GET
/// /vms/{vm_id}/console-log`) must not open an interactive console WebSocket,
/// and an interactive console ticket must not be accepted by the boot-log
/// endpoint. Both are single-use and subject to replay rejection.
pub const CONSOLE_LOG_AUDIENCE: &str = "chv:console-log";

/// Legacy shared application-layer credential the control plane presents on
/// the control-plane → agent hop. Retained only for single-host
/// backward compatibility with agents/control planes that predate #1054.
/// New and multi-host paths use the per-node credential metadata below.
pub const NODE_AUTH_METADATA_KEY: &str = "x-chv-agent-token";

/// Per-node control-plane → agent credential headers (#1054, ADR-029 §6).
///
/// The credential is bound to one node id and an audience
/// (`chv:agent:<node_id>`) and is rotated/revoked per node. Only the opaque
/// credential id and node/audience/epoch metadata are safe for audit; the
/// secret header is never logged or recorded.
pub const NODE_CREDENTIAL_ID_METADATA_KEY: &str = "x-chv-node-credential-id";
pub const NODE_CREDENTIAL_SECRET_METADATA_KEY: &str = "x-chv-node-credential-secret";
pub const NODE_CREDENTIAL_NODE_METADATA_KEY: &str = "x-chv-node-credential-node";
pub const NODE_CREDENTIAL_AUDIENCE_METADATA_KEY: &str = "x-chv-node-credential-audience";
pub const NODE_CREDENTIAL_EPOCH_METADATA_KEY: &str = "x-chv-node-credential-epoch";

/// Audience bound to a node's agent credential. Domain-separates node A's
/// credential from node B's even before the per-node id check.
pub fn node_agent_audience(node_id: &str) -> String {
    format!("chv:agent:{node_id}")
}

/// Generate a 256-bit opaque per-node credential secret (64 lowercase hex
/// characters). Returned to the node exactly once at enrollment/rotation.
pub fn gen_node_agent_credential_secret() -> String {
    use rand::RngExt;
    let bytes: [u8; 32] = rand::rng().random();
    hex::encode(bytes)
}

/// Generate an opaque per-node credential identifier (128-bit hex).
pub fn gen_node_agent_credential_id() -> String {
    format!("chv-cred-{}", gen_resource_id())
}

/// Runtime per-node credential metadata (including the secret).
///
/// `Debug` redacts the secret so accidental tracing of this value cannot leak
/// it. Callers must never include `secret` in logs, argv, or audit rows.
#[derive(Clone, PartialEq, Eq)]
pub struct NodeAgentCredential {
    pub credential_id: String,
    pub secret: String,
    pub node_id: String,
    pub audience: String,
    pub epoch: u64,
}

impl std::fmt::Debug for NodeAgentCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeAgentCredential")
            .field("credential_id", &self.credential_id)
            .field("secret", &"<redacted>")
            .field("node_id", &self.node_id)
            .field("audience", &self.audience)
            .field("epoch", &self.epoch)
            .finish()
    }
}

/// gRPC request metadata marker a control plane sets on a legacy-mode volume
/// copy dispatch (`SnapshotVolume` / `CloneVolume` / `RestoreVolume`) after it
/// has observed the node advertise
/// `NodeInventory.legacy_copy_replay_v1` (#959).
///
/// The value `"1"` opts the dispatch into replaying a cached *terminal* ack:
/// after a copy finished, re-dispatching the same `operation_id` returns the
/// recorded success or typed refusal without copying again. The value is
/// intentionally absent for pre-#959 control planes, which keep the old
/// completed-dispatch behaviour (a repeated dispatch after completion copies
/// again).
///
/// Marker-independent live fencing applies to `SnapshotVolume` and
/// `CloneVolume`: an agent always refuses to start a second concurrent copy
/// on the same operation/resource for those RPCs. `RestoreVolume` is fenced
/// **only** when this marker is present, because a pre-#959 control plane
/// terminalises a non-`ok` restore ack while the original copy is still live;
/// without the marker an old CP keeps the exact pre-#959 restore path.
pub const LEGACY_COPY_REPLAY_METADATA_KEY: &str = "x-chv-legacy-copy-replay";

/// Constant-time byte comparison for bearer credentials.
///
/// Length is not secret (tokens have a fixed configured size), but the
/// content comparison must not short-circuit on the first differing byte.
/// Used by the agent's inbound authentication interceptor.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

pub mod balloon;
pub mod boot;
pub mod build_info;
pub mod clock;
pub mod console_ticket;
pub mod cpu_topology;
pub mod datetime;
pub mod disk_qos;
pub mod firewall;
pub mod hypervisor;
pub mod migration_auth;
pub mod migration_tls;
pub mod migration_tuning;
pub mod platform;
pub mod restore_options;
pub mod restore_pin;
pub mod vlan_support;

pub use boot::BootMode;
pub use clock::{Clock, ManualClock, SystemClock};
pub use console_ticket::{
    ConsoleTicketClaims, ConsoleTicketConsumeError, ConsoleTicketError, ConsoleTicketSigner,
    ConsoleTicketVerifier, ConsumedTicketSet, CONSOLE_TOKEN_LEEWAY_SECS, CONSOLE_TOKEN_MAX_LEN,
    CONSOLE_TOKEN_TTL_SECS, CONSUMED_CONSOLE_TICKET_CAPACITY,
};

/// Streaming SHA-256 helper used by bounded snapshot-artifact fingerprinting.
pub struct Sha256Hasher {
    inner: sha2::Sha256,
}

impl Sha256Hasher {
    pub fn new() -> Self {
        use sha2::Digest;
        Self {
            inner: sha2::Sha256::new(),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        use sha2::Digest;
        self.inner.update(bytes);
    }

    pub fn finalize_hex(self) -> String {
        use sha2::Digest;
        hex::encode(self.inner.finalize())
    }
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

pub mod types {
    use std::collections::HashMap;

    #[derive(Debug, Clone)]
    pub struct BackendLocator {
        pub backend_class: String,
        pub locator: String,
        pub options: HashMap<String, String>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct DevicePolicy {
        pub read_bps: u64,
        pub write_bps: u64,
        pub read_iops: u64,
        pub write_iops: u64,
        pub burst_allowed: bool,
        pub read_only: bool,
        pub no_exec: bool,
        pub io_scheduler: String,
        pub cache_mode: String,
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(std::time::Duration::ZERO)
        .as_millis() as i64
}

/// Current wall-clock time in whole Unix seconds.
pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(std::time::Duration::ZERO)
        .as_secs()
}

/// Generate a 128-bit lowercase hex resource ID (32 characters).
///
/// This is the canonical identifier for persistent resources (VMs,
/// volumes, networks, images, users, tokens, snapshots, and architecture
/// objects). 128 bits keeps birthday-collision pressure negligible at any
/// realistic fleet size (#664).
pub fn gen_resource_id() -> String {
    use rand::RngExt;
    let bytes: [u8; 16] = rand::rng().random();
    hex::encode(bytes)
}

/// Generate a short 8-character lowercase hex ID (e.g. "3f7a2bc1").
///
/// Legacy helper retained only for values whose format is externally
/// pinned: CHV certificate serials (exactly eight lowercase hex characters,
/// see `CHV_CERTIFICATE_SERIAL_HEX_LEN`) and serial components that must
/// stay eight characters (monitoring certificates concatenate two of them).
/// Do NOT use it for persistent resource identifiers — use
/// [`gen_resource_id`] instead.
pub fn gen_short_id() -> String {
    use rand::RngExt;
    let bytes: [u8; 4] = rand::rng().random();
    hex::encode(bytes)
}

/// Compute SHA-256 of `input` and return it as a lowercase hex string.
pub fn sha256_hex(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Compute SHA-256 of raw bytes and return it as a lowercase hex
/// string (certificate fingerprints and similar DER digests).
pub fn sha256_hex_bytes(input: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input);
    hex::encode(hasher.finalize())
}

/// Compute FNV-1a hash for a string input.
pub fn fnv1a_hash(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325; // FNV-1a offset basis
    for byte in input.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3); // FNV prime
    }
    hash
}

/// Deterministically generate a locally-administered MAC address from
/// `vm_id` + `network_id` (or an attachment-scoped discriminator).
/// Shared by BFF VM-create and network-attachment IPAM so the two paths
/// cannot diverge on the same identity.
pub fn generate_mac_address(vm_id: &str, network_id: &str) -> String {
    let input = format!("{}:{}", vm_id, network_id);
    let hash = fnv1a_hash(&input);
    let octets = [
        0x02, // locally administered
        ((hash >> 8) & 0xFF) as u8,
        ((hash >> 16) & 0xFF) as u8,
        ((hash >> 24) & 0xFF) as u8,
        ((hash >> 32) & 0xFF) as u8,
        ((hash >> 40) & 0xFF) as u8,
    ];
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        octets[0], octets[1], octets[2], octets[3], octets[4], octets[5]
    )
}

/// Historical default attachment id (`{vm_id}-{network_id}`). Shared by
/// VM-create, legacy `add_net`, BFF, and CP addressing so a first NIC on a
/// network keeps the legacy deterministic MAC/IP results.
pub fn default_attachment_id(vm_id: &str, network_id: &str) -> String {
    format!("{}-{}", vm_id, network_id)
}

/// Default deterministic MAC for a BFF/CP network attach: the historical
/// `{vm_id}-{network_id}` attachment id keeps `(vm_id, network_id)` as its
/// seed, while an explicit attachment id seeds from `(vm_id, attachment_id)`
/// so multiple NICs on one network get distinct addresses.
pub fn default_attach_mac_address(vm_id: &str, network_id: &str, attachment_id: &str) -> String {
    let legacy_default_id = default_attachment_id(vm_id, network_id);
    if attachment_id == legacy_default_id {
        generate_mac_address(vm_id, network_id)
    } else {
        generate_mac_address(vm_id, attachment_id)
    }
}

/// Canonical IPv4 CIDR block with host bits already cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Cidr {
    pub network: u32,
    pub prefix_len: u8,
}

/// Parse a canonical dotted-quad IPv4 address. Rejects surrounding whitespace,
/// short/leading-zero octet forms, IPv6, and any non-canonical spelling so a
/// stored value cannot be reinterpreted differently by the kernel or nft.
pub fn parse_canonical_ipv4_address(value: &str) -> Result<std::net::Ipv4Addr, String> {
    if value.is_empty() {
        return Err("IPv4 address must not be empty".to_string());
    }
    if value != value.trim() {
        return Err(format!(
            "IPv4 address '{value}' must not contain leading or trailing whitespace"
        ));
    }
    let addr: std::net::Ipv4Addr = value
        .parse()
        .map_err(|_| format!("invalid IPv4 address '{value}'"))?;
    if addr.to_string() != value {
        return Err(format!(
            "IPv4 address '{value}' must use canonical dotted-quad notation"
        ));
    }
    Ok(addr)
}

impl Ipv4Cidr {
    /// Parse a canonical IPv4 network CIDR: `a.b.c.d/prefix` with canonical
    /// decimal notation, prefix in `0..=32`, and no host bits set in the
    /// address (so `10.0.0.5/24` is rejected rather than silently masked).
    pub fn parse(cidr: &str) -> Result<Self, String> {
        if cidr.is_empty() {
            return Err("IPv4 CIDR must not be empty".to_string());
        }
        if cidr != cidr.trim() {
            return Err(format!(
                "IPv4 CIDR '{cidr}' must not contain leading or trailing whitespace"
            ));
        }
        let Some((addr_text, prefix_text)) = cidr.split_once('/') else {
            return Err(format!(
                "invalid IPv4 CIDR '{cidr}': expected a.b.c.d/prefix"
            ));
        };
        if prefix_text.contains('/') {
            return Err(format!(
                "invalid IPv4 CIDR '{cidr}': expected exactly one '/'"
            ));
        }
        if prefix_text.is_empty() || !prefix_text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "invalid IPv4 CIDR '{cidr}': prefix must be decimal digits"
            ));
        }
        if prefix_text.len() > 1 && prefix_text.starts_with('0') {
            return Err(format!(
                "invalid IPv4 CIDR '{cidr}': prefix must not have leading zeros"
            ));
        }
        let prefix_len: u32 = prefix_text
            .parse()
            .map_err(|_| format!("invalid IPv4 CIDR '{cidr}': prefix out of range"))?;
        if prefix_len > 32 {
            return Err(format!(
                "invalid IPv4 CIDR '{cidr}': prefix /{prefix_len} exceeds /32"
            ));
        }
        let addr = parse_canonical_ipv4_address(addr_text)
            .map_err(|reason| format!("invalid IPv4 CIDR '{cidr}': {reason}"))?;
        let addr_u32 = u32::from(addr);
        let mask = if prefix_len == 0 {
            0
        } else {
            u32::MAX << (32 - prefix_len)
        };
        let network = addr_u32 & mask;
        if network != addr_u32 {
            let expected = std::net::Ipv4Addr::from(network);
            return Err(format!(
                "non-canonical IPv4 CIDR '{cidr}': host bits set; expected {expected}/{prefix_len}"
            ));
        }
        Ok(Self {
            network,
            prefix_len: prefix_len as u8,
        })
    }

    pub fn network_address(self) -> std::net::Ipv4Addr {
        std::net::Ipv4Addr::from(self.network)
    }

    pub fn broadcast_address(self) -> std::net::Ipv4Addr {
        let mask = if self.prefix_len == 0 {
            0
        } else {
            u32::MAX << (32 - self.prefix_len as u32)
        };
        std::net::Ipv4Addr::from(self.network | !mask)
    }

    pub fn contains(self, addr: std::net::Ipv4Addr) -> bool {
        let mask = if self.prefix_len == 0 {
            0
        } else {
            u32::MAX << (32 - self.prefix_len as u32)
        };
        (u32::from(addr) & mask) == self.network
    }

    /// First usable host (the network's default gateway). `/31` and `/32`
    /// have no separate network/broadcast/host split and are rejected.
    pub fn first_usable_host(self) -> Result<std::net::Ipv4Addr, String> {
        if self.prefix_len > 30 {
            return Err(format!(
                "IPv4 CIDR /{} has no usable host or gateway (prefix must be /30 or shorter)",
                self.prefix_len
            ));
        }
        let host = self
            .network
            .checked_add(1)
            .ok_or_else(|| format!("IPv4 CIDR /{} has no usable host address", self.prefix_len))?;
        let addr = std::net::Ipv4Addr::from(host);
        if addr == self.broadcast_address() {
            return Err(format!(
                "IPv4 CIDR /{} has no usable host or gateway",
                self.prefix_len
            ));
        }
        Ok(addr)
    }

    pub fn validate_usable_prefix(self, field: &str) -> Result<(), String> {
        self.first_usable_host()
            .map(|_| ())
            .map_err(|reason| format!("{field}: {reason}"))
    }

    pub fn validate_host(self, ip: std::net::Ipv4Addr, field: &str) -> Result<(), String> {
        self.validate_usable_prefix(field)?;
        if !self.contains(ip) {
            return Err(format!(
                "{field}: {ip} is outside IPv4 CIDR {}/{}",
                self.network_address(),
                self.prefix_len
            ));
        }
        if ip == self.network_address() {
            return Err(format!(
                "{field}: {ip} is the network address of {}/{}",
                self.network_address(),
                self.prefix_len
            ));
        }
        if ip == self.broadcast_address() {
            return Err(format!(
                "{field}: {ip} is the broadcast address of {}/{}",
                self.network_address(),
                self.prefix_len
            ));
        }
        if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
            return Err(format!("{field}: {ip} is a reserved IPv4 address"));
        }
        Ok(())
    }

    pub fn validate_gateway(
        self,
        gateway: std::net::Ipv4Addr,
        ip_address: Option<std::net::Ipv4Addr>,
        field: &str,
    ) -> Result<(), String> {
        self.validate_usable_prefix(field)?;
        if !self.contains(gateway) {
            return Err(format!(
                "{field}: {gateway} is outside IPv4 CIDR {}/{}",
                self.network_address(),
                self.prefix_len
            ));
        }
        if gateway == self.network_address() {
            return Err(format!(
                "{field}: {gateway} is the network address of {}/{}",
                self.network_address(),
                self.prefix_len
            ));
        }
        if gateway == self.broadcast_address() {
            return Err(format!(
                "{field}: {gateway} is the broadcast address of {}/{}",
                self.network_address(),
                self.prefix_len
            ));
        }
        if gateway.is_unspecified() || gateway.is_multicast() || gateway.is_broadcast() {
            return Err(format!("{field}: {gateway} is a reserved IPv4 address"));
        }
        if ip_address == Some(gateway) {
            return Err(format!(
                "{field}: {gateway} must not equal the guest IP address {gateway}"
            ));
        }
        Ok(())
    }
}

/// Strictly validate a network CIDR plus a configured/derived gateway.
pub fn validate_ipv4_network_cidr_gateway(cidr: &str, gateway: &str) -> Result<(), String> {
    let parsed = Ipv4Cidr::parse(cidr).map_err(|reason| format!("cidr: {reason}"))?;
    parsed.validate_usable_prefix("cidr")?;
    if gateway.is_empty() {
        return Err("gateway must not be empty".to_string());
    }
    let gateway_addr =
        parse_canonical_ipv4_address(gateway).map_err(|reason| format!("gateway: {reason}"))?;
    parsed.validate_gateway(gateway_addr, None, "gateway")
}

/// Strictly validate one NIC's addressing tuple: canonical IPv4 CIDR (usable
/// /30 or shorter), canonical guest IP inside the subnet and not the network,
/// broadcast, gateway, or a reserved address, plus a canonical non-empty
/// gateway inside the subnet and distinct from the guest IP.
pub fn validate_ipv4_addressing(ip_address: &str, cidr: &str, gateway: &str) -> Result<(), String> {
    let parsed = Ipv4Cidr::parse(cidr).map_err(|reason| format!("cidr: {reason}"))?;
    parsed.validate_usable_prefix("cidr")?;
    let ip = parse_canonical_ipv4_address(ip_address)
        .map_err(|reason| format!("ip_address: {reason}"))?;
    parsed.validate_host(ip, "ip_address")?;
    if gateway.is_empty() {
        return Err("gateway must not be empty".to_string());
    }
    let gateway_addr =
        parse_canonical_ipv4_address(gateway).map_err(|reason| format!("gateway: {reason}"))?;
    parsed.validate_gateway(gateway_addr, Some(ip), "gateway")?;
    Ok(())
}

/// Deterministically generate an IP within the given CIDR from an explicit
/// seed. An empty CIDR keeps the historical deterministic `10.x.x.x`
/// fallback; a non-empty malformed or unusable CIDR is rejected.
fn generate_ipv4_from_seed(seed: &str, cidr: &str) -> Result<String, String> {
    if cidr.is_empty() {
        // Fallback to deterministic 10.x.x.x when no CIDR is configured
        let hash = fnv1a_hash(seed);
        let o2 = ((hash >> 8) & 0xFF) as u8;
        let o3 = ((hash >> 16) & 0xFF) as u8;
        let o4 = ((hash >> 24) & 0xFF) as u8;
        return Ok(format!("10.{}.{}.{}", o2, o3, o4));
    }

    let parsed = Ipv4Cidr::parse(cidr).map_err(|reason| format!("cidr: {reason}"))?;
    let _ = parsed.first_usable_host()?;
    let total_hosts: u64 = 1u64 << (32 - parsed.prefix_len as u32);
    // Exclude network address, first usable host (gateway), and broadcast.
    let usable_hosts = total_hosts.saturating_sub(3).max(1);

    // Deterministic offset from the seed; +2 skips network and gateway.
    let hash = fnv1a_hash(seed);
    let offset = hash % usable_hosts;
    let host_u64 = parsed.network as u64 + 2 + offset;
    let host_u32 = u32::try_from(host_u64)
        .map_err(|_| format!("IPv4 CIDR '{cidr}' yielded an out-of-range IP"))?;
    let host = std::net::Ipv4Addr::from(host_u32);
    if !parsed.contains(host) || host == parsed.broadcast_address() {
        return Err(format!(
            "IPv4 CIDR '{cidr}' has no address available for deterministic IPAM"
        ));
    }
    Ok(host.to_string())
}

/// Deterministically generate an IP within the given CIDR from `vm_id` +
/// `network_id`. Skips .0 (network), .1 (gateway), and the broadcast address.
/// An empty CIDR keeps the historical deterministic `10.x.x.x` fallback used
/// by legacy VM create; a non-empty malformed or unusable CIDR is rejected.
pub fn generate_ipv4_address(vm_id: &str, network_id: &str, cidr: &str) -> Result<String, String> {
    if cidr.is_empty() {
        generate_ipv4_from_seed(vm_id, cidr)
    } else {
        generate_ipv4_from_seed(&format!("{}-{}", vm_id, network_id), cidr)
    }
}

/// Deterministic IPAM IP scoped by network attachment id. The historical
/// default `{vm_id}-{network_id}` attachment id preserves the legacy
/// `generate_ipv4_address` result; any explicit attachment id seeds from
/// `(vm_id, attachment_id)` so multiple NICs on one network stay distinct.
pub fn default_attach_ipv4_address(
    vm_id: &str,
    network_id: &str,
    attachment_id: &str,
    cidr: &str,
) -> Result<String, String> {
    if attachment_id == default_attachment_id(vm_id, network_id) {
        generate_ipv4_address(vm_id, network_id, cidr)
    } else {
        generate_ipv4_from_seed(&format!("{}-{}", vm_id, attachment_id), cidr)
    }
}

/// Default gateway for a network CIDR: its first usable host (for example
/// `10.200.0.1` for `10.200.0.0/24`). Rejects malformed or non-canonical
/// CIDRs and `/31`/`/32` networks that have no usable host/gateway — never
/// returns an empty string as an accepted gateway.
pub fn default_gateway_for_cidr(cidr: &str) -> Result<String, String> {
    let parsed = Ipv4Cidr::parse(cidr).map_err(|reason| format!("cidr: {reason}"))?;
    Ok(parsed.first_usable_host()?.to_string())
}

/// Is a firewall policy snapshot semantically EMPTY (#355)? True for a
/// blank string or a JSON array with only whitespace between the
/// brackets (hand-rolled to keep this crate serde-free). Empty policies
/// are never applied: nwd's engine engages default-deny even for an
/// empty ruleset, which would cut a rule-less network's guests off
/// entirely (including DHCP). Anything else — including unparseable
/// text — is NOT empty: it flows to nwd, whose validation fails loudly
/// on garbage instead of silently dropping the operator's config.
pub fn firewall_ruleset_is_empty(policy_json: &str) -> bool {
    let trimmed = policy_json.trim();
    if trimmed.is_empty() {
        return true;
    }
    match trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        Some(inner) => inner.chars().all(char::is_whitespace),
        None => false,
    }
}

/// Validate that `id` contains only lowercase hex characters (a-f, 0-9).
/// Returns `true` if the id is non-empty and matches `^[a-f0-9]+$`.
pub fn validate_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// Canonical maximum length (in ASCII bytes/characters) of a safe identifier.
pub const SAFE_ID_MAX_LEN: usize = 128;

/// Canonical safe-identifier contract shared by Core, control plane, agent,
/// BFF, and nwd-facing ID gates.
///
/// A safe id is non-empty, at most [`SAFE_ID_MAX_LEN`] ASCII bytes/chars, and
/// contains only `[A-Za-z0-9._-]`. `.` alone and any `..` substring are
/// rejected, which likewise rejects `:`, `/`, `\\`, whitespace, control
/// characters, commas, and all non-ASCII input.
pub fn validate_safe_id(id: &str) -> Result<(), &'static str> {
    if id.is_empty() {
        return Err("must not be empty");
    }
    if id.len() > SAFE_ID_MAX_LEN {
        return Err("must be at most 128 ASCII characters");
    }
    if id == "." {
        return Err("must not be '.'");
    }
    if id.contains("..") {
        return Err("must not contain '..'");
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(
            "must contain only ASCII letters, digits, '.', '_', and '-' (no ':', '/', '\\', whitespace, control, or non-ASCII characters)",
        );
    }
    Ok(())
}

/// Validate that `id` is safe to use as a single filesystem path component:
/// canonical safe-id contract, including non-empty, max 128 ASCII
/// characters, `[A-Za-z0-9._-]`, never `.`, and never any `..` substring.
pub fn is_safe_id(id: &str) -> bool {
    validate_safe_id(id).is_ok()
}

/// Validate a storage-layer identifier that is safe as a single filename
/// component without imposing the API-facing 128-character cap.
///
/// Storage backends enforce their own exact filename-length limits (for
/// example `chv-stord` migration journals derive the maximum id length from
/// the full record filename). This helper preserves the historical
/// `[A-Za-z0-9._-]` / no-`..` path-safety contract for those callers while
/// [`validate_safe_id`] / [`is_safe_id`] remain the canonical API contract for
/// Core, control plane, agent, BFF, and nwd-facing identifiers.
pub fn is_safe_filesystem_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !id.contains("..")
}

/// Validate and canonicalize a MAC address at the shared boundary.
///
/// The strict canonical shape is exactly six colon-separated two-digit
/// hexadecimal octets (`02:00:00:00:00:01`). Whitespace, control characters,
/// extra or missing segments, and non-hex digits are rejected. Uppercase hex
/// is accepted and normalized to lowercase; the input is never trimmed.
pub fn canonical_mac_address(value: &str) -> Result<String, String> {
    let valid = value.len() == 17
        && value.split(':').count() == 6
        && value
            .split(':')
            .all(|octet| octet.len() == 2 && octet.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if !valid {
        return Err(
            "must be a colon-separated MAC address with six two-digit hex octets such as 02:00:00:00:00:01"
                .to_string(),
        );
    }
    Ok(value.to_ascii_lowercase())
}

/// Upper bound for the numeric suffix probed by deterministic attachment-id
/// derivation (base, `-2`, ..., `-10000`). When every candidate is taken the
/// caller must supply an explicit `attachment_id`; the UI and BFF share this
/// bound so neither probes unboundedly.
pub const MAX_DERIVED_ATTACHMENT_SUFFIX: u32 = 10_000;

/// Deterministically derive the attachment-id candidate for `suffix`.
/// `None` is the legacy base `{vm_id}-{network_id}`; `Some(n)` is `-n`.
///
/// When the full candidate fits the canonical safe-id contract it is returned
/// verbatim (preserving every historical id). When it would exceed 128
/// characters, a bounded `<prefix>-<16-hex-fnv64>[-suffix]` form is returned
/// instead: deterministic, safe, <=128 characters, and distinct per suffix.
pub fn derived_attachment_id_candidate(
    vm_id: &str,
    network_id: &str,
    suffix: Option<u32>,
) -> String {
    let base = default_attachment_id(vm_id, network_id);
    let suffix_text = suffix.map(|value| format!("-{value}")).unwrap_or_default();
    let full = format!("{base}{suffix_text}");
    if full.len() <= SAFE_ID_MAX_LEN && is_safe_id(&full) {
        return full;
    }
    let suffix_marker = match suffix {
        Some(value) => value.to_string(),
        None => "base".to_string(),
    };
    let hash = fnv1a_hash(&format!("{base}\x1f{suffix_marker}"));
    let tail = format!("-{hash:016x}{suffix_text}");
    let prefix_budget = SAFE_ID_MAX_LEN.saturating_sub(tail.len());
    let prefix: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(prefix_budget)
        .collect();
    let candidate = format!("{prefix}{tail}");
    debug_assert!(is_safe_id(&candidate), "derived candidate {candidate:?}");
    candidate
}

/// Validate that `component` is safe to join under a fixed directory root:
/// non-empty, not `.` or `..`, no separators, and no control characters.
/// Unlike [`is_safe_id`] this permits arbitrary printable characters —
/// e.g. `:` in tag-style names such as `image:latest` — rejecting exactly
/// the path-traversal vectors (separators and dot components) so that
/// names accepted before the boundary check existed remain valid.
pub fn is_safe_path_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_control())
}

/// Construct a bridge name for a network, guaranteed to be <= 15 chars (IFNAMSIZ limit).
///
/// For the "default" network, returns "chvbr0". For other networks, returns
/// "br-{net_id}" if it fits in 15 chars, otherwise truncates net_id and appends
/// a 4-hex-char hash suffix to avoid collisions: "br-{prefix}{hash}".
///
/// Relocated from `crates/chv-agent-core/src/reconcile.rs` (M2.2a) and then
/// from `crates/chv-hypervisor-api/src/resources.rs` (#356 N5): the bridge
/// name is now derived by the agent runtime, the legacy reconcile path, AND
/// nwd's no-state local-teardown fallback — one definition for all three.
pub fn bridge_name_for_network(net_id: &str) -> String {
    if net_id == "default" {
        return "chvbr0".to_string();
    }
    let candidate = format!("br-{}", net_id);
    if candidate.len() <= 15 {
        return candidate;
    }
    // "br-" (3) + up to 8 chars of net_id + 4-char hash = 15 chars total
    let prefix: String = net_id.chars().take(8).collect();
    let hash = {
        let mut h: u32 = 0x811c9dc5;
        for b in net_id.as_bytes() {
            h = h.wrapping_mul(0x01000193) ^ (*b as u32);
        }
        format!("{:04x}", h & 0xffff)
    };
    format!("br-{}{}", prefix, hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_name_matches_the_shell_removal_helper_vectors() {
        // The removal scripts reimplement this function in POSIX sh; these
        // vectors are the shared contract (see
        // tests/test_cellhv_core_packaging.py).
        assert_eq!(bridge_name_for_network("default"), "chvbr0");
        assert_eq!(bridge_name_for_network("net1"), "br-net1");
        assert_eq!(
            bridge_name_for_network("63b27631c9c92fda4a43351c5aeeba21"),
            "br-63b276315a70"
        );
        // IFNAMSIZ guard: even a long id stays within 15 chars and keeps
        // the 8-char prefix + 4-hex FNV-1a suffix.
        let long = "a".repeat(64);
        let name = bridge_name_for_network(&long);
        assert_eq!(name.len(), 15);
        assert!(name.starts_with("br-aaaaaaaa"));
    }

    #[test]
    fn firewall_ruleset_is_empty_matches_blank_and_empty_arrays() {
        // #355: blank strings and empty JSON arrays are semantically
        // empty — they must never engage default-deny-with-no-allows.
        for empty in ["", "   ", "\n", "[]", "[ ]", "[\n\t]"] {
            assert!(
                firewall_ruleset_is_empty(empty),
                "{empty:?} must be treated as empty"
            );
        }
        // Real rules, whitespace-only strings inside brackets, non-array
        // shapes, and garbage are NOT empty — they flow to nwd, whose
        // validation fails loudly on garbage instead of silently dropping
        // the operator's config.
        for non_empty in [
            r#"[{"direction":"inbound","action":"accept","protocol":"icmp"}]"#,
            "[{}]",
            "null",
            "{",
            "allow-all",
        ] {
            assert!(
                !firewall_ruleset_is_empty(non_empty),
                "{non_empty:?} must NOT be treated as empty"
            );
        }
    }

    #[test]
    fn gen_short_id_is_8_hex_chars() {
        let id = gen_short_id();
        assert_eq!(id.len(), 8);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn gen_short_id_uniqueness() {
        let ids: std::collections::HashSet<String> = (0..1000).map(|_| gen_short_id()).collect();
        assert_eq!(ids.len(), 1000);
    }

    #[test]
    fn gen_resource_id_is_128_bits_of_hex() {
        let id = gen_resource_id();
        assert_eq!(id.len(), 32, "128 bits encode to 32 hex characters");
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(validate_id(&id), "resource ids must satisfy validate_id");
    }

    #[test]
    fn gen_resource_id_uniqueness() {
        let ids: std::collections::HashSet<String> =
            (0..10_000).map(|_| gen_resource_id()).collect();
        assert_eq!(ids.len(), 10_000);
    }

    #[test]
    fn sha256_hex_produces_64_char_hex_string() {
        let hash = sha256_hex("chv_test_token");
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn sha256_hex_is_deterministic() {
        assert_eq!(sha256_hex("same"), sha256_hex("same"));
    }

    #[test]
    fn validate_id_accepts_lowercase_hex() {
        assert!(validate_id("3f7a2bc1"));
        assert!(validate_id("0000ffff"));
        assert!(validate_id("abcdef01"));
    }

    #[test]
    fn validate_id_rejects_invalid() {
        assert!(!validate_id(""));
        assert!(!validate_id("ABCDEF")); // uppercase
        assert!(!validate_id("../etc/passwd")); // path traversal
        assert!(!validate_id("abc xyz")); // space
        assert!(!validate_id("g1h2i3j4")); // non-hex letters
    }

    #[test]
    fn is_safe_id_accepts_safe_ids() {
        assert!(is_safe_id("vm-1"));
        assert!(is_safe_id("VM_2.test"));
        assert!(is_safe_id("vol.3-x"));
    }

    #[test]
    fn is_safe_id_rejects_unsafe_ids() {
        assert!(!is_safe_id(""));
        assert!(!is_safe_id("a/b"));
        assert!(!is_safe_id("a\\b"));
        assert!(!is_safe_id("."));
        assert!(!is_safe_id(".."));
        assert!(!is_safe_id("a..b")); // path traversal / embedded dot-dot
        assert!(!is_safe_id("a b"));
        assert!(!is_safe_id("a\tb"));
        assert!(!is_safe_id("a\nb"));
        assert!(!is_safe_id("a\0b"));
        assert!(!is_safe_id("a:b"));
        assert!(!is_safe_id("a,b"));
        assert!(!is_safe_id("aéb")); // non-ASCII
    }

    #[test]
    fn is_safe_id_enforces_canonical_128_character_limit() {
        assert!(is_safe_id(&"a".repeat(SAFE_ID_MAX_LEN)));
        assert!(!is_safe_id(&"a".repeat(SAFE_ID_MAX_LEN + 1)));
        assert_eq!(
            validate_safe_id(&"a".repeat(SAFE_ID_MAX_LEN + 1)),
            Err("must be at most 128 ASCII characters")
        );
    }

    #[test]
    fn derived_attachment_id_is_bounded_deterministic_and_unique_when_base_is_long() {
        let vm = "v".repeat(100);
        let network = "n".repeat(100);
        let base = default_attachment_id(&vm, &network);
        assert!(base.len() > SAFE_ID_MAX_LEN);
        let first = derived_attachment_id_candidate(&vm, &network, None);
        let second = derived_attachment_id_candidate(&vm, &network, Some(2));
        let third = derived_attachment_id_candidate(&vm, &network, Some(10_000));
        for candidate in [&first, &second, &third] {
            assert!(
                candidate.len() <= SAFE_ID_MAX_LEN,
                "{candidate} {}",
                candidate.len()
            );
            assert!(is_safe_id(candidate), "{candidate}");
        }
        assert_eq!(first, derived_attachment_id_candidate(&vm, &network, None));
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_eq!(
            first,
            format!("{}-{}-723a7d6f8987f8e0", "v".repeat(100), "n".repeat(10))
        );
        assert_eq!(
            second,
            format!("{}-{}-6be08c185785902d-2", "v".repeat(100), "n".repeat(8))
        );
    }

    #[test]
    fn derived_attachment_id_keeps_full_legacy_candidates_when_they_fit() {
        assert_eq!(
            derived_attachment_id_candidate("vm-1", "net-2", None),
            "vm-1-net-2"
        );
        assert_eq!(
            derived_attachment_id_candidate("vm-1", "net-2", Some(2)),
            "vm-1-net-2-2"
        );
        let vm = "a".repeat(120);
        let network = "b".repeat(7);
        let base = derived_attachment_id_candidate(&vm, &network, None);
        assert_eq!(base.len(), SAFE_ID_MAX_LEN);
        let second = derived_attachment_id_candidate(&vm, &network, Some(2));
        assert!(second.len() <= SAFE_ID_MAX_LEN);
        assert!(is_safe_id(&second));
        assert_ne!(base, second);
    }

    #[test]
    fn canonical_mac_address_accepts_and_normalizes_strict_colon_form() {
        assert_eq!(
            canonical_mac_address("02:00:00:00:00:0A").unwrap(),
            "02:00:00:00:00:0a"
        );
        for malformed in [
            "",
            " ",
            "02:00:00:00:00:0",
            "02:00:00:00:00:0aa",
            "02-00-00-00-00-0a",
            "2:0:0:0:0:a",
            "02:00:00:00:00:0g",
            " 02:00:00:00:00:0a",
            "02:00:00:00:00:0a ",
        ] {
            assert!(
                canonical_mac_address(malformed).is_err(),
                "accepted malformed MAC {malformed:?}"
            );
        }
    }

    #[test]
    fn is_safe_path_component_accepts_tag_style_names() {
        // Compatibility class: names that were valid image_ref values before
        // the trust-boundary check existed must keep working.
        assert!(is_safe_path_component("test-image:latest"));
        assert!(is_safe_path_component("ubuntu-22.04.qcow2"));
        assert!(is_safe_path_component("vm image #1")); // spaces are legal in a component
        assert!(is_safe_path_component("a..b")); // literal name, cannot traverse without a separator
    }

    #[test]
    fn is_safe_path_component_rejects_traversal_vectors() {
        assert!(!is_safe_path_component(""));
        assert!(!is_safe_path_component("."));
        assert!(!is_safe_path_component(".."));
        assert!(!is_safe_path_component("a/b"));
        assert!(!is_safe_path_component("a\\b"));
        assert!(!is_safe_path_component("sub/dir/name"));
        assert!(!is_safe_path_component("a\nb")); // control characters
        assert!(!is_safe_path_component("a\0b"));
    }

    #[test]
    fn attachment_scoped_addressing_preserves_legacy_default_and_separates_multi_nics() {
        let default_id = default_attachment_id("vm-1", "net-1");
        assert_eq!(default_id, "vm-1-net-1");
        for cidr in ["", "10.44.0.0/24"] {
            assert_eq!(
                default_attach_ipv4_address("vm-1", "net-1", &default_id, cidr),
                generate_ipv4_address("vm-1", "net-1", cidr),
                "legacy default attachment id must preserve legacy IP ({cidr:?})"
            );
            assert_eq!(
                default_attach_mac_address("vm-1", "net-1", &default_id),
                generate_mac_address("vm-1", "net-1"),
                "legacy default attachment id must preserve legacy MAC"
            );
        }
        let first_id = "nic-1";
        let second_id = "nic-2";
        let first_mac = default_attach_mac_address("vm-1", "net-1", first_id);
        let second_mac = default_attach_mac_address("vm-1", "net-1", second_id);
        assert_ne!(first_mac, second_mac);
        for cidr in ["", "10.44.0.0/24"] {
            let first_ip = default_attach_ipv4_address("vm-1", "net-1", first_id, cidr)
                .expect("valid deterministic IPAM");
            let second_ip = default_attach_ipv4_address("vm-1", "net-1", second_id, cidr)
                .expect("valid deterministic IPAM");
            assert_ne!(
                first_ip, second_ip,
                "distinct attachment ids on one network must get distinct IPs ({cidr:?})"
            );
            assert_eq!(
                first_ip,
                default_attach_ipv4_address("vm-1", "net-1", first_id, cidr)
                    .expect("valid deterministic IPAM"),
                "attachment IPAM must be deterministic"
            );
            assert_eq!(
                second_mac,
                default_attach_mac_address("vm-1", "net-1", second_id),
                "attachment MAC must be deterministic"
            );
        }
    }

    #[test]
    fn canonical_ipv4_cidr_parsing_rejects_malformed_and_noncanonical_forms() {
        let parsed = Ipv4Cidr::parse("10.200.0.0/24").expect("canonical CIDR");
        assert_eq!(parsed.network_address().to_string(), "10.200.0.0");
        assert_eq!(parsed.broadcast_address().to_string(), "10.200.0.255");
        assert_eq!(
            parsed.first_usable_host().unwrap().to_string(),
            "10.200.0.1"
        );

        for bad in [
            "",
            "10.0.0.0",
            "10.0.0.5/24",
            "10.0.0.0/33",
            "10.0.0.0/-1",
            "10.0.0.0/+24",
            "10.0.0.0/024",
            "10.0.0.0/",
            "10.0.0.0/24/8",
            "010.0.0.0/24",
            "10.0.0.256/24",
            "not-an-ip/24",
            "fd00::/8",
            " 10.0.0.0/24",
            "10.0.0.0/24 ",
        ] {
            assert!(
                Ipv4Cidr::parse(bad).is_err(),
                "{bad:?} must be rejected as a canonical IPv4 CIDR"
            );
        }
    }

    #[test]
    fn gateway_derivation_and_ipam_reject_unusable_or_malformed_cidrs() {
        assert_eq!(
            default_gateway_for_cidr("10.200.0.0/24").unwrap(),
            "10.200.0.1"
        );
        assert_eq!(
            default_gateway_for_cidr("10.201.0.0/23").unwrap(),
            "10.201.0.1"
        );
        for bad in [
            "",
            "10.0.0.0",
            "10.0.0.5/24",
            "10.0.0.0/31",
            "10.0.0.0/32",
            "10.0.0.0/33",
            "fd00::/64",
        ] {
            let err = default_gateway_for_cidr(bad)
                .expect_err("invalid/unusable CIDR must not yield an accepted gateway");
            assert!(!err.is_empty(), "{bad:?}: error must be actionable");
            if !bad.is_empty() {
                assert!(
                    generate_ipv4_address("vm-1", "net-1", bad).is_err(),
                    "{bad:?}: IPAM generation must reject"
                );
                assert!(
                    default_attach_ipv4_address("vm-1", "net-1", "nic-1", bad).is_err(),
                    "{bad:?}: attachment IPAM generation must reject"
                );
            }
        }
        // Empty CIDR preserves the historical VM-create deterministic fallback.
        let legacy = generate_ipv4_address("vm-1", "net-1", "").unwrap();
        assert!(legacy.starts_with("10."), "{legacy}");
    }

    #[test]
    fn nic_addressing_validation_rejects_out_of_subnet_reserved_gateway_and_empty_fields() {
        assert!(validate_ipv4_addressing("10.200.0.10", "10.200.0.0/24", "10.200.0.1").is_ok());
        for (ip, cidr, gateway, label) in [
            (
                "10.200.0.10",
                "10.200.0.5/24",
                "10.200.0.1",
                "noncanonical cidr",
            ),
            ("10.200.0.10", "10.200.0.0/31", "10.200.0.1", "/31 cidr"),
            ("10.200.0.10", "10.200.0.0/32", "10.200.0.10", "/32 cidr"),
            ("10.200.0.10", "bogus", "10.200.0.1", "malformed cidr"),
            (
                "10.200.1.10",
                "10.200.0.0/24",
                "10.200.0.1",
                "ip outside subnet",
            ),
            ("10.200.0.0", "10.200.0.0/24", "10.200.0.1", "ip is network"),
            (
                "10.200.0.255",
                "10.200.0.0/24",
                "10.200.0.1",
                "ip is broadcast",
            ),
            (
                "10.200.0.1",
                "10.200.0.0/24",
                "10.200.0.1",
                "ip equals gateway",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.0.0",
                "gateway is network",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.0.255",
                "gateway is broadcast",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.1.1",
                "gateway outside subnet",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "0.0.0.0",
                "gateway reserved",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.0.10",
                "gateway equals ip",
            ),
            ("10.200.0.10", "10.200.0.0/24", "", "empty gateway"),
            ("", "10.200.0.0/24", "10.200.0.1", "empty ip"),
            ("10.200.0.10", "", "", "empty cidr and gateway"),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "10.200.0.01",
                "noncanonical gateway",
            ),
            (
                "10.200.0.10",
                "10.200.0.0/24",
                "255.255.255.255",
                "broadcast gateway",
            ),
        ] {
            assert!(
                validate_ipv4_addressing(ip, cidr, gateway).is_err(),
                "{label}: ({ip}, {cidr}, {gateway}) must be rejected"
            );
        }
        assert!(validate_ipv4_network_cidr_gateway("10.200.0.0/24", "10.200.0.1").is_ok());
        assert!(validate_ipv4_network_cidr_gateway("10.200.0.0/24", "").is_err());
        assert!(validate_ipv4_network_cidr_gateway("10.200.0.5/24", "10.200.0.1").is_err());
        assert!(validate_ipv4_network_cidr_gateway("10.200.0.0/31", "10.200.0.1").is_err());
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentOwnership {
    pub vm_id: String,
    pub operation_id: Option<String>,
    pub requester: Option<String>,
}

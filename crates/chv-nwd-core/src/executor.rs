use async_trait::async_trait;
use chv_errors::ChvError;
use chv_nwd_api::chv_nwd_api::{FabricPlan, OverlayType, TopologySpec};
use dashmap::DashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::dhcp::{DhcpAttachUndo, DhcpStore};
use crate::exposure_store::{ExposureStore, StoredExposure, StoredExposures};
use crate::fabric::{AppliedFabric, FabricHandle, FabricIdentity};

// Metric names for network daemon operations.
const NWD_NFT_ERRORS_TOTAL: &str = "chv_nwd_nft_errors_total";
const NWD_DHCP_ERRORS_TOTAL: &str = "chv_nwd_dhcp_errors_total";
/// By-design exposure replay skips (fabric-backed/absent topology, corrupt
/// journal record). Deliberately distinct from [`NWD_NFT_ERRORS_TOTAL`]: a
/// skipped replay is not an nft install failure, and incrementing the error
/// counter on every restart would inflate it without any actionable fault.
const NWD_EXPOSURE_REPLAY_SKIPPED_TOTAL: &str = "chv_nwd_exposure_replay_skipped_total";

/// Effective MTU used when a topology/scope does not specify one (or the
/// legacy bridge-only reset path passes `None`). A fresh bridge-only ensure
/// enforces this value on the bridge/TAPs and advertises it via DHCP option
/// 26, so resetting a previously fabric-backed bridge to it (m7 residue)
/// converges on the same datapath as a fresh bridge-only ensure.
const BRIDGE_ONLY_DEFAULT_MTU: u32 = 1500;

/// Poll interval of the bounded dnsmasq exit wait (m8 race).
const DNSMASQ_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// Budget for the bounded dnsmasq exit wait after SIGTERM (m8 race):
/// dnsmasq runs with `bind-interfaces`, so a replacement started while
/// the old process still holds the listen address fails with
/// NetworkUnavailable ("address already in use") — after the fabric
/// re-apply already succeeded.
const DNSMASQ_EXIT_TERM_BUDGET: Duration = Duration::from_secs(2);
/// Brief final wait after SIGKILL, so a fast re-ensure still finds the
/// listen address free in the common case.
const DNSMASQ_EXIT_KILL_BUDGET: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct TopologyApplyResult {
    pub namespace_handle: String,
    pub bridge_handle: String,
    /// Tenant MTU applied by the fabric path (advertised via DHCP option 26
    /// and set on the bridge/TAPs). `None` for bridge-only topologies.
    pub tenant_mtu: Option<u32>,
    /// Fabric plan generation applied by the fabric path, for stale-plan
    /// fencing on later updates. `None` for bridge-only topologies.
    pub fabric_plan_generation: Option<u64>,
    /// VNI binding generation applied by the fabric path (ADR-021 §8), for
    /// stale-binding fencing on later updates. `None` for bridge-only
    /// topologies.
    pub binding_generation: Option<u64>,
    /// True when this apply CREATED the derived `<uplink>.<vlan>` device.
    /// A device that already existed (operator-created) is reused but never
    /// marked owned, so teardown preserves it (ADR-032 §5.6).
    pub vlan_device_owned: bool,
}

/// Prior link state of a pre-existing tap, captured before attach mutates it
/// so a failed attach or handler-side rollback (eBPF/policy failure) can
/// restore the old port instead of deleting it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TapLinkState {
    pub master: Option<String>,
    pub mtu: Option<u32>,
    pub is_up: bool,
}

/// One restore step computed from a FRESH `ip -d -o link show` snapshot.
/// Re-reading after every modifying command avoids applying MTU/link-state
/// decisions against a pre-master-change snapshot (for example when enslaving
/// a tap resets its MTU or administrative state).
#[derive(Debug, Clone, PartialEq, Eq)]
enum TapRestoreAction {
    Master(Option<String>),
    Mtu(u32),
    Up(bool),
}

/// Kernel queue mode of an existing VM TAP. This must match `multi_queue` on
/// `ip tuntap del` because TUNSETIFF rejects mismatched flags with EINVAL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TapQueueMode {
    Plain,
    MultiQueue,
}

/// Result of one `ip` invocation used by the TAP delete path. Keeping this
/// small value type separate from `tokio::process::Command` lets tests drive
/// the retry/fail-closed state machine without writing executable scripts
/// while other test threads fork/exec (which can trigger transient ETXTBSY).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TapCommandResult {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Outcome of one queue-mode-specific `ip tuntap del` attempt.
#[derive(Debug, PartialEq, Eq)]
enum TapDeleteAttempt {
    Deleted,
    ModeMismatch(String),
}

impl TapQueueMode {
    fn reversed(self) -> Self {
        match self {
            Self::Plain => Self::MultiQueue,
            Self::MultiQueue => Self::Plain,
        }
    }

    fn is_multi_queue(self) -> bool {
        matches!(self, Self::MultiQueue)
    }
}

/// Successful NIC attach plus everything needed to compensate it if a later
/// step of the overall attach (eBPF load, policy refresh) fails. Fresh taps
/// are deleted on rollback; reused taps are restored (never deleted), and the
/// DHCP reservation transaction is reverted in both cases.
#[derive(Debug, Clone)]
pub struct AttachVmNicOutcome {
    pub namespace_handle: String,
    pub tap_handle: String,
    pub tap_created: bool,
    pub prior_tap: Option<TapLinkState>,
    pub dhcp_undo: Option<DhcpAttachUndo>,
}

impl AttachVmNicOutcome {
    /// Outcome for executors/test doubles that create a fresh tap and have no
    /// tap/bridge/MTU or DHCP state to compensate. Handler rollback falls back
    /// to `detach_vm_nic` for these outcomes.
    pub fn simple(namespace_handle: impl Into<String>, tap_handle: impl Into<String>) -> Self {
        Self {
            namespace_handle: namespace_handle.into(),
            tap_handle: tap_handle.into(),
            tap_created: true,
            prior_tap: None,
            dhcp_undo: None,
        }
    }
}

/// Overlay status as observed by the stretched-L2 fabric path (ADR-021).
/// `fdb_entry_count` reports the network's head-end-replication flood
/// peers; the legacy per-VTEP FDB datapath was retired by ADR-021.
#[derive(Debug, Clone)]
pub struct OverlayStatusInfo {
    pub vxlan_interface_up: bool,
    pub fdb_entry_count: u32,
}

/// Outcome of a topology delete (n11): the overall `Result` of
/// `NetworkExecutor::delete_topology` reports the LOCAL teardown, while
/// the fabric-half teardown is fail-open inside the executor and its
/// outcome is reported separately — so the handler can count
/// `nwd_fabric_remove_total` truthfully instead of proxying it from the
/// aggregate result (the old approximation counted a fabric success even
/// when the fail-open fabric removal had failed, and counted a fabric
/// failure on a purely local teardown error).
///
/// `fabric_removed` is:
/// - `None` — no fabric teardown was attempted: the topology had no
///   applied fabric plan, or the fabric provider is disabled in nwd
///   configuration (the executor already warns; there is no removal
///   whose outcome could be counted);
/// - `Some(Ok(()))` — the fabric overlay was removed;
/// - `Some(Err(e))` — removal was attempted and failed; local teardown
///   continued (fail-open for teardown only — apply stays fail-closed)
///   and the residue stays visible via the provider ownership journal.
#[derive(Debug)]
pub struct DeleteOutcome {
    pub fabric_removed: Option<Result<(), ChvError>>,
}

/// Result of a fabric ownership probe (used by the no-state-row delete
/// path, M3): distinguishes "the enabled provider holds no entry" from
/// "the provider is disabled in configuration", so the residue case
/// (fabric applied, nwd restarted with the fabric provider disabled,
/// delete) is loudly visible instead of a silent no-op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FabricOwnership {
    /// The provider's durable ownership journal holds the network.
    Owned,
    /// The provider is enabled and holds no entry for the network.
    NotOwned,
    /// The fabric provider is disabled in nwd configuration: ownership
    /// cannot be observed in this process.
    ProviderDisabled,
}

#[async_trait]
pub trait NetworkExecutor: Send + Sync + 'static {
    async fn ensure_topology(&self, spec: &TopologySpec) -> Result<TopologyApplyResult, ChvError>;

    async fn delete_topology(
        &self,
        network_id: &str,
        state: &crate::state::TopologyState,
    ) -> Result<DeleteOutcome, ChvError>;

    /// Best-effort LOCAL topology teardown by derived names only (#356 N5).
    ///
    /// For deletes that arrive with no in-memory `TopologyTable` row (an
    /// nwd restart wiped it): the namespace, bridge, dnsmasq files, and
    /// nft table are all derived deterministically from `network_id`, so
    /// the local half of the teardown can still run — mirroring the fabric
    /// half's ownership-journal fallback. Existence checks make this a
    /// no-op for a network that never materialized on this node; every
    /// failure is warned and skipped (fail-open for teardown only, exactly
    /// like the state-row path).
    async fn delete_local_topology_by_derived_names(
        &self,
        network_id: &str,
        fallback_l2: Option<&crate::state::TopologyL2>,
    );

    async fn health(
        &self,
        network_id: &str,
        state: &crate::state::TopologyState,
    ) -> Result<String, ChvError>;

    #[allow(clippy::too_many_arguments)]
    async fn attach_vm_nic(
        &self,
        network_id: &str,
        nic_id: &str,
        vm_id: &str,
        bridge_name: &str,
        tenant_mtu: Option<u32>,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
        multi_queue: bool,
    ) -> Result<AttachVmNicOutcome, ChvError>;

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError>;

    /// Undo a successful [`Self::attach_vm_nic`] after a later handler step
    /// fails. The default preserves the old detach behavior for simple
    /// executors; [`LinuxExecutor`] overrides it to restore a reused tap and
    /// revert the DHCP transaction.
    async fn rollback_attach_vm_nic(
        &self,
        nic_id: &str,
        outcome: &AttachVmNicOutcome,
        ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        if outcome.tap_created {
            self.detach_vm_nic(nic_id, ownership).await?;
        }
        Ok(())
    }

    async fn set_firewall_policy(
        &self,
        network_id: &str,
        policy_version: &str,
        policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError>;

    async fn set_nat_policy(
        &self,
        network_id: &str,
        policy_version: &str,
        policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError>;

    async fn ensure_dhcp_scope(
        &self,
        network_id: &str,
        cidr: &str,
        range_start: &str,
        range_end: &str,
        dns_servers: &[String],
        mtu: Option<u32>,
    ) -> Result<(), ChvError>;

    async fn ensure_dns_scope(
        &self,
        network_id: &str,
        forwarders: &[&str],
        static_records: &std::collections::HashMap<String, String>,
    ) -> Result<(), ChvError>;

    #[allow(clippy::too_many_arguments)]
    async fn expose_service(
        &self,
        network_id: &str,
        exposure_id: &str,
        protocol: &str,
        external_port: u32,
        target_ip: &str,
        target_port: u32,
        mode: &str,
    ) -> Result<(), ChvError>;

    async fn withdraw_service_exposure(
        &self,
        network_id: &str,
        exposure_id: &str,
    ) -> Result<(), ChvError>;

    /// Drop a deleted network's durable exposure journal. Called by the delete
    /// path after the topology/nft table is gone. A failure fails the delete
    /// closed (the entry would otherwise resurrect DNAT on the next restart).
    /// The default is a no-op for test/mock executors without a journal.
    async fn forget_exposures(&self, _network_id: &str) -> Result<(), ChvError> {
        Ok(())
    }

    /// Replay journaled service exposures before the daemon serves RPCs.
    ///
    /// `recoverable` is the set of networks whose topology was actually
    /// recovered (bridge-only, non-fabric). Exposures journaled for any other
    /// network are skipped: a deleted network's stale entry and a fabric-backed
    /// network (whose topology this node deliberately does not recover) must
    /// not create an orphan nft table with live DNAT.
    ///
    /// The default is a no-op for test/mock executors. The Linux executor
    /// re-installs each exposure's nft rules and repopulates the in-memory
    /// re-assertion map, closing the "restart silently drops published ports"
    /// gap.
    async fn recover_exposures(
        &self,
        _recoverable: &std::collections::HashSet<String>,
    ) -> Result<(), ChvError> {
        Ok(())
    }

    // --- Gratuitous ARP (ADR-021: flushes stale MAC/ARP caches after a
    // migration; the fabric's kernel MAC learning repopulates them) ---

    async fn send_gratuitous_arp(
        &self,
        namespace: &str,
        bridge_name: &str,
        vm_ip: &str,
    ) -> Result<(), ChvError>;

    // --- Stretched-L2 fabric methods (ADR-021) ---

    /// Realize a fabric plan for a network and graft the fabric consumer
    /// veth into the tenant bridge (enslave + MTU). The caller is
    /// responsible for generation fencing before invoking this.
    async fn apply_fabric_overlay(
        &self,
        network_id: &str,
        vni: u32,
        plan: &FabricPlan,
        bridge_name: &str,
    ) -> Result<AppliedFabric, ChvError>;

    /// Tear down one network's fabric state (reverse dependency order,
    /// preserves the WireGuard key). Called before local topology teardown.
    async fn remove_fabric_overlay(&self, network_id: &str) -> Result<(), ChvError>;

    /// Whether the fabric provider's durable ownership journal holds an
    /// entry for this network — used by the delete path to clean fabric
    /// residue after an nwd restart wiped the topology table. Returns
    /// [`FabricOwnership::ProviderDisabled`] when the provider is
    /// disabled in configuration, so the caller can warn about the
    /// unobservable residue instead of silently no-op'ing.
    async fn fabric_owned(&self, network_id: &str) -> Result<FabricOwnership, ChvError>;

    /// The node's public fabric identity (WireGuard public key + measured
    /// underlay MTU). Fails closed when the fabric provider is disabled.
    async fn fabric_identity(&self) -> Result<FabricIdentity, ChvError>;

    /// Observed fabric overlay status for a network.
    async fn fabric_overlay_status(&self, network_id: &str) -> Result<OverlayStatusInfo, ChvError>;

    /// Re-assert the effective network MTU of a running topology on the
    /// bridge and every currently enslaved port, then restart the network's
    /// dnsmasq so DHCP option 26 advertises the value (m8). Invoked on an
    /// effective MTU change.
    ///
    /// `None` resets a previously fabric-backed topology to the bridge-only
    /// default (m7 residue): the bridge and ports are set to
    /// [`BRIDGE_ONLY_DEFAULT_MTU`] and dnsmasq advertises that effective
    /// default via DHCP option 26, matching a fresh bridge-only ensure.
    #[allow(clippy::too_many_arguments)]
    async fn reassert_tenant_mtu(
        &self,
        network_id: &str,
        bridge_name: &str,
        subnet_cidr: &str,
        gateway_ip: &str,
        tenant_mtu: Option<u32>,
    ) -> Result<(), ChvError>;
}

/// A service exposure tracked by the executor so the DNAT forward-accept rule
/// can be re-asserted after every firewall apply (which rebuilds the `forward`
/// base chain and would otherwise silently drop exposed flows into default-deny).
#[derive(Clone)]
struct ExposureSpec {
    safe_exposure_id: String,
    protocol: String,
    external_port: u32,
    target_ip: String,
    target_port: u32,
}

pub struct LinuxExecutor {
    _runtime_dir: PathBuf,
    /// Stretched-L2 fabric provider (ADR-021). `None` = fabric disabled;
    /// every fabric RPC fails closed in that state.
    fabric: Option<Arc<dyn FabricHandle>>,
    /// Serializes all nft table mutations for this executor (firewall/NAT
    /// apply, service exposure, topology create/delete). The filter and NAT
    /// paths flush+rebuild chains on the per-network table, so concurrent
    /// writers could interleave and leave the table without its terminal
    /// default-deny rules (fail-open for CHV guests). A single writer per
    /// executor closes that race (#227).
    ///
    /// Note: `ensure_topology`/`delete_topology` hold the lock across slow
    /// topology work (dnsmasq spawn, VXLAN/FDB teardown), so a firewall/NAT
    /// apply can briefly queue behind topology operations. This is acceptable
    /// for a control-plane daemon and avoids a finer-grained per-network lock.
    nft_lock: Arc<Mutex<()>>,
    /// Per-network service exposures (keyed by network_id) for re-assertion
    /// after firewall applies.
    ///
    /// The in-memory copy is a cache; the durable copy lives in
    /// [`ExposureStore`] and is replayed by [`Self::recover_exposures`] before
    /// the daemon serves, so a restart/reboot no longer drops published ports.
    exposures: Arc<DashMap<String, Vec<ExposureSpec>>>,
    /// Durable exposure journal. `None` in unit tests and any composition that
    /// has not opted in; the production daemon always wires it.
    exposure_store: Option<Arc<ExposureStore>>,
    /// Per-network serialized DHCP hosts-file state (persistent reservations).
    dhcp: DhcpStore,
}

/// Owned-argument helper for command sequences held as `Vec<String>`.
fn string_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_string()).collect()
}

/// Build the `ip link set dev <dev> mtu <mtu>` argument vector shared by
/// bridge, VLAN subinterface, TAP, and MTU re-assert paths.
fn link_mtu_args(dev: &str, mtu: u32) -> Vec<String> {
    let mtu = mtu.to_string();
    string_args(&["link", "set", "dev", dev, "mtu", mtu.as_str()])
}

impl LinuxExecutor {
    pub fn new(runtime_dir: PathBuf) -> Self {
        Self {
            _runtime_dir: runtime_dir,
            fabric: None,
            nft_lock: Arc::new(Mutex::new(())),
            exposures: Arc::new(DashMap::new()),
            exposure_store: None,
            dhcp: DhcpStore::default(),
        }
    }

    /// Point DHCP persistence at an explicit state/runtime directory (tests
    /// share the same store with the nwd handler).
    pub fn with_dhcp_store(mut self, store: DhcpStore) -> Self {
        self.dhcp = store;
        self
    }

    pub fn dhcp_store(&self) -> DhcpStore {
        self.dhcp.clone()
    }

    /// Opt into the durable exposure journal. Production wiring calls this once
    /// at startup; tests that do not exercise restart recovery leave it unset
    /// (persistence is then a no-op).
    pub fn with_exposure_store(mut self, store: ExposureStore) -> Self {
        self.exposure_store = Some(Arc::new(store));
        self
    }

    /// Snapshot the in-memory exposures for one network in journal form.
    fn stored_exposures(&self, network_id: &str) -> StoredExposures {
        let exposures = self
            .exposures
            .get(network_id)
            .map(|entry| {
                entry
                    .iter()
                    .map(|record| StoredExposure {
                        safe_exposure_id: record.safe_exposure_id.clone(),
                        protocol: record.protocol.clone(),
                        external_port: record.external_port,
                        target_ip: record.target_ip.clone(),
                        target_port: record.target_port,
                    })
                    .collect()
            })
            .unwrap_or_default();
        StoredExposures { exposures }
    }

    /// Merge the in-memory exposure set into an existing journal entry,
    /// keyed by `safe_exposure_id` (the in-memory record wins).
    ///
    /// The journal can legitimately hold records the in-memory map does not:
    /// restart replay skips a record whose network topology was not recovered
    /// or whose fields fail re-validation, and deliberately retains it on disk
    /// for a later retry. A rewrite from the map alone would silently drop
    /// those records, so every persist that is not a network delete goes
    /// through this read-modify-write. It never removes an id the map lacks —
    /// an intentional withdrawal is removed from the journal by
    /// [`Self::forget_exposure`].
    fn merge_stored_exposures(
        existing: Option<StoredExposures>,
        current: StoredExposures,
    ) -> StoredExposures {
        let mut merged = existing.map(|entry| entry.exposures).unwrap_or_default();
        for record in current.exposures {
            match merged
                .iter_mut()
                .find(|existing| existing.safe_exposure_id == record.safe_exposure_id)
            {
                Some(slot) => *slot = record,
                None => merged.push(record),
            }
        }
        StoredExposures { exposures: merged }
    }

    /// Persist the current exposure set for a network, merging it into the
    /// existing journal (see [`Self::merge_stored_exposures`]) so a record the
    /// in-memory map does not know about is not silently dropped. An empty
    /// merged set removes the entry. No-op when no store is wired.
    async fn persist_exposures(&self, network_id: &str) -> Result<(), ChvError> {
        let Some(store) = self.exposure_store.as_ref() else {
            return Ok(());
        };
        let existing = store.load(network_id).await?;
        let merged = Self::merge_stored_exposures(existing, self.stored_exposures(network_id));
        store.persist(network_id, &merged).await
    }

    /// Record one successfully installed exposure and journal it. Replacing an
    /// existing `safe_exposure_id` replaces its record (no unbounded growth).
    ///
    /// Crash window (accepted, not eliminated by reordering): the nft rules are
    /// installed before this runs. A crash between the install and the journal
    /// write leaves live NAT rules that are not journaled, so a restart loses
    /// the exposure until it is re-declared. Journaling first would be worse:
    /// a failure/crash before the install would replay rules that never applied
    /// and, on the forward-accept failure path, could leave a half-installed
    /// DNAT that redirects into default-deny.
    async fn record_exposure(&self, network_id: &str, spec: ExposureSpec) -> Result<(), ChvError> {
        let safe_exposure_id = spec.safe_exposure_id.clone();
        self.exposures
            .entry(network_id.to_string())
            .or_default()
            .retain(|r| r.safe_exposure_id != safe_exposure_id);
        self.exposures
            .entry(network_id.to_string())
            .or_default()
            .push(spec);
        self.persist_exposures(network_id).await
    }

    /// Drop one withdrawn exposure from the re-assertion map and journal.
    ///
    /// The journal update is targeted: only this `safe_exposure_id` is
    /// removed, so replay-skipped records for the same network (kept on disk
    /// for retry/inspection) survive. Persisting the in-memory set instead
    /// would delete the whole entry when the map has no record for this
    /// network.
    ///
    /// Crash window (accepted, not eliminated by reordering): the nft rules are
    /// deleted before this runs. A crash in between leaves no live DNAT but a
    /// journal entry, which replays the withdrawn exposure on the next restart
    /// until it is withdrawn again. Deleting from the journal first would allow
    /// a crash to leave live DNAT with no durable record — the silent-loss
    /// class this journal exists to close, in the opposite direction.
    ///
    /// Write-failure window: if the journal write fails (not a crash), the
    /// in-memory map keeps the withdrawn id, so a later firewall apply's
    /// `reassert_exposures` can re-install the withdrawn exposure until the
    /// withdraw is retried; the RPC returns the error and the retry heals it
    /// (map and journal stay consistent at "still exposed").
    async fn forget_exposure(
        &self,
        network_id: &str,
        safe_exposure_id: &str,
    ) -> Result<(), ChvError> {
        // Journal first: if the write fails the in-memory map still carries
        // the record, so a later expose on this network cannot merge a journal
        // entry the map already forgot (which would resurrect the withdrawal).
        if let Some(store) = self.exposure_store.as_ref() {
            if let Some(mut stored) = store.load(network_id).await? {
                stored
                    .exposures
                    .retain(|record| record.safe_exposure_id != safe_exposure_id);
                store.persist(network_id, &stored).await?;
            }
        }

        let removed_all = if let Some(mut entry) = self.exposures.get_mut(network_id) {
            let before = entry.len();
            entry.retain(|r| r.safe_exposure_id != safe_exposure_id);
            before > 0 && entry.is_empty()
        } else {
            false
        };
        // Drop the now-empty key so no stale empty entry lingers.
        if removed_all {
            self.exposures.remove(network_id);
        }
        Ok(())
    }

    /// Attach a fabric provider, enabling the stretched-L2 fabric paths
    /// (ADR-021). Without this, fabric requests fail closed.
    pub fn with_fabric(mut self, fabric: Arc<dyn FabricHandle>) -> Self {
        self.fabric = Some(fabric);
        self
    }

    fn fabric_handle(&self) -> Result<&Arc<dyn FabricHandle>, ChvError> {
        self.fabric.as_ref().ok_or_else(|| ChvError::InvalidArgument {
            field: "fabric".to_string(),
            reason: "fabric overlay requested but the fabric provider is disabled in nwd configuration"
                .to_string(),
        })
    }

    /// Host-namespace command sequence grafting the fabric consumer veth
    /// into the tenant bridge after a successful fabric apply (ADR-021):
    /// enslave, set the tenant MTU on bridge and veth, then bring the veth
    /// up (the host side may still be down after a provider re-apply).
    fn fabric_attach_commands(
        consumer_veth: &str,
        bridge_name: &str,
        tenant_mtu: u32,
    ) -> Vec<Vec<String>> {
        let mtu = tenant_mtu.to_string();
        vec![
            string_args(&["link", "set", consumer_veth, "master", bridge_name]),
            string_args(&["link", "set", bridge_name, "mtu", mtu.as_str()]),
            string_args(&["link", "set", consumer_veth, "mtu", mtu.as_str()]),
            string_args(&["link", "set", consumer_veth, "up"]),
        ]
    }

    /// Host-namespace command sequence re-asserting the tenant MTU on the
    /// bridge and every currently enslaved port (m8). `owned` is the
    /// bridge plus its members as resolved by
    /// [`LinuxExecutor::owned_ifaces_for_bridge`]; the fabric consumer
    /// veth is a bridge member, so it is covered by the enumeration (the
    /// provider also re-asserts it on apply).
    fn port_mtu_commands(owned_ifaces: &[String], tenant_mtu: u32) -> Vec<Vec<String>> {
        owned_ifaces
            .iter()
            .map(|dev| link_mtu_args(dev, tenant_mtu))
            .collect()
    }

    /// Deterministic access-mode VLAN subinterface name: `<uplink>.<vlan_id>`
    /// (kernel convention, ADR-032 §2). Refuses names that would exceed
    /// IFNAMSIZ; the caller gets a definition-time error instead of a
    /// truncated host interface.
    fn vlan_subinterface_name(uplink: &str, vlan_id: u32) -> Result<String, ChvError> {
        let name = format!("{uplink}.{vlan_id}");
        if name.len() > 15 {
            return Err(ChvError::InvalidArgument {
                field: "uplink_iface".to_string(),
                reason: format!(
                    "VLAN subinterface name {name:?} exceeds IFNAMSIZ (15 chars); \
                     choose a shorter uplink name"
                ),
            });
        }
        Ok(name)
    }

    fn parse_ip_link_mtu(output: &str) -> Option<u32> {
        output
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .find(|pair| pair[0] == "mtu")
            .and_then(|pair| pair[1].parse().ok())
    }

    /// Parent device from the `name@parent:` header `ip -o link show` prints
    /// for a VLAN subinterface. Reusing a same-named device whose parent is a
    /// different uplink would silently realize the wrong L2, so the caller
    /// verifies this too.
    fn parse_ip_link_parent(output: &str) -> Option<&str> {
        let header = output
            .split_whitespace()
            .find(|token| token.contains('@') && token.ends_with(':'))?;
        let (_, parent) = header.split_once('@')?;
        Some(parent.trim_end_matches(':'))
    }

    /// Parse `vlan protocol 802.1Q id <id>` from `ip -d -o link show`.
    fn parse_ip_link_vlan_id(output: &str) -> Option<u32> {
        let tokens: Vec<&str> = output.split_whitespace().collect();
        let vlan = tokens.iter().position(|token| *token == "vlan")?;
        tokens[vlan..]
            .windows(2)
            .find(|pair| pair[0] == "id")
            .and_then(|pair| pair[1].parse().ok())
    }

    /// Coarse link kind from `ip -d -o link show`. Used only to refuse
    /// obviously-wrong uplinks (bridge/tap/veth/vlan); `None` means "not one
    /// of the kinds nwd must refuse".
    fn parse_ip_link_kind(output: &str) -> Option<&'static str> {
        // Explicitly named virtual kinds that can never be the physical/bond
        // uplink ADR-032 requires. `bond` is deliberately absent: a bond is a
        // legal uplink. Unknown/omitted kinds are treated as physical, which
        // is how iproute2 prints an ordinary NIC.
        [
            "vlan",
            "bridge",
            "veth",
            "tun",
            "tap",
            "dummy",
            "macvlan",
            "ipvlan",
            "vxlan",
            "gre",
            "gretap",
            "wireguard",
            "team",
            "vrf",
            "ifb",
            "vcan",
        ]
        .into_iter()
        .find(|kind| output.split_whitespace().any(|token| token == *kind))
    }

    /// Current bridge master of a link (`master <dev>`), if any. Used to
    /// refuse stealing a port from another bridge.
    fn parse_ip_link_master(output: &str) -> Option<&str> {
        output
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .find(|pair| pair[0] == "master")
            .map(|pair| pair[1])
    }

    /// Link alias from `ip -d -o link show` (`alias chv:network:<id>`), if any.
    fn parse_ip_link_alias(output: &str) -> Option<&str> {
        output
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .find(|pair| pair[0] == "alias")
            .map(|pair| pair[1])
    }

    /// Administrative link state from `ip -d -o link show` (`state DOWN`).
    /// `UNKNOWN` is the kernel's ordinary answer for several virtual devices
    /// and is not evidence of a down link, so only an explicit DOWN refuses.
    fn parse_ip_link_is_down(output: &str) -> bool {
        output
            .split_whitespace()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair[0] == "state" && pair[1] == "DOWN")
    }

    /// Whether `ip -d -o link show dev <tap>` reports an `IFF_MULTI_QUEUE`
    /// tap. iproute2 prints the tun-specific flags as whitespace-separated
    /// tokens in the `tun type tap ...` block (`multi_queue numqueues 0 ...`),
    /// sometimes wrapped with `\` continuations. Match whole tokens only, and
    /// only inside that tun block, stopping before post-kind `alias`/`altname`
    /// fields, so `numtxqueues`/`numrxqueues` or alias values such as
    /// `alias foo multi_queue bar` cannot be mistaken for the flag.
    fn parse_tap_multi_queue(detail: &str) -> bool {
        let tokens: Vec<&str> = detail
            .split_whitespace()
            .map(|token| token.trim_end_matches('\\'))
            .collect();
        let Some(tun_idx) = tokens
            .windows(3)
            .position(|triple| triple[0] == "tun" && triple[1] == "type" && triple[2] == "tap")
        else {
            return false;
        };
        let tun_details = &tokens[tun_idx + 3..];
        let details_end = tun_details
            .iter()
            .position(|token| *token == "alias" || *token == "altname")
            .unwrap_or(tun_details.len());
        tun_details[..details_end].contains(&"multi_queue")
    }

    /// Whether stderr from `ip` reports that the target link does not exist.
    /// Match only the known iproute2 absence messages for this exact tap (or
    /// the exact TUNSETIFF absence error), so unrelated ENODEV/device failures
    /// such as `open /dev/net/tun: No such device` stay fail-closed.
    fn is_tap_absent_stderr(stderr: &str, tap_name: &str) -> bool {
        let lower = stderr.trim().to_ascii_lowercase();
        let tap = tap_name.to_ascii_lowercase();
        lower == format!("device \"{tap}\" does not exist.")
            || lower == format!("device \"{tap}\" does not exist")
            || lower == format!("cannot find device \"{tap}\"")
            || lower == "ioctl(tunsetiff): no such device"
    }

    /// Whether stderr from `ip tuntap del` is the kernel's EINVAL rejection
    /// caused by a queue-mode mismatch (`IFF_MULTI_QUEUE` vs plain tap).
    fn is_tap_invalid_argument_stderr(stderr: &str) -> bool {
        let lower = stderr.to_ascii_lowercase();
        lower.contains("invalid argument") || lower.contains("einval")
    }

    /// Whether `ip -o addr show` reports any globally routable address on the
    /// device. IPv4 addresses (including link-local 169.254/16) and non
    /// link-local IPv6 addresses mean the interface is already carrying host
    /// L3 — management/migration — and must never be repurposed as a guest
    /// uplink. The auto-assigned `fe80::/10` IPv6 address is not host L3 and
    /// is ignored.
    fn has_host_address(addr_output: &str) -> bool {
        for line in addr_output.lines() {
            let mut tokens = line.split_whitespace();
            while let Some(token) = tokens.next() {
                if token == "inet" {
                    // IPv4, including 169.254/16: still host configuration.
                    return true;
                }
                if token == "inet6" {
                    let Some(address) = tokens.next() else {
                        continue;
                    };
                    let lower = address.to_ascii_lowercase();
                    if !lower.starts_with("fe80:") {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Enslave `link` to `bridge` only when it is free or already enslaved
    /// there. A port owned by another bridge is never silently reparented:
    /// that would move another network's (or the host's management) L2.
    async fn enslave_exclusively(link: &str, bridge: &str) -> Result<(), ChvError> {
        let detail = match Self::link_detail(link).await {
            Ok(detail) => detail,
            Err(_) => {
                return Err(ChvError::NotFound {
                    resource: "interface".to_string(),
                    id: link.to_string(),
                })
            }
        };
        if let Some(master) = Self::parse_ip_link_master(&detail) {
            if master != bridge {
                return Err(ChvError::Conflict {
                    resource: "bridge".to_string(),
                    id: format!(
                        "{link} is already enslaved to {master}, not {bridge}; \
                         refusing to steal another network's port"
                    ),
                });
            }
            return Ok(());
        }
        Self::run_ip(&["link", "set", "dev", link, "master", bridge]).await
    }

    async fn link_detail(name: &str) -> Result<String, ChvError> {
        let out = Command::new("ip")
            .args(["-d", "-o", "link", "show", "dev", name])
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "ip".to_string(),
                source: e,
            })?;
        if !out.status.success() {
            return Err(ChvError::NotFound {
                resource: "interface".to_string(),
                id: name.to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    async fn link_exists(name: &str) -> bool {
        Command::new("ip")
            .args(["link", "show", "dev", name])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Host-side uplink gate (ADR-032 §5.2/§7): the uplink must exist, be UP,
    /// be a physical/bond device (never a bridge/tap/veth/VLAN), carry no
    /// host address (a management/migration NIC), not already belong to a
    /// different bridge, and carry at least the network MTU. A smaller MTU is
    /// a refusal naming both values, never a silent clamp.
    ///
    /// `allowed_master` is the current bridge only on the untagged access
    /// re-ensure path (the uplink is deliberately enslaved to it); a tagged
    /// uplink must never be a bridge port.
    async fn validate_vlan_uplink(
        uplink: &str,
        network_mtu: u32,
        allowed_master: Option<&str>,
    ) -> Result<(), ChvError> {
        let detail = match Self::link_detail(uplink).await {
            Ok(detail) => detail,
            Err(_) => {
                return Err(ChvError::Precondition {
                    code: "UPLINK_MISSING".to_string(),
                    reason: format!("uplink {uplink:?} does not exist on this host"),
                })
            }
        };
        let addresses = Command::new("ip")
            .args(["-o", "addr", "show", "dev", uplink])
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "ip".to_string(),
                source: e,
            })?;
        let addresses = String::from_utf8_lossy(&addresses.stdout);
        Self::validate_uplink_detail(&detail, &addresses, uplink, network_mtu, allowed_master)
    }

    /// Pure decision half of [`Self::validate_vlan_uplink`]: reject a
    /// non-physical, down, mastered, or IP-bearing uplink and a too-small MTU
    /// without touching the host.
    fn validate_uplink_detail(
        detail: &str,
        addresses: &str,
        uplink: &str,
        network_mtu: u32,
        allowed_master: Option<&str>,
    ) -> Result<(), ChvError> {
        if let Some(kind) = Self::parse_ip_link_kind(detail) {
            return Err(ChvError::InvalidArgument {
                field: "uplink_iface".to_string(),
                reason: format!(
                    "uplink {uplink:?} is a {kind} device; access-mode VLANs require a \
                     physical/bond uplink"
                ),
            });
        }
        if Self::parse_ip_link_is_down(detail) {
            return Err(ChvError::Precondition {
                code: "UPLINK_DOWN".to_string(),
                reason: format!(
                    "uplink {uplink:?} is administratively down; bring the physical link up \
                     before realizing a VLAN network on it"
                ),
            });
        }
        if let Some(master) = Self::parse_ip_link_master(detail) {
            if Some(master) != allowed_master {
                return Err(ChvError::Conflict {
                    resource: "uplink".to_string(),
                    id: format!(
                        "uplink {uplink:?} is already enslaved to {master}; refusing to carry \
                         guest L2 on a bridge port"
                    ),
                });
            }
        }
        if Self::has_host_address(addresses) {
            return Err(ChvError::Conflict {
                resource: "uplink".to_string(),
                id: format!(
                    "uplink {uplink:?} carries a host IP address (management/migration NIC); \
                     declare a dedicated physical/bond uplink instead"
                ),
            });
        }
        let uplink_mtu = Self::parse_ip_link_mtu(detail).unwrap_or(1500);
        if uplink_mtu < network_mtu {
            return Err(ChvError::Precondition {
                code: "MTU_MISMATCH".to_string(),
                reason: format!(
                    "network MTU {network_mtu} exceeds uplink {uplink:?} MTU {uplink_mtu}"
                ),
            });
        }
        Ok(())
    }

    /// Pure decision half of the existing-subinterface check: a wrong tag is
    /// drift and a non-VLAN device is a conflict; neither is silently reused.
    fn validate_existing_vlan(
        detail: &str,
        subinterface: &str,
        uplink: &str,
        vlan_id: u32,
    ) -> Result<(), ChvError> {
        match Self::parse_ip_link_vlan_id(detail) {
            Some(existing) if existing != vlan_id => Err(ChvError::Conflict {
                resource: "vlan".to_string(),
                id: format!(
                    "{subinterface} already exists with VLAN tag {existing}, expected {vlan_id}"
                ),
            }),
            Some(_) => match Self::parse_ip_link_parent(detail) {
                Some(parent) if parent != uplink => Err(ChvError::Conflict {
                    resource: "vlan".to_string(),
                    id: format!(
                        "{subinterface} is a VLAN on uplink {parent}, not {uplink}; \
                         refusing to reuse the wrong L2"
                    ),
                }),
                Some(_) => Ok(()),
                None => Err(ChvError::Conflict {
                    resource: "vlan".to_string(),
                    id: format!(
                        "{subinterface} exists with the expected tag but its parent uplink \
                         cannot be proven; refusing to reuse it"
                    ),
                }),
            },
            None => Err(ChvError::Conflict {
                resource: "vlan".to_string(),
                id: format!("{subinterface} already exists but is not a VLAN subinterface"),
            }),
        }
    }

    /// Create or reuse `<uplink>.<vlan_id>`, refusing a pre-existing device
    /// with the wrong tag (drift is a health failure, never a silent repin).
    /// Returns `true` only when this call created the device, which is the
    /// ownership bit teardown uses to decide whether deleting it is safe.
    async fn ensure_vlan_subinterface(
        subinterface: &str,
        uplink: &str,
        vlan_id: u32,
        mtu: u32,
    ) -> Result<bool, ChvError> {
        let created = if Self::link_exists(subinterface).await {
            let detail = Self::link_detail(subinterface).await?;
            Self::validate_existing_vlan(&detail, subinterface, uplink, vlan_id)?;
            false
        } else {
            let vlan = vlan_id.to_string();
            Self::run_ip(&[
                "link",
                "add",
                "link",
                uplink,
                "name",
                subinterface,
                "type",
                "vlan",
                "id",
                &vlan,
            ])
            .await?;
            true
        };
        let args = link_mtu_args(subinterface, mtu);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        Self::run_ip(&refs).await?;
        Self::run_ip(&["link", "set", "dev", subinterface, "up"]).await?;
        Ok(created)
    }

    /// Resolve an optional network MTU into the enforced effective value:
    /// unset/zero means the bridge-only default 1500; explicit values must
    /// stay within the supported 1280-9000 range (fail closed otherwise).
    fn effective_mtu_or_default(mtu: Option<u32>) -> Result<u32, ChvError> {
        match mtu {
            None | Some(0) => Ok(BRIDGE_ONLY_DEFAULT_MTU),
            Some(mtu) if (1280..=9000).contains(&mtu) => Ok(mtu),
            Some(mtu) => Err(ChvError::InvalidArgument {
                field: "mtu".to_string(),
                reason: format!("mtu {mtu} is outside the valid range 1280-9000"),
            }),
        }
    }

    /// Resolve a requested topology `TopologySpec.mtu` (0 = default 1500)
    /// and validate its bounds before any host mutation.
    fn requested_topology_mtu(spec_mtu: u32) -> Result<u32, ChvError> {
        let requested_mtu = if spec_mtu == 0 {
            BRIDGE_ONLY_DEFAULT_MTU
        } else {
            spec_mtu
        };
        if !(1280..=9000).contains(&requested_mtu) {
            return Err(ChvError::InvalidArgument {
                field: "mtu".to_string(),
                reason: format!("mtu {requested_mtu} is outside the valid range 1280-9000"),
            });
        }
        Ok(requested_mtu)
    }

    /// Alias stamped on a CHV-created/adopted bridge. Teardown only deletes a
    /// bridge carrying this network's alias, so a journal-loss delete cannot
    /// destroy an operator bridge that happens to share the derived name.
    fn bridge_alias(network_id: &str) -> String {
        format!("chv:network:{network_id}")
    }

    /// Whether an existing derived-name link may be adopted/stamped as this
    /// network's bridge. `None` means yes; `Some((code, reason))` is a
    /// fail-closed refusal. Adopting an operator bridge is supported, but only
    /// when it really is a bridge and does not already carry another
    /// network's CHV alias.
    fn bridge_adoption_refusal(
        detail: &str,
        bridge_name: &str,
        network_id: &str,
    ) -> Option<(&'static str, String)> {
        if Self::parse_ip_link_kind(detail) != Some("bridge") {
            return Some((
                "BRIDGE_NAME_CONFLICT",
                format!("refusing to adopt {bridge_name}: the existing link is not a Linux bridge"),
            ));
        }
        let alias = Self::bridge_alias(network_id);
        if let Some(existing) = Self::parse_ip_link_alias(detail) {
            if existing != alias && existing.starts_with("chv:network:") {
                return Some((
                    "BRIDGE_OWNED_BY_OTHER_NETWORK",
                    format!(
                        "refusing to adopt {bridge_name}: it already carries another \
                         network's CHV ownership alias"
                    ),
                ));
            }
        }
        None
    }

    /// Verify the link is a Linux bridge carrying this network's CHV alias.
    fn bridge_owned_by_network(detail: &str, network_id: &str) -> bool {
        let alias = Self::bridge_alias(network_id);
        Self::parse_ip_link_kind(detail) == Some("bridge")
            && Self::parse_ip_link_alias(detail) == Some(alias.as_str())
    }

    async fn run_ip(args: &[&str]) -> Result<(), ChvError> {
        let out = Command::new("ip")
            .args(args)
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "ip".to_string(),
                source: e,
            })?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("File exists") || stderr.contains("already exists") {
                return Ok(());
            }
            return Err(ChvError::NetworkUnavailable {
                resource: "ip".to_string(),
                reason: format!("ip {} failed: {}", args.join(" "), stderr),
            });
        }
        Ok(())
    }

    async fn run_cmd_netns_output(
        namespace: &str,
        cmd: &str,
        args: &[&str],
    ) -> Result<std::process::Output, ChvError> {
        Command::new("ip")
            .args(["netns", "exec", namespace, cmd])
            .args(args)
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: cmd.to_string(),
                source: e,
            })
    }

    async fn bridge_exists(name: &str) -> bool {
        Command::new("ip")
            .args(["link", "show", "dev", name])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    async fn namespace_exists(name: &str) -> bool {
        std::path::Path::new("/var/run/netns").join(name).exists()
    }

    /// Extract the device name from one `ip link show master <bridge>` output line.
    ///
    /// Real-world line shapes (verified on iproute2 6.x):
    ///   355: vA@vB: <BROADCAST,MULTICAST,M-DOWN> ... master brsmp ...
    ///   388: tap-12ab: <BROADCAST,...> ... master brsmp ...
    ///
    /// Field 0 is the ifindex (`355:`), field 1 is `NAME@PEER:` — the actual
    /// interface name with an optional `@peer` suffix and a trailing colon.
    /// Parsing field 0 (the ifindex) instead would silently exclude every real
    /// member from the CHV-owned guard set (fail-open under br_netfilter).
    fn parse_ip_link_master_line(line: &str) -> Option<String> {
        // Only a `N:` ifindex header line introduces a device. Continuation
        // lines inside `ip link show master <br>` output (`link/ether ...`,
        // `altname ...`, `inet ...`) MUST be ignored: a token pulled from them
        // (e.g. `altname enp0s18` → `enp0s18`) could otherwise widen the
        // CHV-owned guard set to a real host interface on a later apply.
        let header = line.split_whitespace().next()?;
        let index_field = header.strip_suffix(':')?;
        if index_field.is_empty() || !index_field.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let name = line.split_whitespace().nth(1)?;
        let name = name.split(':').next()?; // drop trailing ':'
        let name = name.split('@').next()?; // drop veth @peer suffix
        if name.is_empty() {
            None
        } else {
            Some(name.to_string())
        }
    }

    /// Resolve the authoritative CHV-owned interface set for a topology bridge:
    /// the bridge itself plus any enslaved member devices (VM TAPs/veths).
    ///
    /// Fails closed when the topology-owned bridge does not exist, so CHV never
    /// guesses a host interface to scope firewall/NAT policy against (#227).
    async fn owned_ifaces_for_bridge(bridge_name: &str) -> Result<Vec<String>, ChvError> {
        if !Self::bridge_exists(bridge_name).await {
            return Err(ChvError::NotFound {
                resource: "bridge".to_string(),
                id: bridge_name.to_string(),
            });
        }
        let out = Command::new("ip")
            .args(["link", "show", "master", bridge_name])
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "ip".to_string(),
                source: e,
            })?;
        if !out.status.success() {
            return Err(ChvError::NetworkUnavailable {
                resource: "ip".to_string(),
                reason: format!("ip link show master {} failed", bridge_name),
            });
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut owned: Vec<String> = vec![bridge_name.to_string()];
        for line in stdout.lines() {
            if let Some(dev) = Self::parse_ip_link_master_line(line) {
                if !dev.is_empty() && dev != bridge_name {
                    owned.push(dev);
                }
            }
        }
        owned.sort();
        owned.dedup();
        Ok(owned)
    }

    fn tap_name_for_nic(nic_id: &str) -> String {
        // Linux interface names are limited to 15 bytes (IFNAMSIZ - 1).
        // Derive a stable compact tap name from the nic_id so very long IDs
        // (e.g. UUID-derived values) do not break `ip tuntap add`.
        let hash = chv_common::fnv1a_hash(nic_id);
        format!("tap-{:08x}", (hash & 0xffff_ffff) as u32)
    }

    /// Arguments for creating a persistent VM TAP. Pinned Cloud Hypervisor v53
    /// requires IFF_MULTI_QUEUE (`multi_queue`) iff net queue_pairs
    /// (`num_queues / 2`) > 1; a plain TAP is required when `queue_pairs <= 1`
    /// (including CH's default net `num_queues == 2`). Existing taps are
    /// reused as-is and cannot be upgraded/downgraded in place; an older plain
    /// tap must be deleted/recreated before a multiqueue CH cold boot.
    fn tap_create_args(tap_name: &str, multi_queue: bool) -> Vec<String> {
        let mut args = vec![
            "tuntap".to_string(),
            "add".to_string(),
            "dev".to_string(),
            tap_name.to_string(),
            "mode".to_string(),
            "tap".to_string(),
        ];
        if multi_queue {
            args.push("multi_queue".to_string());
        }
        args
    }

    /// Arguments for deleting an existing VM TAP. The kernel's TUNSETIFF
    /// delete ioctl requires the same `IFF_MULTI_QUEUE` flag the tap was
    /// created with; deleting a multiqueue tap without `multi_queue` (or a
    /// plain tap with it) fails with EINVAL and leaks the link.
    fn tap_delete_args(tap_name: &str, multi_queue: bool) -> Vec<String> {
        let mut args = vec![
            "tuntap".to_string(),
            "del".to_string(),
            "dev".to_string(),
            tap_name.to_string(),
            "mode".to_string(),
            "tap".to_string(),
        ];
        if multi_queue {
            args.push("multi_queue".to_string());
        }
        args
    }

    async fn run_tap_command(
        program: &str,
        args: Vec<String>,
    ) -> Result<TapCommandResult, ChvError> {
        let out = Command::new(program)
            .args(&args)
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: program.to_string(),
                source: e,
            })?;
        Ok(TapCommandResult {
            success: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    /// Detect the queue mode of an existing TAP from `ip -d -o link show`.
    /// `Ok(None)` is returned only when ip explicitly reports the device does
    /// not exist; every other query failure is an error so it is never
    /// mistaken for a successful detach or an absent tap.
    async fn query_tap_queue_mode_with_runner<F, Fut>(
        tap_name: &str,
        run: &mut F,
    ) -> Result<Option<TapQueueMode>, ChvError>
    where
        F: FnMut(Vec<String>) -> Fut,
        Fut: std::future::Future<Output = Result<TapCommandResult, ChvError>>,
    {
        let out = run(vec![
            "-d".to_string(),
            "-o".to_string(),
            "link".to_string(),
            "show".to_string(),
            "dev".to_string(),
            tap_name.to_string(),
        ])
        .await?;
        if out.success {
            return Ok(Some(if Self::parse_tap_multi_queue(&out.stdout) {
                TapQueueMode::MultiQueue
            } else {
                TapQueueMode::Plain
            }));
        }
        if Self::is_tap_absent_stderr(&out.stderr, tap_name) {
            return Ok(None);
        }
        Err(ChvError::NetworkUnavailable {
            resource: "ip".to_string(),
            reason: format!(
                "ip -d -o link show dev {tap_name} failed: {}",
                out.stderr.trim()
            ),
        })
    }

    #[cfg(test)]
    async fn query_tap_queue_mode_with_program(
        program: &str,
        tap_name: &str,
    ) -> Result<Option<TapQueueMode>, ChvError> {
        let mut run = |args: Vec<String>| async move { Self::run_tap_command(program, args).await };
        Self::query_tap_queue_mode_with_runner(tap_name, &mut run).await
    }

    /// Delete a VM TAP using the kernel-required queue flag, shared by normal
    /// NIC detach and attach-failure compensation.
    ///
    /// Already-absent taps are a successful no-op. If the TAP details cannot
    /// be queried (a race or unexpected `ip -d` failure), deletion is still
    /// attempted with bounded fallback: the alternate queue mode is tried only
    /// when the kernel rejects the first attempt with EINVAL. All other
    /// failures (permission errors, command failures, etc.) are returned
    /// fail-closed.
    async fn delete_tap(tap_name: &str) -> Result<(), ChvError> {
        Self::delete_tap_with_program("ip", tap_name).await
    }

    async fn delete_tap_once<F, Fut>(
        tap_name: &str,
        mode: TapQueueMode,
        run: &mut F,
    ) -> Result<TapDeleteAttempt, ChvError>
    where
        F: FnMut(Vec<String>) -> Fut,
        Fut: std::future::Future<Output = Result<TapCommandResult, ChvError>>,
    {
        let args = Self::tap_delete_args(tap_name, mode.is_multi_queue());
        let out = run(args).await?;
        if out.success || Self::is_tap_absent_stderr(&out.stderr, tap_name) {
            return Ok(TapDeleteAttempt::Deleted);
        }
        let reason = format!(
            "ip tuntap del dev {} mode tap{} failed: {}",
            tap_name,
            if mode.is_multi_queue() {
                " multi_queue"
            } else {
                ""
            },
            out.stderr.trim()
        );
        if Self::is_tap_invalid_argument_stderr(&out.stderr) {
            return Ok(TapDeleteAttempt::ModeMismatch(reason));
        }
        Err(ChvError::NetworkUnavailable {
            resource: "ip".to_string(),
            reason,
        })
    }

    async fn delete_tap_with_runner<F, Fut>(tap_name: &str, run: &mut F) -> Result<(), ChvError>
    where
        F: FnMut(Vec<String>) -> Fut,
        Fut: std::future::Future<Output = Result<TapCommandResult, ChvError>>,
    {
        let first_mode = match Self::query_tap_queue_mode_with_runner(tap_name, run).await {
            Ok(Some(mode)) => mode,
            Ok(None) => return Ok(()),
            Err(error) => {
                warn!(
                    tap = %tap_name,
                    error = %error,
                    "failed to query TAP queue mode; attempting bounded delete fallback"
                );
                TapQueueMode::Plain
            }
        };

        match Self::delete_tap_once(tap_name, first_mode, run).await? {
            TapDeleteAttempt::Deleted => Ok(()),
            TapDeleteAttempt::ModeMismatch(first_reason) => {
                warn!(
                    tap = %tap_name,
                    first_mode = ?first_mode,
                    "TAP delete rejected queue mode; retrying with alternate mode"
                );
                match Self::delete_tap_once(tap_name, first_mode.reversed(), run).await? {
                    TapDeleteAttempt::Deleted => Ok(()),
                    TapDeleteAttempt::ModeMismatch(second_reason) => {
                        Err(ChvError::NetworkUnavailable {
                            resource: "ip".to_string(),
                            reason: format!(
                                "{first_reason}; alternate-mode retry failed: {second_reason}"
                            ),
                        })
                    }
                }
            }
        }
    }

    async fn delete_tap_with_program(program: &str, tap_name: &str) -> Result<(), ChvError> {
        let mut run = |args: Vec<String>| async move { Self::run_tap_command(program, args).await };
        Self::delete_tap_with_runner(tap_name, &mut run).await
    }

    async fn run_nft(args: &[&str]) -> Result<(), ChvError> {
        let out = Command::new("nft")
            .args(args)
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "nft".to_string(),
                source: e,
            })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(ChvError::NetworkUnavailable {
                resource: "nft".to_string(),
                reason: format!("nft {} failed: {}", args.join(" "), stderr),
            });
        }
        Ok(())
    }

    async fn delete_rules_by_comment(
        table: &str,
        chain: &str,
        comment: &str,
    ) -> Result<(), ChvError> {
        let out = Command::new("nft")
            .args(["-a", "list", "chain", "inet", table, chain])
            .output()
            .await
            .map_err(|e| ChvError::Io {
                path: "nft".to_string(),
                source: e,
            })?;
        if !out.status.success() {
            return Ok(()); // chain may not exist
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let target = format!("comment \"{}\"", comment);
        for line in stdout.lines() {
            if line.contains(&target) {
                if let Some(idx) = line.rfind(" handle ") {
                    let handle = line[idx + 8..].split_whitespace().next().unwrap_or("");
                    if !handle.is_empty() {
                        Self::run_nft(&["delete", "rule", "inet", table, chain, "handle", handle])
                            .await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Combine the original attach failure with a compensation failure so the
    /// caller sees BOTH causes instead of losing the rollback failure to a
    /// log line. Common typed variants keep their error code by appending the
    /// rollback context to their reason/id; anything else falls back to an
    /// `Internal` message that still contains both errors.
    pub(crate) fn attach_failure_with_rollback(
        original: ChvError,
        rollback: &ChvError,
    ) -> ChvError {
        let suffix = format!("; rollback also failed: {rollback}");
        match original {
            ChvError::BadRequest { reason } => ChvError::BadRequest {
                reason: format!("{reason}{suffix}"),
            },
            ChvError::InvalidArgument { field, reason } => ChvError::InvalidArgument {
                field,
                reason: format!("{reason}{suffix}"),
            },
            ChvError::AlreadyExists { resource, id } => ChvError::AlreadyExists {
                resource,
                id: format!("{id}{suffix}"),
            },
            ChvError::Conflict { resource, id } => ChvError::Conflict {
                resource,
                id: format!("{id}{suffix}"),
            },
            ChvError::Precondition { code, reason } => ChvError::Precondition {
                code,
                reason: format!("{reason}{suffix}"),
            },
            ChvError::NetworkUnavailable { resource, reason } => ChvError::NetworkUnavailable {
                resource,
                reason: format!("{reason}{suffix}"),
            },
            ChvError::Internal { reason } => ChvError::Internal {
                reason: format!("{reason}{suffix}"),
            },
            other => ChvError::Internal {
                reason: format!("{other}{suffix}"),
            },
        }
    }

    /// Validate optional attach-time addressing at the nwd boundary using the
    /// shared canonical MAC/IPv4 helpers. Empty strings keep their documented
    /// legacy no-op meaning; any non-empty value must already be canonical
    /// (MACs may uppercase and normalize, surrounding whitespace is rejected).
    pub(crate) fn validate_attach_nic_fields(
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
    ) -> Result<(), ChvError> {
        if !mac_address.is_empty() {
            chv_common::canonical_mac_address(mac_address).map_err(|reason| {
                ChvError::InvalidArgument {
                    field: "mac_address".to_string(),
                    reason,
                }
            })?;
        }
        if !ip_address.is_empty() {
            chv_common::parse_canonical_ipv4_address(ip_address).map_err(|reason| {
                ChvError::InvalidArgument {
                    field: "ip_address".to_string(),
                    reason,
                }
            })?;
        }
        if !replace_mac_address.is_empty() {
            chv_common::canonical_mac_address(replace_mac_address).map_err(|reason| {
                ChvError::InvalidArgument {
                    field: "replace_mac_address".to_string(),
                    reason,
                }
            })?;
        }
        Ok(())
    }

    fn sanitize_id(id: &str) -> Result<String, ChvError> {
        // Delegate to the canonical safe-id contract shared across Core,
        // agent, control plane, and nwd: non-empty, <=128 ASCII bytes,
        // [A-Za-z0-9._-], never `.` or any `..` substring.
        chv_common::validate_safe_id(id).map_err(|reason| ChvError::InvalidArgument {
            field: "id".to_string(),
            reason: format!("id {id:?} {reason}"),
        })?;
        Ok(id.to_string())
    }

    fn sanitized_nft_table(network_id: &str) -> Result<String, ChvError> {
        let sanitized = Self::sanitize_id(network_id)?;
        Ok(format!("chv-{}", sanitized))
    }

    async fn run_nft_quiet(args: &[&str]) -> Result<(), ()> {
        match Command::new("nft").args(args).output().await {
            Ok(output) if !output.status.success() => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::debug!(args = ?args, stderr = %stderr, "nft command failed (non-fatal)");
                Ok(())
            }
            Err(e) => {
                tracing::debug!(args = ?args, error = %e, "nft command execution failed (non-fatal)");
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }

    async fn run_nft_idempotent(args: &[&str]) -> Result<(), ChvError> {
        match Self::run_nft(args).await {
            Ok(()) => Ok(()),
            Err(ChvError::NetworkUnavailable { reason, .. }) => {
                if reason.contains("File exists") || reason.contains("already exists") {
                    Ok(())
                } else {
                    Err(ChvError::NetworkUnavailable {
                        resource: "nft".to_string(),
                        reason,
                    })
                }
            }
            Err(e) => Err(e),
        }
    }

    fn derive_dhcp_range(cidr: &str) -> Result<(String, String, String), ChvError> {
        let (ip, prefix_str) = cidr
            .split_once('/')
            .ok_or_else(|| ChvError::InvalidArgument {
                field: "cidr".to_string(),
                reason: format!("invalid CIDR: {}", cidr),
            })?;
        let prefix: u8 = prefix_str.parse().map_err(|_| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid prefix in CIDR: {}", cidr),
        })?;

        if prefix == 0 || prefix > 30 {
            return Err(ChvError::InvalidArgument {
                field: "cidr".to_string(),
                reason: format!(
                    "prefix length /{} is not suitable for DHCP (must be 1-30)",
                    prefix
                ),
            });
        }

        let octets: Vec<&str> = ip.split('.').collect();
        if octets.len() != 4 {
            return Err(ChvError::InvalidArgument {
                field: "cidr".to_string(),
                reason: format!("invalid IP in CIDR: {}", cidr),
            });
        }

        let o0: u8 = octets[0].parse().map_err(|_| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid octet in IP: {}", cidr),
        })?;
        let o1: u8 = octets[1].parse().map_err(|_| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid octet in IP: {}", cidr),
        })?;
        let o2: u8 = octets[2].parse().map_err(|_| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid octet in IP: {}", cidr),
        })?;
        let o3: u8 = octets[3].parse().map_err(|_| ChvError::InvalidArgument {
            field: "cidr".to_string(),
            reason: format!("invalid octet in IP: {}", cidr),
        })?;

        let ip_u32 = u32::from_be_bytes([o0, o1, o2, o3]);
        let mask: u32 = !0u32 << (32 - prefix);
        let network = ip_u32 & mask;
        let broadcast = network | !mask;

        // Compute netmask string from prefix
        let netmask_bytes = mask.to_be_bytes();
        let netmask = format!(
            "{}.{}.{}.{}",
            netmask_bytes[0], netmask_bytes[1], netmask_bytes[2], netmask_bytes[3]
        );

        // DHCP range: skip the first few addresses (network + gateway) and last few (broadcast).
        // For large subnets (>100 hosts), use offset of 50 from each end.
        // For small subnets, start at network+2 (skip network and gateway) and end at broadcast-1.
        let host_count = broadcast - network;
        let offset_start = if host_count > 100 { 50 } else { 2 };
        let offset_end = if host_count > 100 { 50 } else { 1 };

        let range_start_u32 = network + offset_start;
        let range_end_u32 = broadcast - offset_end;

        if range_start_u32 >= range_end_u32 {
            return Err(ChvError::InvalidArgument {
                field: "cidr".to_string(),
                reason: format!(
                    "prefix length /{} results in too few addresses for a DHCP range",
                    prefix
                ),
            });
        }

        let start_bytes = range_start_u32.to_be_bytes();
        let end_bytes = range_end_u32.to_be_bytes();

        let range_start = format!(
            "{}.{}.{}.{}",
            start_bytes[0], start_bytes[1], start_bytes[2], start_bytes[3]
        );
        let range_end = format!(
            "{}.{}.{}.{}",
            end_bytes[0], end_bytes[1], end_bytes[2], end_bytes[3]
        );

        Ok((range_start, range_end, netmask))
    }

    async fn read_pid_file(pid_path: &std::path::Path) -> Option<i32> {
        let pid_str = tokio::fs::read_to_string(pid_path).await.ok()?;
        pid_str.trim().parse::<i32>().ok()
    }

    /// Whether the process with `pid` is alive (`kill -0` semantics).
    async fn process_alive(pid: i32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    /// Bounded wait for a signalled process to actually exit (m8 race):
    /// dnsmasq runs with `bind-interfaces`, so a replacement started
    /// while the old process still holds the listen address fails with
    /// NetworkUnavailable ("address already in use") — after the fabric
    /// re-apply already succeeded. Polls `is_alive` every
    /// [`DNSMASQ_EXIT_POLL_INTERVAL`] until it reports the process gone
    /// or `budget` elapses. Returns `true` when the process exited within
    /// the budget. The closure indirection keeps the wait logic
    /// unit-testable without a real process.
    async fn wait_for_process_exit<F, Fut>(mut is_alive: F, budget: Duration) -> bool
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            if !is_alive().await {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(DNSMASQ_EXIT_POLL_INTERVAL).await;
        }
    }

    #[cfg(test)]
    fn dnsmasq_args(
        conf_path: &std::path::Path,
        pid_path: &std::path::Path,
        lease_path: &std::path::Path,
    ) -> [String; 3] {
        [
            format!("--conf-file={}", conf_path.display()),
            format!("--pid-file={}", pid_path.display()),
            // dnsmasq's default lease path (/var/lib/misc) is outside the
            // nwd sandbox's writable roots; without this the daemon exits
            // with "cannot open or create lease file: Permission denied"
            // and DHCP is dead (rc.6 blocker B4).
            format!("--dhcp-leasefile={}", lease_path.display()),
        ]
    }

    /// Render the dnsmasq config for a topology ensure. DHCP option 26 always
    /// advertises the effective network MTU (unset/0 -> 1500; out-of-range
    /// values fail closed before any file is written).
    fn render_topology_dnsmasq_config(
        hosts_path: &std::path::Path,
        bridge_name: &str,
        cidr: &str,
        gateway_ip: &str,
        tenant_mtu: Option<u32>,
    ) -> Result<String, ChvError> {
        let (range_start, range_end, netmask) = Self::derive_dhcp_range(cidr)?;
        let effective_mtu = Self::effective_mtu_or_default(tenant_mtu)?;
        let mtu_option = format!("dhcp-option=26,{effective_mtu}\n");
        Ok(format!(
            "interface={}\nbind-interfaces\nport=0\ndhcp-range={},{},{},12h\ndhcp-option=3,{}\ndhcp-option=6,1.1.1.1\n{}dhcp-hostsfile={}\nexcept-interface=lo\nno-resolv\n",
            bridge_name,
            range_start,
            range_end,
            netmask,
            gateway_ip,
            mtu_option,
            hosts_path.display()
        ))
    }

    async fn start_dnsmasq(
        &self,
        network_id: &str,
        bridge_name: &str,
        cidr: &str,
        gateway_ip: &str,
        tenant_mtu: Option<u32>,
    ) -> Result<(), ChvError> {
        // Persistent (B9 follow-up): the reservations must survive the
        // RuntimeDirectory wipe on an nwd restart, or a restart silently
        // un-reserves the Core-assigned guest address.
        let hosts_path = self.dhcp.hosts_path(network_id);
        let config = Self::render_topology_dnsmasq_config(
            &hosts_path,
            bridge_name,
            cidr,
            gateway_ip,
            tenant_mtu,
        )?;
        // Serialize with DHCP/DNS scope + hosts mutations under the shared
        // per-network guard, write config atomically, and roll back conf/hosts
        // if dnsmasq fails to start.
        self.dhcp
            .start_dnsmasq_with_config(network_id, &config)
            .await
    }

    async fn signal_by_pid_file(pid_path: &std::path::Path, signal: &str) {
        let Ok(pid_str) = tokio::fs::read_to_string(pid_path).await else {
            return;
        };
        let _ = Command::new("kill")
            .args([signal, pid_str.trim()])
            .output()
            .await;
    }

    async fn stop_dnsmasq(&self, network_id: &str) {
        let pid_path = self.dhcp.pid_path(network_id);
        let conf_path = self.dhcp.conf_path(network_id);
        let lease_path = self.dhcp.lease_path(network_id);

        // SIGTERM, then a bounded wait for the process to actually exit
        // before the pid file is removed (m8 race): dnsmasq uses
        // bind-interfaces, so an immediate restart (the MTU re-assert
        // path) or a fast re-ensure after this delete would fail to bind
        // the listen address while the old process is still tearing down.
        let pid = Self::read_pid_file(&pid_path).await;
        Self::signal_by_pid_file(&pid_path, "-TERM").await;
        if let Some(pid) = pid {
            let exited =
                Self::wait_for_process_exit(|| Self::process_alive(pid), DNSMASQ_EXIT_TERM_BUDGET)
                    .await;
            if !exited {
                warn!(
                    network_id = %network_id,
                    pid,
                    "dnsmasq did not exit within the bounded wait after SIGTERM; sending SIGKILL"
                );
                // Accepted-risk: the pid is not re-validated against the
                // pid file (or via pidfd) before SIGKILL, so a pid reused
                // by an unrelated process inside the <=2s+250ms window
                // could take the kill. The window is bounded and the pid
                // was ours when read; harden with pidfd if this ever
                // bites in practice.
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .output()
                    .await;
                // One final brief wait so a fast re-ensure still finds
                // the listen address free in the common case.
                let _ = Self::wait_for_process_exit(
                    || Self::process_alive(pid),
                    DNSMASQ_EXIT_KILL_BUDGET,
                )
                .await;
            }
        }

        let _ = tokio::fs::remove_file(&pid_path).await;
        let _ = tokio::fs::remove_file(&conf_path).await;
        // The hostsfile is persistent state (see `dhcp::STATE_DIR`); topology
        // teardown removes it explicitly. An MTU re-assert restarts dnsmasq
        // through here and must keep the reservations.
        let _ = tokio::fs::remove_file(&lease_path).await;
    }

    async fn add_dhcp_host(
        &self,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
    ) -> Result<DhcpAttachUndo, ChvError> {
        let mac_address = mac_address.trim();
        let ip_address = ip_address.trim();
        if mac_address.is_empty() || ip_address.is_empty() {
            // Defense in depth: never turn a missing MAC/IP into a malformed
            // `,` / `mac,` dnsmasq hosts line (the BFF/runtime validate
            // non-empty addressing before calling nwd).
            tracing::warn!(
                network_id = %network_id,
                "skipping DHCP host reservation with empty MAC or IP address"
            );
        }
        // Same-port replace: release the previous MAC reservation (if it
        // differs) and upsert the new MAC/IP. Same-MAC new-IP updates the
        // existing reservation in place. Errors propagate so the attach
        // aborts and rolls back instead of silently serving a pool address.
        self.dhcp
            .attach_host(network_id, mac_address, ip_address, replace_mac_address)
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    network_id = %network_id,
                    error = %e,
                    "failed to persist DHCP host reservation"
                );
            })
    }

    /// Validate the protocol interpolated into nft argv. Shared by the
    /// expose path and restart replay so a hand-edited journal record cannot
    /// smuggle an arbitrary token into `nft`.
    fn validate_exposure_protocol(protocol: &str) -> Result<(), ChvError> {
        const ALLOWED_PROTOCOLS: &[&str] = &["tcp", "udp", "icmp", "sctp"];
        if !ALLOWED_PROTOCOLS.contains(&protocol) {
            return Err(ChvError::InvalidArgument {
                field: "protocol".to_string(),
                reason: format!(
                    "invalid protocol '{}': must be one of tcp, udp, icmp, sctp",
                    protocol
                ),
            });
        }
        Ok(())
    }

    /// Validate the target IP interpolated into nft argv. Shared by the
    /// expose path and restart replay for the same reason as
    /// [`Self::validate_exposure_protocol`].
    fn validate_exposure_target_ip(target_ip: &str) -> Result<(), ChvError> {
        if target_ip.parse::<std::net::IpAddr>().is_err() {
            return Err(ChvError::InvalidArgument {
                field: "target_ip".to_string(),
                reason: format!("invalid IP address: '{}'", target_ip),
            });
        }
        Ok(())
    }

    /// Install (idempotently replace) the DNAT rules for one service exposure.
    ///
    /// Deletes any prior rules carrying this exposure's comment marker, then
    /// re-adds the prerouting DNAT and the forward accept. The forward accept
    /// must be evaluated BEFORE the CHV guarded dispatch jumps (otherwise the
    /// flow enters `chv-policy-fwd` default-deny and is dropped), so it is
    /// INSERTED at the head of the forward chain.
    async fn install_exposure_rules(
        &self,
        network_id: &str,
        safe_exposure_id: &str,
        protocol: &str,
        external_port: u32,
        target_ip: &str,
        target_port: u32,
    ) -> Result<(), ChvError> {
        let table = Self::sanitized_nft_table(network_id)?;
        Self::run_nft_idempotent(&["add", "table", "inet", &table]).await?;
        Self::run_nft_idempotent(&[
            "add",
            "chain",
            "inet",
            &table,
            "prerouting",
            "{ type nat hook prerouting priority 0 ; policy accept ; }",
        ])
        .await?;
        Self::run_nft_idempotent(&[
            "add",
            "chain",
            "inet",
            &table,
            "forward",
            "{ type filter hook forward priority filter ; policy accept ; }",
        ])
        .await?;

        // Idempotent replace: drop any prior rules carrying this marker.
        Self::delete_rules_by_comment(&table, "prerouting", safe_exposure_id).await?;
        Self::delete_rules_by_comment(&table, "forward", safe_exposure_id).await?;

        // In an `inet` (dual-stack) table `dnat to` is ambiguous; nft requires
        // `dnat ip to` / `dnat ip6 to` with a bracketed IPv6-address:port, and
        // the forward-accept must use the matching `ip`/`ip6 daddr` expression.
        let (nft_family, dnat_target, daddr_expr) = match target_ip.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V6(_)) => (
                "ip6".to_string(),
                format!("[{}]:{}", target_ip, target_port),
                "ip6",
            ),
            _ => (
                "ip".to_string(),
                format!("{}:{}", target_ip, target_port),
                "ip",
            ),
        };

        // Install the forward accept BEFORE the prerouting DNAT so a failure
        // here cannot leave a half-applied DNAT rule that redirects traffic
        // into the still-default-deny forward path.
        Self::run_nft(&[
            "insert",
            "rule",
            "inet",
            &table,
            "forward",
            protocol,
            "dport",
            &target_port.to_string(),
            daddr_expr,
            "daddr",
            target_ip,
            "accept",
            "comment",
            &format!("\"{}\"", safe_exposure_id),
        ])
        .await?;
        Self::run_nft(&[
            "add",
            "rule",
            "inet",
            &table,
            "prerouting",
            // Never DNAT loopback. A full bind-interface source guard still
            // requires a declared uplink in the exposure API (tracked); the
            // filter hooks use the CHV-owned interface guards from the firewall
            // path, and any unrelated host port collision on the same host IP is
            // a documented residual limitation of the exposure feature.
            "iifname",
            "!=",
            "lo",
            protocol,
            "dport",
            &external_port.to_string(),
            "dnat",
            &nft_family,
            "to",
            &dnat_target,
            "comment",
            &format!("\"{}\"", safe_exposure_id),
        ])
        .await?;
        Ok(())
    }

    /// Re-assert all stored service exposures after a firewall apply that
    /// rebuilt the `forward` base chain (exposure forward-accept rules were
    /// destroyed by that rebuild). Idempotent per exposure.
    async fn reassert_exposures(&self, network_id: &str) -> Result<(), ChvError> {
        let recs: Vec<ExposureSpec> = self
            .exposures
            .get(network_id)
            .map(|e| e.iter().cloned().collect())
            .unwrap_or_default();
        for rec in &recs {
            self.install_exposure_rules(
                network_id,
                &rec.safe_exposure_id,
                &rec.protocol,
                rec.external_port,
                &rec.target_ip,
                rec.target_port,
            )
            .await?;
        }
        Ok(())
    }
    pub(crate) fn parse_ip_link_is_up(detail: &str) -> bool {
        let Some(header) = detail.lines().next() else {
            return false;
        };
        let Some((_, rest)) = header.split_once('<') else {
            return false;
        };
        let Some((flags, _)) = rest.split_once('>') else {
            return false;
        };
        flags.split(',').any(|flag| flag.trim() == "UP")
    }

    async fn snapshot_tap_state(name: &str) -> Result<TapLinkState, ChvError> {
        let detail = Self::link_detail(name).await?;
        Ok(TapLinkState {
            master: Self::parse_ip_link_master(&detail).map(str::to_string),
            mtu: Self::parse_ip_link_mtu(&detail),
            is_up: Self::parse_ip_link_is_up(&detail),
        })
    }

    fn next_tap_restore_action(detail: &str, prior: &TapLinkState) -> Option<TapRestoreAction> {
        if Self::parse_ip_link_master(detail) != prior.master.as_deref() {
            return Some(TapRestoreAction::Master(prior.master.clone()));
        }
        if let Some(mtu) = prior.mtu {
            if Self::parse_ip_link_mtu(detail) != Some(mtu) {
                return Some(TapRestoreAction::Mtu(mtu));
            }
        }
        if Self::parse_ip_link_is_up(detail) != prior.is_up {
            return Some(TapRestoreAction::Up(prior.is_up));
        }
        None
    }

    async fn restore_tap_state(&self, name: &str, prior: &TapLinkState) -> Result<(), ChvError> {
        // Re-read link state before EACH conditional restore: a master change
        // can alter MTU/up state, so decisions must not use the initial
        // snapshot taken before any command ran.
        loop {
            let detail = Self::link_detail(name).await?;
            let Some(action) = Self::next_tap_restore_action(&detail, prior) else {
                break;
            };
            match action {
                TapRestoreAction::Master(Some(master)) => {
                    Self::run_ip(&["link", "set", "dev", name, "master", &master]).await?
                }
                TapRestoreAction::Master(None) => {
                    Self::run_ip(&["link", "set", "dev", name, "nomaster"]).await?
                }
                TapRestoreAction::Mtu(mtu) => {
                    let mtu = mtu.to_string();
                    Self::run_ip(&["link", "set", "dev", name, "mtu", &mtu]).await?
                }
                TapRestoreAction::Up(is_up) => {
                    let state = if is_up { "up" } else { "down" };
                    Self::run_ip(&["link", "set", "dev", name, state]).await?;
                }
            }
        }
        Ok(())
    }

    /// Best-effort compensation for a failed NIC attach (either inside
    /// `attach_vm_nic` or later after an eBPF/policy failure): delete a tap
    /// this attach created, restore a pre-existing tap's old master/MTU/link
    /// state (never delete it), and revert the DHCP reservation transaction.
    async fn compensate_attach(
        &self,
        tap_name: &str,
        tap_created: bool,
        prior_tap: Option<&TapLinkState>,
        dhcp_undo: Option<&DhcpAttachUndo>,
    ) -> Result<(), ChvError> {
        let mut errors = Vec::new();
        if tap_created {
            if let Err(e) = Self::delete_tap(tap_name).await {
                errors.push(format!("delete created tap {tap_name} failed: {e}"));
            }
        } else if let Some(prior) = prior_tap {
            if let Err(e) = self.restore_tap_state(tap_name, prior).await {
                errors.push(format!("restore prior tap {tap_name} state failed: {e}"));
            }
        }
        if let Some(undo) = dhcp_undo {
            if let Err(e) = self.dhcp.revert_attach_host(undo).await {
                errors.push(format!("revert DHCP host reservation failed: {e}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(ChvError::Internal {
                reason: errors.join("; "),
            })
        }
    }
}

#[async_trait]
impl NetworkExecutor for LinuxExecutor {
    async fn ensure_topology(&self, spec: &TopologySpec) -> Result<TopologyApplyResult, ChvError> {
        let _guard = self.nft_lock.lock().await;
        info!(
            network_id = %spec.network_id,
            bridge = %spec.bridge_name,
            namespace = %spec.namespace_name,
            "ensuring topology"
        );

        // Fail closed on a fabric plan that cannot be realized (m6):
        // symmetric with the missing-plan error below — a plan with
        // vni == 0 or a non-VXLAN overlay type is never silently skipped,
        // which would desynchronize the datapath from the desired state.
        if spec.fabric.is_some() {
            if spec.vni == 0 {
                return Err(ChvError::InvalidArgument {
                    field: "vni".to_string(),
                    reason: format!(
                        "fabric plan present for network {} but vni is 0; \
                         a fabric overlay requires a nonzero VNI",
                        spec.network_id
                    ),
                });
            }
            if spec.overlay_type != OverlayType::OverlayVxlan as i32 {
                return Err(ChvError::InvalidArgument {
                    field: "overlay_type".to_string(),
                    reason: format!(
                        "fabric plan present for network {} but overlay_type is {} \
                         ({}), not OVERLAY_VXLAN ({})",
                        spec.network_id,
                        spec.overlay_type,
                        OverlayType::try_from(spec.overlay_type)
                            .map(|t| t.as_str_name())
                            .unwrap_or("unknown"),
                        OverlayType::OverlayVxlan as i32
                    ),
                });
            }
        }

        // E03 (ADR-032): access-mode VLAN identity. Overlay and access-mode
        // are mutually exclusive, and a tagged topology must never reach the
        // bridge before its uplink and tag have been validated on this host.
        let vlan_id = spec.vlan_id;
        let requested_mtu = Self::requested_topology_mtu(spec.mtu)?;
        let dhcp_mode = if spec.dhcp_mode.is_empty() {
            "chv"
        } else {
            spec.dhcp_mode.as_str()
        };
        // Defence in depth with the handler's cluster-DHCP refusal: a declared
        // shared segment must never get a CHV gateway/dnsmasq even if this
        // executor is driven without re-validation.
        let owns_gateway =
            dhcp_mode == "chv" && !spec.migratable && spec.l2_segment_id.trim().is_empty();
        let uplink = spec.uplink_iface.trim();
        let cluster_l2 = vlan_id.is_some()
            || spec.migratable
            || !spec.l2_segment_id.trim().is_empty()
            || !uplink.is_empty();
        if spec.fabric.is_some() && cluster_l2 {
            return Err(ChvError::InvalidArgument {
                field: "fabric".to_string(),
                reason: "a stretched-L2 fabric overlay and access-mode VLAN identity are \
                         mutually exclusive"
                    .to_string(),
            });
        }
        if let Some(vlan) = vlan_id {
            if !(1..=4094).contains(&vlan) {
                return Err(ChvError::InvalidArgument {
                    field: "vlan_id".to_string(),
                    reason: format!("vlan_id {vlan} is outside the valid range 1-4094"),
                });
            }
            if uplink.is_empty() {
                return Err(ChvError::Precondition {
                    code: "UPLINK_MISSING".to_string(),
                    reason: "a tagged network requires an uplink_iface".to_string(),
                });
            }
            Self::validate_vlan_uplink(uplink, requested_mtu, None).await?;
        } else if !uplink.is_empty() {
            // The untagged path may already have the uplink enslaved to this
            // network's bridge from a prior apply; that master is the only
            // allowed one.
            Self::validate_vlan_uplink(uplink, requested_mtu, Some(&spec.bridge_name)).await?;
        }

        // Bridge. Adopting a pre-existing derived-name link is only safe when
        // it really is a bridge owned by nobody else; refusing here keeps a
        // name collision from stamping CHV ownership onto (and later deleting)
        // an operator's unrelated device.
        let bridge_existed = Self::bridge_exists(&spec.bridge_name).await;
        if !bridge_existed {
            Self::run_ip(&["link", "add", &spec.bridge_name, "type", "bridge"]).await?;
        }
        // Ownership marker: created or adopted here, the bridge is CHV's.
        let alias = Self::bridge_alias(&spec.network_id);
        if bridge_existed {
            let detail = Self::link_detail(&spec.bridge_name).await?;
            if let Some((code, reason)) =
                Self::bridge_adoption_refusal(&detail, &spec.bridge_name, &spec.network_id)
            {
                return Err(ChvError::Precondition {
                    code: code.to_string(),
                    reason,
                });
            }
        }
        Self::run_ip(&["link", "set", &spec.bridge_name, "up"]).await?;
        Self::run_ip(&["link", "set", "dev", &spec.bridge_name, "alias", &alias]).await?;

        // Enforce the effective network MTU on the bridge for every topology
        // (plain tenant, access-mode, and fabric alike). Access-mode VLAN
        // subinterfaces and VM TAPs/fabric ports receive the same effective
        // MTU on their create/reassert paths.
        let bridge_mtu_args = link_mtu_args(&spec.bridge_name, requested_mtu);
        let bridge_mtu_refs: Vec<&str> = bridge_mtu_args.iter().map(String::as_str).collect();
        Self::run_ip(&bridge_mtu_refs).await?;
        let mut vlan_device_owned = false;
        if let Some(vlan) = vlan_id {
            let subinterface = Self::vlan_subinterface_name(uplink, vlan)?;
            vlan_device_owned =
                Self::ensure_vlan_subinterface(&subinterface, uplink, vlan, requested_mtu).await?;
            Self::enslave_exclusively(&subinterface, &spec.bridge_name).await?;
        } else if !uplink.is_empty() {
            // Untagged access network: the uplink carries the native VLAN and
            // is enslaved directly to the per-network bridge.
            Self::enslave_exclusively(uplink, &spec.bridge_name).await?;
        }

        // Assign the gateway IP to the bridge only when CHV owns L3/DHCP. A
        // migratable/external-DHCP network must use an external router
        // (ADR-032 §4); assigning CHV's gateway there would duplicate the
        // router's address across hosts.
        if owns_gateway && !spec.gateway_ip.is_empty() && !spec.subnet_cidr.is_empty() {
            let prefix = spec.subnet_cidr.split('/').nth(1).unwrap_or("24");
            if let Err(e) = Self::run_ip(&[
                "addr",
                "add",
                &format!("{}/{}", spec.gateway_ip, prefix),
                "dev",
                &spec.bridge_name,
            ])
            .await
            {
                let reason = e.to_string();
                if !reason.contains("File exists")
                    && !reason.contains("RTNETLINK answers: File exists")
                {
                    tracing::warn!(
                        bridge = %spec.bridge_name,
                        gateway = %spec.gateway_ip,
                        error = %e,
                        "failed to assign gateway IP to bridge"
                    );
                }
            }
        } else if !owns_gateway && !spec.gateway_ip.is_empty() && !spec.subnet_cidr.is_empty() {
            // Best-effort removal of a previously CHV-owned gateway when the
            // network moved to external/none DHCP. Absent is success.
            let prefix = spec.subnet_cidr.split('/').nth(1).unwrap_or("24");
            let _ = Self::run_ip(&[
                "addr",
                "del",
                &format!("{}/{}", spec.gateway_ip, prefix),
                "dev",
                &spec.bridge_name,
            ])
            .await;
        }

        // Stretched-L2 fabric (ADR-021): realize the fabric plan BEFORE
        // dnsmasq starts so the DHCP scope can advertise the authoritative
        // tenant MTU (option 26) computed from the applied plan. Replaces
        // the legacy nolearning VXLAN branch, which was inert (vtep_ip was
        // never configured and the executor failed closed).
        let mut tenant_mtu = None;
        let mut fabric_plan_generation = None;
        let mut binding_generation = None;
        if spec.vni > 0 && spec.overlay_type == OverlayType::OverlayVxlan as i32 {
            let fabric_plan = spec
                .fabric
                .as_ref()
                .ok_or_else(|| ChvError::InvalidArgument {
                    field: "fabric".to_string(),
                    reason: "VXLAN overlay requires a fabric plan".to_string(),
                })?;
            let applied = self
                .apply_fabric_overlay(&spec.network_id, spec.vni, fabric_plan, &spec.bridge_name)
                .await?;
            info!(
                network_id = %spec.network_id,
                vni = spec.vni,
                tenant_mtu = applied.tenant_mtu,
                consumer_veth = %applied.consumer_veth,
                created_fabric = applied.report.created_fabric,
                created_network = applied.report.created_network,
                "fabric overlay applied"
            );
            tenant_mtu = Some(applied.tenant_mtu);
            fabric_plan_generation = Some(applied.plan_generation);
            binding_generation = Some(applied.binding_generation);
        }

        // Start dnsmasq for DHCP only when CHV owns L3. An external/none DHCP
        // cluster network must never get a CHV dnsmasq child (ADR-032 §5):
        // two hosts on one L2 would hand out conflicting leases.
        if owns_gateway && !spec.subnet_cidr.is_empty() && !spec.gateway_ip.is_empty() {
            let dhcp_mtu = Some(tenant_mtu.unwrap_or(requested_mtu));
            self.start_dnsmasq(
                &spec.network_id,
                &spec.bridge_name,
                &spec.subnet_cidr,
                &spec.gateway_ip,
                dhcp_mtu,
            )
            .await?;
        } else {
            // Moving to external/none DHCP or a migratable network must also
            // stop a CHV dnsmasq left over from the previous intent: leaving
            // it running would keep handing out leases on a shared L2.
            // Idempotent when nothing is running.
            self.stop_dnsmasq(&spec.network_id).await;
        }

        // Namespace
        if !Self::namespace_exists(&spec.namespace_name).await {
            Self::run_ip(&["netns", "add", &spec.namespace_name]).await?;
        }

        let _ = Self::run_nft_quiet(&["add", "table", "inet", &format!("chv-{}", spec.network_id)])
            .await;

        Ok(TopologyApplyResult {
            namespace_handle: spec.namespace_name.clone(),
            bridge_handle: spec.bridge_name.clone(),
            tenant_mtu,
            fabric_plan_generation,
            binding_generation,
            vlan_device_owned,
        })
    }

    async fn delete_topology(
        &self,
        network_id: &str,
        state: &crate::state::TopologyState,
    ) -> Result<DeleteOutcome, ChvError> {
        let _guard = self.nft_lock.lock().await;
        info!(
            network_id = %network_id,
            bridge = %state.bridge_name,
            namespace = %state.namespace_name,
            "deleting topology"
        );

        // Fabric teardown runs FIRST, in reverse dependency order: the local
        // tenant bridge enslaves the fabric's consumer veth, so the fabric
        // network objects must be removed before local teardown. The shared
        // fabric and the WireGuard key survive (ADR-021 §4).
        //
        // Teardown is fail-open for the fabric half only (m5): a persistent
        // fabric error — or a fabric provider disabled in configuration
        // after the overlay was applied — must not block dnsmasq/netns/
        // bridge/nft cleanup forever. The residue stays visible via the
        // provider's durable ownership journal, and the apply path remains
        // fail-closed. The fabric-half outcome is reported through
        // `DeleteOutcome` so the handler can count the remove metric
        // truthfully (n11) instead of proxying it from this aggregate
        // result.
        let mut fabric_removed = None;
        if state.fabric_plan_generation.is_some() {
            match self.fabric.as_ref() {
                None => {
                    warn!(
                        network_id = %network_id,
                        "fabric provider disabled in nwd configuration; skipping fabric \
                         teardown (residue remains visible via the provider ownership journal)"
                    );
                }
                Some(fabric) => match fabric.remove_network(network_id).await {
                    Ok(()) => fabric_removed = Some(Ok(())),
                    Err(e) => {
                        warn!(
                            network_id = %network_id,
                            error = %e,
                            "fabric overlay removal failed; continuing local topology \
                             teardown (fail-open for teardown only — apply stays fail-closed)"
                        );
                        fabric_removed = Some(Err(e));
                    }
                },
            }
        }

        self.stop_dnsmasq(network_id).await;
        // Topology teardown also drops the persisted DHCP reservations; a
        // re-created network must not inherit the old MAC→IP map. A failed
        // unlink leaves durable residue, so the delete fails closed and the
        // idempotent retry clears it (the journal entry is still present).
        self.dhcp.remove_hosts(network_id).await?;

        if Self::namespace_exists(&state.namespace_name).await {
            if let Err(e) = Self::run_ip(&["netns", "del", &state.namespace_name]).await {
                warn!(error = %e, "failed to delete namespace");
            }
        }

        if Self::bridge_exists(&state.bridge_name).await {
            match Self::link_detail(&state.bridge_name).await {
                Ok(detail) if Self::bridge_owned_by_network(&detail, network_id) => {
                    if let Err(e) = Self::run_ip(&["link", "del", "dev", &state.bridge_name]).await
                    {
                        warn!(error = %e, "failed to delete bridge");
                    }
                }
                Ok(_) => warn!(
                    bridge = %state.bridge_name,
                    "refusing to delete a bridge without this network's CHV ownership alias"
                ),
                Err(e) => warn!(
                    bridge = %state.bridge_name,
                    error = %e,
                    "could not verify bridge ownership; leaving it in place"
                ),
            }
        }

        // E03: remove the access-mode subinterface after the bridge releases
        // it. Only an interface CHV actually created is deleted: a
        // pre-existing operator device that nwd validated and reused is not
        // CHV's to remove (ADR-032 §5.6).
        if let (Some(uplink), Some(vlan)) = (state.l2.uplink_iface.as_deref(), state.l2.vlan_id) {
            if state.l2.vlan_device_owned {
                if let Ok(subinterface) = Self::vlan_subinterface_name(uplink, vlan) {
                    if Self::link_exists(&subinterface).await {
                        if let Err(e) = Self::run_ip(&["link", "del", "dev", &subinterface]).await {
                            warn!(
                                subinterface = %subinterface,
                                error = %e,
                                "failed to delete VLAN subinterface"
                            );
                        }
                    }
                }
            } else if let Ok(subinterface) = Self::vlan_subinterface_name(uplink, vlan) {
                info!(
                    subinterface = %subinterface,
                    "preserving VLAN subinterface nwd did not create (operator-owned)"
                );
            }
        }

        if let Ok(table) = Self::sanitized_nft_table(network_id) {
            let _ = Self::run_nft_quiet(&["delete", "table", "inet", &table]).await;
        }
        // Drop remembered service exposures AND the durable journal entry.
        // Leaving the journal behind would resurrect this deleted network's
        // DNAT on the next nwd restart. A journal failure fails the delete
        // closed (the idempotent retry clears it).
        self.forget_exposures(network_id).await?;

        Ok(DeleteOutcome { fabric_removed })
    }

    async fn delete_local_topology_by_derived_names(
        &self,
        network_id: &str,
        fallback_l2: Option<&crate::state::TopologyL2>,
    ) {
        // Same local teardown as `delete_topology`, with every name DERIVED
        // from `network_id` because no TopologyState row survives the nwd
        // restart that got us here: namespace `ns-{network_id}` (the
        // executor's own convention, see `attach_vm_nic`), bridge via the
        // shared `bridge_name_for_network` (the same formula the agent
        // used when it ensured the topology), dnsmasq and the nft table
        // already keyed by `network_id`. `fallback_l2` is the journaled
        // access-mode identity the handler loads when available, so a
        // journal-backed delete can still remove the VLAN subinterface CHV
        // created; without it only the deterministic names are touched.
        // Existence-gated and warn-only: a network that never materialized
        // on this node is a no-op, and a teardown failure is residue
        // (loud), never an outage. The nft lock mirrors the state-row path
        // so a concurrent firewall apply cannot race the table delete.
        let _guard = self.nft_lock.lock().await;
        info!(
            network_id = %network_id,
            "deleting topology by derived names (no in-memory state row)"
        );

        self.stop_dnsmasq(network_id).await;
        // Derived-names teardown is warn-only by contract (no state row is
        // evidence about what exists), but residue stays visible.
        if let Err(e) = self.dhcp.remove_hosts(network_id).await {
            warn!(
                network_id,
                error = %e,
                "derived-names teardown: failed to remove persisted DHCP reservations"
            );
        }

        let namespace_name = format!("ns-{network_id}");
        if Self::namespace_exists(&namespace_name).await {
            if let Err(e) = Self::run_ip(&["netns", "del", &namespace_name]).await {
                warn!(network_id, error = %e, "derived-names teardown: failed to delete namespace");
            }
        }

        let bridge_name = chv_common::bridge_name_for_network(network_id);
        if Self::bridge_exists(&bridge_name).await {
            match Self::link_detail(&bridge_name).await {
                Ok(detail) if Self::bridge_owned_by_network(&detail, network_id) => {
                    if let Err(e) = Self::run_ip(&["link", "del", "dev", &bridge_name]).await {
                        warn!(
                            network_id,
                            error = %e,
                            "derived-names teardown: failed to delete bridge"
                        );
                    }
                }
                Ok(_) => warn!(
                    network_id,
                    bridge = %bridge_name,
                    "derived-names teardown: bridge has no CHV ownership alias; leaving it in \
                     place rather than deleting an operator device"
                ),
                Err(e) => warn!(
                    network_id,
                    bridge = %bridge_name,
                    error = %e,
                    "derived-names teardown: could not verify bridge ownership; leaving it"
                ),
            }
        }

        // A journaled access-mode topology carries the L2 identity and the
        // ownership bit even when the in-memory state row is gone. Delete the
        // derived subinterface only when nwd created it.
        if let Some(l2) = fallback_l2 {
            if l2.vlan_device_owned {
                if let (Some(uplink), Some(vlan)) = (l2.uplink_iface.as_deref(), l2.vlan_id) {
                    if let Ok(subinterface) = Self::vlan_subinterface_name(uplink, vlan) {
                        if Self::link_exists(&subinterface).await {
                            if let Err(e) =
                                Self::run_ip(&["link", "del", "dev", &subinterface]).await
                            {
                                warn!(
                                    network_id,
                                    subinterface = %subinterface,
                                    error = %e,
                                    "derived-names teardown: failed to delete VLAN subinterface"
                                );
                            }
                        }
                    }
                }
            }
        }

        if let Ok(table) = Self::sanitized_nft_table(network_id) {
            let _ = Self::run_nft_quiet(&["delete", "table", "inet", &table]).await;
        }
        // Clear the durable exposure journal too: this path exists precisely
        // after a restart lost the in-memory row, so a surviving journal entry
        // is the residue that would recreate orphan DNAT. Warn-only here to
        // match this path's contract; the handler's fail-closed
        // `forget_exposures` call surfaces a failure to the caller.
        if let Err(e) = self.forget_exposures(network_id).await {
            warn!(
                network_id,
                error = %e,
                "derived-names teardown: failed to clear durable exposure journal"
            );
        }
    }

    async fn health(
        &self,
        _network_id: &str,
        state: &crate::state::TopologyState,
    ) -> Result<String, ChvError> {
        let bridge_ok = Self::bridge_exists(&state.bridge_name).await;
        let ns_ok = Self::namespace_exists(&state.namespace_name).await;
        let mut vlan_ok = true;
        let mut vlan_reason = String::new();
        if let (Some(uplink), Some(vlan)) = (state.l2.uplink_iface.as_deref(), state.l2.vlan_id) {
            vlan_ok = false;
            if let Ok(subinterface) = Self::vlan_subinterface_name(uplink, vlan) {
                match Self::link_detail(&subinterface).await {
                    Ok(detail) => match Self::parse_ip_link_vlan_id(&detail) {
                        Some(actual) if actual == vlan => vlan_ok = true,
                        Some(actual) => {
                            vlan_reason = format!("VLAN tag drift: expected {vlan}, found {actual}")
                        }
                        None => vlan_reason = format!("{subinterface} is not a VLAN subinterface"),
                    },
                    Err(_) => vlan_reason = format!("missing subinterface {subinterface}"),
                }
            }
        } else if let Some(uplink) = state.l2.uplink_iface.as_deref() {
            // Untagged access network: the physical uplink must stay enslaved
            // to the per-network bridge.
            vlan_ok = match Self::link_detail(uplink).await {
                Ok(detail) => Self::parse_ip_link_master(&detail)
                    .is_some_and(|master| master == state.bridge_name),
                Err(_) => false,
            };
            if !vlan_ok {
                vlan_reason = format!("uplink {uplink} is not enslaved to {}", state.bridge_name);
            }
        }

        if bridge_ok && ns_ok && vlan_ok {
            return Ok("healthy".to_string());
        }

        let mut missing = Vec::new();
        if !bridge_ok {
            missing.push("bridge".to_string());
        }
        if !ns_ok {
            missing.push("namespace".to_string());
        }
        if !vlan_ok {
            missing.push(if vlan_reason.is_empty() {
                "vlan".to_string()
            } else {
                vlan_reason
            });
        }
        Ok(format!("degraded: missing {}", missing.join(", ")))
    }

    async fn attach_vm_nic(
        &self,
        network_id: &str,
        nic_id: &str,
        _vm_id: &str,
        bridge_name: &str,
        tenant_mtu: Option<u32>,
        mac_address: &str,
        ip_address: &str,
        replace_mac_address: &str,
        multi_queue: bool,
    ) -> Result<AttachVmNicOutcome, ChvError> {
        Self::validate_attach_nic_fields(mac_address, ip_address, replace_mac_address)?;
        let effective_mtu = Self::effective_mtu_or_default(tenant_mtu)?;
        let tap_name = Self::tap_name_for_nic(nic_id);

        // Track whether this attach created the tap or reused an existing
        // same-port tap (replace). A reused tap is never deleted on rollback;
        // its previous bridge/MTU/link state is restored instead.
        let tap_exists = Self::link_exists(&tap_name).await;
        let prior_tap = if tap_exists {
            Some(Self::snapshot_tap_state(&tap_name).await?)
        } else {
            None
        };
        let mut created_tap = false;
        let mut dhcp_undo: Option<DhcpAttachUndo> = None;

        let attach_result: Result<(), ChvError> = async {
            if !tap_exists {
                // Existing taps are reused as-is for same-port replace; a tap
                // created by an older nwd without `multi_queue` cannot be
                // upgraded in place and must be deleted/recreated before a
                // multiqueue CH cold boot.
                let create_args = Self::tap_create_args(&tap_name, multi_queue);
                let create_refs: Vec<&str> = create_args.iter().map(String::as_str).collect();
                Self::run_ip(&create_refs).await?;
                created_tap = true;
            }
            // Fail closed when an existing tap is enslaved to a different bridge:
            // silently reparenting would attach the guest to another network's L2.
            Self::enslave_exclusively(&tap_name, bridge_name).await?;
            Self::run_ip(&["link", "set", "dev", &tap_name, "up"]).await?;

            // Carry the effective network MTU onto the TAP for every
            // topology (plain tenant, access-mode, and fabric-backed) so the
            // guest NIC frames at the same MTU as the bridge/VLAN/uplink.
            let tap_mtu_args = link_mtu_args(&tap_name, effective_mtu);
            let tap_mtu_refs: Vec<&str> = tap_mtu_args.iter().map(String::as_str).collect();
            Self::run_ip(&tap_mtu_refs).await?;

            dhcp_undo = Some(
                self.add_dhcp_host(network_id, mac_address, ip_address, replace_mac_address)
                    .await?,
            );
            Ok(())
        }
        .await;

        if let Err(error) = attach_result {
            if let Err(rollback_error) = self
                .compensate_attach(
                    &tap_name,
                    created_tap,
                    prior_tap.as_ref(),
                    dhcp_undo.as_ref(),
                )
                .await
            {
                tracing::error!(
                    network_id = %network_id,
                    nic_id = %nic_id,
                    tap = %tap_name,
                    error = %rollback_error,
                    "failed to compensate partially attached VM NIC"
                );
                return Err(Self::attach_failure_with_rollback(error, &rollback_error));
            }
            return Err(error);
        }

        info!(network_id = %network_id, nic_id = %nic_id, tap = %tap_name, "attached VM NIC");

        Ok(AttachVmNicOutcome {
            namespace_handle: format!("ns-{}", network_id),
            tap_handle: tap_name,
            tap_created: created_tap,
            prior_tap,
            dhcp_undo,
        })
    }

    async fn rollback_attach_vm_nic(
        &self,
        _nic_id: &str,
        outcome: &AttachVmNicOutcome,
        _ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        self.compensate_attach(
            &outcome.tap_handle,
            outcome.tap_created,
            outcome.prior_tap.as_ref(),
            outcome.dhcp_undo.as_ref(),
        )
        .await
    }

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        ownership: chv_common::AttachmentOwnership,
    ) -> Result<(), ChvError> {
        if ownership.vm_id.is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "vm_id".to_string(),
                reason: "missing vm_id for detach".to_string(),
            });
        }
        let tap_handle = Self::tap_name_for_nic(nic_id);
        Self::delete_tap(&tap_handle).await?;
        info!(tap = %tap_handle, "detached VM NIC");
        Ok(())
    }

    async fn set_firewall_policy(
        &self,
        network_id: &str,
        _policy_version: &str,
        policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError> {
        let _guard = self.nft_lock.lock().await;
        let table = Self::sanitized_nft_table(network_id)?;
        let owned = Self::owned_ifaces_for_bridge(bridge_name)
            .await
            .inspect_err(|_e| {
                metrics::counter!(NWD_NFT_ERRORS_TOTAL, "operation" => "owned_ifaces_for_bridge")
                    .increment(1);
            })?;
        crate::firewall::apply_firewall_rules(&table, &owned, policy_json)
            .await
            .inspect_err(|_e| {
                metrics::counter!(NWD_NFT_ERRORS_TOTAL, "operation" => "apply_firewall")
                    .increment(1);
            })?;
        // The firewall apply rebuilds the `forward` base chain, destroying any
        // service-exposure forward-accept rules; re-assert them inside the
        // CHV boundary so exposed flows are not silently dropped (#227 S3).
        self.reassert_exposures(network_id).await.inspect_err(|_e| {
            metrics::counter!(NWD_NFT_ERRORS_TOTAL, "operation" => "reassert_exposures")
                .increment(1);
        })
    }

    async fn set_nat_policy(
        &self,
        network_id: &str,
        _policy_version: &str,
        policy_json: &[u8],
        bridge_name: &str,
    ) -> Result<(), ChvError> {
        let _guard = self.nft_lock.lock().await;
        let table = Self::sanitized_nft_table(network_id)?;
        let owned = Self::owned_ifaces_for_bridge(bridge_name)
            .await
            .inspect_err(|_e| {
                metrics::counter!(NWD_NFT_ERRORS_TOTAL, "operation" => "owned_ifaces_for_bridge")
                    .increment(1);
            })?;
        crate::firewall::apply_nat_rules(&table, &owned, policy_json)
            .await
            .inspect_err(|_e| {
                metrics::counter!(NWD_NFT_ERRORS_TOTAL, "operation" => "apply_nat").increment(1);
            })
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
        self.dhcp
            .ensure_dhcp_scope(network_id, cidr, range_start, range_end, dns_servers, mtu)
            .await
            .inspect_err(|_e| {
                metrics::counter!(NWD_DHCP_ERRORS_TOTAL, "operation" => "ensure_scope")
                    .increment(1);
            })
    }

    async fn ensure_dns_scope(
        &self,
        network_id: &str,
        forwarders: &[&str],
        static_records: &std::collections::HashMap<String, String>,
    ) -> Result<(), ChvError> {
        crate::dns::ensure_dns_scope(&self.dhcp, network_id, forwarders, static_records).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn expose_service(
        &self,
        network_id: &str,
        exposure_id: &str,
        protocol: &str,
        external_port: u32,
        target_ip: &str,
        target_port: u32,
        _mode: &str,
    ) -> Result<(), ChvError> {
        // Serialize with firewall/NAT applies and topology teardown so a
        // concurrent policy apply cannot flush this exposure's accept rule
        // mid-install.
        let _guard = self.nft_lock.lock().await;
        // Validate protocol/target_ip to prevent command injection. The same
        // validation is re-applied on restart replay (mirror in
        // `recover_exposures`) because the journal is a file on disk.
        Self::validate_exposure_protocol(protocol)?;
        Self::validate_exposure_target_ip(target_ip)?;

        let safe_exposure_id = Self::sanitize_id(exposure_id)?;
        self.install_exposure_rules(
            network_id,
            &safe_exposure_id,
            protocol,
            external_port,
            target_ip,
            target_port,
        )
        .await?;
        // Record so the exposure can be re-asserted after a firewall apply
        // rebuilds the forward base chain, then journal the applied set.
        self.record_exposure(
            network_id,
            ExposureSpec {
                safe_exposure_id: safe_exposure_id.clone(),
                protocol: protocol.to_string(),
                external_port,
                target_ip: target_ip.to_string(),
                target_port,
            },
        )
        .await?;
        info!(network_id = %network_id, exposure_id = %exposure_id, "service exposed via DNAT");
        Ok(())
    }

    async fn withdraw_service_exposure(
        &self,
        network_id: &str,
        exposure_id: &str,
    ) -> Result<(), ChvError> {
        let _guard = self.nft_lock.lock().await;
        let table = Self::sanitized_nft_table(network_id)?;
        let safe_exposure_id = Self::sanitize_id(exposure_id)?;
        Self::delete_rules_by_comment(&table, "prerouting", &safe_exposure_id).await?;
        Self::delete_rules_by_comment(&table, "forward", &safe_exposure_id).await?;
        self.forget_exposure(network_id, &safe_exposure_id).await?;
        info!(network_id = %network_id, exposure_id = %exposure_id, "service exposure withdrawn");
        Ok(())
    }

    async fn forget_exposures(&self, network_id: &str) -> Result<(), ChvError> {
        self.exposures.remove(network_id);
        // The network is gone, so clear the whole journal entry. Do NOT go
        // through the merge path: the now-empty in-memory set merged with the
        // file would retain every other record (including replay-skipped ones)
        // and resurrect the deleted network's DNAT on the next restart.
        let Some(store) = self.exposure_store.as_ref() else {
            return Ok(());
        };
        store.remove(network_id).await
    }

    async fn recover_exposures(
        &self,
        recoverable: &std::collections::HashSet<String>,
    ) -> Result<(), ChvError> {
        let Some(store) = self.exposure_store.as_ref() else {
            return Ok(());
        };
        // Hold the nft lock for the whole replay: recovery races nothing at
        // startup today (it runs before the socket is bound), but the
        // idempotent delete-then-install per exposure must not interleave with
        // any other table mutation if a future caller replays later.
        let _guard = self.nft_lock.lock().await;
        let entries = store.load_all().await?;
        if entries.is_empty() {
            return Ok(());
        }
        info!(
            count = entries.len(),
            dir = %store.dir().display(),
            "recovering journaled service exposures"
        );

        for (network_id, stored) in entries {
            // Only replay onto a topology this process actually recovered.
            // Fabric-backed networks are deliberately absent from
            // `recoverable` (their topology lives in the provider's journal,
            // not ours); replaying their DNAT here would create an orphan nft
            // table pointing at a bridge/VXLAN that was not restored. A stale
            // entry for a deleted network is skipped for the same reason.
            //
            // The journal entry is intentionally NOT deleted: a transient
            // topology recovery failure would otherwise permanently drop the
            // published port. The next start retries it with a loud metric.
            if !recoverable.contains(&network_id) {
                metrics::counter!(
                    NWD_EXPOSURE_REPLAY_SKIPPED_TOTAL,
                    "reason" => "no_recovered_topology"
                )
                .increment(1);
                warn!(
                    network_id = %network_id,
                    reason = "no recovered topology (deleted or fabric-backed); not replaying journaled DNAT",
                    "skipping journaled service exposure"
                );
                continue;
            }
            for exposure in stored.exposures {
                // Journal entries are written after validation, but re-sanitize
                // on replay: the id is interpolated into an nft comment and the
                // protocol/target IP into nft argv. A hand-edited or corrupt
                // entry must fail closed, never reach nft.
                let safe_exposure_id = match Self::sanitize_id(&exposure.safe_exposure_id) {
                    Ok(id) => id,
                    Err(e) => {
                        metrics::counter!(
                            NWD_EXPOSURE_REPLAY_SKIPPED_TOTAL,
                            "reason" => "invalid_record"
                        )
                        .increment(1);
                        warn!(
                            network_id = %network_id,
                            exposure_id = %exposure.safe_exposure_id,
                            error = %e,
                            "refusing to recover journaled exposure with an unsafe id"
                        );
                        continue;
                    }
                };
                if let Err(e) = Self::validate_exposure_protocol(&exposure.protocol) {
                    metrics::counter!(
                        NWD_EXPOSURE_REPLAY_SKIPPED_TOTAL,
                        "reason" => "invalid_record"
                    )
                    .increment(1);
                    warn!(
                        network_id = %network_id,
                        exposure_id = %safe_exposure_id,
                        protocol = %exposure.protocol,
                        error = %e,
                        "refusing to recover journaled exposure with an invalid protocol"
                    );
                    continue;
                }
                if let Err(e) = Self::validate_exposure_target_ip(&exposure.target_ip) {
                    metrics::counter!(
                        NWD_EXPOSURE_REPLAY_SKIPPED_TOTAL,
                        "reason" => "invalid_record"
                    )
                    .increment(1);
                    warn!(
                        network_id = %network_id,
                        exposure_id = %safe_exposure_id,
                        target_ip = %exposure.target_ip,
                        error = %e,
                        "refusing to recover journaled exposure with an invalid target IP"
                    );
                    continue;
                }
                match self
                    .install_exposure_rules(
                        &network_id,
                        &safe_exposure_id,
                        &exposure.protocol,
                        exposure.external_port,
                        &exposure.target_ip,
                        exposure.target_port,
                    )
                    .await
                {
                    Ok(()) => {
                        self.exposures
                            .entry(network_id.clone())
                            .or_default()
                            .retain(|r| r.safe_exposure_id != safe_exposure_id);
                        self.exposures
                            .entry(network_id.clone())
                            .or_default()
                            .push(ExposureSpec {
                                safe_exposure_id: safe_exposure_id.clone(),
                                protocol: exposure.protocol,
                                external_port: exposure.external_port,
                                target_ip: exposure.target_ip,
                                target_port: exposure.target_port,
                            });
                        info!(
                            network_id = %network_id,
                            exposure_id = %safe_exposure_id,
                            "recovered journaled service exposure"
                        );
                    }
                    Err(e) => {
                        // A stale entry (for example, its network was deleted
                        // before the journal entry was cleaned) must not take
                        // down every network. Log loudly and keep serving; the
                        // metric makes the missing re-assertion observable.
                        metrics::counter!(NWD_NFT_ERRORS_TOTAL, "operation" => "recover_exposure")
                            .increment(1);
                        warn!(
                            network_id = %network_id,
                            exposure_id = %safe_exposure_id,
                            error = %e,
                            "failed to recover journaled service exposure; published port is not re-asserted"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    // --- Gratuitous ARP (ADR-021: flushes stale MAC/ARP caches after a
    // migration; the fabric's kernel MAC learning repopulates them) ---

    async fn send_gratuitous_arp(
        &self,
        namespace: &str,
        bridge_name: &str,
        vm_ip: &str,
    ) -> Result<(), ChvError> {
        let out = Self::run_cmd_netns_output(
            namespace,
            "arping",
            &["-U", "-c", "3", "-I", bridge_name, vm_ip],
        )
        .await?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(namespace = %namespace, vm_ip = %vm_ip, error = %stderr, "gratuitous ARP failed");
        }
        Ok(())
    }

    // --- Stretched-L2 fabric implementations (ADR-021) ---

    async fn apply_fabric_overlay(
        &self,
        network_id: &str,
        vni: u32,
        plan: &FabricPlan,
        bridge_name: &str,
    ) -> Result<AppliedFabric, ChvError> {
        let fabric = self.fabric_handle()?;
        let applied = fabric.apply(network_id, vni, plan).await?;
        // Graft the fabric consumer veth into the tenant bridge and carry
        // the tenant MTU onto the bridge. Any failure here is surfaced as
        // NetworkUnavailable by run_ip (fail closed); an out-of-range applied
        // MTU fails closed before any host link command.
        let applied_mtu = Self::effective_mtu_or_default(Some(applied.tenant_mtu))?;
        for args in Self::fabric_attach_commands(&applied.consumer_veth, bridge_name, applied_mtu) {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            Self::run_ip(&refs).await?;
        }
        Ok(applied)
    }

    async fn remove_fabric_overlay(&self, network_id: &str) -> Result<(), ChvError> {
        let fabric = self.fabric_handle()?;
        fabric.remove_network(network_id).await
    }

    async fn fabric_owned(&self, network_id: &str) -> Result<FabricOwnership, ChvError> {
        match self.fabric.as_ref() {
            // Provider disabled in configuration: this process holds (and
            // can observe) no fabric state — the caller must warn instead
            // of treating this as "not owned" (silent no-op).
            None => Ok(FabricOwnership::ProviderDisabled),
            Some(fabric) => {
                if fabric.fabric_owned(network_id).await? {
                    Ok(FabricOwnership::Owned)
                } else {
                    Ok(FabricOwnership::NotOwned)
                }
            }
        }
    }

    async fn fabric_identity(&self) -> Result<FabricIdentity, ChvError> {
        let fabric = self.fabric_handle()?;
        fabric.identity().await
    }

    async fn fabric_overlay_status(&self, network_id: &str) -> Result<OverlayStatusInfo, ChvError> {
        let fabric = self.fabric_handle()?;
        fabric.overlay_status(network_id).await
    }

    async fn reassert_tenant_mtu(
        &self,
        network_id: &str,
        bridge_name: &str,
        subnet_cidr: &str,
        gateway_ip: &str,
        tenant_mtu: Option<u32>,
    ) -> Result<(), ChvError> {
        // Serialize with topology create/delete so the port enumeration
        // cannot race a concurrent enslavement.
        let _guard = self.nft_lock.lock().await;
        // `None` resets a previously fabric-backed bridge to the
        // bridge-only default (m7 residue): a fresh bridge-only ensure
        // enforces the same default MTU (1500) on the bridge/TAPs and
        // advertises it via DHCP option 26.
        let effective_mtu = Self::effective_mtu_or_default(tenant_mtu)?;
        match tenant_mtu {
            Some(tenant_mtu) => info!(
                network_id = %network_id,
                bridge = %bridge_name,
                tenant_mtu,
                "network MTU changed; re-asserting bridge/port MTUs and restarting dnsmasq"
            ),
            None => info!(
                network_id = %network_id,
                bridge = %bridge_name,
                default_mtu = effective_mtu,
                "fabric overlay removed; resetting bridge/port MTUs to the bridge-only \
                 default and restarting dnsmasq with the effective default DHCP option 26"
            ),
        }

        // (a) Re-assert the bridge MTU and the MTU of every port currently
        // enslaved to it (TAPs and the fabric consumer veth alike).
        let owned = Self::owned_ifaces_for_bridge(bridge_name).await?;
        for args in Self::port_mtu_commands(&owned, effective_mtu) {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            Self::run_ip(&refs).await?;
        }

        // (b) Restart dnsmasq so the rewritten config takes effect: DHCP
        // option 26 advertises the effective MTU (bridge-only default 1500
        // when resetting fabric residue). start_dnsmasq early-returns while
        // the old instance is still running; stop_dnsmasq bounded-waits for
        // the old process to exit so the restart cannot fail on "address
        // already in use" (m8).
        if !subnet_cidr.is_empty() && !gateway_ip.is_empty() {
            self.stop_dnsmasq(network_id).await;
            self.start_dnsmasq(
                network_id,
                bridge_name,
                subnet_cidr,
                gateway_ip,
                Some(effective_mtu),
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_executor_implements_network_executor() {
        let _executor = LinuxExecutor::new(std::env::temp_dir());
        // If this compiles, the trait is fully implemented.
    }

    #[test]
    fn attach_failure_with_rollback_surfaces_both_original_and_rollback_causes() {
        let original = ChvError::NetworkUnavailable {
            resource: "ip tap".to_string(),
            reason: "original attach failure".to_string(),
        };
        let rollback = ChvError::Internal {
            reason: "rollback delete failed".to_string(),
        };
        let combined = LinuxExecutor::attach_failure_with_rollback(original, &rollback);
        assert_eq!(
            combined.error_code(),
            chv_errors::ErrorCode::NETWORK_UNAVAILABLE
        );
        let text = combined.to_string();
        assert!(text.contains("original attach failure"), "{text}");
        assert!(text.contains("rollback also failed"), "{text}");
        assert!(text.contains("rollback delete failed"), "{text}");

        let original = ChvError::InvalidArgument {
            field: "ip_address".to_string(),
            reason: "original validation failure".to_string(),
        };
        let combined = LinuxExecutor::attach_failure_with_rollback(original, &rollback);
        assert_eq!(
            combined.error_code(),
            chv_errors::ErrorCode::INVALID_ARGUMENT
        );
        let text = combined.to_string();
        assert!(text.contains("original validation failure"), "{text}");
        assert!(text.contains("rollback delete failed"), "{text}");

        let original = ChvError::Io {
            path: "ip".to_string(),
            source: std::io::Error::other("spawn failed"),
        };
        let combined = LinuxExecutor::attach_failure_with_rollback(original, &rollback);
        let text = combined.to_string();
        assert!(text.contains("spawn failed"), "{text}");
        assert!(text.contains("rollback delete failed"), "{text}");
    }

    fn test_exposure(id: &str) -> ExposureSpec {
        ExposureSpec {
            safe_exposure_id: id.to_string(),
            protocol: "tcp".to_string(),
            external_port: 18080,
            target_ip: "10.201.0.2".to_string(),
            target_port: 80,
        }
    }

    /// Physical uplink detail (`ip -d -o link show eno1` shape).
    fn physical_uplink(mtu: u32) -> String {
        format!(
            "2: eno1: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu {mtu} qdisc mq state UP \
             mode DEFAULT group default qlen 1000\\    link/ether 00:11:22:33:44:55 brd \
             ff:ff:ff:ff:ff:ff promiscuity 0 allmulti 0 minmtu 68 maxmtu 9702"
        )
    }

    #[test]
    fn vlan_subinterface_name_is_deterministic_and_fits_ifnamsiz() {
        assert_eq!(
            LinuxExecutor::vlan_subinterface_name("eno1", 100).unwrap(),
            "eno1.100"
        );
        // 15 chars is the Linux IFNAMSIZ limit (including NUL), so a name of
        // exactly 15 chars is accepted and anything longer is refused.
        let fifteen = "abcdefghij.4094"; // 10 + 1 + 4 = 15
        assert_eq!(fifteen.len(), 15);
        assert!(LinuxExecutor::vlan_subinterface_name("abcdefghij", 4094).is_ok());
        let err = LinuxExecutor::vlan_subinterface_name("abcdefghijk", 4094).unwrap_err();
        assert!(
            err.to_string().contains("IFNAMSIZ"),
            "an over-long subinterface name must be refused, got {err}"
        );
    }

    #[test]
    fn parses_mtu_vlan_tag_kind_and_master() {
        let vlan_detail = "5: eno1.100@eno1: <BROADCAST,MULTICAST,UP> mtu 9000 qdisc \
                           noqueue state UP\\    link/ether 00:11:22:33:44:55 brd \
                           ff:ff:ff:ff:ff:ff\\    vlan protocol 802.1Q id 100 \
                           <REORDER_HDR> numtxqueues 1";
        assert_eq!(LinuxExecutor::parse_ip_link_mtu(vlan_detail), Some(9000));
        assert_eq!(LinuxExecutor::parse_ip_link_vlan_id(vlan_detail), Some(100));
        assert_eq!(LinuxExecutor::parse_ip_link_kind(vlan_detail), Some("vlan"));
        assert_eq!(
            LinuxExecutor::parse_ip_link_parent(vlan_detail),
            Some("eno1")
        );

        let bridged = "9: tap-abc: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc fq_codel \
                       master br-net state UP\\    link/ether aa:bb:cc:dd:ee:ff brd \
                       ff:ff:ff:ff:ff:ff";
        assert_eq!(LinuxExecutor::parse_ip_link_kind(bridged), None);
        assert_eq!(LinuxExecutor::parse_ip_link_master(bridged), Some("br-net"));
        assert_eq!(LinuxExecutor::parse_ip_link_vlan_id(bridged), None);

        assert_eq!(
            LinuxExecutor::parse_ip_link_kind(&physical_uplink(9000)),
            None
        );
        assert_eq!(
            LinuxExecutor::parse_ip_link_master(&physical_uplink(9000)),
            None
        );
    }

    #[test]
    fn uplink_gate_refuses_bridge_and_small_mtu() {
        // A physical uplink with enough MTU is accepted.
        assert!(LinuxExecutor::validate_uplink_detail(
            &physical_uplink(9000),
            "",
            "eno1",
            1500,
            None
        )
        .is_ok());
        assert!(LinuxExecutor::validate_uplink_detail(
            &physical_uplink(1500),
            "",
            "eno1",
            1500,
            None
        )
        .is_ok());

        // A bridge/VLAN/tap is never a legal access-mode uplink.
        let bridge_detail = "3: br0: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue \
                             state UP\\    link/ether 00:11:22:33:44:55 brd \
                             ff:ff:ff:ff:ff:ff\\    bridge forward_delay 1500";
        let err = LinuxExecutor::validate_uplink_detail(bridge_detail, "", "br0", 1500, None)
            .unwrap_err();
        assert!(err.to_string().contains("bridge"), "got {err}");

        // Other virtual kinds are refused the same way; only a physical NIC or
        // a bond may carry an access-mode subinterface.
        let dummy_detail = "4: dummy0: <BROADCAST,NOARP,UP> mtu 9000 qdisc noqueue \
                            state UNKNOWN\\    link/ether 5a:11:22:33:44:55 brd \
                            ff:ff:ff:ff:ff:ff\\    dummy numtxqueues 1";
        let err = LinuxExecutor::validate_uplink_detail(dummy_detail, "", "dummy0", 1500, None)
            .unwrap_err();
        assert!(err.to_string().contains("dummy"), "got {err}");
        assert!(
            LinuxExecutor::validate_uplink_detail(
                "7: bond0: <BROADCAST,MULTICAST,UP> mtu 9000 qdisc noqueue state UP\\    \
                 link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    bond mode 802.3ad",
                "",
                "bond0",
                9000,
                None
            )
            .is_ok(),
            "a bond is a legal access-mode uplink"
        );

        // A down link has nowhere to forward frames.
        let down = "2: eno1: <BROADCAST,MULTICAST> mtu 9000 qdisc mq state DOWN mode \
                    DEFAULT group default qlen 1000\\    \
                    link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff";
        let err = LinuxExecutor::validate_uplink_detail(down, "", "eno1", 1500, None).unwrap_err();
        assert!(err.to_string().contains("UPLINK_DOWN"), "got {err}");

        // An already-mastered interface belongs to another L2.
        let mastered = "2: eno1: <BROADCAST,MULTICAST,UP> mtu 9000 qdisc mq master br-mgmt \
                        state UP\\    link/ether 00:11:22:33:44:55 brd \
                        ff:ff:ff:ff:ff:ff";
        let err =
            LinuxExecutor::validate_uplink_detail(mastered, "", "eno1", 1500, None).unwrap_err();
        assert!(err.to_string().contains("already enslaved"), "got {err}");
        // The untagged re-ensure path may see its own bridge as master.
        assert!(
            LinuxExecutor::validate_uplink_detail(mastered, "", "eno1", 1500, Some("br-mgmt"))
                .is_ok()
        );

        // An IP-bearing uplink is a management/migration NIC: host L3 must
        // never be repurposed as guest L2. IPv6 link-local is auto-assigned
        // and is not host configuration.
        let ipv4 = "2: eno1    inet 192.0.2.10/24 brd 192.0.2.255 scope global eno1\n";
        let err =
            LinuxExecutor::validate_uplink_detail(&physical_uplink(9000), ipv4, "eno1", 1500, None)
                .unwrap_err();
        assert!(err.to_string().contains("host IP address"), "got {err}");
        let ipv6 = "2: eno1    inet6 2001:db8::10/64 scope global\n";
        let err =
            LinuxExecutor::validate_uplink_detail(&physical_uplink(9000), ipv6, "eno1", 1500, None)
                .unwrap_err();
        assert!(err.to_string().contains("host IP address"), "got {err}");
        let link_local = "2: eno1    inet6 fe80::1/64 scope link\n";
        assert!(LinuxExecutor::validate_uplink_detail(
            &physical_uplink(9000),
            link_local,
            "eno1",
            1500,
            None
        )
        .is_ok());

        // An uplink smaller than the network MTU is refused, naming both.
        let err =
            LinuxExecutor::validate_uplink_detail(&physical_uplink(1400), "", "eno1", 9000, None)
                .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("9000") && text.contains("1400"), "got {text}");
        assert!(text.contains("MTU_MISMATCH"), "got {text}");
    }

    #[test]
    fn bridge_ownership_requires_the_network_alias() {
        let owned = "3: br-net: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue state UP\\    \
                     link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    \
                     alias chv:network:net numtxqueues 1\\    bridge forward_delay 1500";
        assert!(LinuxExecutor::bridge_owned_by_network(owned, "net"));
        assert!(!LinuxExecutor::bridge_owned_by_network(owned, "other"));
        let foreign = "3: br-net: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue state UP\\    \
                       link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    \
                       bridge forward_delay 1500";
        assert!(!LinuxExecutor::bridge_owned_by_network(foreign, "net"));
    }

    #[test]
    fn bridge_adoption_requires_a_real_bridge_and_no_foreign_alias() {
        let bridge = "3: br-net: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue state UP\\    \
                      link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    \
                      bridge forward_delay 1500";
        // An operator bridge with no CHV alias is adoptable.
        assert_eq!(
            LinuxExecutor::bridge_adoption_refusal(bridge, "br-net", "net"),
            None
        );
        // The same bridge already stamped for this network is still adoptable.
        let own = "3: br-net: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue state UP\\    \
                   link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    \
                   alias chv:network:net numtxqueues 1\\    bridge forward_delay 1500";
        assert_eq!(
            LinuxExecutor::bridge_adoption_refusal(own, "br-net", "net"),
            None
        );
        // Another network's alias must never be overwritten.
        let foreign = "3: br-net: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue state UP\\    \
                       link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    \
                       alias chv:network:other numtxqueues 1\\    bridge forward_delay 1500";
        let (code, reason) =
            LinuxExecutor::bridge_adoption_refusal(foreign, "br-net", "net").unwrap();
        assert_eq!(code, "BRIDGE_OWNED_BY_OTHER_NETWORK");
        assert!(reason.contains("another"), "{reason}");

        // A non-bridge link that happens to have the derived name is refused
        // before CHV stamps ownership onto it.
        let veth = "3: br-net@if2: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc noqueue state UP\\    \
                    link/ether 00:11:22:33:44:55 brd ff:ff:ff:ff:ff:ff\\    veth";
        let (code, reason) = LinuxExecutor::bridge_adoption_refusal(veth, "br-net", "net").unwrap();
        assert_eq!(code, "BRIDGE_NAME_CONFLICT");
        assert!(reason.contains("not a Linux bridge"), "{reason}");
    }

    #[test]
    fn existing_subinterface_is_reused_only_with_the_same_tag() {
        let correct = "5: eno1.100@eno1: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc \
                       noqueue state UP\\    link/ether 00:11:22:33:44:55 brd \
                       ff:ff:ff:ff:ff:ff\\    vlan protocol 802.1Q id 100 <REORDER_HDR>";
        assert!(LinuxExecutor::validate_existing_vlan(correct, "eno1.100", "eno1", 100).is_ok());

        let wrong = "5: eno1.100@eno1: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc \
                     noqueue state UP\\    link/ether 00:11:22:33:44:55 brd \
                     ff:ff:ff:ff:ff:ff\\    vlan protocol 802.1Q id 200 <REORDER_HDR>";
        let err =
            LinuxExecutor::validate_existing_vlan(wrong, "eno1.100", "eno1", 100).unwrap_err();
        assert!(err.to_string().contains("200"), "got {err}");

        // Same name and tag, but a different parent uplink: reusing it would
        // silently realize a different L2.
        let wrong_parent = "5: eno1.100@eno2: <BROADCAST,MULTICAST,UP> mtu 1500 qdisc \
                            noqueue state UP\\    link/ether 00:11:22:33:44:55 brd \
                            ff:ff:ff:ff:ff:ff\\    vlan protocol 802.1Q id 100 <REORDER_HDR>";
        let err = LinuxExecutor::validate_existing_vlan(wrong_parent, "eno1.100", "eno1", 100)
            .unwrap_err();
        assert!(err.to_string().contains("eno2"), "got {err}");
        assert!(
            err.to_string().contains("wrong L2"),
            "wrong-parent drift must be refused: {err}"
        );

        let not_vlan = physical_uplink(1500);
        let err =
            LinuxExecutor::validate_existing_vlan(&not_vlan, "eno1.100", "eno1", 100).unwrap_err();
        assert!(
            err.to_string().contains("not a VLAN subinterface"),
            "got {err}"
        );
    }

    #[test]
    fn parse_ip_link_master_line_ignores_continuation_lines() {
        // The header line yields the device name, dropping the peer suffix.
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line(
                "355: veth12ab@if2: <BROADCAST,MULTICAST,UP> mtu 1500 master br-x"
            ),
            Some("veth12ab".to_string())
        );
        // Continuation lines must not widen the owned-interface set.
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line("    altname enp0s18"),
            None
        );
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line("    link/ether aa:bb:cc:dd:ee:ff"),
            None
        );
    }

    /// The journal half of expose/withdraw, exercised without root/nft:
    /// recording an exposure writes the durable entry, withdrawing the last
    /// one removes it. (The nft install itself is covered by the host-gated
    /// `exposure_survives_firewall_apply` integration test.)
    #[tokio::test]
    async fn exposure_journal_tracks_record_and_withdraw() {
        let dir = tempfile::tempdir().unwrap();
        let store = ExposureStore::new(dir.path().join("exposures"));
        let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store.clone());

        executor
            .record_exposure("net-journal", test_exposure("exp-1"))
            .await
            .unwrap();
        let journaled = store
            .load("net-journal")
            .await
            .unwrap()
            .expect("recording an applied exposure must journal it");
        assert_eq!(journaled.exposures.len(), 1);
        assert_eq!(journaled.exposures[0].external_port, 18080);

        executor
            .forget_exposure("net-journal", "exp-1")
            .await
            .unwrap();
        assert!(
            store.load("net-journal").await.unwrap().is_none(),
            "withdrawing the last exposure must remove the journal entry"
        );
    }

    /// Regression for the durability bug where a journal rewrite from the
    /// in-memory map silently dropped replay-skipped records. The map knows
    /// only records this process applied; a record skipped during replay stays
    /// on disk for retry. A later withdraw/expose on the same network must
    /// merge with (or target) the file, never replace it with map contents.
    #[tokio::test]
    async fn journal_merge_preserves_replay_skipped_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = ExposureStore::new(dir.path().join("exposures"));
        let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store.clone());

        // A was skipped by replay (never entered the in-memory map); B was
        // applied and replayed into it.
        store
            .persist(
                "net-merge",
                &StoredExposures {
                    exposures: vec![
                        stored_exposure("exp-a", "tcp", "10.201.0.2"),
                        stored_exposure("exp-b", "tcp", "10.201.0.3"),
                    ],
                },
            )
            .await
            .unwrap();
        executor
            .record_exposure("net-merge", test_exposure("exp-b"))
            .await
            .unwrap();
        let after_record = store
            .load("net-merge")
            .await
            .unwrap()
            .expect("recording an applied exposure must preserve the skipped record");
        assert_eq!(
            after_record.exposures.len(),
            2,
            "recording B must merge with the skipped A, not replace the journal"
        );
        assert_eq!(
            after_record
                .exposures
                .iter()
                .find(|record| record.safe_exposure_id == "exp-b")
                .expect("B must be journaled")
                .target_ip,
            "10.201.0.2",
            "the in-memory record must win over the existing journal record for the same id"
        );

        // Withdraw B: only B leaves the journal; the skipped A remains.
        executor
            .forget_exposure("net-merge", "exp-b")
            .await
            .unwrap();
        let after_withdraw = store
            .load("net-merge")
            .await
            .unwrap()
            .expect("the skipped record must survive another exposure's withdrawal");
        assert_eq!(
            after_withdraw
                .exposures
                .iter()
                .map(|e| e.safe_exposure_id.as_str())
                .collect::<Vec<_>>(),
            vec!["exp-a"],
            "withdrawing B must not remove the replay-skipped A"
        );

        // Expose C: the journal is A + C (A still skipped, C applied).
        executor
            .record_exposure("net-merge", test_exposure("exp-c"))
            .await
            .unwrap();
        let after_expose = store
            .load("net-merge")
            .await
            .unwrap()
            .expect("a later expose must merge with, not replace, the journal");
        assert_eq!(
            after_expose
                .exposures
                .iter()
                .map(|e| e.safe_exposure_id.as_str())
                .collect::<Vec<_>>(),
            vec!["exp-a", "exp-c"],
            "exposing C must retain the replay-skipped A"
        );

        // Deleting the network clears the whole file, including skipped A.
        executor.forget_exposures("net-merge").await.unwrap();
        assert!(
            store.load("net-merge").await.unwrap().is_none(),
            "network delete must remove the whole journal entry"
        );
    }

    /// A withdrawal whose record is absent from the in-memory map (e.g. it was
    /// never applied in this process lifetime) must still be targeted: it may
    /// not wipe other journaled records for the network.
    #[tokio::test]
    async fn withdrawing_an_unmapped_exposure_preserves_other_journal_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = ExposureStore::new(dir.path().join("exposures"));
        let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store.clone());

        store
            .persist(
                "net-unmapped",
                &StoredExposures {
                    exposures: vec![
                        stored_exposure("exp-keep", "tcp", "10.201.0.2"),
                        stored_exposure("exp-gone", "tcp", "10.201.0.3"),
                    ],
                },
            )
            .await
            .unwrap();

        executor
            .forget_exposure("net-unmapped", "exp-gone")
            .await
            .unwrap();
        let journaled = store
            .load("net-unmapped")
            .await
            .unwrap()
            .expect("the unrelated record must survive");
        assert_eq!(
            journaled
                .exposures
                .iter()
                .map(|e| e.safe_exposure_id.as_str())
                .collect::<Vec<_>>(),
            vec!["exp-keep"]
        );
    }

    /// A journaled exposure whose network has no recovered topology (deleted
    /// network, or fabric-backed where the overlay is not recovered) must be
    /// skipped before any nft install, and its journal entry must survive so a
    /// transient recovery failure retries on the next start. The skip happens
    /// before nft, so this runs unprivileged.
    #[tokio::test]
    async fn replay_skips_exposure_without_recovered_topology() {
        let dir = tempfile::tempdir().unwrap();
        let store = ExposureStore::new(dir.path().join("exposures"));
        store
            .persist(
                "net-orphan",
                &StoredExposures {
                    exposures: vec![StoredExposure {
                        safe_exposure_id: "exp-1".to_string(),
                        protocol: "tcp".to_string(),
                        external_port: 18080,
                        target_ip: "10.201.0.2".to_string(),
                        target_port: 80,
                    }],
                },
            )
            .await
            .unwrap();
        let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store.clone());

        let recoverable = std::collections::HashSet::new();
        executor.recover_exposures(&recoverable).await.unwrap();

        assert!(
            executor.exposures.get("net-orphan").is_none(),
            "an exposure without a recovered topology must not be replayed"
        );
        assert!(
            store.path_for("net-orphan").exists(),
            "the journal entry must be kept for retry, not deleted on a skip"
        );
    }

    fn stored_exposure(id: &str, protocol: &str, target_ip: &str) -> StoredExposure {
        StoredExposure {
            safe_exposure_id: id.to_string(),
            protocol: protocol.to_string(),
            external_port: 18080,
            target_ip: target_ip.to_string(),
            target_port: 80,
        }
    }

    /// The restart replay re-applies the same protocol/target-IP validation as
    /// `expose_service`: a hand-edited/corrupt journal entry must be skipped
    /// before it reaches nft argv, and the entry must survive for inspection.
    /// Unprivileged because validation runs before any nft install.
    #[tokio::test]
    async fn replay_refuses_invalid_protocol_and_target_ip_from_journal() {
        let dir = tempfile::tempdir().unwrap();
        let store = ExposureStore::new(dir.path().join("exposures"));
        store
            .persist(
                "net-bad-protocol",
                &StoredExposures {
                    exposures: vec![stored_exposure("exp-1", "tcp; rm -rf /", "10.201.0.2")],
                },
            )
            .await
            .unwrap();
        store
            .persist(
                "net-bad-ip",
                &StoredExposures {
                    exposures: vec![stored_exposure("exp-2", "tcp", "10.201.0.2; reboot")],
                },
            )
            .await
            .unwrap();
        let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store.clone());

        let recoverable = std::collections::HashSet::from([
            "net-bad-protocol".to_string(),
            "net-bad-ip".to_string(),
        ]);
        executor.recover_exposures(&recoverable).await.unwrap();

        assert!(
            executor.exposures.get("net-bad-protocol").is_none(),
            "a journal entry with an invalid protocol must not be replayed"
        );
        assert!(
            executor.exposures.get("net-bad-ip").is_none(),
            "a journal entry with an invalid target IP must not be replayed"
        );
        assert!(
            store.path_for("net-bad-protocol").exists() && store.path_for("net-bad-ip").exists(),
            "a rejected journal entry must be kept so the corruption stays visible"
        );
    }

    /// By-design replay skips must not inflate the nft error counter: an
    /// operator alert on install failures should not fire on every restart
    /// just because a fabric-backed or deleted network has a journal entry.
    #[test]
    fn replay_skips_use_a_dedicated_counter_not_nft_errors() {
        use metrics::{
            Counter, CounterFn, Gauge, Histogram, Key, KeyName, Metadata, Recorder, SharedString,
            Unit,
        };
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex as StdMutex};

        struct CapturingCounter {
            map: Arc<StdMutex<HashMap<String, u64>>>,
            key: String,
        }

        impl CounterFn for CapturingCounter {
            fn increment(&self, value: u64) {
                *self
                    .map
                    .lock()
                    .unwrap()
                    .entry(self.key.clone())
                    .or_insert(0) += value;
            }

            fn absolute(&self, value: u64) {
                self.map.lock().unwrap().insert(self.key.clone(), value);
            }
        }

        struct CapturingRecorder {
            counters: Arc<StdMutex<HashMap<String, u64>>>,
        }

        impl Recorder for CapturingRecorder {
            fn describe_counter(&self, _key: KeyName, _unit: Option<Unit>, _desc: SharedString) {}
            fn describe_gauge(&self, _key: KeyName, _unit: Option<Unit>, _desc: SharedString) {}
            fn describe_histogram(&self, _key: KeyName, _unit: Option<Unit>, _desc: SharedString) {}

            fn register_counter(&self, key: &Key, _metadata: &Metadata<'_>) -> Counter {
                let labels = key
                    .labels()
                    .map(|l| format!("{}={}", l.key(), l.value()))
                    .collect::<Vec<_>>()
                    .join(",");
                Counter::from_arc(Arc::new(CapturingCounter {
                    map: self.counters.clone(),
                    key: format!("{}{{{}}}", key.name(), labels),
                }))
            }

            fn register_gauge(&self, _key: &Key, _metadata: &Metadata<'_>) -> Gauge {
                Gauge::noop()
            }

            fn register_histogram(&self, _key: &Key, _metadata: &Metadata<'_>) -> Histogram {
                Histogram::noop()
            }
        }

        let counters: Arc<StdMutex<HashMap<String, u64>>> = Arc::new(StdMutex::new(HashMap::new()));
        let recorder = CapturingRecorder {
            counters: counters.clone(),
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        metrics::with_local_recorder(&recorder, || {
            rt.block_on(async {
                let dir = tempfile::tempdir().unwrap();
                let store = ExposureStore::new(dir.path().join("exposures"));
                store
                    .persist(
                        "net-orphan",
                        &StoredExposures {
                            exposures: vec![stored_exposure("exp-orphan", "tcp", "10.201.0.2")],
                        },
                    )
                    .await
                    .unwrap();
                store
                    .persist(
                        "net-corrupt",
                        &StoredExposures {
                            exposures: vec![stored_exposure(
                                "exp-corrupt",
                                "not-a-protocol",
                                "10.201.0.2",
                            )],
                        },
                    )
                    .await
                    .unwrap();
                let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store);
                let recoverable = std::collections::HashSet::from(["net-corrupt".to_string()]);
                executor.recover_exposures(&recoverable).await.unwrap();
            });
        });

        let map = counters.lock().unwrap();
        assert_eq!(
            map.get("chv_nwd_exposure_replay_skipped_total{reason=no_recovered_topology}"),
            Some(&1),
            "an absent topology must increment the dedicated skip counter: {map:?}"
        );
        assert_eq!(
            map.get("chv_nwd_exposure_replay_skipped_total{reason=invalid_record}"),
            Some(&1),
            "a corrupt journal record must increment the dedicated skip counter: {map:?}"
        );
        assert!(
            !map.keys()
                .any(|k| k.starts_with("chv_nwd_nft_errors_total")),
            "by-design skips must not touch the nft error counter: {map:?}"
        );
    }

    /// Regression for the delete-path leak: the derived-names teardown (the
    /// path that runs when nwd has no in-memory state after a restart) must
    /// clear the exposure journal, or a restart would resurrect the deleted
    /// network's DNAT. Unprivileged: host commands are existence-gated and
    /// warn-only on this path.
    #[tokio::test]
    async fn derived_names_delete_clears_exposure_journal() {
        let dir = tempfile::tempdir().unwrap();
        let store = ExposureStore::new(dir.path().join("exposures"));
        let executor = LinuxExecutor::new(std::env::temp_dir()).with_exposure_store(store.clone());

        executor
            .record_exposure("net-delete-journal", test_exposure("exp-1"))
            .await
            .unwrap();
        assert!(store.path_for("net-delete-journal").exists());

        executor
            .delete_local_topology_by_derived_names("net-delete-journal", None)
            .await;

        assert!(
            !store.path_for("net-delete-journal").exists(),
            "network delete must remove the durable exposure journal entry"
        );
        assert!(executor.exposures.get("net-delete-journal").is_none());
    }

    #[test]
    fn dnsmasq_argv_uses_a_writable_lease_file() {
        // rc.6 B4: dnsmasq's default lease file (/var/lib/misc) is outside
        // the nwd sandbox's writable roots, so the daemon exited with
        // "Permission denied" and DHCP never served a lease.
        let conf = std::path::Path::new("/run/chv/nwd/dnsmasq-net1.conf");
        let pid = std::path::Path::new("/run/chv/nwd/dnsmasq-net1.pid");
        let lease = std::path::Path::new("/run/chv/nwd/dnsmasq-net1.leases");
        let args = LinuxExecutor::dnsmasq_args(conf, pid, lease);
        assert_eq!(args[0], "--conf-file=/run/chv/nwd/dnsmasq-net1.conf");
        assert_eq!(args[1], "--pid-file=/run/chv/nwd/dnsmasq-net1.pid");
        assert_eq!(
            args[2], "--dhcp-leasefile=/run/chv/nwd/dnsmasq-net1.leases",
            "the lease file must live under the nwd ReadWritePaths root"
        );
    }

    #[test]
    fn fabric_attach_commands_enslave_and_set_mtu() {
        let commands = LinuxExecutor::fabric_attach_commands("chv-c-0123abcd", "br-net-1", 1380);
        assert_eq!(
            commands,
            vec![
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "chv-c-0123abcd".to_string(),
                    "master".to_string(),
                    "br-net-1".to_string()
                ],
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "br-net-1".to_string(),
                    "mtu".to_string(),
                    "1380".to_string()
                ],
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "chv-c-0123abcd".to_string(),
                    "mtu".to_string(),
                    "1380".to_string()
                ],
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "chv-c-0123abcd".to_string(),
                    "up".to_string()
                ],
            ],
            "the fabric consumer veth must be enslaved to the tenant bridge, \
             carry the tenant MTU, and be brought up"
        );
    }

    #[tokio::test]
    async fn fabric_rpcs_fail_closed_when_provider_disabled() {
        let executor = LinuxExecutor::new(std::env::temp_dir());

        let plan = FabricPlan::default();
        let err = executor
            .apply_fabric_overlay("net-1", 100, &plan, "br-net-1")
            .await
            .expect_err("fabric apply must fail closed when disabled");
        match err {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "fabric");
                assert!(reason.contains("disabled"));
            }
            other => panic!("expected InvalidArgument, got {:?}", other),
        }

        let err = executor
            .remove_fabric_overlay("net-1")
            .await
            .expect_err("fabric remove must fail closed when disabled");
        assert!(matches!(err, ChvError::InvalidArgument { .. }));

        let err = executor
            .fabric_identity()
            .await
            .expect_err("fabric identity must fail closed when disabled");
        assert!(matches!(err, ChvError::InvalidArgument { .. }));
    }

    #[test]
    fn nft_table_generation() {
        assert_eq!(
            LinuxExecutor::sanitized_nft_table("net1").unwrap(),
            "chv-net1"
        );
    }

    #[test]
    fn sanitize_id_rejects_bad_chars() {
        assert!(LinuxExecutor::sanitize_id("valid_id-123.abc").is_ok());
        assert!(LinuxExecutor::sanitize_id("net1").is_ok());
        assert!(LinuxExecutor::sanitize_id("").is_err());
        assert!(LinuxExecutor::sanitize_id("bad;id").is_err());
        assert!(LinuxExecutor::sanitize_id("bad id").is_err());
        assert!(LinuxExecutor::sanitize_id("bad\"id").is_err());
        assert!(LinuxExecutor::sanitize_id("bad'id").is_err());
        assert!(LinuxExecutor::sanitize_id("bad/id").is_err());
    }

    #[test]
    fn sanitize_id_matches_canonical_safe_id_parity_vectors() {
        let valid_128 = "a".repeat(128);
        let invalid_129 = "a".repeat(129);
        for (id, valid) in [
            (".", false),
            ("..", false),
            ("a..b", false),
            ("net:1", false),
            (valid_128.as_str(), true),
            (invalid_129.as_str(), false),
        ] {
            assert_eq!(
                LinuxExecutor::sanitize_id(id).is_ok(),
                valid,
                "sanitize_id({id:?}) must match chv_common::validate_safe_id"
            );
            assert_eq!(
                LinuxExecutor::sanitize_id(id).is_ok(),
                chv_common::validate_safe_id(id).is_ok()
            );
        }
    }

    #[test]
    fn restore_tap_state_rereads_link_detail_and_restores_master_mtu_and_up() {
        let prior = TapLinkState {
            master: Some("br-net".to_string()),
            mtu: Some(1400),
            is_up: false,
        };
        // Initial snapshot: master differs, but MTU/up happen to match the
        // prior values. The old single-snapshot implementation would therefore
        // skip MTU/up restoration even though enslaving to br-net subsequently
        // resets both.
        let initial =
            "5: tap-x: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1400 qdisc fq_codel state UP";
        assert_eq!(
            LinuxExecutor::next_tap_restore_action(initial, &prior),
            Some(TapRestoreAction::Master(Some("br-net".to_string())))
        );
        // After the master change: fresh read shows master correct but MTU and
        // up state were reset by the kernel; both must now be restored.
        let after_master =
            "5: tap-x: <BROADCAST,MULTICAST,UP,LOWER_UP> master br-net mtu 1500 qdisc fq_codel state UP";
        assert_eq!(
            LinuxExecutor::next_tap_restore_action(after_master, &prior),
            Some(TapRestoreAction::Mtu(1400))
        );
        let after_mtu =
            "5: tap-x: <BROADCAST,MULTICAST,UP,LOWER_UP> master br-net mtu 1400 qdisc fq_codel state UP";
        assert_eq!(
            LinuxExecutor::next_tap_restore_action(after_mtu, &prior),
            Some(TapRestoreAction::Up(false))
        );
        let restored =
            "5: tap-x: <BROADCAST,MULTICAST> master br-net mtu 1400 qdisc fq_codel state DOWN";
        assert_eq!(
            LinuxExecutor::next_tap_restore_action(restored, &prior),
            None
        );
    }

    #[test]
    fn delete_rules_by_comment_line_extraction() {
        // Simulate the parsing logic inline to avoid async test infrastructure
        let sample = r#"
        tcp dport 80 dnat to 10.0.0.2:80 comment "exp-1" handle 10
        tcp dport 443 dnat to 10.0.0.2:443 comment "exp-2" handle 20
        "#;
        let comment = "exp-1";
        let target = format!("comment \"{}\"", comment);
        let mut found_handle = None;
        for line in sample.lines() {
            if line.contains(&target) {
                if let Some(idx) = line.rfind(" handle ") {
                    let handle = line[idx + 8..].split_whitespace().next().unwrap_or("");
                    if !handle.is_empty() {
                        found_handle = Some(handle.to_string());
                    }
                }
            }
        }
        assert_eq!(found_handle, Some("10".to_string()));
    }

    #[test]
    fn port_mtu_commands_cover_bridge_and_every_enslaved_port() {
        let commands = LinuxExecutor::port_mtu_commands(
            &[
                "br-net-1".to_string(),
                "chv-c-0123abcd".to_string(),
                "tap-12ab".to_string(),
            ],
            1400,
        );
        assert_eq!(
            commands,
            vec![
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "dev".to_string(),
                    "br-net-1".to_string(),
                    "mtu".to_string(),
                    "1400".to_string(),
                ],
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "dev".to_string(),
                    "chv-c-0123abcd".to_string(),
                    "mtu".to_string(),
                    "1400".to_string(),
                ],
                vec![
                    "link".to_string(),
                    "set".to_string(),
                    "dev".to_string(),
                    "tap-12ab".to_string(),
                    "mtu".to_string(),
                    "1400".to_string(),
                ],
            ],
            "the MTU must be re-asserted on the bridge and every enslaved port"
        );
    }

    #[test]
    fn tap_name_is_stable_and_linux_safe_length() {
        let nic_id = "95f4f899-58b9-44b6-95f5-0f35a2e590a6-default-network";
        let a = LinuxExecutor::tap_name_for_nic(nic_id);
        let b = LinuxExecutor::tap_name_for_nic(nic_id);
        assert_eq!(a, b);
        assert!(a.len() <= 15, "tap name exceeds Linux IFNAMSIZ: {}", a);
        assert!(a.starts_with("tap-"));
    }

    #[test]
    fn tap_create_args_select_multiqueue_only_when_requested() {
        assert_eq!(
            LinuxExecutor::tap_create_args("tap-12ab", true),
            vec![
                "tuntap".to_string(),
                "add".to_string(),
                "dev".to_string(),
                "tap-12ab".to_string(),
                "mode".to_string(),
                "tap".to_string(),
                "multi_queue".to_string(),
            ],
            "multiqueue taps must carry multi_queue so CH v53 can open \
             multiple virtio-net queue pairs"
        );
        assert_eq!(
            LinuxExecutor::tap_create_args("tap-12ab", false),
            vec![
                "tuntap".to_string(),
                "add".to_string(),
                "dev".to_string(),
                "tap-12ab".to_string(),
                "mode".to_string(),
                "tap".to_string(),
            ],
            "single-queue taps must be plain so CH v53 does not reject them \
             with MultiQueueNoDeviceSupport"
        );
    }

    #[test]
    fn tap_delete_args_select_multiqueue_only_for_multiqueue_taps() {
        assert_eq!(
            LinuxExecutor::tap_delete_args("tap-12ab", true),
            vec![
                "tuntap".to_string(),
                "del".to_string(),
                "dev".to_string(),
                "tap-12ab".to_string(),
                "mode".to_string(),
                "tap".to_string(),
                "multi_queue".to_string(),
            ],
            "deleting an IFF_MULTI_QUEUE tap without multi_queue fails with \
             EINVAL and leaks the tap"
        );
        assert_eq!(
            LinuxExecutor::tap_delete_args("tap-12ab", false),
            vec![
                "tuntap".to_string(),
                "del".to_string(),
                "dev".to_string(),
                "tap-12ab".to_string(),
                "mode".to_string(),
                "tap".to_string(),
            ],
            "plain taps must keep the plain delete arguments"
        );
    }

    #[test]
    fn parse_tap_multi_queue_handles_plain_multiqueue_and_continuation_formats() {
        let plain = r#"2: tapPlain: <BROADCAST,MULTICAST> mtu 1500 qdisc noop state DOWN mode DEFAULT group default qlen 1000\    link/ether 66:69:6f:f7:95:36 brd ff:ff:ff:ff:ff:ff promiscuity 0  allmulti 0 \    tun type tap pi off vnet_hdr off persist on addrgenmode eui64 numtxqueues 1 numrxqueues 1 gso_max_size 65536 "#;
        assert!(
            !LinuxExecutor::parse_tap_multi_queue(plain),
            "plain tap detail must not be detected as multiqueue"
        );

        let multi = r#"3: tapMulti: <BROADCAST,MULTICAST> mtu 1500 qdisc noop state DOWN mode DEFAULT group default qlen 1000\    link/ether 0e:b8:b0:a8:03:75 brd ff:ff:ff:ff:ff:ff promiscuity 0  allmulti 0 \    tun type tap pi off vnet_hdr off multi_queue numqueues 0 numdisabled 0 persist on addrgenmode eui64 numtxqueues 256 numrxqueues 256 "#;
        assert!(
            LinuxExecutor::parse_tap_multi_queue(multi),
            "multiqueue tap detail must be detected from the multi_queue token"
        );

        let multiline = "4: tapq: <BROADCAST,MULTICAST> mtu 1500 state DOWN\n    link/ether aa:bb:cc:dd:ee:ff\n    tun type tap pi off vnet_hdr off\n      multi_queue numqueues 0 numdisabled 0 persist on\n";
        assert!(LinuxExecutor::parse_tap_multi_queue(multiline));

        let wrapped_token = "5: tapq: <BROADCAST,MULTICAST>\n    tun type tap pi off vnet_hdr off multi_queue\\\n      numqueues 0\n";
        assert!(LinuxExecutor::parse_tap_multi_queue(wrapped_token));

        let alias_before_tun = "6: tapq: <BROADCAST,MULTICAST> alias multi_queue\n    tun type tap pi off vnet_hdr off persist on numtxqueues 1 numrxqueues 1\n";
        assert!(
            !LinuxExecutor::parse_tap_multi_queue(alias_before_tun),
            "non-tun tokens must not be mistaken for the multi_queue flag"
        );

        // Real iproute2 6.x prints alias/altname AFTER the tun block; an alias
        // string containing `multi_queue` must not misclassify a plain tap.
        let alias_after_tun = r#"7: tapq: <BROADCAST,MULTICAST> mtu 1500 qdisc noop state DOWN mode DEFAULT group default qlen 1000\    link/ether 02:00:00:00:00:07 brd ff:ff:ff:ff:ff:ff promiscuity 0  allmulti 0 minmtu 68 maxmtu 65521 \    tun type tap pi off vnet_hdr off persist on addrgenmode eui64 numtxqueues 1 numrxqueues 1 gso_max_size 65536 gso_max_segs 65535 \    alias foo multi_queue bar"#;
        assert!(
            !LinuxExecutor::parse_tap_multi_queue(alias_after_tun),
            "alias containing multi_queue after the tun block must not be parsed as the flag"
        );
        let altname_after_tun = r#"8: tapq: <BROADCAST,MULTICAST> mtu 1500\    tun type tap pi off vnet_hdr off persist on numtxqueues 1 numrxqueues 1 \    altname multi_queue"#;
        assert!(
            !LinuxExecutor::parse_tap_multi_queue(altname_after_tun),
            "altname after the tun block must not be parsed as the flag"
        );
        let multi_with_alias = r#"9: tapq: <BROADCAST,MULTICAST> mtu 1500\    tun type tap pi off vnet_hdr off multi_queue numqueues 0 numdisabled 0 persist on numtxqueues 256 numrxqueues 256 \    alias foo multi_queue bar"#;
        assert!(
            LinuxExecutor::parse_tap_multi_queue(multi_with_alias),
            "real multi_queue flag before the alias block must still be detected"
        );
        assert!(!LinuxExecutor::parse_tap_multi_queue(
            "10: tapq: <BROADCAST,MULTICAST> mtu 1500"
        ));
    }

    #[test]
    fn tap_delete_stderr_classification_keeps_real_failures_fail_closed() {
        assert!(LinuxExecutor::is_tap_absent_stderr(
            "Device \"tap-12ab\" does not exist.",
            "tap-12ab"
        ));
        assert!(LinuxExecutor::is_tap_absent_stderr(
            "Cannot find device \"tap-12ab\"",
            "tap-12ab"
        ));
        assert!(LinuxExecutor::is_tap_absent_stderr(
            "ioctl(TUNSETIFF): No such device",
            "tap-12ab"
        ));
        let permission = "RTNETLINK answers: Operation not permitted";
        assert!(!LinuxExecutor::is_tap_absent_stderr(permission, "tap-12ab"));
        // Unrelated ENODEV and wrong-device messages must stay fail-closed.
        assert!(!LinuxExecutor::is_tap_absent_stderr(
            "open /dev/net/tun: No such device",
            "tap-12ab"
        ));
        assert!(!LinuxExecutor::is_tap_absent_stderr(
            "Device \"tap-other\" does not exist.",
            "tap-12ab"
        ));
        assert!(!LinuxExecutor::is_tap_absent_stderr(
            "Cannot find device \"tap-other\"",
            "tap-12ab"
        ));
        assert!(!LinuxExecutor::is_tap_invalid_argument_stderr(permission));
        assert!(LinuxExecutor::is_tap_invalid_argument_stderr(
            "ioctl(TUNSETIFF): Invalid argument"
        ));
        assert!(LinuxExecutor::is_tap_invalid_argument_stderr(
            "ioctl(TUNSETIFF): EINVAL"
        ));
    }

    fn tap_ok(stdout: &str) -> TapCommandResult {
        TapCommandResult {
            success: true,
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn tap_fail(stderr: impl Into<String>) -> TapCommandResult {
        TapCommandResult {
            success: false,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    fn fake_tap_runner(
        calls: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
        handler: impl Fn(&str) -> TapCommandResult,
    ) -> impl FnMut(Vec<String>) -> std::future::Ready<Result<TapCommandResult, ChvError>> {
        move |args| {
            let joined = args.join(" ");
            calls.borrow_mut().push(joined.clone());
            std::future::ready(Ok(handler(&joined)))
        }
    }

    #[tokio::test]
    async fn delete_tap_retries_alternate_mode_once_after_invalid_argument() {
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut run = fake_tap_runner(std::rc::Rc::clone(&calls), |args| match args {
            "-d -o link show dev tap-race" => tap_ok(
                "3: tap-race: <BROADCAST,MULTICAST> tun type tap pi off multi_queue numqueues 0",
            ),
            "tuntap del dev tap-race mode tap multi_queue" => {
                tap_fail("ioctl(TUNSETIFF): Invalid argument")
            }
            "tuntap del dev tap-race mode tap" => tap_ok(""),
            other => tap_fail(format!("unexpected fake ip args: {other}")),
        });
        LinuxExecutor::delete_tap_with_runner("tap-race", &mut run)
            .await
            .expect("EINVAL alternate-mode retry must succeed");
        assert_eq!(
            *calls.borrow(),
            vec![
                "-d -o link show dev tap-race".to_string(),
                "tuntap del dev tap-race mode tap multi_queue".to_string(),
                "tuntap del dev tap-race mode tap".to_string(),
            ],
            "must query once, try the detected mode once, then one alternate retry"
        );
    }

    #[tokio::test]
    async fn delete_tap_query_failure_uses_bounded_fallback() {
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut run = fake_tap_runner(std::rc::Rc::clone(&calls), |args| match args {
            "-d -o link show dev tap-qfail" => {
                tap_fail("RTNETLINK answers: Operation not permitted")
            }
            "tuntap del dev tap-qfail mode tap" => tap_fail("ioctl(TUNSETIFF): Invalid argument"),
            "tuntap del dev tap-qfail mode tap multi_queue" => tap_ok(""),
            other => tap_fail(format!("unexpected fake ip args: {other}")),
        });
        LinuxExecutor::delete_tap_with_runner("tap-qfail", &mut run)
            .await
            .expect("query failure must fall back to bounded delete retry");
        assert_eq!(
            *calls.borrow(),
            vec![
                "-d -o link show dev tap-qfail".to_string(),
                "tuntap del dev tap-qfail mode tap".to_string(),
                "tuntap del dev tap-qfail mode tap multi_queue".to_string(),
            ],
            "query failure must not be treated as absence; plain then EINVAL retry"
        );
    }

    #[tokio::test]
    async fn delete_tap_real_failures_stay_fail_closed_and_bounded() {
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut run = fake_tap_runner(std::rc::Rc::clone(&calls), |args| {
            match args {
            "-d -o link show dev tap-perm" => tap_ok(
                "2: tap-perm: <BROADCAST,MULTICAST> tun type tap pi off vnet_hdr off numtxqueues 1 numrxqueues 1",
            ),
            "tuntap del dev tap-perm mode tap" => {
                tap_fail("RTNETLINK answers: Operation not permitted")
            }
            "tuntap del dev tap-perm mode tap multi_queue" => tap_ok(""),
            other => tap_fail(format!("unexpected fake ip args: {other}")),
        }
        });
        let err = LinuxExecutor::delete_tap_with_runner("tap-perm", &mut run)
            .await
            .expect_err("permission failure must not be masked");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "expected NetworkUnavailable, got {err:?}"
        );
        assert!(
            err.to_string().contains("Operation not permitted"),
            "permission stderr must surface: {err}"
        );
        assert_eq!(
            *calls.borrow(),
            vec![
                "-d -o link show dev tap-perm".to_string(),
                "tuntap del dev tap-perm mode tap".to_string(),
            ],
            "non-EINVAL failure must not retry the alternate queue mode"
        );

        // Query failure + both delete attempts EINVAL must stop after exactly
        // one alternate retry and return an error (no infinite loop).
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut run = fake_tap_runner(std::rc::Rc::clone(&calls), |args| match args {
            "-d -o link show dev tap-einval" => {
                tap_fail("RTNETLINK answers: Operation not supported")
            }
            "tuntap del dev tap-einval mode tap" => tap_fail("ioctl(TUNSETIFF): Invalid argument"),
            "tuntap del dev tap-einval mode tap multi_queue" => {
                tap_fail("ioctl(TUNSETIFF): Invalid argument")
            }
            other => tap_fail(format!("unexpected fake ip args: {other}")),
        });
        let err = LinuxExecutor::delete_tap_with_runner("tap-einval", &mut run)
            .await
            .expect_err("exhausted bounded retries must return an error");
        assert!(
            matches!(err, ChvError::NetworkUnavailable { .. }),
            "expected NetworkUnavailable, got {err:?}"
        );
        assert!(
            err.to_string().contains("tap-einval mode tap")
                && err.to_string().contains("alternate-mode retry failed"),
            "final error must retain first-attempt context: {err}"
        );
        assert_eq!(
            *calls.borrow(),
            vec![
                "-d -o link show dev tap-einval".to_string(),
                "tuntap del dev tap-einval mode tap".to_string(),
                "tuntap del dev tap-einval mode tap multi_queue".to_string(),
            ],
            "must stop after one alternate-mode retry"
        );
    }

    #[tokio::test]
    async fn delete_tap_treats_absent_tap_as_ok() {
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut run = fake_tap_runner(std::rc::Rc::clone(&calls), |args| match args {
            "-d -o link show dev tap-absent" => tap_fail("Device \"tap-absent\" does not exist."),
            other => tap_fail(format!("unexpected fake ip args: {other}")),
        });
        LinuxExecutor::delete_tap_with_runner("tap-absent", &mut run)
            .await
            .expect("query-confirmed absence must be Ok");
        assert_eq!(
            *calls.borrow(),
            vec!["-d -o link show dev tap-absent".to_string()],
            "absent query must not issue a delete"
        );

        // Race where the tap disappears between query and delete: delete's
        // explicit absence stderr is also Ok, without alternate-mode retry.
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut run = fake_tap_runner(std::rc::Rc::clone(&calls), |args| {
            match args {
            "-d -o link show dev tap-gone" => tap_ok(
                "2: tap-gone: <BROADCAST,MULTICAST> tun type tap pi off vnet_hdr off numtxqueues 1 numrxqueues 1",
            ),
            "tuntap del dev tap-gone mode tap" => tap_fail("Cannot find device \"tap-gone\""),
            other => tap_fail(format!("unexpected fake ip args: {other}")),
        }
        });
        LinuxExecutor::delete_tap_with_runner("tap-gone", &mut run)
            .await
            .expect("delete-confirmed absence must be Ok");
        assert_eq!(
            *calls.borrow(),
            vec![
                "-d -o link show dev tap-gone".to_string(),
                "tuntap del dev tap-gone mode tap".to_string(),
            ],
            "delete absence must not be retried"
        );
    }

    // ---- fabric plan present but unrealizable (m6) -------------------------

    fn vxlan_spec_with_fabric(vni: u32, overlay_type: i32) -> TopologySpec {
        TopologySpec {
            network_id: "net-m6".to_string(),
            tenant_id: "t1".to_string(),
            bridge_name: "br-m6".to_string(),
            namespace_name: "ns-m6".to_string(),
            subnet_cidr: "10.0.60.0/24".to_string(),
            gateway_ip: "10.0.60.1".to_string(),
            options: Default::default(),
            vni,
            vtep_endpoints: vec![],
            overlay_type,
            fabric: Some(FabricPlan::default()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn fabric_plan_with_zero_vni_is_rejected_fail_closed() {
        let executor = LinuxExecutor::new(std::env::temp_dir());
        // Validation happens before any host command, so this is safe to
        // run unprivileged.
        let err = executor
            .ensure_topology(&vxlan_spec_with_fabric(0, OverlayType::OverlayVxlan as i32))
            .await
            .expect_err("fabric plan with vni 0 must be rejected");
        match err {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "vni");
                assert!(reason.contains("vni is 0"), "got: {reason}");
            }
            other => panic!("expected InvalidArgument, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn fabric_plan_with_non_vxlan_overlay_type_is_rejected_fail_closed() {
        let executor = LinuxExecutor::new(std::env::temp_dir());
        let err = executor
            .ensure_topology(&vxlan_spec_with_fabric(
                100,
                OverlayType::OverlayNone as i32,
            ))
            .await
            .expect_err("fabric plan with a non-VXLAN overlay type must be rejected");
        match err {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "overlay_type");
                assert!(reason.contains("OVERLAY_VXLAN"), "got: {reason}");
            }
            other => panic!("expected InvalidArgument, got {:?}", other),
        }
    }

    // ---- fabric teardown is fail-open in the delete path (m5) --------------

    /// Fabric handle whose every operation fails; used to prove the delete
    /// path completes local teardown despite persistent fabric errors.
    struct FailingFabricHandle;

    #[async_trait]
    impl crate::fabric::FabricHandle for FailingFabricHandle {
        async fn apply(
            &self,
            _network_id: &str,
            _vni: u32,
            _plan: &FabricPlan,
        ) -> Result<AppliedFabric, ChvError> {
            Err(ChvError::Internal {
                reason: "fabric apply deliberately failing".to_string(),
            })
        }

        async fn remove_network(&self, _network_id: &str) -> Result<(), ChvError> {
            Err(ChvError::Internal {
                reason: "fabric remove deliberately failing".to_string(),
            })
        }

        async fn identity(&self) -> Result<FabricIdentity, ChvError> {
            Err(ChvError::Internal {
                reason: "fabric identity deliberately failing".to_string(),
            })
        }

        async fn consumer_veth(&self, _network_id: &str) -> Result<String, ChvError> {
            Err(ChvError::Internal {
                reason: "fabric consumer veth deliberately failing".to_string(),
            })
        }

        async fn fabric_owned(&self, _network_id: &str) -> Result<bool, ChvError> {
            Err(ChvError::Internal {
                reason: "fabric ownership deliberately failing".to_string(),
            })
        }

        async fn overlay_status(&self, _network_id: &str) -> Result<OverlayStatusInfo, ChvError> {
            Err(ChvError::Internal {
                reason: "fabric status deliberately failing".to_string(),
            })
        }
    }

    fn fabric_backed_state() -> crate::state::TopologyState {
        crate::state::TopologyState {
            network_id: "net-m5".to_string(),
            tenant_id: "t1".to_string(),
            bridge_name: "br-m5-nonexistent".to_string(),
            namespace_name: "ns-m5-nonexistent".to_string(),
            subnet_cidr: "10.0.61.0/24".to_string(),
            gateway_ip: "10.0.61.1".to_string(),
            runtime_status: "ensured".to_string(),
            vni: Some(100),
            tenant_mtu: Some(1380),
            fabric_plan_generation: Some(1),
            binding_generation: Some(1),
            l2: crate::state::TopologyL2::default(),
        }
    }

    #[tokio::test]
    async fn delete_topology_continues_local_teardown_when_fabric_removal_fails() {
        let dir = tempfile::tempdir().unwrap();
        let executor = LinuxExecutor::new(dir.path().join("runtime"))
            .with_dhcp_store(DhcpStore::new(
                dir.path().join("dhcp-state"),
                dir.path().join("run"),
            ))
            .with_fabric(Arc::new(FailingFabricHandle));
        // Local teardown targets objects that do not exist on this host, so
        // every local step is a no-op — the assertion is that the fabric
        // failure does NOT abort the delete (previously it failed forever).
        let outcome = executor
            .delete_topology("net-m5", &fabric_backed_state())
            .await
            .expect("delete must succeed despite persistent fabric errors");
        // The fabric-half failure must be reported truthfully (n11) so the
        // handler can count the remove metric as a failure.
        assert!(
            matches!(outcome.fabric_removed, Some(Err(_))),
            "a failed fabric removal must surface in the DeleteOutcome, got {:?}",
            outcome.fabric_removed
        );
    }

    #[tokio::test]
    async fn delete_topology_skips_fabric_removal_when_provider_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let executor = LinuxExecutor::new(dir.path().join("runtime")).with_dhcp_store(
            DhcpStore::new(dir.path().join("dhcp-state"), dir.path().join("run")),
        );
        let outcome = executor
            .delete_topology("net-m5", &fabric_backed_state())
            .await
            .expect("delete must succeed when the fabric provider is disabled");
        // No teardown was attempted (the provider cannot even be asked), so
        // there is no removal outcome to count.
        assert!(outcome.fabric_removed.is_none());
    }

    #[tokio::test]
    async fn fabric_owned_reports_provider_disabled_when_disabled() {
        let executor = LinuxExecutor::new(std::env::temp_dir());
        assert_eq!(
            executor
                .fabric_owned("net-1")
                .await
                .expect("ownership lookup must not fail when disabled"),
            FabricOwnership::ProviderDisabled,
            "a disabled provider cannot observe ownership — the caller must warn, \
             not treat it as not-owned"
        );
    }

    // ---- bounded dnsmasq exit wait (m8 race) --------------------------------

    #[tokio::test]
    async fn wait_for_process_exit_returns_true_once_the_checker_reports_gone() {
        // The "process" reports alive for the first 3 probes, then exits.
        let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = probes.clone();
        let exited = LinuxExecutor::wait_for_process_exit(
            move || {
                let p = seen.clone();
                async move { p.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 }
            },
            Duration::from_secs(1),
        )
        .await;
        assert!(
            exited,
            "the wait must succeed once the checker reports gone"
        );
        assert!(
            probes.load(std::sync::atomic::Ordering::Relaxed) >= 4,
            "the checker must have been polled past the last alive report"
        );
    }

    #[tokio::test]
    async fn wait_for_process_exit_gives_up_at_the_budget_when_never_exiting() {
        let started = std::time::Instant::now();
        let exited =
            LinuxExecutor::wait_for_process_exit(|| async { true }, Duration::from_millis(50))
                .await;
        assert!(
            !exited,
            "a process that never exits must exhaust the budget, not hang"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the wait must give up at (not far past) the budget, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn dnsmasq_args_use_equals_form_required_by_dnsmasq() {
        let args = LinuxExecutor::dnsmasq_args(
            std::path::Path::new("/run/chv/nwd/dnsmasq-net.conf"),
            std::path::Path::new("/run/chv/nwd/dnsmasq-net.pid"),
            std::path::Path::new("/run/chv/nwd/dnsmasq-net.leases"),
        );

        assert_eq!(
            args,
            [
                "--conf-file=/run/chv/nwd/dnsmasq-net.conf".to_string(),
                "--pid-file=/run/chv/nwd/dnsmasq-net.pid".to_string(),
                "--dhcp-leasefile=/run/chv/nwd/dnsmasq-net.leases".to_string(),
            ]
        );
    }

    #[test]
    fn parser_extracts_enslaved_member_names_not_ifindexes() {
        // Real `ip link show master <br>` output shapes (iproute2 6.x).
        // Field 0 is the ifindex (`355:`); the member name is field 1,
        // with an optional veth `@peer` suffix and a trailing colon.
        let veth_line =
            "355: vA@vB: <BROADCAST,MULTICAST,M-DOWN> mtu 1500 qdisc noop master brnet state DOWN mode DEFAULT group default qlen 1000";
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line(veth_line),
            Some("vA".to_string())
        );

        let tap_line =
            "388: tap-12ab: <BROADCAST,MULTICAST> mtu 1500 qdisc noop master brnet state UP mode DEFAULT group default qlen 1000";
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line(tap_line),
            Some("tap-12ab".to_string())
        );

        // Blank / non-member lines must not yield a member name.
        assert_eq!(LinuxExecutor::parse_ip_link_master_line(""), None);
        assert_eq!(LinuxExecutor::parse_ip_link_master_line("    "), None);

        // Continuation lines inside `ip link show` output must not be parsed as
        // members: their tokens could widen the CHV-owned guard set to a real
        // host interface (round-4 finding).
        let continuation_mac =
            "    link/ether 72:6a:73:3d:a7:9f brd ff:ff:ff:ff:ff:ff permaddr 72:6a:73:3d:a7:9f";
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line(continuation_mac),
            None
        );
        let continuation_altname = "    altname enp0s18";
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line(continuation_altname),
            None
        );
        let continuation_inet = "    inet 10.200.1.1/24 brd 10.200.1.255 scope global br0";
        assert_eq!(
            LinuxExecutor::parse_ip_link_master_line(continuation_inet),
            None
        );
    }

    /// End-to-end proof that `owned_ifaces_for_bridge` returns the bridge plus
    /// its real enslaved members (guards the B1 parser regression). Requires
    /// root + `ip`; skipped on CI, run against a real host via:
    ///   sudo the built lib test binary -- --ignored --exact \
    ///     executor::tests::owned_ifaces_resolves_bridge_and_enslaved_members
    #[tokio::test]
    #[ignore = "requires root + iproute2"]
    async fn owned_ifaces_resolves_bridge_and_enslaved_members() {
        use std::process::Command as StdCommand;

        fn sh(args: &[&str]) {
            let status = StdCommand::new("ip")
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("spawn ip");
            assert!(status.success(), "ip {:?} failed with {:?}", args, status);
        }

        // Collision-averse, IFNAMSIZ-safe run suffix (16-bit pid + 16-bit
        // sub-second clock), so a leaked resource from a prior crashed run
        // cannot collide with ours.
        let u = {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            format!("{:04x}{:04x}", std::process::id() & 0xffff, nanos & 0xffff)
        };
        let br = format!("brt{u}");
        let veth_name = format!("vt{u}");
        let peer_name = format!("vtx{u}");
        assert!(br.len() <= 15 && veth_name.len() <= 15 && peer_name.len() <= 15);

        // Best-effort cleanup of the bridge AND the veth pair on panic/success,
        // so ensl ports do not leak. Bound here, before any setup command, so a
        // mid-setup panic still unwinds through it.
        struct Cleanup {
            links: Vec<String>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for link in self.links.iter().rev() {
                    let _ = StdCommand::new("ip")
                        .args(["link", "del", "dev", link])
                        .status();
                }
            }
        }
        let _cleanup = Cleanup {
            links: vec![br.clone(), veth_name.clone()],
        };

        sh(&["link", "add", &br, "type", "bridge"]);
        sh(&[
            "link", "add", &veth_name, "type", "veth", "peer", "name", &peer_name,
        ]);
        sh(&["link", "set", &veth_name, "master", &br]);

        let owned = LinuxExecutor::owned_ifaces_for_bridge(&br).await.unwrap();
        // The owned set must be EXACTLY the bridge + the enslaved veth (sorted):
        // any continuation-line token (e.g. `altname`, MAC octets) would make
        // this fail on a real host, proving the parser never widens the
        // CHV-owned guard set (round-4 finding, #227 host-safety boundary).
        let mut expected = vec![br.clone(), veth_name.clone()];
        expected.sort();
        assert_eq!(owned, expected, "owned set must be exactly {{br, veth}}");
    }

    /// End-to-end proof against real iproute2/kernel that the shared TAP
    /// deletion helper detaches both multiqueue and plain taps through
    /// `detach_vm_nic` and `compensate_attach` without leaking. Requires root
    /// + `ip`; run ONLY inside an isolated network namespace, e.g.:
    ///   unshare -n cargo test -p chv-nwd-core --lib \
    ///     executor::tests::tap_delete_detaches_real_multiqueue_and_plain_taps \
    ///     -- --ignored --exact
    #[tokio::test]
    #[ignore = "requires root + iproute2; run inside isolated netns (unshare -n)"]
    async fn tap_delete_detaches_real_multiqueue_and_plain_taps() {
        use std::os::unix::fs::MetadataExt;
        use std::process::Command as StdCommand;

        // Safety: refuse to create/delete any links unless this process is in
        // its own network namespace (e.g. accidental host `--ignored` run).
        {
            let self_ns =
                std::fs::metadata("/proc/self/ns/net").expect("read /proc/self/ns/net metadata");
            let init_ns =
                std::fs::metadata("/proc/1/ns/net").expect("read /proc/1/ns/net metadata");
            assert_ne!(
                (self_ns.dev(), self_ns.ino()),
                (init_ns.dev(), init_ns.ino()),
                "refusing to run real TAP test in the initial network namespace; \
                 run inside an isolated `unshare -n` namespace"
            );
        }

        fn sh(args: &[&str]) {
            let status = StdCommand::new("ip")
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("spawn ip");
            assert!(status.success(), "ip {:?} failed with {:?}", args, status);
        }

        fn link_exists(name: &str) -> bool {
            StdCommand::new("ip")
                .args(["link", "show", "dev", name])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        }

        // Collision-averse nic IDs derive distinct IFNAMSIZ-safe tap names.
        let u = {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            format!("{:04x}{:04x}", std::process::id() & 0xffff, nanos & 0xffff)
        };
        let multi_nic = format!("tap-test-multi-{u}");
        let plain_nic = format!("tap-test-plain-{u}");
        let multi_tap = LinuxExecutor::tap_name_for_nic(&multi_nic);
        let plain_tap = LinuxExecutor::tap_name_for_nic(&plain_nic);
        assert!(multi_tap.len() <= 15 && plain_tap.len() <= 15);
        assert!(!link_exists(&multi_tap), "pre-existing link {multi_tap}");
        assert!(!link_exists(&plain_tap), "pre-existing link {plain_tap}");

        // Best-effort cleanup on panic/success. Use `ip link del`, which
        // removes either queue mode, so a failed assertion cannot leak a tap.
        struct Cleanup {
            links: Vec<String>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for link in self.links.iter().rev() {
                    let _ = StdCommand::new("ip")
                        .args(["link", "del", "dev", link])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
        }
        let _cleanup = Cleanup {
            links: vec![multi_tap.clone(), plain_tap.clone()],
        };

        let dir = tempfile::tempdir().unwrap();
        let executor = LinuxExecutor::new(dir.path().join("runtime"));
        let ownership = chv_common::AttachmentOwnership {
            vm_id: "vm-tap-detach".to_string(),
            operation_id: None,
            requester: None,
        };

        // 1. detach_vm_nic: real multiqueue TAP created with tap_create_args.
        let create_multi = LinuxExecutor::tap_create_args(&multi_tap, true);
        let create_multi_refs: Vec<&str> = create_multi.iter().map(String::as_str).collect();
        sh(&create_multi_refs);
        assert_eq!(
            LinuxExecutor::query_tap_queue_mode_with_program("ip", &multi_tap)
                .await
                .unwrap(),
            Some(TapQueueMode::MultiQueue),
            "live query must detect IFF_MULTI_QUEUE"
        );
        executor
            .detach_vm_nic(&multi_nic, ownership.clone())
            .await
            .expect("detach_vm_nic must delete a live multiqueue tap");
        assert!(!link_exists(&multi_tap), "multiqueue tap leaked");
        assert_eq!(
            LinuxExecutor::query_tap_queue_mode_with_program("ip", &multi_tap)
                .await
                .unwrap(),
            None,
            "detached tap query must report absent"
        );
        executor
            .detach_vm_nic(&multi_nic, ownership.clone())
            .await
            .expect("detaching an already-absent tap must stay Ok");

        // 2. detach_vm_nic: plain TAP preserves existing behavior. Give it a
        // real alias containing `multi_queue` (iproute2 prints alias after
        // the tun block) to prove the parser does not misclassify it.
        let create_plain = LinuxExecutor::tap_create_args(&plain_tap, false);
        let create_plain_refs: Vec<&str> = create_plain.iter().map(String::as_str).collect();
        sh(&create_plain_refs);
        sh(&[
            "link",
            "set",
            "dev",
            &plain_tap,
            "alias",
            "foo multi_queue bar",
        ]);
        assert_eq!(
            LinuxExecutor::query_tap_queue_mode_with_program("ip", &plain_tap)
                .await
                .unwrap(),
            Some(TapQueueMode::Plain),
            "plain tap alias containing multi_queue must not be misclassified"
        );
        executor
            .detach_vm_nic(&plain_nic, ownership)
            .await
            .expect("detach_vm_nic must delete a live plain tap");
        assert!(!link_exists(&plain_tap), "plain tap leaked");

        // 3. compensate_attach rollback of a freshly created multiqueue tap.
        sh(&create_multi_refs);
        executor
            .compensate_attach(&multi_tap, true, None, None)
            .await
            .expect("compensate_attach must delete a created multiqueue tap");
        assert!(
            !link_exists(&multi_tap),
            "compensated multiqueue tap leaked"
        );
        executor
            .compensate_attach(&multi_tap, true, None, None)
            .await
            .expect("compensating an already-absent tap must stay Ok");

        // 4. compensate_attach rollback of a freshly created plain tap.
        sh(&create_plain_refs);
        executor
            .compensate_attach(&plain_tap, true, None, None)
            .await
            .expect("compensate_attach must delete a created plain tap");
        assert!(!link_exists(&plain_tap), "compensated plain tap leaked");
    }

    #[tokio::test]
    async fn add_dhcp_host_propagates_write_failure_and_rollback_restores_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let store = DhcpStore::new(dir.path().join("state"), dir.path().join("run"));
        let executor =
            LinuxExecutor::new(dir.path().join("runtime")).with_dhcp_store(store.clone());
        let network_id = "net-exec-dhcp";
        store
            .attach_host(network_id, "02:00:00:00:01:01", "10.1.0.10", "")
            .await
            .unwrap();
        let path = store.hosts_path(network_id);
        let before = tokio::fs::read_to_string(&path).await.unwrap();

        // A hosts write failure propagates out of the executor's attach helper
        // instead of being logged and ignored.
        store.fail_next_hosts_write();
        let err = executor
            .add_dhcp_host(network_id, "02:00:00:00:01:02", "10.1.0.11", "")
            .await
            .expect_err("DHCP write failure must abort attach");
        assert!(matches!(err, ChvError::Io { .. }), "got {err:?}");
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), before);

        // A successful reservation plus rollback of a reused-tap outcome
        // (tap_created=false, no prior tap state means no ip commands run)
        // restores the previous hosts file without deleting the tap.
        let undo = executor
            .add_dhcp_host(network_id, "02:00:00:00:01:02", "10.1.0.11", "")
            .await
            .unwrap();
        let outcome = AttachVmNicOutcome {
            namespace_handle: "ns-net-exec-dhcp".to_string(),
            tap_handle: "tap-existing-reused".to_string(),
            tap_created: false,
            prior_tap: None,
            dhcp_undo: Some(undo),
        };
        executor
            .rollback_attach_vm_nic(
                "nic-exec",
                &outcome,
                chv_common::AttachmentOwnership {
                    vm_id: "vm-exec".to_string(),
                    operation_id: None,
                    requester: None,
                },
            )
            .await
            .expect("rollback must revert the DHCP transaction");
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), before);
    }

    #[tokio::test]
    async fn owned_ifaces_fails_closed_when_bridge_missing() {
        let err = LinuxExecutor::owned_ifaces_for_bridge("definitely-not-a-bridge-xyz")
            .await
            .unwrap_err();
        match err {
            ChvError::NotFound { resource, .. } => {
                assert_eq!(resource, "bridge");
            }
            other => panic!("expected NotFound, got {:?}", other),
        }
    }

    // ---- #1252b: effective network MTU on bridge/VLAN/TAP/dnsmasq -------

    #[test]
    fn effective_mtu_defaults_to_1500_and_validates_range() {
        assert_eq!(
            LinuxExecutor::effective_mtu_or_default(None).unwrap(),
            BRIDGE_ONLY_DEFAULT_MTU
        );
        assert_eq!(
            LinuxExecutor::effective_mtu_or_default(Some(0)).unwrap(),
            BRIDGE_ONLY_DEFAULT_MTU
        );
        assert_eq!(
            LinuxExecutor::effective_mtu_or_default(Some(1280)).unwrap(),
            1280
        );
        assert_eq!(
            LinuxExecutor::effective_mtu_or_default(Some(9000)).unwrap(),
            9000
        );
        for invalid in [1, 1279, 9001, u32::MAX] {
            let err = LinuxExecutor::effective_mtu_or_default(Some(invalid)).unwrap_err();
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "mtu {invalid} must fail closed, got {err:?}"
            );
        }
    }

    #[test]
    fn requested_topology_mtu_defaults_and_validates_range() {
        assert_eq!(
            LinuxExecutor::requested_topology_mtu(0).unwrap(),
            BRIDGE_ONLY_DEFAULT_MTU
        );
        assert_eq!(LinuxExecutor::requested_topology_mtu(1400).unwrap(), 1400);
        assert_eq!(LinuxExecutor::requested_topology_mtu(9000).unwrap(), 9000);
        for invalid in [1, 1279, 9001] {
            let err = LinuxExecutor::requested_topology_mtu(invalid).unwrap_err();
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "topology mtu {invalid} must fail closed, got {err:?}"
            );
        }
    }

    #[test]
    fn link_mtu_args_enforce_bridge_vlan_and_tap_mtu() {
        assert_eq!(
            link_mtu_args("br-plain", 1500),
            vec![
                "link".to_string(),
                "set".to_string(),
                "dev".to_string(),
                "br-plain".to_string(),
                "mtu".to_string(),
                "1500".to_string(),
            ]
        );
        assert_eq!(
            link_mtu_args("eno1.100", 1400),
            vec![
                "link".to_string(),
                "set".to_string(),
                "dev".to_string(),
                "eno1.100".to_string(),
                "mtu".to_string(),
                "1400".to_string(),
            ]
        );
        assert_eq!(
            link_mtu_args("tap-12ab", 1380),
            vec![
                "link".to_string(),
                "set".to_string(),
                "dev".to_string(),
                "tap-12ab".to_string(),
                "mtu".to_string(),
                "1380".to_string(),
            ]
        );
    }

    #[test]
    fn topology_dnsmasq_config_always_advertises_effective_option_26() {
        let hosts = std::path::Path::new("/var/lib/chv/nwd/dhcp/dnsmasq-net-mtu.hosts");
        for (requested, expected) in [
            (None, "dhcp-option=26,1500"),
            (Some(0), "dhcp-option=26,1500"),
            (Some(1280), "dhcp-option=26,1280"),
            (Some(1380), "dhcp-option=26,1380"),
            (Some(9000), "dhcp-option=26,9000"),
        ] {
            let config = LinuxExecutor::render_topology_dnsmasq_config(
                hosts,
                "br-mtu",
                "10.0.70.0/24",
                "10.0.70.1",
                requested,
            )
            .unwrap();
            assert!(
                config.lines().any(|line| line == expected),
                "requested {requested:?} must advertise {expected}: {config}"
            );
            assert_eq!(
                config
                    .lines()
                    .filter(|line| line.starts_with("dhcp-option=26,"))
                    .count(),
                1,
                "exactly one option 26 line must be rendered: {config}"
            );
            assert!(config.contains("interface=br-mtu\n"));
            assert!(config.contains("dhcp-range=10.0.70.50,10.0.70.205,255.255.255.0,12h"));
        }

        for invalid in [Some(1), Some(1279), Some(9001)] {
            let err = LinuxExecutor::render_topology_dnsmasq_config(
                hosts,
                "br-mtu",
                "10.0.70.0/24",
                "10.0.70.1",
                invalid,
            )
            .unwrap_err();
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "invalid dnsmasq MTU {invalid:?} must fail closed, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn ensure_topology_rejects_invalid_mtu_before_host_commands() {
        let executor = LinuxExecutor::new(std::env::temp_dir());
        for invalid in [1, 1279, 9001] {
            let mut spec = TopologySpec {
                network_id: "net-mtu-invalid".to_string(),
                tenant_id: "t1".to_string(),
                bridge_name: "br-mtu-invalid".to_string(),
                namespace_name: "ns-mtu-invalid".to_string(),
                subnet_cidr: "10.0.71.0/24".to_string(),
                gateway_ip: "10.0.71.1".to_string(),
                ..Default::default()
            };
            spec.mtu = invalid;
            let err = executor
                .ensure_topology(&spec)
                .await
                .expect_err("out-of-range topology mtu must fail closed");
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "invalid topology mtu {invalid} must be rejected before host commands, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn attach_vm_nic_rejects_invalid_mtu_before_touching_taps() {
        let executor = LinuxExecutor::new(std::env::temp_dir());
        for invalid in [1, 1279, 9001] {
            let err = executor
                .attach_vm_nic(
                    "net-mtu-invalid",
                    "nic-mtu-invalid",
                    "vm-mtu-invalid",
                    "br-mtu-invalid",
                    Some(invalid),
                    "02:00:00:00:00:01",
                    "10.0.72.10",
                    "",
                    false,
                )
                .await
                .expect_err("out-of-range attach mtu must fail closed");
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "invalid attach mtu {invalid} must be rejected before touching a TAP, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn reassert_tenant_mtu_rejects_invalid_explicit_mtu_before_host_commands() {
        let executor = LinuxExecutor::new(std::env::temp_dir());
        for invalid in [1, 1279, 9001] {
            let err = executor
                .reassert_tenant_mtu(
                    "net-mtu-invalid",
                    "br-mtu-invalid",
                    "10.0.73.0/24",
                    "10.0.73.1",
                    Some(invalid),
                )
                .await
                .expect_err("out-of-range reassert mtu must fail closed");
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "invalid reassert mtu {invalid} must be rejected before host commands, got {err:?}"
            );
        }
    }
}

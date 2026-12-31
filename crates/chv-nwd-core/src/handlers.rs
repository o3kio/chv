use crate::dhcp::DhcpStore;
use crate::ebpf::{self, EbpfManager};
use crate::executor::{
    AttachVmNicOutcome, FabricOwnership, NetworkExecutor, OverlayStatusInfo, TopologyApplyResult,
};
use crate::policy_store::{PolicyStore, StoredPolicies};
use crate::state::{TopologyL2, TopologyState, TopologyTable};
use crate::topology_store::TopologyStore;
use chv_errors::ChvError;
use chv_nwd_api::chv_nwd_api as proto;
use chv_observability::{operation_span, Metrics};
use dashmap::DashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;
use tonic::{Request, Response, Status};
use tracing::{error, info, warn};

/// Last successfully applied CHV firewall/NAT policy for a network, used to
/// re-scope the CHV-owned interface guard set when a VM NIC attaches so the
/// new interface is covered by CHV default-deny.
#[derive(Clone, Default)]
struct AppliedPolicies {
    firewall: Option<Vec<u8>>,
    firewall_version: Option<String>,
    nat: Option<Vec<u8>>,
    nat_version: Option<String>,
}

/// In-memory rejection markers for policies that failed pre-journal validation.
///
/// The rejected payload is deliberately NOT stored in `policy_state`: that map
/// is the desired state the durable journal snapshots, and a rejected half must
/// never overwrite the last valid entry (otherwise a post-restart attach would
/// find nothing to re-scope). Instead the marker makes `refresh_policy_scope`
/// refuse a NIC attach until a valid policy replaces it — fail-closed while the
/// last valid policy stays durable and recoverable.
#[derive(Clone, Default)]
struct RejectedPolicies {
    firewall: bool,
    nat: bool,
}

/// Best-effort in-memory metadata for a port attached through this nwd
/// process. nwd has no persistent attachment registry (the runtime's
/// `vm-config.json` is authoritative), so detach validates MAC ownership
/// against this resolved metadata when the attach happened in this process
/// and otherwise preserves legacy/idempotent detach behavior.
#[derive(Clone, Debug)]
struct AttachmentMetadata {
    vm_id: String,
    network_id: String,
    mac_address: Option<String>,
    /// Attach outcome retained in-process so an explicit caller-side rollback
    /// can restore a reused tap and revert DHCP without deleting the tap.
    rollback_outcome: Option<AttachVmNicOutcome>,
}

/// Build the durable snapshot from the in-memory desired state, dropping a half
/// that does not validate.
///
/// Defense in depth: the rejection path only sets [`RejectedPolicies`] and never
/// writes `policy_state`, so this should be a no-op today. It stays because a
/// future writer (or a restored/regressed desired state) must not leak an
/// unapplicable half into the journal through an update of the other half:
/// fail-closed recovery would replay it and crash-loop nwd (the B9 poison
/// class).
fn durable_snapshot(applied: &AppliedPolicies) -> StoredPolicies {
    let firewall = applied
        .firewall
        .clone()
        .filter(|json| crate::firewall::validate_firewall_policy(json).is_ok());
    let nat = applied
        .nat
        .clone()
        .filter(|json| crate::firewall::validate_nat_policy(json).is_ok());
    StoredPolicies {
        firewall_version: firewall.as_ref().and(applied.firewall_version.clone()),
        firewall,
        nat_version: nat.as_ref().and(applied.nat_version.clone()),
        nat,
    }
}

fn non_empty_trimmed(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// #1398: typed pre-staging refusal for a tagged access-mode topology on a
/// host whose kernel cannot prove 8021q VLAN link support.
fn vlan_unsupported_error(network_id: &str, vlan_id: u32, uplink_iface: &str) -> ChvError {
    ChvError::Precondition {
        code: "VLAN_UNSUPPORTED".to_string(),
        reason: format!(
            "network {network_id} requests VLAN {vlan_id} on uplink {uplink_iface:?} but this \
             host kernel cannot realize 8021q VLAN links; install/enable the 8021q module and \
             restart nwd, or disable network.vlan on this node"
        ),
    }
}

/// Ownership is nwd's local fact, not control-plane intent: the CP never
/// sends `vlan_device_owned`. Carry the stored bit forward on a same-identity
/// re-ensure so the idempotency comparison and the journal rewrite cannot
/// forget that nwd created the subinterface.
fn preserve_vlan_device_ownership(existing: Option<&TopologyL2>, spec: &mut proto::TopologySpec) {
    let Some(existing) = existing else {
        return;
    };
    if existing.vlan_device_owned
        && existing.vlan_id == spec.vlan_id
        && existing.uplink_iface.as_deref() == non_empty_trimmed(&spec.uplink_iface).as_deref()
    {
        spec.vlan_device_owned = true;
    }
}

pub struct NetworkServiceImpl<E: NetworkExecutor> {
    executor: Arc<E>,
    topologies: Arc<TopologyTable>,
    metrics: Arc<Metrics>,
    security_policies: Arc<DashMap<String, proto::SecurityPolicy>>,
    rate_limit_policies: Arc<DashMap<String, proto::RateLimitPolicy>>,
    policy_state: Arc<DashMap<String, AppliedPolicies>>,
    rejected_policies: Arc<DashMap<String, RejectedPolicies>>,
    ebpf: Arc<dyn EbpfManager>,
    /// Counter tracking eBPF program load failures.
    ebpf_load_failures: Arc<AtomicU32>,
    /// Durable bridge-only topology journal (rc.8 blocker B9). `None` in unit
    /// tests and in any composition that has not opted in; the production
    /// daemon always wires it (see `cmd/chv-nwd/src/main.rs`).
    topology_store: Option<Arc<TopologyStore>>,
    /// Durable firewall/NAT policy journal (rc.8 B9 follow-up). Re-applied on
    /// recovery so a restart or reboot restores the interface guard set
    /// instead of leaving attached guests outside default-deny.
    policy_store: Option<Arc<PolicyStore>>,
    /// Serializes policy-journal updates with the in-memory `policy_state`
    /// mutation so concurrent firewall/NAT RPCs cannot persist a half pair.
    policy_persist: AsyncMutex<()>,
    /// Serializes fabric datapath mutations (overlay apply/rollback and the
    /// ensure path's fabric apply) so one operation's guard-refresh rollback
    /// cannot tear down a concurrent operation's overlay.
    fabric_ops: AsyncMutex<()>,
    /// E03: `[network]` config (feature gate + declared uplinks). Default is
    /// the fail-closed empty configuration, so a composition that does not
    /// opt in refuses every access-mode VLAN request.
    network_features: chv_config::NetworkFeatures,
    /// Read-only proof that this host kernel can realize 8021q VLAN links
    /// (#1398). Production uses [`chv_common::vlan_support::probe_vlan_8021q_support`];
    /// tests inject a deterministic answer so refusal behavior is independent
    /// of the CI host's kernel modules.
    vlan_support_probe: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Serialized per-network DHCP hosts-file persistence. Production uses the
    /// default state dir; tests can inject a tempdir store shared with the
    /// executor.
    dhcp: DhcpStore,
    /// Per-network serialization for tap/DHCP/policy mutation RPCs
    /// (attach/detach/delete/DHCP scope) so one operation's rollback cannot
    /// interleave with another operation on the same network. Map entries are
    /// weakly held and pruned.
    nic_ops:
        Arc<std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<AsyncMutex<()>>>>>,
    /// Resolved metadata for ports attached by this daemon process, keyed by
    /// `(nic_id, network_id)`. Used to reject mismatched detach identities and
    /// removed after a successful detach.
    attachment_metadata: Arc<DashMap<(String, String), AttachmentMetadata>>,
}

impl<E: NetworkExecutor> NetworkServiceImpl<E> {
    pub fn new(executor: Arc<E>, topologies: Arc<TopologyTable>, metrics: Arc<Metrics>) -> Self {
        Self {
            executor,
            topologies,
            metrics,
            security_policies: Arc::new(DashMap::new()),
            rate_limit_policies: Arc::new(DashMap::new()),
            policy_state: Arc::new(DashMap::new()),
            rejected_policies: Arc::new(DashMap::new()),
            ebpf: Arc::new(ebpf::NoopEbpfManager),
            ebpf_load_failures: Arc::new(AtomicU32::new(0)),
            topology_store: None,
            policy_store: None,
            policy_persist: AsyncMutex::new(()),
            fabric_ops: AsyncMutex::new(()),
            network_features: chv_config::NetworkFeatures::default(),
            vlan_support_probe: Arc::new(chv_common::vlan_support::probe_vlan_8021q_support),
            dhcp: DhcpStore::default(),
            nic_ops: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            attachment_metadata: Arc::new(DashMap::new()),
        }
    }

    /// Inject an eBPF manager (tests use failing managers to exercise attach
    /// rollback).
    pub fn set_ebpf_manager(&mut self, ebpf: Arc<dyn EbpfManager>) {
        self.ebpf = ebpf;
    }

    /// Inject a DHCP store (tests share a tempdir store with the executor).
    pub fn set_dhcp_store(&mut self, dhcp: DhcpStore) {
        self.dhcp = dhcp;
    }

    pub fn dhcp_store(&self) -> DhcpStore {
        self.dhcp.clone()
    }

    fn network_op_lock(&self, network_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self
            .nic_ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = map.get(network_id).and_then(std::sync::Weak::upgrade) {
            return existing;
        }
        let created = Arc::new(AsyncMutex::new(()));
        map.insert(network_id.to_string(), Arc::downgrade(&created));
        created
    }

    /// E03: opt into access-mode VLAN realization with the operator's
    /// `[network]` section. Omitting this call leaves the gate off and no
    /// declared uplinks, so every tagged/cluster request fails closed.
    pub fn set_network_features(&mut self, features: chv_config::NetworkFeatures) {
        self.network_features = features;
    }

    /// Override the host 8021q VLAN support probe (#1398). Production uses the
    /// read-only host probe; tests inject a deterministic result.
    pub fn set_vlan_support_probe(&mut self, probe: impl Fn() -> bool + Send + Sync + 'static) {
        self.vlan_support_probe = Arc::new(probe);
    }

    /// Opt into the durable bridge-only topology journal. Production wiring
    /// calls this once before serving; tests that do not care leave it unset.
    pub fn set_topology_store(&mut self, store: Arc<TopologyStore>) {
        self.topology_store = Some(store);
    }

    /// Opt into the durable policy journal (rc.8 B9 follow-up). Production
    /// wiring calls this alongside [`Self::set_topology_store`].
    pub fn set_policy_store(&mut self, store: Arc<PolicyStore>) {
        self.policy_store = Some(store);
    }

    /// Persist the applied bridge-only spec, or drop a stale bridge-only entry
    /// when the topology is now fabric-backed. Fabric plans are deliberately
    /// not journaled: the stretched-L2 provider owns its durable surface and
    /// claiming recovery here would be false.
    async fn journal_topology(&self, spec: &proto::TopologySpec) -> Result<(), ChvError> {
        let Some(store) = self.topology_store.as_ref() else {
            return Ok(());
        };
        if spec.fabric.is_some() {
            store.remove(&spec.network_id).await
        } else {
            store.persist(spec).await
        }
    }

    async fn forget_topology(&self, network_id: &str) -> Result<(), ChvError> {
        let Some(store) = self.topology_store.as_ref() else {
            return Ok(());
        };
        store.remove(network_id).await
    }

    /// Drop the durable policy for a network. A failure fails the delete
    /// closed: a stale policy re-applied after a restart against a re-created
    /// network with the same id would be the #227 S5 residue class.
    async fn forget_policies(&self, network_id: &str) -> Result<(), ChvError> {
        let Some(store) = self.policy_store.as_ref() else {
            return Ok(());
        };
        store.remove(network_id).await
    }

    /// Drop the durable exposure journal for a deleted network. A failure fails
    /// the delete closed for the same reason as `forget_topology`: a surviving
    /// entry would replay the deleted network's DNAT on the next restart.
    async fn forget_exposures(&self, network_id: &str) -> Result<(), ChvError> {
        self.executor.forget_exposures(network_id).await
    }

    /// Record the requested firewall half durably before the executor apply.
    /// Mutating the in-memory pair and taking the persistence snapshot under
    /// one lock keeps a concurrent NAT RPC from persisting a half pair. The
    /// in-memory record is kept even when the journal write fails, so a later
    /// NIC attach still re-scopes; the RPC itself reports the write failure.
    async fn record_firewall_policy(
        &self,
        network_id: &str,
        policy_json: &[u8],
        policy_version: &str,
    ) -> Result<(), ChvError> {
        // Hold the lock across the persist: releasing it before the write
        // would let a concurrent NAT snapshot land first and then be
        // overwritten by this older firewall-only snapshot.
        let _guard = self.policy_persist.lock().await;
        // Re-verify ownership under the lock: a concurrent delete may have
        // removed the topology between the handler's check and this call.
        // Persisting now would leave a durable policy for a deleted network,
        // which a later re-create could inherit after a restart (#227 S5).
        if self.topologies.get(network_id).is_none() {
            return Err(ChvError::NotFound {
                resource: "topology".to_string(),
                id: network_id.to_string(),
            });
        }
        let snapshot = {
            let mut applied = self.policy_state.entry(network_id.to_string()).or_default();
            applied.firewall = Some(policy_json.to_vec());
            applied.firewall_version = Some(policy_version.to_string());
            // Clear the rejection marker only after the desired state is
            // committed. Clearing it first would open a window where an attach
            // finds neither a marker nor a policy and proceeds unguarded.
            if let Some(mut rejected) = self.rejected_policies.get_mut(network_id) {
                rejected.firewall = false;
            }
            durable_snapshot(&applied)
        };
        match self.policy_store.as_ref() {
            Some(store) => store.persist(network_id, &snapshot).await,
            None => Ok(()),
        }
    }

    /// Record the requested NAT half durably (see `record_firewall_policy`).
    async fn record_nat_policy(
        &self,
        network_id: &str,
        policy_json: &[u8],
        policy_version: &str,
    ) -> Result<(), ChvError> {
        let _guard = self.policy_persist.lock().await;
        // Re-verify ownership under the lock: a concurrent delete may have
        // removed the topology between the handler's check and this call.
        // Persisting now would leave a durable policy for a deleted network,
        // which a later re-create could inherit after a restart (#227 S5).
        if self.topologies.get(network_id).is_none() {
            return Err(ChvError::NotFound {
                resource: "topology".to_string(),
                id: network_id.to_string(),
            });
        }
        let snapshot = {
            let mut applied = self.policy_state.entry(network_id.to_string()).or_default();
            applied.nat = Some(policy_json.to_vec());
            applied.nat_version = Some(policy_version.to_string());
            // Same commit-then-clear ordering as record_firewall_policy.
            if let Some(mut rejected) = self.rejected_policies.get_mut(network_id) {
                rejected.nat = false;
            }
            durable_snapshot(&applied)
        };
        match self.policy_store.as_ref() {
            Some(store) => store.persist(network_id, &snapshot).await,
            None => Ok(()),
        }
    }

    /// Heal the durable entry on the idempotent ensure path. Persist only when
    /// the journal is missing or differs from the applied spec: core-native
    /// re-ensures every network on each reconciliation tick, and an
    /// unconditional rewrite would fsync the journal every ~10 s per network.
    async fn repair_topology(&self, spec: &proto::TopologySpec) -> Result<(), ChvError> {
        let Some(store) = self.topology_store.as_ref() else {
            return Ok(());
        };
        if spec.fabric.is_some() {
            return store.remove(&spec.network_id).await;
        }
        match store.load(&spec.network_id).await {
            Ok(Some(journaled)) if &journaled == spec => Ok(()),
            Ok(_) => store.persist(spec).await,
            Err(e) => {
                // A corrupt entry is healed by the authoritative applied
                // spec; an I/O failure resurfaces on the persist below.
                warn!(
                    network_id = %spec.network_id,
                    error = %e,
                    "topology journal entry unreadable on the idempotent ensure path; rewriting it"
                );
                store.persist(spec).await
            }
        }
    }

    /// Re-apply every journaled bridge-only topology before the server starts
    /// accepting RPCs (rc.8 blocker B9). The in-memory [`TopologyTable`] is
    /// rebuilt from the journal, so a later `SetFirewallPolicy` finds the
    /// topology instead of failing `NOT_FOUND`.
    ///
    /// Every entry is attempted even when one fails; the first failure still
    /// aborts startup, because serving with a partial table is exactly the
    /// silent-degradation failure this journal exists to eliminate.
    pub async fn recover_topologies(&self) -> Result<(), ChvError> {
        let Some(store) = self.topology_store.as_ref() else {
            return Ok(());
        };
        let specs = store.load_all().await?;
        if specs.is_empty() {
            return Ok(());
        }
        info!(
            count = specs.len(),
            dir = %store.dir().display(),
            "recovering journaled network topologies"
        );

        // #1398: prove 8021q support for every tagged topology that recovery
        // will actually re-apply before invoking the executor at all. A
        // partial recovery would leave host bridges/namespaces staged on a
        // kernel that cannot create VLAN links. Gate-off replay is excluded
        // because it preserves the existing datapath without re-applying it.
        for spec in &specs {
            if spec.fabric.is_some() {
                continue;
            }
            let cluster_l2 = spec.vlan_id.is_some()
                || spec.migratable
                || !spec.l2_segment_id.trim().is_empty()
                || !spec.uplink_iface.trim().is_empty()
                || (!spec.role.trim().is_empty() && spec.role.trim() != "tenant");
            if cluster_l2 && !self.network_features.vlan.enabled {
                continue;
            }
            if let Some(vlan_id) = spec.vlan_id {
                if !(self.vlan_support_probe)() {
                    warn!(
                        network_id = %spec.network_id,
                        vlan_id,
                        uplink = %spec.uplink_iface,
                        "refusing to recover tagged topology: host kernel cannot prove 8021q VLAN support"
                    );
                    return Err(vlan_unsupported_error(
                        &spec.network_id,
                        vlan_id,
                        &spec.uplink_iface,
                    ));
                }
            }
        }

        let mut failures = Vec::new();
        for spec in specs {
            if spec.fabric.is_some() {
                warn!(
                    network_id = %spec.network_id,
                    "journaled fabric topology is not recovered; the stretched-L2 \
                     provider owns that durable surface"
                );
                continue;
            }
            // E03 fail-closed replay: a journal written while access-mode was
            // enabled must not be realized after the operator turned it off.
            let cluster_l2 = spec.vlan_id.is_some()
                || spec.migratable
                || !spec.l2_segment_id.trim().is_empty()
                || !spec.uplink_iface.trim().is_empty()
                || (!spec.role.trim().is_empty() && spec.role.trim() != "tenant");
            if cluster_l2 && !self.network_features.vlan.enabled {
                // F4 (E03 review): disabling the gate must not turn a restart
                // into a crash/respawn loop. The existing host datapath is
                // still present; rebuild the in-memory ownership row from the
                // journal without re-applying it, warn loudly, and keep
                // serving. New access-mode applies stay refused, and an
                // explicit network delete still tears the topology down.
                warn!(
                    network_id = %spec.network_id,
                    "network.vlan is disabled but a journaled access-mode topology exists; \
                     preserving the existing datapath without re-applying it. New VLAN \
                     networks will be refused until the gate is re-enabled"
                );
                let applied = TopologyApplyResult {
                    namespace_handle: spec.namespace_name.clone(),
                    bridge_handle: spec.bridge_name.clone(),
                    tenant_mtu: None,
                    fabric_plan_generation: None,
                    binding_generation: None,
                    vlan_device_owned: spec.vlan_device_owned,
                };
                let state = Self::state_from_apply(&spec, &applied);
                self.topologies.upsert(state.clone());
                if let Err(e) = self.recover_policies(&spec.network_id, &state).await {
                    // H4: this branch exists specifically so a disabled gate
                    // cannot become a restart/respawn loop. Policy recovery is
                    // best-effort here; a failure is loud but does not abort
                    // startup, because the operator's explicit gate-off must
                    // leave the daemon serving the preserved datapath.
                    warn!(
                        network_id = %spec.network_id,
                        error = %e,
                        "failed to recover journaled network policy while network.vlan is \
                         disabled; preserving the existing topology and continuing"
                    );
                }
                continue;
            }
            match self.executor.ensure_topology(&spec).await {
                Ok(applied) => {
                    let state = Self::state_from_apply(&spec, &applied);
                    self.topologies.upsert(state.clone());
                    info!(
                        network_id = %spec.network_id,
                        bridge = %spec.bridge_name,
                        "recovered journaled network topology"
                    );
                    // Policy must re-materialize too (§6.4): nftables survives
                    // a process restart but not a reboot, and the in-memory
                    // record is what re-scopes the guard set on the next NIC
                    // attach. Re-applying here is fail-closed: a policy that
                    // cannot be restored aborts startup rather than serving an
                    // unguarded tenant network.
                    if let Err(e) = self.recover_policies(&spec.network_id, &state).await {
                        error!(
                            network_id = %spec.network_id,
                            error = %e,
                            "failed to recover journaled network policy"
                        );
                        failures.push(format!("{} policy: {e}", spec.network_id));
                    }
                }
                Err(e) => {
                    error!(
                        network_id = %spec.network_id,
                        error = %e,
                        "failed to recover journaled network topology"
                    );
                    failures.push(format!("{}: {e}", spec.network_id));
                }
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(ChvError::Internal {
                reason: format!(
                    "failed to recover {} journaled network topology(ies): {}",
                    failures.len(),
                    failures.join("; ")
                ),
            })
        }
    }

    /// Replay journaled service exposures before the server starts accepting
    /// RPCs. Topologies (and their policies) must already be recovered: an
    /// exposure installs DNAT/forward rules into a network's nft table.
    ///
    /// Only networks with a recovered bridge-only topology are eligible.
    /// Fabric-backed states are excluded even if present: their overlay is not
    /// recovered here, so replaying DNAT would attach rules to a network that
    /// does not exist.
    pub async fn recover_exposures(&self) -> Result<(), ChvError> {
        let recoverable: std::collections::HashSet<String> = self
            .topologies
            .list()
            .into_iter()
            .filter(|state| state.fabric_plan_generation.is_none())
            .map(|state| state.network_id)
            .collect();
        self.executor.recover_exposures(&recoverable).await
    }

    /// Restore and re-apply the last requested firewall/NAT policy for one
    /// recovered topology. A half pair in the journal is treated as corruption
    /// rather than silently dropped: a firewall payload without its version
    /// (or vice versa) would otherwise leave the network unguarded.
    async fn recover_policies(
        &self,
        network_id: &str,
        state: &TopologyState,
    ) -> Result<(), ChvError> {
        let Some(store) = self.policy_store.as_ref() else {
            return Ok(());
        };
        let Some(policies) = store.load(network_id).await? else {
            return Ok(());
        };
        if policies.is_empty() {
            return Ok(());
        }

        let firewall = match (policies.firewall.clone(), policies.firewall_version.clone()) {
            (Some(json), Some(version)) => Some((json, version)),
            (None, None) => None,
            _ => {
                return Err(ChvError::Internal {
                    reason: format!(
                    "policy journal entry for {network_id} has a firewall payload/version mismatch"
                ),
                })
            }
        };
        let nat = match (policies.nat.clone(), policies.nat_version.clone()) {
            (Some(json), Some(version)) => Some((json, version)),
            (None, None) => None,
            _ => {
                return Err(ChvError::Internal {
                    reason: format!(
                        "policy journal entry for {network_id} has a NAT payload/version mismatch"
                    ),
                })
            }
        };

        {
            let mut applied = self.policy_state.entry(network_id.to_string()).or_default();
            applied.firewall = policies.firewall;
            applied.firewall_version = policies.firewall_version;
            applied.nat = policies.nat;
            applied.nat_version = policies.nat_version;
        }

        if let Some((json, version)) = firewall {
            self.executor
                .set_firewall_policy(network_id, &version, &json, &state.bridge_name)
                .await
                .map_err(|e| {
                    // Name the exact file. A payload-level rejection here
                    // means a persisted entry diverged (corruption,
                    // tampering, or a writer that predates RPC validation);
                    // an environmental nft failure is also possible, so the
                    // message must not imply the entry is always the culprit.
                    // Recovery stays fail-closed: removing the entry without
                    // re-applying leaves the base hooks at `policy accept`.
                    ChvError::Internal {
                        reason: format!(
                            "cannot re-apply journaled firewall policy for {network_id} \
                             from {}: {e}; recovery stays fail-closed. Re-apply the \
                             network policy once nwd is serving, or replace that entry's \
                             payload with [] (default-deny) before restarting chv-nwd; \
                             deleting the entry leaves the network unguarded",
                            store.path_for(network_id).display()
                        ),
                    }
                })?;
        }
        if let Some((json, version)) = nat {
            self.executor
                .set_nat_policy(network_id, &version, &json, &state.bridge_name)
                .await
                .map_err(|e| ChvError::Internal {
                    reason: format!(
                        "cannot re-apply journaled NAT policy for {network_id} from {}: \
                         {e}; recovery stays fail-closed. Re-apply the network policy \
                         once nwd is serving, or replace that entry's payload with [] \
                         before restarting chv-nwd",
                        store.path_for(network_id).display()
                    ),
                })?;
        }
        info!(
            network_id = %network_id,
            "recovered journaled network policy"
        );
        Ok(())
    }

    /// Reject an explicit non-default L2 MTU that contradicts the fabric
    /// tenant MTU. Unset/default (`0`/`1500`) adopts the fabric value; an
    /// explicit non-default value must equal a positive fabric tenant MTU.
    /// A value equal to the previously applied fabric tenant MTU is accepted
    /// as an adopted derived value so a fabric MTU change is not mistaken for
    /// an explicit operator conflict.
    fn validate_l2_fabric_mtu_conflict(
        l2_mtu: u32,
        fabric_tenant_mtu: u32,
        previous_tenant_mtu: Option<u32>,
        network_id: &str,
    ) -> Result<(), ChvError> {
        if l2_mtu == 0 || l2_mtu == 1500 {
            return Ok(());
        }
        if previous_tenant_mtu.is_some_and(|previous| previous > 0 && l2_mtu == previous) {
            return Ok(());
        }
        if fabric_tenant_mtu > 0 && l2_mtu == fabric_tenant_mtu {
            return Ok(());
        }
        let fabric = if fabric_tenant_mtu == 0 {
            "unset (plan default)".to_string()
        } else {
            fabric_tenant_mtu.to_string()
        };
        Err(ChvError::InvalidArgument {
            field: "mtu".to_string(),
            reason: format!(
                "network {network_id} configures L2 mtu {l2_mtu} but the fabric tenant MTU is \
                 {fabric}; explicit MTU must match the fabric tenant MTU or stay at the default \
                 1500/0"
            ),
        })
    }

    /// Resolve the effective network MTU: fabric tenant MTU when an overlay
    /// applied one, otherwise the L2/default MTU (1500 when unset/0). Fails
    /// closed on a corrupted out-of-range stored value.
    fn resolve_effective_mtu(fabric_mtu: Option<u32>, l2_mtu: u32) -> Result<u32, ChvError> {
        let mtu = match fabric_mtu.filter(|mtu| *mtu > 0) {
            Some(mtu) => mtu,
            None if l2_mtu == 0 => 1500,
            None => l2_mtu,
        };
        if !(1280..=9000).contains(&mtu) {
            return Err(ChvError::InvalidArgument {
                field: "mtu".to_string(),
                reason: format!("mtu {mtu} is outside the valid range 1280-9000"),
            });
        }
        Ok(mtu)
    }

    fn state_effective_mtu(state: &TopologyState) -> Result<u32, ChvError> {
        Self::resolve_effective_mtu(state.tenant_mtu, state.l2.mtu)
    }

    fn topology_l2_from_spec(spec: &proto::TopologySpec) -> TopologyL2 {
        TopologyL2 {
            vlan_id: spec.vlan_id,
            uplink_iface: non_empty_trimmed(&spec.uplink_iface),
            l2_segment_id: non_empty_trimmed(&spec.l2_segment_id),
            mtu: if spec.mtu == 0 { 1500 } else { spec.mtu },
            dhcp_mode: if spec.dhcp_mode.is_empty() {
                "chv".to_string()
            } else {
                spec.dhcp_mode.clone()
            },
            migratable: spec.migratable,
            role: if spec.role.is_empty() {
                "tenant".to_string()
            } else {
                spec.role.clone()
            },
            vlan_device_owned: spec.vlan_device_owned,
        }
    }

    /// E03 definition-time validation and defaulting of the additive
    /// access-mode fields. Runs before any host command and before the
    /// idempotency comparison so a stale/ambiguous request can never reach
    /// the datapath. The resolved values are written back into `spec`, which
    /// is what the executor and the durable journal record.
    fn resolve_and_validate_l2(
        features: &chv_config::NetworkFeatures,
        spec: &mut proto::TopologySpec,
    ) -> Result<(), ChvError> {
        let cluster = spec.vlan_id.is_some()
            || spec.migratable
            || !spec.l2_segment_id.trim().is_empty()
            || !spec.uplink_iface.trim().is_empty()
            || (!spec.role.trim().is_empty() && spec.role.trim() != "tenant");
        if cluster && !features.vlan.enabled {
            return Err(ChvError::FeatureDisabled {
                feature: "network.vlan".to_string(),
            });
        }

        if let Some(vlan) = spec.vlan_id {
            if !(1..=4094).contains(&vlan) {
                return Err(ChvError::InvalidArgument {
                    field: "vlan_id".to_string(),
                    reason: format!("vlan_id {vlan} is outside the valid range 1-4094"),
                });
            }
        }
        if spec.mtu != 0 && !(1280..=9000).contains(&spec.mtu) {
            return Err(ChvError::InvalidArgument {
                field: "mtu".to_string(),
                reason: format!("mtu {} is outside the valid range 1280-9000", spec.mtu),
            });
        }
        if let Some(fabric) = spec.fabric.as_ref() {
            if fabric.tenant_mtu != 0 && !(1280..=9000).contains(&fabric.tenant_mtu) {
                return Err(ChvError::InvalidArgument {
                    field: "fabric.tenant_mtu".to_string(),
                    reason: format!(
                        "tenant MTU {} is outside the valid range 1280-9000",
                        fabric.tenant_mtu
                    ),
                });
            }
            let network_id = spec.network_id.as_str();
            Self::validate_l2_fabric_mtu_conflict(spec.mtu, fabric.tenant_mtu, None, network_id)?;
        }
        let dhcp_mode = if spec.dhcp_mode.is_empty() {
            if spec.vlan_id.is_some() || spec.migratable || !spec.l2_segment_id.trim().is_empty() {
                "external"
            } else {
                "chv"
            }
        } else {
            spec.dhcp_mode.as_str()
        };
        if !matches!(dhcp_mode, "external" | "chv" | "none") {
            return Err(ChvError::InvalidArgument {
                field: "dhcp_mode".to_string(),
                reason: format!("dhcp_mode {dhcp_mode:?} is not one of external/chv/none"),
            });
        }
        let role = if spec.role.trim().is_empty() {
            "tenant"
        } else {
            spec.role.trim()
        };
        if !matches!(role, "management" | "migration" | "storage" | "tenant") {
            return Err(ChvError::InvalidArgument {
                field: "role".to_string(),
                reason: format!("role {role:?} is not one of management/migration/storage/tenant"),
            });
        }

        if spec.fabric.is_some() && cluster {
            return Err(ChvError::InvalidArgument {
                field: "fabric".to_string(),
                reason: "a stretched-L2 fabric overlay and access-mode VLAN identity are \
                         mutually exclusive"
                    .to_string(),
            });
        }
        if spec.migratable && spec.l2_segment_id.trim().is_empty() {
            return Err(ChvError::InvalidArgument {
                field: "l2_segment_id".to_string(),
                reason: "a migratable network requires an operator-declared l2_segment_id"
                    .to_string(),
            });
        }
        if dhcp_mode == "chv" && spec.migratable {
            return Err(ChvError::Precondition {
                code: "DHCP_MULTI_HOST_FORBIDDEN".to_string(),
                reason: "a migratable network cannot use CHV DHCP; two hosts on one L2 \
                         would run duplicate servers"
                    .to_string(),
            });
        }
        // A declared l2_segment_id is the operator's proof that this L2 is
        // cluster-scoped (ADR-032 §5). nwd cannot count schedulable nodes, so
        // it refuses to start a second potential dnsmasq on a declared shared
        // segment even when the CP missed a stale definition (cluster spec
        // §5.9.2). Host-local networks leave the segment unset and keep CHV
        // DHCP unchanged.
        if dhcp_mode == "chv" && !spec.l2_segment_id.trim().is_empty() {
            return Err(ChvError::Precondition {
                code: "DHCP_MULTI_HOST_FORBIDDEN".to_string(),
                reason: "a network declaring l2_segment_id is cluster-scoped and must use \
                         external or none DHCP; CHV dnsmasq is single-host only"
                    .to_string(),
            });
        }

        let needs_uplink = spec.vlan_id.is_some()
            || spec.migratable
            || !spec.l2_segment_id.trim().is_empty()
            || role != "tenant";
        let mut uplink = spec.uplink_iface.trim().to_string();
        if needs_uplink && uplink.is_empty() {
            if let Some(default) = features.default_uplink.as_deref() {
                uplink = default.trim().to_string();
            }
        }
        if needs_uplink && uplink.is_empty() {
            return Err(ChvError::Precondition {
                code: "UPLINK_MISSING".to_string(),
                reason: "an access-mode VLAN/cluster network requires an uplink_iface \
                         (or [network] default_uplink)"
                    .to_string(),
            });
        }
        if !uplink.is_empty() {
            let declared = features
                .uplinks
                .iter()
                .find(|declared| declared.name.trim() == uplink);
            let Some(declared) = declared else {
                return Err(ChvError::Precondition {
                    code: "UPLINK_MISSING".to_string(),
                    reason: format!("uplink {uplink:?} is not declared in [network] uplinks"),
                });
            };
            if features.is_reserved(&uplink) {
                return Err(ChvError::Conflict {
                    resource: "uplink".to_string(),
                    id: format!(
                        "uplink {uplink:?} is reserved for host management/migration \
                         (network.reserved_interfaces) and must never carry guest L2"
                    ),
                });
            }
            // A tagged network derives `<uplink>.<vlan>`; both the uplink and
            // the derived device are Linux interface names and must fit
            // IFNAMSIZ (15 bytes, no trailing NUL on the Rust string).
            if let Some(vlan_id) = spec.vlan_id {
                let derived = format!("{uplink}.{vlan_id}");
                if derived.len() > 15 {
                    return Err(ChvError::InvalidArgument {
                        field: "uplink_iface".to_string(),
                        reason: format!(
                            "derived VLAN interface name {derived:?} is {} bytes; Linux \
                             interface names are limited to 15 bytes",
                            derived.len()
                        ),
                    });
                }
            }
            if !declared.roles.is_empty() && !declared.roles.iter().any(|r| r == role) {
                return Err(ChvError::InvalidArgument {
                    field: "uplink_iface".to_string(),
                    reason: format!(
                        "uplink {uplink:?} is declared for roles {:?}, not {role:?}",
                        declared.roles
                    ),
                });
            }
            // The declared MTU is the operator's promise that this uplink can
            // carry the network's frames; the executor separately measures the
            // live MTU. Refuse a definition the declaration already disproves
            // (ADR-032 §7), rather than realizing an interface that can never
            // forward the network's MTU.
            if let Some(declared_mtu) = declared.mtu {
                let effective_mtu = if spec.mtu == 0 { 1500 } else { spec.mtu };
                if declared_mtu < effective_mtu {
                    return Err(ChvError::Precondition {
                        code: "MTU_MISMATCH".to_string(),
                        reason: format!(
                            "network MTU {effective_mtu} exceeds declared uplink {uplink:?} \
                             MTU {declared_mtu}"
                        ),
                    });
                }
            }
        }

        if cluster {
            let derived_bridge = chv_common::bridge_name_for_network(&spec.network_id);
            if spec.bridge_name != derived_bridge {
                return Err(ChvError::InvalidArgument {
                    field: "bridge_name".to_string(),
                    reason: format!(
                        "access-mode network {} must use the deterministic bridge {derived_bridge:?}, \
                         not {:?}",
                        spec.network_id, spec.bridge_name
                    ),
                });
            }
        }

        spec.uplink_iface = uplink;
        if spec.mtu == 0 {
            spec.mtu = 1500;
        }
        spec.dhcp_mode = dhcp_mode.to_string();
        spec.role = role.to_string();
        Ok(())
    }

    /// E03 identity immutability at the datapath boundary (ADR-032 §1,
    /// network model §7.5). The API refuses a VLAN/segment/role change, but
    /// nwd is the last gate before interfaces exist and must not bridge two
    /// tags together if a direct/legacy writer asks. `uplink_iface` and
    /// `l2_segment_id` may be filled in once from `None` (the legacy row
    /// gaining access-mode metadata) but never repointed afterwards.
    fn l2_identity_change(existing: &TopologyL2, wanted: &TopologyL2) -> Option<&'static str> {
        if existing.vlan_id != wanted.vlan_id {
            return Some("vlan_id");
        }
        if existing.uplink_iface.is_some() && existing.uplink_iface != wanted.uplink_iface {
            return Some("uplink_iface");
        }
        if existing.l2_segment_id.is_some() && existing.l2_segment_id != wanted.l2_segment_id {
            return Some("l2_segment_id");
        }
        if existing.role != wanted.role {
            return Some("role");
        }
        None
    }

    fn state_from_apply(
        spec: &proto::TopologySpec,
        applied: &TopologyApplyResult,
    ) -> TopologyState {
        let vni = if spec.vni > 0 { Some(spec.vni) } else { None };
        TopologyState {
            network_id: spec.network_id.clone(),
            tenant_id: spec.tenant_id.clone(),
            bridge_name: spec.bridge_name.clone(),
            namespace_name: spec.namespace_name.clone(),
            subnet_cidr: spec.subnet_cidr.clone(),
            gateway_ip: spec.gateway_ip.clone(),
            runtime_status: "ensured".to_string(),
            vni,
            tenant_mtu: applied.tenant_mtu,
            fabric_plan_generation: applied.fabric_plan_generation,
            binding_generation: applied.binding_generation,
            l2: Self::topology_l2_from_spec(spec),
        }
    }

    /// Marker-based fail-closed error for a network whose last firewall/NAT
    /// save was rejected before it could be applied.
    fn rejection_error(&self, network_id: &str) -> Option<ChvError> {
        let rejected = self.rejected_policies.get(network_id)?;
        if !rejected.firewall && !rejected.nat {
            return None;
        }
        Some(ChvError::Internal {
            reason: format!(
                "network {network_id} has a rejected firewall/NAT policy (not applied); \
                 re-save the policy before attaching a NIC or changing the overlay"
            ),
        })
    }

    /// Record a rejected firewall/NAT save as an in-memory marker.
    ///
    /// Serialized with the delete path (which removes the marker under the
    /// same lock) and re-checks ownership: a marker set after a concurrent
    /// delete would otherwise leak onto a re-created network with the same id
    /// and refuse every attach until another delete.
    async fn mark_policy_rejected(&self, network_id: &str, firewall: bool) {
        let _guard = self.policy_persist.lock().await;
        if self.topologies.get(network_id).is_none() {
            return;
        }
        let mut rejected = self
            .rejected_policies
            .entry(network_id.to_string())
            .or_default();
        if firewall {
            rejected.firewall = true;
        } else {
            rejected.nat = true;
        }
    }

    /// Re-assert the last applied firewall/NAT policy for a topology so its
    /// CHV-owned interface guard set includes any newly enslaved NIC. Fails
    /// closed (returns an error) so an attached NIC is never left outside the
    /// default-deny boundary.
    ///
    /// Caller MUST hold the per-network `network_op_lock` (or be on the
    /// pre-serving recovery path). Holding it across the snapshot AND both
    /// executor applies keeps a concurrent policy RPC from changing one half
    /// between the snapshot and the apply: otherwise a stale firewall/NAT
    /// payload could overwrite a newer policy (guard reversion). The snapshot
    /// takes both halves under one lock so firewall/NAT stay a coherent pair;
    /// `policy_version` is caller bookkeeping (content hash / `policy-N` /
    /// `v1`) and is not a comparable global sequence.
    async fn refresh_policy_scope(&self, state: &TopologyState) -> Result<(), ChvError> {
        // A policy that failed pre-journal validation has no desired-state
        // record (the last valid one, if any, stays intact). Refuse the attach
        // instead of leaving the new NIC outside the guard: the attach seam
        // drops nwd's semantic error, so returning Ok here would be fail-open.
        if let Some(e) = self.rejection_error(&state.network_id) {
            return Err(e);
        }
        // Snapshot BOTH policy halves atomically under the caller's
        // network_op_lock; do not re-read between applies (a concurrent policy
        // RPC cannot mutate policy_state while this lock is held).
        let snapshot = self
            .policy_state
            .get(&state.network_id)
            .map(|applied| AppliedPolicies {
                firewall: applied.firewall.clone(),
                firewall_version: applied.firewall_version.clone(),
                nat: applied.nat.clone(),
                nat_version: applied.nat_version.clone(),
            })
            .unwrap_or_default();
        let firewall = snapshot.firewall.zip(snapshot.firewall_version);
        if let Some((json, ver)) = firewall {
            self.executor
                .set_firewall_policy(&state.network_id, &ver, &json, &state.bridge_name)
                .await?;
        }
        let nat = snapshot.nat.zip(snapshot.nat_version);
        if let Some((json, ver)) = nat {
            self.executor
                .set_nat_policy(&state.network_id, &ver, &json, &state.bridge_name)
                .await?;
        }
        Ok(())
    }

    /// Validate a detach port identity before any executor/DHCP side effect.
    /// Encoded runtime port ids are `<attachment_id>::<network_ref>`: the
    /// network component must match `req.network_id`, and malformed encoded
    /// values are rejected typed. Legacy bare/MAC ids without `::` remain
    /// accepted for backward compatibility and genuine already-gone detach.
    fn validate_encoded_detach_port(req: &proto::DetachVmNicRequest) -> Result<(), ChvError> {
        let Some((attachment_id, encoded_network)) = req.nic_id.split_once("::") else {
            return Ok(());
        };
        if attachment_id.is_empty()
            || encoded_network.is_empty()
            || attachment_id.contains(':')
            || encoded_network.contains(':')
        {
            return Err(ChvError::InvalidArgument {
                field: "nic_id".to_string(),
                reason: format!("malformed encoded NIC port id: {}", req.nic_id),
            });
        }
        if encoded_network != req.network_id {
            return Err(ChvError::InvalidArgument {
                field: "network_id".to_string(),
                reason: format!(
                    "detach network_id {:?} does not match encoded port network {:?}",
                    req.network_id, encoded_network
                ),
            });
        }
        Ok(())
    }

    /// Validate detach MAC/network against the resolved attachment metadata
    /// when this process attached the port. Empty `vm_mac` preserves the legacy
    /// no-op contract; non-empty MACs must canonically match the attached MAC.
    fn validate_detach_metadata(
        req: &proto::DetachVmNicRequest,
        metadata: &AttachmentMetadata,
    ) -> Result<(), ChvError> {
        if metadata.network_id != req.network_id {
            return Err(ChvError::InvalidArgument {
                field: "network_id".to_string(),
                reason: format!(
                    "detach network_id {:?} does not match attached port network {:?}",
                    req.network_id, metadata.network_id
                ),
            });
        }
        if metadata.vm_id != req.vm_id {
            return Err(ChvError::InvalidArgument {
                field: "vm_id".to_string(),
                reason: format!(
                    "detach vm_id {:?} does not match attached port VM {:?}",
                    req.vm_id, metadata.vm_id
                ),
            });
        }
        if !req.vm_mac.is_empty() {
            if let Some(expected_mac) = metadata.mac_address.as_deref() {
                let actual_mac =
                    chv_common::canonical_mac_address(&req.vm_mac).map_err(|reason| {
                        ChvError::InvalidArgument {
                            field: "vm_mac".to_string(),
                            reason,
                        }
                    })?;
                if !actual_mac.eq_ignore_ascii_case(expected_mac) {
                    return Err(ChvError::InvalidArgument {
                        field: "vm_mac".to_string(),
                        reason: format!(
                            "detach vm_mac {actual_mac} does not match attached port MAC {expected_mac}"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn topologies(&self) -> Arc<TopologyTable> {
        self.topologies.clone()
    }

    fn ok_result() -> proto::Result {
        let (status, error_code, human_summary) = ChvError::ok_result_fields();
        proto::Result {
            status: status.to_string(),
            error_code: error_code.to_string(),
            human_summary,
        }
    }

    fn err_result(e: &ChvError) -> proto::Result {
        let (status, error_code, human_summary) = e.to_result_fields();
        proto::Result {
            status: status.to_string(),
            error_code: error_code.to_string(),
            human_summary,
        }
    }

    fn map_topology_spec(t: Option<proto::TopologySpec>) -> Result<proto::TopologySpec, ChvError> {
        t.ok_or_else(|| ChvError::InvalidArgument {
            field: "topology".to_string(),
            reason: "missing".to_string(),
        })
    }

    /// Defence in depth for direct/legacy callers that bypass the agent: a
    /// network whose resolved `dhcp_mode` is not `chv` has no CHV dnsmasq, so
    /// a DHCP or DNS scope for it is a contradiction. An unknown network is
    /// also refused (typed not-found): a scope cannot exist without a
    /// topology, and silently accepting one would hide a lost/replayed apply.
    fn refuse_scope_for_non_chv_dhcp(&self, network_id: &str) -> Result<(), ChvError> {
        let Some(state) = self.topologies.get(network_id) else {
            return Err(ChvError::NotFound {
                resource: "network".to_string(),
                id: network_id.to_string(),
            });
        };
        let mode = if state.l2.dhcp_mode.is_empty() {
            "chv"
        } else {
            state.l2.dhcp_mode.as_str()
        };
        if mode != "chv" {
            return Err(ChvError::Precondition {
                code: "DHCP_SCOPE_NOT_CHV".to_string(),
                reason: format!(
                    "network {network_id} uses dhcp_mode {mode}; a CHV DHCP/DNS scope \
                     is not applicable"
                ),
            });
        }
        Ok(())
    }
    /// Undo a handler-step attach failure via the executor's transactional
    /// rollback. Returns a suffix for the error message if compensation itself
    /// failed so the refusal is truthful.
    async fn rollback_attached_nic(
        &self,
        nic: &proto::NicSpec,
        req: &proto::AttachVmNicRequest,
        outcome: &AttachVmNicOutcome,
    ) -> String {
        let ownership = chv_common::AttachmentOwnership {
            vm_id: nic.vm_id.clone(),
            operation_id: req.meta.as_ref().map(|m| m.operation_id.clone()),
            requester: None,
        };
        match self
            .executor
            .rollback_attach_vm_nic(&nic.nic_id, outcome, ownership)
            .await
        {
            Ok(()) => String::new(),
            Err(e) => {
                tracing::error!(
                    network_id = %nic.network_id,
                    nic_id = %nic.nic_id,
                    error = %e,
                    "failed to roll back VM NIC attach after handler-step failure"
                );
                format!("; rollback also failed: {e}")
            }
        }
    }
}

#[tonic::async_trait]
impl<E: NetworkExecutor> proto::network_service_server::NetworkService for NetworkServiceImpl<E> {
    async fn ensure_network_topology(
        &self,
        request: Request<proto::EnsureNetworkTopologyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("nwd_ensure_network_topology_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let mut spec = match Self::map_topology_spec(req.topology) {
            Ok(s) => s,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };

        // E03: validate/default the additive access-mode fields before any
        // host command or journal/idempotency decision.
        if let Err(e) = Self::resolve_and_validate_l2(&self.network_features, &mut spec) {
            return Ok(Response::new(Self::err_result(&e)));
        }

        // The id becomes a journal file name (and already appears in nwd's
        // runtime file names); reject traversal/injection before any host
        // command runs.
        if let Err(e) = crate::topology_store::validate_network_id(&spec.network_id) {
            return Ok(Response::new(Self::err_result(&e)));
        }

        // IFNAMSIZ limit: Linux interface names must be <= 15 bytes
        if spec.bridge_name.len() > 15 {
            let e = ChvError::InvalidArgument {
                field: "bridge_name".to_string(),
                reason: format!(
                    "exceeds IFNAMSIZ limit (15 chars): '{}' is {} chars",
                    spec.bridge_name,
                    spec.bridge_name.len()
                ),
            };
            return Ok(Response::new(Self::err_result(&e)));
        }

        // VNI range validation: VXLAN VNI is a 24-bit field (max 16777215)
        if spec.vni > 16_777_215 {
            let e = ChvError::InvalidArgument {
                field: "vni".to_string(),
                reason: format!("VNI {} exceeds maximum 16777215", spec.vni),
            };
            return Ok(Response::new(Self::err_result(&e)));
        }

        // Input hardening (fail closed): a nonzero VNI requires a fabric
        // plan. The legacy nolearning VXLAN/FDB datapath was retired by
        // ADR-021, so a nonzero VNI without a plan has no datapath behind
        // it — storing `state.vni = Some(vni)` anyway would record state
        // the executor never realized. No in-tree caller does this (the
        // agent always sends vni = 0 for bridge-only topologies, and the
        // bridge-only re-ensure below requires vni == 0), but a direct
        // gRPC client could.
        if spec.vni > 0 && spec.fabric.is_none() {
            let e = ChvError::InvalidArgument {
                field: "vni".to_string(),
                reason: format!(
                    "VNI {} requires a fabric plan: the legacy nolearning VXLAN/FDB \
                     datapath was retired by ADR-021, so a nonzero VNI has no datapath \
                     without one",
                    spec.vni
                ),
            };
            return Ok(Response::new(Self::err_result(&e)));
        }

        // Idempotency and fabric generation fencing (ADR-021 §4): a fabric
        // plan older than the last applied generation for this network is
        // rejected; an unchanged topology (including fabric generation,
        // VNI, and VNI binding generation) returns OK without re-applying.
        //
        // The VNI and its binding generation participate in the equality
        // (M1): a VNI re-bind bumps `binding_generation` while leaving
        // `desired_generation` (and therefore the fabric plan generation)
        // untouched — without these fields the replay would short-circuit
        // and the datapath would keep the OLD VNI, silently cross-bleeding
        // two networks.
        // Serialize with attach/detach/delete/DHCP-scope for this network
        // BEFORE reading topology state or taking the fabric/nft locks. Lock
        // ordering is always network_op_lock -> fabric_ops -> executor locks;
        // holding the network lock across read/apply/upsert prevents a
        // concurrent attach from observing a half-applied topology or racing
        // its policy re-scope against an ensure. No path below re-enters this
        // lock.
        let op_lock = self.network_op_lock(&spec.network_id);
        let _op_guard = op_lock.lock().await;
        let mut existing = self.topologies.get(&spec.network_id);
        // Serialize fabric datapath mutations across ensure/update so a
        // rollback in one handler cannot remove the overlay a concurrent
        // handler just applied.
        let _fabric_guard = if spec.fabric.is_some()
            || existing
                .as_ref()
                .is_some_and(|s| s.fabric_plan_generation.is_some())
        {
            Some(self.fabric_ops.lock().await)
        } else {
            None
        };
        // The lock may have waited behind a concurrent apply: re-read the
        // state under it, or a queued ensure would fence and short-circuit
        // against the snapshot taken before the other operation landed.
        if _fabric_guard.is_some() {
            existing = self.topologies.get(&spec.network_id);
        }
        // #1398: a tagged access-mode topology needs the kernel 8021q link
        // type. Refuse a new tagged ensure before any host command or journal
        // write when support cannot be proven, so migration destination
        // preparation fails with a typed refusal instead of a half-staged
        // bridge/namespace after `ip link add ... type vlan` fails.
        if let Some(vlan_id) = spec.vlan_id {
            if existing.is_none() && !(self.vlan_support_probe)() {
                warn!(
                    network_id = %spec.network_id,
                    vlan_id,
                    uplink = %spec.uplink_iface,
                    "refusing tagged topology: host kernel cannot prove 8021q VLAN support"
                );
                let e = vlan_unsupported_error(&spec.network_id, vlan_id, &spec.uplink_iface);
                return Ok(Response::new(Self::err_result(&e)));
            }
        }
        // Ownership is nwd's local fact, not control-plane intent: the CP
        // never sends `vlan_device_owned`. Carry the stored bit forward on a
        // same-identity re-ensure so the idempotency comparison and the
        // journal rewrite cannot forget that nwd created the subinterface.
        preserve_vlan_device_ownership(existing.as_ref().map(|state| &state.l2), &mut spec);
        // Set when a fabric -> bridge-only re-ensure already reset the
        // running datapath and dnsmasq to the default 1500 MTU below. The
        // post-apply effective-MTU comparison must not issue a duplicate
        // re-assert when the new effective MTU is that same default.
        let mut bridge_only_mtu_reset = false;
        if let Some(existing) = existing.as_ref() {
            let new_fabric_generation = spec.fabric.as_ref().map(|f| f.plan_generation);
            if let (Some(applied_gen), Some(new_gen)) =
                (existing.fabric_plan_generation, new_fabric_generation)
            {
                if new_gen < applied_gen {
                    let e = ChvError::StaleGeneration {
                        resource: "network".to_string(),
                        id: spec.network_id.clone(),
                        expected: applied_gen.to_string(),
                        got: new_gen.to_string(),
                    };
                    return Ok(Response::new(Self::err_result(&e)));
                }
            }
            let new_vni = if spec.vni > 0 { Some(spec.vni) } else { None };
            let new_binding_generation = spec.fabric.as_ref().map(|f| f.binding_generation);
            // An explicitly carried tenant MTU that differs from the
            // applied one must not be swallowed by the replay
            // short-circuit (m8): the re-apply path re-asserts the MTU on
            // the bridge, its ports, and dnsmasq. MTU 0 means "plan
            // default", which cannot be compared before the apply.
            let explicit_mtu_changed = spec
                .fabric
                .as_ref()
                .map(|f| f.tenant_mtu > 0 && existing.tenant_mtu != Some(f.tenant_mtu))
                .unwrap_or(false);
            let new_l2 = Self::topology_l2_from_spec(&spec);
            if let Some(field) = Self::l2_identity_change(&existing.l2, &new_l2) {
                let e = ChvError::Conflict {
                    resource: "network".to_string(),
                    id: format!(
                        "network {} changes {field}; the access-mode L2 identity \
                         (vlan_id/uplink_iface/l2_segment_id/role) is immutable — \
                         create a new network instead",
                        spec.network_id
                    ),
                };
                return Ok(Response::new(Self::err_result(&e)));
            }
            if existing.bridge_name == spec.bridge_name
                && existing.namespace_name == spec.namespace_name
                && existing.subnet_cidr == spec.subnet_cidr
                && existing.gateway_ip == spec.gateway_ip
                && existing.fabric_plan_generation == new_fabric_generation
                && existing.vni == new_vni
                && existing.binding_generation == new_binding_generation
                && existing.l2 == new_l2
                && !explicit_mtu_changed
            {
                // B9: the table can already hold the topology while the
                // journal is missing (a persist that failed after the apply,
                // or an operator-cleaned journal). Repair it on the
                // idempotent path instead of returning OK with no durable
                // record.
                if let Err(e) = self.repair_topology(&spec).await {
                    return Ok(Response::new(Self::err_result(&e)));
                }
                return Ok(Response::new(Self::ok_result()));
            }

            // Fabric → bridge-only re-ensure (m7): the topology previously
            // had a fabric overlay applied, and the new request carries no
            // fabric plan (bridge-only). Remove the fabric overlay so the
            // applied fabric object does not leak; the local re-ensure
            // below rebuilds the bridge-only topology and the state upsert
            // clears the fabric fields. Teardown semantics are fail-open
            // (warn-and-continue) like the delete path — the residue stays
            // visible via the provider ownership journal.
            if existing.fabric_plan_generation.is_some() && spec.fabric.is_none() && spec.vni == 0 {
                match self.executor.remove_fabric_overlay(&spec.network_id).await {
                    // Known inconsistency (unreachable today): with the
                    // provider disabled, this path counts a remove
                    // "failure" via fabric_handle()'s error, while the
                    // delete path counts nothing (remove not attempted).
                    // The executor's fabric handle is fixed at nwd
                    // construction, so the config cannot toggle under a
                    // running daemon; if that ever changes, make this
                    // path distinguish "not attempted" from "attempted
                    // and failed" like delete_topology does.
                    Ok(()) => {
                        self.metrics.increment_nwd_fabric_remove("success");
                        info!(
                            network_id = %spec.network_id,
                            "fabric overlay removed on bridge-only re-ensure"
                        );
                        // m7 residue cleanup: the removed overlay leaves
                        // the tenant bridge at the fabric MTU and the
                        // running dnsmasq advertising `dhcp-option=26` —
                        // nothing in the plain bridge-only re-ensure below
                        // resets either. Reset both to the bridge-only
                        // defaults (kernel-default MTU 1500 with DHCP
                        // option 26) via the m8 re-assert machinery, targeting the
                        // RUNNING topology's bridge/subnet/gateway from
                        // the existing state. Fail closed: the new state
                        // records `tenant_mtu: None`, so the datapath must
                        // actually be at the default before it is
                        // persisted (a failure leaves the old state in
                        // place; the retry re-enters this branch because
                        // fabric removal is idempotent).
                        if let Err(e) = self
                            .executor
                            .reassert_tenant_mtu(
                                &spec.network_id,
                                &existing.bridge_name,
                                &existing.subnet_cidr,
                                &existing.gateway_ip,
                                None,
                            )
                            .await
                        {
                            return Ok(Response::new(Self::err_result(&e)));
                        }
                        bridge_only_mtu_reset = true;
                    }
                    Err(e) => {
                        self.metrics.increment_nwd_fabric_remove("failure");
                        warn!(
                            network_id = %spec.network_id,
                            error = %e,
                            "fabric overlay removal failed on bridge-only re-ensure; \
                             continuing with the local re-ensure (residue remains visible \
                             via the provider ownership journal)"
                        );
                    }
                }
            }
        }

        // A rejected policy has no desired state to re-scope a newly grafted
        // consumer veth with. Refuse a fabric apply before touching the
        // datapath (the base hooks are `policy accept`; only the guard set
        // dispatches guest traffic). Bridge-only re-ensures above are allowed:
        // they remove fabric members instead of adding one.
        if spec.fabric.is_some() {
            if let Some(e) = self.rejection_error(&spec.network_id) {
                return Ok(Response::new(Self::err_result(&e)));
            }
        }

        let fabric_intent = spec.fabric.is_some();
        let result = self.executor.ensure_topology(&spec).await;
        match result {
            Ok(applied) => {
                if applied.fabric_plan_generation.is_some() {
                    self.metrics.increment_nwd_fabric_apply("success");
                }
                // Preserve/record local ownership of the derived subinterface
                // so the journal and state agree with what is on the host.
                if applied.vlan_device_owned {
                    spec.vlan_device_owned = true;
                }
                // Guard the newly grafted consumer veth BEFORE persisting the
                // topology (and before the MTU re-assert): if a concurrent
                // rejected policy makes the refresh fail, roll the overlay
                // back instead of leaving the veth outside the policy chains
                // (base hooks are `policy accept`).
                let state = Self::state_from_apply(&spec, &applied);
                if applied.fabric_plan_generation.is_some() {
                    if let Err(e) = self.refresh_policy_scope(&state).await {
                        let rollback_note =
                            match self.executor.remove_fabric_overlay(&spec.network_id).await {
                                Ok(()) => {
                                    self.metrics.increment_nwd_fabric_remove("success");
                                    match self
                                        .executor
                                        .reassert_tenant_mtu(
                                            &spec.network_id,
                                            &spec.bridge_name,
                                            &spec.subnet_cidr,
                                            &spec.gateway_ip,
                                            None,
                                        )
                                        .await
                                    {
                                        Ok(()) => "the fabric overlay was rolled back",
                                        Err(mtu_err) => {
                                            error!(
                                                network_id = %spec.network_id,
                                                error = %mtu_err,
                                                "failed to reset the bridge MTU after rolling back \
                                                 a fabric overlay"
                                            );
                                            "the fabric overlay was rolled back, but the bridge \
                                             MTU reset failed and may remain at the fabric value"
                                        }
                                    }
                                }
                                Err(remove_err) => {
                                    self.metrics.increment_nwd_fabric_remove("failure");
                                    error!(
                                        network_id = %spec.network_id,
                                        error = %remove_err,
                                        "failed to roll back a fabric overlay after the policy \
                                         guard refresh failed; the consumer veth may remain \
                                         outside the guard"
                                    );
                                    "the fabric overlay rollback FAILED; the consumer veth may \
                                     remain grafted and unguarded"
                                }
                            };
                        if let Some(existing) = existing.as_ref() {
                            self.topologies.upsert(TopologyState {
                                vni: None,
                                tenant_mtu: None,
                                fabric_plan_generation: None,
                                binding_generation: None,
                                ..existing.clone()
                            });
                        }
                        let e = ChvError::Internal {
                            reason: format!("{e}; {rollback_note}"),
                        };
                        return Ok(Response::new(Self::err_result(&e)));
                    }
                }
                // Effective network MTU change (m8): the running dnsmasq
                // still advertises the old DHCP option 26 and the existing
                // bridge ports (TAPs, fabric consumer veth) still carry the
                // old MTU. Re-assert both before persisting the new state.
                // Covers fabric tenant MTU changes and plain/access l2.mtu
                // changes uniformly. Bounded: only when a previously applied
                // effective MTU changed.
                let old_effective_mtu = match existing.as_ref() {
                    Some(state) => match Self::state_effective_mtu(state) {
                        Ok(mtu) => Some(mtu),
                        Err(e) => return Ok(Response::new(Self::err_result(&e))),
                    },
                    None => None,
                };
                let new_effective_mtu =
                    match Self::resolve_effective_mtu(applied.tenant_mtu, spec.mtu) {
                        Ok(mtu) => mtu,
                        Err(e) => return Ok(Response::new(Self::err_result(&e))),
                    };
                if let Some(old_mtu) = old_effective_mtu {
                    let already_reset_to_default =
                        bridge_only_mtu_reset && new_effective_mtu == 1500;
                    if old_mtu != new_effective_mtu && !already_reset_to_default {
                        if let Err(e) = self
                            .executor
                            .reassert_tenant_mtu(
                                &spec.network_id,
                                &spec.bridge_name,
                                &spec.subnet_cidr,
                                &spec.gateway_ip,
                                Some(new_effective_mtu),
                            )
                            .await
                        {
                            // The overlay is already guarded by the refresh
                            // above, so an MTU failure leaves no unguarded
                            // member; returning before the journal/upsert
                            // keeps the retry path intact.
                            return Ok(Response::new(Self::err_result(&e)));
                        }
                    }
                }
                // Journal BEFORE the in-memory upsert: if the write fails,
                // the retry cannot short-circuit on a topology whose durable
                // record is missing.
                if let Err(e) = self.journal_topology(&spec).await {
                    return Ok(Response::new(Self::err_result(&e)));
                }
                self.topologies.upsert(state);
                Ok(Response::new(Self::ok_result()))
            }
            Err(e) => {
                if fabric_intent {
                    self.metrics.increment_nwd_fabric_apply("failure");
                }
                Ok(Response::new(Self::err_result(&e)))
            }
        }
    }

    async fn delete_network_topology(
        &self,
        request: Request<proto::DeleteNetworkTopologyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("nwd_delete_network_topology_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        let op_lock = self.network_op_lock(&req.network_id);
        let _op_guard = op_lock.lock().await;
        // Keep the global lock order network_op_lock -> fabric_ops -> executor
        // locks. A delete for the same network already excludes ensure/update
        // via network_op_lock; holding fabric_ops too serializes its provider
        // teardown against a concurrent fabric apply on another network.
        let _fabric_guard = self.fabric_ops.lock().await;

        if let Some(state) = self.topologies.get(&req.network_id) {
            let fabric_was_applied = state.fabric_plan_generation.is_some();
            match self.executor.delete_topology(&req.network_id, &state).await {
                Ok(outcome) => {
                    // Count the fabric-half outcome truthfully from the
                    // executor's report (n11): the fabric teardown inside
                    // delete_topology is fail-open (m5), so the aggregate
                    // Ok is NOT evidence that the fabric overlay was
                    // removed. The previous approximation proxied this
                    // metric from the aggregate result — counting a fabric
                    // success even when the fail-open removal had failed,
                    // and a fabric failure on a purely local teardown
                    // error.
                    if fabric_was_applied {
                        match outcome.fabric_removed {
                            Some(Ok(())) => {
                                self.metrics.increment_nwd_fabric_remove("success");
                            }
                            Some(Err(ref e)) => {
                                self.metrics.increment_nwd_fabric_remove("failure");
                                warn!(
                                    network_id = %req.network_id,
                                    error = %e,
                                    "fabric overlay removal failed during topology delete; \
                                     local teardown completed (fail-open for teardown only — \
                                     apply stays fail-closed; residue remains visible via the \
                                     provider ownership journal)"
                                );
                            }
                            None => {
                                // Fabric teardown was not attempted (the
                                // provider is disabled in configuration);
                                // the executor already warned. There was
                                // no removal, so there is no outcome to
                                // count.
                            }
                        }
                    }
                    self.topologies.remove(&req.network_id);
                }
                Err(e) => {
                    // Local teardown failure. The fabric half ran first
                    // inside the executor, but its outcome is not
                    // observable through this error, so the fabric-remove
                    // metric is deliberately NOT proxied from the
                    // aggregate outcome (the removed approximation counted
                    // this as a fabric failure even when the fabric half
                    // had succeeded).
                    return Ok(Response::new(Self::err_result(&e)));
                }
            }
        } else {
            // No local topology state row (typically after an nwd restart
            // wiped the in-memory table), but the fabric provider's durable
            // ownership journal may still hold the network (M3). A delete
            // must not silently no-op while the fabric network survives
            // forever — bounded fix: check ownership and tear the fabric
            // half down. (Full startup reconciliation stays a Phase-4
            // item.) A fabric teardown failure must not turn this delete
            // into an error — there is no local topology to fail on — but
            // it is loudly visible.
            match self.executor.fabric_owned(&req.network_id).await {
                Ok(FabricOwnership::Owned) => {
                    match self.executor.remove_fabric_overlay(&req.network_id).await {
                        Ok(()) => {
                            self.metrics.increment_nwd_fabric_remove("success");
                            info!(
                                network_id = %req.network_id,
                                "fabric overlay removed for network with no local topology \
                                 state (provider ownership journal held it across a restart)"
                            );
                        }
                        Err(e) => {
                            self.metrics.increment_nwd_fabric_remove("failure");
                            warn!(
                                network_id = %req.network_id,
                                error = %e,
                                "fabric overlay removal failed for network with no local \
                                 topology state; the fabric network may outlive the delete \
                                 (residue remains visible via the provider ownership journal)"
                            );
                        }
                    }
                }
                Ok(FabricOwnership::NotOwned) => {
                    // Provider enabled and holds no entry: nothing to do —
                    // the current no-state behavior.
                }
                Ok(FabricOwnership::ProviderDisabled) => {
                    // Residue case (M3 observability gap): the fabric
                    // overlay may have been applied before an nwd restart
                    // that came up with the fabric provider disabled in
                    // configuration — ownership is unobservable in this
                    // process and the delete cannot tear the fabric half
                    // down. Loud, not silent; the RPC result stays Ok
                    // (nothing local failed).
                    warn!(
                        network_id = %req.network_id,
                        "delete for a network with no local topology state found the \
                         fabric provider disabled in nwd configuration; any fabric residue \
                         cannot be observed or torn down until the provider is re-enabled \
                         (residue remains visible via the provider ownership journal)"
                    );
                }
                // Ownership cannot be determined: fail closed rather than
                // silently no-op (the original leak was exactly a silent
                // OK).
                Err(e) => {
                    return Ok(Response::new(Self::err_result(&e)));
                }
            }
            // #356 N5: with no state row, the local half (bridge /
            // namespace / dnsmasq / nft table) used to be silently
            // SKIPPED — the restart residue the M4.4 qualification
            // observed. Every local name is derived deterministically
            // from the network id, so run the local teardown by derived
            // names (existence-gated, warn-only), mirroring the fabric
            // half's ownership-journal fallback above. The durable journal
            // (removed later in this handler) still carries the access-mode
            // L2 identity and ownership, so the fallback can also remove the
            // VLAN subinterface nwd created instead of leaking it.
            let fallback_l2 = match self.topology_store.as_ref() {
                Some(store) => match store.load(&req.network_id).await {
                    Ok(Some(spec)) => Some(Self::topology_l2_from_spec(&spec)),
                    Ok(None) => None,
                    Err(e) => {
                        warn!(
                            network_id = %req.network_id,
                            error = %e,
                            "journal entry unreadable during derived-names teardown; \
                             continuing without fallback L2 identity"
                        );
                        None
                    }
                },
                None => None,
            };
            self.executor
                .delete_local_topology_by_derived_names(&req.network_id, fallback_l2.as_ref())
                .await;
        }
        // B9: remove the journal entry once the host topology is gone (or was
        // already gone). A failure here leaves a durable record that would
        // resurrect the topology on the next restart, so the delete fails
        // closed and the idempotent retry clears it.
        if let Err(e) = self.forget_topology(&req.network_id).await {
            return Ok(Response::new(Self::err_result(&e)));
        }
        // Drop the durable policy for the same reason: a stale policy
        // re-applied after a restart against a re-created network with the
        // same id would be the #227 S5 residue class. This also drops the
        // in-memory record, which is only meaningful with a topology. Take
        // the persistence lock so a policy RPC that already passed its
        // topology check cannot re-persist an entry after this removal.
        {
            let _guard = self.policy_persist.lock().await;
            if let Err(e) = self.forget_policies(&req.network_id).await {
                return Ok(Response::new(Self::err_result(&e)));
            }
            self.policy_state.remove(&req.network_id);
            self.rejected_policies.remove(&req.network_id);
        }
        // Drop the durable exposure journal last. Without this, a later nwd
        // restart replays the deleted network's DNAT into an orphan nft table.
        // Fail closed: the journal entry is the only remaining reference, and a
        // retry is idempotent.
        if let Err(e) = self.forget_exposures(&req.network_id).await {
            return Ok(Response::new(Self::err_result(&e)));
        }

        Ok(Response::new(Self::ok_result()))
    }

    async fn get_network_health(
        &self,
        request: Request<proto::NetworkHealthRequest>,
    ) -> Result<Response<proto::NetworkHealthResponse>, Status> {
        let req = request.into_inner();

        let (status, last_error) = if let Some(state) = self.topologies.get(&req.network_id) {
            match self.executor.health(&req.network_id, &state).await {
                Ok(s) => {
                    // Downgrade health if eBPF has load failures
                    let ebpf_failures = self.ebpf_load_failures.load(Ordering::Relaxed);
                    if ebpf_failures > 0 && s == "healthy" {
                        (
                            "degraded".to_string(),
                            format!(
                                "eBPF load failures: {}; traffic may pass unfiltered",
                                ebpf_failures
                            ),
                        )
                    } else {
                        (s, String::new())
                    }
                }
                Err(e) => ("unhealthy".to_string(), e.to_string()),
            }
        } else {
            ("unknown".to_string(), String::new())
        };

        Ok(Response::new(proto::NetworkHealthResponse {
            result: Some(Self::ok_result()),
            network_id: req.network_id,
            health_status: status,
            last_error,
        }))
    }

    async fn list_namespace_state(
        &self,
        _request: Request<proto::ListNamespaceStateRequest>,
    ) -> Result<Response<proto::ListNamespaceStateResponse>, Status> {
        let items: Vec<proto::NamespaceState> = self
            .topologies
            .list()
            .into_iter()
            .map(|s| proto::NamespaceState {
                network_id: s.network_id,
                namespace_name: s.namespace_name,
                bridge_name: s.bridge_name,
                runtime_status: s.runtime_status,
            })
            .collect();

        Ok(Response::new(proto::ListNamespaceStateResponse { items }))
    }

    async fn attach_vm_nic(
        &self,
        request: Request<proto::AttachVmNicRequest>,
    ) -> Result<Response<proto::AttachVmNicResponse>, Status> {
        self.metrics.increment_counter("nwd_attach_vm_nic_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let nic = req.nic.clone().ok_or_else(|| ChvError::InvalidArgument {
            field: "nic".to_string(),
            reason: "missing".to_string(),
        });
        let nic = match nic {
            Ok(n) => n,
            Err(e) => {
                return Ok(Response::new(proto::AttachVmNicResponse {
                    result: Some(Self::err_result(&e)),
                    namespace_handle: String::new(),
                    tap_handle: String::new(),
                    tap_created: false,
                }));
            }
        };

        // Validate optional MAC/IP/replace-MAC before taking the per-network
        // lock or touching topology/tap/DHCP state. Empty values preserve the
        // legacy no-op contract for direct nwd callers.
        if let Err(e) = crate::executor::LinuxExecutor::validate_attach_nic_fields(
            &nic.mac_address,
            &nic.ip_address,
            &req.replace_mac_address,
        ) {
            return Ok(Response::new(proto::AttachVmNicResponse {
                result: Some(Self::err_result(&e)),
                namespace_handle: String::new(),
                tap_handle: String::new(),
                tap_created: false,
            }));
        }

        let op_lock = self.network_op_lock(&nic.network_id);
        let _op_guard = op_lock.lock().await;

        let state = match self.topologies.get(&nic.network_id) {
            Some(s) => s,
            None => {
                let e = ChvError::NotFound {
                    resource: "topology".to_string(),
                    id: nic.network_id.clone(),
                };
                return Ok(Response::new(proto::AttachVmNicResponse {
                    result: Some(Self::err_result(&e)),
                    namespace_handle: String::new(),
                    tap_handle: String::new(),
                    tap_created: false,
                }));
            }
        };

        // E03 fail-closed bridge ownership: an access-mode/cluster network's
        // tap may only attach to the deterministic per-network bridge. A
        // corrupted or spoofed topology row must not be able to place a guest
        // tap on another network's L2.
        let derived_bridge = chv_common::bridge_name_for_network(&nic.network_id);
        let cluster_l2 = state.l2.vlan_id.is_some()
            || state.l2.uplink_iface.is_some()
            || state.l2.migratable
            || state.l2.l2_segment_id.is_some()
            || state.l2.role != "tenant";
        if cluster_l2 && state.bridge_name != derived_bridge {
            let e = ChvError::Conflict {
                resource: "bridge".to_string(),
                id: format!(
                    "network {} is realized on {:?}, expected {:?}",
                    nic.network_id, state.bridge_name, derived_bridge
                ),
            };
            return Ok(Response::new(proto::AttachVmNicResponse {
                result: Some(Self::err_result(&e)),
                namespace_handle: String::new(),
                tap_handle: String::new(),
                tap_created: false,
            }));
        }
        let tap_mtu = match Self::state_effective_mtu(&state) {
            Ok(mtu) => Some(mtu),
            Err(e) => {
                return Ok(Response::new(proto::AttachVmNicResponse {
                    result: Some(Self::err_result(&e)),
                    namespace_handle: String::new(),
                    tap_handle: String::new(),
                    tap_created: false,
                }));
            }
        };

        match self
            .executor
            .attach_vm_nic(
                &nic.network_id,
                &nic.nic_id,
                &nic.vm_id,
                &state.bridge_name,
                tap_mtu,
                &nic.mac_address,
                &nic.ip_address,
                &req.replace_mac_address,
                req.multi_queue,
            )
            .await
        {
            Ok(outcome) => {
                // Auto-load eBPF programs on the new tap interface — MANDATORY for tenant isolation
                let bridge_name = state.bridge_name.clone();
                let namespace_handle = outcome.namespace_handle.clone();
                let tap_handle = outcome.tap_handle.clone();
                let tap_created = outcome.tap_created;
                if let Err(e) = self.ebpf.load_policy_program(&tap_handle).await {
                    tracing::error!(tap = %tap_handle, error = %e, "eBPF policy load failed — refusing NIC attach (default-deny)");
                    self.ebpf_load_failures.fetch_add(1, Ordering::Relaxed);
                    let rollback_note = self.rollback_attached_nic(&nic, &req, &outcome).await;
                    let err = ChvError::Internal {
                        reason: format!(
                            "eBPF policy program failed to load on tap {tap_handle}: {e}{}",
                            rollback_note
                        ),
                    };
                    return Ok(Response::new(proto::AttachVmNicResponse {
                        result: Some(Self::err_result(&err)),
                        namespace_handle: String::new(),
                        tap_handle: String::new(),
                        tap_created: false,
                    }));
                }
                if let Err(e) = self.ebpf.load_ingress_program(&bridge_name).await {
                    tracing::error!(bridge = %bridge_name, error = %e, "eBPF ingress load failed — refusing NIC attach (default-deny)");
                    self.ebpf_load_failures.fetch_add(1, Ordering::Relaxed);
                    let rollback_note = self.rollback_attached_nic(&nic, &req, &outcome).await;
                    let err = ChvError::Internal {
                        reason: format!(
                            "eBPF ingress program failed to load on bridge {bridge_name}: {e}{}",
                            rollback_note
                        ),
                    };
                    return Ok(Response::new(proto::AttachVmNicResponse {
                        result: Some(Self::err_result(&err)),
                        namespace_handle: String::new(),
                        tap_handle: String::new(),
                        tap_created: false,
                    }));
                }

                // Re-scope the CHV firewall/NAT guard sets so the newly attached
                // NIC is covered by CHV default-deny. Fail closed: if a previously
                // applied policy cannot be refreshed, refuse the attach rather
                // than leave the new interface undispatched and unprotected.
                if let Err(e) = self.refresh_policy_scope(&state).await {
                    tracing::error!(
                        network_id = %nic.network_id,
                        error = %e,
                        "policy guard refresh failed — refusing NIC attach (default-deny)"
                    );
                    let rollback_note = self.rollback_attached_nic(&nic, &req, &outcome).await;
                    let err = ChvError::Internal {
                        reason: format!(
                            "CHV policy guard refresh failed on attach (tap {tap_handle}): {e}{}",
                            rollback_note
                        ),
                    };
                    return Ok(Response::new(proto::AttachVmNicResponse {
                        result: Some(Self::err_result(&err)),
                        namespace_handle: String::new(),
                        tap_handle: String::new(),
                        tap_created: false,
                    }));
                }

                let metadata_mac = if nic.mac_address.is_empty() {
                    None
                } else {
                    chv_common::canonical_mac_address(&nic.mac_address).ok()
                };
                self.attachment_metadata.insert(
                    (nic.nic_id.clone(), nic.network_id.clone()),
                    AttachmentMetadata {
                        vm_id: nic.vm_id.clone(),
                        network_id: nic.network_id.clone(),
                        mac_address: metadata_mac,
                        rollback_outcome: Some(outcome),
                    },
                );
                Ok(Response::new(proto::AttachVmNicResponse {
                    result: Some(Self::ok_result()),
                    namespace_handle,
                    tap_handle,
                    tap_created,
                }))
            }
            Err(e) => Ok(Response::new(proto::AttachVmNicResponse {
                result: Some(Self::err_result(&e)),
                namespace_handle: String::new(),
                tap_handle: String::new(),
                tap_created: false,
            })),
        }
    }

    async fn detach_vm_nic(
        &self,
        request: Request<proto::DetachVmNicRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("nwd_detach_vm_nic_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));
        if let Err(e) = Self::validate_encoded_detach_port(&req) {
            return Ok(Response::new(Self::err_result(&e)));
        }
        let op_lock = self.network_op_lock(&req.network_id);
        let _op_guard = op_lock.lock().await;

        let metadata_key = (req.nic_id.clone(), req.network_id.clone());
        let metadata = self
            .attachment_metadata
            .get(&metadata_key)
            .map(|entry| entry.value().clone());
        if let Some(metadata) = metadata.as_ref() {
            if let Err(e) = Self::validate_detach_metadata(&req, metadata) {
                return Ok(Response::new(Self::err_result(&e)));
            }
        }

        let ownership = chv_common::AttachmentOwnership {
            vm_id: req.vm_id.clone(),
            operation_id: req.meta.as_ref().map(|m| m.operation_id.clone()),
            requester: None,
        };
        if req.preserve_tap {
            // ADR-053 O2c rollback of a just-attached port whose tap was
            // reused: never delete the pre-existing tap. Restore its prior
            // state and revert the DHCP transaction when this process retained
            // the attach outcome. Without transactional rollback evidence
            // (for example after an nwd restart) fail closed: the prior tap
            // state and DHCP undo are unknown, so neither a blind DHCP
            // reservation removal nor deleting this attachment metadata is
            // safe.
            let Some(outcome) = metadata
                .as_ref()
                .and_then(|entry| entry.rollback_outcome.as_ref())
            else {
                return Ok(Response::new(Self::err_result(&ChvError::Precondition {
                    code: "NETWORK_ATTACHMENT_ROLLBACK_UNAVAILABLE".to_string(),
                    reason: format!(
                        "no retained transactional attach outcome for port {} on network {}; \
                         preserving the reused tap, DHCP reservation, and attachment metadata \
                         for inspection",
                        req.nic_id, req.network_id
                    ),
                })));
            };
            return match self
                .executor
                .rollback_attach_vm_nic(&req.nic_id, outcome, ownership)
                .await
            {
                Ok(()) => {
                    self.attachment_metadata.remove(&metadata_key);
                    Ok(Response::new(Self::ok_result()))
                }
                Err(e) => Ok(Response::new(Self::err_result(&e))),
            };
        }
        match self.executor.detach_vm_nic(&req.nic_id, ownership).await {
            Ok(()) => {
                // #792: the tap is gone (or was already absent); release this
                // NIC's DHCP reservation. Empty `vm_mac` keeps legacy callers
                // byte-compatible (no-op). A real I/O error fails the detach
                // so the owning delete can retry instead of leaking the
                // reservation.
                if let Err(e) = self
                    .dhcp
                    .remove_dhcp_host(&req.network_id, &req.vm_mac)
                    .await
                {
                    return Ok(Response::new(Self::err_result(&e)));
                }
                self.attachment_metadata.remove(&metadata_key);
                Ok(Response::new(Self::ok_result()))
            }
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn set_firewall_policy(
        &self,
        request: Request<proto::SetFirewallPolicyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("nwd_set_firewall_policy_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let policy = req.policy.ok_or_else(|| ChvError::InvalidArgument {
            field: "policy".to_string(),
            reason: "missing".to_string(),
        });
        let policy = match policy {
            Ok(p) => p,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };

        // Serialize policy record/journal/apply with attach/detach/delete/
        // overlay/scope for this network. Lock order is always
        // network_op_lock -> fabric_ops -> executor/nft locks; hold it across
        // topology read + journal + executor apply so a delete cannot
        // resurrect a journal entry and a concurrent attach cannot snapshot a
        // stale policy half.
        let op_lock = self.network_op_lock(&req.network_id);
        let _op_guard = op_lock.lock().await;

        // CHV firewall policy must be scoped to a CHV-owned interface. Without a
        // known topology owner, fail closed rather than guess a host interface.
        let state = match self.topologies.get(&req.network_id) {
            Some(s) => s,
            None => {
                let e = ChvError::NotFound {
                    resource: "topology".to_string(),
                    id: req.network_id.clone(),
                };
                return Ok(Response::new(Self::err_result(&e)));
            }
        };

        // Reject a payload the engine can never apply BEFORE journaling it as
        // desired state. The journal is replayed fail-closed before serving,
        // so an unapplicable entry would turn the next documented restart
        // into a crash loop that only manual file surgery could clear.
        if let Err(e) = crate::firewall::validate_firewall_policy(&policy.policy_json) {
            // Do not touch `policy_state`: it holds the desired state the
            // durable journal snapshots, and overwriting the last valid entry
            // with an unapplicable payload would erase the post-restart policy
            // (leaving a later attach unscoped). A marker makes
            // refresh_policy_scope refuse the attach until a valid save lands.
            self.mark_policy_rejected(&req.network_id, true).await;
            return Ok(Response::new(Self::err_result(&e)));
        }

        // Record the DESIRED policy state regardless of apply outcome (the
        // topology is ensured at this point). A failed or partial apply must not
        // leave policy_state empty, otherwise a later NIC attach would find
        // nothing to re-scope and the new member could sit outside the CHV
        // boundary (fail-open, #227 S3). refresh_policy_scope re-applies the
        // desired policy, so the boundary converges on the next attach.
        //
        // The same record is written to the durable policy journal, so an nwd
        // restart (or host reboot) restores the guard set instead of serving a
        // recovered topology with no policy. The in-memory pair and the
        // persisted snapshot are mutated under one lock, so a concurrent NAT
        // RPC cannot lose the firewall half (and vice versa).
        if let Err(e) = self
            .record_firewall_policy(&req.network_id, &policy.policy_json, &policy.policy_version)
            .await
        {
            return Ok(Response::new(Self::err_result(&e)));
        }

        match self
            .executor
            .set_firewall_policy(
                &req.network_id,
                &policy.policy_version,
                &policy.policy_json,
                &state.bridge_name,
            )
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn set_nat_policy(
        &self,
        request: Request<proto::SetNatPolicyRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("nwd_set_nat_policy_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let policy = req.policy.ok_or_else(|| ChvError::InvalidArgument {
            field: "policy".to_string(),
            reason: "missing".to_string(),
        });
        let policy = match policy {
            Ok(p) => p,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };

        // Same per-network serialization and lock order as set_firewall_policy.
        let op_lock = self.network_op_lock(&req.network_id);
        let _op_guard = op_lock.lock().await;

        // Same fail-closed ownership requirement as set_firewall_policy.
        let state = match self.topologies.get(&req.network_id) {
            Some(s) => s,
            None => {
                let e = ChvError::NotFound {
                    resource: "topology".to_string(),
                    id: req.network_id.clone(),
                };
                return Ok(Response::new(Self::err_result(&e)));
            }
        };

        // E03 (ADR-032 §4): NAT is conntrack state on one host and is refused
        // for a migratable network. Reject the desired state before journaling
        // it, so a restart cannot replay an unapplicable NAT policy.
        if state.l2.migratable {
            let e = ChvError::Precondition {
                code: "NETWORK_UNSUPPORTED_FOR_MIGRATION".to_string(),
                reason: format!(
                    "network {} is migratable; NAT is refused for migratable networks",
                    req.network_id
                ),
            };
            return Ok(Response::new(Self::err_result(&e)));
        }

        // Reject an unapplicable NAT payload before journaling it (see
        // set_firewall_policy): the journal is replayed fail-closed at
        // startup, so a permanently unapplicable entry would crash-loop nwd.
        if let Err(e) = crate::firewall::validate_nat_policy(&policy.policy_json) {
            // Same marker semantics as the firewall path: keep `policy_state`
            // (and therefore the journal) on the last valid NAT entry, and
            // refuse an attach until a valid NAT save replaces the rejection.
            self.mark_policy_rejected(&req.network_id, false).await;
            return Ok(Response::new(Self::err_result(&e)));
        }

        // Record the DESIRED NAT policy state regardless of apply outcome for
        // the same reason as set_firewall_policy (re-scope convergence, #227
        // S3), and persist it to the durable policy journal so restart/reboot
        // recovery restores the NAT guard as well. The in-memory pair and the
        // persisted snapshot are mutated under one lock (see
        // set_firewall_policy) so a concurrent firewall RPC cannot lose either
        // half of the pair.
        if let Err(e) = self
            .record_nat_policy(&req.network_id, &policy.policy_json, &policy.policy_version)
            .await
        {
            return Ok(Response::new(Self::err_result(&e)));
        }

        match self
            .executor
            .set_nat_policy(
                &req.network_id,
                &policy.policy_version,
                &policy.policy_json,
                &state.bridge_name,
            )
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn ensure_dhcp_scope(
        &self,
        request: Request<proto::EnsureDhcpScopeRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("nwd_ensure_dhcp_scope_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let scope = req.scope.ok_or_else(|| ChvError::InvalidArgument {
            field: "scope".to_string(),
            reason: "missing".to_string(),
        });
        let scope = match scope {
            Ok(s) => s,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };

        if scope.mtu != 0 && !(1280..=9000).contains(&scope.mtu) {
            let e = ChvError::InvalidArgument {
                field: "mtu".to_string(),
                reason: format!("mtu {} is outside the valid range 1280-9000", scope.mtu),
            };
            return Ok(Response::new(Self::err_result(&e)));
        }

        let op_lock = self.network_op_lock(&scope.network_id);
        let _op_guard = op_lock.lock().await;
        if let Err(e) = self.refuse_scope_for_non_chv_dhcp(&scope.network_id) {
            return Ok(Response::new(Self::err_result(&e)));
        }
        let topology = match self.topologies.get(&scope.network_id) {
            Some(state) => state,
            None => {
                let e = ChvError::NotFound {
                    resource: "network".to_string(),
                    id: scope.network_id.clone(),
                };
                return Ok(Response::new(Self::err_result(&e)));
            }
        };
        let topology_effective_mtu = match Self::state_effective_mtu(&topology) {
            Ok(mtu) => mtu,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };
        let effective_mtu = if scope.mtu > 0 {
            if scope.mtu != topology_effective_mtu {
                let e = ChvError::InvalidArgument {
                    field: "mtu".to_string(),
                    reason: format!(
                        "dhcp scope mtu {} conflicts with network {} effective mtu {}",
                        scope.mtu, scope.network_id, topology_effective_mtu
                    ),
                };
                return Ok(Response::new(Self::err_result(&e)));
            }
            scope.mtu
        } else {
            topology_effective_mtu
        };

        match self
            .executor
            .ensure_dhcp_scope(
                &scope.network_id,
                &scope.cidr,
                &scope.range_start,
                &scope.range_end,
                &scope.dns_servers,
                Some(effective_mtu),
            )
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn ensure_dns_scope(
        &self,
        request: Request<proto::EnsureDnsScopeRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("nwd_ensure_dns_scope_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let scope = req.scope.ok_or_else(|| ChvError::InvalidArgument {
            field: "scope".to_string(),
            reason: "missing".to_string(),
        });
        let scope = match scope {
            Ok(s) => s,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };

        let op_lock = self.network_op_lock(&scope.network_id);
        let _op_guard = op_lock.lock().await;
        if let Err(e) = self.refuse_scope_for_non_chv_dhcp(&scope.network_id) {
            return Ok(Response::new(Self::err_result(&e)));
        }

        let fw: Vec<&str> = scope.forwarders.iter().map(|s| s.as_str()).collect();
        let static_records: std::collections::HashMap<String, String> =
            scope.static_records.into_iter().collect();
        match self
            .executor
            .ensure_dns_scope(&scope.network_id, &fw, &static_records)
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn expose_service(
        &self,
        request: Request<proto::ExposeServiceRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics.increment_counter("nwd_expose_service_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        let exposure = req.exposure.ok_or_else(|| ChvError::InvalidArgument {
            field: "exposure".to_string(),
            reason: "missing".to_string(),
        });
        let exposure = match exposure {
            Ok(e) => e,
            Err(e) => return Ok(Response::new(Self::err_result(&e))),
        };

        match self
            .executor
            .expose_service(
                &exposure.network_id,
                &exposure.exposure_id,
                &exposure.protocol,
                exposure.external_port,
                &exposure.target_ip,
                exposure.target_port,
                &exposure.mode,
            )
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn withdraw_service_exposure(
        &self,
        request: Request<proto::WithdrawServiceExposureRequest>,
    ) -> Result<Response<proto::Result>, Status> {
        self.metrics
            .increment_counter("nwd_withdraw_service_exposure_total");
        let req = request.into_inner();
        let _span = req
            .meta
            .as_ref()
            .map(|m| operation_span(&m.operation_id))
            .unwrap_or_else(|| operation_span(""));

        match self
            .executor
            .withdraw_service_exposure(&req.network_id, &req.exposure_id)
            .await
        {
            Ok(()) => Ok(Response::new(Self::ok_result())),
            Err(e) => Ok(Response::new(Self::err_result(&e))),
        }
    }

    async fn update_overlay(
        &self,
        request: Request<proto::UpdateOverlayRequest>,
    ) -> Result<Response<proto::UpdateOverlayResponse>, Status> {
        self.metrics.increment_counter("nwd_update_overlay_total");
        let req = request.into_inner();
        // Serialize with ensure/attach/detach/delete/policy/scope for this
        // network BEFORE reading state or taking fabric_ops. Lock order is
        // always network_op_lock -> fabric_ops -> executor locks. Hold both
        // across state read, fabric apply, upsert, policy refresh/rollback so
        // a queued update cannot fence against a stale snapshot and a policy
        // RPC cannot re-scope between overlay graft and guard refresh.
        let op_lock = self.network_op_lock(&req.network_id);
        let _op_guard = op_lock.lock().await;
        let _fabric_guard = self.fabric_ops.lock().await;

        let state = match self.topologies.get(&req.network_id) {
            Some(s) => s,
            None => {
                let e = ChvError::NotFound {
                    resource: "topology".to_string(),
                    id: req.network_id.clone(),
                };
                return Ok(Response::new(proto::UpdateOverlayResponse {
                    result: Some(Self::err_result(&e)),
                    effective_tenant_mtu: 0,
                }));
            }
        };

        if req.vni == 0 {
            let e = ChvError::InvalidArgument {
                field: "vni".to_string(),
                reason: "VNI must be > 0 for overlay update".to_string(),
            };
            return Ok(Response::new(proto::UpdateOverlayResponse {
                result: Some(Self::err_result(&e)),
                effective_tenant_mtu: 0,
            }));
        }

        // VNI range validation: VXLAN VNI is a 24-bit field (max 16777215)
        if req.vni > 16_777_215 {
            let e = ChvError::InvalidArgument {
                field: "vni".to_string(),
                reason: format!("VNI {} exceeds maximum 16777215", req.vni),
            };
            return Ok(Response::new(proto::UpdateOverlayResponse {
                result: Some(Self::err_result(&e)),
                effective_tenant_mtu: 0,
            }));
        }

        // Stretched-L2 fabric path (ADR-021): the legacy nolearning
        // VXLAN/FDB datapath was retired; a fabric plan is required.
        // Generation fencing happens here (the handler owns the topology
        // table); the executor applies, grafts the consumer veth into the
        // tenant bridge, and returns the applied generation/MTU for state
        // persistence.
        let fabric_plan = match req.fabric.as_ref() {
            Some(plan) => plan,
            None => {
                let e = ChvError::InvalidArgument {
                    field: "fabric".to_string(),
                    reason: "the legacy nolearning VXLAN/FDB datapath was retired by ADR-021; \
                            a fabric plan is required for overlay updates"
                        .to_string(),
                };
                return Ok(Response::new(proto::UpdateOverlayResponse {
                    result: Some(Self::err_result(&e)),
                    effective_tenant_mtu: 0,
                }));
            }
        };

        if let Some(applied_gen) = state.fabric_plan_generation {
            if fabric_plan.plan_generation < applied_gen {
                let e = ChvError::StaleGeneration {
                    resource: "network".to_string(),
                    id: req.network_id.clone(),
                    expected: applied_gen.to_string(),
                    got: fabric_plan.plan_generation.to_string(),
                };
                return Ok(Response::new(proto::UpdateOverlayResponse {
                    result: Some(Self::err_result(&e)),
                    effective_tenant_mtu: 0,
                }));
            }
        }

        // VNI binding fence (M1): a binding_generation LOWER than the last
        // applied one is a stale binding (e.g. a VNI re-bind raced by an
        // older in-flight plan); applying it would strand the datapath on
        // an outdated VNI. A higher or changed binding generation proceeds
        // to re-apply — the update path never short-circuits.
        if let Some(applied_binding) = state.binding_generation {
            if fabric_plan.binding_generation < applied_binding {
                let e = ChvError::StaleGeneration {
                    resource: "network vni binding".to_string(),
                    id: req.network_id.clone(),
                    expected: applied_binding.to_string(),
                    got: fabric_plan.binding_generation.to_string(),
                };
                return Ok(Response::new(proto::UpdateOverlayResponse {
                    result: Some(Self::err_result(&e)),
                    effective_tenant_mtu: 0,
                }));
            }
        }

        if fabric_plan.tenant_mtu != 0 && !(1280..=9000).contains(&fabric_plan.tenant_mtu) {
            let e = ChvError::InvalidArgument {
                field: "fabric.tenant_mtu".to_string(),
                reason: format!(
                    "tenant MTU {} is outside the valid range 1280-9000",
                    fabric_plan.tenant_mtu
                ),
            };
            return Ok(Response::new(proto::UpdateOverlayResponse {
                result: Some(Self::err_result(&e)),
                effective_tenant_mtu: 0,
            }));
        }
        if let Err(e) = Self::validate_l2_fabric_mtu_conflict(
            state.l2.mtu,
            fabric_plan.tenant_mtu,
            state.tenant_mtu,
            &req.network_id,
        ) {
            return Ok(Response::new(proto::UpdateOverlayResponse {
                result: Some(Self::err_result(&e)),
                effective_tenant_mtu: 0,
            }));
        }

        // Refuse before touching the datapath if the last policy save was
        // rejected. The overlay apply grafts a consumer veth into the tenant
        // bridge, and there is no desired policy to re-scope it with; applying
        // first would leave it outside the guard set (the base hooks are
        // `policy accept`). A concurrent rejection can still land after this
        // check, so the refresh below rolls the overlay back on failure.
        if let Some(e) = self.rejection_error(&req.network_id) {
            return Ok(Response::new(proto::UpdateOverlayResponse {
                result: Some(Self::err_result(&e)),
                effective_tenant_mtu: 0,
            }));
        }

        return match self
            .executor
            .apply_fabric_overlay(&req.network_id, req.vni, fabric_plan, &state.bridge_name)
            .await
        {
            Ok(applied) => {
                self.metrics.increment_nwd_fabric_apply("success");
                let updated_state = TopologyState {
                    vni: Some(req.vni),
                    tenant_mtu: Some(applied.tenant_mtu),
                    fabric_plan_generation: Some(applied.plan_generation),
                    binding_generation: Some(applied.binding_generation),
                    ..state.clone()
                };
                // Re-assert the CHV firewall/NAT guard scope: the fabric
                // consumer veth just joined the tenant bridge (same
                // reasoning as NIC attach; fail closed). A rejected policy
                // has no desired state to re-scope with, so on failure roll
                // the overlay back: leaving the new veth grafted would put it
                // outside the guard set.
                if let Err(e) = self.refresh_policy_scope(&updated_state).await {
                    let rollback_note =
                        match self.executor.remove_fabric_overlay(&req.network_id).await {
                            Ok(()) => {
                                self.metrics.increment_nwd_fabric_remove("success");
                                match self
                                    .executor
                                    .reassert_tenant_mtu(
                                        &req.network_id,
                                        &updated_state.bridge_name,
                                        &updated_state.subnet_cidr,
                                        &updated_state.gateway_ip,
                                        None,
                                    )
                                    .await
                                {
                                    Ok(()) => {
                                        "the fabric overlay was rolled back and the generation \
                                         fence cleared; retry with the latest plan"
                                    }
                                    Err(mtu_err) => {
                                        error!(
                                            network_id = %req.network_id,
                                            error = %mtu_err,
                                            "failed to reset the bridge MTU after rolling back a \
                                             fabric overlay"
                                        );
                                        "the fabric overlay was rolled back and the generation \
                                         fence cleared, but the bridge MTU reset failed and may \
                                         remain at the fabric value; retry with the latest plan"
                                    }
                                }
                            }
                            Err(remove_err) => {
                                self.metrics.increment_nwd_fabric_remove("failure");
                                error!(
                                    network_id = %req.network_id,
                                    error = %remove_err,
                                    "failed to roll back a fabric overlay after the policy guard \
                                     refresh failed; the consumer veth may remain outside the \
                                     guard"
                                );
                                "the fabric overlay rollback FAILED and the generation fence was \
                                 cleared; the consumer veth may remain grafted and unguarded"
                            }
                        };
                    self.topologies.upsert(TopologyState {
                        vni: None,
                        tenant_mtu: None,
                        fabric_plan_generation: None,
                        binding_generation: None,
                        ..state.clone()
                    });
                    let e = ChvError::Internal {
                        reason: format!("{e}; {rollback_note}"),
                    };
                    return Ok(Response::new(proto::UpdateOverlayResponse {
                        result: Some(Self::err_result(&e)),
                        effective_tenant_mtu: 0,
                    }));
                }
                // Effective-MTU change (m8 parity with ensure): the running
                // bridge ports (TAPs and the fabric consumer veth) and dnsmasq
                // option 26 still carry the old effective MTU. Re-assert them
                // after the guard refresh and before persisting the new state;
                // the overlay is already guarded, so an MTU failure must not
                // roll it back, and leaving the old state makes the retry
                // re-enter this path.
                let old_effective_mtu = match Self::state_effective_mtu(&state) {
                    Ok(mtu) => mtu,
                    Err(e) => {
                        return Ok(Response::new(proto::UpdateOverlayResponse {
                            result: Some(Self::err_result(&e)),
                            effective_tenant_mtu: 0,
                        }));
                    }
                };
                let new_effective_mtu =
                    match Self::resolve_effective_mtu(Some(applied.tenant_mtu), state.l2.mtu) {
                        Ok(mtu) => mtu,
                        Err(e) => {
                            return Ok(Response::new(proto::UpdateOverlayResponse {
                                result: Some(Self::err_result(&e)),
                                effective_tenant_mtu: 0,
                            }));
                        }
                    };
                if old_effective_mtu != new_effective_mtu {
                    if let Err(e) = self
                        .executor
                        .reassert_tenant_mtu(
                            &req.network_id,
                            &updated_state.bridge_name,
                            &updated_state.subnet_cidr,
                            &updated_state.gateway_ip,
                            Some(new_effective_mtu),
                        )
                        .await
                    {
                        return Ok(Response::new(proto::UpdateOverlayResponse {
                            result: Some(Self::err_result(&e)),
                            effective_tenant_mtu: 0,
                        }));
                    }
                }
                self.topologies.upsert(updated_state);
                info!(
                    network_id = %req.network_id,
                    vni = req.vni,
                    plan_generation = applied.plan_generation,
                    tenant_mtu = applied.tenant_mtu,
                    "fabric overlay updated"
                );
                Ok(Response::new(proto::UpdateOverlayResponse {
                    result: Some(Self::ok_result()),
                    effective_tenant_mtu: applied.tenant_mtu,
                }))
            }
            Err(e) => {
                self.metrics.increment_nwd_fabric_apply("failure");
                Ok(Response::new(proto::UpdateOverlayResponse {
                    result: Some(Self::err_result(&e)),
                    effective_tenant_mtu: 0,
                }))
            }
        };
    }

    async fn send_gratuitous_arp(
        &self,
        request: Request<proto::SendGratuitousArpRequest>,
    ) -> Result<Response<proto::SendGratuitousArpResponse>, Status> {
        self.metrics
            .increment_counter("nwd_send_gratuitous_arp_total");
        let req = request.into_inner();

        let state = match self.topologies.get(&req.network_id) {
            Some(s) => s,
            None => {
                let e = ChvError::NotFound {
                    resource: "topology".to_string(),
                    id: req.network_id.clone(),
                };
                return Ok(Response::new(proto::SendGratuitousArpResponse {
                    result: Some(Self::err_result(&e)),
                }));
            }
        };

        if let Err(e) = self
            .executor
            .send_gratuitous_arp(&state.namespace_name, &req.bridge_name, &req.vm_ip)
            .await
        {
            return Ok(Response::new(proto::SendGratuitousArpResponse {
                result: Some(Self::err_result(&e)),
            }));
        }

        info!(
            network_id = %req.network_id,
            vm_ip = %req.vm_ip,
            bridge_name = %req.bridge_name,
            "gratuitous ARP sent"
        );

        Ok(Response::new(proto::SendGratuitousArpResponse {
            result: Some(Self::ok_result()),
        }))
    }

    async fn update_security_policy(
        &self,
        request: Request<proto::SecurityPolicy>,
    ) -> Result<Response<proto::UpdateSecurityPolicyResponse>, Status> {
        self.metrics
            .increment_counter("nwd_update_security_policy_total");
        let policy = request.into_inner();

        let key = format!("{}:{}", policy.network_id, policy.vm_id);
        let vm_id = policy.vm_id.clone();
        let default_action = if policy.default_action == proto::PolicyAction::PolicyAllow as i32 {
            1u8
        } else {
            0u8
        };

        // Convert proto rules to eBPF rules; an overlong vm_id is rejected
        // rather than silently truncated into a colliding map key.
        let ebpf_rules = match ebpf::proto_to_ebpf_rules(&vm_id, &policy) {
            Ok(rules) => rules,
            Err(e) => {
                return Ok(Response::new(proto::UpdateSecurityPolicyResponse {
                    result: Some(Self::err_result(&e)),
                }));
            }
        };

        info!(
            vm_id = %policy.vm_id,
            network_id = %policy.network_id,
            rule_count = policy.rules.len(),
            ebpf_available = self.ebpf.is_available(),
            "security policy stored"
        );
        self.security_policies.insert(key, policy);

        // Push rules to eBPF maps
        if let Err(e) = self.ebpf.update_rules(&vm_id, &ebpf_rules).await {
            tracing::warn!(vm_id = %vm_id, error = %e, "failed to update eBPF rules");
        }
        if let Err(e) = self.ebpf.set_default_action(&vm_id, default_action).await {
            tracing::warn!(vm_id = %vm_id, error = %e, "failed to set eBPF default action");
        }

        Ok(Response::new(proto::UpdateSecurityPolicyResponse {
            result: Some(Self::ok_result()),
        }))
    }

    async fn update_rate_limit(
        &self,
        request: Request<proto::RateLimitPolicy>,
    ) -> Result<Response<proto::UpdateRateLimitResponse>, Status> {
        self.metrics
            .increment_counter("nwd_update_rate_limit_total");
        let policy = request.into_inner();

        let vm_id = policy.vm_id.clone();
        let ebpf_rl = match ebpf::proto_to_ebpf_rate_limit(&policy) {
            Ok(rl) => rl,
            Err(e) => {
                return Ok(Response::new(proto::UpdateRateLimitResponse {
                    result: Some(Self::err_result(&e)),
                }));
            }
        };

        info!(
            vm_id = %policy.vm_id,
            rate_bps = policy.rate_bps,
            burst_bytes = policy.burst_bytes,
            ebpf_available = self.ebpf.is_available(),
            "rate limit policy stored"
        );
        self.rate_limit_policies
            .insert(policy.vm_id.clone(), policy);

        // Push rate limit to eBPF maps
        if let Err(e) = self.ebpf.update_rate_limit(&vm_id, &ebpf_rl).await {
            tracing::warn!(vm_id = %vm_id, error = %e, "failed to update eBPF rate limit");
        }

        Ok(Response::new(proto::UpdateRateLimitResponse {
            result: Some(Self::ok_result()),
        }))
    }

    async fn get_overlay_status(
        &self,
        request: Request<proto::GetOverlayStatusRequest>,
    ) -> Result<Response<proto::OverlayStatus>, Status> {
        let req = request.into_inner();

        let state = match self.topologies.get(&req.network_id) {
            Some(s) => s,
            None => {
                return Ok(Response::new(proto::OverlayStatus {
                    network_id: req.network_id,
                    vni: 0,
                    vxlan_interface_up: false,
                    fdb_entry_count: 0,
                    ebpf_programs_loaded: 0,
                }));
            }
        };

        // Try to determine VNI from topology; for now look it up from state
        // In a full implementation, TopologyState would track VNI.
        // We use a best-effort approach: check if any overlay exists.
        let vni = state.vni.unwrap_or(0);
        if vni == 0 {
            return Ok(Response::new(proto::OverlayStatus {
                network_id: req.network_id,
                vni: 0,
                vxlan_interface_up: false,
                fdb_entry_count: 0,
                ebpf_programs_loaded: 0,
            }));
        }

        // Fabric-backed topologies (ADR-021) report from the fabric
        // provider. The legacy nolearning VXLAN datapath is retired, so a
        // topology without an applied fabric plan reports down.
        let status_info = if state.fabric_plan_generation.is_some() {
            match self.executor.fabric_overlay_status(&req.network_id).await {
                Ok(info) => info,
                // Provider disabled in configuration after the overlay was
                // applied: the overlay state is unobservable in this
                // process; report a truthful "down" rather than failing
                // the read (nothing is invented — the fields stay zero).
                Err(ChvError::InvalidArgument { field, reason })
                    if field == "fabric" && reason.contains("disabled") =>
                {
                    OverlayStatusInfo {
                        vxlan_interface_up: false,
                        fdb_entry_count: 0,
                    }
                }
                // Provider errors (foreign state, IO, ...) are surfaced
                // through the structured ChvError mapping — never masked
                // as a "down" status (m9). OverlayStatus carries no
                // in-band result field, so the mapped tonic Status is the
                // error channel for this RPC.
                Err(e) => return Err(Status::from(e)),
            }
        } else {
            OverlayStatusInfo {
                vxlan_interface_up: false,
                fdb_entry_count: 0,
            }
        };

        Ok(Response::new(proto::OverlayStatus {
            network_id: req.network_id,
            vni,
            vxlan_interface_up: status_info.vxlan_interface_up,
            fdb_entry_count: status_info.fdb_entry_count,
            ebpf_programs_loaded: self.ebpf.loaded_program_count(),
        }))
    }

    async fn get_fabric_identity(
        &self,
        request: Request<proto::GetFabricIdentityRequest>,
    ) -> Result<Response<proto::FabricIdentityResponse>, Status> {
        self.metrics
            .increment_counter("nwd_get_fabric_identity_total");
        let _ = request.into_inner();

        // Fail closed with an in-band error when the fabric provider is
        // disabled: no identity is invented, and no key is ever returned as
        // private material (only the public key leaves this handler).
        match self.executor.fabric_identity().await {
            Ok(identity) => Ok(Response::new(proto::FabricIdentityResponse {
                result: Some(Self::ok_result()),
                public_key: identity.public_key,
                underlay_mtu: identity.underlay_mtu,
            })),
            Err(e) => Ok(Response::new(proto::FabricIdentityResponse {
                result: Some(Self::err_result(&e)),
                public_key: String::new(),
                underlay_mtu: 0,
            })),
        }
    }
}

#[cfg(test)]
mod l2_validation_tests {
    use super::*;
    use chv_config::{FeatureGate, NetworkFeatures, NetworkUplinkConfig};

    type Impl = NetworkServiceImpl<crate::executor::LinuxExecutor>;

    fn features() -> NetworkFeatures {
        NetworkFeatures {
            vlan: FeatureGate { enabled: true },
            uplinks: vec![
                NetworkUplinkConfig {
                    name: "eno1".to_string(),
                    roles: vec!["tenant".to_string()],
                    mtu: Some(9000),
                },
                NetworkUplinkConfig {
                    name: "eno2".to_string(),
                    roles: vec!["migration".to_string()],
                    mtu: Some(9000),
                },
            ],
            default_uplink: None,
            reserved_interfaces: Vec::new(),
        }
    }

    fn spec(network_id: &str) -> proto::TopologySpec {
        proto::TopologySpec {
            network_id: network_id.to_string(),
            bridge_name: chv_common::bridge_name_for_network(network_id),
            subnet_cidr: "10.30.0.0/24".to_string(),
            gateway_ip: "10.30.0.1".to_string(),
            ..Default::default()
        }
    }

    fn tagged(network_id: &str, vlan: u32) -> proto::TopologySpec {
        proto::TopologySpec {
            vlan_id: Some(vlan),
            uplink_iface: "eno1".to_string(),
            l2_segment_id: "rack-a/leaf1".to_string(),
            ..spec(network_id)
        }
    }

    #[test]
    fn gate_off_refuses_every_access_mode_shape() {
        let off = NetworkFeatures::default();
        let mut tagged_spec = tagged("net-1", 100);
        let err = Impl::resolve_and_validate_l2(&off, &mut tagged_spec).unwrap_err();
        assert!(
            matches!(err, ChvError::FeatureDisabled { .. }),
            "got {err:?}"
        );

        // Even a bare uplink or non-tenant role is cluster-scoped.
        let mut migratable = spec("net-1");
        migratable.migratable = true;
        assert!(matches!(
            Impl::resolve_and_validate_l2(&off, &mut migratable).unwrap_err(),
            ChvError::FeatureDisabled { .. }
        ));
        let mut role = spec("net-1");
        role.role = "migration".to_string();
        assert!(matches!(
            Impl::resolve_and_validate_l2(&off, &mut role).unwrap_err(),
            ChvError::FeatureDisabled { .. }
        ));
    }

    #[test]
    fn historical_tenant_spec_needs_no_vlan_features() {
        // A spec with no E03 fields must keep resolving to the old defaults
        // even when the gate is off.
        let off = NetworkFeatures::default();
        let mut bare = spec("net-legacy");
        Impl::resolve_and_validate_l2(&off, &mut bare).unwrap();
        assert_eq!(bare.mtu, 1500);
        assert_eq!(bare.dhcp_mode, "chv");
        assert_eq!(bare.role, "tenant");
        assert_eq!(bare.uplink_iface, "");
    }

    #[test]
    fn tagged_spec_defaults_to_external_dhcp_and_declared_uplink() {
        let mut spec = tagged("net-tagged", 100);
        Impl::resolve_and_validate_l2(&features(), &mut spec).unwrap();
        assert_eq!(spec.vlan_id, Some(100));
        assert_eq!(spec.uplink_iface, "eno1");
        assert_eq!(spec.dhcp_mode, "external");
        assert_eq!(spec.mtu, 1500);
        assert_eq!(spec.role, "tenant");
    }

    #[test]
    fn default_uplink_is_used_only_when_the_network_names_none() {
        let mut features = features();
        features.default_uplink = Some("eno1".to_string());
        let mut spec = proto::TopologySpec {
            vlan_id: Some(200),
            ..spec("net-default")
        };
        Impl::resolve_and_validate_l2(&features, &mut spec).unwrap();
        assert_eq!(spec.uplink_iface, "eno1");

        // An explicitly named undeclared uplink is never silently replaced by
        // the default.
        let mut wrong = tagged("net-wrong", 201);
        wrong.uplink_iface = "eno9".to_string();
        let err = Impl::resolve_and_validate_l2(&features, &mut wrong).unwrap_err();
        assert!(err.to_string().contains("UPLINK_MISSING"), "got {err}");
    }

    #[test]
    fn tagged_spec_without_any_uplink_is_refused() {
        let mut features = features();
        features.default_uplink = None;
        let mut spec = proto::TopologySpec {
            vlan_id: Some(100),
            l2_segment_id: "seg".to_string(),
            ..spec("net-no-uplink")
        };
        let err = Impl::resolve_and_validate_l2(&features, &mut spec).unwrap_err();
        assert!(err.to_string().contains("UPLINK_MISSING"), "got {err}");
    }

    #[test]
    fn vlan_and_mtu_ranges_are_enforced() {
        for vlan in [0_u32, 4095, 5000] {
            let mut spec = tagged("net-range", vlan);
            assert!(
                Impl::resolve_and_validate_l2(&features(), &mut spec).is_err(),
                "vlan {vlan} must be refused"
            );
        }
        for mtu in [1279_u32, 9001] {
            let mut spec = proto::TopologySpec {
                mtu,
                ..tagged("net-mtu", 100)
            };
            assert!(
                Impl::resolve_and_validate_l2(&features(), &mut spec).is_err(),
                "mtu {mtu} must be refused"
            );
        }
        // 0 is the proto "unspecified" sentinel, not an out-of-range value.
        let mut unspecified = proto::TopologySpec {
            mtu: 0,
            ..tagged("net-mtu-unset", 100)
        };
        Impl::resolve_and_validate_l2(&features(), &mut unspecified).unwrap();
        assert_eq!(unspecified.mtu, 1500);
        let mut ok = proto::TopologySpec {
            mtu: 9000,
            ..tagged("net-mtu-ok", 100)
        };
        Impl::resolve_and_validate_l2(&features(), &mut ok).unwrap();
        assert_eq!(ok.mtu, 9000);
    }

    #[test]
    fn fabric_tenant_mtu_range_is_enforced() {
        let mut ok = proto::TopologySpec {
            fabric: Some(proto::FabricPlan {
                tenant_mtu: 1380,
                ..Default::default()
            }),
            ..spec("net-fabric-mtu-ok")
        };
        Impl::resolve_and_validate_l2(&features(), &mut ok).unwrap();
        assert_eq!(ok.fabric.as_ref().unwrap().tenant_mtu, 1380);

        for invalid in [1_u32, 1279, 9001] {
            let mut bad = proto::TopologySpec {
                fabric: Some(proto::FabricPlan {
                    tenant_mtu: invalid,
                    ..Default::default()
                }),
                ..spec("net-fabric-mtu-bad")
            };
            let err = Impl::resolve_and_validate_l2(&features(), &mut bad).unwrap_err();
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "fabric.tenant_mtu"),
                "fabric tenant_mtu {invalid} must be refused, got {err:?}"
            );
        }
    }

    #[test]
    fn resolve_effective_mtu_prefers_fabric_and_defaults_to_1500() {
        assert_eq!(Impl::resolve_effective_mtu(None, 0).unwrap(), 1500);
        assert_eq!(Impl::resolve_effective_mtu(None, 1400).unwrap(), 1400);
        assert_eq!(Impl::resolve_effective_mtu(Some(1380), 1400).unwrap(), 1380);
        assert_eq!(Impl::resolve_effective_mtu(Some(0), 1400).unwrap(), 1400);
        for (fabric, l2) in [(Some(1279), 1500), (None, 9001), (Some(9001), 1500)] {
            let err = Impl::resolve_effective_mtu(fabric, l2).unwrap_err();
            assert!(
                matches!(err, ChvError::InvalidArgument { ref field, .. } if field == "mtu"),
                "out-of-range effective MTU must fail closed, got {err:?}"
            );
        }
    }

    #[test]
    fn declared_uplink_mtu_below_the_network_is_refused() {
        let mut too_small = features();
        too_small.uplinks[0].mtu = Some(1500);
        let mut spec = proto::TopologySpec {
            mtu: 9000,
            ..tagged("net-mtu-declared", 100)
        };
        let err = Impl::resolve_and_validate_l2(&too_small, &mut spec).unwrap_err();
        assert!(
            err.to_string().contains("MTU_MISMATCH"),
            "declared uplink MTU must bound the network: {err}"
        );

        // The largest declared MTU that still fits is accepted; the executor
        // separately measures the live device.
        let mut exact = features();
        exact.uplinks[0].mtu = Some(9000);
        let mut spec = proto::TopologySpec {
            mtu: 9000,
            ..tagged("net-mtu-exact", 100)
        };
        Impl::resolve_and_validate_l2(&exact, &mut spec).expect("9000 fits a declared 9000");
    }

    #[test]
    fn dhcp_and_role_enums_are_enforced() {
        let mut spec = proto::TopologySpec {
            dhcp_mode: "bogus".to_string(),
            ..tagged("net-dhcp", 100)
        };
        assert!(Impl::resolve_and_validate_l2(&features(), &mut spec).is_err());

        let mut spec = proto::TopologySpec {
            role: "bogus".to_string(),
            ..tagged("net-role", 100)
        };
        assert!(Impl::resolve_and_validate_l2(&features(), &mut spec).is_err());
    }

    #[test]
    fn migratable_requires_segment_and_forbids_chv_dhcp() {
        let mut no_segment = proto::TopologySpec {
            migratable: true,
            vlan_id: Some(100),
            uplink_iface: "eno1".to_string(),
            ..spec("net-mig")
        };
        let err = Impl::resolve_and_validate_l2(&features(), &mut no_segment).unwrap_err();
        assert!(err.to_string().contains("l2_segment_id"), "got {err}");

        let mut chv = proto::TopologySpec {
            migratable: true,
            l2_segment_id: "seg".to_string(),
            dhcp_mode: "chv".to_string(),
            ..tagged("net-mig", 100)
        };
        let err = Impl::resolve_and_validate_l2(&features(), &mut chv).unwrap_err();
        assert!(
            err.to_string().contains("DHCP_MULTI_HOST_FORBIDDEN"),
            "got {err}"
        );

        // A non-migratable network that still declares a cluster-scoped
        // segment must not get a per-host dnsmasq either (cluster spec §5.9).
        let mut shared = proto::TopologySpec {
            l2_segment_id: "seg".to_string(),
            dhcp_mode: "chv".to_string(),
            ..tagged("net-shared", 100)
        };
        let err = Impl::resolve_and_validate_l2(&features(), &mut shared).unwrap_err();
        assert!(
            err.to_string().contains("DHCP_MULTI_HOST_FORBIDDEN"),
            "got {err}"
        );

        // Without a declared segment a single-host VLAN may still keep CHV
        // DHCP; that path must continue to work.
        let mut host_local = proto::TopologySpec {
            dhcp_mode: "chv".to_string(),
            ..tagged("net-host-local", 100)
        };
        host_local.l2_segment_id.clear();
        Impl::resolve_and_validate_l2(&features(), &mut host_local)
            .expect("host-local VLAN keeps CHV DHCP");
    }

    #[test]
    fn fabric_and_access_mode_are_mutually_exclusive() {
        let mut spec = proto::TopologySpec {
            fabric: Some(proto::FabricPlan::default()),
            ..tagged("net-fabric", 100)
        };
        let err = Impl::resolve_and_validate_l2(&features(), &mut spec).unwrap_err();
        assert!(err.to_string().contains("mutually exclusive"), "got {err}");
    }

    #[test]
    fn access_mode_network_requires_the_deterministic_bridge() {
        let mut spec = proto::TopologySpec {
            bridge_name: "br-chosen-by-caller".to_string(),
            ..tagged("net-bridge", 100)
        };
        let err = Impl::resolve_and_validate_l2(&features(), &mut spec).unwrap_err();
        assert!(
            err.to_string().contains("deterministic bridge"),
            "got {err}"
        );
    }

    #[test]
    fn uplink_role_assignment_is_enforced() {
        let mut spec = proto::TopologySpec {
            role: "migration".to_string(),
            ..tagged("net-roles", 100)
        };
        // eno1 is declared for tenant only.
        let err = Impl::resolve_and_validate_l2(&features(), &mut spec).unwrap_err();
        assert!(err.to_string().contains("declared for roles"), "got {err}");

        // eno2 is declared for migration, so it is accepted.
        let mut ok = proto::TopologySpec {
            role: "migration".to_string(),
            uplink_iface: "eno2".to_string(),
            ..tagged("net-roles-ok", 100)
        };
        Impl::resolve_and_validate_l2(&features(), &mut ok).unwrap();
        assert_eq!(ok.uplink_iface, "eno2");
    }

    #[test]
    fn reserved_management_or_migration_interface_is_never_an_uplink() {
        let mut reserved = features();
        reserved.reserved_interfaces = vec!["eno1".to_string()];
        let mut spec = tagged("net-reserved", 100);
        let err = Impl::resolve_and_validate_l2(&reserved, &mut spec).unwrap_err();
        assert!(err.to_string().contains("reserved"), "got {err}");

        // A different, unreserved declared uplink still works.
        let mut ok = proto::TopologySpec {
            uplink_iface: "eno2".to_string(),
            role: "migration".to_string(),
            ..tagged("net-reserved-ok", 100)
        };
        Impl::resolve_and_validate_l2(&reserved, &mut ok).unwrap();
    }

    #[test]
    fn derived_vlan_interface_name_must_fit_ifnamsiz() {
        let mut features = features();
        features.uplinks.push(NetworkUplinkConfig {
            name: "a-very-long-uplink".to_string(),
            roles: vec!["tenant".to_string()],
            mtu: Some(9000),
        });
        let mut spec = proto::TopologySpec {
            uplink_iface: "a-very-long-uplink".to_string(),
            ..tagged("net-long", 100)
        };
        let err = Impl::resolve_and_validate_l2(&features, &mut spec).unwrap_err();
        assert!(err.to_string().contains("15 bytes"), "got {err}");
    }

    #[test]
    fn re_ensure_preserves_nwd_vlan_device_ownership() {
        let owned = TopologyL2 {
            vlan_id: Some(100),
            uplink_iface: Some("eno1".to_string()),
            ..TopologyL2::default()
        };
        let owned = TopologyL2 {
            vlan_device_owned: true,
            ..owned
        };

        // The control plane never sends the ownership bit; a same-identity
        // re-ensure must carry the stored `true` forward so teardown still
        // knows the device is CHV's to delete.
        let mut same = tagged("net-owned", 100);
        preserve_vlan_device_ownership(Some(&owned), &mut same);
        assert!(same.vlan_device_owned);

        // A different identity must not inherit the old network's ownership.
        let mut other = tagged("net-owned", 200);
        preserve_vlan_device_ownership(Some(&owned), &mut other);
        assert!(!other.vlan_device_owned);

        // An unowned (operator-created) device stays unowned.
        let unowned = TopologyL2 {
            vlan_device_owned: false,
            ..owned
        };
        let mut reopened = tagged("net-owned", 100);
        preserve_vlan_device_ownership(Some(&unowned), &mut reopened);
        assert!(!reopened.vlan_device_owned);
    }

    #[test]
    fn l2_identity_is_immutable_after_apply_but_null_fields_may_fill_once() {
        let applied = TopologyL2 {
            vlan_id: Some(100),
            uplink_iface: Some("eno1".to_string()),
            l2_segment_id: Some("seg".to_string()),
            mtu: 1500,
            dhcp_mode: "external".to_string(),
            migratable: false,
            role: "tenant".to_string(),
            vlan_device_owned: true,
        };

        // Same identity with a different MTU/DHCP/migratable is a normal
        // update, not an identity change.
        let updated = TopologyL2 {
            mtu: 9000,
            dhcp_mode: "none".to_string(),
            migratable: true,
            ..applied.clone()
        };
        assert_eq!(Impl::l2_identity_change(&applied, &updated), None);

        for (field, changed) in [
            (
                "vlan_id",
                TopologyL2 {
                    vlan_id: Some(200),
                    ..applied.clone()
                },
            ),
            (
                "uplink_iface",
                TopologyL2 {
                    uplink_iface: Some("eno2".to_string()),
                    ..applied.clone()
                },
            ),
            (
                "l2_segment_id",
                TopologyL2 {
                    l2_segment_id: Some("other".to_string()),
                    ..applied.clone()
                },
            ),
            (
                "role",
                TopologyL2 {
                    role: "storage".to_string(),
                    ..applied.clone()
                },
            ),
        ] {
            assert_eq!(
                Impl::l2_identity_change(&applied, &changed),
                Some(field),
                "changing {field} must be refused"
            );
        }

        // A legacy row (NULL uplink/segment) may gain metadata once; clearing
        // a previously stored value is a change, not a fill.
        let legacy = TopologyL2::default();
        let filled = TopologyL2 {
            uplink_iface: Some("eno1".to_string()),
            l2_segment_id: Some("seg".to_string()),
            ..legacy.clone()
        };
        assert_eq!(Impl::l2_identity_change(&legacy, &filled), None);
        let cleared = TopologyL2 {
            uplink_iface: None,
            ..applied.clone()
        };
        assert_eq!(
            Impl::l2_identity_change(&applied, &cleared),
            Some("uplink_iface")
        );
    }
}

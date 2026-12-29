#![allow(dead_code)]
//! P7-6 strict, read-only re-home preflight.
//!
//! This module is the control-plane preflight gate used before a core-managed
//! node re-home plan journals a migration for a VM. It intentionally layers
//! the P7-6 destination/CPU/capacity/conflict gates on top of the existing
//! shared-storage migration preflight ([`crate::migration_shared::shared_preflight_for`])
//! rather than reimplementing or weakening any shared/NFS/network/VM check.
//!
//! # Contract
//!
//! * [`evaluate_rehome_preflight`] is **strictly read-only**: every operation
//!   is a `SELECT`/repository read and no VM, node, lease, placement, migration,
//!   or operation row is mutated.
//! * An explicit [`RehomePreflightInput::explicit_target_node_id`] is evaluated
//!   exactly; a refusal never falls back to another node. An automatic request
//!   evaluates every non-removed node other than the source using the existing
//!   [`PlacementRepository`] predicate and selects deterministically by
//!   `(cpu_ratio, memory_ratio, node_id)`, matching `least-allocated`.
//! * Both source and destination must be live, active members (`membership_state
//!   == "active"`, not removed), derive `healthy`, report a heartbeat no older
//!   than 15 s and inventory no older than 45 s **against
//!   [`RehomePreflightInput::now_ms`]**, and report explicit `core-managed`
//!   authority mode. Unknown, missing, legacy, or mixed authority modes refuse
//!   with `MIGRATION_AUTHORITY_MODE_MISMATCH`; there is no silent legacy
//!   fallback.
//! * A **destination** must be `TenantReady` in desired and observed state,
//!   scheduling-enabled, and schedulable under the canonical cluster helper.
//!   A **source** is expressly allowed to be `Draining` (or still
//!   `TenantReady`) in desired and observed state, because `DrainNode` writes
//!   the `Draining` intent before re-home preflight/admission runs; it must
//!   still be healthy, fresh, active, and not in `Maintenance`. Source
//!   scheduling-paused does not block evacuation, while destination
//!   scheduling-paused/cordoned/draining/maintenance always refuses.
//! * Re-home-specific freshness and timestamps use
//!   [`RehomePreflightInput::now_ms`]. The reused legacy shared preflight,
//!   its NFS resolution helpers, and the existing placement predicate still
//!   call wall-clock time internally, so the whole evaluator is deterministic
//!   for supplied input/time only to the extent those existing legacy checks
//!   are; callers/tests that need the shared/placement checks to pass must
//!   supply fresh real-time facts as well as an appropriate `now_ms`.
//! * Refusals are returned as `Ok(RehomePreflightDecision)` with
//!   `eligible = false`, `destination_node_id = None`, and a stable contract
//!   `refusal_code` / `refusal_message`. Infrastructure/store failures remain
//!   `Err(ChvError)` and fail closed.
//! * Per candidate the order is: destination reachability/health/freshness/
//!   authority gate, same-VM destination conflict, strict destination capacity,
//!   the reused shared preflight (preserving its internal check order and
//!   refusal codes), read-only volume-lease handoff preflight, strict CPU
//!   baseline, destination network bindings, anti-affinity, then the existing
//!   placement predicate. Capacity runs before the shared preflight so missing,
//!   stale, or ineligible destination inventory/NFS facts always fail closed as
//!   `MIGRATION_DEST_CAPACITY`.
//!
//! # CPU baseline convention
//!
//! No proto/schema change adds a CPU-baseline column. The durable node fact is
//! the existing JSON object in `node_inventory.labels`, using the key
//! [`REHOME_CPU_BASELINE_LABEL`] (`cpu_baseline`). Its value must be a JSON
//! string containing a non-empty canonical token of at most 128 ASCII
//! characters from `[A-Za-z0-9._:+-]` (no whitespace), for example
//! `"x86-64-v2"`. Both the fresh source and fresh destination inventory must
//! carry it and the exact token strings must match. Missing labels/key/value,
//! non-string values, empty/malformed tokens, stale inventory (refused earlier
//! by the freshness gate), or differing values refuse with
//! `MIGRATION_CPU_INCOMPATIBLE`. The baseline is never inferred from
//! architecture, CPU count, empty capability lists, or missing labels.
//!
//! # Destination capacity formula
//!
//! Capacity is checked fresh (using `input.now_ms` and live committed rows) and
//! fails closed with `MIGRATION_DEST_CAPACITY` when inventory, VM resources,
//! storage classes, or NFS facts are missing, stale, malformed, or
//! insufficient:
//!
//! * **vCPU:** `committed_cpu + vm_desired_state.cpu_count <=
//!   node_inventory.cpu_count`.
//! * **Memory:** `committed_memory + vm_desired_state.memory_bytes +
//!   REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES <= node_inventory.memory_bytes`,
//!   where the bounded migration overhead/headroom is
//!   [`REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES`] (64 MiB).
//! * **Committed:** sums of `cpu_count`/`memory_bytes` over `live_vms` joined to
//!   `vm_desired_state` where `COALESCE(target_node_id, node_id)` is the
//!   destination.
//! * **Storage class:** destination inventory `storage_classes` must parse as
//!   a JSON string array and include normalized `nfs`.
//! * **NFS free space:** the destination's `NfsMountRecord` must exist, be
//!   fresh at `input.now_ms` within [`NFS_MOUNT_STALE_AFTER_MS`] (45 s), be
//!   eligible (`status == ok`, `writable`, `sparse_capable`), and report
//!   `available_bytes >= sum(attached volume capacity_bytes) +
//!   NFS_MIGRATION_HEADROOM_BYTES`, where the headroom is the existing
//!   64 MiB [`crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES`].
//!
//! # Conflict checks and truthful limits
//!
//! * Any non-terminal `migrations` row for the VM on **any** lane refuses with
//!   `MIGRATION_IN_PROGRESS`.
//! * Any active attached-volume migration refuses with `MIGRATION_IN_PROGRESS`.
//! * Attached volumes must have live source-owned write claims that can
//!   produce one uniform positive `E+1` handoff epoch. A missing source
//!   claim, wrong owner, live destination ticket, fenced/suspect/active
//!   handoff, or mixed epoch refuses with `MIGRATION_LEASE_CONFLICT`; this
//!   reuses the repository's read-only preflight and mutates no lease.
//! * Destination conflict evidence available to this control plane (the target
//!   equals the source, or the VM is already observed/desired on the
//!   destination) refuses with `MIGRATION_DEST_CONFLICT`. The control plane has
//!   no destination-agent tap/VM-definition inventory, so this evaluator makes
//!   no claim that the destination agent's tap check (cluster spec check 15)
//!   was performed; destination staging/pre-create remains authoritative and
//!   must still fail closed.
//! * A host-pair concurrent-migration limit is not modeled by the current
//!   schema/control plane; it is documented here as not enforced rather than
//!   claimed.
//!
//! # Dispatch-time revalidation
//!
//! [`revalidate_rehome_preflight`] pins the previously chosen destination by
//! cloning the input with `explicit_target_node_id = Some(expected_destination_node_id)`
//! and re-running [`evaluate_rehome_preflight`]. It is read-only and never
//! falls back: if the destination, source, VM, capacity, baseline, lease, or
//! shared state changed, it returns the ineligible decision for that exact
//! destination (or an `Err` for infrastructure failure).

use crate::migration_boot_identity::{
    load_required_boot_architecture, BootArchitectureRequirement,
};
use chv_controlplane_store::{
    MigrationRepository, NfsMountRepository, PlacementError, PlacementPolicy, PlacementRefusal,
    PlacementRepository, PlacementRequest, StorePool, VolumeLeaseError, VolumeLeaseRepository,
    AUTHORITY_MODE_CORE_MANAGED, NFS_MOUNT_STALE_AFTER_MS,
};
use chv_controlplane_types::cluster::{
    derive_node_health, node_is_schedulable, HEALTH_HEALTHY, HEARTBEAT_SUSPECT_AFTER_SECONDS,
    INVENTORY_STALE_AFTER_SECONDS,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};
use chv_errors::ChvError;
use chv_hypervisor_api::resources::node_offers_storage_class;

/// Durable `node_inventory.labels` JSON object key carrying the CPU baseline
/// token. See the module documentation for the exact canonical token rules.
pub(crate) const REHOME_CPU_BASELINE_LABEL: &str = "cpu_baseline";

/// Fixed, bounded migration memory overhead/headroom required at the
/// destination in addition to the VM's configured memory. 64 MiB matches the
/// existing NFS migration headroom discipline and is deliberately conservative
/// rather than a percentage watermark.
pub(crate) const REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES: i64 = 64 * 1024 * 1024;

const FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;
const MAX_CPU_BASELINE_TOKEN_LEN: usize = 128;

/// Inputs to one strict re-home preflight evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RehomePreflightInput {
    pub vm_id: String,
    pub source_node_id: String,
    pub explicit_target_node_id: Option<String>,
    pub now_ms: i64,
}

/// Result of a strict re-home preflight evaluation.
///
/// An eligible decision has `eligible = true`, `destination_node_id = Some(id)`,
/// and no refusal fields. A refusal has `eligible = false`,
/// `destination_node_id = None`, and `refusal_code`/`refusal_message` set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RehomePreflightDecision {
    pub eligible: bool,
    pub destination_node_id: Option<String>,
    pub refusal_code: Option<String>,
    pub refusal_message: Option<String>,
    pub evaluated_at_ms: i64,
}

#[derive(Debug, Clone)]
struct PreflightRefusal {
    code: String,
    message: String,
    /// The shared preflight already recorded `chv_migration_preflight_refusal_total`
    /// when it produced its structured refusal. Projecting that refusal into a
    /// decision must not count it a second time.
    metric_recorded: bool,
}

impl PreflightRefusal {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            metric_recorded: false,
        }
    }

    fn from_shared(code: String, message: String) -> Self {
        Self {
            code,
            message,
            metric_recorded: true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum NodeRole {
    Source,
    Destination,
}

impl NodeRole {
    fn label(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Destination => "destination",
        }
    }

    fn unreachable_code(self) -> &'static str {
        match self {
            Self::Source => "MIGRATION_SOURCE_UNREACHABLE",
            Self::Destination => "MIGRATION_DEST_UNREACHABLE",
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct NodeGateFacts {
    node_id: String,
    removed_at: Option<String>,
    membership_state: String,
    desired_state: String,
    observed_state: String,
    health_status: Option<String>,
    last_seen_at: Option<String>,
    scheduling_paused: i64,
    has_inventory: i64,
    inventory_last_reported_at: Option<String>,
    authority_mode: Option<String>,
    labels: Option<String>,
    storage_classes: Option<String>,
    network_capabilities: Option<String>,
    cpu_count: Option<i64>,
    memory_bytes: Option<i64>,
}

#[derive(Debug, sqlx::FromRow)]
struct VmRehomeFacts {
    node_id: Option<String>,
    target_node_id: Option<String>,
    cpu_count: Option<i64>,
    memory_bytes: Option<i64>,
    desired_power_state: Option<String>,
    observed_node_id: Option<String>,
}

#[derive(Debug, Clone)]
struct AttachedVolumeFact {
    volume_id: String,
    capacity_bytes: i64,
    storage_class: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct NetworkBindingFact {
    network_id: String,
    network_class: Option<String>,
    uplink_iface: Option<String>,
    dhcp_mode: Option<String>,
    mtu: Option<i64>,
    role: Option<String>,
    migratable: Option<i64>,
    l2_segment_id: Option<String>,
    vlan_id: Option<i64>,
}

impl NetworkBindingFact {
    fn class(&self) -> Option<&str> {
        self.network_class
            .as_deref()
            .map(str::trim)
            .filter(|class| !class.is_empty())
    }

    fn uplink(&self) -> Option<&str> {
        self.uplink_iface
            .as_deref()
            .map(str::trim)
            .filter(|uplink| !uplink.is_empty())
    }

    /// Mirrors the BFF placement request's pre-E03 compatibility predicate so
    /// the shared placement predicate applies the same binding here.
    fn legacy_compatible(&self) -> bool {
        let class_ok = self.network_class.as_deref().is_none_or(|class| {
            class.trim().is_empty() || class.trim().eq_ignore_ascii_case("bridge")
        });
        let dhcp_ok = self.dhcp_mode.as_deref().is_none_or(|mode| {
            let mode = mode.trim();
            mode.is_empty() || mode.eq_ignore_ascii_case("chv")
        });
        let mtu_ok = self.mtu.is_none_or(|mtu| mtu == 1500);
        let role_ok = self.role.as_deref().is_none_or(|role| {
            let role = role.trim();
            role.is_empty() || role.eq_ignore_ascii_case("tenant")
        });
        let migratable_ok = self.migratable.unwrap_or(0) == 0;
        let segment_ok = self
            .l2_segment_id
            .as_deref()
            .is_none_or(|segment| segment.trim().is_empty());
        let untagged = self.vlan_id.is_none();
        let no_uplink = self.uplink().is_none();

        class_ok
            && dhcp_ok
            && mtu_ok
            && role_ok
            && migratable_ok
            && segment_ok
            && untagged
            && no_uplink
    }
}

#[derive(Debug, Clone)]
struct DestinationCandidateEval {
    node_id: String,
    refusal: Option<PreflightRefusal>,
    ratios: Option<(f64, f64)>,
}

impl DestinationCandidateEval {
    fn refused(node_id: &str, refusal: PreflightRefusal) -> Self {
        Self {
            node_id: node_id.to_string(),
            refusal: Some(refusal),
            ratios: None,
        }
    }
}

/// Evaluate strict re-home preflight for one VM/source request.
///
/// See the module documentation for the complete read-only, refusal,
/// capacity, CPU-baseline, and truthful-conflict contract.
pub(crate) async fn evaluate_rehome_preflight(
    pool: &StorePool,
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    migration_tls_policy: &crate::migration_tls::MigrationTlsPolicy,
    input: &RehomePreflightInput,
) -> Result<RehomePreflightDecision, ChvError> {
    evaluate_rehome_preflight_excluding_migration(
        pool,
        migration_network_cidr,
        migration_tls_policy,
        input,
        None,
        None,
    )
    .await
}

/// Dispatch-time evaluation variant that ignores the already-admitted migration
/// row bound to this exact re-home attempt. Every other non-terminal migration
/// for the VM still refuses `MIGRATION_IN_PROGRESS`.
async fn evaluate_rehome_preflight_excluding_migration(
    pool: &StorePool,
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    migration_tls_policy: &crate::migration_tls::MigrationTlsPolicy,
    input: &RehomePreflightInput,
    excluded_migration_id: Option<&str>,
    handoff_operation_id: Option<&str>,
) -> Result<RehomePreflightDecision, ChvError> {
    let source_node = parse_node_id("source_node_id", &input.source_node_id)?;

    let Some(source_facts) = load_node_gate_facts(pool, &input.source_node_id).await? else {
        return Ok(decision_refused(
            input,
            PreflightRefusal::new(
                NodeRole::Source.unreachable_code(),
                format!("source node {} does not exist", input.source_node_id),
            ),
        ));
    };
    if let Err(refusal) = evaluate_node_gate(NodeRole::Source, &source_facts, input.now_ms) {
        return Ok(decision_refused(input, refusal));
    }

    let vm_facts = load_vm_facts(pool, &input.vm_id).await?;
    if let Some(placed_node) = vm_facts.node_id.as_deref() {
        if placed_node != input.source_node_id {
            return Ok(decision_refused(
                input,
                PreflightRefusal::new(
                    "MIGRATION_PRECONDITION_FAILED",
                    format!(
                        "vm {} is placed on node {placed_node}, not the requested source {}",
                        input.vm_id, input.source_node_id
                    ),
                ),
            ));
        }
    } else {
        return Ok(decision_refused(
            input,
            PreflightRefusal::new(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "vm {} has no durable node placement for source {}",
                    input.vm_id, input.source_node_id
                ),
            ),
        ));
    }

    let (vm_cpu, vm_memory) = match (vm_facts.cpu_count, vm_facts.memory_bytes) {
        (Some(cpu), Some(memory)) if cpu > 0 && memory > 0 => (cpu, memory),
        _ => {
            return Ok(decision_refused(
            input,
            PreflightRefusal::new(
                "MIGRATION_DEST_CAPACITY",
                format!(
                    "vm {} has missing or non-positive capacity resources (cpu_count={:?}, memory_bytes={:?})",
                    input.vm_id, vm_facts.cpu_count, vm_facts.memory_bytes
                ),
            ),
        ));
        }
    };
    let required_architecture = match load_required_boot_architecture(pool, &input.vm_id).await? {
        BootArchitectureRequirement::NotRequired => None,
        BootArchitectureRequirement::Required(architecture) => Some(architecture),
        BootArchitectureRequirement::Refused { code, message } => {
            return Ok(decision_refused(
                input,
                PreflightRefusal::new(code, message),
            ));
        }
    };

    if let Some(refusal) = check_active_migration(pool, &input.vm_id, excluded_migration_id).await?
    {
        return Ok(decision_refused(input, refusal));
    }
    if let Some(refusal) = check_volume_migrations(pool, &input.vm_id).await? {
        return Ok(decision_refused(input, refusal));
    }

    let volumes = load_attached_volumes(pool, &input.vm_id).await?;
    let network_bindings = load_network_bindings(pool, &input.vm_id).await?;
    let anti_affinity_group = load_anti_affinity_group(pool, &input.vm_id).await?;

    let chosen_destination = if let Some(explicit) = input.explicit_target_node_id.as_deref() {
        if explicit == input.source_node_id {
            return Ok(decision_refused(
                input,
                PreflightRefusal::new(
                    "MIGRATION_DEST_CONFLICT",
                    format!(
                        "explicit destination {explicit} is the migration source for vm {}",
                        input.vm_id
                    ),
                ),
            ));
        }
        let evaluated = evaluate_destination_candidate(
            pool,
            migration_network_cidr,
            migration_tls_policy,
            input,
            &source_node,
            &source_facts,
            &vm_facts,
            vm_cpu,
            vm_memory,
            &volumes,
            &network_bindings,
            anti_affinity_group.as_deref(),
            required_architecture.as_deref(),
            explicit,
            handoff_operation_id,
        )
        .await?;
        if let Some(refusal) = evaluated.refusal {
            return Ok(decision_refused(input, refusal));
        }
        explicit.to_string()
    } else {
        let candidate_ids = load_destination_node_ids(pool, &input.source_node_id).await?;
        if candidate_ids.is_empty() {
            return Ok(decision_refused(
                input,
                PreflightRefusal::new(
                    "MIGRATION_DEST_UNREACHABLE",
                    format!(
                        "no non-removed destination node candidates exist for source {}",
                        input.source_node_id
                    ),
                ),
            ));
        }
        let mut evaluations = Vec::with_capacity(candidate_ids.len());
        for candidate_id in candidate_ids {
            evaluations.push(
                evaluate_destination_candidate(
                    pool,
                    migration_network_cidr,
                    migration_tls_policy,
                    input,
                    &source_node,
                    &source_facts,
                    &vm_facts,
                    vm_cpu,
                    vm_memory,
                    &volumes,
                    &network_bindings,
                    anti_affinity_group.as_deref(),
                    required_architecture.as_deref(),
                    &candidate_id,
                    handoff_operation_id,
                )
                .await?,
            );
        }
        let mut eligible: Vec<DestinationCandidateEval> = evaluations
            .iter()
            .filter(|evaluation| evaluation.refusal.is_none() && evaluation.ratios.is_some())
            .cloned()
            .collect();
        if eligible.is_empty() {
            // Candidate ids are loaded in deterministic ascending order; use
            // that first candidate's refusal without inventing a fallback.
            let refusal = evaluations
                .into_iter()
                .find_map(|evaluation| evaluation.refusal)
                .unwrap_or_else(|| {
                    PreflightRefusal::new(
                        "PLACEMENT_UNSATISFIABLE",
                        "no destination candidate satisfied re-home placement constraints",
                    )
                });
            return Ok(decision_refused(input, refusal));
        }
        eligible.sort_by(|left, right| {
            let (left_cpu, left_mem) = left.ratios.unwrap_or((f64::INFINITY, f64::INFINITY));
            let (right_cpu, right_mem) = right.ratios.unwrap_or((f64::INFINITY, f64::INFINITY));
            left_cpu
                .total_cmp(&right_cpu)
                .then_with(|| left_mem.total_cmp(&right_mem))
                .then_with(|| left.node_id.cmp(&right.node_id))
        });
        eligible[0].node_id.clone()
    };

    Ok(RehomePreflightDecision {
        eligible: true,
        destination_node_id: Some(chosen_destination),
        refusal_code: None,
        refusal_message: None,
        evaluated_at_ms: input.now_ms,
    })
}

/// Revalidate a previously selected destination at dispatch time.
///
/// This is a thin, strictly read-only wrapper around
/// [`evaluate_rehome_preflight`]: it clones `input` with
/// `explicit_target_node_id = Some(expected_destination_node_id)` and
/// re-evaluates that exact destination. A changed destination state refuses
/// with an ineligible decision and never falls back to another node; an
/// infrastructure failure is returned as `Err(ChvError)`.
pub(crate) async fn revalidate_rehome_preflight(
    pool: &StorePool,
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    migration_tls_policy: &crate::migration_tls::MigrationTlsPolicy,
    input: &RehomePreflightInput,
    expected_destination_node_id: &str,
) -> Result<RehomePreflightDecision, ChvError> {
    revalidate_rehome_preflight_excluding_migration(
        pool,
        migration_network_cidr,
        migration_tls_policy,
        input,
        expected_destination_node_id,
        None,
        None,
    )
    .await
}

/// Dispatch-time revalidation for a bound re-home migration. The bound
/// migration row itself is excluded from the active-migration conflict check;
/// any other non-terminal migration for the VM and every other strict
/// preflight gate still refuse.
pub(crate) async fn revalidate_rehome_preflight_excluding_migration(
    pool: &StorePool,
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    migration_tls_policy: &crate::migration_tls::MigrationTlsPolicy,
    input: &RehomePreflightInput,
    expected_destination_node_id: &str,
    excluded_migration_id: Option<&str>,
    handoff_operation_id: Option<&str>,
) -> Result<RehomePreflightDecision, ChvError> {
    let pinned = RehomePreflightInput {
        vm_id: input.vm_id.clone(),
        source_node_id: input.source_node_id.clone(),
        explicit_target_node_id: Some(expected_destination_node_id.to_string()),
        now_ms: input.now_ms,
    };
    evaluate_rehome_preflight_excluding_migration(
        pool,
        migration_network_cidr,
        migration_tls_policy,
        &pinned,
        excluded_migration_id,
        handoff_operation_id,
    )
    .await
}

fn parse_node_id(field: &str, value: &str) -> Result<NodeId, ChvError> {
    NodeId::new(value.to_string()).map_err(|error| ChvError::InvalidArgument {
        field: field.to_string(),
        reason: error.to_string(),
    })
}

fn decision_refused(
    input: &RehomePreflightInput,
    refusal: PreflightRefusal,
) -> RehomePreflightDecision {
    // Reuse the shared migration refusal helper so the refusal counter and
    // contract code discipline stay identical; a refusal already produced by
    // the shared preflight is projected without counting its metric twice.
    let error = if refusal.metric_recorded {
        ChvError::Precondition {
            code: refusal.code.clone(),
            reason: refusal.message.clone(),
        }
    } else {
        crate::migration_shared::refusal(&refusal.code, &refusal.message)
    };
    match error {
        ChvError::Precondition { code, reason } => RehomePreflightDecision {
            eligible: false,
            destination_node_id: None,
            refusal_code: Some(code),
            refusal_message: Some(reason),
            evaluated_at_ms: input.now_ms,
        },
        other => RehomePreflightDecision {
            eligible: false,
            destination_node_id: None,
            refusal_code: Some(other.to_string()),
            refusal_message: Some(
                "failed to construct a structured preflight refusal; failing closed".to_string(),
            ),
            evaluated_at_ms: input.now_ms,
        },
    }
}

async fn load_node_gate_facts(
    pool: &StorePool,
    node_id: &str,
) -> Result<Option<NodeGateFacts>, ChvError> {
    sqlx::query_as::<_, NodeGateFacts>(
        r#"
    SELECT
        n.node_id,
        n.removed_at,
        n.membership_state,
        COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
        COALESCE(NULLIF(nos.observed_state, ''), 'Unknown') AS observed_state,
        nos.health_status,
        nos.last_seen_at,
        COALESCE(nds.scheduling_paused, 0) AS scheduling_paused,
        CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END AS has_inventory,
        ni.last_reported_at AS inventory_last_reported_at,
        ni.authority_mode,
        ni.labels,
        ni.storage_classes,
        ni.network_capabilities,
        ni.cpu_count,
        ni.memory_bytes
    FROM nodes n
    LEFT JOIN node_observed_state nos ON nos.node_id = n.node_id
    LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id
    LEFT JOIN node_inventory ni ON ni.node_id = n.node_id
    WHERE n.node_id = ?
    "#,
    )
    .bind(node_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read re-home node facts for {node_id}: {error}"),
    })
}

fn age_seconds_at(now_ms: i64, timestamp: &str) -> Option<i64> {
    let parsed = chv_common::datetime::parse_rfc3339(timestamp).ok()?;
    let timestamp_ms = chv_common::datetime::unix_timestamp_millis(parsed);
    if timestamp_ms > now_ms.saturating_add(FUTURE_SKEW_MS) {
        return None;
    }
    let age_ms = now_ms.saturating_sub(timestamp_ms).max(0);
    Some((age_ms + 999) / 1000)
}

fn evaluate_node_gate(
    role: NodeRole,
    facts: &NodeGateFacts,
    now_ms: i64,
) -> Result<(), PreflightRefusal> {
    let code = role.unreachable_code();
    let label = role.label();
    if facts.removed_at.is_some() || facts.membership_state != "active" {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} is not an active member (membership_state={:?}, removed={})",
                facts.node_id,
                facts.membership_state,
                facts.removed_at.is_some()
            ),
        ));
    }
    if facts.has_inventory == 0 {
        return Err(PreflightRefusal::new(
            code,
            format!("{label} node {} has no inventory report", facts.node_id),
        ));
    }
    let Some(last_seen_at) = facts.last_seen_at.as_deref() else {
        return Err(PreflightRefusal::new(
            code,
            format!("{label} node {} has no heartbeat timestamp", facts.node_id),
        ));
    };
    let Some(heartbeat_age_seconds) = age_seconds_at(now_ms, last_seen_at) else {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} has an unparseable or future heartbeat timestamp {last_seen_at:?}",
                facts.node_id
            ),
        ));
    };
    if heartbeat_age_seconds > HEARTBEAT_SUSPECT_AFTER_SECONDS {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} heartbeat is {heartbeat_age_seconds}s old (max {}s)",
                facts.node_id, HEARTBEAT_SUSPECT_AFTER_SECONDS
            ),
        ));
    }
    let Some(inventory_at) = facts.inventory_last_reported_at.as_deref() else {
        return Err(PreflightRefusal::new(
            code,
            format!("{label} node {} has no inventory timestamp", facts.node_id),
        ));
    };
    let Some(inventory_age_seconds) = age_seconds_at(now_ms, inventory_at) else {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} has an unparseable or future inventory timestamp {inventory_at:?}",
                facts.node_id
            ),
        ));
    };
    if inventory_age_seconds > INVENTORY_STALE_AFTER_SECONDS {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} inventory is {inventory_age_seconds}s old (max {}s)",
                facts.node_id, INVENTORY_STALE_AFTER_SECONDS
            ),
        ));
    }
    if facts.authority_mode.as_deref() != Some(AUTHORITY_MODE_CORE_MANAGED) {
        return Err(PreflightRefusal::new(
            "MIGRATION_AUTHORITY_MODE_MISMATCH",
            format!(
                "{label} node {} reported authority mode {:?}; re-home requires both source and \
             destination to report explicit {AUTHORITY_MODE_CORE_MANAGED} and never falls \
             back to the legacy lane",
                facts.node_id,
                facts.authority_mode.as_deref().unwrap_or("<missing>")
            ),
        ));
    }
    match role {
        NodeRole::Source => {
            // DrainNode writes `Draining` as desired state before preflight
            // and leaves the observed state at TenantReady until the agent
            // reports the transition (or Draining afterwards). Both are valid
            // source lifecycle states for a bounded re-home; Maintenance is
            // not, and health/freshness/membership are still mandatory.
            let source_state_allowed = |state: &str| matches!(state, "TenantReady" | "Draining");
            if !source_state_allowed(&facts.desired_state)
                || !source_state_allowed(&facts.observed_state)
            {
                return Err(PreflightRefusal::new(
                    code,
                    format!(
                        "{label} node {} is not a live evacuation source \
                         (desired={}, observed={}; only TenantReady or Draining are allowed)",
                        facts.node_id, facts.desired_state, facts.observed_state
                    ),
                ));
            }
        }
        NodeRole::Destination => {
            if facts.scheduling_paused != 0 {
                return Err(PreflightRefusal::new(
                    code,
                    format!("{label} node {} has scheduling paused", facts.node_id),
                ));
            }
            if facts.desired_state != "TenantReady" || facts.observed_state != "TenantReady" {
                return Err(PreflightRefusal::new(
                    code,
                    format!(
                        "{label} node {} is not TenantReady (desired={}, observed={})",
                        facts.node_id, facts.desired_state, facts.observed_state
                    ),
                ));
            }
        }
    }
    let health = derive_node_health(
        true,
        &facts.observed_state,
        facts.health_status.as_deref(),
        Some(heartbeat_age_seconds),
        Some(inventory_age_seconds),
    );
    if health != HEALTH_HEALTHY {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} is not healthy (derived health {health}, health_status={:?})",
                facts.node_id, facts.health_status
            ),
        ));
    }
    if matches!(role, NodeRole::Destination)
        && !node_is_schedulable(
            &facts.observed_state,
            Some(&facts.desired_state),
            health,
            Some(heartbeat_age_seconds),
            Some(inventory_age_seconds),
            facts.scheduling_paused != 0,
        )
    {
        return Err(PreflightRefusal::new(
            code,
            format!(
                "{label} node {} is not schedulable (derived health {health}, health_status={:?})",
                facts.node_id, facts.health_status
            ),
        ));
    }
    Ok(())
}

async fn load_vm_facts(pool: &StorePool, vm_id: &str) -> Result<VmRehomeFacts, ChvError> {
    let facts = sqlx::query_as::<_, VmRehomeFacts>(
        r#"
    SELECT
        v.node_id,
        vds.target_node_id,
        vds.cpu_count,
        vds.memory_bytes,
        vds.desired_power_state,
        (SELECT vos.node_id FROM vm_observed_state vos WHERE vos.vm_id = v.vm_id)
            AS observed_node_id
    FROM vms v
    JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
    WHERE v.vm_id = ?
    "#,
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read re-home VM facts for {vm_id}: {error}"),
    })?;
    facts.ok_or_else(|| ChvError::NotFound {
        resource: "vm".to_string(),
        id: vm_id.to_string(),
    })
}

async fn load_attached_volumes(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Vec<AttachedVolumeFact>, ChvError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        volume_id: String,
        capacity_bytes: i64,
        storage_class: Option<String>,
    }
    let rows = sqlx::query_as::<_, Row>(
        r#"
    SELECT v.volume_id, v.capacity_bytes, v.storage_class
    FROM volume_desired_state vds
    JOIN volumes v ON v.volume_id = vds.volume_id
    WHERE vds.attached_vm_id = ?
    ORDER BY v.volume_id
    "#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read attached volumes for {vm_id}: {error}"),
    })?;
    Ok(rows
        .into_iter()
        .map(|row| AttachedVolumeFact {
            volume_id: row.volume_id,
            capacity_bytes: row.capacity_bytes,
            storage_class: row.storage_class,
        })
        .collect())
}

async fn load_network_bindings(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Vec<NetworkBindingFact>, ChvError> {
    sqlx::query_as::<_, NetworkBindingFact>(
        r#"
    SELECT
        n.network_id,
        n.network_class,
        n.uplink_iface,
        n.dhcp_mode,
        n.mtu,
        n.role,
        n.migratable,
        n.l2_segment_id,
        n.vlan_id
    FROM vm_nic_desired_state vn
    JOIN networks n ON n.network_id = vn.network_id
    WHERE vn.vm_id = ?
    ORDER BY n.network_id
    "#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read network bindings for {vm_id}: {error}"),
    })
}

async fn load_anti_affinity_group(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Option<String>, ChvError> {
    sqlx::query_scalar::<_, String>(
        "SELECT group_id FROM anti_affinity_members WHERE vm_id = ? LIMIT 1",
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read anti-affinity group for {vm_id}: {error}"),
    })
}

async fn load_destination_node_ids(
    pool: &StorePool,
    source_node_id: &str,
) -> Result<Vec<String>, ChvError> {
    sqlx::query_scalar::<_, String>(
        "SELECT node_id FROM nodes WHERE removed_at IS NULL AND node_id != ? ORDER BY node_id",
    )
    .bind(source_node_id)
    .fetch_all(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to enumerate destination candidates: {error}"),
    })
}

async fn check_active_migration(
    pool: &StorePool,
    vm_id: &str,
    excluded_migration_id: Option<&str>,
) -> Result<Option<PreflightRefusal>, ChvError> {
    let migrations = MigrationRepository::new(pool.clone())
        .list_non_terminal()
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read non-terminal migrations for {vm_id}: {error}"),
        })?;
    if let Some(row) = migrations
        .into_iter()
        .find(|row| row.vm_id == vm_id && excluded_migration_id != Some(row.migration_id.as_str()))
    {
        return Ok(Some(PreflightRefusal::new(
            "MIGRATION_IN_PROGRESS",
            format!(
                "vm {vm_id} already has a non-terminal migration {} in phase {} (lane {})",
                row.migration_id, row.phase, row.migration_lane
            ),
        )));
    }
    Ok(None)
}

async fn check_volume_migrations(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Option<PreflightRefusal>, ChvError> {
    match crate::volume_migration::ensure_vm_volumes_not_migrating(pool, vm_id).await {
        Ok(()) => Ok(None),
        Err(ChvError::Precondition { code, reason }) => Ok(Some(PreflightRefusal::new(
            "MIGRATION_IN_PROGRESS",
            format!("vm {vm_id} has an active volume migration conflict ({code}): {reason}"),
        ))),
        Err(other) => Err(other),
    }
}

async fn check_destination_capacity(
    pool: &StorePool,
    destination_facts: &NodeGateFacts,
    destination_node: &NodeId,
    vm_cpu: i64,
    vm_memory: i64,
    volumes: &[AttachedVolumeFact],
    now_ms: i64,
) -> Result<Option<PreflightRefusal>, ChvError> {
    let capacity_refusal =
        |message: String| Some(PreflightRefusal::new("MIGRATION_DEST_CAPACITY", message));

    let classes: Vec<String> = destination_facts
        .storage_classes
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    if destination_facts.storage_classes.is_none()
        || node_offers_storage_class(&classes, Some("nfs")) != Some(true)
    {
        return Ok(capacity_refusal(format!(
            "destination node {} does not advertise storage class nfs in fresh inventory \
         (storage_classes={:?})",
            destination_facts.node_id, destination_facts.storage_classes
        )));
    }

    let Some(total_cpu) = destination_facts.cpu_count.filter(|cpu| *cpu > 0) else {
        return Ok(capacity_refusal(format!(
            "destination node {} has missing or invalid inventory cpu_count {:?}",
            destination_facts.node_id, destination_facts.cpu_count
        )));
    };
    let Some(total_memory) = destination_facts.memory_bytes.filter(|memory| *memory > 0) else {
        return Ok(capacity_refusal(format!(
            "destination node {} has missing or invalid inventory memory_bytes {:?}",
            destination_facts.node_id, destination_facts.memory_bytes
        )));
    };

    let (committed_cpu, committed_memory): (i64, i64) = sqlx::query_as(
        r#"
    SELECT
        COALESCE(SUM(COALESCE(vds.cpu_count, 0)), 0),
        COALESCE(SUM(COALESCE(vds.memory_bytes, 0)), 0)
    FROM live_vms v
    JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
    WHERE COALESCE(vds.target_node_id, v.node_id) = ?
    "#,
    )
    .bind(destination_facts.node_id.as_str())
    .fetch_one(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!(
            "failed to compute committed capacity for destination {}: {error}",
            destination_facts.node_id
        ),
    })?;
    if committed_cpu < 0 || committed_memory < 0 {
        return Ok(capacity_refusal(format!(
            "destination node {} has invalid negative committed capacity",
            destination_facts.node_id
        )));
    }
    let Some(required_cpu) = committed_cpu.checked_add(vm_cpu) else {
        return Ok(capacity_refusal(format!(
            "destination node {} vCPU capacity overflow",
            destination_facts.node_id
        )));
    };
    if required_cpu > total_cpu {
        return Ok(capacity_refusal(format!(
            "destination node {} lacks vCPU headroom: committed {committed_cpu} + requested \
         {vm_cpu} = {required_cpu} > inventory {total_cpu}",
            destination_facts.node_id
        )));
    }
    let Some(required_memory) = committed_memory
        .checked_add(vm_memory)
        .and_then(|value| value.checked_add(REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES))
    else {
        return Ok(capacity_refusal(format!(
            "destination node {} memory capacity overflow",
            destination_facts.node_id
        )));
    };
    if required_memory > total_memory {
        return Ok(capacity_refusal(format!(
            "destination node {} lacks memory headroom: committed {committed_memory} + vm \
         {vm_memory} + migration overhead {REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES} = \
         {required_memory} > inventory {total_memory}",
            destination_facts.node_id
        )));
    }

    let mut volumes_capacity = 0i64;
    for volume in volumes {
        if volume.capacity_bytes < 0 {
            return Ok(capacity_refusal(format!(
                "volume {} has invalid negative capacity_bytes {}",
                volume.volume_id, volume.capacity_bytes
            )));
        }
        let Some(next) = volumes_capacity.checked_add(volume.capacity_bytes) else {
            return Ok(capacity_refusal(format!(
                "attached volume capacity sum overflow at volume {}",
                volume.volume_id
            )));
        };
        volumes_capacity = next;
    }
    let Some(required_storage) =
        volumes_capacity.checked_add(crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES)
    else {
        return Ok(capacity_refusal(
            "required NFS storage capacity overflow".to_string(),
        ));
    };

    let mount = NfsMountRepository::new(pool.clone())
        .get(destination_node)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!(
                "failed to read destination NFS facts for {}: {error}",
                destination_facts.node_id
            ),
        })?;
    let Some(mount) = mount else {
        return Ok(capacity_refusal(format!(
            "destination node {} has no NFS mount facts",
            destination_facts.node_id
        )));
    };
    if !mount.is_fresh(now_ms, NFS_MOUNT_STALE_AFTER_MS) {
        return Ok(capacity_refusal(format!(
            "destination node {} NFS facts are stale or future-dated (validated_unix_ms={}, \
         now_ms={now_ms}, max age {NFS_MOUNT_STALE_AFTER_MS} ms)",
            destination_facts.node_id, mount.validated_unix_ms
        )));
    }
    if !mount.is_eligible() {
        return Ok(capacity_refusal(format!(
            "destination node {} NFS export is not eligible (status={}, writable={}, \
         sparse_capable={})",
            destination_facts.node_id,
            mount.status.as_str(),
            mount.writable,
            mount.sparse_capable
        )));
    }
    if mount.available_bytes < 0 || mount.available_bytes < required_storage {
        return Ok(capacity_refusal(format!(
            "destination node {} export has insufficient free space: available {} < required {} \
         (attached volumes {} + NFS headroom {})",
            destination_facts.node_id,
            mount.available_bytes,
            required_storage,
            volumes_capacity,
            crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES
        )));
    }
    Ok(None)
}

fn parse_cpu_baseline(labels: Option<&str>) -> Result<String, String> {
    let raw = labels.ok_or_else(|| "missing node_inventory.labels".to_string())?;
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|error| format!("malformed labels JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "node_inventory.labels is not a JSON object".to_string())?;
    let baseline = object
        .get(REHOME_CPU_BASELINE_LABEL)
        .ok_or_else(|| format!("missing labels key {REHOME_CPU_BASELINE_LABEL:?}"))?;
    let Some(token) = baseline.as_str() else {
        return Err(format!(
            "labels key {REHOME_CPU_BASELINE_LABEL:?} must be a JSON string"
        ));
    };
    if token.is_empty() {
        return Err(format!("labels key {REHOME_CPU_BASELINE_LABEL:?} is empty"));
    }
    if token.len() > MAX_CPU_BASELINE_TOKEN_LEN {
        return Err(format!(
        "labels key {REHOME_CPU_BASELINE_LABEL:?} exceeds {MAX_CPU_BASELINE_TOKEN_LEN} characters"
    ));
    }
    if !token.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-' | b'+')
    }) {
        return Err(format!(
            "labels key {REHOME_CPU_BASELINE_LABEL:?} is not a canonical token (got {token:?})"
        ));
    }
    Ok(token.to_string())
}

fn check_cpu_baseline(
    source_facts: &NodeGateFacts,
    destination_facts: &NodeGateFacts,
) -> Result<(), PreflightRefusal> {
    let source = parse_cpu_baseline(source_facts.labels.as_deref()).map_err(|reason| {
        PreflightRefusal::new(
            "MIGRATION_CPU_INCOMPATIBLE",
            format!(
                "source node {} CPU baseline is unusable: {reason}",
                source_facts.node_id
            ),
        )
    })?;
    let destination =
        parse_cpu_baseline(destination_facts.labels.as_deref()).map_err(|reason| {
            PreflightRefusal::new(
                "MIGRATION_CPU_INCOMPATIBLE",
                format!(
                    "destination node {} CPU baseline is unusable: {reason}",
                    destination_facts.node_id
                ),
            )
        })?;
    if source != destination {
        return Err(PreflightRefusal::new(
            "MIGRATION_CPU_INCOMPATIBLE",
            format!(
                "source node {} CPU baseline {source:?} differs from destination node {} CPU \
             baseline {destination:?}",
                source_facts.node_id, destination_facts.node_id
            ),
        ));
    }
    Ok(())
}

fn node_offers_network_class(
    advertised: &[String],
    requested: Option<&str>,
    legacy_compatible: bool,
) -> bool {
    let requested = requested.map(str::trim).filter(|class| !class.is_empty());
    if advertised.is_empty() {
        let is_bridge = requested.is_none_or(|class| class.eq_ignore_ascii_case("bridge"));
        return is_bridge && legacy_compatible;
    }
    let Some(requested) = requested else {
        return true;
    };
    advertised
        .iter()
        .any(|class| class.trim().eq_ignore_ascii_case(requested))
}

fn node_offers_network_uplink(advertised: &[String], requested: Option<&str>) -> bool {
    let Some(requested) = requested.map(str::trim).filter(|uplink| !uplink.is_empty()) else {
        return true;
    };
    let wanted = format!("vlan-uplink:{requested}");
    advertised
        .iter()
        .any(|cap| cap.trim().eq_ignore_ascii_case(&wanted))
}

fn check_network_bindings(
    destination_facts: &NodeGateFacts,
    bindings: &[NetworkBindingFact],
) -> Result<(), PreflightRefusal> {
    if bindings.is_empty() {
        return Ok(());
    }
    let advertised: Vec<String> = destination_facts
        .network_capabilities
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    for binding in bindings {
        if !node_offers_network_class(&advertised, binding.class(), binding.legacy_compatible()) {
            return Err(PreflightRefusal::new(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "destination node {} does not offer network class {:?} required by network \
                 {} (advertised: {})",
                    destination_facts.node_id,
                    binding.class(),
                    binding.network_id,
                    advertised.join(", ")
                ),
            ));
        }
        if !node_offers_network_uplink(&advertised, binding.uplink()) {
            return Err(PreflightRefusal::new(
                "MIGRATION_UNSUPPORTED_NETWORK",
                format!(
                    "destination node {} does not advertise uplink {:?} required by network {} \
                 (advertised: {})",
                    destination_facts.node_id,
                    binding.uplink(),
                    binding.network_id,
                    advertised.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_placement_request(
    input: &RehomePreflightInput,
    destination_node_id: &str,
    anti_affinity_group: Option<&str>,
    vm_cpu: i64,
    vm_memory: i64,
    volumes: &[AttachedVolumeFact],
    network_bindings: &[NetworkBindingFact],
    required_architecture: Option<&str>,
) -> PlacementRequest {
    let storage_class = volumes
        .first()
        .and_then(|volume| volume.storage_class.clone());
    let first_binding = network_bindings.first();
    // #1204 B4.1: charge the shared effective-demand projection. The CP
    // durable carrier has no reservation ceiling in B4.1 (reservation-bearing
    // specs are refused before migration), so the current durable values are
    // projected; any out-of-range fallback stays fail-closed in placement's
    // signed capacity validation below.
    let (cpu_count, memory_bytes) =
        cellhv_core_types::project_placement_compute_demand(vm_cpu, vm_memory, None, None)
            .unwrap_or((vm_cpu, vm_memory));
    PlacementRequest {
        vm_id: input.vm_id.clone(),
        policy: PlacementPolicy::Explicit,
        node_id: Some(destination_node_id.to_string()),
        anti_affinity_group: anti_affinity_group.map(str::to_string),
        cpu_count,
        memory_bytes,
        storage_class,
        required_architecture: required_architecture.map(str::to_string),
        network_class: first_binding
            .and_then(NetworkBindingFact::class)
            .map(str::to_string),
        network_uplink: first_binding
            .and_then(NetworkBindingFact::uplink)
            .map(str::to_string),
        network_legacy_compatible: first_binding
            .map(NetworkBindingFact::legacy_compatible)
            .unwrap_or(true),
    }
}

fn map_placement_error(
    error: PlacementError,
    destination_node_id: &str,
) -> Result<PreflightRefusal, ChvError> {
    match error {
        PlacementError::Store(error) => Err(ChvError::Internal {
            reason: format!(
                "destination placement evaluation failed for {destination_node_id}: {error}"
            ),
        }),
        PlacementError::Refused(refusal) => Ok(match refusal {
            PlacementRefusal::AntiAffinityViolation { group_id, node_id } => PreflightRefusal::new(
                "MIGRATION_ANTI_AFFINITY",
                format!(
                    "destination node {node_id} violates anti-affinity group {group_id:?} \
                 for the migrating VM"
                ),
            ),
            PlacementRefusal::NodeNotFound { node_id } => PreflightRefusal::new(
                "MIGRATION_DEST_UNREACHABLE",
                format!("destination node {node_id} was not found by placement"),
            ),
            PlacementRefusal::NodeNotSchedulable { node_id, reason } => PreflightRefusal::new(
                "MIGRATION_DEST_UNREACHABLE",
                format!("destination node {node_id} is not schedulable: {reason}"),
            ),
            PlacementRefusal::PlacementUnsatisfiable { reason } => {
                let code = if reason.contains("vCPU committed")
                    || reason.contains("bytes committed")
                    || reason.contains("does not offer storage class")
                {
                    "MIGRATION_DEST_CAPACITY"
                } else if reason.contains("network class") || reason.contains("uplink") {
                    "MIGRATION_UNSUPPORTED_NETWORK"
                } else if reason.contains("unaccounted live VM") {
                    "MIGRATION_DEST_CONFLICT"
                } else if reason.contains("architecture") {
                    "MIGRATION_ARCHITECTURE_MISMATCH"
                } else {
                    "PLACEMENT_UNSATISFIABLE"
                };
                PreflightRefusal::new(
                    code,
                    format!("destination node {destination_node_id}: {reason}"),
                )
            }
            PlacementRefusal::InvalidRequest { reason } => {
                let code = if reason.contains("anti_affinity_group") {
                    "MIGRATION_ANTI_AFFINITY"
                } else {
                    "MIGRATION_PRECONDITION_FAILED"
                };
                PreflightRefusal::new(
                    code,
                    format!("invalid placement request for node {destination_node_id}: {reason}"),
                )
            }
            PlacementRefusal::ExplicitNodeRequired { schedulable_nodes } => PreflightRefusal::new(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "explicit destination placement was ambiguous ({schedulable_nodes} \
                     schedulable nodes)"
                ),
            ),
            PlacementRefusal::StaleGeneration { expected, current } => PreflightRefusal::new(
                "MIGRATION_PRECONDITION_FAILED",
                format!(
                    "stale placement generation during preflight: expected {expected}, current \
                 {current}"
                ),
            ),
        }),
    }
}

async fn check_anti_affinity_conflict(
    pool: &StorePool,
    vm_id: &str,
    anti_affinity_group: Option<&str>,
    destination_node_id: &str,
) -> Result<Option<PreflightRefusal>, ChvError> {
    let Some(group_id) = anti_affinity_group else {
        return Ok(None);
    };
    let live_conflict: Option<String> = sqlx::query_scalar(
        r#"
    SELECT m.vm_id
    FROM anti_affinity_members m
    JOIN live_vms v ON v.vm_id = m.vm_id
    LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
    WHERE m.group_id = ?
      AND m.vm_id != ?
      AND COALESCE(vds.target_node_id, v.node_id) = ?
    LIMIT 1
    "#,
    )
    .bind(group_id)
    .bind(vm_id)
    .bind(destination_node_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read live anti-affinity members for {vm_id}: {error}"),
    })?;
    if let Some(other_vm_id) = live_conflict {
        return Ok(Some(PreflightRefusal::new(
            "MIGRATION_ANTI_AFFINITY",
            format!(
                "anti-affinity group {group_id:?} already has live member {other_vm_id} on \
             destination node {destination_node_id}"
            ),
        )));
    }
    let migration_conflict: Option<String> = sqlx::query_scalar(
        r#"
    SELECT m.vm_id
    FROM anti_affinity_members m
    JOIN migrations mg ON mg.vm_id = m.vm_id
    WHERE m.group_id = ?
      AND m.vm_id != ?
      AND mg.destination_node_id = ?
      AND mg.phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
    LIMIT 1
    "#,
    )
    .bind(group_id)
    .bind(vm_id)
    .bind(destination_node_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| ChvError::Internal {
        reason: format!("failed to read in-flight anti-affinity migrations for {vm_id}: {error}"),
    })?;
    if let Some(other_vm_id) = migration_conflict {
        return Ok(Some(PreflightRefusal::new(
            "MIGRATION_ANTI_AFFINITY",
            format!(
                "anti-affinity group {group_id:?} has member {other_vm_id} with a non-terminal \
             migration targeting destination node {destination_node_id}"
            ),
        )));
    }
    Ok(None)
}

fn check_destination_conflict(
    destination_node_id: &str,
    source_node_id: &str,
    vm_facts: &VmRehomeFacts,
) -> Option<PreflightRefusal> {
    if destination_node_id == source_node_id {
        return Some(PreflightRefusal::new(
            "MIGRATION_DEST_CONFLICT",
            format!("destination node {destination_node_id} is the migration source"),
        ));
    }
    if vm_facts.observed_node_id.as_deref() == Some(destination_node_id) {
        return Some(PreflightRefusal::new(
            "MIGRATION_DEST_CONFLICT",
            format!(
                "vm observed state names destination node {destination_node_id}; refusing a \
             destination that already has same-VM evidence"
            ),
        ));
    }
    if vm_facts.target_node_id.as_deref() == Some(destination_node_id) {
        return Some(PreflightRefusal::new(
            "MIGRATION_DEST_CONFLICT",
            format!(
                "vm desired placement already targets destination node {destination_node_id}; \
             refusing a same-VM destination conflict"
            ),
        ));
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_destination_candidate(
    pool: &StorePool,
    migration_network_cidr: Option<chv_config::Ipv4Cidr>,
    migration_tls_policy: &crate::migration_tls::MigrationTlsPolicy,
    input: &RehomePreflightInput,
    source_node: &NodeId,
    source_facts: &NodeGateFacts,
    vm_facts: &VmRehomeFacts,
    vm_cpu: i64,
    vm_memory: i64,
    volumes: &[AttachedVolumeFact],
    network_bindings: &[NetworkBindingFact],
    anti_affinity_group: Option<&str>,
    required_architecture: Option<&str>,
    destination_node_id: &str,
    handoff_operation_id: Option<&str>,
) -> Result<DestinationCandidateEval, ChvError> {
    let Some(destination_facts) = load_node_gate_facts(pool, destination_node_id).await? else {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            PreflightRefusal::new(
                "MIGRATION_DEST_UNREACHABLE",
                format!("destination node {destination_node_id} does not exist"),
            ),
        ));
    };
    if let Err(refusal) =
        evaluate_node_gate(NodeRole::Destination, &destination_facts, input.now_ms)
    {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }
    if let Some(refusal) =
        check_destination_conflict(destination_node_id, &input.source_node_id, vm_facts)
    {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }
    let destination_node = NodeId::new(destination_node_id.to_string()).map_err(|error| {
        ChvError::InvalidArgument {
            field: "destination_node_id".to_string(),
            reason: error.to_string(),
        }
    })?;
    // Strict re-home destination capacity runs before the shared preflight so
    // missing/stale/ineligible destination inventory or NFS facts always fail
    // closed as `MIGRATION_DEST_CAPACITY`; once capacity passes, the reused
    // shared preflight below preserves all of its own checks, codes, and order.
    if let Some(refusal) = check_destination_capacity(
        pool,
        &destination_facts,
        &destination_node,
        vm_cpu,
        vm_memory,
        volumes,
        input.now_ms,
    )
    .await?
    {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }

    let target = crate::migration_shared::PreflightTarget {
        vm_id: input.vm_id.clone(),
        source_node_id: input.source_node_id.clone(),
        dest_node_id: destination_node_id.to_string(),
    };
    let deadline_unix_ms = migration_tls_policy.transfer_deadline_unix_ms(input.now_ms, 0);
    match crate::migration_shared::shared_preflight_for(
        pool,
        migration_network_cidr,
        migration_tls_policy,
        &target,
        deadline_unix_ms,
    )
    .await
    {
        Ok(_) => {}
        Err(ChvError::Precondition { code, reason }) => {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                PreflightRefusal::from_shared(code, reason),
            ));
        }
        Err(other) => return Err(other),
    }

    if let Some(refusal) = check_volume_leases(
        pool,
        volumes,
        source_node,
        &destination_node,
        handoff_operation_id,
    )
    .await?
    {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }

    if let Err(refusal) = check_cpu_baseline(source_facts, &destination_facts) {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }
    if let Err(refusal) = check_network_bindings(&destination_facts, network_bindings) {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }
    if let Some(refusal) =
        check_anti_affinity_conflict(pool, &input.vm_id, anti_affinity_group, destination_node_id)
            .await?
    {
        return Ok(DestinationCandidateEval::refused(
            destination_node_id,
            refusal,
        ));
    }

    let placement_request = build_placement_request(
        input,
        destination_node_id,
        anti_affinity_group,
        vm_cpu,
        vm_memory,
        volumes,
        network_bindings,
        required_architecture,
    );
    let placement = match PlacementRepository::new(pool.clone())
        .decide(&placement_request)
        .await
    {
        Ok(decision) => decision,
        Err(error) => {
            let refusal = map_placement_error(error, destination_node_id)?;
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }
    };
    if placement.chosen_node_id != destination_node_id {
        return Err(ChvError::Internal {
            reason: format!(
                "explicit re-home placement selected {} instead of requested destination {}",
                placement.chosen_node_id, destination_node_id
            ),
        });
    }
    let Some(candidate) = placement
        .candidates
        .iter()
        .find(|candidate| candidate.node_id == destination_node_id)
    else {
        return Err(ChvError::Internal {
            reason: format!(
                "placement decision for {destination_node_id} omitted the chosen candidate"
            ),
        });
    };
    Ok(DestinationCandidateEval {
        node_id: destination_node_id.to_string(),
        refusal: None,
        ratios: Some((candidate.cpu_ratio, candidate.memory_ratio)),
    })
}

async fn check_volume_leases(
    pool: &StorePool,
    volumes: &[AttachedVolumeFact],
    source_node_id: &NodeId,
    destination_node_id: &NodeId,
    handoff_operation_id: Option<&str>,
) -> Result<Option<PreflightRefusal>, ChvError> {
    if volumes.is_empty() {
        return Ok(None);
    }
    let mut volume_ids = Vec::with_capacity(volumes.len());
    for volume in volumes {
        let volume_id =
            ResourceId::new(volume.volume_id.clone()).map_err(|error| ChvError::Internal {
                reason: format!("invalid attached volume id {:?}: {error}", volume.volume_id),
            })?;
        volume_ids.push(volume_id);
    }
    let repository = VolumeLeaseRepository::new(pool.clone());
    match repository
        .preflight_uniform_handoff(
            &volume_ids,
            source_node_id,
            destination_node_id,
            handoff_operation_id,
        )
        .await
    {
        Ok(_epoch) => Ok(None),
        Err(error @ (VolumeLeaseError::Database(_) | VolumeLeaseError::Audit(_))) => {
            Err(ChvError::Internal {
                reason: format!(
                    "failed to read uniform volume handoff lease evidence for destination \
                 {destination_node_id}: {error}"
                ),
            })
        }
        Err(error) => Ok(Some(PreflightRefusal::new(
            "MIGRATION_LEASE_CONFLICT",
            format!(
                "attached volumes cannot establish one uniform positive handoff epoch from \
             source {source_node_id} to destination {destination_node_id}: {error}"
            ),
        ))),
    }
}

#[cfg(test)]
mod boot_architecture_tests {
    use super::*;

    fn digest(byte: char) -> String {
        format!("sha256:{}", byte.to_string().repeat(64))
    }

    async fn set_boot_identity(
        pool: &StorePool,
        vm_id: &str,
        version: Option<i64>,
        mode: Option<&str>,
        architecture: Option<&str>,
        digest: Option<&str>,
    ) {
        sqlx::query(
            "UPDATE vm_desired_state \
             SET boot_contract_version = ?, \
                 boot_v1_mode = ?, \
                 boot_ref_architecture = ?, \
                 boot_ref_digest = ?, \
                 boot_cmdline = NULL, \
                 boot_kernel_release = NULL, \
                 boot_ref_size_bytes = NULL, \
                 boot_ref_media_type = NULL \
             WHERE vm_id = ?",
        )
        .bind(version)
        .bind(mode)
        .bind(architecture)
        .bind(digest)
        .bind(vm_id)
        .execute(pool)
        .await
        .expect("update boot identity");
        match mode {
            Some("firmware") => {
                sqlx::query(
                    "UPDATE vm_desired_state \
                     SET boot_ref_size_bytes = 4194304, \
                         boot_ref_media_type = 'application/vnd.chv.boot.firmware' \
                     WHERE vm_id = ?",
                )
                .bind(vm_id)
                .execute(pool)
                .await
                .expect("set firmware fields");
            }
            Some("direct_kernel") => {
                sqlx::query(
                    "UPDATE vm_desired_state \
                     SET boot_cmdline = 'console=hvc0 root=/dev/vda1 rw' \
                     WHERE vm_id = ?",
                )
                .bind(vm_id)
                .execute(pool)
                .await
                .expect("set direct-kernel cmdline");
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn boot_architecture_resolves_firmware_and_direct_kernel_boot_identities() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-boot', 'vm-boot')")
            .execute(&pool)
            .await
            .expect("seed vm");
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES ('vm-boot', 1)",
        )
        .execute(&pool)
        .await
        .expect("seed vm desired state");
        sqlx::query("INSERT INTO images (image_id, display_name) VALUES ('img-boot', 'img-boot')")
            .execute(&pool)
            .await
            .expect("seed image");
        let old_digest = digest('a');
        let new_digest = digest('b');
        let missing_digest = digest('c');
        sqlx::query(
            "INSERT INTO image_boot_sets \
             (image_id, boot_set_digest, architecture, kernel_release, source_image_digest, \
              kernel_digest, created_at) \
             VALUES ('img-boot', ?, 'aarch64', '6.1', 'src', 'kern', \
                     '2026-01-01T00:00:00Z'), \
                    ('img-boot', ?, 'x86_64', '6.1', 'src', 'kern', \
                     '2026-01-02T00:00:00Z')",
        )
        .bind(&old_digest)
        .bind(&new_digest)
        .execute(&pool)
        .await
        .expect("seed boot sets");

        // Legacy all-NULL rows impose no architecture.
        set_boot_identity(&pool, "vm-boot", None, None, None, None).await;
        assert_eq!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::NotRequired
        );
        // Partial/unknown/incomplete v1 rows fail closed instead of behaving
        // like legacy rows.
        for (mode, architecture, boot_digest) in [
            (None, Some("x86_64"), None),
            (Some("legacy_magic"), None, None),
            (Some("firmware"), Some("   "), Some(old_digest.as_str())),
            (Some("firmware"), Some("x86_64"), None),
            (Some("direct_kernel"), None, None),
        ] {
            set_boot_identity(&pool, "vm-boot", Some(1), mode, architecture, boot_digest).await;
            assert!(
                matches!(
                    load_required_boot_architecture(&pool, "vm-boot")
                        .await
                        .expect("read architecture"),
                    BootArchitectureRequirement::Refused {
                        code: "MIGRATION_BOOT_IDENTITY_INVALID",
                        ..
                    }
                ),
                "expected identity refusal for mode={mode:?} arch={architecture:?} digest={boot_digest:?}"
            );
        }
        sqlx::query(
            "UPDATE vm_desired_state SET boot_ref_architecture = 'x86_64' \
             WHERE vm_id = 'vm-boot'",
        )
        .execute(&pool)
        .await
        .expect("set partial version-null field");
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_IDENTITY_INVALID",
                ..
            }
        ));

        // Firmware uses the normalized durable boot_ref_architecture.
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("firmware"),
            Some(" X86_64 "),
            Some(&old_digest),
        )
        .await;
        assert_eq!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Required("x86_64".to_string())
        );
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("firmware"),
            Some("   "),
            Some(&old_digest),
        )
        .await;
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_IDENTITY_INVALID",
                ..
            }
        ));

        // Direct kernel resolves recorded image_boot_sets architecture.
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("direct_kernel"),
            None,
            Some(&new_digest),
        )
        .await;
        assert_eq!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Required("x86_64".to_string())
        );
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("direct_kernel"),
            None,
            Some(&old_digest),
        )
        .await;
        assert_eq!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Required("aarch64".to_string())
        );
        // Unknown digest fails closed as unresolved instead of waiving the
        // architecture gate.
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("direct_kernel"),
            None,
            Some(&missing_digest),
        )
        .await;
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
                ..
            }
        ));

        // The same digest recorded under two image ids with conflicting
        // architectures is ambiguous and fails closed; a blank architecture
        // also fails closed.
        sqlx::query(
            "INSERT INTO images (image_id, display_name) VALUES ('img-other', 'img-other')",
        )
        .execute(&pool)
        .await
        .expect("seed conflicting image");
        sqlx::query(
            "INSERT INTO image_boot_sets \
             (image_id, boot_set_digest, architecture, kernel_release, source_image_digest, \
              kernel_digest) \
             VALUES ('img-other', ?, 'arm64', '6.1', 'src', 'kern')",
        )
        .bind(&old_digest)
        .execute(&pool)
        .await
        .expect("seed conflicting architecture");
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("direct_kernel"),
            None,
            Some(&old_digest),
        )
        .await;
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
                ..
            }
        ));
        sqlx::query("DELETE FROM image_boot_sets WHERE image_id = 'img-other'")
            .execute(&pool)
            .await
            .expect("remove conflicting architecture");
        sqlx::query(
            "UPDATE image_boot_sets SET architecture = '   ' \
             WHERE boot_set_digest = ?",
        )
        .bind(&old_digest)
        .execute(&pool)
        .await
        .expect("blank recorded architecture");
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
                ..
            }
        ));

        // Image-scoped resolution uses image_ref (image id or local source
        // path) against image_boot_sets' composite (image_id, digest) key so
        // an unrelated image's conflicting row does not poison a VM that
        // explicitly references its own image.
        sqlx::query(
            "UPDATE image_boot_sets SET architecture = 'aarch64'              WHERE image_id = 'img-boot' AND boot_set_digest = ?",
        )
        .bind(&old_digest)
        .execute(&pool)
        .await
        .expect("restore img-boot architecture");
        sqlx::query(
            "UPDATE images SET source_url = '/images/ubuntu.raw' WHERE image_id = 'img-boot'",
        )
        .execute(&pool)
        .await
        .expect("set source_url");
        sqlx::query(
            "INSERT INTO images (image_id, display_name, source_url)              VALUES ('img-path', 'img-path', '/images/other.raw')",
        )
        .execute(&pool)
        .await
        .expect("seed second image");
        sqlx::query(
            "INSERT INTO image_boot_sets              (image_id, boot_set_digest, architecture, kernel_release, source_image_digest,               kernel_digest)              VALUES ('img-path', ?, 'riscv64', '6.1', 'src', 'kern')",
        )
        .bind(&old_digest)
        .execute(&pool)
        .await
        .expect("seed conflicting architecture for other image");
        sqlx::query("UPDATE vm_desired_state SET image_ref = 'img-boot' WHERE vm_id = 'vm-boot'")
            .execute(&pool)
            .await
            .expect("scope by image id");
        set_boot_identity(
            &pool,
            "vm-boot",
            Some(1),
            Some("direct_kernel"),
            None,
            Some(&old_digest),
        )
        .await;
        assert_eq!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Required("aarch64".to_string())
        );
        // A source-path image_ref resolves the same image row, including a
        // file:// URI form.
        for image_ref in ["/images/ubuntu.raw", "file:///images/ubuntu.raw"] {
            sqlx::query("UPDATE vm_desired_state SET image_ref = ? WHERE vm_id = 'vm-boot'")
                .bind(image_ref)
                .execute(&pool)
                .await
                .expect("scope by source path");
            assert_eq!(
                load_required_boot_architecture(&pool, "vm-boot")
                    .await
                    .expect("read architecture"),
                BootArchitectureRequirement::Required("aarch64".to_string()),
                "image_ref {image_ref}"
            );
        }
        // Scoped image with no row for that digest refuses instead of borrowing
        // another image's boot set.
        sqlx::query("UPDATE vm_desired_state SET image_ref = 'img-path' WHERE vm_id = 'vm-boot'")
            .execute(&pool)
            .await
            .expect("scope by unrelated image");
        sqlx::query("DELETE FROM image_boot_sets WHERE image_id = 'img-path'")
            .execute(&pool)
            .await
            .expect("remove unrelated boot set");
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
                ..
            }
        ));
        // Multiple source-path candidates with conflicting architectures still
        // fail closed without a deterministic image scope.
        sqlx::query(
            "INSERT INTO images (image_id, display_name, source_url)              VALUES ('img-dup', 'img-dup', '/images/ubuntu.raw')",
        )
        .execute(&pool)
        .await
        .expect("seed duplicate source image");
        sqlx::query(
            "INSERT INTO image_boot_sets              (image_id, boot_set_digest, architecture, kernel_release, source_image_digest,               kernel_digest)              VALUES ('img-dup', ?, 'x86_64', '6.1', 'src', 'kern')",
        )
        .bind(&old_digest)
        .execute(&pool)
        .await
        .expect("seed duplicate conflict");
        sqlx::query(
            "UPDATE vm_desired_state SET image_ref = '/images/ubuntu.raw' WHERE vm_id = 'vm-boot'",
        )
        .execute(&pool)
        .await
        .expect("scope by duplicated source path");
        assert!(matches!(
            load_required_boot_architecture(&pool, "vm-boot")
                .await
                .expect("read architecture"),
            BootArchitectureRequirement::Refused {
                code: "MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED",
                ..
            }
        ));
    }

    #[test]
    fn build_placement_request_carries_required_architecture() {
        let input = RehomePreflightInput {
            vm_id: "vm-boot".to_string(),
            source_node_id: "node-a".to_string(),
            explicit_target_node_id: Some("node-b".to_string()),
            now_ms: 1,
        };
        let volumes: Vec<AttachedVolumeFact> = Vec::new();
        let bindings: Vec<NetworkBindingFact> = Vec::new();
        let with_arch = build_placement_request(
            &input,
            "node-b",
            None,
            1,
            1024,
            &volumes,
            &bindings,
            Some("x86_64"),
        );
        assert_eq!(with_arch.required_architecture.as_deref(), Some("x86_64"));
        let without_arch =
            build_placement_request(&input, "node-b", None, 1, 1024, &volumes, &bindings, None);
        assert_eq!(without_arch.required_architecture, None);
    }
}

//! cluster-1.0 E05: durable placement decisions.
//!
//! The control plane records one placement per VM (`vms.node_id`) and one
//! `placement_decisions` row per decision. This module owns the predicate and
//! the deterministic tie-break so the BFF create path, the CLI, and later
//! migration/HA callers cannot drift.
//!
//! Rules (chv-cluster-api-v1 §3.6, cluster-control-plane-spec §8.4):
//! - `explicit` carries a node id; `least-allocated` derives one; a request
//!   with neither is implicit and is allowed only with exactly one eligible
//!   node.
//! - a target must be `TenantReady`, not scheduling-paused, have a heartbeat no
//!   older than 15 s and inventory no older than 45 s (D-CL3), and derive
//!   health `healthy`;
//! - advertised storage classes and a node-scoped network are binding;
//! - hard anti-affinity forbids two members of one group on one node;
//! - capacity is the committed vCPU/memory of live VMs on the node.

use std::collections::BTreeSet;
use std::fmt;

use chv_controlplane_types::cluster::{
    derive_node_health, node_is_schedulable, HEARTBEAT_SUSPECT_AFTER_SECONDS,
    INVENTORY_STALE_AFTER_SECONDS,
};
use chv_hypervisor_api::resources::node_offers_storage_class;
use serde::Serialize;
use sqlx::SqliteConnection;
use thiserror::Error;

use crate::{StoreError, StorePool};

pub const POLICY_EXPLICIT: &str = "explicit";
pub const POLICY_LEAST_ALLOCATED: &str = "least-allocated";
pub const POLICY_IMPLICIT: &str = "implicit";

/// How the caller asked for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacementPolicy {
    /// The caller named the node.
    Explicit,
    /// The control plane picks the least-allocated eligible node.
    LeastAllocated,
    /// No policy and no node id: allowed only with exactly one eligible node.
    Implicit,
}

impl PlacementPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => POLICY_EXPLICIT,
            Self::LeastAllocated => POLICY_LEAST_ALLOCATED,
            Self::Implicit => POLICY_IMPLICIT,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            POLICY_EXPLICIT => Some(Self::Explicit),
            POLICY_LEAST_ALLOCATED => Some(Self::LeastAllocated),
            _ => None,
        }
    }
}

/// A placement request. `vm_id` identifies the VM for anti-affinity exclusion
/// and the decision record; the row itself must exist before [`record_decision_on`]
/// when the request names a group.
#[derive(Debug, Clone)]
pub struct PlacementRequest {
    pub vm_id: String,
    pub policy: PlacementPolicy,
    pub node_id: Option<String>,
    pub anti_affinity_group: Option<String>,
    pub cpu_count: i64,
    pub memory_bytes: i64,
    pub storage_class: Option<String>,
    /// Required node architecture from the VM's durable boot identity. `None`
    /// preserves the legacy unconstrained behavior; a non-empty value binds
    /// placement to a node whose inventory advertises the same architecture
    /// (trimmed, ASCII-case-insensitive).
    pub required_architecture: Option<String>,
    /// The requested network's class (`networks.network_class`), when the
    /// reference resolves unambiguously. Binding: the node must advertise it
    /// (an empty capability list fails closed).
    pub network_class: Option<String>,
    /// The requested network's `uplink_iface`, when known. A node must
    /// advertise `vlan-uplink:<name>` so a VLAN network is never placed on a
    /// host that does not have that physical/bond uplink.
    pub network_uplink: Option<String>,
    /// True only when the network row is genuinely pre-E03-compatible:
    /// class `bridge` (or unclassed), `dhcp_mode` chv/NULL, MTU 1500/NULL,
    /// role tenant/NULL, not migratable, no `l2_segment_id`, no VLAN, and no
    /// uplink. A pre-E03 agent ignores every post-E03 field, so an empty
    /// capability list may only accept this shape; otherwise it could realize
    /// CHV DHCP (or the wrong MTU/role) after placement allowed it.
    pub network_legacy_compatible: bool,
}

/// One candidate as evaluated for the decision record.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PlacementCandidate {
    pub node_id: String,
    /// Passes the schedulability gate (lifecycle, pause, freshness, health,
    /// advertised capacity) before any request-specific constraint.
    pub schedulable: bool,
    pub eligible: bool,
    pub refusal_code: Option<&'static str>,
    pub refusal_message: Option<String>,
    pub cpu_count: i64,
    pub memory_bytes: i64,
    pub committed_cpu: i64,
    pub committed_memory: i64,
    pub cpu_ratio: f64,
    pub memory_ratio: f64,
    pub anti_affinity_conflict: bool,
}

/// The chosen node plus every candidate's evaluation.
#[derive(Debug, Clone)]
pub struct PlacementDecision {
    pub chosen_node_id: String,
    pub policy: &'static str,
    pub candidates: Vec<PlacementCandidate>,
}

/// A typed refusal from the placement predicate.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlacementRefusal {
    #[error("{reason}")]
    InvalidRequest { reason: String },
    #[error("node {node_id} not found")]
    NodeNotFound { node_id: String },
    #[error("node {node_id} is not schedulable: {reason}")]
    NodeNotSchedulable { node_id: String, reason: String },
    #[error(
        "{schedulable_nodes} nodes are schedulable; name a node or set placement.policy=least-allocated"
    )]
    ExplicitNodeRequired { schedulable_nodes: usize },
    #[error("placement unsatisfiable: {reason}")]
    PlacementUnsatisfiable { reason: String },
    #[error("anti-affinity group {group_id} already has a member on node {node_id}")]
    AntiAffinityViolation { group_id: String, node_id: String },
    #[error("stale placement generation: expected {expected}, current {current}")]
    StaleGeneration { expected: u64, current: u64 },
}

impl PlacementRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest { .. } | Self::ExplicitNodeRequired { .. } => "INVALID_ARGUMENT",
            Self::NodeNotFound { .. } => "NODE_NOT_FOUND",
            Self::NodeNotSchedulable { .. } => "NODE_NOT_SCHEDULABLE",
            // The v1 cluster contract folds an unsatisfiable anti-affinity
            // group into `PLACEMENT_UNSATISFIABLE` (§3.6 rule 4). The
            // message still names the group and node.
            Self::PlacementUnsatisfiable { .. } | Self::AntiAffinityViolation { .. } => {
                "PLACEMENT_UNSATISFIABLE"
            }
            Self::StaleGeneration { .. } => "STALE_GENERATION",
        }
    }

    /// HTTP status for the BFF error envelope.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest { .. } | Self::ExplicitNodeRequired { .. } => 400,
            Self::NodeNotFound { .. } => 404,
            _ => 409,
        }
    }
}

#[derive(Debug, Error)]
pub enum PlacementError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Refused(#[from] PlacementRefusal),
}

impl From<sqlx::Error> for PlacementError {
    fn from(value: sqlx::Error) -> Self {
        Self::Store(StoreError::Database(value))
    }
}

#[derive(Debug, sqlx::FromRow)]
struct CandidateRow {
    node_id: String,
    state: String,
    desired_state: String,
    health_status: Option<String>,
    evidence_age_seconds: Option<i64>,
    has_observation: i64,
    scheduling_paused: i64,
    has_inventory: i64,
    inventory_age_seconds: Option<i64>,
    cpu_count: i64,
    memory_bytes: i64,
    storage_classes: Option<String>,
    network_capabilities: Option<String>,
    architecture: Option<String>,
    committed_cpu: i64,
    committed_memory: i64,
}

/// Read/write access to the placement decision tables.
#[derive(Clone)]
pub struct PlacementRepository {
    pool: StorePool,
}

impl PlacementRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    /// Evaluate against a pooled connection (read-only; no decision row).
    pub async fn decide(
        &self,
        request: &PlacementRequest,
    ) -> Result<PlacementDecision, PlacementError> {
        let mut conn = self.pool.acquire().await?;
        Self::decide_on(&mut conn, request).await
    }

    /// Evaluate inside the caller's transaction so the decision and the VM
    /// write commit atomically.
    pub async fn decide_on(
        conn: &mut SqliteConnection,
        request: &PlacementRequest,
    ) -> Result<PlacementDecision, PlacementError> {
        validate_request(request)?;
        // A live VM without its desired-state row has no recorded CPU/memory.
        // Treating it as zero would overcommit the node, so placement fails
        // closed until the invariant is repaired.
        let unaccounted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM live_vms v              LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id              WHERE vds.vm_id IS NULL",
        )
        .fetch_one(&mut *conn)
        .await?;
        if unaccounted > 0 {
            return Err(PlacementRefusal::PlacementUnsatisfiable {
                reason: format!(
                    "{unaccounted} live VM(s) have no desired-state row; committed capacity cannot be computed"
                ),
            }
            .into());
        }
        let rows = load_candidates(conn).await?;
        let group_nodes = load_group_nodes(conn, request).await?;

        let candidates: Vec<PlacementCandidate> = rows
            .into_iter()
            .map(|row| evaluate_candidate(row, request, &group_nodes))
            .collect();

        let chosen = match request.policy {
            PlacementPolicy::Explicit => {
                let node_id =
                    request
                        .node_id
                        .as_deref()
                        .ok_or_else(|| PlacementRefusal::InvalidRequest {
                            reason: "explicit placement requires node_id".to_string(),
                        })?;
                let candidate = candidates
                    .iter()
                    .find(|candidate| candidate.node_id == node_id)
                    .ok_or_else(|| PlacementRefusal::NodeNotFound {
                        node_id: node_id.to_string(),
                    })?;
                if let Some(code) = candidate.refusal_code {
                    return Err(refusal_from_candidate(node_id, code, candidate, request).into());
                }
                candidate.node_id.clone()
            }
            PlacementPolicy::LeastAllocated => choose_least_allocated(&candidates)?,
            PlacementPolicy::Implicit => {
                // Contract §3.6 rule 1 keys the explicit-node requirement on
                // the schedulable set, not on the request-specific eligible
                // set: two schedulable nodes require a choice even when only
                // one of them can serve this particular request.
                let schedulable: Vec<&PlacementCandidate> = candidates
                    .iter()
                    .filter(|candidate| candidate.schedulable)
                    .collect();
                match schedulable.as_slice() {
                    [] => {
                        return Err(PlacementRefusal::PlacementUnsatisfiable {
                            reason: summarize_refusals(&candidates),
                        }
                        .into())
                    }
                    [only] => {
                        if let Some(code) = only.refusal_code {
                            return Err(
                                refusal_from_candidate(&only.node_id, code, only, request).into()
                            );
                        }
                        only.node_id.clone()
                    }
                    many => {
                        return Err(PlacementRefusal::ExplicitNodeRequired {
                            schedulable_nodes: many.len(),
                        }
                        .into())
                    }
                }
            }
        };

        Ok(PlacementDecision {
            chosen_node_id: chosen,
            policy: request.policy.as_str(),
            candidates,
        })
    }

    /// Persist the decision row and, when requested, the anti-affinity
    /// membership. The VM row must already exist in this transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_decision_on(
        conn: &mut SqliteConnection,
        decision_id: &str,
        operation_id: &str,
        request: &PlacementRequest,
        decision: &PlacementDecision,
    ) -> Result<(), PlacementError> {
        let candidate_json = serde_json::to_string(&decision.candidates).map_err(|error| {
            PlacementRefusal::InvalidRequest {
                reason: format!("failed to serialize placement candidates: {error}"),
            }
        })?;
        let inputs_json = serde_json::to_string(&serde_json::json!({
            "policy": request.policy.as_str(),
            "requested_node_id": request.node_id,
            "anti_affinity_group": request.anti_affinity_group,
            "cpu_count": request.cpu_count,
            "memory_bytes": request.memory_bytes,
            "storage_class": request.storage_class,
            "required_architecture": request.required_architecture,
            "network_class": request.network_class,
        }))
        .map_err(|error| PlacementRefusal::InvalidRequest {
            reason: format!("failed to serialize placement inputs: {error}"),
        })?;

        sqlx::query(
            "INSERT INTO placement_decisions \
             (decision_id, vm_id, operation_id, candidate_nodes_json, chosen_node_id, policy, inputs_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(decision_id)
        .bind(&request.vm_id)
        .bind(operation_id)
        .bind(candidate_json)
        .bind(&decision.chosen_node_id)
        .bind(decision.policy)
        .bind(inputs_json)
        .execute(&mut *conn)
        .await?;

        if let Some(group_id) = request.anti_affinity_group.as_deref() {
            sqlx::query(
                "INSERT INTO anti_affinity_groups (group_id, name) VALUES (?, ?) \
                 ON CONFLICT (group_id) DO NOTHING",
            )
            .bind(group_id)
            .bind(group_id)
            .execute(&mut *conn)
            .await?;

            let existing: Option<String> =
                sqlx::query_scalar("SELECT group_id FROM anti_affinity_members WHERE vm_id = ?")
                    .bind(&request.vm_id)
                    .fetch_optional(&mut *conn)
                    .await?;
            match existing {
                Some(existing) if existing != group_id => {
                    return Err(PlacementRefusal::InvalidRequest {
                        reason: format!(
                            "vm {} already belongs to anti-affinity group {}; a VM may belong to at most one group",
                            request.vm_id, existing
                        ),
                    }
                    .into())
                }
                Some(_) => {}
                None => {
                    sqlx::query(
                        "INSERT INTO anti_affinity_members (vm_id, group_id) VALUES (?, ?)",
                    )
                    .bind(&request.vm_id)
                    .bind(group_id)
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }

        Ok(())
    }

    /// Compare-and-set a placement change. Returns the new generation.
    ///
    /// A caller that observed generation `expected` wins exactly once; every
    /// later writer (or a writer that started from a stale read) is refused
    /// with [`PlacementRefusal::StaleGeneration`].
    pub async fn commit_placement_on(
        conn: &mut SqliteConnection,
        vm_id: &str,
        node_id: &str,
        expected_generation: u64,
    ) -> Result<u64, PlacementError> {
        let updated = sqlx::query(
            "UPDATE vms \
             SET node_id = ?, placement_generation = placement_generation + 1, \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE vm_id = ? AND placement_generation = ?",
        )
        .bind(node_id)
        .bind(vm_id)
        .bind(expected_generation as i64)
        .execute(&mut *conn)
        .await?
        .rows_affected();

        if updated == 1 {
            return Ok(expected_generation + 1);
        }

        let current: Option<i64> =
            sqlx::query_scalar("SELECT placement_generation FROM vms WHERE vm_id = ?")
                .bind(vm_id)
                .fetch_optional(&mut *conn)
                .await?;
        match current {
            Some(current) => Err(PlacementRefusal::StaleGeneration {
                expected: expected_generation,
                current: current.max(0) as u64,
            }
            .into()),
            None => Err(StoreError::NotFound {
                entity: "vm",
                id: vm_id.to_string(),
            }
            .into()),
        }
    }
}

fn validate_request(request: &PlacementRequest) -> Result<(), PlacementError> {
    match request.policy {
        PlacementPolicy::Explicit if request.node_id.is_none() => {
            return Err(PlacementRefusal::InvalidRequest {
                reason: "placement.policy=explicit requires node_id".into(),
            }
            .into())
        }
        PlacementPolicy::LeastAllocated | PlacementPolicy::Implicit
            if request.node_id.is_some() =>
        {
            return Err(PlacementRefusal::InvalidRequest {
                reason: format!(
                    "placement.policy={} does not accept node_id; omit the node or use policy=explicit",
                    request.policy.as_str()
                ),
            }
            .into())
        }
        _ => {}
    }
    if request.cpu_count <= 0 || request.memory_bytes <= 0 {
        return Err(PlacementRefusal::InvalidRequest {
            reason: "cpu_count and memory_bytes must be positive".into(),
        }
        .into());
    }
    if let Some(group_id) = request.anti_affinity_group.as_deref() {
        if !is_valid_group_id(group_id) {
            return Err(PlacementRefusal::InvalidRequest {
                reason: format!(
                    "anti_affinity_group {group_id:?} must be 1-64 characters of [A-Za-z0-9._:-]"
                ),
            }
            .into());
        }
    }
    Ok(())
}

fn is_valid_group_id(group_id: &str) -> bool {
    !group_id.is_empty()
        && group_id.len() <= 64
        && group_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

/// The network-capability binding. No requested class is unconstrained
/// (`Some(true)`) on a post-E03 node. A pre-E03 agent persists an empty
/// capability list; it can realize only the historical bridge datapath, so an
/// empty list admits `bridge` **and** a genuinely legacy-compatible network
/// shape (see [`PlacementRequest::network_legacy_compatible`]). A bridge row
/// that carries post-E03 intent (`dhcp_mode=external`, MTU 9000, a non-tenant
/// role, a segment, migratable, a VLAN, or an uplink) is still refused: the old
/// agent ignores those fields and would run the wrong datapath/DHCP.
/// `vlan-access`/`vlan-uplink:*` stay fail-closed. A non-empty list is binding
/// for every class. Comparison is trim + ASCII-lowercase so a probe's casing
/// cannot create a spurious refusal.
fn node_offers_network_class(
    advertised: &[String],
    requested: Option<&str>,
    legacy_compatible: bool,
) -> Option<bool> {
    let requested = requested.map(str::trim).filter(|class| !class.is_empty());
    if advertised.is_empty() {
        // CP-first rolling upgrade, pre-E03 agent: NULL/empty capabilities
        // means the legacy bridge-only datapath. Refusing a default bridge
        // network here would break VM create until every agent upgrades.
        let is_bridge = requested.is_none_or(|class| class.eq_ignore_ascii_case("bridge"));
        return Some(is_bridge && legacy_compatible);
    }
    let Some(requested) = requested else {
        return Some(true);
    };
    Some(
        advertised
            .iter()
            .any(|class| class.trim().eq_ignore_ascii_case(requested)),
    )
}

/// The network names an uplink, so the node must affirmatively advertise that
/// exact uplink name (`vlan-uplink:<name>`). Without this, `vlan-access` on a
/// node with a different physical layout passes placement and fails in nwd.
fn node_offers_network_uplink(advertised: &[String], requested: Option<&str>) -> Option<bool> {
    let Some(requested) = requested.map(str::trim).filter(|uplink| !uplink.is_empty()) else {
        return Some(true);
    };
    let wanted = format!("vlan-uplink:{requested}");
    Some(
        advertised
            .iter()
            .any(|cap| cap.trim().eq_ignore_ascii_case(&wanted)),
    )
}

async fn load_candidates(conn: &mut SqliteConnection) -> Result<Vec<CandidateRow>, sqlx::Error> {
    sqlx::query_as::<_, CandidateRow>(
        r#"
        SELECT
            n.node_id,
            COALESCE(NULLIF(nos.observed_state, ''), 'Unknown') AS state,
            COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
            nos.health_status,
            CASE
                WHEN nos.last_seen_at IS NULL OR nos.last_seen_at = '' THEN NULL
                ELSE MAX(
                    0,
                    (CAST((julianday('now') - julianday(nos.last_seen_at)) * 86400000 AS INTEGER) + 999) / 1000
                )
            END AS evidence_age_seconds,
            CASE WHEN nos.node_id IS NULL THEN 0 ELSE 1 END AS has_observation,
            COALESCE(nds.scheduling_paused, 0) AS scheduling_paused,
            CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END AS has_inventory,
            CASE
                WHEN ni.last_reported_at IS NULL OR ni.last_reported_at = '' THEN NULL
                ELSE MAX(
                    0,
                    (CAST((julianday('now') - julianday(ni.last_reported_at)) * 86400000 AS INTEGER) + 999) / 1000
                )
            END AS inventory_age_seconds,
            COALESCE(ni.cpu_count, 0) AS cpu_count,
            COALESCE(ni.memory_bytes, 0) AS memory_bytes,
            ni.storage_classes,
            ni.network_capabilities,
            ni.architecture,
            COALESCE((
                SELECT SUM(COALESCE(vds.cpu_count, 0))
                FROM live_vms v
                JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                WHERE COALESCE(vds.target_node_id, v.node_id) = n.node_id
            ), 0) AS committed_cpu,
            COALESCE((
                SELECT SUM(COALESCE(vds.memory_bytes, 0))
                FROM live_vms v
                JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
                WHERE COALESCE(vds.target_node_id, v.node_id) = n.node_id
            ), 0) AS committed_memory
        FROM nodes n
        LEFT JOIN node_observed_state nos ON nos.node_id = n.node_id
        LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id
        LEFT JOIN node_inventory ni ON ni.node_id = n.node_id
        WHERE n.removed_at IS NULL
          -- A contained node whose current client or server identity is
          -- denylisted must never be a placement candidate (ADR-029 §3).
          AND NOT EXISTS (
              SELECT 1
              FROM node_certificate_revocations r
              WHERE r.certificate_serial = n.certificate_serial
                 OR r.certificate_serial = n.server_certificate_serial
          )
        ORDER BY n.node_id
        "#,
    )
    .fetch_all(&mut *conn)
    .await
}

async fn load_group_nodes(
    conn: &mut SqliteConnection,
    request: &PlacementRequest,
) -> Result<BTreeSet<String>, sqlx::Error> {
    let Some(group_id) = request.anti_affinity_group.as_deref() else {
        return Ok(BTreeSet::new());
    };
    let rows: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT COALESCE(vds.target_node_id, v.node_id)
        FROM anti_affinity_members m
        JOIN live_vms v ON v.vm_id = m.vm_id
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE m.group_id = ?
          AND v.vm_id != ?
          AND COALESCE(vds.target_node_id, v.node_id) IS NOT NULL
        "#,
    )
    .bind(group_id)
    .bind(&request.vm_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().collect())
}

fn evaluate_candidate(
    row: CandidateRow,
    request: &PlacementRequest,
    group_nodes: &BTreeSet<String>,
) -> PlacementCandidate {
    let health = derive_node_health(
        row.has_observation != 0,
        &row.state,
        row.health_status.as_deref(),
        row.evidence_age_seconds,
        row.inventory_age_seconds,
    );
    let anti_affinity_conflict = group_nodes.contains(&row.node_id);
    let advertised_network: Vec<String> = row
        .network_capabilities
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let network_class_missing = node_offers_network_class(
        &advertised_network,
        request.network_class.as_deref(),
        request.network_legacy_compatible,
    ) == Some(false);
    let network_uplink_missing =
        node_offers_network_uplink(&advertised_network, request.network_uplink.as_deref())
            == Some(false);
    let required_architecture = request
        .required_architecture
        .as_deref()
        .map(str::trim)
        .filter(|architecture| !architecture.is_empty());
    let node_architecture = row
        .architecture
        .as_deref()
        .map(str::trim)
        .filter(|architecture| !architecture.is_empty());
    let architecture_mismatch = required_architecture.is_some_and(|required| {
        node_architecture.is_none_or(|actual| !actual.eq_ignore_ascii_case(required))
    });
    let mut schedulable = true;
    let mut refusal: Option<PlacementRefusal> = None;

    if !node_is_schedulable(
        &row.state,
        Some(&row.desired_state),
        health,
        row.evidence_age_seconds,
        row.inventory_age_seconds,
        row.scheduling_paused != 0,
    ) {
        schedulable = false;
        refusal = Some(PlacementRefusal::NodeNotSchedulable {
            node_id: row.node_id.clone(),
            reason: if row.has_observation == 0 {
                "no observed state".into()
            } else if row.scheduling_paused != 0 {
                "scheduling is paused".into()
            } else if row.desired_state != "TenantReady" {
                format!("desired lifecycle state is {}", row.desired_state)
            } else if row.state != "TenantReady" {
                format!("lifecycle state is {}", row.state)
            } else if row
                .evidence_age_seconds
                .is_none_or(|age| age > HEARTBEAT_SUSPECT_AFTER_SECONDS)
            {
                "heartbeat evidence is stale".into()
            } else if row.has_inventory == 0 {
                "no inventory reported".into()
            } else if row
                .inventory_age_seconds
                .is_none_or(|age| age > INVENTORY_STALE_AFTER_SECONDS)
            {
                "inventory is stale".into()
            } else {
                format!("derived health is {health}")
            },
        });
    } else if row.cpu_count <= 0 || row.memory_bytes <= 0 {
        schedulable = false;
        refusal = Some(PlacementRefusal::NodeNotSchedulable {
            node_id: row.node_id.clone(),
            reason: "inventory advertises no capacity".into(),
        });
    } else {
        let advertised: Vec<String> = row
            .storage_classes
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if architecture_mismatch {
            refusal = Some(PlacementRefusal::PlacementUnsatisfiable {
                reason: format!(
                    "node {} architecture {} does not match required architecture {}",
                    row.node_id,
                    node_architecture.unwrap_or("<missing>"),
                    required_architecture.unwrap_or("<missing>")
                ),
            });
        } else if node_offers_storage_class(&advertised, request.storage_class.as_deref())
            == Some(false)
        {
            refusal = Some(PlacementRefusal::PlacementUnsatisfiable {
                reason: format!(
                    "node {} does not offer storage class {} (advertised: {})",
                    row.node_id,
                    request
                        .storage_class
                        .as_deref()
                        .unwrap_or(chv_hypervisor_api::resources::DEFAULT_BACKEND_CLASS),
                    advertised.join(", ")
                ),
            });
        } else if network_class_missing {
            let reason = if advertised_network.is_empty() {
                match request
                    .network_class
                    .as_deref()
                    .map(str::trim)
                    .filter(|class| !class.is_empty() && !class.eq_ignore_ascii_case("bridge"))
                {
                    Some(class) => format!(
                        "node {} is a legacy bridge-only agent and cannot offer network class \
                         {class}; upgrade the agent",
                        row.node_id
                    ),
                    None => format!(
                        "node {} is a legacy bridge-only agent and the network carries post-E03 \
                         intent (dhcp_mode, mtu, role, l2_segment_id, migratable, vlan, or an \
                         uplink); upgrade the agent",
                        row.node_id
                    ),
                }
            } else {
                format!(
                    "node {} does not offer network class {} (advertised: {})",
                    row.node_id,
                    request.network_class.as_deref().unwrap_or(""),
                    advertised_network.join(", ")
                )
            };
            refusal = Some(PlacementRefusal::PlacementUnsatisfiable { reason });
        } else if network_uplink_missing {
            refusal = Some(PlacementRefusal::PlacementUnsatisfiable {
                reason: format!(
                    "node {} does not advertise uplink {} required by the network \
                     (advertised: {})",
                    row.node_id,
                    request.network_uplink.as_deref().unwrap_or(""),
                    advertised_network.join(", ")
                ),
            });
        } else if anti_affinity_conflict {
            refusal = Some(PlacementRefusal::AntiAffinityViolation {
                group_id: request.anti_affinity_group.clone().unwrap_or_default(),
                node_id: row.node_id.clone(),
            });
        } else if row.committed_cpu + request.cpu_count > row.cpu_count {
            refusal = Some(PlacementRefusal::PlacementUnsatisfiable {
                reason: format!(
                    "node {} has {} vCPU committed of {}; {} requested",
                    row.node_id, row.committed_cpu, row.cpu_count, request.cpu_count
                ),
            });
        } else if row.committed_memory + request.memory_bytes > row.memory_bytes {
            refusal = Some(PlacementRefusal::PlacementUnsatisfiable {
                reason: format!(
                    "node {} has {} bytes committed of {}; {} requested",
                    row.node_id, row.committed_memory, row.memory_bytes, request.memory_bytes
                ),
            });
        }
    }

    let cpu_ratio = if row.cpu_count > 0 {
        row.committed_cpu as f64 / row.cpu_count as f64
    } else {
        f64::INFINITY
    };
    let memory_ratio = if row.memory_bytes > 0 {
        row.committed_memory as f64 / row.memory_bytes as f64
    } else {
        f64::INFINITY
    };

    PlacementCandidate {
        node_id: row.node_id,
        schedulable,
        eligible: refusal.is_none(),
        refusal_code: refusal.as_ref().map(PlacementRefusal::code),
        refusal_message: refusal.map(|refusal| refusal.to_string()),
        cpu_count: row.cpu_count,
        memory_bytes: row.memory_bytes,
        committed_cpu: row.committed_cpu,
        committed_memory: row.committed_memory,
        cpu_ratio,
        memory_ratio,
        anti_affinity_conflict,
    }
}

fn refusal_from_candidate(
    node_id: &str,
    code: &'static str,
    candidate: &PlacementCandidate,
    request: &PlacementRequest,
) -> PlacementRefusal {
    let reason = candidate
        .refusal_message
        .clone()
        .unwrap_or_else(|| "not eligible".into());
    if candidate.anti_affinity_conflict {
        return PlacementRefusal::AntiAffinityViolation {
            group_id: request.anti_affinity_group.clone().unwrap_or_default(),
            node_id: node_id.to_string(),
        };
    }
    match code {
        "NODE_NOT_SCHEDULABLE" => PlacementRefusal::NodeNotSchedulable {
            node_id: node_id.to_string(),
            reason,
        },
        _ => PlacementRefusal::PlacementUnsatisfiable { reason },
    }
}

fn choose_least_allocated(candidates: &[PlacementCandidate]) -> Result<String, PlacementError> {
    let mut eligible: Vec<&PlacementCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.eligible)
        .collect();
    if eligible.is_empty() {
        return Err(PlacementRefusal::PlacementUnsatisfiable {
            reason: summarize_refusals(candidates),
        }
        .into());
    }
    eligible.sort_by(|left, right| {
        left.cpu_ratio
            .total_cmp(&right.cpu_ratio)
            .then_with(|| left.memory_ratio.total_cmp(&right.memory_ratio))
            .then_with(|| left.node_id.cmp(&right.node_id))
    });
    Ok(eligible[0].node_id.clone())
}

fn summarize_refusals(candidates: &[PlacementCandidate]) -> String {
    if candidates.is_empty() {
        return "no nodes are enrolled".into();
    }
    candidates
        .iter()
        .map(|candidate| {
            format!(
                "{}: {}",
                candidate.node_id,
                candidate
                    .refusal_message
                    .as_deref()
                    .unwrap_or("not eligible")
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

impl fmt::Display for PlacementDecision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} via {}", self.chosen_node_id, self.policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_migrations;

    async fn test_pool() -> StorePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        run_migrations(&pool, None).await.expect("run migrations");
        pool
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_node(
        pool: &StorePool,
        node_id: &str,
        state: &str,
        health: &str,
        age_seconds: i64,
        cpu: i64,
        memory: i64,
        storage_classes: Option<&[&str]>,
    ) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(node_id)
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node");
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES (?, 1, ?, ?, 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now', ?))",
        )
        .bind(node_id)
        .bind(state)
        .bind(health)
        .bind(format!("-{age_seconds} seconds"))
        .execute(pool)
        .await
        .expect("seed observed state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes, last_reported_at) \
             VALUES (?, 'x86_64', ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now', ?))",
        )
        .bind(node_id)
        .bind(cpu)
        .bind(memory)
        .bind(storage_classes.map(|classes| serde_json::to_string(classes).expect("classes json")))
        .bind(format!("-{age_seconds} seconds"))
        .execute(pool)
        .await
        .expect("seed inventory");
    }

    async fn set_network_capabilities(pool: &StorePool, node_id: &str, classes: &[&str]) {
        sqlx::query("UPDATE node_inventory SET network_capabilities = ? WHERE node_id = ?")
            .bind(serde_json::to_string(classes).expect("network classes json"))
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed network capabilities");
    }

    async fn set_node_architecture(pool: &StorePool, node_id: &str, architecture: Option<&str>) {
        sqlx::query("UPDATE node_inventory SET architecture = ? WHERE node_id = ?")
            .bind(architecture.unwrap_or_default())
            .bind(node_id)
            .execute(pool)
            .await
            .expect("seed node architecture");
    }

    async fn seed_vm(pool: &StorePool, vm_id: &str, node_id: &str, cpu: i64, memory: i64) {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(node_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .expect("seed vm");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, cpu_count, memory_bytes, target_node_id) \
             VALUES (?, 1, ?, ?, ?)",
        )
        .bind(vm_id)
        .bind(cpu)
        .bind(memory)
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed desired state");
    }

    fn request(policy: PlacementPolicy) -> PlacementRequest {
        PlacementRequest {
            vm_id: "vm-new".into(),
            policy,
            node_id: None,
            anti_affinity_group: None,
            cpu_count: 2,
            memory_bytes: 1024,
            storage_class: None,
            required_architecture: None,
            network_class: None,
            network_uplink: None,
            network_legacy_compatible: true,
        }
    }

    #[tokio::test]
    async fn least_allocated_breaks_ties_by_node_id() {
        let pool = test_pool().await;
        seed_node(&pool, "n-b", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        let repo = PlacementRepository::new(pool);
        let decision = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap();
        assert_eq!(decision.chosen_node_id, "n-a");
    }

    #[tokio::test]
    async fn least_allocated_prefers_lower_committed_ratio() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(&pool, "n-b", "TenantReady", "healthy", 1, 16, 16384, None).await;
        seed_vm(&pool, "vm-1", "n-a", 6, 1024).await;
        let repo = PlacementRepository::new(pool);
        let decision = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap();
        assert_eq!(decision.chosen_node_id, "n-b");
    }

    #[tokio::test]
    async fn stale_inventory_is_not_a_placement_target() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 60, 8, 8192, None).await;
        let repo = PlacementRepository::new(pool);
        let error = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("stale"), "{error}");
    }

    #[tokio::test]
    async fn drain_intent_blocks_placement_before_the_agent_acks() {
        let pool = test_pool().await;
        // Observed state is still TenantReady: the drain intent has not been
        // acked yet. Desired state is what protects placement.
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        sqlx::query(
            "INSERT INTO node_desired_state \
             (node_id, desired_generation, desired_state, scheduling_paused) \
             VALUES ('n-a', 1, 'Draining', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let repo = PlacementRepository::new(pool);
        let error = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Draining"), "{error}");
    }

    #[tokio::test]
    async fn paused_node_is_not_a_placement_target() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        sqlx::query(
            "INSERT INTO node_desired_state \
             (node_id, desired_generation, desired_state, scheduling_paused) \
             VALUES ('n-a', 1, 'TenantReady', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let repo = PlacementRepository::new(pool);
        let error = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("paused"), "{error}");
    }

    #[tokio::test]
    async fn removed_node_is_not_a_placement_target() {
        let pool = test_pool().await;
        seed_node(
            &pool,
            "n-removed",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            None,
        )
        .await;
        seed_node(&pool, "n-live", "TenantReady", "healthy", 1, 8, 8192, None).await;
        sqlx::query(
            "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
             membership_state = 'removed' WHERE node_id = 'n-removed'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let repo = PlacementRepository::new(pool);
        let decision = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap();
        assert_eq!(decision.chosen_node_id, "n-live");
        assert!(
            decision
                .candidates
                .iter()
                .all(|candidate| candidate.node_id != "n-removed"),
            "a removed node must not even appear as a candidate"
        );
    }

    #[tokio::test]
    async fn revoked_identity_is_not_a_placement_target() {
        let pool = test_pool().await;
        seed_node(&pool, "n-live", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(
            &pool,
            "n-client-revoked",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            None,
        )
        .await;
        seed_node(
            &pool,
            "n-server-revoked",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            None,
        )
        .await;
        sqlx::query(
            "UPDATE nodes SET certificate_serial = '0a3f7b2c' \
             WHERE node_id = 'n-client-revoked'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE nodes SET server_certificate_serial = '0b4f8c3d' \
             WHERE node_id = 'n-server-revoked'",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (serial, node_id) in [
            ("0a3f7b2c", "n-client-revoked"),
            ("0b4f8c3d", "n-server-revoked"),
        ] {
            sqlx::query(
                "INSERT INTO node_certificate_revocations \
                 (certificate_serial, node_id, reason) VALUES (?, ?, 'test')",
            )
            .bind(serial)
            .bind(node_id)
            .execute(&pool)
            .await
            .unwrap();
        }

        let repo = PlacementRepository::new(pool);
        let decision = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap();
        assert_eq!(decision.chosen_node_id, "n-live");
        assert_eq!(
            decision
                .candidates
                .iter()
                .map(|candidate| candidate.node_id.as_str())
                .collect::<Vec<_>>(),
            vec!["n-live"],
            "a node whose current client or server serial is revoked must not \
             even appear as a candidate"
        );
    }

    #[tokio::test]
    async fn storage_class_is_binding_but_unreported_capacity_fails_open() {
        let pool = test_pool().await;
        seed_node(
            &pool,
            "n-lvm",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            Some(&["lvm"]),
        )
        .await;
        let repo = PlacementRepository::new(pool.clone());
        let mut explicit = request(PlacementPolicy::Explicit);
        explicit.node_id = Some("n-lvm".into());
        explicit.storage_class = Some("nfs".into());
        let error = repo.decide(&explicit).await.unwrap_err();
        assert!(error.to_string().contains("storage class"), "{error}");

        seed_node(
            &pool,
            "n-unreported",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            None,
        )
        .await;
        let mut unreported = request(PlacementPolicy::Explicit);
        unreported.node_id = Some("n-unreported".into());
        unreported.storage_class = Some("nfs".into());
        repo.decide(&unreported).await.unwrap();
    }

    #[tokio::test]
    async fn anti_affinity_excludes_the_group_member_node() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(&pool, "n-b", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_vm(&pool, "vm-1", "n-a", 1, 512).await;
        sqlx::query("INSERT INTO anti_affinity_groups (group_id, name) VALUES ('web', 'web')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO anti_affinity_members (vm_id, group_id) VALUES ('vm-1', 'web')")
            .execute(&pool)
            .await
            .unwrap();

        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::LeastAllocated);
        placement.anti_affinity_group = Some("web".into());
        let decision = repo.decide(&placement).await.unwrap();
        assert_eq!(decision.chosen_node_id, "n-b");
    }

    #[tokio::test]
    async fn explicit_group_conflict_is_the_typed_violation() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_vm(&pool, "vm-1", "n-a", 1, 512).await;
        sqlx::query("INSERT INTO anti_affinity_groups (group_id, name) VALUES ('web', 'web')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO anti_affinity_members (vm_id, group_id) VALUES ('vm-1', 'web')")
            .execute(&pool)
            .await
            .unwrap();

        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());
        placement.anti_affinity_group = Some("web".into());
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "PLACEMENT_UNSATISFIABLE");
    }

    #[tokio::test]
    async fn implicit_requires_exactly_one_eligible_node() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        let repo = PlacementRepository::new(pool.clone());
        let decision = repo
            .decide(&request(PlacementPolicy::Implicit))
            .await
            .unwrap();
        assert_eq!(decision.chosen_node_id, "n-a");

        seed_node(&pool, "n-b", "TenantReady", "healthy", 1, 8, 8192, None).await;
        let error = repo
            .decide(&request(PlacementPolicy::Implicit))
            .await
            .unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "INVALID_ARGUMENT");
    }

    #[tokio::test]
    async fn committed_capacity_counts_live_vms_only() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 4, 4096, None).await;
        seed_vm(&pool, "vm-1", "n-a", 3, 3072).await;
        // A delete that succeeded is a tombstone: it must not reserve capacity.
        seed_vm(&pool, "vm-deleted", "n-a", 3, 3072).await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, operation_type, resource_kind, resource_id, status, \
              idempotency_key, requested_at, updated_at) \
             VALUES ('op-del', 'DeleteVm', 'vm', 'vm-deleted', 'Succeeded', 'op-del', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&pool)
        .await
        .unwrap();

        let repo = PlacementRepository::new(pool);
        let error = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("vCPU"), "{error}");
    }

    #[tokio::test]
    async fn implicit_requires_a_choice_even_when_only_one_node_is_eligible() {
        let pool = test_pool().await;
        seed_node(
            &pool,
            "n-lvm",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            Some(&["lvm"]),
        )
        .await;
        seed_node(
            &pool,
            "n-nfs",
            "TenantReady",
            "healthy",
            1,
            8,
            8192,
            Some(&["nfs"]),
        )
        .await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Implicit);
        placement.storage_class = Some("nfs".into());
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        // Both nodes are schedulable, so contract §3.6 rule 1 requires a
        // choice even though only n-nfs can serve this storage class.
        assert_eq!(refusal.code(), "INVALID_ARGUMENT");
    }

    #[tokio::test]
    async fn empty_capabilities_mean_legacy_bridge_only() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        let repo = PlacementRepository::new(pool.clone());
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());

        // CP-first rolling upgrade: a pre-E03 agent persists no capabilities
        // and realizes the historical bridge network. `bridge` must remain
        // placeable or default-network VM create breaks until every agent is
        // upgraded (rolling-upgrade spec §5.6/§5.9).
        placement.network_class = Some("bridge".into());
        repo.decide(&placement)
            .await
            .expect("legacy bridge network must place on an empty-capability agent");

        // A bridge row carrying post-E03 intent is not legacy-compatible: the
        // old agent would ignore it and run the wrong MTU/DHCP/role.
        placement.network_legacy_compatible = false;
        let error = repo.decide(&placement).await.unwrap_err();
        assert!(error.to_string().contains("post-E03 intent"), "{error}");
        placement.network_legacy_compatible = true;

        // Access-mode classes stay fail-closed on that same legacy agent.
        placement.network_class = Some("vlan-access".into());
        let error = repo.decide(&placement).await.unwrap_err();
        assert!(error.to_string().contains("network class"), "{error}");

        // A post-E03 bridge-only advertisement still refuses vlan-access.
        set_network_capabilities(&pool, "n-a", &["bridge"]).await;
        let error = repo.decide(&placement).await.unwrap_err();
        assert!(error.to_string().contains("network class"), "{error}");

        set_network_capabilities(&pool, "n-a", &["vlan-access"]).await;
        repo.decide(&placement).await.unwrap();
    }

    #[tokio::test]
    async fn probe_unproven_bridge_only_node_places_legacy_bridge_and_refuses_vlan() {
        // #1398: a host whose 8021q probe fails advertises only `bridge` (the
        // inventory withholds `vlan-access` and uplink facts). That shape must
        // still place legacy bridge networks while refusing access-mode VLAN.
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_network_capabilities(&pool, "n-a", &["bridge"]).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());

        placement.network_class = Some("bridge".into());
        repo.decide(&placement)
            .await
            .expect("legacy bridge placement must not depend on 8021q VLAN support");

        placement.network_class = Some("vlan-access".into());
        placement.network_uplink = Some("eno1".into());
        let error = repo.decide(&placement).await.unwrap_err();
        assert!(error.to_string().contains("network class"), "{error}");
    }

    #[tokio::test]
    async fn post_e03_node_accepts_a_bridge_with_non_default_intent() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_network_capabilities(&pool, "n-a", &["bridge", "vlan-access"]).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());
        placement.network_class = Some("bridge".into());
        // An external/none-DHCP, non-default-MTU, or otherwise post-E03 bridge
        // network is placeable once the agent advertises the bridge datapath;
        // only the legacy empty-capability agent is restricted.
        placement.network_legacy_compatible = false;
        repo.decide(&placement)
            .await
            .expect("a post-E03 bridge-capable agent can realize non-default intent");
    }

    #[tokio::test]
    async fn a_named_uplink_must_be_advertised_by_the_node() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        let repo = PlacementRepository::new(pool.clone());
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());
        placement.network_class = Some("vlan-access".into());
        placement.network_uplink = Some("bond0".into());

        set_network_capabilities(&pool, "n-a", &["bridge", "vlan-access"]).await;
        let error = repo.decide(&placement).await.unwrap_err();
        assert!(error.to_string().contains("uplink"), "{error}");

        // A different declared uplink must not satisfy the request.
        set_network_capabilities(
            &pool,
            "n-a",
            &[
                "bridge",
                "vlan-access",
                "vlan-uplink:eno2",
                "vlan-uplink:eno2:mtu=9000",
            ],
        )
        .await;
        let error = repo.decide(&placement).await.unwrap_err();
        assert!(error.to_string().contains("uplink"), "{error}");

        set_network_capabilities(
            &pool,
            "n-a",
            &[
                "bridge",
                "vlan-access",
                "vlan-uplink:bond0",
                "vlan-uplink:bond0:mtu=9000",
            ],
        )
        .await;
        repo.decide(&placement).await.unwrap();
    }

    #[tokio::test]
    async fn live_vm_without_desired_state_still_consumes_capacity() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 4, 4096, None).await;
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name) \
             VALUES ('vm-orphan', 'n-a', 'vm-orphan')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let repo = PlacementRepository::new(pool);
        let error = repo
            .decide(&request(PlacementPolicy::LeastAllocated))
            .await
            .unwrap_err();
        // The missing desired-state row must not make the VM consume zero.
        assert!(error.to_string().contains("desired-state"), "{error}");
    }

    #[tokio::test]
    async fn required_architecture_matches_node_inventory_trimmed_and_case_insensitively() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_node_architecture(&pool, "n-a", Some("x86_64")).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());
        placement.required_architecture = Some("  X86_64 ".into());
        let decision = repo.decide(&placement).await.unwrap();
        assert_eq!(decision.chosen_node_id, "n-a");
    }

    #[tokio::test]
    async fn missing_required_architecture_preserves_unconstrained_placement() {
        let pool = test_pool().await;
        seed_node(&pool, "n-arm", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_node_architecture(&pool, "n-arm", Some("aarch64")).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-arm".into());
        placement.required_architecture = None;
        let decision = repo.decide(&placement).await.unwrap();
        assert_eq!(decision.chosen_node_id, "n-arm");

        // Blank is also unconstrained, matching legacy request normalization.
        placement.required_architecture = Some("   ".into());
        let decision = repo.decide(&placement).await.unwrap();
        assert_eq!(decision.chosen_node_id, "n-arm");
    }

    #[tokio::test]
    async fn explicit_placement_refuses_mismatched_or_missing_architecture() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        let repo = PlacementRepository::new(pool.clone());

        set_node_architecture(&pool, "n-a", Some("aarch64")).await;
        let mut placement = request(PlacementPolicy::Explicit);
        placement.node_id = Some("n-a".into());
        placement.required_architecture = Some("x86_64".into());
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "PLACEMENT_UNSATISFIABLE");
        assert!(
            refusal.to_string().contains("architecture")
                && refusal.to_string().contains("aarch64")
                && refusal.to_string().contains("x86_64"),
            "{refusal}"
        );

        set_node_architecture(&pool, "n-a", None).await;
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "PLACEMENT_UNSATISFIABLE");
        assert!(
            refusal.to_string().contains("architecture")
                && refusal.to_string().contains("<missing>"),
            "{refusal}"
        );

        set_node_architecture(&pool, "n-a", Some("")).await;
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "PLACEMENT_UNSATISFIABLE");
    }

    #[tokio::test]
    async fn least_allocated_excludes_nodes_with_wrong_architecture() {
        let pool = test_pool().await;
        seed_node(&pool, "n-arm", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(&pool, "n-x86", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_node_architecture(&pool, "n-arm", Some("aarch64")).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::LeastAllocated);
        placement.required_architecture = Some("x86_64".into());
        let decision = repo.decide(&placement).await.unwrap();
        assert_eq!(decision.chosen_node_id, "n-x86");
        let arm = decision
            .candidates
            .iter()
            .find(|candidate| candidate.node_id == "n-arm")
            .expect("n-arm candidate");
        assert!(arm.schedulable);
        assert!(!arm.eligible);
        assert_eq!(arm.refusal_code, Some("PLACEMENT_UNSATISFIABLE"));
    }

    #[tokio::test]
    async fn least_allocated_refuses_when_no_node_matches_required_architecture() {
        let pool = test_pool().await;
        seed_node(&pool, "n-arm-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(&pool, "n-arm-b", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_node_architecture(&pool, "n-arm-a", Some("aarch64")).await;
        set_node_architecture(&pool, "n-arm-b", Some("aarch64")).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::LeastAllocated);
        placement.required_architecture = Some("x86_64".into());
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "PLACEMENT_UNSATISFIABLE");
        assert!(refusal.to_string().contains("architecture"), "{refusal}");
    }

    #[tokio::test]
    async fn implicit_placement_refuses_a_single_mismatched_node() {
        let pool = test_pool().await;
        seed_node(&pool, "n-arm", "TenantReady", "healthy", 1, 8, 8192, None).await;
        set_node_architecture(&pool, "n-arm", Some("aarch64")).await;
        let repo = PlacementRepository::new(pool);
        let mut placement = request(PlacementPolicy::Implicit);
        placement.required_architecture = Some("x86_64".into());
        let error = repo.decide(&placement).await.unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "PLACEMENT_UNSATISFIABLE");
        assert!(refusal.to_string().contains("architecture"), "{refusal}");
    }

    #[tokio::test]
    async fn compare_and_set_commits_exactly_once() {
        let pool = test_pool().await;
        seed_node(&pool, "n-a", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_node(&pool, "n-b", "TenantReady", "healthy", 1, 8, 8192, None).await;
        seed_vm(&pool, "vm-1", "n-a", 1, 512).await;
        let mut conn = pool.acquire().await.unwrap();

        let first = PlacementRepository::commit_placement_on(&mut conn, "vm-1", "n-b", 0)
            .await
            .unwrap();
        assert_eq!(first, 1);
        let error = PlacementRepository::commit_placement_on(&mut conn, "vm-1", "n-b", 0)
            .await
            .unwrap_err();
        let PlacementError::Refused(refusal) = error else {
            panic!("expected a typed refusal");
        };
        assert_eq!(refusal.code(), "STALE_GENERATION");
    }
}

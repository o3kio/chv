//! cluster-1.0 shared cluster vocabulary.
//!
//! Placement, the observability surface, and the operator health endpoints must
//! agree on what "schedulable", "fresh", and "healthy" mean. A node that the
//! metrics call `suspect` must not be a placement target, and a stale health
//! projection must never be promoted to `healthy`. These helpers are the single
//! implementation every surface calls.
//!
//! The failure timeline is **D-CL3** (canonical decisions): heartbeat 5 s,
//! `t_suspect` 15 s, `t_unreachable` 30 s, strict `>`. Inventory staleness is a
//! separate presentation bound: a node whose *inventory* is missing or older
//! than 45 s is not schedulable and its health is `suspect`, because the
//! capacity it advertises can no longer be trusted. That is not a second
//! failure clock.
//!
//! Authority: `docs/plans/2026-12-08-cluster-canonical-decisions.md` (D-CL3),
//! `docs/specs/cluster/cluster-control-plane-spec.md` §6.1/§8.4, and
//! `docs/specs/contracts/chv-cluster-api-v1.md` §2/§3.6/§4.6.

/// Inventory older than this is not schedulable and renders `suspect` on the
/// health surface (`inventory.stale_after`, cluster-control-plane-spec §8.4).
pub const INVENTORY_STALE_AFTER_SECONDS: i64 = 45;

/// D-CL3 `t_suspect`: three missed 5 s heartbeats. Strict `>` boundary.
pub const HEARTBEAT_SUSPECT_AFTER_SECONDS: i64 = 15;

/// D-CL3 `t_unreachable`: six missed 5 s heartbeats. Strict `>` boundary.
pub const HEARTBEAT_UNREACHABLE_AFTER_SECONDS: i64 = 30;

/// Derived cluster health vocabulary (cluster-control-plane-spec §8.1).
pub const HEALTH_HEALTHY: &str = "healthy";
pub const HEALTH_SUSPECT: &str = "suspect";
pub const HEALTH_UNREACHABLE: &str = "unreachable";
pub const HEALTH_UNKNOWN: &str = "unknown";

/// Collapse one node's evidence into the derived cluster vocabulary.
///
/// Precedence:
/// 1. no observation at all → `unknown`;
/// 2. a persisted `Unreachable` health overlay → `unreachable`;
/// 3. an unreadable receipt timestamp → `unknown` (cannot prove freshness);
/// 4. heartbeat age > 30 s → `unreachable` (D-CL3);
/// 5. no inventory evidence, or inventory age > 45 s → `suspect`: the capacity
///    the node advertises can no longer be trusted (spec §8.4), and a missing
///    report is not better than an old one;
/// 6. heartbeat age > 15 s → `suspect` (D-CL3);
/// 7. otherwise the agent-severity mapping: `healthy` → `healthy`,
///    degraded/warning/critical → `suspect`, anything else → `unknown`.
///
/// Fail closed: a missing or unrecognized agent value is never `healthy`.
pub fn derive_node_health(
    has_observation: bool,
    state: &str,
    health_status: Option<&str>,
    evidence_age_seconds: Option<i64>,
    inventory_age_seconds: Option<i64>,
) -> &'static str {
    if !has_observation {
        return HEALTH_UNKNOWN;
    }
    // `Unreachable` is a health overlay, not a lifecycle state, but an older
    // writer may have persisted it in the observed-state column; honour it.
    if state == "Unreachable" {
        return HEALTH_UNREACHABLE;
    }
    let Some(evidence_age_seconds) = evidence_age_seconds else {
        return HEALTH_UNKNOWN;
    };
    if evidence_age_seconds > HEARTBEAT_UNREACHABLE_AFTER_SECONDS {
        return HEALTH_UNREACHABLE;
    }
    if inventory_age_seconds.is_none_or(|age| age > INVENTORY_STALE_AFTER_SECONDS) {
        return HEALTH_SUSPECT;
    }
    if evidence_age_seconds > HEARTBEAT_SUSPECT_AFTER_SECONDS {
        return HEALTH_SUSPECT;
    }
    match health_status
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("healthy") => HEALTH_HEALTHY,
        Some("degraded" | "warning" | "critical") => HEALTH_SUSPECT,
        _ => HEALTH_UNKNOWN,
    }
}

/// Map the metric vocabulary to the operator/contract vocabulary.
///
/// The metric surface uses `suspect` (cluster-control-plane-spec §8.1); the
/// operator API uses `Degraded` for the same state. Keeping the mapping in one
/// place means the two surfaces can never disagree about a node's severity.
pub fn contract_health(derived: &str) -> &'static str {
    match derived {
        HEALTH_HEALTHY => "healthy",
        HEALTH_SUSPECT => "degraded",
        HEALTH_UNREACHABLE => "unreachable",
        _ => "unknown",
    }
}

/// A node is schedulable when both its observed and desired lifecycle state are
/// `TenantReady`, it is not scheduling-paused, has fresh CP-received heartbeat
/// and inventory evidence, and derives `healthy`.
///
/// The observed state lags an administrative transition, so `Draining` and
/// `Maintenance` must be checked on the desired state too: a drain writes the
/// intent immediately while the agent has not yet acked it
/// (cluster-control-plane-spec §8.4, chv-cluster-api-v1 §3.6 rule 6). Capacity,
/// affinity, and storage-class filtering are the placement decision's job; this
/// helper answers only the lifecycle/health question.
pub fn node_is_schedulable(
    state: &str,
    desired_state: Option<&str>,
    health: &str,
    evidence_age_seconds: Option<i64>,
    inventory_age_seconds: Option<i64>,
    scheduling_paused: bool,
) -> bool {
    state == "TenantReady"
        && desired_state.unwrap_or("TenantReady") == "TenantReady"
        && !scheduling_paused
        && evidence_age_seconds.is_some_and(|age| age <= HEARTBEAT_SUSPECT_AFTER_SECONDS)
        && inventory_age_seconds.is_some_and(|age| age <= INVENTORY_STALE_AFTER_SECONDS)
        && health == HEALTH_HEALTHY
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRESH_INVENTORY: Option<i64> = Some(1);

    #[test]
    fn missing_observation_is_unknown() {
        assert_eq!(
            derive_node_health(
                false,
                "TenantReady",
                Some("healthy"),
                Some(1),
                FRESH_INVENTORY
            ),
            HEALTH_UNKNOWN
        );
    }

    #[test]
    fn heartbeat_failure_timeline_uses_strict_d_cl3_boundaries() {
        let at = |age| {
            derive_node_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(age),
                FRESH_INVENTORY,
            )
        };
        assert_eq!(at(HEARTBEAT_SUSPECT_AFTER_SECONDS), HEALTH_HEALTHY);
        assert_eq!(at(HEARTBEAT_SUSPECT_AFTER_SECONDS + 1), HEALTH_SUSPECT);
        assert_eq!(at(HEARTBEAT_UNREACHABLE_AFTER_SECONDS), HEALTH_SUSPECT);
        assert_eq!(
            at(HEARTBEAT_UNREACHABLE_AFTER_SECONDS + 1),
            HEALTH_UNREACHABLE
        );
    }

    #[test]
    fn stale_or_missing_inventory_is_suspect_even_when_heartbeat_is_fresh() {
        assert_eq!(
            derive_node_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(5),
                Some(INVENTORY_STALE_AFTER_SECONDS + 1)
            ),
            HEALTH_SUSPECT
        );
        assert_eq!(
            derive_node_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(5),
                Some(INVENTORY_STALE_AFTER_SECONDS)
            ),
            HEALTH_HEALTHY
        );
        // A node that never reported inventory is not better than a stale one.
        assert_eq!(
            derive_node_health(true, "TenantReady", Some("healthy"), Some(5), None),
            HEALTH_SUSPECT
        );
    }

    #[test]
    fn unreadable_receipt_fails_closed_to_unknown() {
        assert_eq!(
            derive_node_health(true, "TenantReady", Some("healthy"), None, FRESH_INVENTORY),
            HEALTH_UNKNOWN
        );
    }

    #[test]
    fn unreachable_overlay_wins() {
        assert_eq!(
            derive_node_health(
                true,
                "Unreachable",
                Some("healthy"),
                Some(1),
                FRESH_INVENTORY
            ),
            HEALTH_UNREACHABLE
        );
    }

    #[test]
    fn unknown_agent_values_fail_closed() {
        for value in [None, Some(""), Some("ok"), Some("fine")] {
            assert_eq!(
                derive_node_health(true, "TenantReady", value, Some(1), FRESH_INVENTORY),
                HEALTH_UNKNOWN,
                "{value:?}"
            );
        }
    }

    #[test]
    fn contract_vocabulary_is_total() {
        assert_eq!(contract_health(HEALTH_HEALTHY), "healthy");
        assert_eq!(contract_health(HEALTH_SUSPECT), "degraded");
        assert_eq!(contract_health(HEALTH_UNREACHABLE), "unreachable");
        assert_eq!(contract_health(HEALTH_UNKNOWN), "unknown");
        assert_eq!(contract_health("anything-else"), "unknown");
    }

    #[test]
    fn schedulable_requires_every_gate() {
        let ok = node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            Some(1),
            FRESH_INVENTORY,
            false,
        );
        assert!(ok);
        assert!(!node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            Some(1),
            FRESH_INVENTORY,
            true
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_SUSPECT,
            Some(1),
            FRESH_INVENTORY,
            false
        ));
        assert!(!node_is_schedulable(
            "Degraded",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            Some(1),
            FRESH_INVENTORY,
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            None,
            FRESH_INVENTORY,
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            Some(HEARTBEAT_SUSPECT_AFTER_SECONDS + 1),
            FRESH_INVENTORY,
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            Some(1),
            Some(INVENTORY_STALE_AFTER_SECONDS + 1),
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            Some("TenantReady"),
            HEALTH_HEALTHY,
            Some(1),
            None,
            false
        ));
        // A drain/maintenance intent blocks placement before the agent acks it.
        for desired in [
            "Draining",
            "Maintenance",
            "Degraded",
            "Failed",
            "Unreachable",
        ] {
            assert!(!node_is_schedulable(
                "TenantReady",
                Some(desired),
                HEALTH_HEALTHY,
                Some(1),
                FRESH_INVENTORY,
                false
            ));
        }
    }
}

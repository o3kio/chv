//! cluster-1.0 shared cluster vocabulary.
//!
//! Placement and the observability surface must agree on what "schedulable"
//! and "fresh" mean; a node that the metrics call `suspect` must not be a
//! placement target, and a stale health projection must never be promoted to
//! `healthy`. These helpers are the single implementation both sides call.
//!
//! Authority: `docs/specs/cluster/cluster-control-plane-spec.md` §6.1/§8.4 and
//! `docs/specs/contracts/chv-cluster-api-v1.md` §2/§3.6.

/// Node evidence older than this is not schedulable and renders `suspect` on
/// the health surface (`inventory.stale_after`, cluster-control-plane-spec
/// §8.4). 45 seconds is a presentation bound on top of the heartbeat, not a
/// second failure clock.
pub const INVENTORY_STALE_AFTER_SECONDS: i64 = 45;

/// Derived cluster health vocabulary (cluster-control-plane-spec §6.1).
pub const HEALTH_HEALTHY: &str = "healthy";
pub const HEALTH_SUSPECT: &str = "suspect";
pub const HEALTH_UNREACHABLE: &str = "unreachable";
pub const HEALTH_UNKNOWN: &str = "unknown";

/// Collapse an agent health value into the derived cluster vocabulary.
///
/// Fail closed: a missing or unrecognized value is `unknown`, never
/// `healthy`. `suspect` covers stale evidence and any non-healthy agent
/// severity; a lifecycle `Unreachable` is the explicit `unreachable` signal.
pub fn derive_node_health(
    has_observation: bool,
    state: &str,
    health_status: Option<&str>,
    age_seconds: Option<i64>,
) -> &'static str {
    if !has_observation {
        return HEALTH_UNKNOWN;
    }
    if state == "Unreachable" {
        return HEALTH_UNREACHABLE;
    }
    if age_seconds.is_none_or(|age| age > INVENTORY_STALE_AFTER_SECONDS) {
        return HEALTH_SUSPECT;
    }
    match health_status
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("healthy") => HEALTH_HEALTHY,
        Some("degraded" | "warning" | "critical" | "error") => HEALTH_SUSPECT,
        _ => HEALTH_UNKNOWN,
    }
}

/// A node is schedulable when it is `TenantReady`, not scheduling-paused, has
/// fresh CP-received evidence, and its derived health is `healthy`.
///
/// Capacity, affinity, and storage-class filtering are the placement
/// decision's job; this helper answers only the lifecycle/health question.
pub fn node_is_schedulable(
    state: &str,
    health: &str,
    age_seconds: Option<i64>,
    scheduling_paused: bool,
) -> bool {
    state == "TenantReady"
        && !scheduling_paused
        && age_seconds.is_some_and(|age| age <= INVENTORY_STALE_AFTER_SECONDS)
        && health == HEALTH_HEALTHY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_observation_is_unknown() {
        assert_eq!(
            derive_node_health(false, "TenantReady", Some("healthy"), Some(1)),
            HEALTH_UNKNOWN
        );
    }

    #[test]
    fn stale_evidence_is_suspect_even_when_agent_says_healthy() {
        assert_eq!(
            derive_node_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(INVENTORY_STALE_AFTER_SECONDS + 1)
            ),
            HEALTH_SUSPECT
        );
        assert_eq!(
            derive_node_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(INVENTORY_STALE_AFTER_SECONDS)
            ),
            HEALTH_HEALTHY
        );
    }

    #[test]
    fn unreachable_lifecycle_wins_over_agent_health() {
        assert_eq!(
            derive_node_health(true, "Unreachable", Some("healthy"), Some(1)),
            HEALTH_UNREACHABLE
        );
    }

    #[test]
    fn unknown_agent_values_fail_closed() {
        for value in [None, Some(""), Some("ok"), Some("fine")] {
            assert_eq!(
                derive_node_health(true, "TenantReady", value, Some(1)),
                HEALTH_UNKNOWN,
                "{value:?}"
            );
        }
    }

    #[test]
    fn schedulable_requires_every_gate() {
        assert!(node_is_schedulable(
            "TenantReady",
            HEALTH_HEALTHY,
            Some(1),
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            HEALTH_HEALTHY,
            Some(1),
            true
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            HEALTH_SUSPECT,
            Some(1),
            false
        ));
        assert!(!node_is_schedulable(
            "Degraded",
            HEALTH_HEALTHY,
            Some(1),
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            HEALTH_HEALTHY,
            None,
            false
        ));
        assert!(!node_is_schedulable(
            "TenantReady",
            HEALTH_HEALTHY,
            Some(INVENTORY_STALE_AFTER_SECONDS + 1),
            false
        ));
    }
}

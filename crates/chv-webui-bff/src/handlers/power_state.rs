//! Shared BFF power-state qualification helpers.
//!
//! Priority everywhere (list/detail/node/network/action gates):
//! authority `Failed`/`Pending` > explicit observed power > legacy health
//! observation > desired projection. Explicit observed power is absent when
//! the report carried no observation (`NULL`, empty, or `unknown`).
//!
//! The final projection is fail-closed: desired power is only used when the
//! runtime status is absent/empty or already agrees with it. A present
//! runtime status that differs from desired (or is literally `unknown`) is
//! surfaced as that runtime truth (or `Unknown`) with
//! `power_state_source = 'unknown'`, and is never fabricated as an
//! observation (`observed_power_state` stays `NULL`).

/// Explicit observed power reported by the node runtime, or `None` when the
/// report carried no observation (`NULL`, empty, or `unknown`).
pub(super) fn explicit_observed_power(raw: Option<&str>) -> Option<&str> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(trimmed)
    }
}

/// Authority states are not observations of the hypervisor power state and
/// take precedence over any stale explicit observed power.
pub(super) fn is_authority_state(status: Option<&str>) -> bool {
    matches!(status.map(str::trim), Some("Failed" | "Pending"))
}

pub(super) fn is_running_power_state(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running" | "starting" | "resuming"
    )
}

/// Observed states whose live VMM still owns guest memory and device state.
/// `Paused` is included here even though the restore gate only refuses the
/// running states: a paused VM still produces a memory-bearing snapshot.
pub(super) fn is_live_power_state(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running" | "starting" | "resuming" | "paused"
    )
}

/// States quiescent enough to accept a compute resize.
pub(super) fn is_quiescent_for_resize(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "stopped" | "created" | "shutdown"
    )
}

/// Observed states that prove a deleting VM's guest is no longer executing,
/// so its attached volume may be deleted.
pub(super) fn is_volume_freeing_state(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "stopped" | "failed" | "deleted"
    )
}

#[cfg(test)]
mod tests {
    use super::{explicit_observed_power, is_authority_state, is_live_power_state};

    #[test]
    fn explicit_observed_power_treats_empty_and_unknown_as_absent() {
        assert_eq!(explicit_observed_power(None), None);
        assert_eq!(explicit_observed_power(Some("")), None);
        assert_eq!(explicit_observed_power(Some("   ")), None);
        assert_eq!(explicit_observed_power(Some("unknown")), None);
        assert_eq!(explicit_observed_power(Some(" UnKnOwN ")), None);
        assert_eq!(explicit_observed_power(Some("  Stopped ")), Some("Stopped"));
    }

    #[test]
    fn authority_failed_and_pending_states_take_precedence() {
        assert!(is_authority_state(Some("Failed")));
        assert!(is_authority_state(Some("Pending")));
        assert!(is_authority_state(Some(" Failed ")));
        assert!(is_authority_state(Some("Pending\t")));
        assert!(!is_authority_state(Some("Stopped")));
        assert!(!is_authority_state(Some("failed")));
        assert!(!is_authority_state(None));
    }

    #[test]
    fn live_power_states_include_paused_but_not_stopped_or_authority() {
        for live in ["Running", "starting", " Resuming ", "Paused", "paused"] {
            assert!(is_live_power_state(live), "{live:?} must be live");
        }
        for not_live in [
            "Stopped", "Created", "Shutdown", "Failed", "Pending", "unknown",
        ] {
            assert!(
                !is_live_power_state(not_live),
                "{not_live:?} must not be live"
            );
        }
    }
}

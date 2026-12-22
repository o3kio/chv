//! Shared BFF power-state qualification helpers.
//!
//! Priority everywhere (list/detail/node/network/action gates):
//! authority `Failed`/`Pending` > explicit observed power > legacy health
//! observation > desired projection. Explicit observed power is absent when
//! the report carried no observation (`NULL`, empty, or `unknown`).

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
    matches!(status, Some("Failed" | "Pending"))
}

pub(super) fn is_running_power_state(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "running" | "starting" | "resuming"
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

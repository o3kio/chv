//! #1081: the shared accept-time placement decision for volume attach.
//!
//! A volume's `volumes.node_id` is the right dispatch target for node-local
//! classes, but a shareable volume must follow the VM. The VM's authoritative
//! node is `COALESCE(vm_desired_state.target_node_id, vms.node_id)`; when that
//! differs from the volume's node, only a class the repository contracts
//! qualify as shared may cross the node boundary.
//!
//! The decision is deliberately made before the operation and desired-state
//! writes. The BFF uses it for the synchronous typed 409, and the lifecycle
//! service repeats it as the authoritative accept boundary (the two are not
//! one transaction). The orchestrator repeats it again at dispatch time to
//! close the accept/dispatch race.

use chv_controlplane_store::{StoreError, StorePool};
use chv_errors::ErrorCode;
use chv_hypervisor_api::resources::is_shareable_storage_class;

use crate::error::ControlPlaneServiceError;

/// Resolve a VM's authoritative node through the delete-tombstone view.
///
/// `Ok(None)` covers both a missing VM and a VM with no recorded placement;
/// callers that require existence check `live_vms` separately. An empty
/// string is treated as unknown, matching the fail-open behavior of the
/// pre-existing storage-class admission check.
pub(crate) async fn resolve_vm_authoritative_node(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Option<String>, StoreError> {
    let row = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT COALESCE(vds.target_node_id, v.node_id)
        FROM live_vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE v.vm_id = ?
        "#,
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.flatten().filter(|node| !node.trim().is_empty()))
}

/// Resolve a VM's recorded node even after a successful delete tombstoned it.
///
/// Detach must keep working for a tombstoned VM: the physical `vms` row and
/// its desired placement are retained precisely so retained volumes can be
/// released. `live_vms` (used by attach) would hide that row and could strand
/// a cross-node NFS attachment on the VM's node.
pub(crate) async fn resolve_vm_recorded_node(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Option<String>, StoreError> {
    let row = sqlx::query_scalar::<_, Option<String>>(
        r#"
        SELECT COALESCE(vds.target_node_id, v.node_id)
        FROM vms v
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE v.vm_id = ?
        "#,
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.flatten().filter(|node| !node.trim().is_empty()))
}

/// The typed refusal for a node-local volume offered to a VM on another node.
pub(crate) fn volume_node_mismatch(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: &str,
    vm_node_id: &str,
    storage_class: Option<&str>,
) -> ControlPlaneServiceError {
    let class = storage_class
        .map(str::trim)
        .filter(|class| !class.is_empty())
        .unwrap_or("local");
    ControlPlaneServiceError::ClusterApi {
        status: 409,
        code: ErrorCode::VOLUME_NODE_MISMATCH.to_string(),
        message: format!(
            "volume '{volume_id}' is on node '{volume_node_id}' but VM '{vm_id}' is on node \
             '{vm_node_id}'; storage class '{class}' is not shareable across nodes"
        ),
    }
}

/// Decide where an accepted attach must dispatch.
///
/// Returns `Some(vm_node_id)` only for a shareable cross-node attach; the
/// caller persists it as `operations.dispatch_node_id`. Same-node and
/// unknown-node cases return `Ok(None)` so legacy claim-time resolution is
/// preserved (the pre-existing fail-open behavior for an unknown node).
///
/// A cross-node attach of a non-shareable class is refused with the typed
/// 409 `VOLUME_NODE_MISMATCH`. Unknown classes are non-shareable by
/// [`is_shareable_storage_class`], so this fails closed.
pub(crate) fn resolve_attach_dispatch_node(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: Option<&str>,
    vm_node_id: Option<&str>,
    storage_class: Option<&str>,
) -> Result<Option<String>, ControlPlaneServiceError> {
    let (Some(volume_node_id), Some(vm_node_id)) = (
        volume_node_id.filter(|node| !node.trim().is_empty()),
        vm_node_id.filter(|node| !node.trim().is_empty()),
    ) else {
        return Ok(None);
    };
    if volume_node_id == vm_node_id {
        return Ok(None);
    }
    if is_shareable_storage_class(storage_class) {
        return Ok(Some(vm_node_id.to_string()));
    }
    Err(volume_node_mismatch(
        volume_id,
        vm_id,
        volume_node_id,
        vm_node_id,
        storage_class,
    ))
}
/// Decide where an accepted detach must dispatch.
///
/// A detach is only meaningful on the node whose agent holds the VM's
/// attachment, so the VM's recorded node is the durable target whenever the
/// volume lives elsewhere. For a cross-node volume this is the same NFS-only
/// sharing decision as attach: a non-shareable class cannot have a valid
/// cross-node attachment and is refused instead of being sent to the volume's
/// home node.
///
/// Same-node detach returns `Ok(None)` so it keeps legacy claim-time
/// resolution. A missing VM node fails closed: silently falling back to the
/// volume's node is exactly the misrouting this decision exists to prevent.
/// A missing volume node does not hide the VM target, so the VM node is
/// persisted as the durable dispatch target.
pub(crate) fn resolve_detach_dispatch_node(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: Option<&str>,
    vm_node_id: Option<&str>,
    storage_class: Option<&str>,
) -> Result<Option<String>, ControlPlaneServiceError> {
    let Some(vm_node_id) = vm_node_id.filter(|node| !node.trim().is_empty()) else {
        return Err(detach_vm_node_unknown(volume_id, vm_id));
    };
    let Some(volume_node_id) = volume_node_id.filter(|node| !node.trim().is_empty()) else {
        return Ok(Some(vm_node_id.to_string()));
    };
    if volume_node_id == vm_node_id {
        return Ok(None);
    }
    if is_shareable_storage_class(storage_class) {
        return Ok(Some(vm_node_id.to_string()));
    }
    Err(volume_node_mismatch(
        volume_id,
        vm_id,
        volume_node_id,
        vm_node_id,
        storage_class,
    ))
}

/// The typed fail-closed refusal for a detach whose VM has no recorded node.
///
/// Unlike attach (where an unknown node preserves the pre-#379 fail-open
/// behavior), detach cannot safely fall back to the volume's home node: the
/// volume might be shared, and the agent that owns the attachment is exactly
/// the fact that is missing.
fn detach_vm_node_unknown(volume_id: &str, vm_id: &str) -> ControlPlaneServiceError {
    ControlPlaneServiceError::ClusterApi {
        status: 409,
        code: ErrorCode::VOLUME_NODE_MISMATCH.to_string(),
        message: format!(
            "cannot detach volume '{volume_id}' for VM '{vm_id}': the VM has no authoritative \
             node, so the detach cannot be routed to the attachment owner"
        ),
    }
}

/// The concrete dispatch node a detach requires for the *current* placement.
///
/// The accept-time counterpart returns `None` for same-node detach so the
/// operation keeps legacy claim-time resolution; dispatch already has a
/// concrete claimed node, so this returns it for comparison. A missing volume
/// node still leaves the VM node as the required target, matching
/// [`resolve_detach_dispatch_node`].
fn expected_detach_dispatch_node_for_current_placement(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: Option<&str>,
    vm_node_id: Option<&str>,
    storage_class: Option<&str>,
) -> Result<String, ControlPlaneServiceError> {
    let Some(vm_node_id) = vm_node_id.filter(|node| !node.trim().is_empty()) else {
        return Err(detach_vm_node_unknown(volume_id, vm_id));
    };
    let Some(volume_node_id) = volume_node_id.filter(|node| !node.trim().is_empty()) else {
        return Ok(vm_node_id.to_string());
    };
    if volume_node_id == vm_node_id {
        return Ok(vm_node_id.to_string());
    }
    if is_shareable_storage_class(storage_class) {
        return Ok(vm_node_id.to_string());
    }
    Err(volume_node_mismatch(
        volume_id,
        vm_id,
        volume_node_id,
        vm_node_id,
        storage_class,
    ))
}

/// Detach counterpart of [`recheck_dispatch_placement`]. It deliberately
/// uses the physical VM row (via the caller's recorded-node lookup) so a
/// retained volume can still be released after a successful VM-delete
/// tombstone. A VM that has become unplaceable since accept fails closed:
/// falling back to the volume's home node is the misrouting #1081 prevents.
pub(crate) fn recheck_detach_dispatch_placement(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: Option<&str>,
    vm_node_id: Option<&str>,
    storage_class: Option<&str>,
    actual_dispatch_node_id: &str,
) -> Option<ControlPlaneServiceError> {
    match expected_detach_dispatch_node_for_current_placement(
        volume_id,
        vm_id,
        volume_node_id,
        vm_node_id,
        storage_class,
    ) {
        Err(refusal) => Some(refusal),
        Ok(expected) if expected != actual_dispatch_node_id => {
            Some(ControlPlaneServiceError::ClusterApi {
                status: 409,
                code: ErrorCode::VOLUME_NODE_MISMATCH.to_string(),
                message: format!(
                    "volume '{volume_id}' detach for VM '{vm_id}' was accepted for dispatch to \
                     node '{actual_dispatch_node_id}', but the current placement requires node \
                     '{expected}'"
                ),
            })
        }
        Ok(_) => None,
    }
}

/// The dispatch target an attach should use for the *current* placement.
///
/// Unlike [`resolve_attach_dispatch_node`] (the accept-time decision, which
/// returns `None` for same-node so the operation keeps legacy resolution),
/// this returns the concrete expected node whenever both nodes are known.
/// The dispatch-time recheck compares it with the node the claim resolved;
/// a difference means placement changed after accept and the operation must
/// not be sent to a stale host.
///
/// Unknown nodes return `Ok(None)` (fail-open, matching accept-time). A
/// non-shareable cross-node placement returns the typed 409.
pub(crate) fn expected_dispatch_node_for_current_placement(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: Option<&str>,
    vm_node_id: Option<&str>,
    storage_class: Option<&str>,
) -> Result<Option<String>, ControlPlaneServiceError> {
    let (Some(volume_node_id), Some(vm_node_id)) = (
        volume_node_id.filter(|node| !node.trim().is_empty()),
        vm_node_id.filter(|node| !node.trim().is_empty()),
    ) else {
        return Ok(None);
    };
    if volume_node_id == vm_node_id {
        return Ok(Some(volume_node_id.to_string()));
    }
    if is_shareable_storage_class(storage_class) {
        return Ok(Some(vm_node_id.to_string()));
    }
    Err(volume_node_mismatch(
        volume_id,
        vm_id,
        volume_node_id,
        vm_node_id,
        storage_class,
    ))
}

/// #1081: dispatch-time placement recheck. Returns `Some(refusal)` when the
/// operation must be terminalised before any agent RPC.
///
/// This closes the window between the accept-time check and dispatch: VM or
/// volume placement may change after the operation/desired rows commit. It
/// refuses a newly-invalid non-shareable cross-node attach, and it refuses a
/// shareable attach whose durable dispatch node no longer matches the VM's
/// current node. Unknown placement remains fail-open, exactly as at accept.
pub(crate) fn recheck_dispatch_placement(
    volume_id: &str,
    vm_id: &str,
    volume_node_id: Option<&str>,
    vm_node_id: Option<&str>,
    storage_class: Option<&str>,
    actual_dispatch_node_id: &str,
) -> Option<ControlPlaneServiceError> {
    match expected_dispatch_node_for_current_placement(
        volume_id,
        vm_id,
        volume_node_id,
        vm_node_id,
        storage_class,
    ) {
        Err(refusal) => Some(refusal),
        Ok(Some(expected)) if expected != actual_dispatch_node_id => {
            Some(ControlPlaneServiceError::ClusterApi {
                status: 409,
                code: ErrorCode::VOLUME_NODE_MISMATCH.to_string(),
                message: format!(
                    "volume '{volume_id}' attach for VM '{vm_id}' was accepted for dispatch to \
                     node '{actual_dispatch_node_id}', but the current placement requires node \
                     '{expected}'"
                ),
            })
        }
        Ok(_) => None,
    }
}

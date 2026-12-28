//! Shared `AttachVolume` dispatch-correlation parsing and attached storage
//! attachment-id resolution.
//!
//! Boot-order eligibility and media attachment-id collision checks must use
//! the explicit storage `attachment_id` (when an online attach recorded one),
//! not blindly fall back to `volume_id`. Offline/legacy attachments keep the
//! historical `volume_id` identity; malformed or dangling correlation
//! pointers fail closed.

use std::collections::BTreeSet;

use crate::{StoreError, StorePool};

/// ADR-053 O2b: decoded `AttachVolume` dispatch correlation payload.
///
/// Legacy stopped/next-boot rows keep exactly `vm=<vm_id>:prev=<prev_vm_id>`.
/// Online rows insert a strict marker segment between the VM and `prev`
/// segments:
/// `vm=<vm_id>:attach-online=true;attachment_id=<id>;attach-authority=core-managed:prev=<prev>`.
/// Keeping the marker in its own `:` segment preserves the existing `prev=`
/// topology-revert parser byte-for-byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachDispatchPayload<'a> {
    pub vm_id: &'a str,
    pub online: bool,
    pub attachment_id: Option<&'a str>,
    pub authority: Option<&'a str>,
}

/// ADR-053 O2b: decode an `AttachVolume` correlation payload.
///
/// Absent online markers return the legacy offline shape (`Ok` with
/// `online=false`). A present marker must be the exact online triplet with
/// safe ids and a non-empty authority; malformed/partial markers return
/// `Err(())` so dispatch fails closed rather than falling back to the stopped
/// path.
#[allow(clippy::result_unit_err)]
pub fn attach_dispatch_payload(value: &str) -> Result<AttachDispatchPayload<'_>, ()> {
    const MARKER_PREFIX: &str = "attach-online=";
    const ATTACHMENT_PREFIX: &str = "attachment_id=";
    const AUTHORITY_PREFIX: &str = "attach-authority=";
    let rest = value.strip_prefix("vm=").ok_or(())?;
    let mut parts = rest.split(':');
    let vm_id = parts.next().filter(|vm| !vm.is_empty()).ok_or(())?;
    let mut online: Option<(&str, &str)> = None;
    for segment in parts {
        if segment.starts_with(MARKER_PREFIX) {
            if online.is_some() {
                return Err(());
            }
            let mut fields = segment.split(';');
            if fields.next() != Some("attach-online=true") {
                return Err(());
            }
            let attachment = fields
                .next()
                .and_then(|field| field.strip_prefix(ATTACHMENT_PREFIX))
                .filter(|value| !value.is_empty() && chv_common::is_safe_id(value))
                .ok_or(())?;
            let authority = fields
                .next()
                .and_then(|field| field.strip_prefix(AUTHORITY_PREFIX))
                .filter(|value| !value.is_empty())
                .ok_or(())?;
            if fields.next().is_some() {
                return Err(());
            }
            online = Some((attachment, authority));
        } else if segment.starts_with(ATTACHMENT_PREFIX) || segment.starts_with(AUTHORITY_PREFIX) {
            return Err(());
        }
    }
    match online {
        None => Ok(AttachDispatchPayload {
            vm_id,
            online: false,
            attachment_id: None,
            authority: None,
        }),
        Some((attachment_id, authority)) => Ok(AttachDispatchPayload {
            vm_id,
            online: true,
            attachment_id: Some(attachment_id),
            authority: Some(authority),
        }),
    }
}

fn invalid_configuration(reason: String) -> StoreError {
    StoreError::InvalidConfiguration { reason }
}

/// Resolve the authoritative attachment ids for storage volumes currently
/// attached to `vm_id`.
///
/// - Legacy rows with no `attachment_operation_id` use `volume_id`.
/// - Rows whose attachment operation correlation carries the strict online
///   marker use the explicit safe `attachment_id` (which must not equal
///   `volume_id`).
/// - Rows whose attachment operation is an offline attach use `volume_id`.
/// - Missing operations, wrong operation/resource identity, malformed
///   correlation payloads, VM mismatches, or duplicate resolved ids fail
///   closed instead of guessing.
fn resolve_storage_attachment_identity(
    vm_id: &str,
    volume_id: String,
    attachment_operation_id: Option<String>,
    operation_type: Option<String>,
    resource_id: Option<String>,
    correlation_id: Option<String>,
) -> Result<String, StoreError> {
    let explicit_operation = attachment_operation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let resolved = match explicit_operation {
        None => volume_id.clone(),
        Some(operation_id) => {
            let operation_type = operation_type.ok_or_else(|| {
                invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references missing \
                     attachment operation '{operation_id}'"
                ))
            })?;
            let resource_id = resource_id.ok_or_else(|| {
                invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references \
                     attachment operation '{operation_id}' with no resource id"
                ))
            })?;
            let correlation = correlation_id.ok_or_else(|| {
                invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references \
                     attachment operation '{operation_id}' with no correlation payload"
                ))
            })?;
            if operation_type != "AttachVolume" {
                return Err(invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references \
                     operation '{operation_id}' of type '{operation_type}', not AttachVolume"
                )));
            }
            if resource_id != volume_id {
                return Err(invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references \
                     AttachVolume operation '{operation_id}' for resource '{resource_id}'"
                )));
            }
            let payload = attach_dispatch_payload(&correlation).map_err(|_| {
                invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references \
                     AttachVolume operation '{operation_id}' with malformed correlation payload"
                ))
            })?;
            if payload.vm_id != vm_id {
                return Err(invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' references \
                     AttachVolume operation '{operation_id}' targeting vm '{}'",
                    payload.vm_id
                )));
            }
            if payload.online {
                let attachment_id = payload.attachment_id.ok_or_else(|| {
                    invalid_configuration(format!(
                        "online AttachVolume operation '{operation_id}' for volume \
                         '{volume_id}' has no explicit attachment_id"
                    ))
                })?;
                if attachment_id == volume_id {
                    return Err(invalid_configuration(format!(
                        "online AttachVolume operation '{operation_id}' for volume \
                         '{volume_id}' reuses volume_id as attachment_id"
                    )));
                }
                attachment_id.to_string()
            } else {
                volume_id.clone()
            }
        }
    };
    Ok(resolved)
}

pub async fn resolve_attached_storage_attachment_ids(
    pool: &StorePool,
    vm_id: &str,
) -> Result<BTreeSet<String>, StoreError> {
    type Row = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT vds.volume_id, vds.attachment_operation_id, \
                o.operation_type, o.resource_id, o.correlation_id \
         FROM volume_desired_state vds \
         LEFT JOIN operations o ON o.operation_id = vds.attachment_operation_id \
         WHERE vds.attached_vm_id = ? \
         ORDER BY vds.volume_id",
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await?;

    let mut ids = BTreeSet::new();
    for (volume_id, attachment_operation_id, operation_type, resource_id, correlation_id) in rows {
        let resolved = resolve_storage_attachment_identity(
            vm_id,
            volume_id,
            attachment_operation_id,
            operation_type,
            resource_id,
            correlation_id,
        )?;
        if !ids.insert(resolved.clone()) {
            return Err(invalid_configuration(format!(
                "attached storage on vm '{vm_id}' resolves duplicate attachment_id '{resolved}'"
            )));
        }
    }
    Ok(ids)
}

/// Resolve the authoritative attachment id for one storage volume currently
/// recorded as attached to `vm_id`. Returns `Ok(None)` when no matching
/// `volume_desired_state` row binds the volume to this VM, so callers can
/// preserve the historical volume-id fallback for legacy rows.
pub async fn resolve_attached_storage_attachment_id(
    pool: &StorePool,
    vm_id: &str,
    volume_id: &str,
) -> Result<Option<String>, StoreError> {
    type Row = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT vds.volume_id, vds.attachment_operation_id, \
                o.operation_type, o.resource_id, o.correlation_id \
         FROM volume_desired_state vds \
         LEFT JOIN operations o ON o.operation_id = vds.attachment_operation_id \
         WHERE vds.volume_id = ? AND vds.attached_vm_id = ?",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_optional(pool)
    .await?;
    let Some((volume_id, attachment_operation_id, operation_type, resource_id, correlation_id)) =
        row
    else {
        return Ok(None);
    };
    resolve_storage_attachment_identity(
        vm_id,
        volume_id,
        attachment_operation_id,
        operation_type,
        resource_id,
        correlation_id,
    )
    .map(Some)
}

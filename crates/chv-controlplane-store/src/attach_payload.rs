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
/// safe ids and the exact `core-managed` authority; malformed/partial
/// markers and missing/wrong/unknown/legacy authority return `Err(())` so
/// dispatch and store derivation fail closed rather than falling back to the
/// stopped/legacy path.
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
                .filter(|value| *value == crate::AUTHORITY_MODE_CORE_MANAGED)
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

/// ADR-053 / #1203: decoded identity-bearing fields of a Core-managed
/// `ResizeVolume` correlation payload.
///
/// Offline/legacy payloads keep the historical optional attached marker and
/// carry no online attachment id. An online payload must carry the exact
/// pair `;online=true;attachment_id=<safe_id>` after its attached marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResizeIdentityCorrelation<'a> {
    pub attached_vm_id: Option<&'a str>,
    pub online_attachment_id: Option<&'a str>,
}

/// Decode the identity-bearing fields of a `ResizeVolume` correlation
/// payload. Legacy payloads (`size=<bytes>`) and offline Core payloads are
/// accepted without an online identity; malformed/partial online markers or
/// unknown trailing segments fail closed.
pub(crate) fn resize_identity_correlation(
    value: &str,
) -> Result<ResizeIdentityCorrelation<'_>, ()> {
    const ATTACHED_PREFIX: &str = "attached_vm_id=";
    const AUTHORITY_PREFIX: &str = "volume-resize-authority=";
    const ATTACHMENT_PREFIX: &str = "attachment_id=";
    let rest = value.strip_prefix("size=").ok_or(())?;
    let mut parts = rest.split(';');
    let size = parts.next().filter(|size| !size.is_empty()).ok_or(())?;
    size.parse::<u64>().map_err(|_| ())?;
    let mut attached_vm_id = None;
    let mut online_attachment_id = None;
    if let Some(authority) = parts.next() {
        authority
            .strip_prefix(AUTHORITY_PREFIX)
            .filter(|authority| !authority.is_empty())
            .ok_or(())?;
        if let Some(attached) = parts.next() {
            let vm_id = attached
                .strip_prefix(ATTACHED_PREFIX)
                .filter(|vm_id| !vm_id.is_empty() && chv_common::is_safe_id(vm_id))
                .ok_or(())?;
            attached_vm_id = Some(vm_id);
            if let Some(online) = parts.next() {
                if online != "online=true" {
                    return Err(());
                }
                let attachment_id = parts
                    .next()
                    .and_then(|field| field.strip_prefix(ATTACHMENT_PREFIX))
                    .filter(|id| !id.is_empty() && chv_common::is_safe_id(id))
                    .ok_or(())?;
                online_attachment_id = Some(attachment_id);
            }
        }
    }
    if parts.next().is_some() {
        return Err(());
    }
    Ok(ResizeIdentityCorrelation {
        attached_vm_id,
        online_attachment_id,
    })
}

fn invalid_configuration(reason: String) -> StoreError {
    StoreError::InvalidConfiguration { reason }
}

/// Resolve the authoritative attachment ids for storage volumes currently
/// attached to `vm_id`.
///
/// - Legacy/offline rows with NULL durable `attachment_id` and no
///   `attachment_operation_id` use `volume_id`.
/// - A non-NULL durable `attachment_id` is validated as a canonical safe id
///   distinct from `volume_id` and must exactly match the owning
///   `AttachVolume` online correlation's explicit attachment id.
/// - Rows whose attachment operation correlation carries the strict online
///   marker use the explicit safe `attachment_id` (which must not equal
///   `volume_id`); pre-0120 rows with a NULL durable column remain readable
///   through this correlation fallback.
/// - Rows whose attachment operation is an offline attach use `volume_id`;
///   a stored durable id on an offline operation is a mismatch and fails
///   closed.
/// - Missing operations (including a durable id without its owning
///   operation), wrong operation/resource identity, malformed correlation
///   payloads, VM mismatches, ambiguous durable-without-correlation rows, or
///   duplicate resolved ids fail closed instead of guessing.
#[allow(clippy::too_many_arguments)]
fn resolve_storage_attachment_identity(
    vm_id: &str,
    volume_id: String,
    durable_attachment_id: Option<String>,
    attachment_operation_id: Option<String>,
    operation_type: Option<String>,
    resource_id: Option<String>,
    correlation_id: Option<String>,
) -> Result<String, StoreError> {
    let durable_attachment_id = match durable_attachment_id.as_deref() {
        None => None,
        Some(stored) => {
            if stored.trim() != stored || !chv_common::is_safe_id(stored) {
                return Err(invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' has malformed durable \
                     attachment_id {stored:?}"
                )));
            }
            if stored == volume_id {
                return Err(invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' has durable \
                     attachment_id equal to volume_id"
                )));
            }
            Some(stored)
        }
    };
    let explicit_operation = attachment_operation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let resolved = match explicit_operation {
        None => {
            if let Some(stored) = durable_attachment_id {
                return Err(invalid_configuration(format!(
                    "attached storage volume '{volume_id}' on vm '{vm_id}' has durable \
                     attachment_id '{stored}' without an owning attachment operation"
                )));
            }
            volume_id.clone()
        }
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
                if payload.authority != Some(crate::AUTHORITY_MODE_CORE_MANAGED) {
                    return Err(invalid_configuration(format!(
                        "online AttachVolume operation '{operation_id}' for volume \
                         '{volume_id}' lacks exact 'core-managed' attach authority"
                    )));
                }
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
                match durable_attachment_id {
                    Some(stored) if stored != attachment_id => {
                        return Err(invalid_configuration(format!(
                            "attached storage volume '{volume_id}' on vm '{vm_id}' has durable \
                             attachment_id '{stored}' that does not match AttachVolume operation \
                             '{operation_id}' attachment_id '{attachment_id}'"
                        )));
                    }
                    Some(stored) => stored.to_string(),
                    None => attachment_id.to_string(),
                }
            } else {
                if let Some(stored) = durable_attachment_id {
                    return Err(invalid_configuration(format!(
                        "attached storage volume '{volume_id}' on vm '{vm_id}' has durable \
                         attachment_id '{stored}' but offline AttachVolume operation \
                         '{operation_id}' carries no online attachment identity"
                    )));
                }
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
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT vds.volume_id, vds.attachment_id, vds.attachment_operation_id, \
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
    for (
        volume_id,
        durable_attachment_id,
        attachment_operation_id,
        operation_type,
        resource_id,
        correlation_id,
    ) in rows
    {
        let resolved = resolve_storage_attachment_identity(
            vm_id,
            volume_id,
            durable_attachment_id,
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
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT vds.volume_id, vds.attachment_id, vds.attachment_operation_id, \
                o.operation_type, o.resource_id, o.correlation_id \
         FROM volume_desired_state vds \
         LEFT JOIN operations o ON o.operation_id = vds.attachment_operation_id \
         WHERE vds.volume_id = ? AND vds.attached_vm_id = ?",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_optional(pool)
    .await?;
    let Some((
        volume_id,
        durable_attachment_id,
        attachment_operation_id,
        operation_type,
        resource_id,
        correlation_id,
    )) = row
    else {
        return Ok(None);
    };
    resolve_storage_attachment_identity(
        vm_id,
        volume_id,
        durable_attachment_id,
        attachment_operation_id,
        operation_type,
        resource_id,
        correlation_id,
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(
        durable: Option<&str>,
        operation_id: Option<&str>,
        operation_type: Option<&str>,
        resource_id: Option<&str>,
        correlation: Option<&str>,
    ) -> Result<String, StoreError> {
        resolve_storage_attachment_identity(
            "vm-a",
            "vol-a".to_string(),
            durable.map(str::to_string),
            operation_id.map(str::to_string),
            operation_type.map(str::to_string),
            resource_id.map(str::to_string),
            correlation.map(str::to_string),
        )
    }

    #[test]
    fn resize_identity_correlation_parses_only_canonical_shapes() {
        assert_eq!(
            resize_identity_correlation("size=2048").unwrap(),
            ResizeIdentityCorrelation {
                attached_vm_id: None,
                online_attachment_id: None,
            }
        );
        assert_eq!(
            resize_identity_correlation(
                "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a"
            )
            .unwrap(),
            ResizeIdentityCorrelation {
                attached_vm_id: Some("vm-a"),
                online_attachment_id: None,
            }
        );
        assert_eq!(
            resize_identity_correlation(
                "size=4096;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=disk-a"
            )
            .unwrap(),
            ResizeIdentityCorrelation {
                attached_vm_id: Some("vm-a"),
                online_attachment_id: Some("disk-a"),
            }
        );

        for invalid in [
            "",
            "size=",
            "size=abc",
            "size=2048;",
            "size=2048;volume-resize-authority=",
            "size=2048;volume-resize-authority=core-managed;",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=../vm",
            "size=2048;volume-resize-authority=core-managed;online=true;attachment_id=disk-a",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=../disk",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=false;attachment_id=disk-a",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=disk-a;extra=1",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;attachment_id=disk-a",
        ] {
            assert!(
                resize_identity_correlation(invalid).is_err(),
                "must reject non-canonical resize correlation {invalid:?}"
            );
        }
    }

    #[test]
    fn attach_dispatch_payload_requires_exact_core_managed_authority() {
        for invalid in [
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=legacy:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-native:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=unknown:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=Core-Managed:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a:prev=",
        ] {
            assert!(
                attach_dispatch_payload(invalid).is_err(),
                "online attach must require exact core-managed authority: {invalid:?}"
            );
        }
    }

    #[test]
    fn storage_attachment_identity_resolution_fails_closed() {
        let online =
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-managed:prev=";
        let offline = "vm=vm-a:prev=";

        assert_eq!(resolve(None, None, None, None, None).unwrap(), "vol-a");
        assert_eq!(
            resolve(
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(offline)
            )
            .unwrap(),
            "vol-a"
        );
        assert_eq!(
            resolve(
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(online)
            )
            .unwrap(),
            "disk-a"
        );
        assert_eq!(
            resolve(
                Some("disk-a"),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(online)
            )
            .unwrap(),
            "disk-a"
        );

        for (durable, op, ty, resource, corr) in [
            (Some("disk-a"), None, None, None, None),
            (Some("../disk"), None, None, None, None),
            (
                Some(" disk-a "),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(online),
            ),
            (
                Some("vol-a"),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(online),
            ),
            (
                Some("disk-b"),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(online),
            ),
            (
                Some("disk-a"),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some(offline),
            ),
            (
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-a:attach-online=true;attach-authority=core-managed:prev="),
            ),
            (None, Some("op-a"), None, None, None),
            (
                None,
                Some("op-a"),
                Some("DetachVolume"),
                Some("vol-a"),
                Some(offline),
            ),
            (
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-b"),
                Some(offline),
            ),
            (
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-b:prev="),
            ),
            (
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=legacy:prev="),
            ),
            (
                Some("disk-a"),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=legacy:prev="),
            ),
            (
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-native:prev="),
            ),
            (
                Some("disk-a"),
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=unknown:prev="),
            ),
            (
                None,
                Some("op-a"),
                Some("AttachVolume"),
                Some("vol-a"),
                Some("vm=vm-a:attach-online=true;attachment_id=disk-a:prev="),
            ),
        ] {
            assert!(
                resolve(durable, op, ty, resource, corr).is_err(),
                "must fail closed for durable={durable:?} op={op:?} type={ty:?} resource={resource:?} corr={corr:?}"
            );
        }
    }
}

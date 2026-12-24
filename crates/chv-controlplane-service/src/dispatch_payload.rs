//! #935: shared dispatch-payload shapes for `ResizeVolume`, `RebootVm`, and
//! `CoredumpVm`.
//!
//! The accept path writes the request parameter into
//! `operations.correlation_id`; the same parameter is the last segment of the
//! idempotency key so two different requests never share a dedupe key.
//! Pre-fix rows kept the parameter only in `idempotency_key`, so the
//! dispatcher recovers it from the key's last `:`-separated segment when the
//! column is NULL.
//!
//! Keep these strings byte-for-byte stable: they are part of the dedupe
//! identity of already-journaled operations.

pub(crate) const RESIZE_SIZE_PREFIX: &str = "size=";
pub(crate) const REBOOT_FORCE_PREFIX: &str = "force=";
pub(crate) const COREDUMP_DESTINATION_PREFIX: &str = "destination=";

/// The accept discriminator for a `ResizeVolume` request.
pub(crate) fn resize_size_discriminator(bytes: u64) -> String {
    format!("{RESIZE_SIZE_PREFIX}{bytes}")
}

/// Row 16 / B3 / ADR-053 O2a: decoded `ResizeVolume` dispatch payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResizeDispatchPayload<'a> {
    pub size: u64,
    pub authority: Option<&'a str>,
    pub attached_vm_id: Option<&'a str>,
    pub online: bool,
    pub attachment_id: Option<&'a str>,
}

/// Row 16 / B3 / ADR-053 O2a: decode a `ResizeVolume` dispatch payload.
///
/// Legacy payloads stay exactly `size=<bytes>`. Core payloads append
/// `;volume-resize-authority=<authority>`, then optionally the B3
/// `;attached_vm_id=<vm_id>` marker. An online payload appends the strict
/// pair `;online=true;attachment_id=<safe_id>` after the attached marker.
/// Malformed or partial online markers fail closed (return `None`).
pub(crate) fn resize_dispatch_payload(value: &str) -> Option<ResizeDispatchPayload<'_>> {
    const ATTACHED_PREFIX: &str = "attached_vm_id=";
    const ONLINE_MARKER: &str = "online=true";
    const ATTACHMENT_PREFIX: &str = "attachment_id=";
    let rest = value.strip_prefix(RESIZE_SIZE_PREFIX)?;
    let mut parts = rest.split(';');
    let size = parts.next()?;
    let bytes = size.parse::<u64>().ok()?;
    let mut authority = None;
    let mut attached = None;
    let mut online = false;
    let mut attachment = None;
    if let Some(marker) = parts.next() {
        let parsed = marker.strip_prefix(chv_controlplane_store::VOLUME_RESIZE_AUTHORITY_PREFIX)?;
        if parsed.is_empty() {
            return None;
        }
        authority = Some(parsed);
        if let Some(marker) = parts.next() {
            let parsed = marker.strip_prefix(ATTACHED_PREFIX)?;
            if parsed.is_empty() || !chv_common::is_safe_id(parsed) {
                return None;
            }
            attached = Some(parsed);
            if let Some(marker) = parts.next() {
                if marker != ONLINE_MARKER {
                    return None;
                }
                online = true;
                let marker = parts.next()?;
                let parsed = marker.strip_prefix(ATTACHMENT_PREFIX)?;
                if parsed.is_empty() || !chv_common::is_safe_id(parsed) {
                    return None;
                }
                attachment = Some(parsed);
            }
        }
    }
    if parts.next().is_some() {
        return None;
    }
    if online != attachment.is_some() {
        return None;
    }
    Some(ResizeDispatchPayload {
        size: bytes,
        authority,
        attached_vm_id: attached,
        online,
        attachment_id: attachment,
    })
}

/// ADR-053 O2b: decoded `AttachVolume` dispatch correlation payload.
///
/// Legacy stopped/next-boot rows keep exactly `vm=<vm_id>:prev=<prev_vm_id>`.
/// Online rows insert a strict marker segment between the VM and `prev`
/// segments:
/// `vm=<vm_id>:attach-online=true;attachment_id=<id>;attach-authority=core-managed:prev=<prev>`.
/// Keeping the marker in its own `:` segment preserves the existing `prev=`
/// topology-revert parser byte-for-byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttachDispatchPayload<'a> {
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
pub(crate) fn attach_dispatch_payload(value: &str) -> Result<AttachDispatchPayload<'_>, ()> {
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

/// Row 16: decode the size and optional authority marker, ignoring the B3
/// attached marker for callers that only classify authority.
pub(crate) fn resize_payload_size_and_authority(value: &str) -> Option<(u64, Option<&str>)> {
    let payload = resize_dispatch_payload(value)?;
    Some((payload.size, payload.authority))
}

/// The accept discriminator for a `RebootVm` request.
pub(crate) fn reboot_force_discriminator(force: bool) -> String {
    format!("{REBOOT_FORCE_PREFIX}{force}")
}

/// The accept discriminator for a `CoredumpVm` request. The idempotency key
/// carries the prefix; the dispatch payload (`correlation_id`) carries the
/// bare path.
pub(crate) fn coredump_destination_discriminator(destination: &str) -> String {
    format!("{COREDUMP_DESTINATION_PREFIX}{destination}")
}

/// The last `:`-separated segment of the idempotency key.
///
/// This is right for the fixed-shape `size=`/`force=` tokens. A caller-supplied
/// `meta.operation_id` produces `request:<id>`, which does not carry a payload
/// discriminator. Callers parse the expected prefix and fail closed when it is
/// absent instead of dispatching a default value.
pub(crate) fn idempotency_discriminator(idempotency_key: &str) -> &str {
    idempotency_key.rsplit(':').next().unwrap_or("")
}

/// Recover a pre-fix coredump destination from the exact generated key prefix.
///
/// The key must be the shape the accept writes from stable row identity:
/// `<Type>:<node>:<resource>:<generation>:destination=<path>`. Building that
/// prefix from the claimed row (and stripping it) keeps a path with colons
/// intact while refusing to scan the raw key: a resource id containing
/// `:destination=`, or any `request:<caller-id>` key, must never yield a
/// destination.
pub(crate) fn coredump_destination_from_key<'a>(
    operation_type: &str,
    node_id: &str,
    resource_id: &str,
    desired_generation: i64,
    idempotency_key: &'a str,
) -> Option<&'a str> {
    let prefix = format!(
        "{operation_type}:{node_id}:{resource_id}:{desired_generation}:{COREDUMP_DESTINATION_PREFIX}"
    );
    idempotency_key.strip_prefix(&prefix)
}

/// A coredump destination is a bare absolute filesystem path; the agent
/// builds `file://{destination}` from it, so a relative path is invalid.
pub(crate) fn is_absolute_coredump_destination(destination: &str) -> bool {
    std::path::Path::new(destination).is_absolute()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_dispatch_payload_preserves_offline_and_parses_strict_online_shape() {
        for offline in ["vm=vm-a", "vm=vm-a:prev=", "vm=vm-a:prev=vm-b"] {
            let parsed = attach_dispatch_payload(offline).expect("legacy offline attach payload");
            assert_eq!(parsed.vm_id, "vm-a");
            assert!(!parsed.online);
            assert_eq!(parsed.attachment_id, None);
            assert_eq!(parsed.authority, None);
        }
        let online = attach_dispatch_payload(
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-managed:prev=vm-b",
        )
        .expect("online attach payload");
        assert_eq!(online.vm_id, "vm-a");
        assert!(online.online);
        assert_eq!(online.attachment_id, Some("disk-a"));
        assert_eq!(online.authority, Some("core-managed"));
        let online_no_prev = attach_dispatch_payload(
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-managed:prev=",
        )
        .expect("online attach payload with empty prev");
        assert_eq!(online_no_prev.vm_id, "vm-a");
        assert!(online_no_prev.online);
    }

    #[test]
    fn attach_dispatch_payload_rejects_malformed_and_partial_online_markers() {
        let malformed = [
            "",
            "vm=",
            "other=vm-a",
            "vm=vm-a:attach-online=true",
            "vm=vm-a:attach-online=false;attachment_id=disk-a;attach-authority=core-managed:prev=",
            "vm=vm-a:attach-online=true;attachment_id=;attach-authority=core-managed:prev=",
            "vm=vm-a:attach-online=true;attachment_id=../disk;attach-authority=core-managed:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a:prev=",
            "vm=vm-a:attachment_id=disk-a:prev=",
            "vm=vm-a:attach-authority=core-managed:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-managed;extra=1:prev=",
            "vm=vm-a:attach-online=true;attachment_id=disk-a;attach-authority=core-managed:attach-online=true;attachment_id=disk-b;attach-authority=core-managed",
        ];
        for value in malformed {
            assert!(
                attach_dispatch_payload(value).is_err(),
                "malformed/partial attach payload must fail closed: {value:?}"
            );
        }
    }

    #[test]
    fn resize_dispatch_payload_preserves_legacy_offline_and_online_shapes() {
        let legacy = resize_dispatch_payload("size=2048").expect("legacy payload");
        assert_eq!(legacy.size, 2048);
        assert_eq!(legacy.authority, None);
        assert_eq!(legacy.attached_vm_id, None);
        assert!(!legacy.online);
        assert_eq!(legacy.attachment_id, None);
        assert_eq!(
            resize_payload_size_and_authority("size=2048"),
            Some((2048, None))
        );

        let core_detached =
            resize_dispatch_payload("size=2048;volume-resize-authority=core-managed")
                .expect("core detached payload");
        assert_eq!(core_detached.size, 2048);
        assert_eq!(core_detached.authority, Some("core-managed"));
        assert_eq!(core_detached.attached_vm_id, None);
        assert!(!core_detached.online);
        assert_eq!(core_detached.attachment_id, None);

        let attached_offline = resize_dispatch_payload(
            "size=4096;volume-resize-authority=core-managed;attached_vm_id=vm-a",
        )
        .expect("attached offline payload");
        assert_eq!(attached_offline.size, 4096);
        assert_eq!(attached_offline.authority, Some("core-managed"));
        assert_eq!(attached_offline.attached_vm_id, Some("vm-a"));
        assert!(!attached_offline.online);
        assert_eq!(attached_offline.attachment_id, None);

        let online = resize_dispatch_payload(
            "size=8192;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=disk-a",
        )
        .expect("online payload");
        assert_eq!(online.size, 8192);
        assert_eq!(online.authority, Some("core-managed"));
        assert_eq!(online.attached_vm_id, Some("vm-a"));
        assert!(online.online);
        assert_eq!(online.attachment_id, Some("disk-a"));
        assert_eq!(
            resize_payload_size_and_authority(
                "size=8192;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=disk-a"
            ),
            Some((8192, Some("core-managed")))
        );
    }

    #[test]
    fn resize_dispatch_payload_rejects_malformed_and_partial_online_markers() {
        let malformed = [
            "",
            "2048",
            "size=",
            "size=abc",
            "size=2048;unknown=marker",
            "size=2048;volume-resize-authority=",
            "size=2048;volume-resize-authority=core-managed;",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=../vm",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;foo=bar",
            "size=2048;volume-resize-authority=core-managed;onlin=true;attachment_id=disk-a",
            "size=2048;volume-resize-authority=core-managed;online=true;attachment_id=disk-a",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=../disk",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=false;attachment_id=disk-a",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;online=true;attachment_id=disk-a;extra=1",
            "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-a;attachment_id=disk-a",
        ];
        for value in malformed {
            assert!(
                resize_dispatch_payload(value).is_none(),
                "malformed/partial payload must fail closed: {value:?}"
            );
            assert!(
                resize_payload_size_and_authority(value).is_none(),
                "authority classifier must fail closed: {value:?}"
            );
        }
    }
}

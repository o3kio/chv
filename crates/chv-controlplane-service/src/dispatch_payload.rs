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

/// Row 16: decode a `ResizeVolume` dispatch payload, tolerating the optional
/// `;volume-resize-authority=<legacy|core-managed>` marker appended after the
/// historical `size=<bytes>` token. Legacy bytes stay exact `size=<bytes>`.
pub(crate) fn resize_payload_size_and_authority(value: &str) -> Option<(u64, Option<&str>)> {
    let rest = value.strip_prefix(RESIZE_SIZE_PREFIX)?;
    let (size, authority) = match rest.split_once(';') {
        None => (rest, None),
        Some((size, marker)) => {
            let authority =
                marker.strip_prefix(chv_controlplane_store::VOLUME_RESIZE_AUTHORITY_PREFIX)?;
            if authority.contains(';') || authority.is_empty() {
                return None;
            }
            (size, Some(authority))
        }
    };
    let bytes = size.parse::<u64>().ok()?;
    Some((bytes, authority))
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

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

/// Recover a pre-fix coredump destination from the idempotency key.
///
/// The path is everything after the first `:destination=` delimiter, not just
/// the last `:`-separated segment: a real destination may contain colons (for
/// example `/var/lib/chv/core:vm:1`), and last-segment parsing would recover
/// only `1`. The accept key shape is
/// `<Type>:<node>:<resource>:<generation>:destination=<path>`, and the type
/// prefix cannot contain `:destination=`.
pub(crate) fn coredump_destination_from_key(idempotency_key: &str) -> Option<&str> {
    idempotency_key
        .split_once(":destination=")
        .map(|(_, destination)| destination)
}

/// A coredump destination is a bare absolute filesystem path; the agent
/// builds `file://{destination}` from it, so a relative path is invalid.
pub(crate) fn is_absolute_coredump_destination(destination: &str) -> bool {
    std::path::Path::new(destination).is_absolute()
}

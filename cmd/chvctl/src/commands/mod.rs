pub mod auth;
pub mod health;
pub mod image;
pub mod migrate;
pub mod network;
pub mod node;
pub mod task;
pub mod user;
pub mod vm;
pub mod volume;

use std::time::{Duration, Instant};

use crate::client::CliError;

/// Issue #656: live/concurrent-write migration is not supported until
/// #394 is proven. Both `vm migrate` and `migrate start` fail closed
/// client-side rather than sending `pause_first=false`; never coerce it
/// to true, which would claim a stop-the-world pause the operator did
/// not request.
pub(crate) fn require_pause_first(pause_first: bool) -> Result<(), CliError> {
    if pause_first {
        Ok(())
    } else {
        Err(CliError::Usage(
            "live/concurrent-write migration is not supported until #394 is proven; \
             pass --pause-first to run a stop-the-world migration"
                .to_string(),
        ))
    }
}

/// Issue #1247: validate optional advanced CHV v53 migration send tuning with
/// the shared CHV rules before any HTTP request. `None` means omitted and is
/// valid (downstream applies the CHV-owned defaults); `Some(0)` is refused.
pub(crate) fn validate_migration_tuning(
    downtime_ms: Option<u64>,
    timeout_s: Option<u64>,
) -> Result<(), CliError> {
    chv_common::migration_tuning::MigrationSendOptions::resolve_optional(
        downtime_ms,
        timeout_s,
        None,
        None,
    )
    .map(|_| ())
    .map_err(|error| CliError::Usage(format!("invalid migration tuning: {error}")))
}

/// Compute a bounded-wait deadline without risking an `Instant` overflow
/// panic. An out-of-range `--timeout` is a local usage error; callers that
/// must not send requests for it validate before any POST.
pub(crate) fn timeout_deadline(timeout_secs: u64) -> Result<Instant, CliError> {
    Instant::now()
        .checked_add(Duration::from_secs(timeout_secs))
        .ok_or_else(|| {
            CliError::Usage(format!(
                "--timeout {timeout_secs} seconds is out of range on this platform"
            ))
        })
}

/// Convert a GiB-valued `--size` flag into bytes, mirroring the BFF's
/// 1..=64-TiB capacity bound. Shared by `vm disk add` and `volume resize`.
pub(crate) fn parse_size_gib(size_gib: i64, flag: &str) -> Result<i64, CliError> {
    const MAX_VOLUME_SIZE_GB: i64 =
        chv_hypervisor_api::resources::MAX_VOLUME_BYTES / 1024 / 1024 / 1024;
    if size_gib <= 0 || size_gib > MAX_VOLUME_SIZE_GB {
        return Err(CliError::Parse(format!(
            "invalid {flag} {size_gib}: must be between 1 and {MAX_VOLUME_SIZE_GB} GiB (64 TiB)"
        )));
    }
    size_gib
        .checked_mul(1024 * 1024 * 1024)
        .ok_or_else(|| CliError::Parse(format!("invalid {flag} {size_gib}: capacity overflows")))
}

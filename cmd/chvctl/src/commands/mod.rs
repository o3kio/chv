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

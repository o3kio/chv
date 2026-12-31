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

use serde_json::Value;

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

/// #1203: validate the explicit online-resize carrier flags before any request.
/// Offline resize keeps its existing contract (`online: false`,
/// `attachment_id: None`); an online request requires both `--online` and a
/// safe non-empty `--attachment-id` distinct from the volume id.
pub(crate) fn validate_online_resize_flags(
    volume_id: &str,
    online: bool,
    attachment_id: Option<&str>,
) -> Result<Option<String>, CliError> {
    let trimmed_attachment = attachment_id.map(str::trim);
    match (online, trimmed_attachment) {
        (false, None) => Ok(None),
        (false, Some(_)) => Err(CliError::Usage(
            "--attachment-id requires --online; offline resize keeps the existing contract and sends no attachment identity"
                .to_string(),
        )),
        (true, None) => Err(CliError::Usage(
            "--online requires --attachment-id naming the durable attachment identity (it is never derived from the volume id)"
                .to_string(),
        )),
        (true, Some("")) => Err(CliError::Parse(
            "invalid --attachment-id: must be a non-empty safe ASCII identifier".to_string(),
        )),
        (true, Some(id)) => {
            if !chv_common::is_safe_id(id) {
                return Err(CliError::Parse(format!(
                    "invalid --attachment-id {id:?}: must be a safe ASCII identifier (letters, digits, '.', '_', '-'; max 128 characters; no '.', '..', or ':')"
                )));
            }
            if id == volume_id.trim() {
                return Err(CliError::Parse(format!(
                    "invalid --attachment-id {id:?}: online resize requires a durable attachment_id distinct from the volume id"
                )));
            }
            Ok(Some(id.to_string()))
        }
    }
}

fn online_resize_refusal(gate: &Value, fallback: String) -> CliError {
    let reason = gate
        .get("refusal_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty());
    CliError::Usage(reason.map(str::to_string).unwrap_or(fallback))
}

/// #1203: fail closed locally unless the durable `online_resize_gate` read
/// projection proves the capability, authority, scope, strict Running VM,
/// absent pending marker, and matching durable attachment identity. Server
/// admission remains authoritative and its typed refusals are preserved
/// verbatim (this preflight never rewrites a server refusal response).
pub(crate) fn verify_online_resize_gate(
    summary: &Value,
    volume_id: &str,
    attachment_id: &str,
) -> Result<(), CliError> {
    let gate = summary
        .get("online_resize_gate")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            CliError::Usage(format!(
                "online resize is unavailable for volume {volume_id}: server did not report durable online_resize_gate evidence"
            ))
        })?;
    if gate.get("capability").and_then(Value::as_bool) != Some(true) {
        return Err(online_resize_refusal(
            gate,
            format!(
                "online resize is unavailable for volume {volume_id}: owning node does not durably advertise the online-volume-resize capability"
            ),
        ));
    }
    let pending_marker = gate.get("pending_resize").and_then(Value::as_bool) == Some(true)
        || summary
            .get("resize_operation_id")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
        || summary
            .get("resize_to_bytes")
            .is_some_and(|value| !value.is_null());
    if pending_marker {
        return Err(online_resize_refusal(
            gate,
            format!(
                "volume {volume_id} already has a pending resize operation; wait for that task to finish and inspect partial/device-pending state before retrying"
            ),
        ));
    }
    let supported = gate.get("core_managed_authority").and_then(Value::as_bool) == Some(true)
        && gate.get("scope_eligible").and_then(Value::as_bool) == Some(true)
        && gate.get("vm_running").and_then(Value::as_bool) == Some(true)
        && gate.get("supported").and_then(Value::as_bool) == Some(true);
    if !supported {
        return Err(online_resize_refusal(
            gate,
            format!(
                "online resize is not eligible for volume {volume_id}: node authority, capability, VM state, or volume scope is not qualified"
            ),
        ));
    }
    let resolved = summary
        .get("attachment_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CliError::Usage(format!(
                "volume {volume_id} online resize gate did not resolve a durable attachment_id; refusing before mutation"
            ))
        })?;
    if !chv_common::is_safe_id(resolved) || resolved == volume_id.trim() {
        return Err(CliError::Usage(format!(
            "volume {volume_id} online resize gate resolved an unsafe or volume-derived durable attachment identity; refusing before mutation"
        )));
    }
    if resolved != attachment_id {
        return Err(CliError::Usage(format!(
            "volume {volume_id} durable attachment_id {resolved:?} does not match --attachment-id {attachment_id:?}; inspect the volume gate before retrying"
        )));
    }
    Ok(())
}

pub(crate) const ONLINE_RESIZE_ACCEPTED_NOTE: &str = "Note: online resize is accepted, not completed. Backing storage may grow before the guest device resize completes; the guest does not see the new capacity until the device resize succeeds, the guest may need to rescan the disk, and expanding the guest filesystem remains the operator's job.";

use clap::Subcommand;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use crate::client::{BffClient, CliError};
use crate::output::{self, OutputFormat};

/// Terminal operation statuses (`chv-controlplane-types` `OperationStatus`
/// — capitalized `Succeeded`, never the old lowercase `completed`).
/// `watch` stops on these; `Succeeded` is the only success, every other
/// terminal status exits non-zero (#372 DP6).
pub(crate) const TERMINAL_STATUSES: [&str; 6] = [
    "Succeeded",
    "Failed",
    "Cancelled",
    "Rejected",
    "Stale",
    "Conflict",
];

/// The recorded terminal-failure cause of an operation row (#502): the
/// BFF's task-carrying responses surface the journaled
/// `error_code`/`error_message` pair (the #498/#500 fast-fail columns
/// — `UNSUPPORTED_BY_AGENT`, `DISPATCH_FAILED`, `AGENT_REJECTED`,
/// `MIGRATION_FAILED`, … plus the agents' verbatim refusal text).
/// NULL until a failure records them; never fabricated here — a
/// terminal op with no recorded cause renders no cause line at all.
pub fn failure_cause(detail: &serde_json::Value) -> Option<String> {
    let code = detail
        .get("error_code")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());
    let message = detail
        .get("error_message")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty());
    match (code, message) {
        (Some(code), Some(message)) => Some(format!("{code} — {message}")),
        (Some(code), None) => Some(code.to_string()),
        (None, Some(message)) => Some(message.to_string()),
        (None, None) => None,
    }
}

/// The control-plane's typed partial outcome for an online volume resize:
/// backing storage is durably grown but the live device resize has not yet
/// succeeded. It is never terminal success; the operation stays non-terminal
/// (`RetryPending`) for idempotent same-operation retry, so `--wait` must not
/// present a timeout or terminal failure as plain success or plain no-effect.
pub(crate) const PARTIAL_ONLINE_RESIZE_ERROR_CODE: &str = "RESIZE_STORAGE_GROWN_DEVICE_PENDING";

pub(crate) fn is_partial_online_resize(detail: &Value) -> bool {
    detail
        .get("error_code")
        .and_then(Value::as_str)
        .map(str::trim)
        == Some(PARTIAL_ONLINE_RESIZE_ERROR_CODE)
}

/// Truthful operator notice for a partial online-resize outcome, including
/// the journaled cause when present. Distinct from both success and a
/// no-effect failure: storage is grown, the guest device resize is pending.
pub(crate) fn partial_online_resize_notice(detail: &Value) -> Option<String> {
    if !is_partial_online_resize(detail) {
        return None;
    }
    let cause =
        failure_cause(detail).unwrap_or_else(|| PARTIAL_ONLINE_RESIZE_ERROR_CODE.to_string());
    Some(format!(
        "online resize is partially applied ({cause}): backing storage is grown but the guest \
         device resize is pending; this is not success. Inspect the volume/task and retry the \
         same operation only after confirming the pending state"
    ))
}

fn timed_out_error(task_id: &str, timeout: u64, status: &str, detail: &Value) -> CliError {
    if let Some(notice) = partial_online_resize_notice(detail) {
        return CliError::Task(format!(
            "watch timed out after {timeout}s (task {task_id} still {status}): {notice}"
        ));
    }
    if status == "RetryPending" {
        let cause = failure_cause(detail)
            .map(|cause| format!("; cause: {cause}"))
            .unwrap_or_default();
        return CliError::Task(format!(
            "watch timed out after {timeout}s (task {task_id} still RetryPending; not success{cause})"
        ));
    }
    CliError::Task(format!(
        "watch timed out after {timeout}s (task {task_id} still {status})"
    ))
}

/// Terminal outcome of a watched task. The caller decides how to render the
/// full detail (a plain `task watch` prints it verbatim; a mutating command
/// with `--wait` prints a combined `{accepted, status}` document).
pub(crate) enum TaskWait {
    Succeeded(serde_json::Value),
    Failed {
        error: CliError,
        detail: serde_json::Value,
    },
    TimedOut {
        error: CliError,
        detail: serde_json::Value,
    },
}

/// Poll `POST /v1/tasks/get` until `task_id` reaches a terminal status or the
/// caller-computed `deadline` passes. Progress and failure-cause lines go
/// through `print_status`, so they stay on stderr with `--output json|yaml`.
pub(crate) async fn wait_for_task(
    client: &BffClient,
    task_id: &str,
    timeout: u64,
    deadline: Instant,
    format: &OutputFormat,
) -> Result<TaskWait, CliError> {
    output::print_status(format, format!("Watching task {task_id}..."));
    let mut last_detail = Value::Null;
    let mut first_poll = true;
    loop {
        // Check the deadline before issuing any poll after the immediate
        // first poll (which is retained for `--timeout 0`). This keeps a
        // late poll from accepting a terminal status after the deadline.
        if !first_poll && Instant::now() >= deadline {
            let status = last_detail
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Ok(TaskWait::TimedOut {
                error: timed_out_error(task_id, timeout, status, &last_detail),
                detail: last_detail,
            });
        }
        let resp = client
            .post("/v1/tasks/get", &json!({ "task_id": task_id }))
            .await?;
        let detail = resp
            .get("detail")
            .cloned()
            .ok_or_else(|| CliError::Parse("unexpected /v1/tasks/get shape".into()))?;
        let status = detail
            .get("status")
            .and_then(|s| s.as_str())
            .unwrap_or("unknown")
            .to_string();

        output::print_status(format, format!("  Status: {status}"));

        if status == "Succeeded" {
            return Ok(TaskWait::Succeeded(detail));
        }
        if TERMINAL_STATUSES.contains(&status.as_str()) {
            if let Some(cause) = failure_cause(&detail) {
                output::print_status(format, format!("  Cause: {cause}"));
            }
            let error = match partial_online_resize_notice(&detail) {
                Some(notice) => CliError::Task(format!(
                    "task {task_id} reached terminal status {status}: {notice}"
                )),
                None => CliError::Task(format!("task {task_id} reached terminal status {status}")),
            };
            return Ok(TaskWait::Failed { error, detail });
        }
        if let Some(notice) = partial_online_resize_notice(&detail) {
            output::print_status(format, format!("  Partial outcome: {notice}"));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(TaskWait::TimedOut {
                error: timed_out_error(task_id, timeout, &status, &detail),
                detail,
            });
        }
        last_detail = detail;
        first_poll = false;
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(remaining.min(Duration::from_secs(2))).await;
    }
}

/// Finish a task-carrying mutation with consistent `--wait` semantics.
///
/// Without `--wait`, print the raw acceptance response and never claim the
/// work completed. With `--wait`, poll the accepted `task_id` and emit one
/// combined `{ "accepted": <response>, "status": <task detail> }` document
/// (including before the non-zero exit on terminal failure).
pub(crate) async fn finish_task_command(
    client: &BffClient,
    resp: serde_json::Value,
    wait: bool,
    timeout: u64,
    deadline: Option<Instant>,
    format: &OutputFormat,
) -> Result<(), CliError> {
    if !wait {
        output::print_value(&resp, format)?;
        return Ok(());
    }
    let deadline = deadline.ok_or_else(|| {
        CliError::Usage("internal error: --wait deadline was not computed".into())
    })?;
    let task_id = resp
        .get("task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| CliError::Parse("accepted response did not include task_id".into()))?;
    let combined = |detail: &serde_json::Value| json!({ "accepted": &resp, "status": detail });
    match wait_for_task(client, task_id, timeout, deadline, format).await? {
        TaskWait::Succeeded(detail) => output::print_value(&combined(&detail), format),
        TaskWait::Failed { error, detail } => {
            output::print_value(&combined(&detail), format)?;
            Err(error)
        }
        TaskWait::TimedOut { error, detail } => {
            output::print_value(&combined(&detail), format)?;
            Err(error)
        }
    }
}

#[derive(Subcommand)]
pub enum TaskCommands {
    /// List all tasks/operations
    List,
    /// Watch a task until it reaches a terminal status
    Watch {
        /// Task identifier
        task_id: String,
        /// Give up after this many seconds (default 900 = 15 minutes)
        /// so a stuck task cannot hang the CLI (#372 DP6)
        #[arg(long, default_value_t = 900)]
        timeout: u64,
    },
}

pub async fn execute(
    client: &BffClient,
    command: TaskCommands,
    format: &OutputFormat,
) -> Result<(), CliError> {
    match command {
        TaskCommands::List => {
            let resp = client.post("/v1/tasks", &json!({})).await?;
            let items = resp
                .get("items")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            // Columns are the keys the BFF actually serves (#372 DP10):
            // the old `type`/`created_at` were phantom columns — the
            // handler serves `operation` and `started_unix_ms`.
            output::print_list(
                &items,
                &[
                    "task_id",
                    "status",
                    "operation",
                    "resource_id",
                    "started_unix_ms",
                ],
                format,
            )?;
        }
        TaskCommands::Watch { task_id, timeout } => {
            let deadline = super::timeout_deadline(timeout)?;
            // Single-task get route (#372 DP6): the old code polled
            // POST /v1/tasks with a `task_id` key the list handler
            // silently ignored — the response had no top-level
            // `status`, so the loop printed `Status: unknown`
            // forever. A task id that does not exist now surfaces
            // the route's 404 immediately instead of hanging.
            match wait_for_task(client, &task_id, timeout, deadline, format).await? {
                TaskWait::Succeeded(detail) => {
                    output::print_value(&detail, format)?;
                }
                TaskWait::Failed { error, detail } | TaskWait::TimedOut { error, detail } => {
                    // #502: surface WHY the task failed terminally —
                    // the journaled code plus the agents' verbatim
                    // refusal text, printed before the full detail and
                    // the non-zero exit (which is unchanged). Timeout
                    // carries the last observed detail.
                    output::print_value(&detail, format)?;
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

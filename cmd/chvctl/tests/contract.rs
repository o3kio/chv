#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test code"
)]

//! #372 contract-test harness — chvctl's real request path against the
//! real BFF router (design §4 Option B, adopted 2026-10-06 §5.1 DP1;
//! PR 1 of the #372 decomposition).
//!
//! Root cause this harness kills (issue #372): chvctl builds request
//! bodies inline in each command handler and the BFF reads them with
//! ad-hoc `payload.get(...)` extraction — nothing shares or pins the
//! vocabulary, so a renamed field or route on either side keeps
//! compiling and the failure surfaces only at runtime (400 / 404 / a
//! silent drop / a hang). No test anywhere drove chvctl's own
//! request-building code; these rows do.
//!
//! Architecture:
//! - `AppState` is built exactly like the BFF's own integration suite
//!   (in-memory SQLite + `run_migrations` + a recording
//!   `MutationService` stub — the `tests/volume_snapshot_clone.rs`
//!   pattern, same shape in 21 BFF test files).
//! - The server is the control plane's
//!   `admin_router(state, metrics, webui)` (the Web UI stays disabled —
//!   the `[webui]` fail-closed default; these rows drive the API
//!   surface only), NOT the plain `bff_router`: admin_router merges
//!   bff_router and
//!   additionally mounts `/admin/migrations/{id}/cancel`
//!   (`chv-controlplane-service/src/api/router.rs`), the route the
//!   repointed `migrate cancel` row (design §2.3/DP4) needs — a
//!   bff_router-only listener would 404 that row even post-fix. It
//!   reuses the same `AppState`, `admin_middleware` accepts the seeded
//!   BFF JWTs, and constructing it needs a `SharedConvergenceMetrics`
//!   (a default `convergence_metrics::new_shared()` instance suffices).
//! - The listener is a real ephemeral TCP socket
//!   (`TcpListener::bind("127.0.0.1:0")` + `axum::serve`) because
//!   chvctl's `BffClient` is a reqwest wrapper — the operator's actual
//!   wire path, including method, path, headers, and body.
//! - Each row invokes `commands::<group>::execute(&client, args,
//!   &format)` — the operator's actual command code.
//!
//! Per-row assertions (design §4 step 4):
//! - the HTTP status is not 404/405 (route + method exist) and not a
//!   `missing <field>` 400 (field names accepted) — implied by the
//!   command returning `Ok(())` for green rows;
//! - `RecordingMutations` received the expected method:args where a
//!   mutation is forwarded;
//! - every display column chvctl prints exists in a response item
//!   (kills the §2.7(a) display-drift class). The column lists below
//!   deliberately duplicate the `print_list` literals in
//!   `cmd/chvctl/src/commands/*.rs` — that duplication IS the pin: if
//!   either chvctl's columns or the BFF's response shape drift, the row
//!   fails.
//!
//! Row taxonomy (design §2 is the authority):
//! - GREEN rows: the command's route, method, field names, mutation
//!   forwarding, and display columns all match the BFF.
//! - PINNED-BROKEN rows: known drift, pinned as it behaves TODAY with a
//!   TODO referencing the design §2 section and the PR that flips the
//!   row. The harness must pass at main — red-where-known means
//!   asserting the current broken behavior, not failing. After PR 4
//!   there are NONE left: every row in this file is green (49 rows),
//!   which is the campaign's terminal state — any future drift fails
//!   the suite outright instead of needing a new pin.
//!
//! PR 2 (the #372 live-path fixes) flipped the fixable red pins green
//! and added the DP9 rows:
//! - `user delete` now sends `user_id` (§2.1/DP2) — green, end-to-end;
//! - `task watch` polls the new `POST /v1/tasks/get` (§2.5/DP6) and the
//!   row asserts COMPLETION of a seeded terminal task;
//! - `network create --vlan` — E03 (#517) re-adds the flag as the real
//!   access-mode implementation; the row pins that it parses and its values
//!   round-trip through the BFF;
//! - the four display-drift rows (§2.7(a)/DP10) assert the corrected
//!   columns PRESENT;
//! - new DP9 rows pin `vm create --node/--storage-class/
//!   --disk-size-gb/--cloud-init` (green on a local-reporting node, and
//!   the unoffered-class 400 with zero journaled rows).
//!
//! PR 3 (landed, #520 — the #372 dead-group removals) removed the
//! `storage` and `backup` command groups (design §2.2/DP3 and §2.4/DP5):
//! every subcommand 404'd on routes that do not exist, and the removals
//! are CLI-surface only — the BFF's `/v1/backups/*` routes stay (the
//! UI's backup catalog page calls them), and the BackupWorker
//! scaffold is untouched CP machinery. The BFF's `/v1/storage-pools`
//! routes were later removed with the whole phantom catalog (#514:
//! the table was connected to no provisioning, and the UI's storage
//! page had been an unreachable redirect to /volumes since long
//! before #372 (d6836446, 2026-04-17)). Their 6 rows (storage ×4,
//! backup ×2) left this file with the groups; `chvctl storage ...` / `chvctl backup ...` now fail at
//! argument parsing with "unrecognized subcommand" — truthful (design
//! residual risk 2).
//!
//! PR 4 (this change, the campaign's final PR) repointed the `migrate`
//! group (design §2.3/DP4 + DP4b) — the last four red pins, all green
//! now, zero pinned-broken rows remain:
//! - `migrate start` sends the vm-mutate migrate body
//!   (`POST /v1/vms/mutate`, `target_node_id` — the path `vm migrate`
//!   already drove; the old `POST /v1/migrations` route never existed);
//! - `migrate cancel` calls the CP admin-tier
//!   `POST /admin/migrations/{id}/cancel` (admin token; the harness has
//!   served `admin_router` for exactly this row since PR 1);
//! - `migrate status`/`list` read the new viewer-tier
//!   `GET /v1/migrations[/{id}]` routes (DP4b, pinned server-side by
//!   `crates/chv-webui-bff/tests/migrations_read_routes.rs`).
//!
//! The vm-mutate path is consumed unchanged; the admin router is
//! consumed with ONE registration fix this row forced (see the
//! `api/router.rs` comment): the cancel route was spelled
//! `/admin/migrations/{id}/cancel`, and axum 0.7's matchit has no brace
//! path-param syntax — the route registered a literal `{id}` segment
//! and could never match, so the pre-fix row 404'd against the CP's
//! own fallback. Now `:id`; the two new read routes are additive and
//! viewer-tier.
//!
//! #513 PR 3 (the volume-create CLI, DP9 of the adopted design) added
//! the `volume create` rows: a green create on a node whose inventory
//! reports `["local"]` (route, field names, and the journaled row
//! shapes — owner stamping, the bytes-denominated capacity, the
//! trimmed class, the 'data' kind, the standalone Pending desired
//! state, and the Accepted `CreateVolume` operation keyed
//! `create-volume-{volume_id}`), the unoffered-class 400 with zero
//! journaled rows, and the blank-node 400 (the server-side half of
//! the flag's clap-required-ness). The suite goes 39 → 42 rows, still
//! zero pinned-broken — an unpinned new command is the exact #372
//! failure mode DP9 exists to prevent.
//!
//! #502 (terminal-failure cause surfacing) added the
//! `task_watch_failure_cause_row` (42 → 43 rows): the BFF's
//! task-carrying responses gained the journaled
//! `error_code`/`error_message` pair (NULL until a failure records
//! them), `chvctl task watch` prints the cause of a terminally-failed
//! task, and the row pins both halves — the /v1/tasks/get detail
//! carries the seeded cause verbatim, and the watch command exits
//! non-zero on the terminal failure it now explains.
//!
//! #522 PR 3 (the volume-delete CLI, DP11 of the adopted design) added
//! the `volume delete` rows (43 → 46 rows, still zero pinned-broken):
//! a green delete on a seeded standalone `volume_kind = 'data'`
//! volume (the command's `{"volume_id"}` body against POST
//! /v1/volumes/delete, the journaled tombstone — `volume_desired_
//! state` flipped to 'Deleting' with the generation bump and the
//! owner stamped as `updated_by`, the `volumes` row retained (DP1),
//! and the Accepted `DeleteVolume` operation keyed
//! `delete-volume-{volume_id}` — plus the five-key response shape
//! pinned through the #406 idempotent re-post and the failed-task
//! story: the accepted task, flipped to a terminal failure with a
//! recorded cause, surfaces that cause through `task watch` and
//! exits non-zero, the #530 discipline), the attached-volume 400
//! (the loud detach-first message the CLI surfaces verbatim, zero
//! journaling), and the in-flight-operation 409 (the loud message
//! naming the in-flight operation id, zero journaling).
//!
//! #532 (the vm-import CLI) added the `vm import` rows (46 → 49
//! rows, still zero pinned-broken) — the first in-tree client for
//! `POST /v1/vms/import`, and therefore the first chvctl request on
//! the multipart arm of the CSRF gate (#531): a green import
//! end-to-end (the command's multipart request — the `name`/`file`
//! part names and the file content, pinned by the journaled rows and
//! the written disk — plus the non-empty `x-csrf-token` header the
//! gate requires, captured by a harness middleware on the command's
//! own wire path, the #386/#481 ownership stamping, and the response
//! shape pinned through a re-drive of the command's own client
//! method), the CSRF-gate rejection row (the same multipart request
//! WITHOUT the header — and with a blank one — is 403
//! `CSRF_REJECTED` with zero journaling, sent with a fully valid
//! operator JWT so the rejection is provably the CSRF layer), and
//! the non-qcow2 400 (the handler's magic check on the file part's
//! content, surfaced through the command's error path, zero
//! journaling). The harness's `AppState` gained a temp
//! `agent_runtime_dir` for these rows (the import handler writes the
//! uploaded image there; the JSON routes never touch it — the
//! `csrf_multipart_import.rs` pattern).
//!
//! #1001 (partial `vm resize`) added the cpu-only and memory-only rows
//! (49 → 51 rows): the command's payload may carry just one dimension, and
//! each row pins the payload key set (the omitted dimension is never
//! fabricated as `0`), the BFF's persisted row, the args-hashed operation key
//! derived from the RESOLVED pair, and a summary that names only the
//! dimension that moved. The harness now records each
//! `POST /v1/vms/resize` request/response pair for exactly that pin.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::Request;
use axum::middleware::{self, Next};
use chv_common::SystemClock;
use chv_controlplane_store::{
    AlertRepository, AlertRuleRepository, ApplyRunRepository, BackupRepository,
    DesiredStateRepository, DriftReportRepository, EventRepository, ImageRepository,
    NetworkRepository, NodeRepository, NotificationOutboxRepository, ObservedStateRepository,
    OperationRepository, TopologyRepository, BOOT_ORDER_ORDERING_CAPABILITY,
    ISO_MEDIA_ATTACH_CAPABILITY,
};
use chv_webui_bff::console::{
    BootLogRequest, BootLogResponse, ConsoleAttachRequest, ConsoleSession, ConsoleTransport,
};
use chv_webui_bff::mutations::{
    MutationService, ReclaimCloneTargetResponse, VmBootOrderRequest, VmIsoMediaAttachRequest,
    VmIsoMediaDetachRequest, VmNicAttachmentRequest,
};
use chv_webui_bff::{AppState, BffError};
use chvctl::client::{BffClient, CliError};
use chvctl::commands::{auth, health, image, migrate, network, node, task, user, vm, volume};
use chvctl::confirmation::Confirmation;
use chvctl::output::OutputFormat;
use clap::Parser as _;
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

// ---------------------------------------------------------------------------
// Harness console transport: in-process fake owning-agent boot-log path
// ---------------------------------------------------------------------------

const TEST_CONSOLE_SIGNING_KEY_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----\n\
MC4CAQAwBQYDK2VwBCIEIDjqRHI5R6Itt2l90bJz3pcTRtmRoMCjoYgrJJ01eXz+\n\
-----END PRIVATE KEY-----\n";

type ConsoleBootLogs = Arc<Mutex<std::collections::HashMap<String, String>>>;

struct HarnessConsoleTransport {
    logs: ConsoleBootLogs,
    requests: Arc<Mutex<Vec<BootLogRequest>>>,
}

#[async_trait]
impl ConsoleTransport for HarnessConsoleTransport {
    async fn attach_console(
        &self,
        _request: ConsoleAttachRequest,
    ) -> Result<ConsoleSession, BffError> {
        Err(BffError::ClusterApi {
            status: 503,
            code: "CONSOLE_ROUTE_UNAVAILABLE".into(),
            message: "contract harness has no interactive agent console".into(),
        })
    }

    async fn read_boot_log(&self, request: BootLogRequest) -> Result<BootLogResponse, BffError> {
        self.requests.lock().unwrap().push(request.clone());
        let content = self
            .logs
            .lock()
            .unwrap()
            .get(&request.vm_id)
            .cloned()
            .ok_or_else(|| BffError::ClusterApi {
                status: 404,
                code: "BOOT_LOG_NOT_FOUND".into(),
                message: "fake agent has no boot log for VM".into(),
            })?;
        Ok(BootLogResponse {
            vm_id: request.vm_id,
            lines: content.lines().count() as u64,
            content,
            truncated_bytes: false,
            truncated_lines: false,
            log_present: true,
        })
    }
}

// ---------------------------------------------------------------------------
// Recording mutation-service stub (the BFF test-suite pattern)
// ---------------------------------------------------------------------------

/// Records every mutation call as `method:arg:arg` for assertions.
#[derive(Default)]
struct RecordingMutations {
    calls: Mutex<Vec<String>>,
    /// Optional replacement for the default completed
    /// `volume_migration_status` fixture (failure/timeout wait tests).
    migration_status: Mutex<Option<Value>>,
    /// Optional server-side refusal for `mutate_volume` (the B3
    /// stopped-VM-only refusal pass-through test).
    mutate_volume_error: Mutex<Option<String>>,
    /// #1254: the harness DB pool, used by the balloon target stub to
    /// persist the accepted target so BFF readback is truthful.
    pool: Mutex<Option<sqlx::SqlitePool>>,
}

impl RecordingMutations {
    fn record(&self, entry: String) {
        self.calls.lock().unwrap().push(entry);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// Assert the exact `method:args` entry reached the mutation service.
    fn assert_recorded(&self, expected: &str) {
        let calls = self.calls();
        assert!(
            calls.iter().any(|c| c == expected),
            "mutation service did not receive {expected:?}; calls: {calls:?}"
        );
    }

    fn set_migration_status(&self, status: Value) {
        *self.migration_status.lock().unwrap() = Some(status);
    }

    fn set_mutate_volume_error(&self, message: &str) {
        *self.mutate_volume_error.lock().unwrap() = Some(message.to_string());
    }
}

fn vm_response(vm_id: &str) -> chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
    chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
        accepted: true,
        task_id: format!("op-{vm_id}"),
        vm_id: vm_id.to_string(),
        summary: "recorded".to_string(),
    }
}

fn node_response(node_id: &str) -> chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
    chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse {
        accepted: true,
        task_id: format!("op-{node_id}"),
        node_id: node_id.to_string(),
        summary: "recorded".to_string(),
    }
}

fn volume_response(volume_id: &str) -> chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
    chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse {
        accepted: true,
        task_id: format!("op-{volume_id}"),
        volume_id: volume_id.to_string(),
        summary: "recorded".to_string(),
    }
}

fn network_response(
    network_id: &str,
) -> chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse {
    chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse {
        accepted: true,
        task_id: format!("op-{network_id}"),
        network_id: network_id.to_string(),
        summary: "recorded".to_string(),
    }
}

#[async_trait]
impl MutationService for RecordingMutations {
    async fn mutate_vm_with_audit_and_operation_id(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        operation_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        match operation_id {
            Some(operation_id) if action == "nmi" => {
                self.record(format!(
                    "mutate_vm_nmi:{vm_id}:{action}:{force}:{operation_id}"
                ));
                Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
                    accepted: true,
                    task_id: operation_id,
                    vm_id,
                    summary: "recorded".to_string(),
                })
            }
            Some(_) => Err(BffError::BadRequest(
                "operation_id is only supported for the nmi action".into(),
            )),
            None => {
                self.mutate_vm(vm_id, action, force, requested_by, audit)
                    .await
            }
        }
    }

    async fn mutate_vm(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!("mutate_vm:{vm_id}:{action}:{force}"));
        Ok(vm_response(&vm_id))
    }
    async fn set_vm_balloon_target(
        &self,
        vm_id: String,
        balloon_size_bytes: u64,
        operation_id: Option<String>,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "set_vm_balloon_target:{vm_id}:{balloon_size_bytes}:{}",
            operation_id.as_deref().unwrap_or("<none>")
        ));
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            sqlx::query(
                "UPDATE vm_desired_state SET balloon_size_bytes = ?, \
                 desired_generation = desired_generation + 1 WHERE vm_id = ?",
            )
            .bind(balloon_size_bytes as i64)
            .bind(&vm_id)
            .execute(&pool)
            .await
            .map_err(|e| BffError::Internal(format!("update balloon target: {e}")))?;
        }
        Ok(chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse {
            accepted: true,
            task_id: operation_id.unwrap_or_else(|| format!("op-balloon-{vm_id}")),
            vm_id,
            summary: format!("balloon target accepted at {balloon_size_bytes} bytes"),
        })
    }

    async fn migrate_vm(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "migrate_vm:{vm_id}:{target_node_id}:{}",
            if pause_first { "pause_first" } else { "live" }
        ));
        Ok(vm_response(&vm_id))
    }
    async fn migrate_vm_with_mode(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        match mode.as_deref().map(str::trim) {
            None | Some("") | Some("local_precopy") => {
                self.migrate_vm(vm_id, target_node_id, pause_first, requested_by)
                    .await
            }
            Some("shared_storage_memory") => {
                self.record(format!(
                    "migrate_vm:{vm_id}:{target_node_id}:shared_storage_memory"
                ));
                Ok(vm_response(&vm_id))
            }
            Some(other) => Err(BffError::BadRequest(format!(
                "unknown migration mode '{other}'"
            ))),
        }
    }
    async fn migrate_vm_with_mode_and_audit_and_tuning(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        downtime_ms: Option<u64>,
        timeout_s: Option<u64>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        if downtime_ms.is_some() || timeout_s.is_some() {
            self.record(format!(
                "migrate_tuning:downtime_ms={downtime_ms:?}:timeout_s={timeout_s:?}"
            ));
        }
        self.migrate_vm_with_mode_and_audit(
            vm_id,
            target_node_id,
            pause_first,
            mode,
            requested_by,
            audit,
        )
        .await
    }
    async fn snapshot_vm(
        &self,
        vm_id: String,
        destination: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!("snapshot_vm:{vm_id}:{destination}"));
        Ok(vm_response(&vm_id))
    }
    async fn restore_snapshot(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!("restore_snapshot:{vm_id}:{source}"));
        self.record(format!(
            "restore_snapshot_options:expected_generation={expected_generation:?}"
        ));
        Ok(vm_response(&vm_id))
    }

    async fn restore_snapshot_with_options_and_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!("restore_snapshot:{vm_id}:{source}"));
        self.record(format!(
            "restore_snapshot_options:expected_generation={expected_generation:?}"
        ));
        self.record(format!(
            "restore_snapshot_restore_options:prefault={:?}:memory_restore_mode={:?}",
            restore_options.prefault,
            restore_options
                .memory_restore_mode
                .map(|mode| mode.as_str())
        ));
        Ok(vm_response(&vm_id))
    }
    async fn mutate_node(
        &self,
        node_id: String,
        action: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(format!("mutate_node:{node_id}:{action}"));
        Ok(node_response(&node_id))
    }

    async fn remove_node(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        reason: String,
        requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(format!(
            "remove_node:{node_id}:{allow_workload_stop}:{reason}"
        ));
        self.mutate_node(node_id, "remove".into(), requested_by)
            .await
    }

    async fn drain_node(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(format!("drain_node:{node_id}:{allow_workload_stop}"));
        self.mutate_node(node_id, "drain".into(), requested_by)
            .await
    }

    async fn enter_maintenance(
        &self,
        node_id: String,
        reason: String,
        force: bool,
        requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNodeResponse, BffError> {
        self.record(format!("enter_maintenance:{node_id}:{force}:{reason}"));
        self.mutate_node(node_id, "enter_maintenance".into(), requested_by)
            .await
    }
    async fn mutate_volume(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!("mutate_volume:{volume_id}:{action}:{force}"));
        self.record(format!(
            "mutate_volume_options:resize_bytes={resize_bytes:?}:expected_generation={expected_generation:?}:vm_id={vm_id:?}"
        ));
        if let Some(message) = self.mutate_volume_error.lock().unwrap().clone() {
            return Err(BffError::BadRequest(message));
        }
        Ok(volume_response(&volume_id))
    }

    async fn mutate_volume_with_online_and_audit(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        online: bool,
        attachment_id: Option<String>,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!("mutate_volume:{volume_id}:{action}:{force}"));
        self.record(format!(
            "mutate_volume_options:resize_bytes={resize_bytes:?}:expected_generation={expected_generation:?}:vm_id={vm_id:?}"
        ));
        if online || attachment_id.is_some() {
            self.record(format!(
                "mutate_volume_online:online={online}:attachment_id={attachment_id:?}"
            ));
        }
        if let Some(message) = self.mutate_volume_error.lock().unwrap().clone() {
            return Err(BffError::BadRequest(message));
        }
        Ok(volume_response(&volume_id))
    }

    async fn attach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "attach_vm_nic:{}:{}:{}:{}",
            request.vm_id,
            request.attachment_id,
            request.network_id.unwrap_or_default(),
            request.mac_address.unwrap_or_default()
        ));
        Ok(vm_response(&request.vm_id))
    }

    async fn detach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "detach_vm_nic:{}:{}",
            request.vm_id, request.attachment_id
        ));
        Ok(vm_response(&request.vm_id))
    }

    async fn replace_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "replace_vm_nic:{}:{}:{}:{}",
            request.vm_id,
            request.attachment_id,
            request.network_id.unwrap_or_default(),
            request.mac_address.unwrap_or_default()
        ));
        Ok(vm_response(&request.vm_id))
    }
    async fn snapshot_volume(
        &self,
        volume_id: String,
        snapshot_name: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!("snapshot_volume:{volume_id}:{snapshot_name}"));
        Ok(volume_response(&volume_id))
    }
    async fn restore_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        _expected_generation: Option<u64>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!(
            "restore_volume_snapshot:{volume_id}:{snapshot_name}"
        ));
        Ok(volume_response(&volume_id))
    }
    async fn delete_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        _expected_generation: u64,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!(
            "delete_volume_snapshot:{volume_id}:{snapshot_name}"
        ));
        Ok(volume_response(&volume_id))
    }
    async fn clone_volume(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!(
            "clone_volume:{source_volume_id}:{target_volume_id}"
        ));
        Ok(volume_response(&target_volume_id))
    }

    async fn migrate_volume(
        &self,
        volume_id: String,
        target_class: String,
        expected_generation: u64,
        export_ref: Option<String>,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVolumeResponse, BffError> {
        self.record(format!(
            "migrate_volume:{volume_id}:{target_class}:{expected_generation}:{}",
            export_ref.as_deref().unwrap_or("<derived>")
        ));
        Ok(volume_response(&volume_id))
    }

    async fn volume_migration_status(
        &self,
        volume_id: String,
        operation_id: Option<String>,
    ) -> Result<Value, BffError> {
        self.record(format!(
            "volume_migration_status:{volume_id}:{}",
            operation_id.as_deref().unwrap_or("<latest>")
        ));
        if let Some(status) = self.migration_status.lock().unwrap().clone() {
            return Ok(status);
        }
        Ok(serde_json::json!({
            "operation_id": operation_id,
            "volume_id": volume_id,
            "phase": "completed",
            "terminal": true,
            "progress_percent": 100.0,
            "bytes_copied": 1024,
            "total_bytes": 1024,
            "error_code": null,
            "error_message": null,
        }))
    }

    async fn reclaim_clone_target_with_audit(
        &self,
        volume_id: String,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<ReclaimCloneTargetResponse, BffError> {
        self.record(format!("reclaim_clone_target:{volume_id}"));
        Ok(ReclaimCloneTargetResponse {
            volume_id: volume_id.clone(),
            node_id: "node-1".to_string(),
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            exists: false,
            part_in_flight: false,
            size_bytes: 0,
            reclaim_operation_id: format!("op-reclaim-{volume_id}"),
            summary: "recorded".to_string(),
        })
    }
    async fn mutate_network(
        &self,
        network_id: String,
        action: String,
        force: bool,
        _requested_by: String,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateNetworkResponse, BffError> {
        self.record(format!("mutate_network:{network_id}:{action}:{force}"));
        Ok(network_response(&network_id))
    }

    async fn attach_iso_media(
        &self,
        request: VmIsoMediaAttachRequest,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "attach_iso_media:{}:{}:{}:gen={:?}:op={:?}",
            request.vm_id,
            request.attachment_id,
            request.source_path,
            request.expected_generation,
            request.operation_id
        ));
        Ok(vm_response(&request.vm_id))
    }

    async fn detach_iso_media(
        &self,
        request: VmIsoMediaDetachRequest,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "detach_iso_media:{}:{}:gen={:?}:op={:?}",
            request.vm_id, request.attachment_id, request.expected_generation, request.operation_id
        ));
        Ok(vm_response(&request.vm_id))
    }

    async fn update_boot_order(
        &self,
        request: VmBootOrderRequest,
        _requested_by: String,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff_api::chv_webui_bff_v1::MutateVmResponse, BffError> {
        self.record(format!(
            "update_boot_order:{}:{:?}:gen={:?}:op={:?}",
            request.vm_id,
            request.ordered_attachment_ids,
            request.expected_generation,
            request.operation_id
        ));
        Ok(vm_response(&request.vm_id))
    }
}

// ---------------------------------------------------------------------------
// Harness: AppState + admin_router on a real ephemeral TCP listener
// ---------------------------------------------------------------------------

struct Harness {
    url: String,
    pool: sqlx::SqlitePool,
    jwt_secret: String,
    mutations: Arc<RecordingMutations>,
    /// Number of requests the harness server has served at all — the
    /// destructive-confirmation rows assert refusals send zero requests.
    request_count: Arc<AtomicUsize>,
    /// Number of `POST /v1/tasks/get` requests the server has served —
    /// the `task watch` row's poll-hit assertion (design §2.5/DP6: the
    /// fixed command polls the single-task get route).
    task_polls: Arc<AtomicUsize>,
    /// Every `POST /v1/vms` request payload the server has seen — the
    /// `vm list --state --node --name` row's pin of the command's actual
    /// filter wire contract.
    vm_list_requests: Arc<Mutex<Vec<Value>>>,
    /// Every `POST /v1/vms/import` request the server has seen, as
    /// `(content-type, x-csrf-token)` — the `vm import` rows' pin of
    /// the command's own wire shape (#532): the multipart content type
    /// and the NON-EMPTY CSRF marker the gate requires (#531),
    /// captured before the gate itself runs (this middleware is the
    /// outermost layer).
    import_requests: ImportRequests,
    /// Every `POST /v1/vms/resize` exchange the server has served, as
    /// `(request payload, response body)` — the `vm resize` rows' pin of
    /// the command's own wire shape (#1001: a partial resize must carry
    /// only the supplied dimension) plus the BFF's answer for exactly that
    /// payload (resolved row, truthful summary).
    resize_exchanges: Arc<Mutex<Vec<(Value, Value)>>>,
    /// Every request the harness has served as `(method, path, JSON body)`.
    /// JSON request bodies are parsed; non-JSON requests (GET, multipart)
    /// carry `Value::Null`. Used by the #1205 C1a rows to pin route, method,
    /// and exact request body shape for the new chvctl verbs.
    recorded_requests: Arc<Mutex<Vec<(String, String, Value)>>>,
    /// The per-harness agent runtime dir the `AppState` was built with
    /// (a tempdir — the import handler writes uploaded images there;
    /// the JSON routes never touch it, so only the `vm import` rows
    /// read this). `_runtime_dir` keeps it alive for the row.
    agent_runtime_dir: std::path::PathBuf,
    console_logs: ConsoleBootLogs,
    console_boot_log_requests: Arc<Mutex<Vec<BootLogRequest>>>,
    _runtime_dir: tempfile::TempDir,
}

impl Harness {
    async fn start() -> Self {
        // A per-harness temp runtime dir (#532, the
        // `csrf_multipart_import.rs` pattern): the vm-import handler
        // writes the uploaded image under `agent_runtime_dir`. The
        // pre-#532 harness hardcoded `/var/lib/chv/agent` — fine for
        // the JSON routes (which never touch the filesystem) but not
        // creatable/writable on an arbitrary CI runner. The SQLite file
        // lives here too: a file-backed DB lets the pool hold more than
        // one connection, which some BFF handlers require (they hold an
        // ownership-check connection while querying the pool again).
        let runtime_dir = tempfile::tempdir().expect("agent runtime tempdir");
        let agent_runtime_dir = runtime_dir.path().to_path_buf();
        let db_path = agent_runtime_dir.join("contract.sqlite");
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&db_path)
                    .create_if_missing(true),
            )
            .await
            .expect("connect sqlite");
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("run migrations");
        sqlx::query(
            "INSERT OR REPLACE INTO boot_firmware_artifacts \
             (digest, size_bytes, media_type, architecture, created_at) \
             VALUES (?, 4194304, 'application/vnd.chv.boot.firmware', ?, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(format!("sha256:{}", "a".repeat(64)))
        .bind(std::env::consts::ARCH)
        .execute(&pool)
        .await
        .expect("seed test firmware artifact");

        let mutations = Arc::new(RecordingMutations::default());
        *mutations.pool.lock().unwrap() = Some(pool.clone());
        let console_logs: ConsoleBootLogs = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let console_boot_log_requests = Arc::new(Mutex::new(Vec::new()));
        let state = build_state(
            pool.clone(),
            mutations.clone(),
            agent_runtime_dir.clone(),
            console_logs.clone(),
            console_boot_log_requests.clone(),
        );

        // A default/empty convergence-metrics instance suffices for these
        // rows — the harness never exercises convergence paths. The Web
        // UI stays disabled (the [webui] fail-closed default): these
        // rows drive the API surface only.
        let metrics = chv_controlplane_service::convergence_metrics::new_shared();

        // #1350: mount the online node-enrollment routes on the same router so
        // `chvctl node join-token create|list|revoke` runs against the real BFF
        // handlers, not a mock. The test CAs are throwaway rcgen roots.
        fn test_ca(common_name: &str) -> (String, String) {
            let mut params = rcgen::CertificateParams::default();
            params.distinguished_name = rcgen::DistinguishedName::new();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, common_name);
            params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            let key = rcgen::KeyPair::generate().expect("generate test CA key");
            let cert = params.self_signed(&key).expect("self-sign test CA");
            (cert.pem(), key.serialize_pem())
        }
        let (node_ca_pem, node_ca_key_pem) = test_ca("Contract Node Enrollment CA");
        let (cp_server_ca_pem, _) = test_ca("Contract CP Server CA");
        let (cp_client_ca_pem, _) = test_ca("Contract CP Client CA");
        let issuer = Arc::new(
            chv_controlplane_service::CaBackedCertificateIssuer::new(
                &node_ca_pem,
                &node_ca_key_pem,
            )
            .expect("CA-backed issuer"),
        );
        let enrollment_service = Arc::new(
            chv_controlplane_service::NodeEnrollmentService::new(
                chv_controlplane_store::NodeEnrollmentRepository::new(pool.clone()),
                NodeRepository::new(pool.clone()),
                Some(issuer),
                Some(chv_controlplane_store::CertificateRevocationRepository::new(pool.clone())),
                Some(
                    chv_controlplane_store::NodeAgentCredentialRepository::with_crypto(
                        pool.clone(),
                        chv_controlplane_store::test_util::test_credential_encryption(),
                    ),
                ),
                chv_config::DeploymentTopology::MultiHost,
            )
            .with_public_url(Some("https://cp.example.test:8443".to_string()))
            .with_public_trust(
                Some(cp_server_ca_pem),
                Some(cp_client_ca_pem),
                Some(node_ca_pem),
            ),
        );
        let enrollment_state = Arc::new(
            chv_controlplane_service::api::node_enrollment::NodeEnrollmentAdminState {
                service: enrollment_service,
            },
        );
        let enrollment_browser = Some((
            chv_controlplane_service::api::node_enrollment::node_enrollment_viewer_router(
                enrollment_state.clone(),
            ),
            chv_controlplane_service::api::node_enrollment::node_enrollment_admin_router(
                enrollment_state,
            ),
        ));
        let app = chv_controlplane_service::api::router::admin_router_with_invitations_and_tls(
            state,
            metrics,
            chv_config::WebUiConfig::default(),
            None,
            None,
            enrollment_browser,
            chv_common::build_info::BuildInfo::unknown(),
            false,
        );

        let request_count = Arc::new(AtomicUsize::new(0));
        let requests = request_count.clone();
        let task_polls = Arc::new(AtomicUsize::new(0));
        let counter = task_polls.clone();
        let vm_list_requests = Arc::new(Mutex::new(Vec::new()));
        let list_recorder = vm_list_requests.clone();
        let import_requests = Arc::new(Mutex::new(Vec::new()));
        let recorder = import_requests.clone();
        let resize_exchanges = Arc::new(Mutex::new(Vec::new()));
        let exchanges = resize_exchanges.clone();
        let recorded_requests = Arc::new(Mutex::new(Vec::new()));
        let request_log = recorded_requests.clone();
        let app = app.layer(middleware::from_fn(move |req: Request, next: Next| {
            let requests = requests.clone();
            let counter = counter.clone();
            let list_recorder = list_recorder.clone();
            let recorder = recorder.clone();
            let exchanges = exchanges.clone();
            let request_log = request_log.clone();
            async move {
                requests.fetch_add(1, Ordering::SeqCst);
                let method = req.method().as_str().to_string();
                let path = req.uri().path().to_string();
                if path == "/v1/tasks/get" {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                if path == "/v1/vms/import" {
                    let csrf = req
                        .headers()
                        .get("x-csrf-token")
                        .and_then(|v| v.to_str().ok())
                        .map(String::from);
                    let content_type = req
                        .headers()
                        .get(axum::http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    recorder.lock().unwrap().push((content_type, csrf));
                    request_log
                        .lock()
                        .unwrap()
                        .push((method, path, Value::Null));
                    return next.run(req).await;
                }
                let is_json = req
                    .headers()
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.starts_with("application/json"));
                if !is_json {
                    request_log
                        .lock()
                        .unwrap()
                        .push((method, path, Value::Null));
                    return next.run(req).await;
                }
                // Buffer/parse every JSON request body so rows can assert
                // exact route/method/body shapes, then hand it on unchanged.
                let (parts, body) = req.into_parts();
                let request_bytes = axum::body::to_bytes(body, 16 * 1024 * 1024)
                    .await
                    .unwrap_or_default();
                let payload = serde_json::from_slice(&request_bytes).unwrap_or(Value::Null);
                request_log
                    .lock()
                    .unwrap()
                    .push((method.clone(), path.clone(), payload.clone()));
                if path == "/v1/vms" && method == "POST" {
                    list_recorder.lock().unwrap().push(payload.clone());
                }
                let req = Request::from_parts(parts, axum::body::Body::from(request_bytes));
                if path != "/v1/vms/resize" {
                    return next.run(req).await;
                }
                // #1001: buffer the resize payload (to pin the CLI's own wire
                // shape) and the response it produced (to pin the truthful
                // summary for that payload), then hand both on unchanged.
                let response = next.run(req).await;
                let (parts, body) = response.into_parts();
                let response_bytes = axum::body::to_bytes(body, 1024 * 1024)
                    .await
                    .unwrap_or_default();
                let recorded = serde_json::from_slice(&response_bytes).unwrap_or(Value::Null);
                exchanges.lock().unwrap().push((payload, recorded));
                axum::response::Response::from_parts(parts, axum::body::Body::from(response_bytes))
            }
        }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral listener");
        let port = listener.local_addr().expect("local addr").port();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("contract harness server");
        });

        Self {
            url: format!("http://127.0.0.1:{port}"),
            pool,
            jwt_secret: "test-secret".to_string(),
            mutations,
            request_count,
            task_polls,
            vm_list_requests,
            import_requests,
            resize_exchanges,
            recorded_requests,
            agent_runtime_dir,
            console_logs,
            console_boot_log_requests,
            _runtime_dir: runtime_dir,
        }
    }

    /// Set the fake owning agent's in-memory boot-log content for `vm_id`.
    /// The BFF reads this only through the configured console transport, never
    /// from the harness's local `agent_runtime_dir`.
    fn set_agent_boot_log(&self, vm_id: &str, content: &str) {
        self.console_logs
            .lock()
            .unwrap()
            .insert(vm_id.to_string(), content.to_string());
    }

    /// Advertise the agent `console.rpc-v1` capability for `node_id`.
    async fn advertise_console_rpc(&self, node_id: &str) {
        sqlx::query(
            "INSERT OR REPLACE INTO node_feature_capabilities (node_id, capabilities_json) \
             VALUES (?, ?)",
        )
        .bind(node_id)
        .bind(format!(
            "[\"{}\"]",
            chv_common::console_ticket::CONSOLE_RPC_CAPABILITY
        ))
        .execute(&self.pool)
        .await
        .expect("advertise console.rpc-v1");
    }

    fn console_boot_log_requests(&self) -> Vec<BootLogRequest> {
        self.console_boot_log_requests.lock().unwrap().clone()
    }

    fn recorded_requests(&self) -> Vec<(String, String, Value)> {
        self.recorded_requests.lock().unwrap().clone()
    }

    /// Every JSON request body the harness served for `method` + `path`, in
    /// arrival order.
    fn request_bodies(&self, method: &str, path: &str) -> Vec<Value> {
        self.recorded_requests()
            .into_iter()
            .filter(|(m, p, _)| m == method && p == path)
            .map(|(_, _, body)| body)
            .collect()
    }

    /// Every `(method, path)` pair the harness served, in arrival order.
    fn request_routes(&self) -> Vec<(String, String)> {
        self.recorded_requests()
            .into_iter()
            .map(|(m, p, _)| (m, p))
            .collect()
    }

    fn request_count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    fn vm_list_requests(&self) -> Vec<Value> {
        self.vm_list_requests.lock().unwrap().clone()
    }

    /// The `(content-type, x-csrf-token)` pairs of every
    /// `/v1/vms/import` request the harness has served (#532).
    fn import_requests(&self) -> Vec<(String, Option<String>)> {
        self.import_requests.lock().unwrap().clone()
    }

    /// The `(payload, response)` pairs of every `/v1/vms/resize` exchange the
    /// harness has served (#1001).
    fn resize_exchanges(&self) -> Vec<(Value, Value)> {
        self.resize_exchanges.lock().unwrap().clone()
    }

    fn client(&self, token: Option<String>) -> BffClient {
        BffClient::new(self.url.clone(), token)
    }

    /// The BFF test-suite `seed_jwt_as` pattern: a user row plus a signed
    /// token for the harness's own JWT secret. `sub` is `u-{role}`.
    async fn seed_jwt_as(&self, role: &str) -> String {
        let user_id = format!("u-{role}");
        sqlx::query(
            "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
             VALUES (?, ?, 'x', ?, 0)",
        )
        .bind(&user_id)
        .bind(role)
        .bind(role)
        .execute(&self.pool)
        .await
        .expect("seed user");

        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let claims = chv_webui_bff::auth::Claims {
            sub: user_id,
            username: role.to_string(),
            role: role.to_string(),
            exp,
            must_change_password: false,
            aud: None,
            token_version: None,
        };
        let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256);
        jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(self.jwt_secret.as_bytes())
                .expect("test secret is non-empty"),
        )
        .expect("encode test token")
    }

    async fn seed_node(&self) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
        )
        .execute(&self.pool)
        .await
        .expect("seed node");
        self.seed_schedulable_evidence("n-1").await;
    }

    /// Fresh observed state + inventory: placement's schedulability gate.
    async fn seed_schedulable_evidence(&self, node_id: &str) {
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES (?, 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(&self.pool)
        .await
        .expect("seed node observed state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
             VALUES (?, 'x86_64', 8, 17179869184, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(&self.pool)
        .await
        .expect("seed node inventory");
    }

    /// A node with a recorded certificate serial — the revocation
    /// command's default target (`nodes.certificate_serial`).
    async fn seed_node_with_serial(&self, node_id: &str, serial: &str) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name, certificate_serial) \
             VALUES (?, 'h', 'h', ?)",
        )
        .bind(node_id)
        .bind(serial)
        .execute(&self.pool)
        .await
        .expect("seed node with serial");
    }

    /// A node plus a HEALTHY observed-state row — the vm-import
    /// handler's placement rule (it joins `node_observed_state` on
    /// `health_status = 'healthy'`, unlike the JSON create paths'
    /// first-enrolled-node default that plain [`Harness::seed_node`]
    /// serves). The `csrf_multipart_import.rs` seeding shape (#532).
    async fn seed_healthy_node(&self) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-1', 'h-1', 'Node 1')",
        )
        .execute(&self.pool)
        .await
        .expect("seed node");
        sqlx::query(
            "INSERT INTO node_observed_state (node_id, observed_generation, observed_state, \
             health_status, runtime_status, last_seen_at) \
             VALUES ('n-1', 1, 'TenantReady', 'healthy', 'Running', \
             strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&self.pool)
        .await
        .expect("seed node observed state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
             VALUES ('n-1', 'x86_64', 8, 17179869184, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .execute(&self.pool)
        .await
        .expect("seed node inventory");
    }

    /// An enrolled node plus an inventory row advertising exactly these
    /// storage classes — the JSON array of strings the inventory paths
    /// write (the `vm_create_storage_class.rs` seeding shape). #516's
    /// create-side capability check is live, so the DP9 rows exercise
    /// BOTH directions against a reporting node.
    async fn seed_node_with_storage_classes(&self, node_id: &str, classes: &[&str]) {
        self.seed_node_with_storage_classes_authority(node_id, classes, "legacy")
            .await;
    }

    async fn seed_node_with_storage_classes_authority(
        &self,
        node_id: &str,
        classes: &[&str],
        authority_mode: &str,
    ) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'h', 'h')")
            .bind(node_id)
            .execute(&self.pool)
            .await
            .expect("seed node");
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, last_seen_at) \
             VALUES (?, 1, 'TenantReady', 'healthy', 'Running', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(&self.pool)
        .await
        .expect("seed node observed state");
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, storage_classes, authority_mode, last_reported_at) \
             VALUES (?, 'x86_64', 8, 17179869184, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .bind(serde_json::to_string(classes).unwrap())
        .bind(authority_mode)
        .execute(&self.pool)
        .await
        .expect("seed node inventory");
    }

    /// A user row (no token) — a `user delete` victim.
    async fn seed_user(&self, user_id: &str, username: &str) {
        sqlx::query(
            "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
             VALUES (?, ?, 'x', 'viewer', 0)",
        )
        .bind(user_id)
        .bind(username)
        .execute(&self.pool)
        .await
        .expect("seed user");
    }

    /// A VM owned by the seeded operator (`u-operator`), on node `n-1`.
    async fn seed_vm(&self, vm_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name, owner_id) VALUES (?, 'n-1', ?, 'u-operator')")
            .bind(vm_id)
            .bind(format!("VM {vm_id}"))
            .execute(&self.pool)
            .await
            .expect("seed vm");
    }

    /// Desired-state row for [`Harness::seed_vm`] — required by the
    /// resize/delete handlers (generation bump, delta quota math).
    async fn seed_vm_desired_state(&self, vm_id: &str) {
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_status, desired_power_state, target_node_id, cpu_count, memory_bytes) \
             VALUES (?, 1, 'Active', 'Running', 'n-1', 2, 2147483648)",
        )
        .bind(vm_id)
        .execute(&self.pool)
        .await
        .expect("seed vm desired state");
    }

    /// Move a seeded VM's desired power state to `Stopped` for compute
    /// resize rows (Row 7 refuses running-VM resize).
    async fn seed_vm_stopped(&self, vm_id: &str) {
        sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = ?")
            .bind(vm_id)
            .execute(&self.pool)
            .await
            .expect("mark vm desired state stopped");
    }

    /// A VM observation row for power-state gates (snapshot restore refuses
    /// a running VM; snapshot create derives memory metadata from it).
    async fn seed_vm_observed_state(
        &self,
        vm_id: &str,
        runtime_status: &str,
        health_status: Option<&str>,
        observed_power_state: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, observed_power_state) \
             VALUES (?, 1, ?, ?, ?)",
        )
        .bind(vm_id)
        .bind(runtime_status)
        .bind(health_status)
        .bind(observed_power_state)
        .execute(&self.pool)
        .await
        .expect("seed vm observed state");
    }

    /// Point a node at a routable agent WebSocket address for console tests.
    async fn set_node_agent_ws_address(&self, node_id: &str, address: &str) {
        sqlx::query("UPDATE nodes SET agent_ws_address = ? WHERE node_id = ?")
            .bind(address)
            .bind(node_id)
            .execute(&self.pool)
            .await
            .expect("set node agent_ws_address");
    }

    /// Seed one `vm_snapshots` row whose stored artifact path is under the
    /// harness's temp agent runtime dir (so the BFF's path confinement passes
    /// for delete/restore). Returns that path for artifact assertions.
    async fn seed_snapshot(
        &self,
        snapshot_id: &str,
        vm_id: &str,
        name: &str,
        includes_memory: bool,
    ) -> std::path::PathBuf {
        let snapshot_path = self
            .agent_runtime_dir
            .join("vms")
            .join(vm_id)
            .join("snapshots")
            .join(snapshot_id);
        sqlx::query(
            "INSERT INTO vm_snapshots \
             (snapshot_id, vm_id, name, description, size_bytes, includes_memory, snapshot_path, status, created_at) \
             VALUES (?, ?, ?, 'seeded snapshot', 4096, ?, ?, 'ready', '2026-01-01T00:00:00Z')",
        )
        .bind(snapshot_id)
        .bind(vm_id)
        .bind(name)
        .bind(includes_memory as i64)
        .bind(snapshot_path.to_string_lossy().to_string())
        .execute(&self.pool)
        .await
        .expect("seed snapshot");
        snapshot_path
    }

    /// A volume owned by the seeded operator, on node `n-1` (the
    /// `volume_snapshot_clone.rs` seeding shape).
    async fn seed_volume(&self, volume_id: &str) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
             VALUES (?, 'n-1', ?, 'u-operator', 10737418240, '2026-01-01T00:00:00Z')",
        )
        .bind(volume_id)
        .bind(format!("{volume_id}-disk"))
        .execute(&self.pool)
        .await
        .expect("seed volume");
    }

    /// A DELETABLE standalone volume (the #522 delete-route suite's
    /// `seed_data_volume` shape, contract-tier): `volume_kind = 'data'`
    /// (DP6's gate), owned by the seeded operator, on node `n-1`, with
    /// an `Active` desired state at generation 1 — optionally attached
    /// to a VM (DP5's guard input; the caller seeds the VM and its
    /// desired state, an `Active` VM making the attachment count).
    async fn seed_data_volume(&self, volume_id: &str, attached_vm_id: Option<&str>) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, updated_at) \
             VALUES (?, 'n-1', ?, 'u-operator', 1073741824, 'data', strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&self.pool)
        .await
        .expect("seed data volume");
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status, requested_by, attached_vm_id) \
             VALUES (?, 1, 'Active', 'u-operator', ?)",
        )
        .bind(volume_id)
        .bind(attached_vm_id)
        .execute(&self.pool)
        .await
        .expect("seed data volume desired state");
    }

    /// #1203: advertise the default-off online-volume-resize compatibility
    /// capability directly in the durable node report for contract rows.
    async fn advertise_online_resize_capability(&self, node_id: &str) {
        sqlx::query(
            "INSERT OR REPLACE INTO node_feature_capabilities (node_id, capabilities_json) \
             VALUES (?, ?)",
        )
        .bind(node_id)
        .bind(format!(
            "[\"{}\"]",
            chv_controlplane_store::ONLINE_VOLUME_RESIZE_CAPABILITY
        ))
        .execute(&self.pool)
        .await
        .expect("advertise online-volume-resize capability");
    }

    /// #1203: a local raw `data` volume attached to a VM with durable
    /// online attachment identity (operation-scoped correlation + attachment_id)
    /// and positive desired generation, matching the BFF/CP admission shape.
    async fn seed_online_resize_volume(&self, volume_id: &str, vm_id: &str, attachment_id: &str) {
        let operation_id = format!("op-attach-{volume_id}");
        let correlation = format!(
            "vm={vm_id}:attach-online=true;attachment_id={attachment_id};attach-authority=core-managed:prev="
        );
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
              correlation_id) \
             VALUES (?, ?, 'volume', ?, 'AttachVolume', 'Accepted', ?)",
        )
        .bind(&operation_id)
        .bind(format!("seed-{operation_id}"))
        .bind(volume_id)
        .bind(correlation)
        .execute(&self.pool)
        .await
        .expect("seed online attach operation");
        sqlx::query(
            "INSERT INTO volumes \
             (volume_id, node_id, display_name, owner_id, capacity_bytes, volume_kind, \
              storage_class, image_type, export_ref, updated_at) \
             VALUES (?, 'n-1', ?, 'u-operator', 1073741824, 'data', 'local', 'raw', NULL, \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&self.pool)
        .await
        .expect("seed online resize volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, requested_by, attached_vm_id, \
              attachment_id, attachment_operation_id, device_name) \
             VALUES (?, 3, 'Active', 'u-operator', ?, ?, ?, 'vdb')",
        )
        .bind(volume_id)
        .bind(vm_id)
        .bind(attachment_id)
        .bind(operation_id)
        .execute(&self.pool)
        .await
        .expect("seed online resize volume desired state");
    }

    /// An operation row for a volume with an explicit status (the #522
    /// delete-route suite's `seed_volume_operation` shape, DP7's
    /// in-flight guard input). `operation_type` is caller-chosen so the
    /// row can be an in-flight `CreateVolume` (the volume whose create
    /// never dispatched — the DP7 case the in-flight guard exists to
    /// cover).
    async fn seed_volume_operation(
        &self,
        operation_id: &str,
        volume_id: &str,
        operation_type: &str,
        status: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by) \
             VALUES (?, ?, 'volume', ?, ?, ?, 'u-operator')",
        )
        .bind(operation_id)
        .bind(format!("seed-{operation_id}"))
        .bind(volume_id)
        .bind(operation_type)
        .bind(status)
        .execute(&self.pool)
        .await
        .expect("seed volume operation");
    }

    /// A bridge network owned by the seeded operator, with a desired-state
    /// row (the `network_resolution.rs` seeding shape).
    async fn seed_network(&self, network_id: &str) {
        sqlx::query(
            "INSERT INTO networks (network_id, node_id, display_name, network_class, owner_id, created_at, updated_at) \
             VALUES (?, 'n-1', ?, 'bridge', 'u-operator', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(network_id)
        .bind(format!("net {network_id}"))
        .execute(&self.pool)
        .await
        .expect("seed network");
        sqlx::query(
            "INSERT INTO network_desired_state (network_id, desired_generation, desired_status, cidr, gateway, dhcp_enabled, ipam_mode, is_default, requested_at, updated_at) \
             VALUES (?, 1, 'Pending', '10.70.0.0/24', '10.70.0.1', 1, 'internal', 0, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(network_id)
        .execute(&self.pool)
        .await
        .expect("seed network desired state");
    }

    /// One desired-state NIC row for `vm nic list` (the BFF `get_vm`
    /// detail projection joins the network name and IPAM mode).
    async fn seed_nic(&self, nic_id: &str, vm_id: &str, network_id: &str) {
        sqlx::query(
            "INSERT INTO vm_nic_desired_state \
             (nic_id, vm_id, network_id, mac_address, ip_address, nic_model) \
             VALUES (?, ?, ?, '02:00:00:00:00:21', '10.70.0.21', 'virtio')",
        )
        .bind(nic_id)
        .bind(vm_id)
        .bind(network_id)
        .execute(&self.pool)
        .await
        .expect("seed nic desired state");
    }

    async fn seed_image(&self, image_id: &str) {
        sqlx::query(
            "INSERT INTO images \
             (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, version, usage_count, status, node_id, created_at, updated_at) \
             VALUES (?, ?, 'disk', 'qcow2', 1073741824, NULL, ?, '', '', 0, 'available', NULL, datetime('now'), datetime('now'))",
        )
        .bind(image_id)
        .bind(format!("img {image_id}"))
        .bind(format!("/tmp/{image_id}.img"))
        .execute(&self.pool)
        .await
        .expect("seed image");
    }

    /// Seed one operation row (the `list_tasks` seeding shape) — the row
    /// `task watch` polls for.
    async fn seed_operation(&self, operation_id: &str) {
        self.seed_operation_ext(operation_id, "Succeeded", None, None)
            .await;
    }

    /// The #502 shape: an operation row in an arbitrary status, optionally
    /// carrying the journaled terminal-failure cause
    /// (`error_code`/`error_message`, the #498/#500 fast-fail columns the
    /// BFF now surfaces).
    async fn seed_operation_ext(
        &self,
        operation_id: &str,
        status: &str,
        error_code: Option<&str>,
        error_message: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, error_code, error_message, requested_at, created_at, updated_at) \
             VALUES (?, ?, 'vm', 'vm-1', 'CreateVm', ?, 'u-operator', ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(operation_id)
        .bind(format!("contract-{operation_id}"))
        .bind(status)
        .bind(error_code)
        .bind(error_message)
        .execute(&self.pool)
        .await
        .expect("seed operation");
    }

    /// A migration row for the migrate status/cancel/list rows (the
    /// `0038_migration_operations.sql` shape): VM `vm-{migration_id}` moving
    /// `n-1` → `n-2`, referencing its own operation row. `phase` must be
    /// NON-terminal for the cancel row (`request_migration_cancel`
    /// answers `AlreadyTerminal` — still a 2xx, but the row asserts
    /// the flag actually landed).
    ///
    /// Each seeded row gets its own VM because `0087` enforces one
    /// non-terminal migration per VM in the store; seeding two live rows for
    /// one VM is exactly the state the contract forbids.
    async fn seed_migration(&self, migration_id: &str, phase: &str) {
        let vm_id = format!("vm-{migration_id}");
        sqlx::query(
            "INSERT OR IGNORE INTO vms (vm_id, node_id, display_name, owner_id) \
             VALUES (?, 'n-1', ?, 'u-operator')",
        )
        .bind(&vm_id)
        .bind(format!("VM {vm_id}"))
        .execute(&self.pool)
        .await
        .expect("seed migration vm");
        sqlx::query(
            "INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, requested_at, created_at, updated_at) \
             VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running', 'u-operator', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(format!("op-{migration_id}"))
        .bind(format!("contract-{migration_id}"))
        .bind(&vm_id)
        .execute(&self.pool)
        .await
        .expect("seed migration operation");
        sqlx::query(
            "INSERT INTO migrations (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, bytes_transferred, total_bytes, convergence_round, dirty_blocks_remaining) \
             VALUES (?, ?, ?, 'n-1', 'n-2', ?, 500, 1000, 2, 7)",
        )
        .bind(migration_id)
        .bind(format!("op-{migration_id}"))
        .bind(&vm_id)
        .bind(phase)
        .execute(&self.pool)
        .await
        .expect("seed migration");
    }
}

/// The `(content-type, x-csrf-token)` pairs of every
/// `/v1/vms/import` request the harness has served (#532).
type ImportRequests = Arc<Mutex<Vec<(String, Option<String>)>>>;

/// The BFF test-suite `AppState` builder (`tests/volume_snapshot_clone.rs`
/// pattern): in-memory pool, all repositories, recording mutation stub,
/// and (since #532) a caller-provided agent runtime dir — the vm-import
/// handler writes uploaded images there, so the harness passes a
/// tempdir (the JSON routes never touch it).
fn build_state(
    pool: sqlx::SqlitePool,
    mutations: Arc<RecordingMutations>,
    agent_runtime_dir: std::path::PathBuf,
    console_logs: ConsoleBootLogs,
    console_boot_log_requests: Arc<Mutex<Vec<BootLogRequest>>>,
) -> AppState {
    AppState {
        // E03: the contract harness exercises the access-mode routes with the
        // gate explicitly on. Legacy (no-L2) bodies are unaffected.
        network_vlan_enabled: true,
        node_repo: NodeRepository::new(pool.clone()),
        operation_repo: OperationRepository::new(pool.clone()),
        event_repo: EventRepository::new(pool.clone()),
        alert_repo: AlertRepository::new(pool.clone()),
        alert_rules: Arc::new(AlertRuleRepository::new(pool.clone())),
        notification_outbox: Arc::new(NotificationOutboxRepository::new(pool.clone())),
        alerting_max_rules: 200,
        notification_channels: chv_webui_bff::NotificationChannels {
            webhook: false,
            slack: false,
        },
        desired_state_repo: DesiredStateRepository::new(pool.clone()),
        observed_state_repo: ObservedStateRepository::new(pool.clone()),
        backup_repo: BackupRepository::new(pool.clone()),
        topology_repo: TopologyRepository::new(pool.clone()),
        network_repo: NetworkRepository::new(pool.clone()),
        image_repo: ImageRepository::new(pool.clone()),
        apply_runs: Arc::new(ApplyRunRepository::new(pool.clone())),
        drift_reports: Arc::new(DriftReportRepository::new(pool.clone())),
        netbox_config: Arc::new(
            chv_controlplane_store::NetboxProjectionConfigRepository::new(pool.clone()),
        ),
        netbox_runs: Arc::new(chv_controlplane_store::NetboxProjectionRunRepository::new(
            pool.clone(),
        )),
        mutations,
        jwt_secret: "test-secret".to_string(),
        console_jwt_secret: "test-secret".to_string(),
        console_ticket_signer: Some(Arc::new(
            chv_common::ConsoleTicketSigner::from_ed25519_pem(TEST_CONSOLE_SIGNING_KEY_PEM)
                .expect("valid test console signing key"),
        )),
        console_transport: Some(Arc::new(HarnessConsoleTransport {
            logs: console_logs,
            requests: console_boot_log_requests,
        })),
        // The legacy CLI console rows exercise direct operator-opted-in
        // compatibility against a fake agent listener; the managed boot-log
        // rows above use the hardened signer + transport + node capability.
        console_legacy_direct_enabled: true,
        agent_runtime_dir,
        monitoring: None,
        monitoring_health: chv_webui_bff::MonitoringHealth::new(),
        cache: chv_webui_bff::BffCache::new(5),
        clock: Arc::new(SystemClock),
        pool,
    }
}

// ---------------------------------------------------------------------------
// Assertion helpers
// ---------------------------------------------------------------------------

/// Fetch a list endpoint's items through the same client the command
/// used (the command itself only prints; the row re-fetches to inspect
/// the response shape the columns render from).
async fn list_items(client: &BffClient, path: &str) -> Vec<Value> {
    let resp = client
        .post(path, &serde_json::json!({}))
        .await
        .expect("list request through the harness server");
    resp.get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

/// The GET form of [`list_items`] — for the REST-shaped read routes
/// (`GET /v1/migrations`, #372 DP4b).
async fn get_items(client: &BffClient, path: &str) -> Vec<Value> {
    let resp = client
        .get(path)
        .await
        .expect("list request through the harness server");
    resp.get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

/// Every column chvctl's `print_list` prints exists as a key in every
/// response item (the §2.7(a) display-drift guard, green form).
fn assert_columns_present(items: &[Value], columns: &[&str]) {
    assert!(
        !items.is_empty(),
        "expected at least one item to check display columns {columns:?}"
    );
    for (i, item) in items.iter().enumerate() {
        for col in columns {
            assert!(
                item.get(*col).is_some(),
                "item {i} is missing column {col:?} — chvctl prints it, the BFF does not \
                 serve it (display drift)"
            );
        }
    }
}

/// Assert a command failed with exactly the given API status (the
/// pinned-broken rows' 400/404 pins).
fn assert_api_error(result: Result<(), CliError>, status: u16) {
    match result {
        Err(CliError::Api { status: s, .. }) => assert_eq!(
            s, status,
            "expected the pinned HTTP {status} drift behavior"
        ),
        other => panic!("expected HTTP {status}, got {other:?}"),
    }
}

/// Minimal qcow2-looking payload: the import handler only checks the
/// 4-byte magic before accepting the stream (the
/// `csrf_multipart_import.rs` shape, #532).
fn qcow2_bytes() -> Vec<u8> {
    let mut bytes = b"QFI\xfb".to_vec();
    bytes.extend_from_slice(b"\x00\x00\x00\x03rest-of-disk");
    bytes
}

/// (vm rows, volume rows, operation rows) — the zero-journaling
/// assertion for rejected requests (the `csrf_multipart_import.rs`
/// discipline, contract-tier; #532).
async fn journal_counts(pool: &sqlx::SqlitePool) -> (i64, i64, i64) {
    let vms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vms")
        .fetch_one(pool)
        .await
        .expect("count vms");
    let volumes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM volumes")
        .fetch_one(pool)
        .await
        .expect("count volumes");
    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(pool)
        .await
        .expect("count operations");
    (vms, volumes, ops)
}

// ---------------------------------------------------------------------------
// Rows — auth
// ---------------------------------------------------------------------------

/// `chvctl login` — GREEN. Fields match the control-plane token endpoint
/// (`/api/v1/auth/login`: `username`, `password` → `token`); the browser
/// endpoint `/v1/auth/login` deliberately returns no token (#660). The
/// credentials write is redirected to a tempdir via `XDG_CONFIG_HOME`. The
/// login rate limiter is a static in-process map; a single row stays far
/// under its window.
#[tokio::test]
async fn login_row() {
    let h = Harness::start().await;
    let hash = bcrypt::hash("contract-login-password", 12).expect("hash login password");
    sqlx::query(
        "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
         VALUES ('u-login', 'loginuser', ?, 'viewer', 0)",
    )
    .bind(&hash)
    .execute(&h.pool)
    .await
    .expect("seed login user");

    // `config::save_credentials` writes under `dirs::config_dir()`, which
    // honors XDG_CONFIG_HOME on Linux. Restore the previous value after
    // the row (review round 1: the process-global set was never cleared —
    // harmless today since only this row reads the config dir, but a
    // later row must not inherit this tempdir silently).
    let dir = tempfile::tempdir().expect("login config tempdir");
    let prior_xdg = std::env::var("XDG_CONFIG_HOME").ok();
    std::env::set_var("XDG_CONFIG_HOME", dir.path());

    let client = h.client(None);
    auth::execute(
        &client,
        auth::LoginArgs {
            username: "loginuser".to_string(),
            password: "contract-login-password".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl login against /api/v1/auth/login");

    let credentials = std::fs::read_to_string(dir.path().join("chvctl/credentials"))
        .expect("credentials file written under XDG_CONFIG_HOME");
    assert!(!credentials.trim().is_empty(), "token was persisted");

    match prior_xdg {
        Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
        None => std::env::remove_var("XDG_CONFIG_HOME"),
    }
}

// ---------------------------------------------------------------------------
// Rows — vm (all GREEN at main)
// ---------------------------------------------------------------------------

/// `chvctl vm list` — GREEN. Columns match `handlers/vms.rs::list_vms`.
#[tokio::test]
async fn vm_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::List {
            state: None,
            node: None,
            name: None,
            label: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm list against POST /v1/vms");

    let items = list_items(&client, "/v1/vms").await;
    assert_columns_present(
        &items,
        &["vm_id", "name", "power_state", "node_id", "cpu", "memory"],
    );
}

/// `chvctl vm list --state --node --name` — maps to the BFF/UI filter
/// contract keys (`powerState`, `nodeId`, `query`) and returns accepted rows.
#[tokio::test]
async fn vm_list_filters_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm("vm-2").await;
    h.seed_vm_desired_state("vm-2").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::List {
            state: Some("running".to_string()),
            node: Some("n-1".to_string()),
            name: Some("vm-1".to_string()),
            label: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("filtered vm list against POST /v1/vms");

    let requests = h.vm_list_requests();
    assert_eq!(
        requests.len(),
        1,
        "exactly one /v1/vms list request: {requests:?}"
    );
    assert_eq!(
        requests[0]["filters"],
        serde_json::json!({
            "powerState": "running",
            "nodeId": "n-1",
            "query": "vm-1",
        }),
        "the CLI must send the BFF UI filter keys verbatim"
    );

    // The same request through the BFF returns only the matching VM, proving
    // the filter keys are live server-side as well as correct on the wire.
    let filtered = client
        .post(
            "/v1/vms",
            &serde_json::json!({
                "filters": { "powerState": "running", "nodeId": "n-1", "query": "vm-1" }
            }),
        )
        .await
        .expect("filter query through the harness server");
    let items = filtered
        .get("items")
        .and_then(Value::as_array)
        .expect("vm list response items");
    assert_eq!(
        items.len(),
        1,
        "filtered set must contain only vm-1: {items:?}"
    );
    assert_eq!(items[0]["vm_id"], "vm-1");
}

/// `chvctl vm list --label` (#1202) maps to the BFF `filters.label` key now
/// that VM labels are a supported list/detail field. The filter matches the
/// persisted label set server-side.
#[tokio::test]
async fn vm_list_label_filter_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm("vm-2").await;
    h.seed_vm_desired_state("vm-2").await;
    sqlx::query("UPDATE vms SET labels = ? WHERE vm_id = 'vm-1'")
        .bind(r#"{"tier":"web","env":"prod"}"#)
        .execute(&h.pool)
        .await
        .expect("seed vm labels");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::List {
            state: None,
            node: None,
            name: None,
            label: Some("tier=web".to_string()),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm list --label against POST /v1/vms");

    let requests = h.vm_list_requests();
    assert_eq!(requests.len(), 1, "one list request: {requests:?}");
    assert_eq!(
        requests[0]["filters"],
        serde_json::json!({ "label": "tier=web" }),
        "the CLI sends the BFF label filter key"
    );
    let filtered = client
        .post(
            "/v1/vms",
            &serde_json::json!({ "filters": { "label": "tier=web" } }),
        )
        .await
        .expect("label filter query through the harness server");
    let items = filtered["items"].as_array().expect("vm list items");
    assert_eq!(items.len(), 1, "only the labeled VM matches: {items:?}");
    assert_eq!(items[0]["vm_id"], "vm-1");
    assert_eq!(
        items[0]["labels"],
        serde_json::json!({"tier": "web", "env": "prod"})
    );
    assert!(items[0].get("description").is_some());
}

/// `chvctl vm set` (#1202) sends the validated metadata route body, persists
/// display name/description/labels through the BFF, journaling an
/// `UpdateVmMetadata` operation with a bumped desired generation and real
/// expected-generation CAS. Malformed labels are rejected locally with zero
/// requests.
#[tokio::test]
async fn vm_set_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Set {
            vm_id: "vm-1".to_string(),
            name: Some("Web Frontend".to_string()),
            description: Some("primary node".to_string()),
            clear_description: false,
            labels: vec!["tier=web".to_string(), "env=prod".to_string()],
            clear_labels: false,
            expected_generation: Some(1),
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm set against POST /v1/vms/metadata");

    let requests = h.recorded_requests();
    let (_, path, body) = requests
        .iter()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/metadata")
        .expect("metadata request recorded");
    assert_eq!(path, "/v1/vms/metadata");
    assert_eq!(
        body,
        &serde_json::json!({
            "vm_id": "vm-1",
            "name": "Web Frontend",
            "description": "primary node",
            "labels": { "env": "prod", "tier": "web" },
            "expected_generation": 1
        })
    );

    let row: (String, Option<String>, String) =
        sqlx::query_as("SELECT display_name, description, labels FROM vms WHERE vm_id = 'vm-1'")
            .fetch_one(&h.pool)
            .await
            .expect("read vm metadata projection");
    assert_eq!(row.0, "Web Frontend");
    assert_eq!(row.1.as_deref(), Some("primary node"));
    assert_eq!(
        serde_json::from_str::<Value>(&row.2).unwrap(),
        serde_json::json!({"env": "prod", "tier": "web"})
    );
    let generation: i64 =
        sqlx::query_scalar("SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-1'")
            .fetch_one(&h.pool)
            .await
            .expect("read generation");
    assert!(
        generation > 1,
        "metadata CAS advances the desired generation"
    );
    let op: (String, i64) = sqlx::query_as(
        "SELECT operation_type, desired_generation FROM operations WHERE resource_id = 'vm-1' AND operation_type = 'UpdateVmMetadata'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("metadata operation journaled");
    assert_eq!(op.0, "UpdateVmMetadata");
    assert_eq!(op.1, generation);

    // Detail/list reads expose description + labels.
    let detail = client
        .post("/v1/vms/get", &serde_json::json!({ "vm_id": "vm-1" }))
        .await
        .expect("vm get");
    assert_eq!(detail["summary"]["name"], "Web Frontend");
    assert_eq!(detail["summary"]["description"], "primary node");
    assert_eq!(
        detail["summary"]["labels"],
        serde_json::json!({"env": "prod", "tier": "web"})
    );

    let before = h.request_count();
    let err = vm::execute(
        &client,
        vm::VmCommands::Set {
            vm_id: "vm-1".to_string(),
            name: None,
            description: None,
            clear_description: false,
            labels: vec!["malformed".to_string()],
            clear_labels: false,
            expected_generation: None,
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("malformed label rejected locally");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    assert_eq!(
        h.request_count(),
        before,
        "local validation must not send a request"
    );
}

#[derive(Clone, Copy, Debug)]
enum ConfirmMode {
    NonTty,
    Wrong,
    Match,
    Yes,
}

impl ConfirmMode {
    const ALL: [ConfirmMode; 4] = [
        ConfirmMode::NonTty,
        ConfirmMode::Wrong,
        ConfirmMode::Match,
        ConfirmMode::Yes,
    ];

    fn confirmation(self, target: &str) -> Confirmation {
        match self {
            ConfirmMode::NonTty => Confirmation::non_interactive(),
            ConfirmMode::Wrong => Confirmation::scripted(false, format!("{target}-wrong\n")),
            ConfirmMode::Match => Confirmation::scripted(false, format!("{target}\n")),
            ConfirmMode::Yes => Confirmation::assume_yes(),
        }
    }

    fn succeeded(self) -> bool {
        matches!(self, ConfirmMode::Match | ConfirmMode::Yes)
    }

    fn assert_result(self, action: &str, result: Result<(), CliError>, harness: &Harness) {
        match self {
            ConfirmMode::NonTty => {
                let err = result.expect_err("non-TTY without --yes must refuse");
                assert!(
                    matches!(err, CliError::Usage(_)),
                    "{action}: expected Usage error, got {err:?}"
                );
                let message = err.to_string();
                assert!(
                    message.contains("requires a TTY") || message.contains("not a TTY"),
                    "{action}: {message}"
                );
                assert!(message.contains("--yes"), "{action}: {message}");
                assert_eq!(
                    harness.request_count(),
                    0,
                    "{action}: refusal must not send any request"
                );
            }
            ConfirmMode::Wrong => {
                let err = result.expect_err("mismatched typed name must refuse");
                assert!(
                    matches!(err, CliError::Usage(_)),
                    "{action}: expected Usage error, got {err:?}"
                );
                assert!(err.to_string().contains("did not match"), "{action}: {err}");
                assert_eq!(
                    harness.request_count(),
                    0,
                    "{action}: refusal must not send any request"
                );
            }
            ConfirmMode::Match | ConfirmMode::Yes => {
                result.unwrap_or_else(|e| panic!("{action}: {self:?} should succeed: {e}"));
                assert!(
                    harness.request_count() > 0,
                    "{action}: confirmed command must reach the server"
                );
            }
        }
    }
}

/// Table-driven pin of every destructive command's confirmation action/target
/// mapping used by main's preflight refusal, plus representative non-destructive
/// commands that must not require confirmation.
#[test]
fn destructive_confirmation_targets_row() {
    let cases = vec![
        (
            vec!["chvctl", "vm", "delete", "vm-1"],
            Some(("delete VM", "vm-1")),
        ),
        (
            vec!["chvctl", "vm", "nmi", "vm-1"],
            Some(("inject NMI into", "vm-1")),
        ),
        (
            vec!["chvctl", "vm", "disk", "detach", "vm-1", "vol-1"],
            Some(("detach disk", "vol-1")),
        ),
        (
            vec!["chvctl", "vm", "nic", "remove", "vm-1", "nic-1"],
            Some(("remove NIC", "nic-1")),
        ),
        (
            vec!["chvctl", "vm", "snapshot", "delete", "snap-1"],
            Some(("delete snapshot", "snap-1")),
        ),
        (
            vec!["chvctl", "vm", "snapshot", "restore", "snap-1"],
            Some(("restore snapshot", "snap-1")),
        ),
        (
            vec!["chvctl", "volume", "delete", "vol-1"],
            Some(("delete volume", "vol-1")),
        ),
        (
            vec!["chvctl", "volume", "detach", "vol-1"],
            Some(("detach volume", "vol-1")),
        ),
        (
            vec![
                "chvctl",
                "volume",
                "force-reclaim-clone-target",
                "vol-2",
                "--confirm",
            ],
            Some(("reclaim clone target", "vol-2")),
        ),
        (
            vec![
                "chvctl",
                "volume",
                "force-release-lease",
                "vol-3",
                "--holder",
                "n-1",
                "--epoch",
                "1",
                "--confirm-holder",
                "n-1",
                "--reason",
                "inspected",
                "--confirm",
                "force-release",
            ],
            Some(("clear lease on volume", "vol-3")),
        ),
        (
            vec!["chvctl", "image", "delete", "img-1"],
            Some(("delete image", "img-1")),
        ),
        (
            vec!["chvctl", "network", "delete", "net-1"],
            Some(("delete network", "net-1")),
        ),
        (
            vec!["chvctl", "node", "remove", "n-1", "--reason", "retire"],
            Some(("remove node", "n-1")),
        ),
        (
            vec![
                "chvctl",
                "node",
                "revoke-certificate",
                "n-1",
                "--reason",
                "compromise",
            ],
            Some(("revoke node certificate", "n-1")),
        ),
        (
            vec!["chvctl", "user", "delete", "u-victim"],
            Some(("delete user", "u-victim")),
        ),
        (vec!["chvctl", "vm", "list"], None),
        (
            vec!["chvctl", "vm", "disk", "attach", "vm-1", "vol-1"],
            None,
        ),
        (
            vec![
                "chvctl",
                "vm",
                "disk",
                "resize",
                "vm-1",
                "vol-1",
                "--size",
                "10",
                "--expected-generation",
                "4",
            ],
            None,
        ),
        (vec!["chvctl", "vm", "nic", "list", "vm-1"], None),
        (
            vec!["chvctl", "vm", "nic", "add", "vm-1", "--network", "net-1"],
            None,
        ),
        (
            vec![
                "chvctl",
                "vm",
                "nic",
                "set",
                "vm-1",
                "nic-1",
                "--network",
                "net-2",
            ],
            None,
        ),
        (
            vec![
                "chvctl", "vm", "snapshot", "create", "vm-1", "--name", "snap-1",
            ],
            None,
        ),
        (vec!["chvctl", "vm", "console", "vm-1"], None),
        (
            vec!["chvctl", "volume", "resize", "vol-1", "--size", "2"],
            None,
        ),
        (vec!["chvctl", "volume", "migration-status", "vol-1"], None),
        (vec!["chvctl", "version"], None),
        (vec!["chvctl", "completion", "bash"], None),
    ];
    for (args, expected) in cases {
        let cli = chvctl::cli::Cli::try_parse_from(&args)
            .unwrap_or_else(|e| panic!("failed to parse {args:?}: {e}"));
        let mapped = cli.command.destructive_confirmation_target();
        assert_eq!(mapped, expected, "args {args:?}");
    }
}

/// Destructive confirmation: non-TTY without `--yes` refuses before any
/// request; a scripted TTY answer must match the target name; `--yes` skips.
#[tokio::test]
async fn destructive_confirmation_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let refused = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Delete {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::non_interactive(),
    )
    .await
    .expect_err("non-TTY without --yes must refuse");
    assert!(matches!(refused, CliError::Usage(_)), "{refused:?}");
    assert!(refused.to_string().contains("--yes"), "{refused}");
    let still_active: String =
        sqlx::query_scalar("SELECT desired_status FROM vm_desired_state WHERE vm_id = 'vm-1'")
            .fetch_one(&h.pool)
            .await
            .expect("desired state still present");
    assert_eq!(still_active, "Active", "refusal must not send a delete");

    let wrong = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Delete {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::scripted(false, "vm-2\n"),
    )
    .await
    .expect_err("mismatched typed name must refuse");
    assert!(wrong.to_string().contains("did not match"), "{wrong}");

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Delete {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::scripted(false, "vm-1\n"),
    )
    .await
    .expect("matching scripted confirmation deletes the VM");
}

/// Every destructive command path: non-TTY refusal (zero HTTP requests),
/// mismatched typed name refusal (zero requests), matching scripted answer,
/// and `--yes`, including the force-reclaim and force-release explicit gates.
#[tokio::test]
async fn destructive_confirmation_vm_delete_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        h.seed_vm_desired_state("vm-1").await;
        let token = h.seed_jwt_as("operator").await;
        let result = vm::execute_with_confirmation(
            &h.client(Some(token)),
            vm::VmCommands::Delete {
                vm_id: "vm-1".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("vm-1"),
        )
        .await;
        mode.assert_result("vm delete", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_vm_nmi_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        let token = h.seed_jwt_as("admin").await;
        let result = vm::execute_with_confirmation(
            &h.client(Some(token)),
            vm::VmCommands::Nmi {
                vm_id: "vm-1".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("vm-1"),
        )
        .await;
        mode.assert_result("vm nmi", result, &h);
        if !mode.succeeded() {
            assert!(
                h.mutations.calls().is_empty(),
                "{mode:?}: refused NMI must not mutate"
            );
        }
    }
}

#[tokio::test]
async fn destructive_confirmation_volume_delete_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_data_volume("vol-del", None).await;
        let token = h.seed_jwt_as("operator").await;
        let result = volume::execute_with_confirmation(
            &h.client(Some(token)),
            volume::VolumeCommands::Delete {
                volume_id: "vol-del".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("vol-del"),
        )
        .await;
        mode.assert_result("volume delete", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_volume_force_reclaim_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        let token = h.seed_jwt_as("admin").await;
        let result = volume::execute_with_confirmation(
            &h.client(Some(token)),
            volume::VolumeCommands::ForceReclaimCloneTarget {
                volume_id: "vol-2".to_string(),
                confirm: true,
            },
            &OutputFormat::Json,
            &mode.confirmation("vol-2"),
        )
        .await;
        mode.assert_result("volume force-reclaim-clone-target", result, &h);
        if mode.succeeded() {
            h.mutations.assert_recorded("reclaim_clone_target:vol-2");
        } else {
            assert!(h.mutations.calls().is_empty(), "{mode:?}");
        }
    }
}

#[tokio::test]
async fn destructive_confirmation_volume_force_release_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_volume("vol-lease").await;
        sqlx::query(
            "INSERT INTO volume_lease \
             (volume_id, owner_node_id, epoch, state, operation_id, purpose, \
              acquired_unix_ms, renewed_unix_ms, expires_unix_ms, violation_reason) \
             VALUES ('vol-lease', 'n-1', 1, 'fenced', 'op-lease-force', 'write', \
                     1000, 1000, 31000, 'writer could not be fenced')",
        )
        .execute(&h.pool)
        .await
        .expect("seed fenced volume lease");
        let token = h.seed_jwt_as("admin").await;
        let result = volume::execute_with_confirmation(
            &h.client(Some(token)),
            volume::VolumeCommands::ForceReleaseLease {
                volume_id: "vol-lease".to_string(),
                holder: "n-1".to_string(),
                epoch: 1,
                confirm_holder: "n-1".to_string(),
                confirm_violation_reason: None,
                reason: "inspected export; holder confirmed stopped".to_string(),
                confirm: "force-release".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("vol-lease"),
        )
        .await;
        mode.assert_result("volume force-release-lease", result, &h);
        if mode.succeeded() {
            let released: Option<i64> = sqlx::query_scalar(
                "SELECT released_unix_ms FROM volume_lease WHERE volume_id = 'vol-lease'",
            )
            .fetch_one(&h.pool)
            .await
            .expect("read released lease");
            assert!(released.is_some(), "force-release must clear the lease");
        }
    }
}

#[tokio::test]
async fn volume_force_release_lease_markers_fail_closed_before_confirmation() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_volume("vol-lease").await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));
    let base = |confirm: &str, reason: &str, confirm_holder: &str| -> volume::VolumeCommands {
        volume::VolumeCommands::ForceReleaseLease {
            volume_id: "vol-lease".to_string(),
            holder: "n-1".to_string(),
            epoch: 1,
            confirm_holder: confirm_holder.to_string(),
            confirm_violation_reason: None,
            reason: reason.to_string(),
            confirm: confirm.to_string(),
        }
    };
    for (label, expected) in [
        ("wrong confirm marker", "--confirm must be exactly"),
        ("blank reason", "--reason is required"),
        ("holder mismatch", "--confirm-holder must repeat"),
    ] {
        for confirmation in [Confirmation::assume_yes(), Confirmation::non_interactive()] {
            let command = match label {
                "wrong confirm marker" => base("yes", "inspected", "n-1"),
                "blank reason" => base("force-release", "   ", "n-1"),
                "holder mismatch" => base("force-release", "inspected", "n-2"),
                _ => unreachable!("fixed marker table"),
            };
            let err = volume::execute_with_confirmation(
                &client,
                command,
                &OutputFormat::Json,
                &confirmation,
            )
            .await
            .expect_err("invalid marker must fail closed");
            assert!(matches!(err, CliError::Usage(_)), "{label}: {err:?}");
            let message = err.to_string();
            assert!(message.contains(expected), "{label}: {message}");
            assert!(
                !message.contains("TTY"),
                "{label}: marker checks must run before destructive confirmation: {message}"
            );
            assert_eq!(h.request_count(), 0, "{label}: no request may be sent");
        }
    }
}

#[tokio::test]
async fn destructive_confirmation_image_delete_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_image("img-1").await;
        let token = h.seed_jwt_as("operator").await;
        let result = image::execute_with_confirmation(
            &h.client(Some(token)),
            image::ImageCommands::Delete {
                image_id: "img-1".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("img-1"),
        )
        .await;
        mode.assert_result("image delete", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_network_delete_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_network("net-1").await;
        let token = h.seed_jwt_as("operator").await;
        let result = network::execute_with_confirmation(
            &h.client(Some(token)),
            network::NetworkCommands::Delete {
                network_id: "net-1".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("net-1"),
        )
        .await;
        mode.assert_result("network delete", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_node_remove_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        let token = h.seed_jwt_as("admin").await;
        let result = node::execute_with_confirmation(
            &h.client(Some(token)),
            node::NodeCommands::Remove {
                node_id: "n-1".to_string(),
                allow_workload_stop: true,
                reason: "retire hardware".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("n-1"),
        )
        .await;
        mode.assert_result("node remove", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_node_revoke_certificate_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node_with_serial("n-1", "0a3f7b2c").await;
        let token = h.seed_jwt_as("admin").await;
        let result = node::execute_with_confirmation(
            &h.client(Some(token)),
            node::NodeCommands::RevokeCertificate {
                node_id: "n-1".to_string(),
                certificate_serial: None,
                reason: "host compromise".to_string(),
                expires_at: None,
            },
            &OutputFormat::Json,
            &mode.confirmation("n-1"),
        )
        .await;
        mode.assert_result("node revoke-certificate", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_vm_disk_detach_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_data_volume("vol-1", None).await;
        let token = h.seed_jwt_as("operator").await;
        let result = vm::execute_with_confirmation(
            &h.client(Some(token)),
            vm::VmCommands::Disk {
                command: vm::VmDiskCommands::Detach {
                    vm_id: "vm-1".to_string(),
                    volume_id: "vol-1".to_string(),
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &mode.confirmation("vol-1"),
        )
        .await;
        mode.assert_result("vm disk detach", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_vm_nic_remove_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        h.seed_network("net-1").await;
        h.seed_nic("nic-1", "vm-1", "net-1").await;
        let token = h.seed_jwt_as("operator").await;
        let result = vm::execute_with_confirmation(
            &h.client(Some(token)),
            vm::VmCommands::Nic {
                command: vm::VmNicCommands::Remove {
                    vm_id: "vm-1".to_string(),
                    attachment_id: "nic-1".to_string(),
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &mode.confirmation("nic-1"),
        )
        .await;
        mode.assert_result("vm nic remove", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_volume_detach_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_data_volume("vol-1", None).await;
        let token = h.seed_jwt_as("operator").await;
        let result = volume::execute_with_confirmation(
            &h.client(Some(token)),
            volume::VolumeCommands::Detach {
                volume_id: "vol-1".to_string(),
                wait: false,
                timeout: 900,
            },
            &OutputFormat::Json,
            &mode.confirmation("vol-1"),
        )
        .await;
        mode.assert_result("volume detach", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_vm_snapshot_delete_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
        let token = h.seed_jwt_as("operator").await;
        let result = vm::execute_with_confirmation(
            &h.client(Some(token)),
            vm::VmCommands::Snapshot {
                command: vm::VmSnapshotCommands::Delete {
                    snapshot_id: "snap-1".to_string(),
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &mode.confirmation("snap-1"),
        )
        .await;
        mode.assert_result("vm snapshot delete", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_vm_snapshot_restore_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
        let token = h.seed_jwt_as("operator").await;
        let result = vm::execute_with_confirmation(
            &h.client(Some(token)),
            vm::VmCommands::Snapshot {
                command: vm::VmSnapshotCommands::Restore {
                    snapshot_id: "snap-1".to_string(),
                    expected_generation: Some(7),
                    prefault: false,
                    memory_restore_mode: None,
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &mode.confirmation("snap-1"),
        )
        .await;
        mode.assert_result("vm snapshot restore", result, &h);
    }
}

#[tokio::test]
async fn destructive_confirmation_user_delete_matrix_row() {
    for mode in ConfirmMode::ALL {
        let h = Harness::start().await;
        h.seed_user("u-victim", "victim").await;
        let token = h.seed_jwt_as("admin").await;
        let result = user::execute_with_confirmation(
            &h.client(Some(token)),
            user::UserCommands::Delete {
                user_id: "u-victim".to_string(),
            },
            &OutputFormat::Json,
            &mode.confirmation("u-victim"),
        )
        .await;
        mode.assert_result("user delete", result, &h);
    }
}

/// Binary-level stream contract: with `--output json|yaml`, stdout is only
/// the machine document while status lines go to stderr. Also checks that
/// configured server/profiles do not print the unconfigured default hint.
#[tokio::test]
async fn cli_machine_output_streams_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    let started = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .args([
            "--server",
            &h.url,
            "--token",
            &token,
            "--output",
            "json",
            "--allow-version-mismatch",
            "vm",
            "start",
            "vm-1",
        ])
        .output()
        .await
        .expect("run chvctl vm start");
    assert!(
        started.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let stdout = String::from_utf8_lossy(&started.stdout);
    assert!(
        stdout.trim().is_empty(),
        "status must not pollute JSON stdout: {stdout:?}"
    );
    let stderr = String::from_utf8_lossy(&started.stderr);
    assert!(stderr.contains("VM vm-1 starting."), "stderr: {stderr}");
    assert!(
        !stderr.contains("Hint: no BFF server configured"),
        "{stderr}"
    );

    let listed = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .args([
            "--server",
            &h.url,
            "--token",
            &token,
            "--output",
            "yaml",
            "--allow-version-mismatch",
            "vm",
            "list",
        ])
        .output()
        .await
        .expect("run chvctl vm list --output yaml");
    assert!(
        listed.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let parsed: Value = serde_saphyr::from_str(&stdout).expect("stdout is valid YAML");
    assert!(
        parsed.as_array().is_some_and(|items| !items.is_empty()),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(
        !stderr.contains("Hint: no BFF server configured"),
        "{stderr}"
    );
}

/// Profile config and env precedence are visible to the real binary without
/// touching process-global test environment: a profile supplies server/token
/// and CHVCTL_SERVER overrides a deliberately wrong profile server URL.
#[tokio::test]
async fn cli_profile_and_env_config_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let dir = tempfile::tempdir().expect("config tempdir");
    std::fs::create_dir_all(dir.path().join("chvctl")).expect("config dir");
    std::fs::write(
        dir.path().join("chvctl/config.toml"),
        format!(
            "[profiles.broken]\nserver_url = \"http://127.0.0.1:1\"\ntoken = \"wrong\"\n\n[profiles.good]\nserver_url = \"{}\"\ntoken = \"{}\"\n",
            h.url, token
        ),
    )
    .expect("write config");

    let via_profile = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", dir.path())
        .args([
            "--profile",
            "good",
            "--output",
            "json",
            "--allow-version-mismatch",
            "vm",
            "list",
        ])
        .output()
        .await
        .expect("run chvctl with profile");
    assert!(
        via_profile.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&via_profile.stderr)
    );
    let stdout = String::from_utf8_lossy(&via_profile.stdout);
    let parsed: Value = serde_json::from_str(&stdout).expect("valid JSON stdout");
    assert!(parsed.as_array().is_some_and(|items| !items.is_empty()));
    assert!(
        !String::from_utf8_lossy(&via_profile.stderr).contains("Hint: no BFF server configured")
    );

    let via_env = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", dir.path())
        .env("CHVCTL_SERVER", &h.url)
        .env("CHVCTL_TOKEN", &token)
        .args([
            "--profile",
            "broken",
            "--output",
            "json",
            "--allow-version-mismatch",
            "vm",
            "list",
        ])
        .output()
        .await
        .expect("run chvctl with env overrides");
    assert!(
        via_env.status.success(),
        "env vars must override the selected profile; stderr: {}",
        String::from_utf8_lossy(&via_env.stderr)
    );
}

/// Shell completion is generated locally for bash/zsh/fish and never needs a
/// server (the command bypasses config/TLS/compat startup). Generated scripts
/// are syntax-checked with each available shell (`bash -n`/`zsh -n`/`fish -n`).
#[tokio::test]
async fn cli_completion_command_row() {
    let dir = tempfile::tempdir().expect("completion tempdir");
    for shell in ["bash", "zsh", "fish"] {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-completion-test")
            .args(["completion", shell])
            .output()
            .await
            .expect("run chvctl completion");
        assert!(
            out.status.success(),
            "{shell}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("vm"),
            "{shell} completion missing vm: {stdout}"
        );
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("Hint: no BFF server configured"),
            "{shell} completion must not touch server config"
        );

        let script = dir.path().join(format!("completion.{shell}"));
        std::fs::write(&script, &out.stdout).expect("write completion script");
        let check = tokio::process::Command::new(shell)
            .args(["-n", script.to_str().expect("utf-8 temp path")])
            .output()
            .await;
        match check {
            Ok(check) => assert!(
                check.status.success(),
                "{shell} -n rejected generated script: {}",
                String::from_utf8_lossy(&check.stderr)
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Shell not installed on this runner; generation itself still
                // passed above.
            }
            Err(error) => panic!("failed to spawn {shell} -n: {error}"),
        }
    }
}

/// Binary-level startup checks: malformed TOML is a loud startup error, a
/// missing config preserves the default server with a stderr hint, and the
/// hint never pollutes stdout.
#[tokio::test]
async fn cli_config_startup_errors_and_default_hint_row() {
    let dir = tempfile::tempdir().expect("config tempdir");
    std::fs::create_dir_all(dir.path().join("chvctl")).expect("config dir");
    std::fs::write(dir.path().join("chvctl/config.toml"), "not = [valid toml\n")
        .expect("write malformed config");

    let malformed = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", dir.path())
        .args(["--output", "json", "version"])
        .output()
        .await
        .expect("run chvctl with malformed config");
    assert!(
        !malformed.status.success(),
        "malformed config must fail startup; stdout: {}",
        String::from_utf8_lossy(&malformed.stdout)
    );
    assert!(
        malformed.stdout.is_empty(),
        "startup errors must not print stdout"
    );
    let stderr = String::from_utf8_lossy(&malformed.stderr);
    assert!(
        stderr.contains("failed to parse chvctl config"),
        "stderr: {stderr}"
    );

    let empty = tempfile::tempdir().expect("empty config tempdir");
    let defaulted = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", empty.path())
        .env_remove("CHVCTL_SERVER")
        .env_remove("CHVCTL_TOKEN")
        .env_remove("CHVCTL_CA_CERT")
        .args([
            "--output",
            "json",
            "--ca-cert",
            "/nonexistent/chvctl-review-ca.pem",
            "version",
        ])
        .output()
        .await
        .expect("run chvctl unconfigured");
    assert!(
        !defaulted.status.success(),
        "missing CA file must fail startup"
    );
    assert!(defaulted.stdout.is_empty(), "hint goes to stderr only");
    let stderr = String::from_utf8_lossy(&defaulted.stderr);
    assert!(
        stderr.contains("Hint: no BFF server configured; using default"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("http://localhost:8080"), "stderr: {stderr}");
    assert!(
        !stderr.contains("failed to parse chvctl config"),
        "missing config must keep defaults: {stderr}"
    );
}

/// Binary-level machine stdout for `login`: json/yaml emit exactly one
/// structured document and the human status line goes to stderr.
#[tokio::test]
async fn cli_login_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        let hash = bcrypt::hash("binary-login-password", 12).expect("hash login password");
        sqlx::query(
            "INSERT INTO users (user_id, username, password_hash, role, must_change_password) \
             VALUES ('u-login-binary', 'binarylogin', ?, 'viewer', 0)",
        )
        .bind(&hash)
        .execute(&h.pool)
        .await
        .expect("seed binary login user");
        let dir = tempfile::tempdir().expect("login config tempdir");

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", dir.path())
            .args([
                "--server",
                &h.url,
                "--output",
                output,
                "--allow-version-mismatch",
                "login",
                "--username",
                "binarylogin",
                "--password",
                "binary-login-password",
            ])
            .output()
            .await
            .expect("run chvctl login");
        assert!(
            out.status.success(),
            "{output}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("login stdout is one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("login stdout is one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(
            doc,
            serde_json::json!({
                "status": "authenticated",
                "username": "binarylogin",
                "credentials_saved": true,
            }),
            "{output}: {stdout}"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Login successful"), "{output}: {stderr}");
        let credentials = std::fs::read_to_string(dir.path().join("chvctl/credentials"))
            .expect("credentials written");
        assert!(!credentials.trim().is_empty());
    }
}

/// Binary-level machine stdout for `version`: one document in json/yaml for
/// both an available server and unavailable (404/transport error) branches.
#[tokio::test]
async fn cli_version_machine_stdout_row() {
    let h = Harness::start().await;
    for output in ["json", "yaml"] {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-version-test")
            .args(["--server", &h.url, "--output", output, "version"])
            .output()
            .await
            .expect("run chvctl version");
        assert!(
            out.status.success(),
            "{output}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("version stdout is one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("version stdout is one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["client"]["api_schema"], "v1", "{output}: {stdout}");
        assert_eq!(doc["server"]["status"], "available", "{output}: {stdout}");
        assert!(doc["server"]["version"].is_string(), "{output}: {stdout}");
        assert!(
            doc["server"]["api_schema"].is_string(),
            "{output}: {stdout}"
        );
    }

    // 404 branch: a server that does not expose the version probe.
    let app = axum::Router::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 404 listener");
    let addr = listener.local_addr().expect("404 listener addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("404 test server");
    });
    let missing = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-version-test")
        .args([
            "--server",
            &format!("http://{addr}"),
            "--output",
            "json",
            "version",
        ])
        .output()
        .await
        .expect("run chvctl version against 404 server");
    assert!(
        missing.status.success(),
        "version reports unavailable rather than failing: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let doc: Value = serde_json::from_slice(&missing.stdout).expect("one JSON document");
    assert_eq!(doc["server"]["status"], "unavailable");
    assert!(
        doc["server"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("404")),
        "{doc}"
    );

    // Transport-error branch: a closed local port.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind closed port");
    let closed_addr = closed.local_addr().expect("closed addr");
    drop(closed);
    let unreachable = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-version-test")
        .args([
            "--server",
            &format!("http://{closed_addr}"),
            "--output",
            "yaml",
            "version",
        ])
        .output()
        .await
        .expect("run chvctl version against closed port");
    assert!(
        unreachable.status.success(),
        "version reports unavailable rather than failing: {}",
        String::from_utf8_lossy(&unreachable.stderr)
    );
    let stdout = String::from_utf8_lossy(&unreachable.stdout);
    let doc: Value = serde_saphyr::from_str(&stdout).expect("one YAML document");
    assert_eq!(doc["server"]["status"], "unavailable", "{stdout}");
    assert!(
        doc["server"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{doc}"
    );
}

/// Binary-level machine stdout for `volume migrate --wait`: one combined
/// accepted/status document in json/yaml, with all progress on stderr.
#[tokio::test]
async fn cli_volume_migrate_wait_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_volume("vol-migrate").await;
        let token = h.seed_jwt_as("operator").await;

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-migrate-test")
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--allow-version-mismatch",
                "volume",
                "migrate",
                "vol-migrate",
                "--expected-generation",
                "7",
                "--export-ref",
                "exp-shared",
                "--wait",
            ])
            .output()
            .await
            .expect("run chvctl volume migrate --wait");
        assert!(
            out.status.success(),
            "{output}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["accepted"]["task_id"], "op-vol-migrate", "{doc}");
        assert_eq!(doc["accepted"]["volume_id"], "vol-migrate", "{doc}");
        assert_eq!(doc["status"]["phase"], "completed", "{doc}");
        assert_eq!(doc["status"]["terminal"], true, "{doc}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("WARNING: this is an OFFLINE volume migration"),
            "{stderr}"
        );
        assert!(stderr.contains("Volume migration accepted"), "{stderr}");
        assert!(stderr.contains("phase=completed"), "{stderr}");
    }
}

/// `volume migrate --wait` computes its deadline safely before any POST:
/// an out-of-range `--timeout` is a local usage error and sends no
/// expected-generation read or migration request.
#[tokio::test]
async fn volume_migrate_wait_timeout_overflow_sends_no_request() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_volume("vol-migrate").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = volume::execute(
        &client,
        volume::VolumeCommands::Migrate {
            volume_id: "vol-migrate".to_string(),
            to_class: "nfs".to_string(),
            expected_generation: None,
            export_ref: None,
            wait: true,
            timeout: u64::MAX,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("overflowing --timeout must be rejected locally");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    let message = err.to_string();
    assert!(message.contains("--timeout"), "{message}");
    assert!(message.contains("out of range"), "{message}");
    assert_eq!(
        h.request_count(),
        0,
        "overflowing --timeout must fail before any network/migration request"
    );
}

/// Binary-level machine stdout for `volume migrate --wait`: a terminal
/// migration failure still emits one combined accepted/status document before
/// the non-zero exit, so automation can inspect the accepted operation and the
/// terminal failure together.
#[tokio::test]
async fn cli_volume_migrate_wait_failure_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_volume("vol-migrate").await;
        let token = h.seed_jwt_as("operator").await;
        h.mutations.set_migration_status(serde_json::json!({
            "operation_id": "op-vol-migrate",
            "volume_id": "vol-migrate",
            "phase": "failed",
            "terminal": true,
            "progress_percent": 40.0,
            "bytes_copied": 512,
            "total_bytes": 1024,
            "error_code": "VOLUME_COPY_FAILED",
            "error_message": "simulated copy failure",
        }));

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env(
                "XDG_CONFIG_HOME",
                "/nonexistent/chvctl-migrate-failure-test",
            )
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--allow-version-mismatch",
                "volume",
                "migrate",
                "vol-migrate",
                "--expected-generation",
                "7",
                "--export-ref",
                "exp-shared",
                "--wait",
            ])
            .output()
            .await
            .expect("run chvctl volume migrate --wait failure");
        assert!(
            !out.status.success(),
            "{output}: failed migration must exit non-zero"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["accepted"]["task_id"], "op-vol-migrate", "{doc}");
        assert_eq!(doc["accepted"]["volume_id"], "vol-migrate", "{doc}");
        assert_eq!(doc["status"]["phase"], "failed", "{doc}");
        assert_eq!(doc["status"]["terminal"], true, "{doc}");
        assert_eq!(doc["status"]["error_code"], "VOLUME_COPY_FAILED", "{doc}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Volume migration accepted"), "{stderr}");
        assert!(stderr.contains("phase=failed"), "{stderr}");
        assert!(stderr.contains("VOLUME_COPY_FAILED"), "{stderr}");
    }
}

/// Binary-level machine stdout for `volume migrate --wait`: a timed-out wait
/// emits one combined accepted/last-observed-status document before the
/// non-zero exit. `--timeout 0` makes the bounded wait immediate.
#[tokio::test]
async fn cli_volume_migrate_wait_timeout_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_volume("vol-migrate").await;
        let token = h.seed_jwt_as("operator").await;
        h.mutations.set_migration_status(serde_json::json!({
            "operation_id": "op-vol-migrate",
            "volume_id": "vol-migrate",
            "phase": "copying",
            "terminal": false,
            "progress_percent": 10.0,
            "bytes_copied": 100,
            "total_bytes": 1024,
            "error_code": null,
            "error_message": null,
        }));

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env(
                "XDG_CONFIG_HOME",
                "/nonexistent/chvctl-migrate-timeout-test",
            )
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--allow-version-mismatch",
                "volume",
                "migrate",
                "vol-migrate",
                "--expected-generation",
                "7",
                "--export-ref",
                "exp-shared",
                "--wait",
                "--timeout",
                "0",
            ])
            .output()
            .await
            .expect("run chvctl volume migrate --wait timeout");
        assert!(
            !out.status.success(),
            "{output}: timed-out migration wait must exit non-zero"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["accepted"]["task_id"], "op-vol-migrate", "{doc}");
        assert_eq!(doc["accepted"]["volume_id"], "vol-migrate", "{doc}");
        assert_eq!(doc["status"]["phase"], "copying", "{doc}");
        assert_eq!(doc["status"]["terminal"], false, "{doc}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Volume migration accepted"), "{stderr}");
        assert!(stderr.contains("phase=copying"), "{stderr}");
        assert!(stderr.contains("timed out after 0s"), "{stderr}");
    }
}

/// Binary-level destructive confirmation refusal: every destructive command
/// without a TTY and without `--yes` refuses before config load or any server
/// connection, while stdout stays empty.
#[tokio::test]
async fn cli_destructive_non_tty_refuses_before_startup_row() {
    let dir = tempfile::tempdir().expect("config tempdir");
    std::fs::create_dir_all(dir.path().join("chvctl")).expect("config dir");
    std::fs::write(dir.path().join("chvctl/config.toml"), "not = [valid toml\n")
        .expect("write malformed config");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let url = format!("http://{}", listener.local_addr().expect("listener addr"));

    let commands: Vec<Vec<&str>> = vec![
        vec!["vm", "delete", "vm-1"],
        vec!["vm", "nmi", "vm-1"],
        vec!["vm", "disk", "detach", "vm-1", "vol-1"],
        vec!["vm", "snapshot", "delete", "snap-1"],
        vec!["vm", "snapshot", "restore", "snap-1"],
        vec!["volume", "delete", "vol-1"],
        vec!["volume", "detach", "vol-1"],
        vec!["volume", "force-reclaim-clone-target", "vol-2", "--confirm"],
        vec![
            "volume",
            "force-release-lease",
            "vol-3",
            "--holder",
            "n-1",
            "--epoch",
            "1",
            "--confirm-holder",
            "n-1",
            "--reason",
            "inspected",
            "--confirm",
            "force-release",
        ],
        vec!["image", "delete", "img-1"],
        vec!["network", "delete", "net-1"],
        vec!["node", "remove", "n-1", "--reason", "retire"],
        vec![
            "node",
            "revoke-certificate",
            "n-1",
            "--reason",
            "compromise",
        ],
        vec!["user", "delete", "u-victim"],
    ];
    for command in commands {
        let args = ["--server", url.as_str(), "--output", "json"];
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", dir.path())
            .stdin(std::process::Stdio::null())
            .args(args)
            .args(&command)
            .output()
            .await
            .unwrap_or_else(|e| panic!("run chvctl {command:?}: {e}"));
        assert!(
            !out.status.success(),
            "{command:?} must refuse without TTY/--yes"
        );
        assert!(
            out.stdout.is_empty(),
            "{command:?}: refusal must not write stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("TTY"), "{command:?}: {stderr}");
        assert!(stderr.contains("--yes"), "{command:?}: {stderr}");
        assert!(
            !stderr.contains("failed to parse chvctl config"),
            "{command:?}: refusal must precede config load/startup: {stderr}"
        );
        match listener.accept() {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("{command:?}: refusal must not connect to server: {other:?}"),
        }
    }
}

/// `chvctl vm get <id>` — GREEN.
#[tokio::test]
async fn vm_get_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Get {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm get against POST /v1/vms/get");
}

/// P5-L4: `chvctl vm get`/`vm list` carry VM `desired_generation` additively:
/// positive generation from `vm_desired_state`, `0` when the desired-state
/// row is missing, anonymous reads are refused, and internal ownership fields
/// are not leaked.
#[tokio::test]
async fn vm_generation_exposure_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-gen-42").await;
    h.seed_vm_desired_state("vm-gen-42").await;
    sqlx::query("UPDATE vm_desired_state SET desired_generation = 42 WHERE vm_id = 'vm-gen-42'")
        .execute(&h.pool)
        .await
        .expect("set vm desired generation");
    h.seed_vm("vm-no-desired").await;
    let token = h.seed_jwt_as("viewer").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::List {
            state: None,
            node: None,
            name: None,
            label: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm list succeeds with generation exposure");
    let items = list_items(&client, "/v1/vms").await;
    let generated = items
        .iter()
        .find(|item| item["vm_id"] == "vm-gen-42")
        .expect("generated VM in vm list");
    assert_eq!(generated["desired_generation"], serde_json::json!(42));
    let missing = items
        .iter()
        .find(|item| item["vm_id"] == "vm-no-desired")
        .expect("bare VM in vm list");
    assert_eq!(missing["desired_generation"], serde_json::json!(0));

    for (vm_id, expected) in [("vm-gen-42", 42), ("vm-no-desired", 0)] {
        vm::execute(
            &client,
            vm::VmCommands::Get {
                vm_id: vm_id.to_string(),
            },
            &OutputFormat::Json,
        )
        .await
        .expect("chvctl vm get succeeds with generation exposure");
        let detail = client
            .post("/v1/vms/get", &serde_json::json!({"vm_id": vm_id}))
            .await
            .expect("GET vm detail through CLI client");
        let summary = &detail["summary"];
        assert_eq!(summary["desired_generation"], serde_json::json!(expected));
        for forbidden in [
            "owner_id",
            "requested_by",
            "updated_by",
            "password_hash",
            "snapshot_path",
        ] {
            assert!(
                summary.get(forbidden).is_none(),
                "vm get must not leak {forbidden}: {summary}"
            );
        }
    }
    for item in &items {
        for forbidden in [
            "owner_id",
            "requested_by",
            "updated_by",
            "password_hash",
            "snapshot_path",
        ] {
            assert!(
                item.get(forbidden).is_none(),
                "vm list must not leak {forbidden}: {item}"
            );
        }
    }

    let anonymous = h.client(None);
    for (path, body) in [
        ("/v1/vms", serde_json::json!({"page": 1, "page_size": 50})),
        ("/v1/vms/get", serde_json::json!({"vm_id": "vm-gen-42"})),
    ] {
        let err = anonymous
            .post(path, &body)
            .await
            .expect_err("anonymous VM read must fail");
        assert!(
            matches!(err, CliError::Api { status: 401, .. }),
            "{path}: expected HTTP 401, got {err:?}"
        );
    }
}

/// `chvctl vm create` — GREEN. Field names (`name`, `cpu_count`,
/// `memory_bytes`, `image_ref`, `network_id`) are the BFF create_vm
/// contract; the create needs an enrolled node (the handler's
/// default-placement rule). §2.7(b) recorded the capability gap (no
/// `--node`/`--storage-class`/`--disk-size-gb`/`--cloud-init` flags) —
/// the DP9 flags landed with their own rows below.
#[tokio::test]
async fn vm_create_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-vm".to_string(),
            cpu: Some(2),
            memory: Some("512M".to_string()),
            image: Some("default".to_string()),
            network: Some("default".to_string()),
            node: None,
            placement: None,
            anti_affinity_group: None,
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm create against POST /v1/vms/create");

    // The VM actually landed (route + field names accepted end-to-end).
    let items = list_items(&client, "/v1/vms").await;
    let vm = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("contract-vm"))
        .expect("created VM is visible in vm list");
    // Optional-field probes (review round 1): `cpu_count`/`memory_bytes`
    // are optional-with-default in create_vm, so a BFF-side rename would
    // silently default them and keep a name-only check green. vm list
    // serves them display-formatted (cpu as a string, memory
    // human-readable) — assert the created shape round-tripped exactly
    // what chvctl sent (512M = 536870912 bytes = "512.0 MiB").
    assert_eq!(
        vm.get("cpu").and_then(Value::as_str),
        Some("2"),
        "cpu_count must round-trip — a BFF rename would silently default it"
    );
    assert_eq!(
        vm.get("memory").and_then(Value::as_str),
        Some("512.0 MiB"),
        "memory_bytes must round-trip — a BFF rename would silently default it"
    );
    // `image_ref`/`network_id` are also optional-with-default but are not
    // served by vm list (only cpu/memory are); they stay name-probed here
    // — the DP9 flags add their own rows with shape assertions below.
}

/// `chvctl vm create --placement` — cluster-1.0 E05. `least-allocated`
/// is the explicit opt-in to derived placement and must reach the BFF
/// as a `placement` block; `explicit` without `--node` is refused
/// client-side (the exact flags the operator sees, no round trip).
#[tokio::test]
async fn vm_create_placement_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token.clone()));

    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-vm-auto".to_string(),
            cpu: Some(1),
            memory: Some("512M".to_string()),
            image: Some("default".to_string()),
            network: Some("default".to_string()),
            node: None,
            placement: Some("least-allocated".to_string()),
            anti_affinity_group: Some("contract-web".to_string()),
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm create --placement least-allocated");

    let vm_id: String =
        sqlx::query_scalar("SELECT vm_id FROM vms WHERE display_name = 'contract-vm-auto'")
            .fetch_one(&h.pool)
            .await
            .expect("created VM row");
    let (chosen, policy): (String, String) =
        sqlx::query_as("SELECT chosen_node_id, policy FROM placement_decisions WHERE vm_id = ?")
            .bind(&vm_id)
            .fetch_one(&h.pool)
            .await
            .expect("placement decision row");
    assert_eq!(chosen, "n-1");
    assert_eq!(policy, "least-allocated");
    let group: String =
        sqlx::query_scalar("SELECT group_id FROM anti_affinity_members WHERE vm_id = ?")
            .bind(&vm_id)
            .fetch_one(&h.pool)
            .await
            .expect("anti-affinity membership");
    assert_eq!(group, "contract-web");

    let err = vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Create {
            name: "contract-vm-explicit".to_string(),
            cpu: None,
            memory: None,
            image: None,
            network: None,
            node: None,
            placement: Some("explicit".to_string()),
            anti_affinity_group: None,
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("explicit without --node must be refused client-side");
    assert!(
        matches!(err, CliError::Parse(ref message) if message.contains("requires --node")),
        "got {err:?}"
    );
}

/// `chvctl vm create --node --storage-class --disk-size-gb --cloud-init`
/// — GREEN (#372 DP9, design §2.7(b)). The flags map to the BFF
/// create_vm contract fields `node_id`/`storage_class`/`volume_size_gb`/
/// `cloud_init_userdata`; the node's inventory advertises `["local"]`,
/// so #516's create-side capability check accepts the offered class.
/// Shape probes mirror the base row: a BFF-side rename of any of the
/// four field names would silently default it and fail the round-trip
/// assertions below. The `--storage-class` input deliberately carries a
/// trailing space: the Create arm trims the flag value before
/// validating and before sending (parity with the BFF's own
/// trim-before-check — e.g. a shell tab-completion trailing space), and
/// this row is the trim's end-to-end pin — dropping the arm's trim
/// flips this row red (the exact-match client-side validator rejects
/// the untrimmed value; #519 second-pass review NIT).
#[tokio::test]
async fn vm_create_storage_class_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-local", &["local"])
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-vm-local".to_string(),
            cpu: Some(1),
            memory: Some("512M".to_string()),
            image: Some("default".to_string()),
            network: Some("default".to_string()),
            node: Some("n-local".to_string()),
            placement: None,
            anti_affinity_group: None,
            // Trailing whitespace ON PURPOSE — see the doc comment: the
            // trimmed value ("local") is what must reach the wire and
            // the journaled boot volume.
            storage_class: Some("local ".to_string()),
            disk_size_gb: Some(5),
            cloud_init: Some("#cloud-config\n".to_string()),
            boot_mode: None,
            cmdline: None,
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm create --storage-class local against POST /v1/vms/create");

    // `node_id` round-trips through vm list.
    let items = list_items(&client, "/v1/vms").await;
    let vm = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("contract-vm-local"))
        .expect("created VM is visible in vm list");
    assert_eq!(
        vm.get("node_id").and_then(Value::as_str),
        Some("n-local"),
        "node_id must round-trip — a BFF rename would fall back to default placement"
    );
    // `storage_class`/`volume_size_gb`/`cloud_init_userdata` are not
    // served by vm list — assert the journaled rows directly (the
    // create tx writes volumes + vm_desired_state).
    let class: Option<String> = sqlx::query_scalar(
        "SELECT storage_class FROM volumes WHERE display_name = 'contract-vm-local-disk'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("boot volume row");
    assert_eq!(
        class.as_deref(),
        Some("local"),
        "storage_class must round-trip onto the boot volume"
    );
    let capacity: Option<i64> = sqlx::query_scalar(
        "SELECT capacity_bytes FROM volumes WHERE display_name = 'contract-vm-local-disk'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("boot volume capacity");
    assert_eq!(
        capacity,
        Some(5 * 1024 * 1024 * 1024),
        "volume_size_gb must round-trip (5 GiB)"
    );
    let userdata: Option<String> = sqlx::query_scalar(
        "SELECT cloud_init_userdata FROM vm_desired_state \
         WHERE vm_id = (SELECT vm_id FROM vms WHERE display_name = 'contract-vm-local')",
    )
    .fetch_one(&h.pool)
    .await
    .expect("vm desired state row");
    assert_eq!(
        userdata.as_deref(),
        Some("#cloud-config\n"),
        "cloud_init_userdata must round-trip"
    );
}

/// `chvctl vm create --storage-class lvm` on a node that reports only
/// `["local"]` — the DP9 REJECTION row, mirroring the BFF-tier
/// `vm_create_storage_class.rs` tests at the contract tier: #516's
/// create-side capability check rejects the unoffered class with 400
/// BEFORE the create transaction, so nothing is journaled.
#[tokio::test]
async fn vm_create_storage_class_rejection_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-local", &["local"])
        .await;
    let token = h.seed_jwt_as("operator").await;

    // `lvm` is a valid DP3 vocabulary class, so it passes chvctl's
    // client-side check and the rejection comes from the BFF.
    let result = vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Create {
            name: "contract-vm-lvm".to_string(),
            cpu: Some(1),
            memory: Some("512M".to_string()),
            image: Some("default".to_string()),
            network: Some("default".to_string()),
            node: Some("n-local".to_string()),
            placement: None,
            anti_affinity_group: None,
            storage_class: Some("lvm".to_string()),
            disk_size_gb: Some(5),
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await;
    // cluster-1.0 E05: the placement predicate owns storage-class binding,
    // and the contract maps an unsatisfiable placement to HTTP 409 with
    // `PLACEMENT_UNSATISFIABLE` (not the old pre-transaction 400).
    assert_api_error(result, 409);

    // A rejected create journals nothing (every table the create tx
    // writes — the `vm_create_storage_class.rs` discipline).
    for table in [
        "vms",
        "vm_desired_state",
        "volumes",
        "volume_desired_state",
        "operations",
    ] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&h.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "a rejected create must not journal {table}");
    }
}

/// `chvctl vm start` — GREEN; forwarded to the mutation service.
#[tokio::test]
async fn vm_start_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Start {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm start against POST /v1/vms/mutate");
    h.mutations.assert_recorded("mutate_vm:vm-1:start:false");
}

/// `chvctl vm stop` — GREEN; forwarded to the mutation service.
#[tokio::test]
async fn vm_stop_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Stop {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm stop against POST /v1/vms/mutate");
    h.mutations.assert_recorded("mutate_vm:vm-1:stop:false");
}

/// `chvctl vm reboot` — GREEN; the wire action is `restart` (the BFF's
/// mutation vocabulary), forwarded to the mutation service.
#[tokio::test]
async fn vm_reboot_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Reboot {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm reboot against POST /v1/vms/mutate");
    h.mutations.assert_recorded("mutate_vm:vm-1:restart:false");
}

/// #1249: `chvctl vm nmi` requires confirmation, sends the exact NMI body
/// with a fresh safe operation id per invocation, and forwards it as admin.
#[tokio::test]
async fn vm_nmi_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));

    for _ in 0..2 {
        vm::execute_with_confirmation(
            &client,
            vm::VmCommands::Nmi {
                vm_id: "vm-1".to_string(),
            },
            &OutputFormat::Json,
            &Confirmation::scripted(false, "vm-1\n"),
        )
        .await
        .expect("confirmed chvctl vm nmi against POST /v1/vms/mutate");
    }

    let bodies = h.request_bodies("POST", "/v1/vms/mutate");
    assert_eq!(
        bodies.len(),
        2,
        "two confirmed invocations send two requests"
    );
    let mut operation_ids = Vec::new();
    for body in &bodies {
        assert_eq!(body["vm_id"], "vm-1");
        assert_eq!(body["action"], "nmi");
        assert_eq!(body["force"], false);
        let operation_id = body["operation_id"]
            .as_str()
            .expect("operation_id is a string");
        assert!(operation_id.starts_with("nmi-"), "{body}");
        chv_common::validate_safe_id(operation_id).expect("operation_id is safe");
        operation_ids.push(operation_id.to_string());
    }
    assert_ne!(
        operation_ids[0], operation_ids[1],
        "each invocation must use a fresh operation id"
    );
    let calls = h.mutations.calls();
    assert_eq!(calls.len(), 2, "exactly two mutation calls: {calls:?}");
    assert!(
        calls[0].starts_with("mutate_vm_nmi:vm-1:nmi:false:nmi-"),
        "{calls:?}"
    );
    assert!(calls[0].ends_with(&operation_ids[0]), "{calls:?}");
    assert!(calls[1].ends_with(&operation_ids[1]), "{calls:?}");
}

/// #1249: an unconfirmed NMI (non-TTY or mismatched scripted answer) is
/// refused locally with zero HTTP requests or mutation calls.
#[tokio::test]
async fn vm_nmi_requires_confirmation_before_any_request() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));

    let refused = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nmi {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::non_interactive(),
    )
    .await
    .expect_err("non-TTY NMI without --yes must refuse");
    assert!(refused.to_string().contains("--yes"), "{refused}");

    let mismatched = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nmi {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::scripted(false, "vm-2\n"),
    )
    .await
    .expect_err("mismatched typed name must refuse");
    assert!(
        mismatched.to_string().contains("did not match"),
        "{mismatched}"
    );
    assert_eq!(h.request_count(), 0, "refusals must send zero requests");
    assert!(h.mutations.calls().is_empty(), "refusals must not mutate");
}

/// #1249: NMI is admin-only at the BFF; an operator token is refused with
/// 403 before the mutation service or any guest operation is reached.
#[tokio::test]
async fn vm_nmi_operator_is_forbidden_by_bff() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let result = vm::execute_with_confirmation(
        &h.client(Some(token)),
        vm::VmCommands::Nmi {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::scripted(false, "vm-1\n"),
    )
    .await;
    assert_api_error(result, 403);
    assert!(
        h.mutations.calls().is_empty(),
        "operator NMI must not reach the mutation service"
    );
}

/// `chvctl vm delete` — GREEN. The delete is a BFF-internal journaled
/// path (tombstone + operation row), not a mutation-service forward.
#[tokio::test]
async fn vm_delete_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute_with_confirmation(
        &h.client(Some(token)),
        vm::VmCommands::Delete {
            vm_id: "vm-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm delete against POST /v1/vms/delete");
}

/// `chvctl vm migrate --pause-first` — GREEN; forwarded to the mutation
/// service with the `target_node_id` field name (this is the path
/// `migrate start` should delegate to — design §2.3). Issue #656 makes
/// pause-first mandatory, so the only positive row sends `true`.
#[tokio::test]
async fn vm_migrate_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Migrate {
            vm_id: "vm-1".to_string(),
            to: "n-2".to_string(),
            pause_first: true,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm migrate --pause-first against POST /v1/vms/mutate");
    h.mutations
        .assert_recorded("migrate_vm:vm-1:n-2:pause_first");
}

/// Issue #656: `chvctl vm migrate` without `--pause-first` fails closed
/// client-side. The live path must never reach the BFF (no mutation call
/// recorded), and the error must tell the operator to pass the flag.
#[tokio::test]
async fn vm_migrate_without_pause_first_is_rejected_locally() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    let err = vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Migrate {
            vm_id: "vm-1".to_string(),
            to: "n-2".to_string(),
            pause_first: false,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("the live migration path must fail closed");
    match err {
        CliError::Usage(msg) => assert!(
            msg.contains("#394") && msg.contains("--pause-first"),
            "the local rejection must explain the gate and remedy: {msg}"
        ),
        other => panic!("expected a usage error, got {other:?}"),
    }
    assert!(
        h.mutations.calls().is_empty(),
        "no HTTP mutation may be recorded for a locally rejected live migration: {:?}",
        h.mutations.calls()
    );
}

/// `chvctl vm migrate --pause-first` — the issue #394 Option C opt-in
/// must survive the whole thread: CLI flag → mutate body → BFF handler
/// → mutation service.
#[tokio::test]
async fn vm_migrate_pause_first_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Migrate {
            vm_id: "vm-1".to_string(),
            to: "n-2".to_string(),
            pause_first: true,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm migrate --pause-first against POST /v1/vms/mutate");
    h.mutations
        .assert_recorded("migrate_vm:vm-1:n-2:pause_first");
}

/// Issue #1247: `chvctl vm migrate` forwards optional advanced tuning fields
/// on the existing migrate body while leaving all other behavior unchanged.
#[tokio::test]
async fn vm_migrate_tuning_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Migrate {
            vm_id: "vm-1".to_string(),
            to: "n-2".to_string(),
            pause_first: true,
            downtime_ms: Some(750),
            timeout_s: Some(120),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm migrate --pause-first with tuning");
    h.mutations
        .assert_recorded("migrate_vm:vm-1:n-2:pause_first");
    h.mutations
        .assert_recorded("migrate_tuning:downtime_ms=Some(750):timeout_s=Some(120)");
    let bodies = h.request_bodies("POST", "/v1/vms/mutate");
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["downtime_ms"], serde_json::json!(750));
    assert_eq!(bodies[0]["timeout_s"], serde_json::json!(120));
}

/// Issue #1247: omitted tuning flags preserve the pre-#1247 request body
/// shape (keys absent, not zero/defaulted).
#[tokio::test]
async fn vm_migrate_omitted_tuning_leaves_body_unchanged() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Migrate {
            vm_id: "vm-1".to_string(),
            to: "n-2".to_string(),
            pause_first: true,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm migrate --pause-first without tuning");
    let bodies = h.request_bodies("POST", "/v1/vms/mutate");
    assert_eq!(bodies.len(), 1);
    assert!(
        !bodies[0].as_object().unwrap().contains_key("downtime_ms"),
        "omitted downtime_ms must not be synthesized: {}",
        bodies[0]
    );
    assert!(
        !bodies[0].as_object().unwrap().contains_key("timeout_s"),
        "omitted timeout_s must not be synthesized: {}",
        bodies[0]
    );
    assert!(
        !h.mutations
            .calls()
            .iter()
            .any(|call| call.starts_with("migrate_tuning:")),
        "omitted tuning must not be forwarded as explicit tuning: {:?}",
        h.mutations.calls()
    );
}

/// Issue #1247: invalid tuning is rejected locally before any HTTP request or
/// mutation dispatch.
#[tokio::test]
async fn vm_migrate_invalid_tuning_is_rejected_locally() {
    for (label, downtime_ms, timeout_s) in [
        ("zero downtime", Some(0), None),
        ("zero timeout", None, Some(0)),
    ] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        let token = h.seed_jwt_as("operator").await;

        let err = vm::execute(
            &h.client(Some(token)),
            vm::VmCommands::Migrate {
                vm_id: "vm-1".to_string(),
                to: "n-2".to_string(),
                pause_first: true,
                downtime_ms,
                timeout_s,
            },
            &OutputFormat::Json,
        )
        .await
        .expect_err(label);
        match err {
            CliError::Usage(msg) => assert!(
                msg.contains("invalid migration tuning"),
                "{label} rejection must explain tuning: {msg}"
            ),
            other => panic!("{label}: expected a usage error, got {other:?}"),
        }
        assert!(
            h.request_bodies("POST", "/v1/vms/mutate").is_empty(),
            "{label}: invalid tuning must issue no HTTP request"
        );
        assert!(
            h.mutations.calls().is_empty(),
            "{label}: invalid tuning must not dispatch a mutation: {:?}",
            h.mutations.calls()
        );
    }
}

/// `chvctl vm resize` — GREEN (`cpu_count` / `memory_bytes` field names).
#[tokio::test]
async fn vm_resize_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm_stopped("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Resize {
            vm_id: "vm-1".to_string(),
            cpu: Some(4),
            memory: Some("1G".to_string()),
            balloon_size: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm resize against POST /v1/vms/resize");
}

/// `chvctl vm resize --cpu` — #1001: a single dimension is a first-class
/// resize. The row pins the command's own wire shape (only `cpu_count`; the
/// omitted dimension is NOT fabricated as `0`), the BFF's persisted outcome
/// for that payload (cpu moved, memory left at the seeded 2 GiB), the
/// args-hashed operation key derived from the RESOLVED pair, and a summary
/// that names only the dimension that moved.
#[tokio::test]
async fn vm_resize_cpu_only_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm_stopped("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Resize {
            vm_id: "vm-1".to_string(),
            cpu: Some(4),
            memory: None,
            balloon_size: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm resize --cpu against POST /v1/vms/resize");

    let exchanges = h.resize_exchanges();
    assert_eq!(
        exchanges.len(),
        1,
        "exactly one resize exchange so far: {exchanges:?}"
    );
    let (payload, response) = &exchanges[0];
    assert_eq!(payload["vm_id"], "vm-1");
    assert_eq!(payload["cpu_count"], 4);
    assert!(
        payload.get("memory_bytes").is_none(),
        "the CLI must not fabricate the omitted dimension: {payload}"
    );

    let resources: (i64, i64) =
        sqlx::query_as("SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = ?")
            .bind("vm-1")
            .fetch_one(&h.pool)
            .await
            .expect("read resized desired state");
    assert_eq!(
        resources,
        (4, 2_147_483_648),
        "only cpu_count may move; memory keeps its seeded value"
    );

    assert_eq!(
        response["summary"], "Resizing VM 'vm-1' to 4 vCPU",
        "the summary must not claim the memory it left alone"
    );
    let task_id = response["task_id"].as_str().expect("task_id");
    let key: String =
        sqlx::query_scalar("SELECT idempotency_key FROM operations WHERE operation_id = ?")
            .bind(task_id)
            .fetch_one(&h.pool)
            .await
            .expect("read resize operation key");
    assert_eq!(
        key, "resize-vm-vm-1-4-2147483648",
        "the key must hash the resolved memory value, not 0"
    );
}

/// `chvctl vm resize --memory` — #1001: the memory-only twin. Memory moves,
/// the cpu count keeps its seeded value, and both the key and the summary
/// reflect that.
#[tokio::test]
async fn vm_resize_memory_only_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm_stopped("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Resize {
            vm_id: "vm-1".to_string(),
            cpu: None,
            memory: Some("1G".to_string()),
            balloon_size: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm resize --memory against POST /v1/vms/resize");

    let exchanges = h.resize_exchanges();
    assert_eq!(
        exchanges.len(),
        1,
        "exactly one resize exchange so far: {exchanges:?}"
    );
    let (payload, response) = &exchanges[0];
    assert_eq!(payload["vm_id"], "vm-1");
    assert_eq!(payload["memory_bytes"], 1_073_741_824_i64);
    assert!(
        payload.get("cpu_count").is_none(),
        "the CLI must not fabricate the omitted dimension: {payload}"
    );

    let resources: (i64, i64) =
        sqlx::query_as("SELECT cpu_count, memory_bytes FROM vm_desired_state WHERE vm_id = ?")
            .bind("vm-1")
            .fetch_one(&h.pool)
            .await
            .expect("read resized desired state");
    assert_eq!(
        resources,
        (2, 1_073_741_824),
        "only memory_bytes may move; the cpu count keeps its seeded value"
    );

    assert_eq!(
        response["summary"], "Resizing VM 'vm-1' to 1073741824 bytes memory",
        "the summary must not claim the cpu count it left alone"
    );
    let task_id = response["task_id"].as_str().expect("task_id");
    let key: String =
        sqlx::query_scalar("SELECT idempotency_key FROM operations WHERE operation_id = ?")
            .bind(task_id)
            .fetch_one(&h.pool)
            .await
            .expect("read resize operation key");
    assert_eq!(
        key, "resize-vm-vm-1-2-1073741824",
        "the key must hash the resolved cpu value, not 0"
    );
}

/// `chvctl vm import <name> --file <qcow2>` — GREEN (#532, the route's
/// first in-tree client). The command's request shape is the route's
/// whole contract: multipart POST `/v1/vms/import` with a `name` text
/// field and a `file` binary field, PLUS the non-empty `x-csrf-token`
/// header the #531 CSRF gate requires on multipart (chvctl's only
/// multipart request — every other mutation is JSON, which the gate
/// admits on content type alone). The row pins, through the command's
/// own wire path: the header presence (captured by the harness
/// middleware on the command's actual request — the one thing a
/// client regression could silently drop, and the exact 403 the gate
/// answers without it is pinned by the rejection row below), the
/// part names and content (the journaled `display_name` rows for the
/// `name` field; the byte-identical written disk for the `file`
/// field), the #386/#481 ownership stamping (the importing operator
/// on the vm, volume, and operation rows), the journaled row shapes
/// (the `-disk` volume at the uploaded byte count, attached to the
/// imported VM; the Accepted `CreateVm` operation keyed
/// `import-vm-{vm_id}`), and the response shape — pinned through a
/// re-drive of the command's own client method (`post_multipart`,
/// the `volume_delete_row` re-drive discipline; unlike that route
/// the import is not idempotent, so the re-drive uses a fresh name
/// and asserts the journal grew by exactly one of each row).
#[tokio::test]
async fn vm_import_row() {
    let h = Harness::start().await;
    h.seed_healthy_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    // The upload: a real on-disk qcow2 file — the operator's actual
    // path (the command reads --file from disk).
    let dir = tempfile::tempdir().expect("import upload tempdir");
    let disk = dir.path().join("disk.qcow2");
    std::fs::write(&disk, qcow2_bytes()).expect("write upload file");

    vm::execute(
        &client,
        vm::VmCommands::Import {
            name: "imported-vm".to_string(),
            file: disk.to_string_lossy().to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm import against POST /v1/vms/import");

    // The command's own wire shape (#531's gate contract, captured on
    // the command's actual request): multipart content type plus a
    // NON-EMPTY x-csrf-token header — the one thing the gate adds for
    // multipart. Dropping the header from the client flips this red.
    let requests = h.import_requests();
    assert_eq!(
        requests.len(),
        1,
        "exactly one import request so far: {requests:?}"
    );
    assert!(
        requests[0].0.starts_with("multipart/form-data"),
        "the import request must be multipart: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .1
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty()),
        "the command's client must send the non-empty x-csrf-token the gate requires: {:?}",
        requests[0]
    );

    // The journaled row shapes (the #386/#481 ownership stamping, the
    // `volume_delete_row` discipline): the VM stamped with the
    // importing operator — and its display_name is the `name` part's
    // pin (a mis-keyed part would have 400'd "missing name").
    let (vm_id, vm_owner): (String, String) =
        sqlx::query_as("SELECT vm_id, owner_id FROM vms WHERE display_name = 'imported-vm'")
            .fetch_one(&h.pool)
            .await
            .expect("imported vm row");
    assert_eq!(
        vm_owner, "u-operator",
        "the import must stamp the importing operator on the vm row (#386)"
    );

    // Its disk volume: the derived `-disk` display name, the uploaded
    // byte count as the capacity, the same owner, attached to the
    // imported VM.
    let (volume_id, vol_owner, capacity): (String, String, i64) = sqlx::query_as(
        "SELECT volume_id, owner_id, capacity_bytes FROM volumes WHERE display_name = 'imported-vm-disk'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("imported volume row");
    assert_eq!(
        vol_owner, "u-operator",
        "the import must stamp the importing operator on the volume row (#386)"
    );
    assert_eq!(
        capacity,
        qcow2_bytes().len() as i64,
        "the volume capacity must be the uploaded file's size"
    );
    let (attached_vm, vds_status): (String, String) = sqlx::query_as(
        "SELECT attached_vm_id, desired_status FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&h.pool)
    .await
    .expect("imported volume desired state");
    assert_eq!(
        attached_vm, vm_id,
        "the imported disk attaches to the imported VM"
    );
    assert_eq!(
        vds_status, "Pending",
        "the imported volume's desired status is Pending"
    );

    // The Accepted CreateVm operation with the handler's idempotency
    // key, stamped with the importing operator.
    let (op_type, op_status, op_requester, op_key): (String, String, String, String) =
        sqlx::query_as(
            "SELECT operation_type, status, requested_by, idempotency_key \
             FROM operations WHERE resource_kind = 'vm' AND resource_id = ?",
        )
        .bind(&vm_id)
        .fetch_one(&h.pool)
        .await
        .expect("import operation row");
    assert_eq!(op_type, "CreateVm");
    assert_eq!(op_status, "Accepted");
    assert_eq!(op_requester, "u-operator");
    assert_eq!(op_key, format!("import-vm-{vm_id}"));

    // The `file` part's content pin: the uploaded image lands under
    // the agent runtime dir byte-identical to what --file held.
    let written = tokio::fs::read(
        h.agent_runtime_dir
            .join("vms")
            .join(&vm_id)
            .join("disk.qcow2"),
    )
    .await
    .expect("the uploaded image lands under the agent runtime dir");
    assert_eq!(
        written,
        qcow2_bytes(),
        "the written disk must be byte-identical to the uploaded file part"
    );

    // The response shape (the command only prints; the row re-drives
    // the command's own client method with a fresh name — the import
    // is not idempotent, so a re-drive is a second VM, and the row
    // asserts the journal grew by exactly one of each row).
    let resp = client
        .post_multipart(
            "/v1/vms/import",
            "imported-vm-2",
            "disk.qcow2",
            qcow2_bytes(),
        )
        .await
        .expect("re-drive of the command's multipart client method");
    assert_eq!(
        resp.get("name").and_then(Value::as_str),
        Some("imported-vm-2"),
        "the import response must round-trip the name: {resp}"
    );
    assert!(
        resp.get("id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "the import response must carry the server-minted id: {resp}"
    );
    assert_eq!(
        resp.get("image_id").and_then(Value::as_str),
        Some("imported"),
        "the import response must carry the imported-image sentinel: {resp}"
    );
    assert_eq!(
        resp.get("desired_state").and_then(Value::as_str),
        Some("Pending"),
        "the import response must carry the Pending desired state: {resp}"
    );
    assert!(
        resp.get("disk_path")
            .and_then(Value::as_str)
            .is_some_and(|s| s.ends_with("disk.qcow2")),
        "the import response must carry the written disk path: {resp}"
    );
    assert_eq!(
        journal_counts(&h.pool).await,
        (2, 2, 2),
        "the re-drive journaled exactly one more of each row"
    );
    // Both captured requests carried the gate's marker (the re-drive
    // goes through the same client method the command used).
    for (content_type, csrf) in &h.import_requests() {
        assert!(content_type.starts_with("multipart/form-data"));
        assert!(
            csrf.as_deref().is_some_and(|v| !v.trim().is_empty()),
            "every import request through the client must carry the marker"
        );
    }

    // Observability: the imported VM renders in `vm list` with the
    // display columns chvctl prints (the §2.7(a) guard).
    let items = list_items(&client, "/v1/vms").await;
    assert!(items
        .iter()
        .any(|i| i.get("name").and_then(Value::as_str) == Some("imported-vm")));
    assert_columns_present(
        &items,
        &["vm_id", "name", "power_state", "node_id", "cpu", "memory"],
    );
}

/// `POST /v1/vms/import` multipart WITHOUT the `x-csrf-token` header —
/// the #531 gate's rejection, pinned at the same listener the command
/// talks to (#532). The request is shaped exactly like the command's
/// (same `name`/`file` parts, same fully valid operator JWT) minus the
/// one header the client sends — so a 403 here is provably the CSRF
/// layer, not auth, and a future client regression (dropping the
/// header) fails loudly as `403 CSRF_REJECTED` instead of being
/// misattributed to auth (the #532 issue's exact risk). The blank
/// header is pinned too: the gate requires NON-EMPTY. The header's
/// presence on the command's own path is pinned by `vm_import_row`'s
/// capture — this row pins what its absence buys.
#[tokio::test]
async fn vm_import_csrf_rejection_row() {
    let h = Harness::start().await;
    h.seed_healthy_node().await;
    let token = h.seed_jwt_as("operator").await;

    // The command's multipart shape minus the CSRF marker: a raw
    // reqwest request (the client method under test always sends the
    // header — that presence is pinned by vm_import_row's capture).
    let http = reqwest::Client::new();
    for csrf_header in [None, Some("   ")] {
        let file_part = reqwest::multipart::Part::bytes(qcow2_bytes())
            .file_name("disk.qcow2")
            .mime_str("application/octet-stream")
            .expect("static mime type");
        let form = reqwest::multipart::Form::new()
            .text("name", "csrf-less-vm")
            .part("file", file_part);
        let mut req = http
            .post(format!("{}/v1/vms/import", h.url))
            .header("Authorization", format!("Bearer {token}"));
        if let Some(marker) = csrf_header {
            req = req.header("x-csrf-token", marker);
        }
        let resp = req
            .multipart(form)
            .send()
            .await
            .expect("multipart POST without the CSRF marker");
        assert_eq!(
            resp.status().as_u16(),
            403,
            "a multipart import without a usable CSRF marker must be rejected before routing"
        );
        let body: Value = resp.json().await.expect("rejection body");
        assert_eq!(
            body.get("code").and_then(Value::as_str),
            Some("CSRF_REJECTED"),
            "the rejection must name the CSRF layer: {body}"
        );
    }

    // The gate fired before the handler: nothing journaled, even
    // though the JWT was fully valid (the rejection is the CSRF
    // layer's, not auth's). The same JWT succeeds on a JSON route —
    // making that attribution airtight rather than contextual
    // (review-folded: the gate runs before auth, so the 403 alone
    // would not distinguish a CSRF rejection from an auth failure).
    let json_resp = http
        .post(format!("{}/v1/tasks", h.url))
        .header("Authorization", format!("Bearer {token}"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("JSON probe with the same JWT");
    assert_eq!(
        json_resp.status().as_u16(),
        200,
        "the same JWT must succeed on a JSON route — isolating the 403 to the CSRF layer"
    );
    assert_eq!(
        journal_counts(&h.pool).await,
        (0, 0, 0),
        "a CSRF-rejected import must not journal anything"
    );

    // And the harness saw exactly the two rejected requests, neither
    // carrying a usable marker (absent / blank).
    let requests = h.import_requests();
    assert_eq!(
        requests.len(),
        2,
        "exactly the two probe requests: {requests:?}"
    );
    for (content_type, csrf) in &requests {
        assert!(content_type.starts_with("multipart/form-data"));
        assert!(
            csrf.as_deref().is_none_or(|v| v.trim().is_empty()),
            "neither rejection carried a usable marker: {requests:?}"
        );
    }
}

/// `chvctl vm import` with a non-qcow2 file — the `file` part's
/// CONTENT contract: the handler checks the qcow2 magic on the
/// uploaded bytes, so a file that is not a qcow2 image is a loud 400
/// naming it (surfaced verbatim through the command's error path),
/// and nothing is journaled. Discriminating against a mis-wired
/// client: if the bytes went under the wrong part (or the handler
/// stopped reading the magic), the message this row matches changes
/// ("missing file or file too small to be qcow2" / a 200).
#[tokio::test]
async fn vm_import_non_qcow2_rejection_row() {
    let h = Harness::start().await;
    h.seed_healthy_node().await;
    let token = h.seed_jwt_as("operator").await;

    let dir = tempfile::tempdir().expect("import upload tempdir");
    let disk = dir.path().join("not-qcow2.img");
    std::fs::write(&disk, b"\x00\x00\x00\x00definitely-not-qcow2").expect("write non-qcow2 file");

    let result = vm::execute(
        &h.client(Some(token)),
        vm::VmCommands::Import {
            name: "not-qcow2-vm".to_string(),
            file: disk.to_string_lossy().to_string(),
        },
        &OutputFormat::Json,
    )
    .await;
    match &result {
        Err(CliError::Api { status, message }) => {
            assert_eq!(*status, 400, "a non-qcow2 upload rejects with 400");
            assert!(
                message.contains("not a valid qcow2 image"),
                "the 400 the CLI surfaces must name the qcow2 magic check: {message}"
            );
        }
        other => panic!("expected the non-qcow2 400, got {other:?}"),
    }
    assert_eq!(
        journal_counts(&h.pool).await,
        (0, 0, 0),
        "a rejected import must not journal anything"
    );
}

// ---------------------------------------------------------------------------
// Rows — node (all GREEN at main)
// ---------------------------------------------------------------------------

/// `chvctl node list` — GREEN. Columns match `handlers/nodes.rs`.
#[tokio::test]
async fn node_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    node::execute(&client, node::NodeCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl node list against POST /v1/nodes");

    let items = list_items(&client, "/v1/nodes").await;
    assert_columns_present(
        &items,
        &[
            "node_id",
            "name",
            "state",
            "health",
            "schedulable",
            "cpu",
            "memory",
        ],
    );
}

/// `chvctl node get <id>` — GREEN.
#[tokio::test]
async fn node_get_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;

    node::execute(
        &h.client(Some(token)),
        node::NodeCommands::Get {
            node_id: "n-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl node get against POST /v1/nodes/get");
}

/// `chvctl node drain` — GREEN; forwarded to the mutation service.
#[tokio::test]
async fn node_drain_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;

    node::execute(
        &h.client(Some(token)),
        node::NodeCommands::Drain {
            node_id: "n-1".to_string(),
            allow_workload_stop: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl node drain against POST /v1/nodes/mutate");
    h.mutations.assert_recorded("mutate_node:n-1:drain");
    h.mutations.assert_recorded("drain_node:n-1:false");
}

/// `chvctl node maintenance --enable` — GREEN; action
/// `enter_maintenance` forwarded to the mutation service.
#[tokio::test]
async fn node_maintenance_enter_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;

    node::execute(
        &h.client(Some(token)),
        node::NodeCommands::Maintenance {
            node_id: "n-1".to_string(),
            enable: true,
            force: false,
            reason: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl node maintenance (enter) against POST /v1/nodes/mutate");
    h.mutations
        .assert_recorded("mutate_node:n-1:enter_maintenance");
    h.mutations.assert_recorded("enter_maintenance:n-1:false:");
}

/// `chvctl node maintenance` (no --enable) — GREEN; action
/// `exit_maintenance` forwarded to the mutation service.
#[tokio::test]
async fn node_maintenance_exit_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;

    node::execute(
        &h.client(Some(token)),
        node::NodeCommands::Maintenance {
            node_id: "n-1".to_string(),
            enable: false,
            force: false,
            reason: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl node maintenance (exit) against POST /v1/nodes/mutate");
    h.mutations
        .assert_recorded("mutate_node:n-1:exit_maintenance");
}

/// `chvctl node pause` / `resume` — GREEN; actions forwarded to the
/// mutation service.
#[tokio::test]
async fn node_pause_and_resume_rows() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    node::execute(
        &client,
        node::NodeCommands::Pause {
            node_id: "n-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl node pause against POST /v1/nodes/mutate");
    node::execute(
        &client,
        node::NodeCommands::Resume {
            node_id: "n-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl node resume against POST /v1/nodes/mutate");
    h.mutations
        .assert_recorded("mutate_node:n-1:pause_scheduling");
    h.mutations
        .assert_recorded("mutate_node:n-1:resume_scheduling");
}

/// `chvctl node remove` — admin-only destructive action forwarded to the
/// mutation service with the stop opt-in and reason.
#[tokio::test]
async fn node_remove_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("admin").await;

    node::execute_with_confirmation(
        &h.client(Some(token)),
        node::NodeCommands::Remove {
            node_id: "n-1".to_string(),
            allow_workload_stop: true,
            reason: "retire hardware".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl node remove against POST /v1/nodes/mutate");
    h.mutations.assert_recorded("mutate_node:n-1:remove");
    h.mutations
        .assert_recorded("remove_node:n-1:true:retire hardware");
}

/// `chvctl node revoke-certificate` — GREEN (#661). Revokes the node's
/// recorded serial, is idempotent on a second call, and writes exactly one
/// denylist row.
#[tokio::test]
async fn node_revoke_certificate_row() {
    let h = Harness::start().await;
    h.seed_node_with_serial("n-1", "0a3f7b2c").await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));

    let command = || node::NodeCommands::RevokeCertificate {
        node_id: "n-1".to_string(),
        certificate_serial: None,
        reason: "host compromise".to_string(),
        expires_at: None,
    };

    node::execute_with_confirmation(
        &client,
        command(),
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl node revoke-certificate against POST /v1/nodes/revoke-certificate");
    node::execute_with_confirmation(
        &client,
        command(),
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("repeat revocation must be idempotent");

    let repo = chv_controlplane_store::CertificateRevocationRepository::new(h.pool.clone());
    let rows = repo.list_for_node("n-1").await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].certificate_serial, "0a3f7b2c");
    assert_eq!(rows[0].reason, "host compromise");
}

/// `chvctl node join-token create|list|revoke` — #1350. Admin-only enrollment
/// token flow against the real BFF handlers: one-time secret output, non-secret
/// list, and revoke future joins without touching enrolled nodes.
#[tokio::test]
async fn node_join_token_create_list_revoke_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("admin").await;

    async fn run_chvctl_ok(url: &str, token: &str, args: &[&str]) -> String {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env(
                "XDG_CONFIG_HOME",
                "/nonexistent/chvctl-join-token-output-test",
            )
            .args([
                "--server",
                url,
                "--token",
                token,
                "--allow-version-mismatch",
            ])
            .args(args)
            .output()
            .await
            .unwrap_or_else(|e| panic!("run chvctl {args:?}: {e}"));
        assert!(
            out.status.success(),
            "{args:?}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    let created = run_chvctl_ok(
        &h.url,
        &token,
        &[
            "node",
            "join-token",
            "create",
            "--label",
            "rack-a",
            "--ttl",
            "30m",
            "--max-uses",
            "2",
            "--intended-node-id",
            "hv-02",
        ],
    )
    .await;
    assert!(created.contains("shown once"), "{created}");
    assert!(created.contains("chv_jtok_"), "{created}");
    assert!(created.contains("CP server CA SHA-256:"), "{created}");
    assert!(created.contains("One-liner"), "{created}");
    assert!(created.contains("--node-id 'hv-02'"), "{created}");
    let plaintext = created
        .lines()
        .find_map(|line| line.strip_prefix("Join token (shown once; store securely): "))
        .expect("create output token line")
        .trim()
        .to_string();
    assert!(plaintext.starts_with("chv_jtok_"));
    assert_eq!(plaintext.len(), "chv_jtok_".len() + 64);

    let (token_id, stored_hash): (String, String) = sqlx::query_as(
        "SELECT token_id, token_hash FROM node_join_tokens WHERE intended_node_id = 'hv-02'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("read join token row");
    assert_eq!(stored_hash, chv_common::sha256_hex(&plaintext));
    assert_ne!(stored_hash, plaintext);

    let listed = run_chvctl_ok(
        &h.url,
        &token,
        &["node", "join-token", "list", "--output", "json"],
    )
    .await;
    let list_json: serde_json::Value = serde_json::from_str(listed.trim()).expect("list JSON");
    let rows = list_json.as_array().expect("join token list array");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("token_id").and_then(|v| v.as_str()),
        Some(token_id.as_str())
    );
    assert_eq!(
        rows[0].get("label").and_then(|v| v.as_str()),
        Some("rack-a")
    );
    assert!(!listed.contains(&plaintext), "list leaked token material");
    assert!(rows[0].get("token").is_none());
    assert!(rows[0].get("token_hash").is_none());

    let revoked = run_chvctl_ok(
        &h.url,
        &token,
        &[
            "node",
            "join-token",
            "revoke",
            &token_id,
            "--reason",
            "lot changed",
        ],
    )
    .await;
    assert!(revoked.contains("revoked"), "{revoked}");
    let revoked_at: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM node_join_tokens WHERE token_id = ?")
            .bind(&token_id)
            .fetch_one(&h.pool)
            .await
            .expect("read token");
    assert!(revoked_at.is_some());

    // Non-admin attempts fail at the server role gate.
    let viewer_token = h.seed_jwt_as("viewer").await;
    let denied = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env(
            "XDG_CONFIG_HOME",
            "/nonexistent/chvctl-join-token-output-test",
        )
        .args([
            "--server",
            &h.url,
            "--token",
            &viewer_token,
            "--allow-version-mismatch",
            "node",
            "join-token",
            "list",
        ])
        .output()
        .await
        .expect("run viewer chvctl");
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("403")
            || String::from_utf8_lossy(&denied.stdout).contains("403"),
        "viewer must receive 403: {} {}",
        String::from_utf8_lossy(&denied.stdout),
        String::from_utf8_lossy(&denied.stderr)
    );
}

// ---------------------------------------------------------------------------
// Rows — image (route/field GREEN; `image list` display-pinned)
// ---------------------------------------------------------------------------

/// `chvctl image list` — GREEN. Columns are the keys the BFF serves
/// (#372 DP10/§2.7(a)): the phantom `format` column was dropped —
/// chvctl's list and the BFF's items now agree on
/// image_id/name/size/status.
#[tokio::test]
async fn image_list_row() {
    let h = Harness::start().await;
    h.seed_image("img-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    image::execute(&client, image::ImageCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl image list against POST /v1/images");

    let items = list_items(&client, "/v1/images").await;
    assert_columns_present(&items, &["image_id", "name", "size", "status"]);
}

/// `chvctl image import` — GREEN. `source_url` is the BFF import
/// contract key; the redundant dual-key `url` send (design §2.1
/// residual / DP10) is dropped — the server alias stays server-side.
#[tokio::test]
async fn image_import_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    image::execute(
        &client,
        image::ImageCommands::Import {
            name: "contract-image".to_string(),
            url: "/tmp/chv-contract-row.img".to_string(),
            format: "qcow2".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl image import against POST /v1/images/import");
}

/// `chvctl image delete` — GREEN.
#[tokio::test]
async fn image_delete_row() {
    let h = Harness::start().await;
    h.seed_image("img-1").await;
    let token = h.seed_jwt_as("operator").await;

    image::execute_with_confirmation(
        &h.client(Some(token)),
        image::ImageCommands::Delete {
            image_id: "img-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl image delete against POST /v1/images/delete");
}

// ---------------------------------------------------------------------------
// Rows — volume (route/field GREEN; `volume list` display-pinned)
// ---------------------------------------------------------------------------

/// `chvctl volume list` — GREEN. Columns are the keys the BFF serves
/// (#372 DP10/§2.7(a)): the phantom `attached_to` column was replaced
/// by the real `attached_vm_id`/`attached_vm_name` pair.
#[tokio::test]
async fn volume_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_volume("vol-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(&client, volume::VolumeCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl volume list against POST /v1/volumes");

    let items = list_items(&client, "/v1/volumes").await;
    assert_columns_present(
        &items,
        &[
            "volume_id",
            "name",
            "size",
            "status",
            "attached_vm_id",
            "attached_vm_name",
        ],
    );
}

/// `chvctl volume snapshot` — GREEN; `snapshot_name` field name (#373's
//  fix) forwarded to the mutation service.
#[tokio::test]
async fn volume_snapshot_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_volume("vol-1").await;
    let token = h.seed_jwt_as("operator").await;

    volume::execute(
        &h.client(Some(token)),
        volume::VolumeCommands::Snapshot {
            volume_id: "vol-1".to_string(),
            name: "snap-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume snapshot against POST /v1/volumes/snapshot");
    h.mutations.assert_recorded("snapshot_volume:vol-1:snap-1");
}

/// `chvctl volume clone` — GREEN; `source_volume_id`/`target_volume_id`
/// field names (#373's fix) forwarded to the mutation service.
#[tokio::test]
async fn volume_clone_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_volume("vol-1").await;
    let token = h.seed_jwt_as("operator").await;

    volume::execute(
        &h.client(Some(token)),
        volume::VolumeCommands::Clone {
            volume_id: "vol-1".to_string(),
            name: "vol-2".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume clone against POST /v1/volumes/clone");
    h.mutations.assert_recorded("clone_volume:vol-1:vol-2");
}

/// #990: `chvctl volume force-reclaim-clone-target <id> --confirm` is an
/// admin-only audited repair. Without `--confirm` the CLI refuses locally
/// (nothing reaches the BFF); with it the route forwards the volume id to
/// the mutation service.
#[tokio::test]
async fn volume_force_reclaim_clone_target_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));

    let refused = volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::ForceReclaimCloneTarget {
            volume_id: "vol-2".to_string(),
            confirm: false,
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await;
    assert!(
        matches!(refused, Err(CliError::Usage(_))),
        "without --confirm the CLI must refuse before any request: {refused:?}"
    );
    assert_eq!(
        h.request_count(),
        0,
        "the unconfirmed invocation must not reach the BFF"
    );
    assert!(
        h.mutations.calls().is_empty(),
        "the unconfirmed invocation must not reach the mutation service"
    );

    volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::ForceReclaimCloneTarget {
            volume_id: "vol-2".to_string(),
            confirm: true,
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect(
        "chvctl volume force-reclaim-clone-target against POST /v1/volumes/reclaim-clone-target",
    );
    h.mutations.assert_recorded("reclaim_clone_target:vol-2");
}

/// `chvctl volume create <name> --node --size [--storage-class]` —
/// GREEN (#513 DP9, PR 3 of the adopted decomposition). The flags map
/// to the BFF volume-create contract fields `name`/`node_id`/
/// `capacity_bytes`/`storage_class`; the node's inventory advertises
/// `["local"]`, so the accept-time capability check accepts the
/// offered class. The `--size` input is bytes-denominated ("1G" =
/// 1073741824 — deliberately unlike `vm create`'s GiB-valued
/// `--disk-size-gb`), and the `--storage-class` input deliberately
/// carries a trailing space: the Create arm trims the flag value
/// before validating and before sending (the #519 discipline, parity
/// with `vm create --storage-class` and the BFF's trim-before-check),
/// and this row is that trim's end-to-end pin — dropping the arm's
/// trim flips this row red client-side. The journaled row shapes are
/// asserted directly (the BFF suite's `volume_create_route.rs`
/// discipline, contract-tier): this create is BFF-direct journaling
/// (DP1), not a mutation-service forward.
#[tokio::test]
async fn volume_create_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-local", &["local"])
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Create {
            name: "contract-vol".to_string(),
            node: "n-local".to_string(),
            size: "1G".to_string(),
            // Trailing whitespace ON PURPOSE — see the doc comment: the
            // trimmed value ("local") is what must reach the wire and
            // the journaled volume row.
            storage_class: Some("local ".to_string()),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume create against POST /v1/volumes/create");

    // The volume actually landed (route + field names accepted
    // end-to-end) with its server-minted volume_id — the id the
    // create response carries, re-fetched through the list route.
    let items = list_items(&client, "/v1/volumes").await;
    let vol = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("contract-vol"))
        .expect("created volume is visible in volume list");
    let volume_id = vol
        .get("volume_id")
        .and_then(Value::as_str)
        .expect("volume list serves volume_id")
        .to_string();
    assert!(
        !volume_id.is_empty(),
        "the volume id is server-minted, never client-supplied"
    );
    assert_eq!(
        vol.get("node_id").and_then(Value::as_str),
        Some("n-local"),
        "node_id must round-trip — a BFF rename would 400 as missing"
    );

    // volumes row: owner stamped with claims.sub (the #386 lesson — an
    // unstamped volume is admin-only via require_volume_owner), the
    // bytes-denominated capacity verbatim, the TRIMMED class (the
    // trim pin), and volume_kind 'data' (DP8).
    let volume: (String, i64, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT owner_id, capacity_bytes, storage_class, volume_kind FROM volumes WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&h.pool)
    .await
    .expect("volume row");
    assert_eq!(
        volume.0, "u-operator",
        "owner_id must be stamped with claims.sub (the #386 lesson)"
    );
    assert_eq!(
        volume.1, 1073741824,
        "capacity_bytes must round-trip (1G = 1073741824 bytes, the bytes-denominated contract)"
    );
    assert_eq!(
        volume.2.as_deref(),
        Some("local"),
        "the trimmed storage_class must round-trip onto the volume row"
    );
    assert_eq!(
        volume.3.as_deref(),
        Some("data"),
        "volume_kind must be stamped 'data' (DP8)"
    );

    // volume_desired_state row: born standalone — Pending, NULL
    // attached_vm_id (DP4), requested by the creator.
    let vds: (String, Option<String>, String) = sqlx::query_as(
        "SELECT desired_status, attached_vm_id, requested_by FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&h.pool)
    .await
    .expect("volume desired state row");
    assert_eq!(
        vds.0, "Pending",
        "a fresh create journals a Pending desired state"
    );
    assert_eq!(
        vds.1, None,
        "attached_vm_id must be NULL — v1 creates standalone volumes"
    );
    assert_eq!(vds.2, "u-operator");

    // operations row: the Accepted CreateVolume operation (the PR 1
    // dispatch carrier's producer) with the design's idempotency key.
    let op: (String, String, String) = sqlx::query_as(
        "SELECT operation_type, status, idempotency_key FROM operations WHERE resource_id = ? AND resource_kind = 'volume'",
    )
    .bind(&volume_id)
    .fetch_one(&h.pool)
    .await
    .expect("operation row");
    assert_eq!(op.0, "CreateVolume");
    assert_eq!(op.1, "Accepted");
    assert_eq!(op.2, format!("create-volume-{volume_id}"));
}

/// Row 1 core-managed qualification contract: a local-class create on an
/// explicit `core-managed` node is accepted and records the durable authority
/// marker CP uses to refuse a later mode mismatch. A non-local class on the
/// same core-managed node is refused before journaling.
#[tokio::test]
async fn volume_create_core_managed_local_row_and_non_local_rejection() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes_authority("n-core", &["local", "lvm"], "core-managed")
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Create {
            name: "contract-core-local".to_string(),
            node: "n-core".to_string(),
            size: "1G".to_string(),
            storage_class: Some("local".to_string()),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("core-managed local volume create must be accepted");

    let op: (String, Option<String>) = sqlx::query_as(
        "SELECT operation_type, correlation_id FROM operations WHERE resource_kind = 'volume' AND operation_type = 'CreateVolume'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("core-managed create operation row");
    assert_eq!(op.0, "CreateVolume");
    assert_eq!(
        op.1.as_deref(),
        Some("volume-create-authority=core-managed")
    );

    let refused = volume::execute(
        &client,
        volume::VolumeCommands::Create {
            name: "contract-core-lvm".to_string(),
            node: "n-core".to_string(),
            size: "1G".to_string(),
            storage_class: Some("lvm".to_string()),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await;
    assert_api_error(refused, 400);

    let lvm_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE display_name = 'contract-core-lvm'")
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(
        lvm_count, 0,
        "a refused core-managed non-local create must not journal a volume row"
    );
}

/// `chvctl volume create --storage-class lvm` on a node that reports
/// only `["local"]` — the #513 DP5 REJECTION row, the volume twin of
/// `vm_create_storage_class_rejection_row`: `lvm` is a valid shared
/// vocabulary class, so it passes chvctl's client-side check and the
/// 400 comes from the BFF's node-capability check
/// (`node_storage_class_rejection`, the #516 composition) BEFORE the
/// create transaction — nothing is journaled.
#[tokio::test]
async fn volume_create_storage_class_rejection_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-local", &["local"])
        .await;
    let token = h.seed_jwt_as("operator").await;

    let result = volume::execute(
        &h.client(Some(token)),
        volume::VolumeCommands::Create {
            name: "contract-vol-lvm".to_string(),
            node: "n-local".to_string(),
            size: "1G".to_string(),
            storage_class: Some("lvm".to_string()),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await;
    assert_api_error(result, 400);

    // A rejected create journals nothing (every table the create tx
    // writes — the `volume_create_route.rs` discipline).
    for table in ["volumes", "volume_desired_state", "operations"] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&h.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "a rejected create must not journal {table}");
    }
}

/// `chvctl volume create` with a blank `--node` — the #513 DP3
/// required-node 400. The flag itself is clap-required (a node-less
/// invocation fails at argument parsing, so the CLI never sends a
/// node-less create), which is why this row pins the SERVER-side half
/// through the blank value the flag can still carry: the BFF trims
/// `node_id` and rejects empty with 400 `missing node_id` — there is
/// no first-enrolled-node default for storage placement (silent
/// placement of storage is worse than silent placement of a VM).
#[tokio::test]
async fn volume_create_requires_node_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;

    let result = volume::execute(
        &h.client(Some(token)),
        volume::VolumeCommands::Create {
            name: "contract-vol-nonode".to_string(),
            // Whitespace ON PURPOSE — the BFF trims and rejects; an
            // untrimmed-but-nonempty id would instead journal (and
            // fail at dispatch), which is a different row's story.
            node: "   ".to_string(),
            size: "1G".to_string(),
            storage_class: None,
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await;
    assert_api_error(result, 400);

    // The 400 fires before the transaction — nothing is journaled.
    for table in ["volumes", "volume_desired_state", "operations"] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&h.pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "a rejected create must not journal {table}");
    }
}

/// `chvctl volume delete <volume_id>` — GREEN (#522 DP11, PR 3 of the
/// adopted decomposition). The command's request shape is the route's
/// whole contract: verb-POST `/v1/volumes/delete` with the
/// `{"volume_id","expected_generation"}` body (the DP11 shape,
/// `vm delete`'s twin plus the E07 contract §4 rule 10 precondition;
/// the command reads the generation from `/v1/volumes/get` first) — a
/// renamed field or path 400s/404s through the command's own wire
/// path, which is what makes the row discriminating against pre-PR
/// code (there was no `Delete` arm to drive). The journaled row shapes
/// are asserted directly (the `volume_delete_route.rs` discipline,
/// contract-tier — this delete is BFF-direct journaling, DP1): the
/// tombstone, the retained `volumes` row, and the Accepted
/// `DeleteVolume` operation keyed `delete-volume-{volume_id}`. The
/// response's five keys are pinned through the #406 idempotent
/// re-post (the command only prints; the row re-drives the exact body
/// the command sent and inspects the replayed outcome), and the
/// failed-task story is pinned end-to-end: the accepted task flipped
/// to a terminal failure with a recorded cause surfaces that cause
/// through `task watch` (#530) with the unchanged non-zero exit.
#[tokio::test]
async fn volume_delete_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-del", None).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Delete {
            volume_id: "vol-del".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl volume delete against POST /v1/volumes/delete");

    // The tombstone (DP1): desired_status flipped to 'Deleting', the
    // generation advanced above the seeded 1 by the durable #972
    // allocator, the operator stamped as updated_by.
    let vds: (i64, String, String) = sqlx::query_as(
        "SELECT desired_generation, desired_status, updated_by FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind("vol-del")
    .fetch_one(&h.pool)
    .await
    .expect("volume desired state row");
    assert!(
        vds.0 > 1,
        "the tombstone must reserve a generation above the seeded 1 (got {})",
        vds.0
    );
    assert_eq!(vds.1, "Deleting", "the tombstone must journal 'Deleting'");
    assert_eq!(
        vds.2, "u-operator",
        "the tombstone must stamp the requester as updated_by"
    );

    // The `volumes` row is RETAINED (DP1 — claim-time class resolution
    // and clone replay depend on living rows; the tombstone is the
    // only delete).
    let volumes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-del'")
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(volumes, 1, "a delete must not remove the volumes row");

    // The Accepted DeleteVolume operation (the PR 1 dispatch carrier's
    // producer) with the design's idempotency key.
    let op: (String, String, String, String, i64) = sqlx::query_as(
        "SELECT operation_id, operation_type, status, idempotency_key, desired_generation FROM operations WHERE resource_kind = 'volume' AND resource_id = ?",
    )
    .bind("vol-del")
    .fetch_one(&h.pool)
    .await
    .expect("operation row");
    let (operation_id, operation_type, operation_status, idempotency_key, operation_generation) =
        op;
    assert_eq!(operation_type, "DeleteVolume");
    assert_eq!(operation_status, "Accepted");
    assert_eq!(idempotency_key, "delete-volume-vol-del");
    assert_eq!(
        operation_generation, vds.0,
        "the journalled DeleteVolume must carry the tombstone's reserved generation"
    );

    // The response shape (the create route's five keys) — pinned
    // through the #406 idempotent re-post of the exact body the
    // command sent: a retried delete replays the recorded outcome,
    // which is the response the command prints on a retry (and the
    // same five keys the fresh accept carries). The replay happens
    // before the contract §4 rule 10 generation equality, so the stale
    // generation the first attempt carried is still a replay, not a
    // 409.
    let retry = client
        .post(
            "/v1/volumes/delete",
            &serde_json::json!({ "volume_id": "vol-del", "expected_generation": 1 }),
        )
        .await
        .expect("idempotent re-post of the delete through the harness server");
    assert_eq!(
        retry.get("accepted").and_then(Value::as_bool),
        Some(true),
        "the delete response must carry accepted"
    );
    assert_eq!(
        retry.get("task_id").and_then(Value::as_str),
        Some(operation_id.as_str()),
        "the delete response must carry the journaled operation as task_id"
    );
    assert_eq!(
        retry.get("volume_id").and_then(Value::as_str),
        Some("vol-del"),
        "the delete response must round-trip volume_id"
    );
    assert!(
        retry
            .get("summary")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "the delete response must carry a summary"
    );
    assert_eq!(
        retry.get("next_refresh_path").and_then(Value::as_str),
        Some(format!("/api/v1/tasks/{operation_id}").as_str()),
        "the delete response must carry the task's next_refresh_path"
    );
    // The replay re-journals nothing: still exactly one DeleteVolume
    // operation, still one tombstone (the reserved generation is
    // unchanged by the replay, not bumped again).
    let delete_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-del'",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(delete_ops, 1, "an idempotent retry must not re-journal");
    let replay_generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM volume_desired_state WHERE volume_id = 'vol-del'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("volume desired state row after replay");
    assert_eq!(
        replay_generation, vds.0,
        "an idempotent retry must not re-reserve the tombstone generation"
    );

    // #887: once the DeleteVolume operation reaches terminal Succeeded the
    // retained row is an internal tombstone, not an operator-visible volume:
    // `chvctl volume list` (POST /v1/volumes) no longer serves it. The
    // physical row and the replay above are unaffected (DP1).
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
        .bind(&operation_id)
        .execute(&h.pool)
        .await
        .expect("complete the DeleteVolume operation");
    let items = list_items(&client, "/v1/volumes").await;
    assert!(
        items
            .iter()
            .all(|item| item.get("volume_id").and_then(Value::as_str) != Some("vol-del")),
        "a succeeded-delete tombstone must not appear in `chvctl volume list`: {items:?}"
    );

    // The failed-task story (#530, the DP11 taskwatch ergonomics): the
    // accepted task flipped to a terminal failure with a journaled
    // cause — the shape the orchestrator writes on a refused dispatch
    // — must surface that cause through `chvctl task watch <task_id>`
    // (the task_id the delete response carried) with the unchanged
    // non-zero exit.
    sqlx::query(
        "UPDATE operations SET status = 'Failed', error_code = ?, error_message = ? WHERE operation_id = ?",
    )
    .bind("AGENT_REJECTED")
    .bind("destroy_volume refused: an open stord session exists for volume vol-del")
    .bind(&operation_id)
    .execute(&h.pool)
    .await
    .expect("flip the delete operation to a terminal failure");
    let watch = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        task::execute(
            &client,
            task::TaskCommands::Watch {
                task_id: operation_id.clone(),
                timeout: 20,
            },
            &OutputFormat::Json,
        ),
    )
    .await
    .expect("task watch must complete, not hang");
    match watch {
        Err(CliError::Task(msg)) => assert!(
            msg.contains("Failed"),
            "the non-zero exit must still name the terminal status: {msg}"
        ),
        other => panic!("expected the terminal-failure non-zero exit, got {other:?}"),
    }
    // The cause line the watch prints: the detail fetched through the
    // same client carries the journaled cause verbatim, and the exact
    // formatter the command prints through renders it.
    let detail = client
        .post(
            "/v1/tasks/get",
            &serde_json::json!({ "task_id": operation_id }),
        )
        .await
        .expect("task detail through the harness server")
        .get("detail")
        .cloned()
        .expect("tasks/get nests the payload under \"detail\"");
    assert_eq!(
        task::failure_cause(&detail).as_deref(),
        Some("AGENT_REJECTED — destroy_volume refused: an open stord session exists for volume vol-del"),
        "the delete's failed task must surface the journaled cause through task watch"
    );
}

/// `chvctl volume delete` on an ATTACHED volume — the #522 DP5
/// REJECTION row, the delete twin of
/// `volume_create_storage_class_rejection_row`: the CLI has no flags
/// that could bypass the guard (deliberately — no `--force`, DP5's
/// letter), so the 400 comes from the BFF's in-tx attached guard and
/// the row pins the CLI's failure-mode rendering: the loud message —
/// naming the
/// detach-first path — surfaces verbatim through the command's error
/// path, and nothing is journaled (the zero-journal discipline).
#[tokio::test]
async fn volume_delete_attached_rejection_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    // An ACTIVE VM — the attachment counts (the DP5 refinement only
    // spares an attachment to a VM whose own desired_status is
    // 'Deleting').
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_data_volume("vol-att", Some("vm-1")).await;
    let token = h.seed_jwt_as("operator").await;

    let result = volume::execute_with_confirmation(
        &h.client(Some(token)),
        volume::VolumeCommands::Delete {
            volume_id: "vol-att".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await;
    match &result {
        Err(CliError::Api { status, message }) => {
            assert_eq!(*status, 400, "the attached guard rejects with 400");
            assert!(
                message.contains("detach it via POST /v1/volumes/mutate"),
                "the 400 the CLI surfaces must name the detach-first path loudly: {message}"
            );
        }
        other => panic!("expected the attached-volume 400, got {other:?}"),
    }

    // A rejected delete journals nothing (every table the delete tx
    // writes — the `volume_delete_route.rs` discipline): the desired
    // state is untombstoned at its original generation, the volumes
    // row is intact, and no DeleteVolume operation exists.
    let vds: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-att'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("volume desired state row");
    assert_eq!(
        vds.1.as_deref(),
        Some("Active"),
        "a rejected delete must not tombstone the desired state"
    );
    assert_eq!(vds.0, 1, "a rejected delete must not bump the generation");
    let volumes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-att'")
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(
        volumes, 1,
        "a rejected delete must not remove the volumes row"
    );
    let delete_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-att'",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(
        delete_ops, 0,
        "a rejected delete must not journal a DeleteVolume operation"
    );
}

/// `chvctl volume delete` on a volume with an IN-FLIGHT operation —
/// the #522 DP7(i) rejection row: an `Accepted` `CreateVolume` (the
/// volume whose create never dispatched, the DP7 case the guard
/// exists to cover) blocks the delete with a 409 whose loud message
/// names the in-flight operation id, surfaced verbatim through the
/// CLI's error path, and nothing is journaled.
#[tokio::test]
async fn volume_delete_in_flight_rejection_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-inflight", None).await;
    h.seed_volume_operation(
        "op-create-inflight",
        "vol-inflight",
        "CreateVolume",
        "Accepted",
    )
    .await;
    let token = h.seed_jwt_as("operator").await;

    let result = volume::execute_with_confirmation(
        &h.client(Some(token)),
        volume::VolumeCommands::Delete {
            volume_id: "vol-inflight".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await;
    match &result {
        Err(CliError::Api { status, message }) => {
            assert_eq!(
                *status, 409,
                "the in-flight guard rejects with 409 (a transient condition, not a validation error)"
            );
            assert!(
                message.contains("op-create-inflight"),
                "the 409 the CLI surfaces must name the in-flight operation loudly: {message}"
            );
        }
        other => panic!("expected the in-flight-operation 409, got {other:?}"),
    }

    // A rejected delete journals nothing.
    let vds: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status FROM volume_desired_state WHERE volume_id = 'vol-inflight'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("volume desired state row");
    assert_eq!(
        vds.1.as_deref(),
        Some("Active"),
        "a rejected delete must not tombstone the desired state"
    );
    assert_eq!(vds.0, 1, "a rejected delete must not bump the generation");
    let delete_ops: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'DeleteVolume' AND resource_id = 'vol-inflight'",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(
        delete_ops, 0,
        "a rejected delete must not journal a DeleteVolume operation"
    );
}

// ---------------------------------------------------------------------------
// Rows — network (route/field GREEN; list display-pinned; --vlan pinned)
// ---------------------------------------------------------------------------

/// `chvctl network list` — GREEN. Columns are the keys the BFF serves
/// (#372 DP10/§2.7(a)): the phantom `cidr`/`vlan`/`status` columns were
/// replaced by the real scope/health/exposure/ipam_mode/is_default.
#[tokio::test]
async fn network_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_network("net-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    network::execute(&client, network::NetworkCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl network list against POST /v1/networks");

    let items = list_items(&client, "/v1/networks").await;
    assert_columns_present(
        &items,
        &[
            "network_id",
            "name",
            "scope",
            "health",
            "exposure",
            "ipam_mode",
            "is_default",
        ],
    );
}

/// `chvctl network create` (no --vlan) — GREEN.
#[tokio::test]
async fn network_create_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    network::execute(
        &client,
        network::NetworkCommands::Create {
            name: "contract-net".to_string(),
            cidr: "10.60.0.0/24".to_string(),
            vlan: None,
            uplink: None,
            dhcp: None,
            mtu: None,
            l2_segment: None,
            migratable: false,
            role: None,
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl network create against POST /v1/networks/create");

    let items = list_items(&client, "/v1/networks").await;
    let net = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("contract-net"))
        .expect("created network is visible in network list");
    // Optional-field probe (review round 1): `cidr` is optional in
    // create_network and is NOT served by network list (a §2.7(a)
    // phantom column), so a name-only check can't see a BFF-side cidr
    // rename (it would silently default). Fetch the detail route — which
    // DOES serve cidr from network_desired_state — and assert the value
    // round-tripped exactly.
    let network_id = net
        .get("network_id")
        .and_then(Value::as_str)
        .expect("network list serves network_id");
    let detail = client
        .post(
            "/v1/networks/get",
            &serde_json::json!({ "network_id": network_id }),
        )
        .await
        .expect("network detail through the harness server");
    let detail = detail
        .get("detail")
        .expect("networks/get nests the payload under \"detail\"");
    assert_eq!(
        detail.get("cidr").and_then(Value::as_str),
        Some("10.60.0.0/24"),
        "cidr must round-trip — a BFF rename would silently default it"
    );
}

/// `chvctl network create --vlan/--uplink/...` — E03 (#517). The former
/// "flag removed" row (#372 DP7) is superseded: access-mode VLAN networking
/// is now implemented, so the flags parse and the values reach the BFF.
#[tokio::test]
async fn network_create_vlan_flags_parse_and_round_trip() {
    // A tiny parser over the real `NetworkCommands` subcommand enum —
    // the same clap derive the binary mounts, driven at the arg level.
    #[derive(clap::Parser)]
    struct NetworkCli {
        #[command(subcommand)]
        command: network::NetworkCommands,
    }

    let parsed = NetworkCli::try_parse_from([
        "chvctl",
        "create",
        "contract-vlan-net",
        "--cidr",
        "10.61.0.0/24",
        "--vlan",
        "42",
        "--uplink",
        "eno1",
        "--dhcp",
        "external",
        "--mtu",
        "9000",
        "--l2-segment",
        "rack-a/leaf1",
        "--role",
        "tenant",
    ])
    .expect("--vlan and the E03 access-mode flags must parse");
    match parsed.command {
        network::NetworkCommands::Create {
            vlan,
            uplink,
            dhcp,
            mtu,
            l2_segment,
            migratable,
            role,
            untagged,
            ..
        } => {
            assert_eq!(vlan, Some(42));
            assert_eq!(uplink.as_deref(), Some("eno1"));
            assert_eq!(dhcp.as_deref(), Some("external"));
            assert_eq!(mtu, Some(9000));
            assert_eq!(l2_segment.as_deref(), Some("rack-a/leaf1"));
            assert!(!migratable);
            assert_eq!(role.as_deref(), Some("tenant"));
            assert!(!untagged);
        }
        _ => panic!("expected the create subcommand"),
    }
}

/// `chvctl network create` with E03 access-mode fields — the values reach the
/// BFF, persist, and come back on `networks/get`.
#[tokio::test]
async fn network_create_access_mode_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    network::execute(
        &client,
        network::NetworkCommands::Create {
            name: "contract-vlan-net".to_string(),
            cidr: "10.62.0.0/24".to_string(),
            vlan: Some(100),
            uplink: Some("eno1".to_string()),
            dhcp: Some("external".to_string()),
            mtu: Some(9000),
            l2_segment: Some("rack-a/leaf1".to_string()),
            migratable: false,
            role: Some("tenant".to_string()),
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl network create with E03 fields");

    let items = list_items(&client, "/v1/networks").await;
    let net = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("contract-vlan-net"))
        .expect("created network is visible in network list");
    let network_id = net
        .get("network_id")
        .and_then(Value::as_str)
        .expect("network list serves network_id");

    let detail = client
        .post(
            "/v1/networks/get",
            &serde_json::json!({ "network_id": network_id }),
        )
        .await
        .expect("network detail through the harness server");
    let detail = detail
        .get("detail")
        .expect("networks/get nests the payload under \"detail\"");

    assert_eq!(detail.get("vlan_id").and_then(Value::as_u64), Some(100));
    assert_eq!(
        detail.get("uplink_iface").and_then(Value::as_str),
        Some("eno1")
    );
    assert_eq!(
        detail.get("uplink").and_then(Value::as_str),
        Some("eno1"),
        "the network-model contract spelling `uplink` is served too"
    );
    assert_eq!(
        detail.get("bridge").and_then(Value::as_str),
        Some(chv_common::bridge_name_for_network(network_id).as_str()),
        "the network-model contract spelling `bridge` is served too"
    );
    assert_eq!(
        detail.get("l2_segment_id").and_then(Value::as_str),
        Some("rack-a/leaf1")
    );
    assert_eq!(detail.get("mtu").and_then(Value::as_u64), Some(9000));
    assert_eq!(
        detail.get("dhcp_mode").and_then(Value::as_str),
        Some("external")
    );
    assert_eq!(
        detail.get("migratable").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(detail.get("untagged").and_then(Value::as_bool), Some(false));
    assert_eq!(detail.get("role").and_then(Value::as_str), Some("tenant"));
    assert_eq!(
        detail.get("bridge_name").and_then(Value::as_str),
        Some(chv_common::bridge_name_for_network(network_id).as_str()),
        "access-mode networks use the deterministic bridge"
    );
    assert_eq!(
        detail.get("dhcp_enabled").and_then(Value::as_bool),
        Some(false),
        "external DHCP must not record a CHV DHCP server"
    );
}

/// `chvctl network create --vlan` refuses tags outside 1..4094 with the BFF's
/// typed `VLAN_INVALID`; the values pass clap and are rejected server-side.
#[tokio::test]
async fn network_create_rejects_out_of_range_vlan() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    for vlan in [0u32, 4095] {
        let err = network::execute(
            &client,
            network::NetworkCommands::Create {
                name: format!("out-of-range-vlan-{vlan}"),
                cidr: "10.67.0.0/24".to_string(),
                vlan: Some(vlan),
                uplink: Some("eno1".to_string()),
                dhcp: None,
                mtu: None,
                l2_segment: None,
                migratable: false,
                role: None,
                untagged: false,
            },
            &OutputFormat::Json,
        )
        .await
        .expect_err("VLAN 0 and 4095 must be refused");
        assert!(
            err.to_string().contains("VLAN_INVALID"),
            "expected a typed VLAN_INVALID for {vlan}, got {err}"
        );
    }
}

/// `chvctl network update` — the L2 identity (`vlan_id`, `uplink_iface`,
/// `l2_segment_id`, `role`) is immutable; changing it is a typed 409.
#[tokio::test]
async fn network_update_refuses_identity_changes() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    network::execute(
        &client,
        network::NetworkCommands::Create {
            name: "immutable-net".to_string(),
            cidr: "10.63.0.0/24".to_string(),
            vlan: Some(100),
            uplink: Some("eno1".to_string()),
            dhcp: Some("external".to_string()),
            mtu: None,
            l2_segment: None,
            migratable: false,
            role: Some("tenant".to_string()),
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("create access-mode network");

    let items = list_items(&client, "/v1/networks").await;
    let network_id = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("immutable-net"))
        .and_then(|i| i.get("network_id"))
        .and_then(Value::as_str)
        .expect("network id")
        .to_string();

    let err = network::execute(
        &client,
        network::NetworkCommands::Update {
            network_id: network_id.clone(),
            vlan: Some(200),
            uplink: None,
            dhcp: None,
            mtu: None,
            l2_segment: None,
            migratable: false,
            role: None,
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("changing the VLAN tag must be refused");
    assert!(
        err.to_string().contains("VLAN_CONFLICT"),
        "expected a typed VLAN_CONFLICT, got {err}"
    );

    let err = network::execute(
        &client,
        network::NetworkCommands::Update {
            network_id,
            vlan: None,
            uplink: None,
            dhcp: None,
            mtu: None,
            l2_segment: None,
            migratable: false,
            role: Some("migration".to_string()),
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("changing the role must be refused");
    assert!(
        err.to_string().contains("ROLE_IMMUTABLE"),
        "expected a typed ROLE_IMMUTABLE, got {err}"
    );
}

/// `chvctl network update` — non-identity L2 fields (MTU/DHCP) do update in
/// place, and the identity is preserved. This also exercises the UPDATE SQL
/// bind order end to end.
#[tokio::test]
async fn network_update_applies_non_identity_l2_fields() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    network::execute(
        &client,
        network::NetworkCommands::Create {
            name: "mutable-l2-net".to_string(),
            cidr: "10.64.0.0/24".to_string(),
            vlan: Some(100),
            uplink: Some("eno1".to_string()),
            dhcp: Some("external".to_string()),
            mtu: Some(9000),
            l2_segment: Some("rack-a/leaf1".to_string()),
            migratable: false,
            role: Some("tenant".to_string()),
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("create access-mode network");

    let items = list_items(&client, "/v1/networks").await;
    let network_id = items
        .iter()
        .find(|i| i.get("name").and_then(Value::as_str) == Some("mutable-l2-net"))
        .and_then(|i| i.get("network_id"))
        .and_then(Value::as_str)
        .expect("network id")
        .to_string();

    network::execute(
        &client,
        network::NetworkCommands::Update {
            network_id: network_id.clone(),
            vlan: None,
            uplink: None,
            dhcp: Some("none".to_string()),
            mtu: Some(1500),
            l2_segment: None,
            migratable: false,
            role: None,
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("MTU/DHCP are mutable, identity fields are not");

    let detail = client
        .post(
            "/v1/networks/get",
            &serde_json::json!({ "network_id": network_id }),
        )
        .await
        .expect("network detail through the harness server");
    let detail = detail
        .get("detail")
        .expect("networks/get nests the payload under \"detail\"");
    assert_eq!(detail.get("mtu").and_then(Value::as_u64), Some(1500));
    assert_eq!(
        detail.get("dhcp_mode").and_then(Value::as_str),
        Some("none")
    );
    assert_eq!(detail.get("vlan_id").and_then(Value::as_u64), Some(100));
    assert_eq!(
        detail.get("uplink_iface").and_then(Value::as_str),
        Some("eno1")
    );
    assert_eq!(
        detail.get("l2_segment_id").and_then(Value::as_str),
        Some("rack-a/leaf1")
    );
    assert_eq!(detail.get("role").and_then(Value::as_str), Some("tenant"));
}

/// `chvctl network create --dhcp chv` on a VLAN network is allowed only while
/// the cluster is single-host (contract §4.2.1); a second registered node
/// makes it a typed 409 instead of a rogue second dnsmasq.
#[tokio::test]
async fn network_chv_dhcp_is_refused_on_a_multi_node_cluster() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    network::execute(
        &client,
        network::NetworkCommands::Create {
            name: "single-host-vlan".to_string(),
            cidr: "10.65.0.0/24".to_string(),
            vlan: Some(100),
            uplink: Some("eno1".to_string()),
            dhcp: Some("chv".to_string()),
            mtu: None,
            l2_segment: None,
            migratable: false,
            role: None,
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("one registered node may use CHV DHCP on a host-local VLAN");

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-2', 'h-2', 'Node 2')",
    )
    .execute(&h.pool)
    .await
    .expect("seed a second node");

    let err = network::execute(
        &client,
        network::NetworkCommands::Create {
            name: "multi-host-vlan".to_string(),
            cidr: "10.66.0.0/24".to_string(),
            vlan: Some(101),
            uplink: Some("eno2".to_string()),
            dhcp: Some("chv".to_string()),
            mtu: None,
            l2_segment: None,
            migratable: false,
            role: None,
            untagged: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("a second node makes CHV DHCP unsafe");
    assert!(
        err.to_string().contains("DHCP_MULTI_HOST_FORBIDDEN"),
        "expected a typed DHCP_MULTI_HOST_FORBIDDEN, got {err}"
    );
}

/// `chvctl network delete` — GREEN.
#[tokio::test]
async fn network_delete_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_network("net-1").await;
    let token = h.seed_jwt_as("operator").await;

    network::execute_with_confirmation(
        &h.client(Some(token)),
        network::NetworkCommands::Delete {
            network_id: "net-1".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl network delete against POST /v1/networks/delete");
}

// ---------------------------------------------------------------------------
// Rows — task (list display-pinned; watch hang-pinned)
// ---------------------------------------------------------------------------

/// `chvctl task list` — GREEN. Columns are the keys the BFF serves
/// (#372 DP10/§2.7(a)): the phantom `type`/`created_at` columns were
/// replaced by the real `operation` and `started_unix_ms`.
#[tokio::test]
async fn task_list_row() {
    let h = Harness::start().await;
    h.seed_operation("op-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    task::execute(&client, task::TaskCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl task list against POST /v1/tasks");

    let items = list_items(&client, "/v1/tasks").await;
    assert_columns_present(
        &items,
        &[
            "task_id",
            "status",
            "operation",
            "resource_id",
            "started_unix_ms",
        ],
    );
    // #502: the terminal-failure cause pair is part of the list item
    // shape now — NULL for this row's seeded Succeeded op (the key
    // must exist; the value must not be fabricated), same drift
    // discipline as the display columns above.
    for item in &items {
        assert!(
            item.get("error_code").is_some() && item["error_code"].is_null(),
            "task list items must carry error_code (NULL until a failure records it)"
        );
        assert!(
            item.get("error_message").is_some() && item["error_message"].is_null(),
            "task list items must carry error_message (NULL until a failure records it)"
        );
    }
}

/// `chvctl task watch` — GREEN since the DP6 fix (design §2.5): the
/// command polls the new `POST /v1/tasks/get` (the house /get
/// convention), matches the REAL status vocabulary (capitalized
/// `Succeeded`/`Failed`/… — `OperationStatus`, never the old lowercase
/// `completed`), and is bounded by `--timeout` (default 15 min). The
/// pre-PR-2 row pinned the HANG (the command polled the list route,
/// whose handler ignores `task_id`, and looped forever printing
/// `Status: unknown`); the row now asserts COMPLETION: a seeded
/// terminal task (`Succeeded`) makes the command exit with success,
/// and the poll middleware counted the polls that reached the route.
#[tokio::test]
async fn task_watch_row() {
    let h = Harness::start().await;
    h.seed_operation("op-watch").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    // The timeout wrapper stays (a regression to a hang must still fail
    // the row loudly) — but it must NOT fire: the command completes.
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        task::execute(
            &client,
            task::TaskCommands::Watch {
                task_id: "op-watch".to_string(),
                // A short, explicit cap — well above one poll+print
                // cycle, far below the row's outer wrapper.
                timeout: 20,
            },
            &OutputFormat::Json,
        ),
    )
    .await;

    let inner = result.expect("task watch must complete, not hang (design §2.5/DP6)");
    inner.expect("watching a Succeeded task exits with success");
    assert!(
        h.task_polls.load(Ordering::SeqCst) >= 1,
        "at least one poll reached POST /v1/tasks/get"
    );
}

/// `chvctl task watch` computes its deadline safely before its first poll:
/// an out-of-range `--timeout` is a local usage error and sends no request.
#[tokio::test]
async fn task_watch_timeout_overflow_sends_no_request() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = task::execute(
        &client,
        task::TaskCommands::Watch {
            task_id: "op-watch".to_string(),
            timeout: u64::MAX,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("overflowing --timeout must be rejected locally");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    let message = err.to_string();
    assert!(message.contains("--timeout"), "{message}");
    assert!(message.contains("out of range"), "{message}");
    assert_eq!(
        h.request_count(),
        0,
        "overflowing --timeout must fail before any task poll request"
    );
}

/// `chvctl task watch` on a terminally-FAILED task — GREEN (#502). The
/// BFF's `/v1/tasks/get` detail now carries the journaled
/// terminal-failure cause (`error_code`/`error_message`, the
/// #498/#500 fast-fail columns — NULL until a failure records them),
/// and the watch command prints it (`Cause: <code> — <message>`)
/// before its non-zero exit, so the operator waiting on a failed op
/// sees WHY it failed instead of a bare `Failed`. The row pins both
/// halves end-to-end: the detail fetched through the same client
/// carries the seeded cause verbatim, `task::failure_cause` (the exact
/// formatter the command prints through) renders it, and the command
/// still exits non-zero on the terminal status (the #372 DP6
/// semantics, unchanged).
#[tokio::test]
async fn task_watch_failure_cause_row() {
    let h = Harness::start().await;
    h.seed_operation_ext(
        "op-watch-failed",
        "Failed",
        Some("UNSUPPORTED_BY_AGENT"),
        Some("snapshot_volume is unsupported in core-managed mode"),
    )
    .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        task::execute(
            &client,
            task::TaskCommands::Watch {
                task_id: "op-watch-failed".to_string(),
                timeout: 20,
            },
            &OutputFormat::Json,
        ),
    )
    .await;

    let inner = result.expect("task watch must complete, not hang");
    // The #372 DP6 exit semantics are unchanged: a terminal failure
    // exits non-zero — the cause line is added context, not a softened
    // exit.
    match inner {
        Err(CliError::Task(msg)) => assert!(
            msg.contains("Failed"),
            "the non-zero exit must still name the terminal status: {msg}"
        ),
        other => panic!("expected the terminal-failure non-zero exit, got {other:?}"),
    }
    assert!(
        h.task_polls.load(Ordering::SeqCst) >= 1,
        "at least one poll reached POST /v1/tasks/get"
    );

    // The row the command printed, re-fetched through the same client
    // (the harness's display-drift discipline): the detail carries the
    // seeded cause verbatim, and the exact formatter the command
    // prints through renders it.
    let detail = client
        .post(
            "/v1/tasks/get",
            &serde_json::json!({ "task_id": "op-watch-failed" }),
        )
        .await
        .expect("task detail through the harness server")
        .get("detail")
        .cloned()
        .expect("tasks/get nests the payload under \"detail\"");
    assert_eq!(
        detail.get("error_code").and_then(Value::as_str),
        Some("UNSUPPORTED_BY_AGENT"),
        "the journaled error_code must surface verbatim — never fabricated"
    );
    assert_eq!(
        detail.get("error_message").and_then(Value::as_str),
        Some("snapshot_volume is unsupported in core-managed mode"),
        "the agents' refusal text must surface verbatim"
    );
    assert_eq!(
        task::failure_cause(&detail).as_deref(),
        Some("UNSUPPORTED_BY_AGENT — snapshot_volume is unsupported in core-managed mode"),
        "the watch command's cause line must render code + refusal text"
    );
}

// ---------------------------------------------------------------------------
// Rows — user (list/create GREEN; delete 400-pinned)
// ---------------------------------------------------------------------------

/// `chvctl user list` — GREEN (admin tier). Columns match
/// `handlers/users.rs` — `user_id` is included so the delete
/// contract's key is discoverable (#372 DP2).
#[tokio::test]
async fn user_list_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));

    user::execute(&client, user::UserCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl user list against POST /v1/users");

    let items = list_items(&client, "/v1/users").await;
    assert_columns_present(&items, &["user_id", "username", "role", "created_at"]);
}

/// `chvctl user create` — GREEN (admin tier).
#[tokio::test]
async fn user_create_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("admin").await;

    user::execute(
        &h.client(Some(token)),
        user::UserCommands::Create {
            username: "contract-user".to_string(),
            password: "contract-password-123".to_string(),
            role: "viewer".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl user create against POST /v1/users/create");
}

/// `chvctl user delete` — GREEN since the DP2 fix (design §2.1): the
/// positional arg is `user_id` and the body carries `user_id`, the
/// field the BFF's delete handler requires (the pre-PR-2 command sent
/// `username`, which the handler rejected with 400 `missing user_id`
/// on every invocation — the command had never worked, so there was no
/// compat surface to break). The row asserts the delete actually works
/// end-to-end: seed a user, delete by user_id, verify it is gone from
/// the user list.
#[tokio::test]
async fn user_delete_row() {
    let h = Harness::start().await;
    h.seed_user("u-victim", "victim").await;
    let token = h.seed_jwt_as("admin").await;
    let client = h.client(Some(token));

    user::execute_with_confirmation(
        &client,
        user::UserCommands::Delete {
            user_id: "u-victim".to_string(),
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl user delete against POST /v1/users/delete");

    let items = list_items(&client, "/v1/users").await;
    assert!(
        !items
            .iter()
            .any(|i| i.get("user_id").and_then(Value::as_str) == Some("u-victim")),
        "deleted user must be gone from the user list"
    );
}

// ---------------------------------------------------------------------------
// Rows — migrate group (all GREEN since the PR 4 repoint; design
// §2.3/DP4 + DP4b)
// ---------------------------------------------------------------------------

/// `chvctl migrate start` — GREEN since the PR 4 repoint (design
/// §2.3/DP4): the command drives the vm-mutate migrate path —
/// `POST /v1/vms/mutate` with `{vm_id, action:"migrate",
/// target_node_id}` — the exact path `chvctl vm migrate` already drove
/// (the pre-fix command called `POST /v1/migrations` with
/// `{vm_id, target_node}`, a route and field that never existed).
/// Forwarded to the mutation service like `vm migrate`; issue #656 makes
/// pause-first mandatory.
#[tokio::test]
async fn migrate_start_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    migrate::execute(
        &h.client(Some(token)),
        migrate::MigrateCommands::Start {
            vm_id: "vm-1".to_string(),
            target_node: "n-2".to_string(),
            mode: None,
            pause_first: true,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl migrate start --pause-first against POST /v1/vms/mutate");
    h.mutations
        .assert_recorded("migrate_vm:vm-1:n-2:pause_first");
}

/// Issue #1247: `chvctl migrate start` exposes the same optional tuning flags
/// and forwards them on the existing vm-mutate migrate body.
#[tokio::test]
async fn migrate_start_tuning_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    migrate::execute(
        &h.client(Some(token)),
        migrate::MigrateCommands::Start {
            vm_id: "vm-1".to_string(),
            target_node: "n-2".to_string(),
            mode: None,
            pause_first: true,
            downtime_ms: Some(900),
            timeout_s: Some(180),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl migrate start --pause-first with tuning");
    h.mutations
        .assert_recorded("migrate_vm:vm-1:n-2:pause_first");
    h.mutations
        .assert_recorded("migrate_tuning:downtime_ms=Some(900):timeout_s=Some(180)");
    let bodies = h.request_bodies("POST", "/v1/vms/mutate");
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["downtime_ms"], serde_json::json!(900));
    assert_eq!(bodies[0]["timeout_s"], serde_json::json!(180));
}

/// Issue #1247: `chvctl migrate start` rejects invalid tuning locally before
/// any HTTP request or mutation dispatch.
#[tokio::test]
async fn migrate_start_invalid_tuning_is_rejected_locally() {
    for (label, downtime_ms, timeout_s) in [
        ("zero downtime", Some(0), None),
        ("zero timeout", None, Some(0)),
    ] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        let token = h.seed_jwt_as("operator").await;

        let err = migrate::execute(
            &h.client(Some(token)),
            migrate::MigrateCommands::Start {
                vm_id: "vm-1".to_string(),
                target_node: "n-2".to_string(),
                mode: None,
                pause_first: true,
                downtime_ms,
                timeout_s,
            },
            &OutputFormat::Json,
        )
        .await
        .expect_err(label);
        match err {
            CliError::Usage(msg) => assert!(
                msg.contains("invalid migration tuning"),
                "{label} rejection must explain tuning: {msg}"
            ),
            other => panic!("{label}: expected a usage error, got {other:?}"),
        }
        assert!(
            h.request_bodies("POST", "/v1/vms/mutate").is_empty(),
            "{label}: invalid tuning must issue no HTTP request"
        );
        assert!(
            h.mutations.calls().is_empty(),
            "{label}: invalid tuning must not dispatch a mutation: {:?}",
            h.mutations.calls()
        );
    }
}

/// E09: shared-storage mode is carried on the same vm-mutate action, does
/// not require `--pause-first`, and is forwarded with its wire spelling.
#[tokio::test]
async fn migrate_start_shared_storage_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    migrate::execute(
        &h.client(Some(token)),
        migrate::MigrateCommands::Start {
            vm_id: "vm-1".to_string(),
            target_node: "n-2".to_string(),
            mode: Some("shared_storage_memory".to_string()),
            pause_first: false,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl migrate start --mode shared_storage_memory");
    h.mutations
        .assert_recorded("migrate_vm:vm-1:n-2:shared_storage_memory");
}

/// E09: `--pause-first` with shared-storage mode is refused client-side —
/// the mode transfers memory only, so there is no disk copy to pause for.
#[tokio::test]
async fn migrate_start_shared_storage_with_pause_first_is_rejected_locally() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    let err = migrate::execute(
        &h.client(Some(token)),
        migrate::MigrateCommands::Start {
            vm_id: "vm-1".to_string(),
            target_node: "n-2".to_string(),
            mode: Some("shared_storage_memory".to_string()),
            pause_first: true,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("pause-first must be refused with shared-storage mode");
    match err {
        CliError::Usage(msg) => {
            assert!(msg.contains("shared_storage_memory"), "{msg}");
            assert!(msg.contains("--pause-first"), "{msg}");
        }
        other => panic!("expected a usage error, got {other:?}"),
    }
    assert!(
        h.mutations.calls().is_empty(),
        "no HTTP mutation may be recorded: {:?}",
        h.mutations.calls()
    );
}

/// Issue #656: `chvctl migrate start` without `--pause-first` fails
/// closed client-side, before any HTTP request is recorded.
#[tokio::test]
async fn migrate_start_without_pause_first_is_rejected_locally() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;

    let err = migrate::execute(
        &h.client(Some(token)),
        migrate::MigrateCommands::Start {
            vm_id: "vm-1".to_string(),
            target_node: "n-2".to_string(),
            mode: None,
            pause_first: false,
            downtime_ms: None,
            timeout_s: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("the live migration path must fail closed");
    match err {
        CliError::Usage(msg) => assert!(
            msg.contains("#394") && msg.contains("--pause-first"),
            "the local rejection must explain the gate and remedy: {msg}"
        ),
        other => panic!("expected a usage error, got {other:?}"),
    }
    assert!(
        h.mutations.calls().is_empty(),
        "no HTTP mutation may be recorded for a locally rejected live migration: {:?}",
        h.mutations.calls()
    );
}

/// `chvctl migrate status` — GREEN since the PR 4 repoint (design
/// §2.3/DP4b): the command's `GET /v1/migrations/{id}` target finally
/// exists as a viewer-tier read route over the real `migrations`
/// table (pinned server-side by
/// `crates/chv-webui-bff/tests/migrations_read_routes.rs`).
#[tokio::test]
async fn migrate_status_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_migration("mig-1", "PreCopyDisk").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    migrate::execute(
        &client,
        migrate::MigrateCommands::Status {
            migration_id: "mig-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl migrate status against GET /v1/migrations/{id}");

    // The row the command printed, re-fetched through the same client:
    // the migrations table's own column names.
    let resp = client
        .get("/v1/migrations/mig-1")
        .await
        .expect("migration detail through the harness server");
    assert_eq!(
        resp.get("migration_id").and_then(Value::as_str),
        Some("mig-1")
    );
    assert_eq!(
        resp.get("phase").and_then(Value::as_str),
        Some("PreCopyDisk")
    );
}

/// `chvctl migrate cancel` — GREEN since the PR 4 repoint (design
/// §2.3/DP4): the command calls the CP admin-tier
/// `POST /admin/migrations/{id}/cancel` — which this harness has
/// served since PR 1 for exactly this row — with an admin token (an
/// operator token would 403). The cancel is cooperative and
/// best-effort; the row asserts it actually landed: the flag column
/// the migration loop polls is set on the seeded (non-terminal)
/// migration.
#[tokio::test]
async fn migrate_cancel_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_migration("mig-1", "PreCopyDisk").await;
    let token = h.seed_jwt_as("admin").await;

    migrate::execute(
        &h.client(Some(token)),
        migrate::MigrateCommands::Cancel {
            migration_id: "mig-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl migrate cancel against POST /admin/migrations/{id}/cancel");

    let flagged: Option<String> = sqlx::query_scalar(
        "SELECT cancel_requested_at FROM migrations WHERE migration_id = 'mig-1'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("seeded migration row");
    assert!(
        flagged.is_some(),
        "the cancel request must set the flag the migration loop polls"
    );
}

/// `chvctl migrate list` — GREEN since the PR 4 repoint (design
/// §2.3/DP4b): the viewer-tier `GET /v1/migrations` list route; the
/// columns are the migrations table's own names (the pre-fix command
/// read a `migrations` key the BFF never served and printed phantom
/// `source_node`/`target_node`/`status`/`progress` columns).
#[tokio::test]
async fn migrate_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_migration("mig-1", "PreCopyDisk").await;
    h.seed_migration("mig-2", "ConvergingDisk").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    migrate::execute(&client, migrate::MigrateCommands::List, &OutputFormat::Json)
        .await
        .expect("chvctl migrate list against GET /v1/migrations");

    let items = get_items(&client, "/v1/migrations").await;
    assert_columns_present(
        &items,
        &[
            "migration_id",
            "vm_id",
            "source_node_id",
            "destination_node_id",
            "phase",
            "cancel_requested",
        ],
    );
}

// ---------------------------------------------------------------------------
// Rows — health (all GREEN at main; fixed under #320)
// ---------------------------------------------------------------------------

/// `chvctl health check` — GREEN (`GET /v1/health`).
#[tokio::test]
async fn health_check_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;

    health::execute(
        &h.client(Some(token)),
        health::HealthCommands::Check,
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl health check against GET /v1/health");
}

/// `chvctl health cluster` — GREEN (`GET /v1/cluster/health`).
#[tokio::test]
async fn health_cluster_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;

    health::execute(
        &h.client(Some(token)),
        health::HealthCommands::Cluster,
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl health cluster against GET /v1/cluster/health");
}

/// `chvctl health report <node>` — GREEN (`GET /v1/nodes/{id}/health`).
#[tokio::test]
async fn health_report_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;

    health::execute(
        &h.client(Some(token)),
        health::HealthCommands::Report {
            node_id: "n-1".to_string(),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl health report against GET /v1/nodes/{id}/health");
}

/// `chvctl volume migrate --wait` — E08/#893 lower-priority row: the command
/// sends the offline migration request and then polls `migration-status` by
/// the accepted operation id, not merely by volume id, so a later attempt for
/// the same volume cannot hijack the observation.
#[tokio::test]
async fn volume_migrate_wait_polls_by_operation_id() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_volume("vol-migrate").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Migrate {
            volume_id: "vol-migrate".to_string(),
            to_class: "nfs".to_string(),
            expected_generation: Some(7),
            export_ref: Some("exp-shared".to_string()),
            wait: true,
            timeout: 7200,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume migrate --wait against the BFF routes");

    h.mutations
        .assert_recorded("migrate_volume:vol-migrate:nfs:7:exp-shared");
    h.mutations
        .assert_recorded("volume_migration_status:vol-migrate:op-vol-migrate");
}

// ---------------------------------------------------------------------------
// Rows — #1205 C1a: VM disks, volume attach/detach/resize, VM snapshots,
// console, boot-log, and restart alias (all GREEN)
// ---------------------------------------------------------------------------

/// `chvctl vm restart` is accepted as an alias of `vm reboot` (same wire
/// action `restart` against `/v1/vms/mutate`).
#[test]
fn vm_restart_alias_parses_row() {
    for verb in ["reboot", "restart"] {
        let cli = chvctl::cli::Cli::try_parse_from(["chvctl", "vm", verb, "vm-1"])
            .unwrap_or_else(|e| panic!("{verb} must parse: {e}"));
        match cli.command {
            chvctl::cli::Commands::Vm {
                command: vm::VmCommands::Reboot { vm_id },
            } => assert_eq!(vm_id, "vm-1"),
            _ => panic!("{verb} must map to VmCommands::Reboot"),
        }
    }
}

/// Help text exposes the C1b surfaces, and clap parses every new verb with
/// its required flags/positions (`vm disk resize` requires
/// `--expected-generation`; `vm nic` exposes list/add/remove/set).
#[test]
fn vm_nic_and_disk_resize_help_and_parse_row() {
    let nic_help = match chvctl::cli::Cli::try_parse_from(["chvctl", "vm", "nic", "--help"]) {
        Ok(_) => panic!("--help must exit before parsing a command"),
        Err(err) => err,
    };
    let nic_help = nic_help.to_string();
    for expected in ["list", "add", "remove", "set"] {
        assert!(
            nic_help.contains(expected),
            "vm nic --help missing {expected:?}: {nic_help}"
        );
    }
    let disk_help = match chvctl::cli::Cli::try_parse_from(["chvctl", "vm", "disk", "--help"]) {
        Ok(_) => panic!("--help must exit before parsing a command"),
        Err(err) => err,
    };
    assert!(
        disk_help.to_string().contains("resize"),
        "vm disk --help missing resize: {disk_help}"
    );

    let cli = chvctl::cli::Cli::try_parse_from(["chvctl", "vm", "nic", "list", "vm-1"])
        .expect("vm nic list parses");
    match cli.command {
        chvctl::cli::Commands::Vm {
            command:
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::List { vm_id },
                },
        } => assert_eq!(vm_id, "vm-1"),
        _ => panic!("vm nic list must map to VmNicCommands::List"),
    }

    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl",
        "vm",
        "nic",
        "add",
        "vm-1",
        "--network",
        "net-1",
        "--mac",
        "02:00:00:00:00:AB",
        "--attachment-id",
        "nic-explicit",
        "--wait",
        "--timeout",
        "30",
    ])
    .expect("vm nic add parses");
    match cli.command {
        chvctl::cli::Commands::Vm {
            command:
                vm::VmCommands::Nic {
                    command:
                        vm::VmNicCommands::Add {
                            vm_id,
                            network,
                            mac,
                            attachment_id,
                            wait,
                            timeout,
                        },
                },
        } => {
            assert_eq!(vm_id, "vm-1");
            assert_eq!(network, "net-1");
            assert_eq!(mac.as_deref(), Some("02:00:00:00:00:AB"));
            assert_eq!(attachment_id.as_deref(), Some("nic-explicit"));
            assert!(wait);
            assert_eq!(timeout, 30);
        }
        _ => panic!("vm nic add must map to VmNicCommands::Add"),
    }

    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl", "vm", "nic", "remove", "vm-1", "nic-1", "--wait",
    ])
    .expect("vm nic remove parses");
    match cli.command {
        chvctl::cli::Commands::Vm {
            command:
                vm::VmCommands::Nic {
                    command:
                        vm::VmNicCommands::Remove {
                            vm_id,
                            attachment_id,
                            wait,
                            timeout,
                        },
                },
        } => {
            assert_eq!(vm_id, "vm-1");
            assert_eq!(attachment_id, "nic-1");
            assert!(wait);
            assert_eq!(timeout, 900);
        }
        _ => panic!("vm nic remove must map to VmNicCommands::Remove"),
    }

    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl",
        "vm",
        "nic",
        "set",
        "vm-1",
        "nic-1",
        "--network",
        "net-2",
        "--wait",
        "--timeout",
        "45",
    ])
    .expect("vm nic set parses");
    match cli.command {
        chvctl::cli::Commands::Vm {
            command:
                vm::VmCommands::Nic {
                    command:
                        vm::VmNicCommands::Set {
                            vm_id,
                            attachment_id,
                            network,
                            wait,
                            timeout,
                        },
                },
        } => {
            assert_eq!(vm_id, "vm-1");
            assert_eq!(attachment_id, "nic-1");
            assert_eq!(network, "net-2");
            assert!(wait);
            assert_eq!(timeout, 45);
        }
        _ => panic!("vm nic set must map to VmNicCommands::Set"),
    }

    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl",
        "vm",
        "disk",
        "resize",
        "vm-1",
        "vol-1",
        "--size",
        "10",
        "--expected-generation",
        "4",
        "--wait",
        "--timeout",
        "60",
    ])
    .expect("vm disk resize parses");
    match cli.command {
        chvctl::cli::Commands::Vm {
            command:
                vm::VmCommands::Disk {
                    command:
                        vm::VmDiskCommands::Resize {
                            vm_id,
                            volume_id,
                            size,
                            expected_generation,
                            online,
                            attachment_id,
                            wait,
                            timeout,
                        },
                },
        } => {
            assert_eq!(vm_id, "vm-1");
            assert_eq!(volume_id, "vol-1");
            assert_eq!(size, 10);
            assert_eq!(expected_generation, 4);
            assert!(!online);
            assert!(attachment_id.is_none());
            assert!(wait);
            assert_eq!(timeout, 60);
        }
        _ => panic!("vm disk resize must map to VmDiskCommands::Resize"),
    }

    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl",
        "vm",
        "disk",
        "resize",
        "vm-1",
        "vol-1",
        "--size",
        "10",
        "--expected-generation",
        "4",
        "--online",
        "--attachment-id",
        "disk-online-1",
    ])
    .expect("vm disk resize --online parses");
    match cli.command {
        chvctl::cli::Commands::Vm {
            command:
                vm::VmCommands::Disk {
                    command:
                        vm::VmDiskCommands::Resize {
                            online,
                            attachment_id,
                            ..
                        },
                },
        } => {
            assert!(online);
            assert_eq!(attachment_id.as_deref(), Some("disk-online-1"));
        }
        _ => panic!("vm disk resize --online must map to VmDiskCommands::Resize"),
    }

    let missing_generation = match chvctl::cli::Cli::try_parse_from([
        "chvctl", "vm", "disk", "resize", "vm-1", "vol-1", "--size", "10",
    ]) {
        Ok(_) => panic!("vm disk resize requires --expected-generation"),
        Err(err) => err,
    };
    assert!(
        missing_generation
            .to_string()
            .contains("--expected-generation"),
        "{missing_generation}"
    );
    for invalid in ["-1", "abc"] {
        assert!(
            chvctl::cli::Cli::try_parse_from([
                "chvctl",
                "vm",
                "disk",
                "resize",
                "vm-1",
                "vol-1",
                "--size",
                "10",
                "--expected-generation",
                invalid,
            ])
            .is_err(),
            "vm disk resize must reject --expected-generation {invalid:?} locally"
        );
    }
}

/// `chvctl vm disk list <vm_id>` — reads `/v1/vms/get` and prints the
/// attached-volume columns from `summary.attached_volumes`.
#[tokio::test]
async fn vm_disk_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_data_volume("vol-attached", Some("vm-1")).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::List {
                vm_id: "vm-1".to_string(),
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm disk list against POST /v1/vms/get");

    assert_eq!(
        h.request_bodies("POST", "/v1/vms/get"),
        vec![serde_json::json!({ "vm_id": "vm-1" })]
    );
    let detail = client
        .post("/v1/vms/get", &serde_json::json!({ "vm_id": "vm-1" }))
        .await
        .expect("vm detail through harness");
    let items = detail
        .pointer("/summary/attached_volumes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_columns_present(
        &items,
        &[
            "volume_id",
            "name",
            "size",
            "device_name",
            "read_only",
            "health",
        ],
    );
    assert_eq!(items[0]["volume_id"], "vol-attached");
}

/// `chvctl vm disk add` — A5 two-step contract: GET VM for placement node,
/// POST `/v1/volumes/create`, then POST `/v1/volumes/mutate` action `attach`.
#[tokio::test]
async fn vm_disk_add_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-1", &["local"]).await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Add {
                vm_id: "vm-1".to_string(),
                size: 2,
                class: Some("local ".to_string()),
                name: Some("data-disk".to_string()),
                max_bytes_per_sec: None,
                max_iops: None,
                max_bytes_burst: None,
                max_iops_burst: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm disk add against the two-step volume contract");

    assert_eq!(
        h.request_routes(),
        vec![
            ("POST".to_string(), "/v1/vms/get".to_string()),
            ("POST".to_string(), "/v1/volumes/create".to_string()),
            ("POST".to_string(), "/v1/volumes/mutate".to_string()),
        ]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/get"),
        vec![serde_json::json!({ "vm_id": "vm-1" })]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/create"),
        vec![serde_json::json!({
            "name": "data-disk",
            "node_id": "n-1",
            "capacity_bytes": 2i64 * 1024 * 1024 * 1024,
            "storage_class": "local",
        })]
    );

    let volume_id: String =
        sqlx::query_scalar("SELECT volume_id FROM volumes WHERE display_name = 'data-disk'")
            .fetch_one(&h.pool)
            .await
            .expect("created volume row");
    let volume: (String, i64, Option<String>, Option<String>, String) = sqlx::query_as(
        "SELECT node_id, capacity_bytes, storage_class, volume_kind, owner_id \
         FROM volumes WHERE volume_id = ?",
    )
    .bind(&volume_id)
    .fetch_one(&h.pool)
    .await
    .expect("volume row");
    assert_eq!(volume.0, "n-1");
    assert_eq!(volume.1, 2i64 * 1024 * 1024 * 1024);
    assert_eq!(volume.2.as_deref(), Some("local"));
    assert_eq!(volume.3.as_deref(), Some("data"));
    assert_eq!(volume.4, "u-operator");
    let attached_vm: Option<String> =
        sqlx::query_scalar("SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = ?")
            .bind(&volume_id)
            .fetch_one(&h.pool)
            .await
            .expect("volume desired state");
    assert_eq!(
        attached_vm, None,
        "create writes a standalone desired state"
    );

    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": volume_id,
            "action": "attach",
            "force": false,
            "vm_id": "vm-1",
        })]
    );
    h.mutations
        .assert_recorded(&format!("mutate_volume:{volume_id}:attach:false"));
    h.mutations.assert_recorded(
        "mutate_volume_options:resize_bytes=None:expected_generation=None:vm_id=Some(\"vm-1\")",
    );
}

/// `chvctl vm disk add` defaults: omitted `--name` becomes `<vm_id>-disk`
/// and omitted `--class` is not sent as a fabricated key.
#[tokio::test]
async fn vm_disk_add_defaults_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-1", &["local"]).await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Add {
                vm_id: "vm-1".to_string(),
                size: 1,
                class: None,
                name: None,
                max_bytes_per_sec: None,
                max_iops: None,
                max_bytes_burst: None,
                max_iops_burst: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm disk add with defaults");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/create"),
        vec![serde_json::json!({
            "name": "vm-1-disk",
            "node_id": "n-1",
            "capacity_bytes": 1024i64 * 1024 * 1024,
        })]
    );
}

/// `chvctl vm disk add --wait --timeout 0`: the shared deadline is enforced
/// against the create task; the attach POST is not sent after the timeout.
#[tokio::test]
async fn vm_disk_add_wait_timeout_stops_before_attach_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-1", &["local"]).await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Add {
                vm_id: "vm-1".to_string(),
                size: 1,
                class: None,
                name: Some("slow-disk".to_string()),
                max_bytes_per_sec: None,
                max_iops: None,
                max_bytes_burst: None,
                max_iops_burst: None,
                wait: true,
                timeout: 0,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("--wait --timeout 0 must time out while the create task is non-terminal");
    assert!(matches!(err, CliError::Task(_)), "{err:?}");
    assert!(err.to_string().contains("timed out"), "{err}");
    assert_eq!(h.request_bodies("POST", "/v1/volumes/mutate").len(), 0);
    assert_eq!(h.task_polls.load(Ordering::SeqCst), 1);
}

/// Real-time bounded wait: a non-terminal task with `--timeout 1` stops near
/// one second (not a 2s poll overshoot), and no second poll is issued after
/// the deadline.
#[tokio::test]
async fn wait_timeout_one_second_does_not_overshoot_or_poll_again_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-1", None).await;
    h.seed_operation_ext("op-vol-1", "Running", None, None)
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let started = std::time::Instant::now();
    let err = volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Attach {
            volume_id: "vol-1".to_string(),
            vm: "vm-1".to_string(),
            wait: true,
            timeout: 1,
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect_err("non-terminal task must time out after one second");
    let elapsed = started.elapsed();
    assert!(matches!(err, CliError::Task(_)), "{err:?}");
    assert!(err.to_string().contains("timed out after 1s"), "{err}");
    assert!(
        elapsed >= std::time::Duration::from_millis(800),
        "timeout fired too early: {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(1900),
        "--wait overshot its deadline: {elapsed:?}"
    );
    assert_eq!(
        h.task_polls.load(Ordering::SeqCst),
        1,
        "wait must check the deadline before issuing another poll"
    );
}

/// `chvctl vm disk attach <vm_id> <volume_id>` — volume mutate action attach.
#[tokio::test]
async fn vm_disk_attach_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-1", None).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Attach {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-1".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm disk attach");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-1",
            "action": "attach",
            "force": false,
            "vm_id": "vm-1",
        })]
    );
    h.mutations
        .assert_recorded("mutate_volume:vol-1:attach:false");
}

/// `chvctl vm disk detach <vm_id> <volume_id>` — confirmation-gated detach.
#[tokio::test]
async fn vm_disk_detach_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_data_volume("vol-1", Some("vm-1")).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Detach {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-1".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm disk detach");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-1",
            "action": "detach",
            "force": false,
            "vm_id": "vm-1",
        })]
    );
    h.mutations
        .assert_recorded("mutate_volume:vol-1:detach:false");
}

/// `chvctl vm disk resize <vm_id> <volume_id>` — preflights the VM/volume
/// relation via `/v1/volumes/get`, then routes to the B3 volume-resize
/// mutation with GiB→bytes and the required expected generation.
#[tokio::test]
async fn vm_disk_resize_preflight_and_route_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_data_volume("vol-1", Some("vm-1")).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Resize {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-1".to_string(),
                size: 10,
                expected_generation: 4,
                online: false,
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm disk resize");
    assert_eq!(
        h.request_routes(),
        vec![
            ("POST".to_string(), "/v1/volumes/get".to_string()),
            ("POST".to_string(), "/v1/volumes/mutate".to_string()),
        ]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/get"),
        vec![serde_json::json!({ "volume_id": "vol-1" })]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-1",
            "action": "resize",
            "force": false,
            "resize_bytes": 10i64 * 1024 * 1024 * 1024,
            "expected_generation": 4,
        })]
    );
    h.mutations
        .assert_recorded("mutate_volume:vol-1:resize:false");
    h.mutations.assert_recorded(
        "mutate_volume_options:resize_bytes=Some(10737418240):expected_generation=Some(4):vm_id=None",
    );
}

/// `vm disk resize` refuses a detached or mismatched VM/volume relation
/// locally after the read preflight and before any mutation request; a
/// missing volume surfaces the read route's 404 with no mutation request.
#[tokio::test]
async fn vm_disk_resize_vm_relation_refusals_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm("vm-2").await;
    h.seed_data_volume("vol-detached", None).await;
    h.seed_data_volume("vol-other", Some("vm-2")).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let yes = Confirmation::assume_yes();

    for (volume_id, needle) in [
        ("vol-detached", "detached"),
        ("vol-other", "attached to VM vm-2"),
    ] {
        let err = vm::execute_with_confirmation(
            &client,
            vm::VmCommands::Disk {
                command: vm::VmDiskCommands::Resize {
                    vm_id: "vm-1".to_string(),
                    volume_id: volume_id.to_string(),
                    size: 2,
                    expected_generation: 1,
                    online: false,
                    attachment_id: None,
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("detached/mismatched relation must be refused before mutation");
        assert!(matches!(err, CliError::Usage(_)), "{volume_id}: {err:?}");
        let message = err.to_string();
        assert!(message.contains(needle), "{volume_id}: {message}");
    }
    let missing = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Resize {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-missing".to_string(),
                size: 2,
                expected_generation: 1,
                online: false,
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await;
    assert_api_error(missing, 404);
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/get").len(),
        3,
        "each refusal must come from the read-only relation preflight"
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate").len(),
        0,
        "relation refusal must never send the resize mutation"
    );
    assert!(
        h.mutations.calls().is_empty(),
        "mutation service must not be called on relation refusal: {:?}",
        h.mutations.calls()
    );
}

/// Server stopped-VM-only refusal text is surfaced verbatim through the CLI.
#[tokio::test]
async fn vm_disk_resize_preserves_server_stopped_refusal_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_data_volume("vol-1", Some("vm-1")).await;
    let refusal = "attached VM vm-1 must be Stopped in both desired and observed state before offline resize (desired_power_state=Some(\"Running\"), observed_power_state=Some(\"Running\"))";
    h.mutations.set_mutate_volume_error(refusal);
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let result = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Resize {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-1".to_string(),
                size: 2,
                expected_generation: 1,
                online: false,
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await;
    match result.expect_err("server stopped-VM refusal must fail the command") {
        CliError::Api {
            status: 400,
            message,
        } => {
            assert!(
                message.starts_with(refusal),
                "server stopped-VM refusal must be surfaced verbatim, got {message:?}"
            );
            assert!(
                message.contains("BAD_REQUEST"),
                "server refused code must remain visible, got {message:?}"
            );
        }
        other => panic!("expected the server refusal verbatim, got {other:?}"),
    }
    assert_eq!(
        h.request_routes(),
        vec![
            ("POST".to_string(), "/v1/volumes/get".to_string()),
            ("POST".to_string(), "/v1/volumes/mutate".to_string()),
        ]
    );
    h.mutations
        .assert_recorded("mutate_volume:vol-1:resize:false");
}

/// `chvctl vm nic list <vm_id>` — reads `/v1/vms/get` and prints the
/// attached-NIC columns from `summary.attached_nics`.
#[tokio::test]
async fn vm_nic_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_network("net-1").await;
    h.seed_nic("nic-1", "vm-1", "net-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::List {
                vm_id: "vm-1".to_string(),
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm nic list against POST /v1/vms/get");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/get"),
        vec![serde_json::json!({ "vm_id": "vm-1" })]
    );
    let detail = client
        .post("/v1/vms/get", &serde_json::json!({ "vm_id": "vm-1" }))
        .await
        .expect("vm detail through harness");
    let items = detail
        .pointer("/summary/attached_nics")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_columns_present(
        &items,
        &[
            "nic_id",
            "network_id",
            "network_name",
            "mac_address",
            "ip_address",
            "nic_model",
            "addressing_mode",
        ],
    );
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["nic_id"], "nic-1");
    assert_eq!(items[0]["network_id"], "net-1");
    assert_eq!(items[0]["network_name"], "net net-1");
    assert_eq!(items[0]["mac_address"], "02:00:00:00:00:21");
    assert_eq!(items[0]["ip_address"], "10.70.0.21");
    assert_eq!(items[0]["addressing_mode"], "internal");
}

/// `chvctl vm nic add <vm_id> --network <network> [--mac <mac>]
/// [--attachment-id <id>]` — posts to `/v1/vms/nics/attach`; explicit
/// attachment ids propagate for retry-safe idempotency, while omitted
/// optional fields are not fabricated into the body.
#[tokio::test]
async fn vm_nic_add_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_network("net-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Add {
                vm_id: "vm-1".to_string(),
                network: " net-1 ".to_string(),
                mac: Some("02:00:00:00:00:AB".to_string()),
                attachment_id: Some(" nic-explicit ".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm nic add with explicit attachment id");
    vm::execute(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Add {
                vm_id: "vm-1".to_string(),
                network: "net-1".to_string(),
                mac: None,
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm nic add with server-assigned attachment id");
    assert_eq!(
        h.request_routes(),
        vec![
            ("POST".to_string(), "/v1/vms/nics/attach".to_string()),
            ("POST".to_string(), "/v1/vms/nics/attach".to_string()),
        ]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/nics/attach"),
        vec![
            serde_json::json!({
                "vm_id": "vm-1",
                "network_id": "net-1",
                "attachment_id": "nic-explicit",
                "mac_address": "02:00:00:00:00:ab",
            }),
            serde_json::json!({
                "vm_id": "vm-1",
                "network_id": "net-1",
            }),
        ]
    );
    h.mutations
        .assert_recorded("attach_vm_nic:vm-1:nic-explicit:net-1:02:00:00:00:00:ab");
    let default_mac = chv_common::default_attach_mac_address("vm-1", "net-1", "vm-1-net-1");
    h.mutations.assert_recorded(&format!(
        "attach_vm_nic:vm-1:vm-1-net-1:net-1:{default_mac}"
    ));
}

/// `chvctl vm nic remove <vm_id> <attachment_id>` — confirmation-gated
/// detach route with only `vm_id` + `attachment_id`.
#[tokio::test]
async fn vm_nic_remove_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_network("net-1").await;
    h.seed_nic("nic-1", "vm-1", "net-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Remove {
                vm_id: "vm-1".to_string(),
                attachment_id: "nic-1".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm nic remove");
    assert_eq!(
        h.request_routes(),
        vec![("POST".to_string(), "/v1/vms/nics/detach".to_string())]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/nics/detach"),
        vec![serde_json::json!({
            "vm_id": "vm-1",
            "attachment_id": "nic-1",
        })]
    );
    assert_eq!(
        h.mutations.calls(),
        vec!["detach_vm_nic:vm-1:nic-1"],
        "remove must issue one detach mutation, never an attach/replace chain"
    );
}

/// `chvctl vm nic set <vm_id> <attachment_id> --network <network>` — posts
/// to `/v1/vms/nics/replace` as one mutation; it never chains detach+attach.
#[tokio::test]
async fn vm_nic_set_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_network("net-1").await;
    h.seed_network("net-2").await;
    h.seed_nic("nic-1", "vm-1", "net-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_id: "nic-1".to_string(),
                network: " net-2 ".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm nic set");
    assert_eq!(
        h.request_routes(),
        vec![("POST".to_string(), "/v1/vms/nics/replace".to_string())]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/nics/replace"),
        vec![serde_json::json!({
            "vm_id": "vm-1",
            "attachment_id": "nic-1",
            "network_id": "net-2",
        })]
    );
    assert_eq!(
        h.mutations.calls(),
        vec!["replace_vm_nic:vm-1:nic-1:net-2:02:00:00:00:00:21"],
        "set must be one replace mutation, not detach+attach"
    );
}

/// Every new mutating verb supports the shared bounded `--wait` watch
/// contract and polls the accepted task id.
#[tokio::test]
async fn vm_nic_and_disk_resize_wait_rows() {
    for label in [
        "vm disk resize",
        "vm nic add",
        "vm nic remove",
        "vm nic set",
    ] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        h.seed_network("net-1").await;
        h.seed_network("net-2").await;
        h.seed_nic("nic-1", "vm-1", "net-1").await;
        h.seed_data_volume("vol-1", Some("vm-1")).await;
        h.seed_operation("op-vm-1").await;
        h.seed_operation("op-vol-1").await;
        let token = h.seed_jwt_as("operator").await;
        let client = h.client(Some(token));
        let yes = Confirmation::assume_yes();
        let result = match label {
            "vm disk resize" => {
                vm::execute_with_confirmation(
                    &client,
                    vm::VmCommands::Disk {
                        command: vm::VmDiskCommands::Resize {
                            vm_id: "vm-1".to_string(),
                            volume_id: "vol-1".to_string(),
                            size: 2,
                            expected_generation: 1,
                            online: false,
                            attachment_id: None,
                            wait: true,
                            timeout: 30,
                        },
                    },
                    &OutputFormat::Json,
                    &yes,
                )
                .await
            }
            "vm nic add" => {
                vm::execute_with_confirmation(
                    &client,
                    vm::VmCommands::Nic {
                        command: vm::VmNicCommands::Add {
                            vm_id: "vm-1".to_string(),
                            network: "net-1".to_string(),
                            mac: None,
                            attachment_id: None,
                            wait: true,
                            timeout: 30,
                        },
                    },
                    &OutputFormat::Json,
                    &yes,
                )
                .await
            }
            "vm nic remove" => {
                vm::execute_with_confirmation(
                    &client,
                    vm::VmCommands::Nic {
                        command: vm::VmNicCommands::Remove {
                            vm_id: "vm-1".to_string(),
                            attachment_id: "nic-1".to_string(),
                            wait: true,
                            timeout: 30,
                        },
                    },
                    &OutputFormat::Json,
                    &yes,
                )
                .await
            }
            "vm nic set" => {
                vm::execute_with_confirmation(
                    &client,
                    vm::VmCommands::Nic {
                        command: vm::VmNicCommands::Set {
                            vm_id: "vm-1".to_string(),
                            attachment_id: "nic-1".to_string(),
                            network: "net-2".to_string(),
                            wait: true,
                            timeout: 30,
                        },
                    },
                    &OutputFormat::Json,
                    &yes,
                )
                .await
            }
            other => panic!("unexpected wait case {other}"),
        };
        result.unwrap_or_else(|e| panic!("{label} --wait should succeed: {e}"));
        let expected_task = if label == "vm disk resize" {
            "op-vol-1"
        } else {
            "op-vm-1"
        };
        assert_eq!(
            h.request_bodies("POST", "/v1/tasks/get"),
            vec![serde_json::json!({ "task_id": expected_task })],
            "{label}: accepted task id must be polled"
        );
        assert!(
            h.task_polls.load(Ordering::SeqCst) >= 1,
            "{label}: --wait must poll the task"
        );
    }
}

/// `chvctl volume attach <volume_id> --vm <vm_id>` — body carries `vm_id`,
/// `force: false`, and action `attach`.
#[tokio::test]
async fn volume_attach_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-1", None).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Attach {
            volume_id: "vol-1".to_string(),
            vm: "vm-1".to_string(),
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume attach");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-1",
            "action": "attach",
            "force": false,
            "vm_id": "vm-1",
        })]
    );
    h.mutations
        .assert_recorded("mutate_volume:vol-1:attach:false");
    h.mutations.assert_recorded(
        "mutate_volume_options:resize_bytes=None:expected_generation=None:vm_id=Some(\"vm-1\")",
    );
}

/// `chvctl volume attach --wait` polls the accepted task id and exits 0 on a
/// terminal Succeeded task.
#[tokio::test]
async fn volume_attach_wait_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-1", None).await;
    h.seed_operation("op-vol-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Attach {
            volume_id: "vol-1".to_string(),
            vm: "vm-1".to_string(),
            wait: true,
            timeout: 30,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume attach --wait");
    assert!(h.task_polls.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        h.request_bodies("POST", "/v1/tasks/get"),
        vec![serde_json::json!({ "task_id": "op-vol-1" })]
    );
}

/// `chvctl volume detach <volume_id>` — confirmation-gated, body omits
/// `vm_id` (the store resolves the attached VM).
#[tokio::test]
async fn volume_detach_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_data_volume("vol-1", Some("vm-1")).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Detach {
            volume_id: "vol-1".to_string(),
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl volume detach");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-1",
            "action": "detach",
            "force": false,
        })]
    );
    h.mutations
        .assert_recorded("mutate_volume:vol-1:detach:false");
}

/// `chvctl volume resize <volume_id> --size <GiB> [--expected-generation]` —
/// `resize_bytes` is GiB→bytes; absent expected_generation is omitted, a
/// supplied one is forwarded.
#[tokio::test]
async fn volume_resize_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-1", None).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-1".to_string(),
            size: 10,
            expected_generation: Some(4),
            online: false,
            attachment_id: None,
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume resize with expected_generation");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-1",
            "action": "resize",
            "force": false,
            "resize_bytes": 10i64 * 1024 * 1024 * 1024,
            "expected_generation": 4,
        })]
    );
    h.mutations.assert_recorded(
        "mutate_volume_options:resize_bytes=Some(10737418240):expected_generation=Some(4):vm_id=None",
    );

    volume::execute(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-1".to_string(),
            size: 20,
            expected_generation: None,
            online: false,
            attachment_id: None,
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume resize without expected_generation");
    let bodies = h.request_bodies("POST", "/v1/volumes/mutate");
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        bodies[1],
        serde_json::json!({
            "volume_id": "vol-1",
            "action": "resize",
            "force": false,
            "resize_bytes": 20i64 * 1024 * 1024 * 1024,
        })
    );
    assert!(bodies[1].get("expected_generation").is_none());
    h.mutations.assert_recorded(
        "mutate_volume_options:resize_bytes=Some(21474836480):expected_generation=None:vm_id=None",
    );
}

/// #1203: explicit online resize flags fail closed locally before any request;
/// absent/withheld capability evidence is refused by the durable read gate
/// without sending online intent or a mutation.
#[tokio::test]
async fn online_resize_flags_and_default_off_gate_fail_closed_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let yes = Confirmation::assume_yes();

    for (online, attachment_id, needle) in [
        (
            false,
            Some("disk-online-1"),
            "--attachment-id requires --online",
        ),
        (true, None, "--online requires --attachment-id"),
        (true, Some("vol-1"), "distinct from the volume id"),
        (true, Some("bad/id"), "invalid --attachment-id"),
    ] {
        let err = volume::execute_with_confirmation(
            &client,
            volume::VolumeCommands::Resize {
                volume_id: "vol-1".to_string(),
                size: 2,
                expected_generation: Some(1),
                online,
                attachment_id: attachment_id.map(str::to_string),
                wait: false,
                timeout: 900,
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("invalid online carrier flags must fail locally");
        assert!(
            matches!(err, CliError::Parse(_) | CliError::Usage(_)),
            "{err:?}"
        );
        assert!(err.to_string().contains(needle), "{err}");
    }
    for expected_generation in [None, Some(0)] {
        let err = volume::execute_with_confirmation(
            &client,
            volume::VolumeCommands::Resize {
                volume_id: "vol-1".to_string(),
                size: 2,
                expected_generation,
                online: true,
                attachment_id: Some("disk-online-1".to_string()),
                wait: false,
                timeout: 900,
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("online volume resize requires positive --expected-generation locally");
        assert!(matches!(err, CliError::Usage(_)), "{err:?}");
        assert!(err.to_string().contains("--expected-generation"), "{err}");
    }
    assert_eq!(
        h.request_count(),
        0,
        "invalid online flags or missing online generation must fail before any request"
    );

    // Explicit core-managed authority WITHOUT the durable capability report:
    // the default-off gate fails closed before any mutation.
    h.seed_node_with_storage_classes_authority("n-1", &["local"], "core-managed")
        .await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Running", Some("Healthy"), Some("Running"))
        .await;
    h.seed_online_resize_volume("vol-online", "vm-1", "disk-online-1")
        .await;

    let err = volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-online".to_string(),
            size: 2,
            expected_generation: Some(3),
            online: true,
            attachment_id: Some("disk-online-1".to_string()),
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("default-off capability must refuse online resize");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    assert!(err.to_string().contains("not durably advertised"), "{err}");

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Resize {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-online".to_string(),
                size: 2,
                expected_generation: 3,
                online: true,
                attachment_id: Some("disk-online-1".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("vm disk online resize must also fail closed on default-off capability");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    assert!(err.to_string().contains("not durably advertised"), "{err}");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate").len(),
        0,
        "default-off gate refusal must never dispatch a resize mutation"
    );
    assert!(
        h.mutations.calls().is_empty(),
        "mutation service must not be called: {:?}",
        h.mutations.calls()
    );
}

/// #1203: with durable capability, core-managed authority, strict Running VM,
/// local raw data scope, and matching durable attachment identity, both CLI
/// resize surfaces send explicit online intent and attachment binding; a
/// mismatched --attachment-id refuses before mutation.
#[tokio::test]
async fn online_resize_capability_gated_route_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes_authority("n-1", &["local"], "core-managed")
        .await;
    h.advertise_online_resize_capability("n-1").await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Running", Some("Healthy"), Some("Running"))
        .await;
    h.seed_online_resize_volume("vol-online", "vm-1", "disk-online-1")
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let yes = Confirmation::assume_yes();

    volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-online".to_string(),
            size: 2,
            expected_generation: Some(3),
            online: true,
            attachment_id: Some("disk-online-1".to_string()),
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect("online volume resize preflight and route");

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Resize {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-online".to_string(),
                size: 3,
                expected_generation: 3,
                online: true,
                attachment_id: Some("disk-online-1".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect("online vm disk resize preflight and route");

    let bodies = h.request_bodies("POST", "/v1/volumes/mutate");
    assert_eq!(
        bodies,
        vec![
            serde_json::json!({
                "volume_id": "vol-online",
                "action": "resize",
                "force": false,
                "resize_bytes": 2i64 * 1024 * 1024 * 1024,
                "expected_generation": 3,
                "online": true,
                "attachment_id": "disk-online-1",
            }),
            serde_json::json!({
                "volume_id": "vol-online",
                "action": "resize",
                "force": false,
                "resize_bytes": 3i64 * 1024 * 1024 * 1024,
                "expected_generation": 3,
                "online": true,
                "attachment_id": "disk-online-1",
            }),
        ]
    );
    h.mutations
        .assert_recorded("mutate_volume_online:online=true:attachment_id=Some(\"disk-online-1\")");
    assert_eq!(h.request_bodies("POST", "/v1/volumes/get").len(), 2);

    let err = volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-online".to_string(),
            size: 2,
            expected_generation: Some(3),
            online: true,
            attachment_id: Some("disk-wrong".to_string()),
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("mismatched durable attachment id must refuse before mutation");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    assert!(err.to_string().contains("does not match"), "{err}");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate").len(),
        2,
        "mismatched attachment refusal must not dispatch"
    );
}

/// #1203: non-terminal partial online resize (`RetryPending` with
/// `RESIZE_STORAGE_GROWN_DEVICE_PENDING`) is never reported as success: wait
/// timeout surfaces the partial state and journaled cause explicitly.
#[tokio::test]
async fn partial_online_resize_retry_pending_wait_is_not_success_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes_authority("n-1", &["local"], "core-managed")
        .await;
    h.advertise_online_resize_capability("n-1").await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Running", Some("Healthy"), Some("Running"))
        .await;
    h.seed_online_resize_volume("vol-online", "vm-1", "disk-online-1")
        .await;
    h.seed_operation_ext(
        "op-vol-online",
        "RetryPending",
        Some("RESIZE_STORAGE_GROWN_DEVICE_PENDING"),
        Some(
            "online resize storage is grown and the device resize is pending; retrying the same operation id",
        ),
    )
    .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = volume::execute(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-online".to_string(),
            size: 2,
            expected_generation: Some(3),
            online: true,
            attachment_id: Some("disk-online-1".to_string()),
            wait: true,
            timeout: 0,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("RetryPending partial online resize must not exit successfully");
    match &err {
        CliError::Task(message) => {
            assert!(message.contains("RetryPending"), "{message}");
            assert!(
                message.contains("RESIZE_STORAGE_GROWN_DEVICE_PENDING"),
                "{message}"
            );
            assert!(message.contains("partially applied"), "{message}");
            assert!(message.contains("not success"), "{message}");
            assert!(message.contains("timed out after 0s"), "{message}");
        }
        other => panic!("expected Task error for partial pending wait, got {other:?}"),
    }
    assert_eq!(
        h.request_bodies("POST", "/v1/tasks/get"),
        vec![serde_json::json!({ "task_id": "op-vol-online" })]
    );

    // `task watch` on the same non-terminal partial row is also non-success
    // and surfaces the journaled cause with the pending status.
    let watch_err = task::execute(
        &client,
        task::TaskCommands::Watch {
            task_id: "op-vol-online".to_string(),
            timeout: 0,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("task watch on RetryPending partial row must not succeed");
    match &watch_err {
        CliError::Task(message) => {
            assert!(message.contains("RetryPending"), "{message}");
            assert!(
                message.contains("RESIZE_STORAGE_GROWN_DEVICE_PENDING"),
                "{message}"
            );
            assert!(message.contains("partially applied"), "{message}");
            assert!(message.contains("not success"), "{message}");
        }
        other => panic!("expected Task error for task watch, got {other:?}"),
    }
}

/// `chvctl vm snapshot list <vm_id>` — POST /v1/vms/snapshots with the
/// display columns the BFF serves.
#[tokio::test]
async fn vm_snapshot_list_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    h.seed_snapshot("b1", "a1", "snap-1", true).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::List {
                vm_id: "a1".to_string(),
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm snapshot list");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/snapshots"),
        vec![serde_json::json!({ "vm_id": "a1" })]
    );
    let resp = client
        .post("/v1/vms/snapshots", &serde_json::json!({ "vm_id": "a1" }))
        .await
        .expect("snapshot list through harness");
    let items = resp
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_columns_present(
        &items,
        &[
            "snapshot_id",
            "name",
            "description",
            "status",
            "size_bytes",
            "includes_memory",
            "created_at",
        ],
    );
    assert_eq!(items[0]["snapshot_id"], "b1");
    assert_eq!(items[0]["description"], "seeded snapshot");
}

/// `chvctl vm snapshot create` — sends vm_id/name (and optional description),
/// never includes_memory; the BFF derives the snapshot row metadata from the
/// VM's observed state.
#[tokio::test]
async fn vm_snapshot_create_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    h.seed_vm_observed_state("a1", "Running", Some("Healthy"), Some("Running"))
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Create {
                vm_id: "a1".to_string(),
                name: "snap-1".to_string(),
                description: Some("before upgrade".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm snapshot create");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/snapshots/create"),
        vec![serde_json::json!({
            "vm_id": "a1",
            "name": "snap-1",
            "description": "before upgrade",
        })]
    );
    let row: (String, String, Option<i64>, String) = sqlx::query_as(
        "SELECT vm_id, name, includes_memory, snapshot_path FROM vm_snapshots WHERE name = 'snap-1'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("created snapshot row");
    assert_eq!(row.0, "a1");
    assert_eq!(row.2, Some(1));
    assert!(row
        .3
        .starts_with(&h.agent_runtime_dir.to_string_lossy().to_string()));
    assert!(h
        .mutations
        .calls()
        .iter()
        .any(|c| c.starts_with("snapshot_vm:a1:")));

    vm::execute(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Create {
                vm_id: "a1".to_string(),
                name: "snap-2".to_string(),
                description: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm snapshot create with defaults");
    let bodies = h.request_bodies("POST", "/v1/vms/snapshots/create");
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        bodies[1],
        serde_json::json!({
            "vm_id": "a1",
            "name": "snap-2",
        })
    );
    assert!(bodies[1].get("description").is_none());
    assert!(bodies[0].get("includes_memory").is_none());
    assert!(bodies[1].get("includes_memory").is_none());
}

/// `chvctl vm snapshot restore <snapshot_id>` — confirmation-gated; forwards
/// supplied expected_generation and omits it when absent.
#[tokio::test]
async fn vm_snapshot_restore_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Stopped", Some("Healthy"), None)
        .await;
    let snapshot_path = h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: Some(7),
                prefault: false,
                memory_restore_mode: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm snapshot restore");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/snapshots/restore"),
        vec![serde_json::json!({
            "snapshot_id": "snap-1",
            "expected_generation": 7,
        })]
    );
    h.mutations.assert_recorded(&format!(
        "restore_snapshot:vm-1:{}",
        snapshot_path.to_string_lossy()
    ));
    h.mutations
        .assert_recorded("restore_snapshot_options:expected_generation=Some(7)");

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: None,
                prefault: false,
                memory_restore_mode: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm snapshot restore without expected_generation");
    let bodies = h.request_bodies("POST", "/v1/vms/snapshots/restore");
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1], serde_json::json!({ "snapshot_id": "snap-1" }));
    assert!(bodies[1].get("expected_generation").is_none());
    h.mutations
        .assert_recorded("restore_snapshot_options:expected_generation=None");
}

/// #1259: advanced restore flags are forwarded only when supplied, validated
/// locally before confirmation, and OnDemand prints the snapshot-retention
/// warning without making OnDemand the default.
#[tokio::test]
async fn vm_snapshot_restore_options_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Stopped", Some("Healthy"), None)
        .await;
    h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    // Explicit prefault + Copy: both fields forwarded and canonicalized.
    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: Some(7),
                prefault: true,
                memory_restore_mode: Some("copy".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("prefault + Copy restore must dispatch");
    let bodies = h.request_bodies("POST", "/v1/vms/snapshots/restore");
    assert_eq!(
        bodies.last().unwrap(),
        &serde_json::json!({
            "snapshot_id": "snap-1",
            "expected_generation": 7,
            "prefault": true,
            "memory_restore_mode": "Copy",
        })
    );
    h.mutations.assert_recorded(
        "restore_snapshot_restore_options:prefault=Some(true):memory_restore_mode=Some(\"Copy\")",
    );

    // OnDemand canonicalizes variants and forwards only the supplied field.
    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: None,
                prefault: false,
                memory_restore_mode: Some("on_demand".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("OnDemand restore must dispatch");
    let bodies = h.request_bodies("POST", "/v1/vms/snapshots/restore");
    assert_eq!(
        bodies.last().unwrap(),
        &serde_json::json!({
            "snapshot_id": "snap-1",
            "memory_restore_mode": "OnDemand",
        })
    );
    h.mutations.assert_recorded(
        "restore_snapshot_restore_options:prefault=None:memory_restore_mode=Some(\"OnDemand\")",
    );

    // Invalid mode and invalid combination fail before confirmation/request.
    let requests_before = h.request_count();
    let calls_before = h.mutations.calls().len();
    let invalid_mode = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: Some(7),
                prefault: false,
                memory_restore_mode: Some("Bogus".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::non_interactive(),
    )
    .await
    .expect_err("invalid mode must fail locally before confirmation");
    let message = invalid_mode.to_string();
    assert!(
        message.contains("invalid --memory-restore-mode") && message.contains("Copy"),
        "unexpected invalid mode error: {message}"
    );

    let conflict = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: Some(7),
                prefault: true,
                memory_restore_mode: Some("OnDemand".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::non_interactive(),
    )
    .await
    .expect_err("prefault + OnDemand must fail locally before confirmation");
    let message = conflict.to_string();
    assert!(
        message.contains("'prefault' cannot be combined with 'memory_restore_mode=ondemand'"),
        "unexpected conflict error: {message}"
    );
    assert_eq!(
        h.request_count(),
        requests_before,
        "local validation failures must send zero requests"
    );
    assert_eq!(
        h.mutations.calls().len(),
        calls_before,
        "local validation failures must not dispatch mutations"
    );
}

/// #1259 binary-level: OnDemand prints the retention/delete-refusal note; a
/// default restore omits it.
#[tokio::test]
async fn cli_snapshot_restore_ondemand_warning_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Stopped", Some("Healthy"), None)
        .await;
    h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
    let token = h.seed_jwt_as("operator").await;

    let run = |extra: Vec<&'static str>| {
        let url = h.url.clone();
        let token = token.clone();
        async move {
            let mut args = vec![
                "--server",
                url.as_str(),
                "--token",
                token.as_str(),
                "--yes",
                "--allow-version-mismatch",
                "vm",
                "snapshot",
                "restore",
                "snap-1",
            ];
            args.extend(extra);
            tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
                .env(
                    "XDG_CONFIG_HOME",
                    "/nonexistent/chvctl-snapshot-restore-options-test",
                )
                .args(args)
                .output()
                .await
                .expect("run chvctl vm snapshot restore")
        }
    };

    let ondemand = run(vec!["--memory-restore-mode", "OnDemand"]).await;
    assert!(
        ondemand.status.success(),
        "stderr {}",
        String::from_utf8_lossy(&ondemand.stderr)
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&ondemand.stdout),
        String::from_utf8_lossy(&ondemand.stderr)
    );
    assert!(
        combined.contains(
            "OnDemand restore: keep this snapshot until the VM is stopped or deleted; deleting it is refused while the restore is active."
        ),
        "OnDemand restore must surface the delete-refusal warning: {combined}"
    );
    let bodies = h.request_bodies("POST", "/v1/vms/snapshots/restore");
    assert_eq!(
        bodies.last().unwrap(),
        &serde_json::json!({
            "snapshot_id": "snap-1",
            "memory_restore_mode": "OnDemand",
        })
    );

    let default = run(Vec::new()).await;
    assert!(
        default.status.success(),
        "stderr {}",
        String::from_utf8_lossy(&default.stderr)
    );
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&default.stdout),
        String::from_utf8_lossy(&default.stderr)
    );
    assert!(
        !combined.contains("OnDemand restore"),
        "default restore must not print an OnDemand warning: {combined}"
    );
    let bodies = h.request_bodies("POST", "/v1/vms/snapshots/restore");
    assert_eq!(
        bodies.last().unwrap(),
        &serde_json::json!({ "snapshot_id": "snap-1" }),
        "omitted restore flags must preserve the legacy request body"
    );
}

/// Running-VM restore is refused by the BFF power-state gate and surfaced as
/// a 400 through the command's error path.
#[tokio::test]
async fn vm_snapshot_restore_running_rejected_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_observed_state("vm-1", "Running", Some("Healthy"), Some("Running"))
        .await;
    h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
    let token = h.seed_jwt_as("operator").await;

    let result = vm::execute_with_confirmation(
        &h.client(Some(token)),
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: Some(7),
                prefault: false,
                memory_restore_mode: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await;
    assert_api_error(result, 400);
    assert!(h.mutations.calls().is_empty());
}

/// `chvctl vm snapshot delete <snapshot_id>` — synchronous delete with no
/// task id; removes the row and backing artifact, requests only snapshot_id.
#[tokio::test]
async fn vm_snapshot_delete_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    let snapshot_path = h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
    std::fs::create_dir_all(&snapshot_path).expect("snapshot artifact dir");
    std::fs::write(snapshot_path.join("state.json"), b"{}").expect("snapshot artifact file");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Delete {
                snapshot_id: "snap-1".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm snapshot delete");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/snapshots/delete"),
        vec![serde_json::json!({ "snapshot_id": "snap-1" })]
    );
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM vm_snapshots WHERE snapshot_id = 'snap-1'")
            .fetch_one(&h.pool)
            .await
            .expect("count snapshot rows");
    assert_eq!(rows, 0);
    assert!(!snapshot_path.exists(), "delete must remove the artifact");
    assert!(
        h.mutations.calls().is_empty(),
        "snapshot delete is synchronous and must not call the mutation service"
    );
}

/// Missing snapshot delete surfaces the BFF 404.
#[tokio::test]
async fn vm_snapshot_delete_missing_rejected_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let result = vm::execute_with_confirmation(
        &h.client(Some(token)),
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Delete {
                snapshot_id: "snap-missing".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await;
    assert_api_error(result, 404);
}

/// `chvctl vm boot-log <vm_id>` — POST /v1/vms/console body `{vm_id}` and
/// the BFF response carries vm_id/content/lines.
#[tokio::test]
async fn vm_boot_log_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.advertise_console_rpc("n-1").await;
    h.seed_vm("a1").await;
    h.set_agent_boot_log("a1", "line one\nline two\n");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::BootLog {
            vm_id: "a1".to_string(),
            follow: false,
            interval: 2,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm boot-log");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/console"),
        vec![serde_json::json!({ "vm_id": "a1" })]
    );
    let resp = client
        .post("/v1/vms/console", &serde_json::json!({ "vm_id": "a1" }))
        .await
        .expect("boot-log response through harness");
    assert_eq!(resp["vm_id"], "a1");
    assert_eq!(resp["content"], "line one\nline two\n");
    assert_eq!(resp["lines"], 2);

    let requests = h.console_boot_log_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].node_id, "n-1");
    assert_eq!(requests[0].vm_id, "a1");
    let verifier = chv_common::ConsoleTicketSigner::from_ed25519_pem(TEST_CONSOLE_SIGNING_KEY_PEM)
        .expect("test signer")
        .verifier("n-1")
        .expect("node verifier");
    let claims = verifier
        .validate(&requests[0].ticket, chv_common::CONSOLE_LOG_AUDIENCE)
        .expect("BFF must send a valid node-bound hardened boot-log ticket");
    assert_eq!(claims.sub, "a1");
    assert_eq!(claims.node_id, "n-1");
    assert_ne!(requests[0].ticket, requests[1].ticket);
}

/// `chvctl vm boot-log <vm_id>` — a removed owning node surfaces the BFF's
/// typed 503 `CONSOLE_ROUTE_UNAVAILABLE` instead of falling back to a stale
/// local runtime file.
#[tokio::test]
async fn vm_boot_log_removed_node_is_typed_unavailable_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    let log_dir = h.agent_runtime_dir.join("vms").join("a1");
    std::fs::create_dir_all(&log_dir).expect("console log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n")
        .expect("stale local console log");
    sqlx::query(
        "UPDATE nodes SET removed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
         membership_state = 'removed' WHERE node_id = 'n-1'",
    )
    .execute(&h.pool)
    .await
    .expect("tombstone node");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = vm::execute(
        &client,
        vm::VmCommands::BootLog {
            vm_id: "a1".to_string(),
            follow: false,
            interval: 2,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("removed node boot-log must fail with typed 503");
    match err {
        CliError::Api { status, message } => {
            assert_eq!(status, 503, "message: {message}");
            assert!(
                message.contains("CONSOLE_ROUTE_UNAVAILABLE"),
                "typed code must surface through chvctl: {message}"
            );
            assert!(
                !message.contains("STALE_LOCAL_BOOT_LOG"),
                "removed node must never return the stale local log: {message}"
            );
        }
        other => panic!("expected typed API error, got {other:?}"),
    }
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/console"),
        vec![serde_json::json!({ "vm_id": "a1" })]
    );
}

/// `chvctl vm boot-log <vm_id>` — an owning node without `console.rpc-v1`
/// (old agent) fails closed with typed 503 and never reads a stale local log.
#[tokio::test]
async fn vm_boot_log_missing_node_capability_is_typed_unavailable_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    let log_dir = h.agent_runtime_dir.join("vms").join("a1");
    std::fs::create_dir_all(&log_dir).expect("console log dir");
    std::fs::write(log_dir.join("console.log"), "STALE_LOCAL_BOOT_LOG\n")
        .expect("stale local console log");
    h.set_agent_boot_log("a1", "MUST_NOT_BE_CALLED\n");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = vm::execute(
        &client,
        vm::VmCommands::BootLog {
            vm_id: "a1".to_string(),
            follow: false,
            interval: 2,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("node without console.rpc-v1 must fail typed 503");
    match err {
        CliError::Api { status, message } => {
            assert_eq!(status, 503, "message: {message}");
            assert!(
                message.contains("CONSOLE_ROUTE_UNAVAILABLE"),
                "typed code must surface through chvctl: {message}"
            );
            assert!(!message.contains("STALE_LOCAL_BOOT_LOG"));
        }
        other => panic!("expected typed API error, got {other:?}"),
    }
    assert!(
        h.console_boot_log_requests().is_empty(),
        "missing capability must fail before calling the console transport"
    );
}

/// `chvctl vm boot-log <vm_id>` — remote agent path: the BFF fetches the
/// owning agent's `/vms/{vm_id}/console-log` with a bearer boot-log ticket and
/// the CLI renders the returned log.
#[tokio::test]
async fn vm_boot_log_remote_agent_path_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.advertise_console_rpc("n-1").await;
    h.seed_vm("a1").await;
    h.set_agent_boot_log("a1", "remote boot\n");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token.clone()));

    let result = vm::execute(
        &client,
        vm::VmCommands::BootLog {
            vm_id: "a1".to_string(),
            follow: false,
            interval: 2,
        },
        &OutputFormat::Json,
    )
    .await;
    result.expect("remote boot-log through chvctl");

    let run = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env(
            "XDG_CONFIG_HOME",
            "/nonexistent/chvctl-remote-boot-log-test",
        )
        .env_remove("CHVCTL_CA_CERT")
        .args([
            "--server",
            &h.url,
            "--token",
            &token,
            "--output",
            "json",
            "--allow-version-mismatch",
            "vm",
            "boot-log",
            "a1",
        ])
        .output()
        .await
        .expect("run chvctl vm boot-log");
    assert!(
        run.status.success(),
        "chvctl vm boot-log failed; stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        stdout.contains("remote boot"),
        "CLI output must contain the remote log content: {stdout:?}"
    );
    let parsed: Value =
        serde_json::from_str(&stdout).expect("boot-log stdout is one JSON document");
    assert_eq!(parsed["vm_id"], "a1");
    assert_eq!(parsed["content"], "remote boot\n");
    assert_eq!(parsed["lines"], 1);

    let requests = h.console_boot_log_requests();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[0].ticket, requests[1].ticket,
        "sequential requests must mint unique boot-log tickets"
    );
    let verifier = chv_common::ConsoleTicketSigner::from_ed25519_pem(TEST_CONSOLE_SIGNING_KEY_PEM)
        .expect("test signer")
        .verifier("n-1")
        .expect("node verifier");
    for request in &requests {
        assert_eq!(request.node_id, "n-1");
        assert_eq!(request.vm_id, "a1");
        let claims = verifier
            .validate(&request.ticket, chv_common::CONSOLE_LOG_AUDIENCE)
            .expect("every boot-log ticket must be hardened and node-bound");
        assert_eq!(claims.sub, "a1");
        assert_eq!(claims.node_id, "n-1");
        assert!(!claims.jti.is_empty());
    }
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/console"),
        vec![
            serde_json::json!({ "vm_id": "a1" }),
            serde_json::json!({ "vm_id": "a1" })
        ]
    );
}

#[tokio::test]
async fn vm_console_route_and_unreachable_error_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind closed port");
    let closed_addr = closed.local_addr().expect("closed addr");
    drop(closed);
    h.set_node_agent_ws_address("n-1", &closed_addr.to_string())
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let err = vm::execute(
        &client,
        vm::VmCommands::Console {
            vm_id: "a1".to_string(),
        },
        &OutputFormat::Table,
    )
    .await
    .expect_err("unreachable console endpoint must fail");
    assert!(matches!(err, CliError::Http(_)), "{err:?}");
    let message = err.to_string();
    assert!(
        message.contains("failed to connect console WebSocket"),
        "{message}"
    );
    assert!(
        message.contains("is the VM running and the node agent reachable?"),
        "{message}"
    );
    assert!(h
        .request_routes()
        .contains(&("GET".to_string(), "/v1/vms/a1/console-url".to_string())));
}

/// `chvctl vm console <vm_id>` — end-to-end relay: token stays in the
/// WebSocket subprotocol (never the URL), stdin bytes are sent as binary
/// frames, server output is written to stdout, and Ctrl-] (`0x1D`) detaches
/// cleanly with a close frame.
#[tokio::test]
async fn vm_console_relay_ctrl_bracket_detach_row() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::handshake::server::{
        Request as WsRequest, Response as WsResponse,
    };
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::Message;

    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    let token = h.seed_jwt_as("operator").await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake agent console listener");
    let ws_addr = listener.local_addr().expect("fake ws addr");
    h.set_node_agent_ws_address("n-1", &ws_addr.to_string())
        .await;

    let captured_path = Arc::new(Mutex::new(String::new()));
    let captured_protocol = Arc::new(Mutex::new(String::new()));
    let server_path = captured_path.clone();
    let server_protocol = captured_protocol.clone();
    let (input_tx, input_rx) = tokio::sync::oneshot::channel();
    let (output_tx, output_rx) = tokio::sync::oneshot::channel();
    let (close_tx, close_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept console ws");
        let path_slot = server_path;
        let protocol_slot = server_protocol;
        let mut ws = tokio_tungstenite::accept_hdr_async(
            stream,
            move |request: &WsRequest, mut response: WsResponse| {
                *path_slot.lock().unwrap() = request.uri().to_string();
                let protocol = request
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                *protocol_slot.lock().unwrap() = protocol.clone();
                if !protocol.is_empty() {
                    response.headers_mut().insert(
                        "sec-websocket-protocol",
                        HeaderValue::from_str(&protocol).expect("protocol header"),
                    );
                }
                Ok(response)
            },
        )
        .await
        .expect("accept console handshake");

        let first = ws
            .next()
            .await
            .expect("client input frame")
            .expect("valid ws frame");
        let input = match first {
            Message::Binary(bytes) => bytes.to_vec(),
            other => panic!("expected binary input frame, got {other:?}"),
        };
        input_tx.send(input).expect("signal captured input");
        ws.send(Message::Binary(b"serial-output\n".to_vec().into()))
            .await
            .expect("send serial output");
        output_tx.send(()).expect("signal output sent");

        let mut saw_close = false;
        while let Some(frame) = ws.next().await {
            match frame {
                Ok(Message::Close(_)) => {
                    saw_close = true;
                    break;
                }
                Ok(Message::Binary(bytes)) => {
                    panic!("unexpected binary frame after detach: {bytes:?}")
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        close_tx.send(saw_close).expect("signal close");
    });

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-console-relay-test")
        .args([
            "--server",
            &h.url,
            "--token",
            &token,
            "--allow-version-mismatch",
            "--output",
            "table",
            "vm",
            "console",
            "a1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn chvctl vm console");
    let mut stdin = child.stdin.take().expect("child stdin");
    let mut stdout = child.stdout.take().expect("child stdout");
    let mut stderr = child.stderr.take().expect("child stderr");

    stdin.write_all(b"ls\n").await.expect("write console input");
    stdin.flush().await.expect("flush console input");
    let observed_input = tokio::time::timeout(std::time::Duration::from_secs(10), input_rx)
        .await
        .expect("input capture timed out")
        .expect("input captured");
    assert_eq!(observed_input, b"ls\n");
    tokio::time::timeout(std::time::Duration::from_secs(10), output_rx)
        .await
        .expect("output send timed out")
        .expect("output sent");

    let mut collected = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(std::time::Duration::from_secs(10), stdout.read(&mut buf))
            .await
            .expect("console stdout timed out")
            .expect("read console stdout");
        if n == 0 {
            break;
        }
        collected.extend_from_slice(&buf[..n]);
        if String::from_utf8_lossy(&collected).contains("serial-output\n") {
            break;
        }
    }
    assert!(
        String::from_utf8_lossy(&collected).contains("serial-output\n"),
        "console stdout: {:?}",
        String::from_utf8_lossy(&collected)
    );

    // Ctrl-] detaches cleanly without closing stdin first.
    stdin
        .write_all(&[0x1D])
        .await
        .expect("write detach key to console stdin");
    stdin.flush().await.expect("flush detach key");
    drop(stdin);

    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("chvctl console exit timed out")
        .expect("wait chvctl console");
    let mut stderr_text = String::new();
    stderr
        .read_to_string(&mut stderr_text)
        .await
        .expect("read console stderr");
    assert!(
        status.success(),
        "console should detach cleanly: stderr {stderr_text:?}"
    );
    let saw_close = tokio::time::timeout(std::time::Duration::from_secs(10), close_rx)
        .await
        .expect("close signal timed out")
        .expect("close observed");
    assert!(saw_close, "Ctrl-] must send a WebSocket close frame");
    server.await.expect("console server task");

    let path = captured_path.lock().unwrap().clone();
    let protocol = captured_protocol.lock().unwrap().clone();
    assert_eq!(path, "/vms/a1/console");
    assert!(
        !path.contains('?'),
        "token must not be in URL query: {path}"
    );
    assert!(!protocol.is_empty(), "ticket must be the subprotocol");
    assert!(
        !path.contains(&protocol),
        "token must not appear in the URL: path={path:?} token={protocol:?}"
    );
    assert_eq!(
        protocol.split('.').count(),
        3,
        "subprotocol is a console JWT"
    );
    assert!(h
        .request_routes()
        .contains(&("GET".to_string(), "/v1/vms/a1/console-url".to_string())));
}

/// Regression: when the fake console server closes the WebSocket while the
/// child's stdin pipe remains open, `chvctl vm console` must exit promptly.
/// Tokio's blocking stdin read cannot be cancelled and used to keep runtime
/// shutdown pending forever after the server side closed.
#[tokio::test]
async fn vm_console_exits_promptly_when_server_closes_with_open_stdin_row() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::handshake::server::{
        Request as WsRequest, Response as WsResponse,
    };
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use tokio_tungstenite::tungstenite::Message;

    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("a1").await;
    let token = h.seed_jwt_as("operator").await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake agent console listener");
    let ws_addr = listener.local_addr().expect("fake ws addr");
    h.set_node_agent_ws_address("n-1", &ws_addr.to_string())
        .await;

    let (connected_tx, connected_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept console ws");
        let mut ws = tokio_tungstenite::accept_hdr_async(
            stream,
            move |request: &WsRequest, mut response: WsResponse| {
                let protocol = request
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                if !protocol.is_empty() {
                    response.headers_mut().insert(
                        "sec-websocket-protocol",
                        HeaderValue::from_str(&protocol).expect("protocol header"),
                    );
                }
                Ok(response)
            },
        )
        .await
        .expect("accept console handshake");
        connected_tx.send(()).expect("signal connected");
        ws.send(Message::Close(None))
            .await
            .expect("server close frame");
    });

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-console-close-test")
        .args([
            "--server",
            &h.url,
            "--token",
            &token,
            "--allow-version-mismatch",
            "--output",
            "table",
            "vm",
            "console",
            "a1",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn chvctl vm console");
    // Keep the child's stdin pipe open for the whole test (no EOF, no input).
    let _stdin = child.stdin.take().expect("child stdin");
    let mut stderr = child.stderr.take().expect("child stderr");
    tokio::time::timeout(std::time::Duration::from_secs(10), connected_rx)
        .await
        .expect("console handshake timed out")
        .expect("console handshake signaled");

    let status = match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
        Ok(status) => status.expect("wait chvctl console"),
        Err(_) => {
            let _ = child.kill().await;
            panic!("chvctl vm console hung after server closed WebSocket with stdin still open");
        }
    };
    let mut stderr_text = String::new();
    use tokio::io::AsyncReadExt;
    stderr
        .read_to_string(&mut stderr_text)
        .await
        .expect("read console stderr");
    assert!(
        status.success(),
        "server-initiated close should detach cleanly: stderr {stderr_text:?}"
    );
    server.await.expect("console server task");
}

/// Binary-level: `vm disk resize --output json` emits one machine document
/// on stdout and the truthful operator guest-filesystem-growth note on
/// stderr.
#[tokio::test]
async fn cli_vm_disk_resize_machine_stderr_note_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_data_volume("vol-1", Some("vm-1")).await;
    let token = h.seed_jwt_as("operator").await;

    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
        .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-disk-resize-test")
        .args([
            "--server",
            &h.url,
            "--token",
            &token,
            "--allow-version-mismatch",
            "--output",
            "json",
            "vm",
            "disk",
            "resize",
            "vm-1",
            "vol-1",
            "--size",
            "10",
            "--expected-generation",
            "4",
        ])
        .output()
        .await
        .expect("run chvctl vm disk resize");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: Value = serde_json::from_str(&stdout).expect("one JSON document");
    assert_eq!(doc["volume_id"], "vol-1", "{doc}");
    assert_eq!(doc["task_id"], "op-vol-1", "{doc}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "resizing grows the virtual disk only; expanding the guest filesystem is the operator's job."
        ),
        "guest-filesystem-growth note missing from stderr: {stderr}"
    );
    assert_eq!(
        h.request_routes(),
        vec![
            ("GET".to_string(), "/api/v1/version".to_string()),
            ("POST".to_string(), "/v1/volumes/get".to_string()),
            ("POST".to_string(), "/v1/volumes/mutate".to_string()),
        ]
    );
}

/// Every new mutating `--wait` command validates an overflowing `--timeout`
/// with the shared deadline helper before any request.
#[tokio::test]
async fn new_wait_commands_timeout_overflow_sends_no_request() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let yes = Confirmation::assume_yes();

    let cases: Vec<(&str, Result<(), CliError>)> = vec![
        (
            "vm disk add",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Disk {
                    command: vm::VmDiskCommands::Add {
                        vm_id: "vm-1".to_string(),
                        size: 1,
                        class: None,
                        name: None,
                        max_bytes_per_sec: None,
                        max_iops: None,
                        max_bytes_burst: None,
                        max_iops_burst: None,
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm disk attach",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Disk {
                    command: vm::VmDiskCommands::Attach {
                        vm_id: "vm-1".to_string(),
                        volume_id: "vol-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm disk detach",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Disk {
                    command: vm::VmDiskCommands::Detach {
                        vm_id: "vm-1".to_string(),
                        volume_id: "vol-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm disk resize",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Disk {
                    command: vm::VmDiskCommands::Resize {
                        vm_id: "vm-1".to_string(),
                        volume_id: "vol-1".to_string(),
                        size: 2,
                        expected_generation: 1,
                        online: false,
                        attachment_id: None,
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm nic add",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::Add {
                        vm_id: "vm-1".to_string(),
                        network: "net-1".to_string(),
                        mac: None,
                        attachment_id: None,
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm nic remove",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::Remove {
                        vm_id: "vm-1".to_string(),
                        attachment_id: "nic-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm nic set",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::Set {
                        vm_id: "vm-1".to_string(),
                        attachment_id: "nic-1".to_string(),
                        network: "net-2".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm snapshot create",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Create {
                        vm_id: "vm-1".to_string(),
                        name: "snap-1".to_string(),
                        description: None,
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm snapshot restore",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Restore {
                        snapshot_id: "snap-1".to_string(),
                        expected_generation: Some(1),
                        prefault: false,
                        memory_restore_mode: None,
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "vm snapshot delete",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Delete {
                        snapshot_id: "snap-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "volume attach",
            volume::execute_with_confirmation(
                &client,
                volume::VolumeCommands::Attach {
                    volume_id: "vol-1".to_string(),
                    vm: "vm-1".to_string(),
                    wait: true,
                    timeout: u64::MAX,
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "volume detach",
            volume::execute_with_confirmation(
                &client,
                volume::VolumeCommands::Detach {
                    volume_id: "vol-1".to_string(),
                    wait: true,
                    timeout: u64::MAX,
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
        (
            "volume resize",
            volume::execute_with_confirmation(
                &client,
                volume::VolumeCommands::Resize {
                    volume_id: "vol-1".to_string(),
                    size: 2,
                    expected_generation: None,
                    online: false,
                    attachment_id: None,
                    wait: true,
                    timeout: u64::MAX,
                },
                &OutputFormat::Json,
                &yes,
            )
            .await,
        ),
    ];
    for (action, result) in cases {
        let err = result.expect_err("overflowing timeout must be rejected locally");
        assert!(
            matches!(err, CliError::Usage(_)),
            "{action}: expected Usage error, got {err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains("--timeout") && message.contains("out of range"),
            "{action}: {message}"
        );
        assert_eq!(
            h.request_count(),
            0,
            "{action}: timeout overflow must fail before any request"
        );
    }
}

/// Local argument/output validation for the new verbs all fails before any
/// request (no network probe, no mutation).
#[tokio::test]
async fn new_commands_local_validation_sends_no_request() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let yes = Confirmation::assume_yes();

    let assert_no_request = |h: &Harness, action: &str, err: CliError, needle: &str| {
        assert!(
            matches!(err, CliError::Parse(_) | CliError::Usage(_)),
            "{action}: expected local Parse/Usage error, got {err:?}"
        );
        let message = err.to_string();
        assert!(message.contains(needle), "{action}: {message}");
        assert_eq!(h.request_count(), 0, "{action}: must not send a request");
    };

    for size in [0_i64, -1, 65537] {
        let err = vm::execute_with_confirmation(
            &client,
            vm::VmCommands::Disk {
                command: vm::VmDiskCommands::Add {
                    vm_id: "vm-1".to_string(),
                    size,
                    class: None,
                    name: None,
                    max_bytes_per_sec: None,
                    max_iops: None,
                    max_bytes_burst: None,
                    max_iops_burst: None,
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("invalid GiB size must be rejected locally");
        assert_no_request(&h, "vm disk add size", err, "--size");
    }
    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Add {
                vm_id: "vm-1".to_string(),
                size: 1,
                class: Some("bogus".to_string()),
                name: None,
                max_bytes_per_sec: None,
                max_iops: None,
                max_bytes_burst: None,
                max_iops_burst: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("unknown storage class must be rejected locally");
    assert_no_request(&h, "vm disk add class", err, "unknown storage_class");

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Add {
                vm_id: "vm-1".to_string(),
                size: 1,
                class: None,
                name: Some("bad/name".to_string()),
                max_bytes_per_sec: None,
                max_iops: None,
                max_bytes_burst: None,
                max_iops_burst: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid volume display name must be rejected locally");
    assert_no_request(&h, "vm disk add name", err, "--name");

    for size in [0_i64, 65537] {
        let err = volume::execute_with_confirmation(
            &client,
            volume::VolumeCommands::Resize {
                volume_id: "vol-1".to_string(),
                size,
                expected_generation: None,
                online: false,
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("invalid resize GiB size must be rejected locally");
        assert_no_request(&h, "volume resize size", err, "--size");
    }
    let err = volume::execute_with_confirmation(
        &client,
        volume::VolumeCommands::Resize {
            volume_id: "vol-1".to_string(),
            size: 2,
            expected_generation: Some(0),
            online: false,
            attachment_id: None,
            wait: false,
            timeout: 900,
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("zero expected_generation must be rejected locally");
    assert_no_request(&h, "volume resize generation", err, "--expected-generation");

    for size in [0_i64, -1, 65537] {
        let err = vm::execute_with_confirmation(
            &client,
            vm::VmCommands::Disk {
                command: vm::VmDiskCommands::Resize {
                    vm_id: "vm-1".to_string(),
                    volume_id: "vol-1".to_string(),
                    size,
                    expected_generation: 1,
                    online: false,
                    attachment_id: None,
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("invalid disk-resize GiB size must be rejected locally");
        assert_no_request(&h, "vm disk resize size", err, "--size");
    }
    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Resize {
                vm_id: "vm-1".to_string(),
                volume_id: "vol-1".to_string(),
                size: 2,
                expected_generation: 0,
                online: false,
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("zero disk-resize expected_generation must be rejected locally");
    assert_no_request(
        &h,
        "vm disk resize generation",
        err,
        "--expected-generation",
    );

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::List {
                vm_id: "bad/id".to_string(),
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid vm_id must be rejected locally");
    assert_no_request(&h, "vm nic list id", err, "vm_id");

    for network in ["", "bad/id"] {
        let err = vm::execute_with_confirmation(
            &client,
            vm::VmCommands::Nic {
                command: vm::VmNicCommands::Add {
                    vm_id: "vm-1".to_string(),
                    network: network.to_string(),
                    mac: None,
                    attachment_id: None,
                    wait: false,
                    timeout: 900,
                },
            },
            &OutputFormat::Json,
            &yes,
        )
        .await
        .expect_err("invalid --network must be rejected locally");
        assert_no_request(&h, "vm nic add network", err, "--network");
    }
    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Add {
                vm_id: "vm-1".to_string(),
                network: "net-1".to_string(),
                mac: Some("not-a-mac".to_string()),
                attachment_id: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid --mac must be rejected locally");
    assert_no_request(&h, "vm nic add mac", err, "--mac");
    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Add {
                vm_id: "vm-1".to_string(),
                network: "net-1".to_string(),
                mac: None,
                attachment_id: Some("bad/id".to_string()),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid --attachment-id must be rejected locally");
    assert_no_request(&h, "vm nic add attachment id", err, "--attachment-id");

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Remove {
                vm_id: "vm-1".to_string(),
                attachment_id: "bad/id".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid attachment_id on remove must be rejected locally");
    assert_no_request(&h, "vm nic remove attachment id", err, "attachment_id");

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_id: "bad/id".to_string(),
                network: "net-2".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid attachment_id on set must be rejected locally");
    assert_no_request(&h, "vm nic set attachment id", err, "attachment_id");
    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Nic {
            command: vm::VmNicCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_id: "nic-1".to_string(),
                network: "bad/id".to_string(),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("invalid --network on set must be rejected locally");
    assert_no_request(&h, "vm nic set network", err, "--network");

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Snapshot {
            command: vm::VmSnapshotCommands::Restore {
                snapshot_id: "snap-1".to_string(),
                expected_generation: Some(0),
                prefault: false,
                memory_restore_mode: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("zero expected_generation must be rejected locally");
    assert_no_request(
        &h,
        "snapshot restore generation",
        err,
        "--expected-generation",
    );

    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::BootLog {
            vm_id: "vm-1".to_string(),
            follow: false,
            interval: 0,
        },
        &OutputFormat::Json,
        &yes,
    )
    .await
    .expect_err("zero poll interval must be rejected locally");
    assert_no_request(&h, "boot-log interval", err, "--interval");

    for format in [OutputFormat::Json, OutputFormat::Yaml] {
        let err = vm::execute_with_confirmation(
            &client,
            vm::VmCommands::BootLog {
                vm_id: "vm-1".to_string(),
                follow: true,
                interval: 2,
            },
            &format,
            &yes,
        )
        .await
        .expect_err("boot-log --follow with machine output must be refused");
        assert_no_request(&h, "boot-log follow machine", err, "--output json|yaml");

        let err = vm::execute_with_confirmation(
            &client,
            vm::VmCommands::Console {
                vm_id: "vm-1".to_string(),
            },
            &format,
            &yes,
        )
        .await
        .expect_err("console with machine output must be refused");
        assert_no_request(&h, "console machine", err, "--output json|yaml");
    }
}

/// Pure local validation runs before destructive confirmation: bad local
/// arguments/values surface their own error even when confirmation would
/// refuse (non-TTY/no `--yes`). Main's startup non-TTY preflight still runs
/// before command dispatch in the binary.
#[tokio::test]
async fn destructive_local_validation_precedes_confirmation_row() {
    let h = Harness::start().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let non_tty = Confirmation::non_interactive();

    let cases: Vec<(&str, &str, Result<(), CliError>)> = vec![
        (
            "vm disk detach timeout",
            "--timeout",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Disk {
                    command: vm::VmDiskCommands::Detach {
                        vm_id: "vm-1".to_string(),
                        volume_id: "vol-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &non_tty,
            )
            .await,
        ),
        (
            "vm snapshot restore generation",
            "--expected-generation",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Restore {
                        snapshot_id: "snap-1".to_string(),
                        expected_generation: Some(0),
                        prefault: false,
                        memory_restore_mode: None,
                        wait: false,
                        timeout: 900,
                    },
                },
                &OutputFormat::Json,
                &non_tty,
            )
            .await,
        ),
        (
            "vm snapshot delete timeout",
            "--timeout",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Snapshot {
                    command: vm::VmSnapshotCommands::Delete {
                        snapshot_id: "snap-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &non_tty,
            )
            .await,
        ),
        (
            "vm nic remove timeout",
            "--timeout",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::Remove {
                        vm_id: "vm-1".to_string(),
                        attachment_id: "nic-1".to_string(),
                        wait: true,
                        timeout: u64::MAX,
                    },
                },
                &OutputFormat::Json,
                &non_tty,
            )
            .await,
        ),
        (
            "vm nic remove attachment id",
            "attachment_id",
            vm::execute_with_confirmation(
                &client,
                vm::VmCommands::Nic {
                    command: vm::VmNicCommands::Remove {
                        vm_id: "vm-1".to_string(),
                        attachment_id: "bad/id".to_string(),
                        wait: false,
                        timeout: 900,
                    },
                },
                &OutputFormat::Json,
                &non_tty,
            )
            .await,
        ),
        (
            "volume detach timeout",
            "--timeout",
            volume::execute_with_confirmation(
                &client,
                volume::VolumeCommands::Detach {
                    volume_id: "vol-1".to_string(),
                    wait: true,
                    timeout: u64::MAX,
                },
                &OutputFormat::Json,
                &non_tty,
            )
            .await,
        ),
    ];
    for (label, needle, result) in cases {
        let err = result.expect_err("local validation must fail before confirmation");
        assert!(
            matches!(err, CliError::Usage(_) | CliError::Parse(_)),
            "{label}: expected local error, got {err:?}"
        );
        let message = err.to_string();
        assert!(message.contains(needle), "{label}: {message}");
        assert!(
            !message.contains("TTY") && !message.contains("--yes"),
            "{label}: local validation must run before confirmation refusal: {message}"
        );
        assert_eq!(h.request_count(), 0, "{label}: must not send any request");
    }
}

/// Binary-level: `vm boot-log` machine output is exactly one document in
/// json/yaml; `vm boot-log --follow` and `vm console` refuse machine output
/// before any command request.
#[tokio::test]
async fn cli_boot_log_machine_stdout_and_console_refusals_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.advertise_console_rpc("n-1").await;
        h.seed_vm("a1").await;
        h.set_agent_boot_log("a1", "boot line 1\nboot line 2\n");
        let token = h.seed_jwt_as("operator").await;

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env(
                "XDG_CONFIG_HOME",
                "/nonexistent/chvctl-boot-log-machine-test",
            )
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--allow-version-mismatch",
                "vm",
                "boot-log",
                "a1",
            ])
            .output()
            .await
            .expect("run chvctl vm boot-log");
        assert!(
            out.status.success(),
            "{output}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["vm_id"], "a1", "{doc}");
        assert_eq!(doc["lines"], 2, "{doc}");
        assert_eq!(doc["content"], "boot line 1\nboot line 2\n", "{doc}");

        let console_route_count = |h: &Harness| {
            h.request_routes()
                .into_iter()
                .filter(|(_, path)| path == "/v1/vms/console" || path == "/v1/vms/a1/console-url")
                .count()
        };
        for command in [
            vec!["vm", "boot-log", "a1", "--follow"],
            vec!["vm", "console", "a1"],
        ] {
            let console_requests_before = console_route_count(&h);
            let refused = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
                .env(
                    "XDG_CONFIG_HOME",
                    "/nonexistent/chvctl-console-machine-test",
                )
                .args([
                    "--server",
                    &h.url,
                    "--token",
                    &token,
                    "--output",
                    output,
                    "--allow-version-mismatch",
                ])
                .args(&command)
                .output()
                .await
                .unwrap_or_else(|e| panic!("run chvctl {command:?}: {e}"));
            assert!(
                !refused.status.success(),
                "{output}: {command:?} must refuse machine output"
            );
            assert!(
                refused.stdout.is_empty(),
                "{output}: {command:?} refusal must keep stdout empty: {}",
                String::from_utf8_lossy(&refused.stdout)
            );
            let stderr = String::from_utf8_lossy(&refused.stderr);
            assert!(
                stderr.contains("--output json|yaml"),
                "{command:?}: {stderr}"
            );
            assert_eq!(
                console_route_count(&h),
                console_requests_before,
                "{command:?}: refusal must precede any console request"
            );
        }
    }
}

/// Binary-level: a new waiting mutation emits one machine document
/// (`accepted` + `status`) on stdout and status/progress on stderr.
#[tokio::test]
async fn cli_snapshot_restore_wait_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_vm("vm-1").await;
        h.seed_vm_observed_state("vm-1", "Stopped", Some("Healthy"), None)
            .await;
        h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
        h.seed_operation("op-vm-1").await;
        let token = h.seed_jwt_as("operator").await;

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-snapshot-wait-test")
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--yes",
                "--allow-version-mismatch",
                "vm",
                "snapshot",
                "restore",
                "snap-1",
                "--expected-generation",
                "7",
                "--wait",
            ])
            .output()
            .await
            .expect("run chvctl vm snapshot restore --wait");
        assert!(
            out.status.success(),
            "{output}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["accepted"]["task_id"], "op-vm-1", "{doc}");
        assert_eq!(doc["accepted"]["snapshot_id"], "snap-1", "{doc}");
        assert_eq!(doc["status"]["status"], "Succeeded", "{doc}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("Snapshot snap-1 restore accepted"),
            "{stderr}"
        );
        assert!(stderr.contains("Watching task op-vm-1..."), "{stderr}");
    }
}

/// Binary-level machine stdout on wait timeout: `volume attach --wait
/// --timeout 0` emits one combined `accepted` + last-observed `status`
/// document on stdout and exits non-zero for both json and yaml.
#[tokio::test]
async fn cli_wait_timeout_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node().await;
        h.seed_data_volume("vol-1", None).await;
        h.seed_operation_ext("op-vol-1", "Running", None, None)
            .await;
        let token = h.seed_jwt_as("operator").await;

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env("XDG_CONFIG_HOME", "/nonexistent/chvctl-wait-timeout-test")
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--allow-version-mismatch",
                "volume",
                "attach",
                "vol-1",
                "--vm",
                "vm-1",
                "--wait",
                "--timeout",
                "0",
            ])
            .output()
            .await
            .expect("run chvctl volume attach --wait --timeout 0");
        assert!(
            !out.status.success(),
            "{output}: timed-out wait must exit non-zero"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["accepted"]["task_id"], "op-vol-1", "{doc}");
        assert_eq!(doc["accepted"]["volume_id"], "vol-1", "{doc}");
        assert_eq!(doc["status"]["status"], "Running", "{doc}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("timed out after 0s"), "{stderr}");
    }
}

/// Binary-level machine stdout on `vm disk add --wait --timeout 0`: the
/// create-timeout result is one combined `{ volume_create: { accepted,
/// status } }` document, exits non-zero, and does not submit attach.
#[tokio::test]
async fn cli_disk_add_wait_timeout_machine_stdout_row() {
    for output in ["json", "yaml"] {
        let h = Harness::start().await;
        h.seed_node_with_storage_classes("n-1", &["local"]).await;
        h.seed_vm("vm-1").await;
        let token = h.seed_jwt_as("operator").await;

        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env(
                "XDG_CONFIG_HOME",
                "/nonexistent/chvctl-disk-add-timeout-test",
            )
            .args([
                "--server",
                &h.url,
                "--token",
                &token,
                "--output",
                output,
                "--allow-version-mismatch",
                "vm",
                "disk",
                "add",
                "vm-1",
                "--size",
                "1",
                "--wait",
                "--timeout",
                "0",
            ])
            .output()
            .await
            .expect("run chvctl vm disk add --wait --timeout 0");
        assert!(
            !out.status.success(),
            "{output}: timed-out disk add must exit non-zero"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("\n---"),
            "{output}: machine stdout must be one document: {stdout}"
        );
        let doc: Value = match output {
            "json" => serde_json::from_str(&stdout).expect("one JSON document"),
            "yaml" => serde_saphyr::from_str(&stdout).expect("one YAML document"),
            other => panic!("unexpected output format {other}"),
        };
        assert_eq!(doc["volume_create"]["accepted"]["accepted"], true, "{doc}");
        assert!(
            doc["volume_create"]["accepted"]["task_id"]
                .as_str()
                .is_some_and(|task_id| !task_id.is_empty()),
            "{doc}"
        );
        assert!(doc["volume_create"]["status"].is_object(), "{doc}");
        assert!(doc.get("attach").is_none(), "{doc}");
        assert!(
            h.request_bodies("POST", "/v1/volumes/mutate").is_empty(),
            "create timeout must stop before attach"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("timed out after 0s"), "{stderr}");
    }
}

/// Binary-level: without `--wait`, the new async mutating commands print an
/// acceptance line naming the task id and never claim completion.
#[tokio::test]
async fn cli_new_async_mutations_acceptance_output_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-1", &["local"]).await;
    h.seed_vm("vm-1").await;
    h.seed_vm("a1").await;
    h.seed_data_volume("vol-1", Some("vm-1")).await;
    h.seed_snapshot("snap-1", "vm-1", "snap-1", false).await;
    let token = h.seed_jwt_as("operator").await;

    async fn run_chvctl(url: &str, token: &str, args: &[&str]) -> String {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_chvctl"))
            .env(
                "XDG_CONFIG_HOME",
                "/nonexistent/chvctl-acceptance-output-test",
            )
            .args([
                "--server",
                url,
                "--token",
                token,
                "--yes",
                "--allow-version-mismatch",
            ])
            .args(args)
            .output()
            .await
            .unwrap_or_else(|e| panic!("run chvctl {args:?}: {e}"));
        assert!(
            out.status.success(),
            "{args:?}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    let attach = run_chvctl(
        &h.url,
        &token,
        &["volume", "attach", "vol-1", "--vm", "vm-1"],
    )
    .await;
    assert!(attach.contains("Volume vol-1 attach accepted"), "{attach}");
    assert!(attach.contains("task op-vol-1"), "{attach}");
    assert!(!attach.contains("attached"), "{attach}");

    let detach = run_chvctl(&h.url, &token, &["volume", "detach", "vol-1"]).await;
    assert!(detach.contains("Volume vol-1 detach accepted"), "{detach}");
    assert!(detach.contains("task op-vol-1"), "{detach}");

    let resize = run_chvctl(
        &h.url,
        &token,
        &["volume", "resize", "vol-1", "--size", "2"],
    )
    .await;
    assert!(resize.contains("Volume vol-1 resize accepted"), "{resize}");
    assert!(resize.contains("task op-vol-1"), "{resize}");

    let disk_attach = run_chvctl(&h.url, &token, &["vm", "disk", "attach", "vm-1", "vol-1"]).await;
    assert!(
        disk_attach.contains("Volume vol-1 attach accepted for VM vm-1"),
        "{disk_attach}"
    );
    assert!(disk_attach.contains("task op-vol-1"), "{disk_attach}");

    let disk_detach = run_chvctl(&h.url, &token, &["vm", "disk", "detach", "vm-1", "vol-1"]).await;
    assert!(
        disk_detach.contains("Volume vol-1 detach accepted from VM vm-1"),
        "{disk_detach}"
    );
    assert!(disk_detach.contains("task op-vol-1"), "{disk_detach}");

    let snapshot_create = run_chvctl(
        &h.url,
        &token,
        &["vm", "snapshot", "create", "a1", "--name", "snap-1"],
    )
    .await;
    assert!(
        snapshot_create.contains("Snapshot 'snap-1' creation accepted for VM a1"),
        "{snapshot_create}"
    );
    assert!(snapshot_create.contains("task op-a1"), "{snapshot_create}");

    let restore = run_chvctl(
        &h.url,
        &token,
        &[
            "vm",
            "snapshot",
            "restore",
            "snap-1",
            "--expected-generation",
            "7",
        ],
    )
    .await;
    assert!(
        restore.contains("Snapshot snap-1 restore accepted"),
        "{restore}"
    );
    assert!(restore.contains("task op-vm-1"), "{restore}");

    let disk_add = run_chvctl(
        &h.url,
        &token,
        &["vm", "disk", "add", "vm-1", "--size", "1"],
    )
    .await;
    assert!(
        disk_add.contains("creation accepted for VM vm-1"),
        "{disk_add}"
    );
    assert!(
        disk_add.contains("attach accepted for VM vm-1"),
        "{disk_add}"
    );
    assert!(disk_add.contains("task op-"), "{disk_add}");
}

// ---------------------------------------------------------------------------
// #1258: per-volume disk QoS CLI contract rows
// ---------------------------------------------------------------------------

#[tokio::test]
async fn volume_create_with_qos_row() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-local", &["local"])
        .await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::Create {
            name: "qos-contract-vol".to_string(),
            node: "n-local".to_string(),
            size: "1G".to_string(),
            storage_class: Some("local".to_string()),
            max_bytes_per_sec: Some(1_048_576),
            max_iops: Some(500),
            max_bytes_burst: Some(2_097_152),
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume create with QoS flags");

    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/create"),
        vec![serde_json::json!({
            "name": "qos-contract-vol",
            "node_id": "n-local",
            "capacity_bytes": 1_073_741_824i64,
            "storage_class": "local",
            "qos": {
                "max_bytes_per_sec": 1_048_576,
                "max_iops": 500,
                "max_bytes_burst": 2_097_152,
            },
        })]
    );
    let columns: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst \
         FROM volumes WHERE display_name = 'qos-contract-vol'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("journaled QoS columns");
    assert_eq!(columns, (Some(1_048_576), Some(500), Some(2_097_152), None));

    // Invalid combinations are refused client-side before any request.
    let err = volume::execute(
        &client,
        volume::VolumeCommands::Create {
            name: "bad-qos".to_string(),
            node: "n-local".to_string(),
            size: "1G".to_string(),
            storage_class: Some("local".to_string()),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: Some(1024),
            max_iops_burst: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("orphan burst must be refused client-side");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/create").len(),
        1,
        "invalid QoS must not send a second create request"
    );
}

#[tokio::test]
async fn volume_update_qos_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_data_volume("vol-qos", None).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    volume::execute(
        &client,
        volume::VolumeCommands::UpdateQos {
            volume_id: "vol-qos".to_string(),
            max_bytes_per_sec: Some(2_097_152),
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
            clear: false,
            expected_generation: Some(1),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume update-qos");

    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate"),
        vec![serde_json::json!({
            "volume_id": "vol-qos",
            "action": "update_qos",
            "qos": { "max_bytes_per_sec": 2_097_152 },
            "expected_generation": 1,
        })]
    );
    let max_bytes: Option<i64> =
        sqlx::query_scalar("SELECT max_bytes_per_sec FROM volumes WHERE volume_id = 'vol-qos'")
            .fetch_one(&h.pool)
            .await
            .expect("updated QoS column");
    assert_eq!(max_bytes, Some(2_097_152));
    assert!(
        h.mutations.calls().is_empty(),
        "update_qos is handled by the BFF durable QoS mutation, not the lifecycle service"
    );

    volume::execute(
        &client,
        volume::VolumeCommands::UpdateQos {
            volume_id: "vol-qos".to_string(),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
            clear: true,
            expected_generation: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl volume update-qos --clear");
    let max_bytes: Option<i64> =
        sqlx::query_scalar("SELECT max_bytes_per_sec FROM volumes WHERE volume_id = 'vol-qos'")
            .fetch_one(&h.pool)
            .await
            .expect("cleared QoS column");
    assert_eq!(max_bytes, None);

    // Client-side refusal: no flags, --clear + flags, invalid burst, zero generation.
    let requests_before = h.request_bodies("POST", "/v1/volumes/mutate").len();
    for command in [
        volume::VolumeCommands::UpdateQos {
            volume_id: "vol-qos".to_string(),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
            clear: false,
            expected_generation: None,
        },
        volume::VolumeCommands::UpdateQos {
            volume_id: "vol-qos".to_string(),
            max_bytes_per_sec: Some(1024),
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
            clear: true,
            expected_generation: None,
        },
        volume::VolumeCommands::UpdateQos {
            volume_id: "vol-qos".to_string(),
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: Some(1024),
            max_iops_burst: None,
            clear: false,
            expected_generation: None,
        },
        volume::VolumeCommands::UpdateQos {
            volume_id: "vol-qos".to_string(),
            max_bytes_per_sec: Some(1024),
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
            clear: false,
            expected_generation: Some(0),
        },
    ] {
        let err = volume::execute(&client, command, &OutputFormat::Json)
            .await
            .expect_err("invalid update-qos flags must be refused client-side");
        assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    }
    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/mutate").len(),
        requests_before,
        "invalid update-qos commands must not reach the BFF"
    );
}

#[tokio::test]
async fn vm_disk_add_with_qos_forwards_to_volume_create() {
    let h = Harness::start().await;
    h.seed_node_with_storage_classes("n-1", &["local"]).await;
    h.seed_vm("vm-1").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::Add {
                vm_id: "vm-1".to_string(),
                size: 1,
                class: Some("local".to_string()),
                name: Some("qos-disk".to_string()),
                max_bytes_per_sec: None,
                max_iops: Some(250),
                max_bytes_burst: None,
                max_iops_burst: Some(50),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm disk add with QoS flags");

    assert_eq!(
        h.request_bodies("POST", "/v1/volumes/create"),
        vec![serde_json::json!({
            "name": "qos-disk",
            "node_id": "n-1",
            "capacity_bytes": 1024i64 * 1024 * 1024,
            "storage_class": "local",
            "qos": {
                "max_iops": 250,
                "max_iops_burst": 50,
            },
        })]
    );
    let columns: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst \
         FROM volumes WHERE display_name = 'qos-disk'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("journaled QoS columns");
    assert_eq!(columns, (None, Some(250), None, Some(50)));
}

#[tokio::test]
async fn vm_detail_attached_volume_projection_exposes_qos() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-qos-view").await;
    h.seed_data_volume("vol-qos-attached", Some("vm-qos-view"))
        .await;
    sqlx::query(
        "UPDATE volumes SET max_bytes_per_sec = 1048576, max_iops = 500, \
         max_bytes_burst = 2097152, max_iops_burst = 100 WHERE volume_id = 'vol-qos-attached'",
    )
    .execute(&h.pool)
    .await
    .expect("seed attached volume QoS columns");
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Disk {
            command: vm::VmDiskCommands::List {
                vm_id: "vm-qos-view".to_string(),
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm disk list with QoS");

    let detail = client
        .post(
            "/v1/vms/get",
            &serde_json::json!({ "vm_id": "vm-qos-view" }),
        )
        .await
        .expect("vm detail through harness");
    let item = detail
        .pointer("/summary/attached_volumes")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["volume_id"] == "vol-qos-attached")
        })
        .expect("attached volume in VM detail");
    assert_eq!(
        item["qos"],
        serde_json::json!({
            "max_bytes_per_sec": 1_048_576,
            "max_iops": 500,
            "max_bytes_burst": 2_097_152,
            "max_iops_burst": 100
        })
    );
}

/// #1253 / ADR-022: `chvctl vm create --boot-mode/--cmdline` wire contract.
#[tokio::test]
async fn vm_create_boot_mode_direct_kernel_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    let digest = format!("sha256:{}", "d".repeat(64));
    let source_digest = format!("sha256:{}", "a".repeat(64));
    sqlx::query(
        "INSERT INTO images (image_id, display_name, format, source_url, version, checksum, status, boot_direct_kernel_capable) \
         VALUES ('img-boot', 'img-boot', 'raw', '/tmp/img-boot.raw', ?, ?, 'available', 1)",
    )
    .bind(std::env::consts::ARCH)
    .bind(&source_digest)
    .execute(&h.pool)
    .await
    .expect("seed capable image");
    sqlx::query(
        "INSERT INTO image_boot_sets \
         (image_id, boot_set_digest, architecture, kernel_release, source_image_digest, kernel_digest, initramfs_digest) \
         VALUES ('img-boot', ?, ?, '6.8.0-147-generic', ?, ?, ?)",
    )
    .bind(&digest)
    .bind(std::env::consts::ARCH)
    .bind(&source_digest)
    .bind(format!("sha256:{}", "b".repeat(64)))
    .bind(format!("sha256:{}", "c".repeat(64)))
    .execute(&h.pool)
    .await
    .expect("seed boot set");

    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-boot-dk".to_string(),
            cpu: Some(1),
            memory: Some("512M".to_string()),
            image: Some("img-boot".to_string()),
            network: Some("default".to_string()),
            node: None,
            placement: None,
            anti_affinity_group: None,
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: Some("direct-kernel".to_string()),
            cmdline: Some("console=hvc0 root=/dev/vda1 rw".to_string()),
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("direct-kernel create accepted");

    let create_req = h
        .recorded_requests
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/create")
        .cloned()
        .expect("create request recorded");
    assert_eq!(create_req.2["boot_mode"], "direct_kernel");
    assert_eq!(create_req.2["cmdline"], "console=hvc0 root=/dev/vda1 rw");
    for forbidden in [
        "kernel_path",
        "initramfs_path",
        "firmware_path",
        "boot_set_digest",
    ] {
        assert!(
            create_req.2.get(forbidden).is_none(),
            "CLI must not inject host paths/digests: {forbidden}"
        );
    }

    let row = sqlx::query_as::<_, (Option<i64>, Option<String>, Option<String>, Option<String>)>(
        "SELECT vds.boot_contract_version, vds.boot_v1_mode, vds.boot_ref_digest, vds.boot_cmdline \
         FROM vm_desired_state vds JOIN vms v ON v.vm_id = vds.vm_id WHERE v.display_name = 'contract-boot-dk'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("persisted boot row");
    assert_eq!(row.0, Some(1));
    assert_eq!(row.1.as_deref(), Some("direct_kernel"));
    assert_eq!(row.2.as_deref(), Some(digest.as_str()));
    assert_eq!(row.3.as_deref(), Some("console=hvc0 root=/dev/vda1 rw"));

    // Show alias parses to Get, and detail exposes the logical boot identity.
    let cli = chvctl::cli::Cli::try_parse_from(["chvctl", "vm", "show", "vm-boot-any"])
        .expect("vm show alias parses");
    match cli.command {
        chvctl::cli::Commands::Vm { command } => {
            assert!(matches!(command, vm::VmCommands::Get { .. }));
        }
        _ => panic!("unexpected command"),
    }
}

#[tokio::test]
async fn vm_create_boot_mode_validation_rows() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));
    let before = h.request_count.load(Ordering::SeqCst);

    let cases = [
        (Some("direct_kernel"), Some("root=/dev/vda1")),
        (None, Some("root=/dev/vda1")),
        (Some("direct-kernel"), None),
        (Some("firmware"), Some("root=/dev/vda1")),
        (Some("bogus"), None),
        (Some("direct-kernel"), Some("root=/dev/vda1\nreboot")),
    ];
    for (boot_mode, cmdline) in cases {
        let err = vm::execute(
            &client,
            vm::VmCommands::Create {
                name: "contract-boot-bad".to_string(),
                cpu: Some(1),
                memory: Some("512M".to_string()),
                image: Some("default".to_string()),
                network: Some("default".to_string()),
                node: None,
                placement: None,
                anti_affinity_group: None,
                storage_class: None,
                disk_size_gb: None,
                cloud_init: None,
                boot_mode: boot_mode.map(str::to_string),
                cmdline: cmdline.map(str::to_string),
                balloon: false,
                balloon_size: None,
                balloon_no_deflate_on_oom: false,
                balloon_no_free_page_reporting: false,
            },
            &OutputFormat::Json,
        )
        .await
        .expect_err("invalid boot selection must fail client-side");
        assert!(
            matches!(err, CliError::Parse(_)),
            "unexpected error: {err:?}"
        );
    }
    assert_eq!(
        h.request_count.load(Ordering::SeqCst),
        before,
        "client-side boot validation must not send requests"
    );
}

/// #1254: `chvctl vm create` optional virtio-balloon flags map to the strict
/// shared `balloon` object (absent = no key/device), and the BFF persists
/// the exact configured tuple. Feature flags without enabling are refused
/// client-side before any request.
#[tokio::test]
async fn vm_create_balloon_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-balloon".to_string(),
            cpu: Some(2),
            memory: Some("1G".to_string()),
            image: Some("default".to_string()),
            network: None,
            node: None,
            placement: None,
            anti_affinity_group: None,
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: true,
            balloon_size: Some("256M".to_string()),
            balloon_no_deflate_on_oom: true,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("balloon create accepted");

    let create_req = h
        .recorded_requests()
        .into_iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/create")
        .expect("create request recorded");
    assert_eq!(
        create_req.2["balloon"],
        serde_json::json!({
            "enabled": true,
            "size_bytes": 268_435_456u64,
            "deflate_on_oom": false,
            "free_page_reporting": true
        }),
        "CLI must send the shared balloon object verbatim: {}",
        create_req.2
    );
    let row: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT vds.balloon_enabled, vds.balloon_size_bytes, vds.balloon_deflate_on_oom, \
                vds.balloon_free_page_reporting \
         FROM vm_desired_state vds JOIN vms v ON v.vm_id = vds.vm_id \
         WHERE v.display_name = 'contract-balloon'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("persisted balloon row");
    assert_eq!(row, (Some(1), Some(268_435_456), Some(0), Some(1)));

    // Explicit --balloon alone sends the all-defaults object and persists it.
    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-balloon-defaults".to_string(),
            cpu: Some(1),
            memory: Some("512M".to_string()),
            image: Some("default".to_string()),
            network: None,
            node: None,
            placement: None,
            anti_affinity_group: None,
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: true,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("default balloon create accepted");
    let defaults_req = h
        .recorded_requests()
        .into_iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/create")
        .expect("default balloon create recorded");
    assert_eq!(
        defaults_req.2["balloon"],
        serde_json::json!({
            "enabled": true,
            "size_bytes": 0u64,
            "deflate_on_oom": true,
            "free_page_reporting": true
        })
    );
    let row: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT vds.balloon_enabled, vds.balloon_size_bytes, vds.balloon_deflate_on_oom, \
                vds.balloon_free_page_reporting \
         FROM vm_desired_state vds JOIN vms v ON v.vm_id = vds.vm_id \
         WHERE v.display_name = 'contract-balloon-defaults'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("persisted default balloon row");
    assert_eq!(row, (Some(1), Some(0), Some(1), Some(1)));

    // Absent flags preserve the legacy payload (no balloon key) and NULL row.
    vm::execute(
        &client,
        vm::VmCommands::Create {
            name: "contract-no-balloon".to_string(),
            cpu: Some(1),
            memory: Some("512M".to_string()),
            image: Some("default".to_string()),
            network: None,
            node: None,
            placement: None,
            anti_affinity_group: None,
            storage_class: None,
            disk_size_gb: None,
            cloud_init: None,
            boot_mode: None,
            cmdline: None,
            balloon: false,
            balloon_size: None,
            balloon_no_deflate_on_oom: false,
            balloon_no_free_page_reporting: false,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("balloon-less create accepted");
    let bare_req = h
        .recorded_requests()
        .into_iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/create")
        .expect("bare create recorded");
    assert!(
        bare_req.2.get("balloon").is_none(),
        "balloon-less create must omit the key: {}",
        bare_req.2
    );
    let row: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT vds.balloon_enabled, vds.balloon_size_bytes, vds.balloon_deflate_on_oom, \
                vds.balloon_free_page_reporting \
         FROM vm_desired_state vds JOIN vms v ON v.vm_id = vds.vm_id \
         WHERE v.display_name = 'contract-no-balloon'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("persisted absent balloon row");
    assert_eq!(row, (None, None, None, None));

    // Feature flags without enabling and bad sizes are refused client-side.
    let before = h.request_count();
    for (balloon, size, no_deflate, no_reporting) in [
        (false, None, true, false),
        (false, None, false, true),
        (false, Some("-1M".to_string()), false, false),
        (true, Some("18446744073709551615".to_string()), false, false),
    ] {
        let err = vm::execute(
            &client,
            vm::VmCommands::Create {
                name: "contract-balloon-invalid".to_string(),
                cpu: Some(1),
                memory: Some("512M".to_string()),
                image: Some("default".to_string()),
                network: None,
                node: None,
                placement: None,
                anti_affinity_group: None,
                storage_class: None,
                disk_size_gb: None,
                cloud_init: None,
                boot_mode: None,
                cmdline: None,
                balloon,
                balloon_size: size,
                balloon_no_deflate_on_oom: no_deflate,
                balloon_no_free_page_reporting: no_reporting,
            },
            &OutputFormat::Json,
        )
        .await
        .expect_err("invalid balloon flags must fail client-side");
        assert!(
            matches!(err, CliError::Parse(_)),
            "unexpected error: {err:?}"
        );
    }
    assert_eq!(
        h.request_count(),
        before,
        "client-side balloon validation must not send requests"
    );

    // Clap parses the new create flags into the expected struct variant.
    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl",
        "vm",
        "create",
        "contract-parse",
        "--balloon-size",
        "64M",
        "--balloon-no-deflate-on-oom",
        "--balloon-no-free-page-reporting",
    ])
    .expect("balloon flags parse");
    match cli.command {
        chvctl::cli::Commands::Vm { command } => match command {
            vm::VmCommands::Create {
                balloon_size,
                balloon_no_deflate_on_oom,
                balloon_no_free_page_reporting,
                ..
            } => {
                assert_eq!(balloon_size.as_deref(), Some("64M"));
                assert!(balloon_no_deflate_on_oom);
                assert!(balloon_no_free_page_reporting);
            }
            _ => panic!("unexpected vm command"),
        },
        _ => panic!("unexpected top-level command"),
    }
}

/// #1254: `chvctl vm balloon` is an admin-only audited target mutation with
/// strict size/operation-id validation and truthful readback.
#[tokio::test]
async fn vm_balloon_command_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-balloon").await;
    h.seed_vm_desired_state("vm-balloon").await;
    // #1254: balloon target updates require explicit desired+observed Running.
    h.seed_vm_observed_state("vm-balloon", "Running", Some("healthy"), Some("Running"))
        .await;
    sqlx::query(
        "UPDATE vm_desired_state SET balloon_enabled = 1, balloon_size_bytes = 0, \
         balloon_deflate_on_oom = 1, balloon_free_page_reporting = 1 \
         WHERE vm_id = 'vm-balloon'",
    )
    .execute(&h.pool)
    .await
    .expect("seed balloon columns");
    let admin = h.seed_jwt_as("admin").await;
    let client = h.client(Some(admin));

    vm::execute(
        &client,
        vm::VmCommands::Balloon {
            vm_id: "vm-balloon".to_string(),
            size: "256M".to_string(),
            operation_id: Some("cli-balloon-op-1".to_string()),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("busy balloon target accepted");
    let req = h
        .recorded_requests()
        .into_iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/mutate")
        .expect("balloon mutate request recorded");
    assert_eq!(
        req.2,
        serde_json::json!({
            "vm_id": "vm-balloon",
            "action": "balloon",
            "balloon_size_bytes": 268_435_456u64,
            "operation_id": "cli-balloon-op-1"
        })
    );
    h.mutations
        .assert_recorded("set_vm_balloon_target:vm-balloon:268435456:cli-balloon-op-1");
    let stored: (i64, i64) = sqlx::query_as(
        "SELECT desired_generation, balloon_size_bytes FROM vm_desired_state \
         WHERE vm_id = 'vm-balloon'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("persisted balloon target");
    assert_eq!(stored, (2, 268_435_456));

    // Size 0 releases the target and omits an absent operation_id.
    vm::execute(
        &client,
        vm::VmCommands::Balloon {
            vm_id: "vm-balloon".to_string(),
            size: "0".to_string(),
            operation_id: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect("release target accepted");
    let req = h
        .recorded_requests()
        .into_iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/mutate")
        .expect("release request recorded");
    assert_eq!(
        req.2,
        serde_json::json!({
            "vm_id": "vm-balloon",
            "action": "balloon",
            "balloon_size_bytes": 0u64
        })
    );
    h.mutations
        .assert_recorded("set_vm_balloon_target:vm-balloon:0:<none>");
    let stored: i64 = sqlx::query_scalar(
        "SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
    )
    .fetch_one(&h.pool)
    .await
    .expect("persisted released target");
    assert_eq!(stored, 0);

    // Invalid size/operation id fail client-side before sending.
    let before = h.request_count();
    for (size, operation_id) in [
        ("-1M", None),
        ("18446744073709551615", None),
        ("256M", Some("bad:id".to_string())),
    ] {
        let err = vm::execute(
            &client,
            vm::VmCommands::Balloon {
                vm_id: "vm-balloon".to_string(),
                size: size.to_string(),
                operation_id,
            },
            &OutputFormat::Json,
        )
        .await
        .expect_err("invalid balloon command must fail client-side");
        assert!(
            matches!(err, CliError::Parse(_)),
            "unexpected error: {err:?}"
        );
    }
    assert_eq!(h.request_count(), before);

    // Operator calls are rejected by the admin-only BFF gate and never
    // reach the mutation adapter.
    let operator = h.seed_jwt_as("operator").await;
    let operator_client = h.client(Some(operator));
    let calls_before = h.mutations.calls();
    let err = vm::execute(
        &operator_client,
        vm::VmCommands::Balloon {
            vm_id: "vm-balloon".to_string(),
            size: "64M".to_string(),
            operation_id: None,
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("operator balloon mutation must be forbidden");
    assert!(
        matches!(err, CliError::Api { status: 403, .. }),
        "unexpected error: {err:?}"
    );
    assert_eq!(h.mutations.calls(), calls_before);

    // Clap parses the dedicated subcommand flags.
    let cli = chvctl::cli::Cli::try_parse_from([
        "chvctl",
        "vm",
        "balloon",
        "vm-balloon",
        "--size",
        "64M",
        "--operation-id",
        "op-1",
    ])
    .expect("vm balloon parses");
    match cli.command {
        chvctl::cli::Commands::Vm { command } => match command {
            vm::VmCommands::Balloon {
                vm_id,
                size,
                operation_id,
            } => {
                assert_eq!(vm_id, "vm-balloon");
                assert_eq!(size, "64M");
                assert_eq!(operation_id.as_deref(), Some("op-1"));
            }
            _ => panic!("unexpected vm command"),
        },
        _ => panic!("unexpected top-level command"),
    }
}

/// #1254: `chvctl vm resize --balloon-size` routes through the balloon
/// mutation action (never `/v1/vms/resize`), and cannot be combined with
/// compute resize flags.
#[tokio::test]
async fn vm_resize_balloon_size_row() {
    let h = Harness::start().await;
    h.seed_node().await;
    h.seed_vm("vm-1").await;
    h.seed_vm_desired_state("vm-1").await;
    // #1254: balloon target updates require explicit desired+observed Running.
    h.seed_vm_observed_state("vm-1", "Running", Some("healthy"), Some("Running"))
        .await;
    sqlx::query(
        "UPDATE vm_desired_state SET balloon_enabled = 1, balloon_size_bytes = 0, \
         balloon_deflate_on_oom = 1, balloon_free_page_reporting = 1 \
         WHERE vm_id = 'vm-1'",
    )
    .execute(&h.pool)
    .await
    .expect("seed balloon columns");
    let admin = h.seed_jwt_as("admin").await;
    let client = h.client(Some(admin));

    vm::execute(
        &client,
        vm::VmCommands::Resize {
            vm_id: "vm-1".to_string(),
            cpu: None,
            memory: None,
            balloon_size: Some("128M".to_string()),
        },
        &OutputFormat::Json,
    )
    .await
    .expect("balloon resize accepted");
    let requests = h.recorded_requests();
    assert!(
        !requests
            .iter()
            .any(|(method, path, _)| method == "POST" && path == "/v1/vms/resize"),
        "balloon resize must not hit compute resize: {requests:?}"
    );
    let req = requests
        .iter()
        .rev()
        .find(|(method, path, _)| method == "POST" && path == "/v1/vms/mutate")
        .expect("balloon mutate request recorded");
    assert_eq!(
        req.2,
        serde_json::json!({
            "vm_id": "vm-1",
            "action": "balloon",
            "balloon_size_bytes": 134_217_728u64
        })
    );
    h.mutations
        .assert_recorded("set_vm_balloon_target:vm-1:134217728:<none>");
    let stored: i64 =
        sqlx::query_scalar("SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-1'")
            .fetch_one(&h.pool)
            .await
            .expect("persisted balloon target");
    assert_eq!(stored, 134_217_728);

    for args in [
        vec![
            "chvctl",
            "vm",
            "resize",
            "vm-1",
            "--balloon-size",
            "128M",
            "--cpu",
            "2",
        ],
        vec![
            "chvctl",
            "vm",
            "resize",
            "vm-1",
            "--balloon-size",
            "128M",
            "--memory",
            "1G",
        ],
    ] {
        let err = match chvctl::cli::Cli::try_parse_from(&args) {
            Ok(_) => panic!("balloon resize must conflict with compute flags"),
            Err(err) => err,
        };
        let rendered = err.to_string();
        assert!(
            rendered.contains("cannot be used with"),
            "unexpected clap conflict error: {rendered}"
        );
    }
}

// ---------------------------------------------------------------------------
// #1213: stopped-VM ISO media (read-only disk) and boot-order CLI rows
// ---------------------------------------------------------------------------

impl Harness {
    async fn seed_media_boot_environment(&self, media_path: &str) {
        self.seed_node().await;
        self.seed_vm("vm-1").await;
        self.seed_vm_desired_state("vm-1").await;
        self.seed_vm_stopped("vm-1").await;
        self.seed_vm_observed_state("vm-1", "Stopped", Some("healthy"), Some("Stopped"))
            .await;
        sqlx::query(
            "INSERT INTO node_feature_capabilities (node_id, capabilities_json) VALUES ('n-1', ?)",
        )
        .bind(
            serde_json::to_string(&[ISO_MEDIA_ATTACH_CAPABILITY, BOOT_ORDER_ORDERING_CAPABILITY])
                .unwrap(),
        )
        .execute(&self.pool)
        .await
        .expect("seed media/boot node capabilities");
        sqlx::query(
            "INSERT INTO images \
             (image_id, display_name, image_type, format, size_bytes, checksum, source_url, os, \
              version, status, node_id, created_at, updated_at) \
             VALUES ('img-iso', 'install.iso', 'iso_media', 'raw', NULL, NULL, ?, '', '', \
                     'available', NULL, datetime('now'), datetime('now'))",
        )
        .bind(media_path)
        .execute(&self.pool)
        .await
        .expect("approve ISO media");
    }

    async fn seed_attached_media_row(&self, vm_id: &str, attachment_id: &str, source_path: &str) {
        sqlx::query(
            "INSERT INTO vm_media_desired_state \
             (vm_id, attachment_id, source_path, desired_status) \
             VALUES (?, ?, ?, 'Attached')",
        )
        .bind(vm_id)
        .bind(attachment_id)
        .bind(source_path)
        .execute(&self.pool)
        .await
        .expect("seed media desired state");
    }

    async fn seed_attached_volume_row(&self, vm_id: &str, volume_id: &str) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, owner_id, capacity_bytes, updated_at) \
             VALUES (?, 'n-1', ?, 'u-operator', 1073741824, datetime('now'))",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&self.pool)
        .await
        .expect("seed volume");
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, requested_by, attached_vm_id) \
             VALUES (?, 1, 'Active', 'u-operator', ?)",
        )
        .bind(volume_id)
        .bind(vm_id)
        .execute(&self.pool)
        .await
        .expect("seed attached volume desired state");
    }
}

#[tokio::test]
async fn vm_iso_media_attach_detach_rows() {
    let media_path = "/srv/chv-media/install.iso";
    let h = Harness::start().await;
    h.seed_media_boot_environment(media_path).await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::Iso {
            command: vm::VmIsoCommands::Attach {
                vm_id: " vm-1 ".to_string(),
                source_path: " /srv/chv-media/install.iso ".to_string(),
                attachment_id: Some(" media-a ".to_string()),
                expected_generation: Some(1),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm iso attach");
    assert_eq!(
        h.request_routes(),
        vec![("POST".to_string(), "/v1/vms/iso-media/attach".to_string())]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/iso-media/attach"),
        vec![serde_json::json!({
            "vm_id": "vm-1",
            "source_path": media_path,
            "attachment_id": "media-a",
            "read_only": true,
            "expected_generation": 1,
        })]
    );
    h.mutations.assert_recorded(
        "attach_iso_media:vm-1:media-a:/srv/chv-media/install.iso:gen=Some(1):op=None",
    );

    // Attach without an explicit attachment id leaves the field to the
    // server (one-shot server allocation).
    vm::execute(
        &client,
        vm::VmCommands::Iso {
            command: vm::VmIsoCommands::Attach {
                vm_id: "vm-1".to_string(),
                source_path: media_path.to_string(),
                attachment_id: None,
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm iso attach with server-assigned id");
    let attach_bodies = h.request_bodies("POST", "/v1/vms/iso-media/attach");
    assert_eq!(
        attach_bodies[1],
        serde_json::json!({
            "vm_id": "vm-1",
            "source_path": media_path,
            "read_only": true,
        })
    );

    h.seed_attached_media_row("vm-1", "media-a", media_path)
        .await;
    vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Iso {
            command: vm::VmIsoCommands::Detach {
                vm_id: "vm-1".to_string(),
                attachment_id: " media-a ".to_string(),
                expected_generation: Some(1),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::assume_yes(),
    )
    .await
    .expect("chvctl vm iso detach");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/iso-media/detach"),
        vec![serde_json::json!({
            "vm_id": "vm-1",
            "attachment_id": "media-a",
            "expected_generation": 1,
        })]
    );
    h.mutations
        .assert_recorded("detach_iso_media:vm-1:media-a:gen=Some(1):op=None");

    // Destructive confirmation refusal sends zero requests.
    let before = h.request_count();
    let err = vm::execute_with_confirmation(
        &client,
        vm::VmCommands::Iso {
            command: vm::VmIsoCommands::Detach {
                vm_id: "vm-1".to_string(),
                attachment_id: "media-a".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
        &Confirmation::non_interactive(),
    )
    .await
    .expect_err("detach must require confirmation");
    assert!(matches!(err, CliError::Usage(_)), "{err:?}");
    assert_eq!(h.request_count(), before);

    // Local validation failures never send a request.
    let before = h.request_count();
    for (command, expected_fragment) in [
        (
            vm::VmIsoCommands::Attach {
                vm_id: "vm-1".to_string(),
                source_path: "relative.iso".to_string(),
                attachment_id: None,
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
            "absolute",
        ),
        (
            vm::VmIsoCommands::Attach {
                vm_id: "vm-1".to_string(),
                source_path: "/srv/media/../etc/passwd".to_string(),
                attachment_id: None,
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
            "..",
        ),
        (
            vm::VmIsoCommands::Attach {
                vm_id: "vm-1".to_string(),
                source_path: media_path.to_string(),
                attachment_id: Some("bad/id".to_string()),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
            "--attachment-id",
        ),
        (
            vm::VmIsoCommands::Attach {
                vm_id: "vm-1".to_string(),
                source_path: media_path.to_string(),
                attachment_id: Some("media-a".to_string()),
                expected_generation: Some(0),
                wait: false,
                timeout: 900,
            },
            "expected-generation",
        ),
    ] {
        let err = vm::execute(
            &client,
            vm::VmCommands::Iso { command },
            &OutputFormat::Json,
        )
        .await
        .expect_err("invalid ISO media arguments must fail locally");
        assert!(matches!(err, CliError::Parse(_)), "{err:?}");
        assert!(
            err.to_string().contains(expected_fragment),
            "expected {expected_fragment:?} in {err}"
        );
    }
    assert_eq!(
        h.request_count(),
        before,
        "local validation must not send any request"
    );
}

#[tokio::test]
async fn vm_boot_order_rows_and_refusals() {
    let media_path = "/srv/chv-media/install.iso";
    let h = Harness::start().await;
    h.seed_media_boot_environment(media_path).await;
    h.seed_attached_media_row("vm-1", "media-a", media_path)
        .await;
    h.seed_attached_volume_row("vm-1", "vol-root").await;
    let token = h.seed_jwt_as("operator").await;
    let client = h.client(Some(token));

    vm::execute(
        &client,
        vm::VmCommands::BootOrder {
            command: vm::VmBootOrderCommands::Show {
                vm_id: " vm-1 ".to_string(),
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm boot-order show");
    assert_eq!(
        h.request_routes(),
        vec![("POST".to_string(), "/v1/vms/get".to_string())]
    );
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/get"),
        vec![serde_json::json!({"vm_id": "vm-1"})]
    );

    vm::execute(
        &client,
        vm::VmCommands::BootOrder {
            command: vm::VmBootOrderCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_ids: " vol-root , media-a ".to_string(),
                expected_generation: Some(1),
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm boot-order set");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/boot-order"),
        vec![serde_json::json!({
            "vm_id": "vm-1",
            "ordered_attachment_ids": ["vol-root", "media-a"],
            "expected_generation": 1,
        })]
    );
    h.mutations
        .assert_recorded("update_boot_order:vm-1:[\"vol-root\", \"media-a\"]:gen=Some(1):op=None");

    vm::execute(
        &client,
        vm::VmCommands::BootOrder {
            command: vm::VmBootOrderCommands::Clear {
                vm_id: "vm-1".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect("chvctl vm boot-order clear");
    assert_eq!(
        h.request_bodies("POST", "/v1/vms/boot-order")[1],
        serde_json::json!({
            "vm_id": "vm-1",
            "ordered_attachment_ids": [],
        })
    );
    h.mutations
        .assert_recorded("update_boot_order:vm-1:[]:gen=None:op=None");

    // Local validation (duplicate/empty/malformed ids and generation 0)
    // refuses before any request.
    let before = h.request_count();
    for (command, expected_fragment) in [
        (
            vm::VmBootOrderCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_ids: "a,a".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
            "duplicate",
        ),
        (
            vm::VmBootOrderCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_ids: "a,".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
            "non-empty",
        ),
        (
            vm::VmBootOrderCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_ids: "bad/id".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
            "attachment_id",
        ),
        (
            vm::VmBootOrderCommands::Clear {
                vm_id: "vm-1".to_string(),
                expected_generation: Some(0),
                wait: false,
                timeout: 900,
            },
            "expected-generation",
        ),
    ] {
        let err = vm::execute(
            &client,
            vm::VmCommands::BootOrder { command },
            &OutputFormat::Json,
        )
        .await
        .expect_err("invalid boot-order arguments must fail locally");
        assert!(matches!(err, CliError::Parse(_)), "{err:?}");
        assert!(
            err.to_string().contains(expected_fragment),
            "expected {expected_fragment:?} in {err}"
        );
    }
    assert_eq!(
        h.request_count(),
        before,
        "local validation must not send any request"
    );

    // Direct-kernel boot refuses a non-empty boot order; CLI surfaces the
    // typed server refusal.
    sqlx::query("UPDATE vm_desired_state SET boot_mode = 'direct_kernel' WHERE vm_id = 'vm-1'")
        .execute(&h.pool)
        .await
        .expect("set direct-kernel boot mode");
    let err = vm::execute(
        &client,
        vm::VmCommands::BootOrder {
            command: vm::VmBootOrderCommands::Set {
                vm_id: "vm-1".to_string(),
                attachment_ids: "vol-root".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("direct-kernel boot order must be refused");
    match &err {
        CliError::Api { status, message } => {
            assert_eq!(*status, 409, "{err}");
            assert!(message.contains("BOOT_ORDER_REQUIRES_FIRMWARE"), "{err}");
        }
        other => panic!("expected typed API refusal, got {other:?}"),
    }
    sqlx::query("UPDATE vm_desired_state SET boot_mode = 'firmware' WHERE vm_id = 'vm-1'")
        .execute(&h.pool)
        .await
        .expect("restore firmware boot mode");

    // Absent capability tokens refuse typed FEATURE_UNAVAILABLE before any
    // mutation side effect.
    sqlx::query("DELETE FROM node_feature_capabilities WHERE node_id = 'n-1'")
        .execute(&h.pool)
        .await
        .expect("withdraw node capabilities");
    let calls_before = h.mutations.calls().len();
    let err = vm::execute(
        &client,
        vm::VmCommands::BootOrder {
            command: vm::VmBootOrderCommands::Clear {
                vm_id: "vm-1".to_string(),
                expected_generation: None,
                wait: false,
                timeout: 900,
            },
        },
        &OutputFormat::Json,
    )
    .await
    .expect_err("absent boot-order capability must refuse");
    match &err {
        CliError::Api { status, message } => {
            assert_eq!(*status, 501, "{err}");
            assert!(message.contains("FEATURE_UNAVAILABLE"), "{err}");
        }
        other => panic!("expected typed API refusal, got {other:?}"),
    }
    assert_eq!(
        h.mutations.calls().len(),
        calls_before,
        "capability refusal must not reach the mutation adapter"
    );
}

use async_trait::async_trait;
use chv_controlplane_store::StorePool;
use chv_webui_bff::mutations::{
    VmBootOrderRequest, VmIsoMediaAttachRequest, VmIsoMediaDetachRequest, VmNicAttachmentRequest,
};
use chv_webui_bff::{BffError, MutationService};
use chv_webui_bff_api::chv_webui_bff_v1::{
    MutateNetworkResponse, MutateNodeResponse, MutateVmResponse, MutateVolumeResponse,
};
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::lifecycle::LifecycleService;
use crate::ControlPlaneServiceError;

/// Raw persisted balloon desired-state row:
/// `(memory_bytes, enabled, size_bytes, deflate_on_oom, free_page_reporting, desired_power_state, observed_power_state)`.
type BalloonDesiredStateRow = (
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
);

/// #1254 review: detect an exact caller-keyed balloon resize replay before
/// the BFF's duplicated device/bounds/state gates. A mismatched reuse of the
/// operation id is a Conflict; an exact replay proceeds to the lifecycle
/// service, which returns the stored operation id without journaling or
/// committing the replay audit ticket.
async fn balloon_target_replay_matches(
    pool: &StorePool,
    caller_operation_id: &str,
    vm_id: &str,
    target: u64,
) -> Result<bool, BffError> {
    let caller_key = format!("request:{caller_operation_id}");
    let existing: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT operation_id, operation_type, resource_id, correlation_id FROM operations \
         WHERE idempotency_key = ?",
    )
    .bind(&caller_key)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        BffError::Internal(format!(
            "failed to inspect replayed ResizeVm operation: {e}"
        ))
    })?;
    let Some((_stored_operation_id, operation_type, resource_id, correlation_id)) = existing else {
        return Ok(false);
    };
    let expected_correlation = format!("balloon_bytes={target}");
    if operation_type != "ResizeVm"
        || resource_id.as_deref() != Some(vm_id)
        || correlation_id.as_deref() != Some(expected_correlation.as_str())
    {
        return Err(BffError::Conflict(format!(
            "operation id {caller_operation_id} was already journaled for {operation_type} {} \
             with correlation {correlation_id:?}, not balloon target {target} on vm {vm_id}",
            resource_id.as_deref().unwrap_or("<none>"),
        )));
    }
    Ok(true)
}

type ValidatedNicAttachmentRequest = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<cellhv_core_types::NicAddressing>,
);

#[derive(Clone)]
pub struct ControlPlaneMutationService {
    pool: StorePool,
    lifecycle_service: Arc<dyn LifecycleService>,
    /// ADR-053 O2a internal/default-off online-volume-resize gate. Production
    /// construction leaves this false and advertises no compatibility token.
    online_volume_resize_enabled: bool,
    /// ADR-053 O2b internal/default-off online-volume-attach gate. Production
    /// construction leaves this false and advertises no compatibility token.
    online_volume_attach_enabled: bool,
    /// ADR-053 O2c internal/default-off online-nic-attach gate. Production
    /// construction leaves this false and advertises no compatibility token.
    online_nic_attach_enabled: bool,
    /// #1208 cluster-scoped committed + in-flight image byte budget.
    image_budget_bytes: u64,
    /// #1208 in-flight upload reservations keyed by operation id. The map
    /// lock is held only for non-awaiting accounting; `image_budget_gate`
    /// serializes the committed-sum read + reservation insertion with each
    /// other and with explicit release (which runs after BFF metadata commit
    /// or confirmed artifact cleanup).
    image_inflight: Arc<Mutex<HashMap<String, u64>>>,
    image_budget_gate: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    image_budget_probe: Arc<Mutex<Option<ImageBudgetProbe>>>,
}

#[cfg(test)]
type ImageBudgetProbe = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

/// #1208: RAII in-flight reservation; dropping an armed reservation releases
/// the reserved bytes on every refusal, cancellation, or panic path. A
/// successful upload disarms the guard so the reservation remains counted
/// until the BFF commits the image metadata or confirms artifact cleanup via
/// [`MutationService::release_image_upload`].
#[derive(Debug)]
struct ImageUploadReservation {
    inflight: Arc<Mutex<HashMap<String, u64>>>,
    key: String,
    armed: bool,
}

impl ImageUploadReservation {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for ImageUploadReservation {
    fn drop(&mut self) {
        if self.armed {
            self.inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&self.key);
        }
    }
}

#[derive(sqlx::FromRow)]
#[allow(dead_code)]
struct VolumeLookupRow {
    node_id: String,
    vm_id: Option<String>,
    size_bytes: i64,
    /// #379 PR 2 (A9): the volume's storage class (NULL = local), riding
    /// the attach mutation's `volume_spec_json`.
    storage_class: Option<String>,
    /// #533: the volume's kind (NULL = embedded/boot/pre-#513 lineage;
    /// `'data'` = the #513 standalone stamp), riding the attach
    /// mutation's `volume_spec_json` so a standalone volume's open
    /// locator is the create carrier's `{volume_id}.img` — the same
    /// discriminator the #522 delete's kind gate rides.
    volume_kind: Option<String>,
    /// E07/E09: the volume's recorded image format and migratability,
    /// carried in the `nfs` attach block (same shape as create).
    image_type: Option<String>,
    migratable: i64,
    /// E07 portable-export linkage (NULL = legacy per-node mount path).
    export_ref: Option<String>,
    /// #1258: durable per-volume disk QoS columns.
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
    /// Row 16: durable resize provenance and VDS ownership facts.
    owner_id: Option<String>,
    desired_generation: i64,
    resize_to_bytes: Option<i64>,
    resize_operation_id: Option<String>,
    /// B3: durable attached-VM presence and strict desired/observed power
    /// state evidence for an offline attached resize.
    attached_vm_present: Option<String>,
    attached_desired_power_state: Option<String>,
    attached_observed_power_state: Option<String>,
}

/// Build the lifecycle-service coupling for one BFF request (#706).
///
/// `insert` is the ticket's pre-minted row. The caller keeps it alive for
/// the duration of the call so the returned coupling can borrow it; passing
/// `None` (every non-adopted caller) leaves the coupling `None` and keeps
/// the original direct-write behavior. Mirrors the inline shape `mutate_vm`
/// has used since the power family was adopted.
fn build_coupling<'a>(
    audit: Option<&'a chv_webui_bff::audit::AuditOutboxTicket>,
    insert: &'a mut Option<chv_controlplane_store::AuditOutboxInsert>,
) -> Option<crate::audit_coupling::AdoptedAudit<'a>> {
    *insert = audit.map(|ticket| ticket.outbox_insert());
    match (audit, insert.as_ref()) {
        (Some(ticket), Some(insert)) => Some(crate::audit_coupling::AdoptedAudit::new(
            insert,
            ticket.committed_flag(),
        )),
        _ => None,
    }
}

impl ControlPlaneMutationService {
    pub fn new(pool: StorePool, lifecycle_service: Arc<dyn LifecycleService>) -> Self {
        Self {
            pool,
            lifecycle_service,
            online_volume_resize_enabled: false,
            online_volume_attach_enabled: false,
            online_nic_attach_enabled: false,
            image_budget_bytes: 1024 * 1024 * 1024 * 1024,
            image_inflight: Arc::new(Mutex::new(HashMap::new())),
            image_budget_gate: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            image_budget_probe: Arc::new(Mutex::new(None)),
        }
    }

    /// ADR-053 O2a hermetic-test hook for the default-off online-resize gate.
    /// Production construction keeps the gate disabled and advertises no token.
    pub fn with_online_volume_resize_enabled(mut self, enabled: bool) -> Self {
        self.online_volume_resize_enabled = enabled;
        self
    }

    /// ADR-053 O2b hermetic-test hook for the default-off online-attach gate.
    /// Production construction keeps the gate disabled and advertises no token.
    pub fn with_online_volume_attach_enabled(mut self, enabled: bool) -> Self {
        self.online_volume_attach_enabled = enabled;
        self
    }

    /// ADR-053 O2c hermetic-test hook for the default-off online-NIC gate.
    /// Production construction keeps the gate disabled and advertises no token.
    pub fn with_online_nic_attach_enabled(mut self, enabled: bool) -> Self {
        self.online_nic_attach_enabled = enabled;
        self
    }

    /// #1208: configure the cluster-wide committed+in-flight image byte budget.
    pub fn with_image_storage_budget_bytes(mut self, bytes: u64) -> Self {
        self.image_budget_bytes = bytes;
        self
    }

    /// #1208: reserve `expected_size_bytes` against the cluster budget before
    /// dispatching a stream so concurrent uploads cannot jointly overcommit it.
    async fn reserve_image_upload(
        &self,
        operation_id: &str,
        expected_size_bytes: u64,
    ) -> Result<ImageUploadReservation, BffError> {
        // Hold the async gate across the committed-sum read and insertion so
        // two concurrent reservations cannot both observe the same committed
        // sum and jointly overcommit, and so explicit release (which happens
        // only after metadata commit or confirmed cleanup) is serialized with
        // this transaction. No blocking std lock is held across the await.
        let _gate = self.image_budget_gate.lock().await;
        let committed: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(COALESCE(size_bytes, 0)), 0) FROM images WHERE status != 'deleted'",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|error| {
            BffError::Internal(format!("failed to compute image storage budget: {error}"))
        })?;
        let committed = u64::try_from(committed).unwrap_or(0);
        #[cfg(test)]
        {
            let probe = self
                .image_budget_probe
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some((entered, release)) = probe {
                entered.notify_one();
                release.notified().await;
            }
        }
        let mut inflight = self
            .image_inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inflight.contains_key(operation_id) {
            return Err(BffError::ClusterApi {
                status: 409,
                code: "IMAGE_UPLOAD_IN_FLIGHT".to_string(),
                message: format!(
                    "an image upload with operation id {operation_id} is already in flight"
                ),
            });
        }
        let in_flight_bytes: u64 = inflight.values().copied().sum();
        let projected = committed
            .saturating_add(in_flight_bytes)
            .saturating_add(expected_size_bytes);
        if projected > self.image_budget_bytes {
            return Err(BffError::ClusterApi {
                status: 507,
                code: "INSUFFICIENT_STORAGE".to_string(),
                message: format!(
                    "image upload would exceed the cluster image storage budget (committed={} bytes, in_flight={} bytes, requested={} bytes, budget={} bytes)",
                    committed, in_flight_bytes, expected_size_bytes, self.image_budget_bytes
                ),
            });
        }
        inflight.insert(operation_id.to_string(), expected_size_bytes);
        drop(inflight);
        drop(_gate);
        Ok(ImageUploadReservation {
            inflight: self.image_inflight.clone(),
            key: operation_id.to_string(),
            armed: true,
        })
    }

    /// #1208: validate a node-local import result before the BFF persists
    /// metadata. Defense-in-depth: the adapter must not trust a malformed
    /// node/agent response even if the BFF has its own checks.
    fn validate_image_upload_result(
        spec: &chv_webui_bff::mutations::ImageUploadSpec,
        result: &chv_webui_bff::mutations::ImageUploadResult,
    ) -> Result<(), BffError> {
        if result.image_id != spec.image_id {
            return Err(BffError::Internal(format!(
                "control plane returned image id '{}' for upload '{}'",
                result.image_id, spec.image_id
            )));
        }
        if result.node_id != spec.node_id {
            return Err(BffError::Internal(format!(
                "control plane returned node id '{}' for upload targeted at '{}'",
                result.node_id, spec.node_id
            )));
        }
        if result.format != "qcow2" {
            return Err(BffError::Internal(format!(
                "control plane returned unsupported image format '{}' for upload '{}'",
                result.format, spec.image_id
            )));
        }
        if result.size_bytes != spec.expected_size_bytes {
            return Err(BffError::Internal(format!(
                "control plane returned size {} bytes for upload '{}' but expected {} bytes",
                result.size_bytes, spec.image_id, spec.expected_size_bytes
            )));
        }
        let Some(sha_hex) = result.sha256.strip_prefix("sha256:") else {
            return Err(BffError::Internal(
                "control plane returned a non-canonical image checksum".to_string(),
            ));
        };
        if sha_hex.len() != 64
            || !sha_hex
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        {
            return Err(BffError::Internal(
                "control plane returned a non-canonical image checksum".to_string(),
            ));
        }
        if let Some(expected) = spec.expected_sha256.as_deref() {
            let expected_hex = expected.strip_prefix("sha256:").unwrap_or(expected);
            if !expected_hex.eq_ignore_ascii_case(sha_hex) {
                return Err(BffError::Internal(
                    "control plane returned an image checksum different from the verified upload"
                        .to_string(),
                ));
            }
        }
        let path = result.absolute_path.as_str();
        let path_obj = std::path::Path::new(path);
        let expected_name = format!("{}.qcow2", spec.image_id);
        if !path.starts_with('/')
            || path.contains('\0')
            || path.chars().any(|c| c.is_control())
            || !path_obj.is_absolute()
            || path_obj.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
            || path_obj.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str())
        {
            return Err(BffError::Internal(
                "control plane returned an unsafe image runtime path".to_string(),
            ));
        }
        Ok(())
    }

    /// #1208: defense-in-depth validation of an artifact delete result before
    /// returning it to the BFF. Identity and runtime path must match the
    /// requested image/node; absence is reported truthfully by the flags.
    fn validate_image_delete_result(
        spec: &chv_webui_bff::mutations::ImageDeleteSpec,
        result: &chv_webui_bff::mutations::ImageDeleteResult,
    ) -> Result<(), BffError> {
        if result.image_id != spec.image_id || result.node_id != spec.node_id {
            return Err(BffError::Internal(format!(
                "control plane returned image delete result for ({}, {}) instead of ({}, {})",
                result.image_id, result.node_id, spec.image_id, spec.node_id
            )));
        }
        let path = result.absolute_path.as_str();
        let path_obj = std::path::Path::new(path);
        let expected_name = format!("{}.qcow2", spec.image_id);
        if !path.starts_with('/')
            || path.contains('\0')
            || path.chars().any(|c| c.is_control())
            || !path_obj.is_absolute()
            || path_obj.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
            || path_obj.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str())
        {
            return Err(BffError::Internal(
                "control plane returned an unsafe image delete runtime path".to_string(),
            ));
        }
        Ok(())
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }

    async fn build_meta(
        &self,
        node_id: String,
        requested_by: String,
    ) -> Result<proto::RequestMeta, BffError> {
        // #972: the generation is reserved by the lifecycle service's
        // operation INSERT, inside its `BEGIN IMMEDIATE` transaction, from
        // the durable `generation_sequence`. Minting here from a
        // process-local counter let two services (or a service and a BFF
        // handler) observe the same durable floor and mint below each
        // other.
        // The BFF `MutationService` surface has no caller-supplied operation
        // id / idempotency token; CP derives replay identity from the
        // operation discriminator (for network mutations: attachment id plus
        // network/operation shape). Send an empty `operation_id` so CP mints
        // the durable id and matches replays by that discriminator. Callers
        // that need an explicit retry key retry with the same attachment id
        // (the UI does this via a stable attachment id).
        Ok(proto::RequestMeta {
            operation_id: "".into(),
            requested_by,
            target_node_id: node_id,
            desired_state_version: chv_controlplane_store::DESIRED_GENERATION_AUTO.into(),
            request_unix_ms: Self::now_ms(),
        })
    }

    /// ADR-053 O2b: recognize an exact durable online-attach replay before
    /// BFF qualification refuses the now-attached volume or its in-flight
    /// journal row. The lifecycle service still re-validates authority,
    /// capability, and the journaled payload; the BFF only avoids a
    /// pre-dispatch false conflict for an identical retry.
    async fn has_exact_online_attach_replay(
        &self,
        volume_id: &str,
        vm_id: &str,
        attachment_id: &str,
    ) -> Result<bool, BffError> {
        let volume = chv_controlplane_types::domain::ResourceId::new(volume_id.to_string())
            .map_err(|e| BffError::BadRequest(format!("invalid volume id for replay: {e}")))?;
        let prefix = format!(
            "vm={vm_id}:attach-online=true;attachment_id={attachment_id};attach-authority={}:",
            chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
        );
        let matches = chv_controlplane_store::OperationRepository::new(self.pool.clone())
            .find_attach_volume_replays_by_correlation_prefix(&volume, &prefix)
            .await
            .map_err(|e| {
                BffError::Internal(format!(
                    "failed to look up online attach replay for volume {volume_id}: {e}"
                ))
            })?;
        if matches.len() > 1 {
            return Err(BffError::Conflict(format!(
                "multiple online AttachVolume operations for volume {volume_id} to VM {vm_id} \
                 with attachment_id {attachment_id} were journaled; refusing an ambiguous replay"
            )));
        }
        let Some(record) = matches.into_iter().next() else {
            return Ok(false);
        };
        let Some(correlation) = record.correlation_id.as_deref() else {
            return Ok(false);
        };
        let Ok(payload) = crate::dispatch_payload::attach_dispatch_payload(correlation) else {
            return Ok(false);
        };
        Ok(record.operation_type == "AttachVolume"
            && record.resource_id.as_ref().map(|id| id.as_str()) == Some(volume_id)
            && payload.vm_id == vm_id
            && payload.online
            && payload.attachment_id == Some(attachment_id)
            && payload.authority == Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED))
    }

    fn map_export_resolve_error(error: chv_controlplane_store::ExportResolveError) -> BffError {
        use chv_controlplane_store::{ExportResolveError, ExportUnavailableCode};
        match error {
            ExportResolveError::UnknownExport(_) | ExportResolveError::DisabledExport(_) => {
                BffError::BadRequest(error.to_string())
            }
            ExportResolveError::AmbiguousIdentity { .. } => BffError::ClusterApi {
                status: 409,
                code: error.code().to_string(),
                message: error.to_string(),
            },
            ExportResolveError::Unavailable { code, message } => {
                let status = if code == ExportUnavailableCode::NfsUidMismatch {
                    403
                } else {
                    503
                };
                BffError::ClusterApi {
                    status,
                    code: code.as_str().to_string(),
                    message,
                }
            }
            ExportResolveError::Store(error) => {
                BffError::Internal(format!("failed to resolve export_ref: {error}"))
            }
        }
    }

    fn map_ack(
        ack: Result<proto::AckResponse, ControlPlaneServiceError>,
    ) -> Result<proto::AckResponse, BffError> {
        let ack = ack.map_err(|e| match e {
            ControlPlaneServiceError::NotFound(msg) => BffError::NotFound(msg),
            ControlPlaneServiceError::InvalidArgument(msg) => BffError::BadRequest(msg),
            ControlPlaneServiceError::Unauthorized(msg) => BffError::Unauthorized(msg),
            ControlPlaneServiceError::PermissionDenied(msg) => BffError::Forbidden(msg),
            ControlPlaneServiceError::Conflict(msg) => BffError::Conflict(msg),
            // A well-formed, authenticated mutation that fails a lifecycle
            // precondition (missing/invalid authority or placement, missing
            // desired-state row, VM power gate, malformed replay provenance)
            // is a conflict with current server state (HTTP 409), never a
            // masked internal error (HTTP 500). This matches the gRPC
            // FAILED_PRECONDITION -> 409 contract and the BFF's typed error
            // mapping for cluster mutations.
            ControlPlaneServiceError::FailedPrecondition(msg) => BffError::Conflict(msg),
            ControlPlaneServiceError::StaleGeneration { expected, received } => BffError::Conflict(
                format!("stale generation: expected {expected}, received {received}"),
            ),
            ControlPlaneServiceError::NodeUnavailable(msg) => BffError::ClusterApi {
                status: 503,
                code: "NODE_UNAVAILABLE".to_string(),
                message: msg,
            },
            ControlPlaneServiceError::LeaseRefused { message, .. } => BffError::Conflict(message),
            ControlPlaneServiceError::Unsupported(msg) => BffError::NotImplemented(msg),
            ControlPlaneServiceError::ClusterApi {
                status,
                code,
                message,
            } => BffError::ClusterApi {
                status,
                code,
                message,
            },
            _ => BffError::Internal(e.to_string()),
        })?;
        if let Some(result) = ack.result.as_ref() {
            if result.status != "OK" {
                // Preserve the CP/recorded operation status, structured error
                // code, and truthful reason instead of collapsing every non-OK
                // ack (including terminal-failure replays) into HTTP 400.
                let status_text = result.status.trim();
                let recorded_code = result.error_code.trim();
                let (http_status, default_code) = match status_text {
                    "Conflict" => (409, "CONFLICT"),
                    "Stale" => (409, "STALE_GENERATION"),
                    "Rejected" => (400, "REJECTED"),
                    "Cancelled" => (409, "CANCELLED"),
                    "Failed" => (409, "FAILED"),
                    _ => (409, "OPERATION_NOT_OK"),
                };
                let code = if recorded_code.is_empty() {
                    default_code.to_string()
                } else {
                    recorded_code.to_string()
                };
                let summary = result.human_summary.trim();
                let message = if !summary.is_empty() {
                    summary.to_string()
                } else if !status_text.is_empty() {
                    format!("operation returned status {status_text}")
                } else {
                    "operation rejected".to_string()
                };
                return Err(BffError::ClusterApi {
                    status: http_status,
                    code,
                    message,
                });
            }
        }
        Ok(ack)
    }

    fn node_ack_response(
        ack: proto::AckResponse,
        node_id: String,
    ) -> Result<MutateNodeResponse, BffError> {
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;
        Ok(MutateNodeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            node_id,
            summary: result.human_summary,
        })
    }
}

impl ControlPlaneMutationService {
    /// E09 Phase 1 (ADR-033 §3): the mode-aware BFF migrate gate. `mode` is
    /// the request's proto mode; `None` is the legacy absent mode. The
    /// trait's [`MutationService::migrate_vm`] keeps passing `None`, so
    /// legacy callers are byte-identical; the HTTP route's mode-aware entry
    /// point (`MutationService::migrate_vm_with_mode`) parses the wire
    /// spelling and calls this method.
    ///
    /// Gate semantics:
    /// - absent/`local_precopy`: the #656 gate is unchanged —
    ///   `pause_first=true` is required.
    /// - `shared_storage_memory`: `pause_first` is accepted only when
    ///   false; `pause_first=true` is refused with
    ///   `MIGRATION_PAUSE_FIRST_UNSUPPORTED`.
    pub async fn migrate_vm_mode_aware(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<proto::MigrationMode>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.migrate_vm_mode_aware_with_tuning(
            vm_id,
            target_node_id,
            pause_first,
            mode,
            None,
            None,
            requested_by,
            audit,
        )
        .await
    }

    /// Issue #1247: mode-aware BFF migrate gate with optional advanced CHV
    /// v53 send tuning. Omitted values stay absent on the wire so CP admission
    /// resolves the CHV-owned defaults; explicit values are validated here
    /// too and fail closed before any VM lookup or lifecycle dispatch.
    #[allow(clippy::too_many_arguments)]
    pub async fn migrate_vm_mode_aware_with_tuning(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<proto::MigrationMode>,
        downtime_ms: Option<u64>,
        timeout_s: Option<u64>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        chv_common::migration_tuning::MigrationSendOptions::resolve_optional(
            downtime_ms,
            timeout_s,
            None,
            None,
        )
        .map_err(|error| BffError::BadRequest(format!("invalid migration tuning: {error}")))?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let mode_value = mode.map(|mode| mode as i32).unwrap_or(0);
        if !crate::migration::MigrationMode::is_valid_proto(mode_value) {
            return Err(BffError::BadRequest(format!(
                "unknown migration mode {mode_value}: expected \
                 MIGRATION_MODE_LOCAL_PRECOPY or MIGRATION_MODE_SHARED_STORAGE_MEMORY"
            )));
        }
        let shared_storage = mode_value == proto::MigrationMode::SharedStorageMemory as i32;
        if shared_storage {
            if pause_first {
                return Err(BffError::ClusterApi {
                    // `chv-live-migration-v1` §5.1 lists this code among the
                    // preflight refusals, and the contract maps those to
                    // FAILED_PRECONDITION/409. Keep the code and the status
                    // together here so the two surfaces cannot drift.
                    status: 409,
                    code: chv_errors::ErrorCode::MIGRATION_PAUSE_FIRST_UNSUPPORTED.to_string(),
                    message: "pause_first=true is not supported with \
                              mode=shared_storage_memory; shared-storage migration transfers \
                              memory only, so pause-first has no disk copy to protect. Send \
                              pause_first=true only with mode=local_precopy"
                        .into(),
                });
            }
        } else if !pause_first {
            return Err(BffError::BadRequest(
                "live/concurrent-write migration is not supported until #394 is proven; \
                 set pause_first=true (stop-the-world)"
                    .to_string(),
            ));
        }

        let source_node_id =
            // #792: a succeeded-delete tombstone is not mutable.
            sqlx::query_scalar::<_, Option<String>>("SELECT node_id FROM live_vms WHERE vm_id = ?")
                .bind(&vm_id)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| BffError::Internal(format!("failed to look up vm: {}", e)))?
                .ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))?;

        if source_node_id == target_node_id {
            return Err(BffError::BadRequest(
                "target_node_id must differ from current node".into(),
            ));
        }

        let meta = Some(
            self.build_meta(source_node_id.clone(), requested_by)
                .await?,
        );
        let ack = self
            .lifecycle_service
            .migrate_vm(
                proto::MigrateVmRequest {
                    meta,
                    node_id: source_node_id.clone(),
                    vm_id: vm_id.clone(),
                    source_node_id: source_node_id.clone(),
                    destination_node_id: target_node_id,
                    // Issue #394 Option C: the operator's opt-in
                    // stop-the-world mode. E09 adds the mode as an additive
                    // carrier; #1247 adds the optional tuning fields below.
                    config: Some(proto::MigrationConfig {
                        dirty_threshold_blocks: 0,
                        max_convergence_rounds: 0,
                        block_size_bytes: 0,
                        total_timeout_seconds: 0,
                        pause_first,
                        // Minted later by the orchestrator, immediately before
                        // dispatching to the source agent (issue #663).
                        volume_authorizations: Vec::new(),
                        allow_insecure_unauthenticated: false,
                        mode: mode_value,
                        receiver_url: String::new(),
                        // Issue #1247: additive optional advanced tuning. The
                        // resolved CHV defaults are applied by CP admission
                        // and always serialized by the runtime adapter.
                        downtime_ms,
                        timeout_s,
                        timeout_strategy: None,
                        connections: None,
                        stream_security: 0,
                        migration_tls_ca_sha256: String::new(),
                    }),
                    ..Default::default()
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVmResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            vm_id,
            summary: result.human_summary,
        })
    }
}

impl ControlPlaneMutationService {
    async fn mutate_node_inner(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);

        let ack = match action.as_str() {
            "pause_scheduling" => {
                self.lifecycle_service
                    .pause_node_scheduling(
                        proto::PauseNodeSchedulingRequest {
                            meta,
                            node_id: node_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "resume_scheduling" => {
                self.lifecycle_service
                    .resume_node_scheduling(
                        proto::ResumeNodeSchedulingRequest {
                            meta,
                            node_id: node_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "drain" => {
                self.lifecycle_service
                    .drain_node(
                        proto::DrainNodeRequest {
                            meta,
                            node_id: node_id.clone(),
                            allow_workload_stop: false,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "enter_maintenance" => {
                self.lifecycle_service
                    .enter_maintenance(
                        proto::EnterMaintenanceRequest {
                            meta,
                            node_id: node_id.clone(),
                            reason: "webui initiated".into(),
                            force: false,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "exit_maintenance" => {
                self.lifecycle_service
                    .exit_maintenance(
                        proto::ExitMaintenanceRequest {
                            meta,
                            node_id: node_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            _ => return Err(BffError::BadRequest(format!("invalid action: {}", action))),
        };

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateNodeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            node_id,
            summary: result.human_summary,
        })
    }

    async fn remove_node_inner(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        reason: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .remove_node(
                proto::RemoveNodeRequest {
                    meta,
                    node_id: node_id.clone(),
                    allow_workload_stop,
                    reason,
                },
                coupling.as_ref(),
            )
            .await;
        Self::node_ack_response(Self::map_ack(ack)?, node_id)
    }

    async fn drain_node_inner(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .drain_node(
                proto::DrainNodeRequest {
                    meta,
                    node_id: node_id.clone(),
                    allow_workload_stop,
                },
                coupling.as_ref(),
            )
            .await;
        Self::node_ack_response(Self::map_ack(ack)?, node_id)
    }

    async fn enter_maintenance_inner(
        &self,
        node_id: String,
        reason: String,
        force: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .enter_maintenance(
                proto::EnterMaintenanceRequest {
                    meta,
                    node_id: node_id.clone(),
                    reason,
                    force,
                },
                coupling.as_ref(),
            )
            .await;
        Self::node_ack_response(Self::map_ack(ack)?, node_id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn mutate_volume_inner(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        online: bool,
        attachment_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        // ADR-053 O2a/O2b: enforce explicit online intent and the default-off
        // gate before any lookup, audit/journal write, or host side effect.
        // Online fields are legal only on resize and attach actions and only
        // as a complete safe pair (`online=true` + non-empty safe
        // `attachment_id`).
        let online_attachment_id = if action == "resize" {
            if online {
                match attachment_id.as_deref() {
                    Some(value) if !value.is_empty() && chv_common::is_safe_id(value) => {
                        value.to_string()
                    }
                    _ => {
                        return Err(BffError::BadRequest(
                            "online volume resize requires a non-empty safe attachment_id".into(),
                        ))
                    }
                }
            } else if attachment_id.is_some() {
                return Err(BffError::BadRequest(
                    "attachment_id requires online = true on volume resize".into(),
                ));
            } else {
                String::new()
            }
        } else if action == "attach" {
            if online {
                if !chv_common::is_safe_id(&volume_id) {
                    return Err(BffError::BadRequest(format!(
                        "online volume attach requires a safe volume id, got '{volume_id}'"
                    )));
                }
                let target_vm = vm_id.as_deref().unwrap_or_default();
                if target_vm.is_empty() || !chv_common::is_safe_id(target_vm) {
                    return Err(BffError::BadRequest(
                        "online volume attach requires an explicit safe vm_id".into(),
                    ));
                }
                match attachment_id.as_deref() {
                    Some(value)
                        if !value.is_empty()
                            && chv_common::is_safe_id(value)
                            && value != volume_id =>
                    {
                        value.to_string()
                    }
                    Some(value) if !value.is_empty() && chv_common::is_safe_id(value) => {
                        return Err(BffError::BadRequest(
                            "online volume attach attachment_id must not be derived from \
                             volume_id"
                                .into(),
                        ))
                    }
                    _ => {
                        return Err(BffError::BadRequest(
                            "online volume attach requires a non-empty safe attachment_id".into(),
                        ))
                    }
                }
            } else if attachment_id.is_some() {
                return Err(BffError::BadRequest(
                    "attachment_id requires online = true on volume attach".into(),
                ));
            } else {
                String::new()
            }
        } else {
            if online || attachment_id.is_some() {
                return Err(BffError::BadRequest(
                    "online/attachment_id are only valid for the volume resize or attach \
                     actions"
                        .into(),
                ));
            }
            String::new()
        };
        if action == "resize" && online && !self.online_volume_resize_enabled {
            return Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-volume-resize capability is disabled and not advertised on this \
                          control plane; refusing online volume resize before journaling"
                    .to_string(),
            });
        }
        if action == "attach" && online && !self.online_volume_attach_enabled {
            return Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-volume-attach capability is disabled and not advertised on this \
                          control plane; refusing online volume attach before journaling"
                    .to_string(),
            });
        }
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        // Look up the volume's node_id from volumes and attachment/size from volume_desired_state/volumes.
        let row = sqlx::query_as::<_, VolumeLookupRow>(
            r#"
            SELECT
                v.node_id as node_id,
                vds.attached_vm_id as vm_id,
                v.capacity_bytes as size_bytes,
                v.storage_class as storage_class,
                v.volume_kind as volume_kind,
                v.image_type as image_type,
                v.migratable as migratable,
                v.export_ref as export_ref,
                v.max_bytes_per_sec as max_bytes_per_sec,
                v.max_iops as max_iops,
                v.max_bytes_burst as max_bytes_burst,
                v.max_iops_burst as max_iops_burst,
                v.owner_id as owner_id,
                vds.desired_generation as desired_generation,
                vds.resize_to_bytes as resize_to_bytes,
                vds.resize_operation_id as resize_operation_id,
                av.vm_id as attached_vm_present,
                avds.desired_power_state as attached_desired_power_state,
                avos.observed_power_state as attached_observed_power_state
            FROM volumes v
            JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
            LEFT JOIN live_vms av ON av.vm_id = vds.attached_vm_id
            LEFT JOIN vm_desired_state avds ON avds.vm_id = vds.attached_vm_id
            LEFT JOIN vm_observed_state avos ON avos.vm_id = vds.attached_vm_id
            WHERE v.volume_id = ?
            "#,
        )
        .bind(&volume_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up volume: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("volume {} not found", volume_id)))?;

        let row_qos =
            chv_hypervisor_api::DiskQos::validated_option(Some(chv_hypervisor_api::DiskQos {
                max_bytes_per_sec: row.max_bytes_per_sec,
                max_iops: row.max_iops,
                max_bytes_burst: row.max_bytes_burst,
                max_iops_burst: row.max_iops_burst,
            }))
            .map_err(|reason| {
                BffError::BadRequest(format!(
                    "volume {volume_id} durable disk QoS is invalid: {reason}"
                ))
            })?;
        let meta = Some(self.build_meta(row.node_id.clone(), requested_by).await?);

        let ack = match action.as_str() {
            "attach" => {
                let target_vm_id = vm_id.unwrap_or_else(|| row.vm_id.clone().unwrap_or_default());
                // #1081: resolve the VM's authoritative node before any
                // lifecycle write. The BFF precheck gives the operator the
                // synchronous typed 409; the lifecycle repeats the decision
                // as the authoritative accept boundary. A shareable (nfs)
                // cross-node attach instead resolves the VM node as the
                // dispatch target, so its export facts must come from that
                // node — the node that will actually open the volume.
                let vm_node_id = crate::attach_placement::resolve_vm_authoritative_node(
                    &self.pool,
                    &target_vm_id,
                )
                .await
                .map_err(|e| {
                    BffError::Internal(format!(
                        "failed to resolve the authoritative node for vm {target_vm_id}: {e}"
                    ))
                })?;
                let online_attach_replay = if online {
                    self.has_exact_online_attach_replay(
                        &volume_id,
                        &target_vm_id,
                        &online_attachment_id,
                    )
                    .await?
                } else {
                    false
                };
                if online && !online_attach_replay {
                    use chv_hypervisor_api::resources::{
                        normalize_declared_image_type, normalize_storage_class,
                    };
                    if !chv_common::is_safe_id(&target_vm_id) {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach target vm_id '{target_vm_id}' is not a safe VM id"
                        )));
                    }
                    if vm_node_id.as_deref() != Some(row.node_id.as_str()) {
                        return Err(BffError::BadRequest(format!(
                            "online local volume attach requires target VM {target_vm_id} to be \
                             durably placed on owning node {}, found {:?}",
                            row.node_id, vm_node_id
                        )));
                    }
                    if row.volume_kind.as_deref() != Some("data") {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach requires a standalone volume_kind 'data' \
                             (volume {volume_id} has {:?})",
                            row.volume_kind.as_deref().unwrap_or("unknown")
                        )));
                    }
                    let backend_class =
                        normalize_storage_class(row.storage_class.as_deref().unwrap_or("local"));
                    if backend_class != "local" {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach only qualifies backend class 'local', got \
                             '{backend_class}' for volume {volume_id}"
                        )));
                    }
                    if row
                        .export_ref
                        .as_deref()
                        .is_some_and(|export| !export.trim().is_empty())
                    {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach refuses volume {volume_id} because it carries \
                             durable export provenance"
                        )));
                    }
                    if row.migratable != 0 {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach refuses migratable volume {volume_id}; local \
                             raw data volumes must not carry migration/direct-I/O intent"
                        )));
                    }
                    let image_type = normalize_declared_image_type(
                        row.image_type.as_deref().unwrap_or("raw").trim(),
                    )
                    .map_err(|reason| {
                        BffError::BadRequest(format!(
                            "volume {volume_id} has invalid durable image_type: {reason}"
                        ))
                    })?;
                    if image_type != "raw" {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach only qualifies image_type 'raw', got \
                             '{image_type}' for volume {volume_id}"
                        )));
                    }
                    row.owner_id
                        .as_deref()
                        .filter(|owner| chv_common::is_safe_id(owner))
                        .ok_or_else(|| {
                            BffError::BadRequest(format!(
                                "volume {volume_id} has no safe durable owner provenance"
                            ))
                        })?;
                    if row
                        .vm_id
                        .as_deref()
                        .is_some_and(|attached| !attached.trim().is_empty())
                    {
                        return Err(BffError::Conflict(format!(
                            "online volume attach refuses volume {volume_id} because it is \
                             already durably attached"
                        )));
                    }
                    type OnlineAttachVdsRow = (
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                    );
                    let vds: Option<OnlineAttachVdsRow> = sqlx::query_as(
                        "SELECT desired_status, attached_vm_id, attachment_operation_id, \
                                snapshot_operation_id, resize_operation_id, \
                                clone_source_volume_id \
                         FROM volume_desired_state WHERE volume_id = ?",
                    )
                    .bind(&volume_id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| {
                        BffError::Internal(format!(
                            "failed to read attachment state for volume {volume_id}: {e}"
                        ))
                    })?;
                    let Some((
                        desired_status,
                        attached_vm_id,
                        attachment_operation_id,
                        snapshot_operation_id,
                        resize_operation_id,
                        clone_source_volume_id,
                    )) = vds
                    else {
                        return Err(BffError::BadRequest(format!(
                            "volume {volume_id} has no volume_desired_state row; online attach \
                             ownership cannot be proven"
                        )));
                    };
                    fn non_empty(value: Option<&str>) -> Option<&str> {
                        value.map(str::trim).filter(|value| !value.is_empty())
                    }
                    if desired_status.as_deref() == Some("Deleting") {
                        return Err(BffError::BadRequest(format!(
                            "volume {volume_id} is tombstoned for deletion; online attach is \
                             refused"
                        )));
                    }
                    if let Some(owner) = non_empty(attached_vm_id.as_deref()) {
                        return Err(BffError::Conflict(format!(
                            "online volume attach refuses volume {volume_id} because it is \
                             already durably attached to VM {owner}"
                        )));
                    }
                    for (label, marker) in [
                        ("attachment", attachment_operation_id.as_deref()),
                        ("snapshot", snapshot_operation_id.as_deref()),
                        ("resize", resize_operation_id.as_deref()),
                        ("clone", clone_source_volume_id.as_deref()),
                    ] {
                        if let Some(owner) = non_empty(marker) {
                            return Err(BffError::Conflict(format!(
                                "volume {volume_id} has conflicting {label} provenance '{owner}'; \
                                 online attach is refused"
                            )));
                        }
                    }
                    let active_op: Option<(String, String)> = sqlx::query_as(
                        "SELECT operation_id, operation_type FROM operations \
                         WHERE resource_kind = 'volume' AND resource_id = ? \
                           AND status NOT IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', \
                                              'Stale', 'Conflict') \
                         ORDER BY requested_at ASC, operation_id ASC LIMIT 1",
                    )
                    .bind(&volume_id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| {
                        BffError::Internal(format!(
                            "failed to read active operations for volume {volume_id}: {e}"
                        ))
                    })?;
                    if let Some((operation_id, operation_type)) = active_op {
                        return Err(BffError::Conflict(format!(
                            "volume {volume_id} already has an active {operation_type} operation \
                             {operation_id}; refusing online attach conflict"
                        )));
                    }
                    crate::volume_migration::ensure_no_active(&self.pool, &volume_id)
                        .await
                        .map_err(map_volume_migration_error)?;
                    let observed_attached: Option<String> = sqlx::query_scalar(
                        "SELECT attached_vm_id FROM volume_observed_state \
                         WHERE volume_id = ? AND attached_vm_id IS NOT NULL \
                           AND attached_vm_id <> '' LIMIT 1",
                    )
                    .bind(&volume_id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| {
                        BffError::Internal(format!(
                            "failed to read observed attachment for volume {volume_id}: {e}"
                        ))
                    })?;
                    if let Some(owner) = observed_attached {
                        return Err(BffError::Conflict(format!(
                            "online volume attach refuses volume {volume_id} because observed \
                             state still reports attachment to VM {owner}"
                        )));
                    }
                    let observed_source_attached: Option<String> = sqlx::query_scalar(
                        "SELECT attached_vm_id FROM volume_attachment_observed_state \
                         WHERE volume_id = ? AND attached_vm_id IS NOT NULL \
                           AND attached_vm_id <> '' LIMIT 1",
                    )
                    .bind(&volume_id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(|e| {
                        BffError::Internal(format!(
                            "failed to read source observed attachment for volume {volume_id}: \
                             {e}"
                        ))
                    })?;
                    if let Some(owner) = observed_source_attached {
                        return Err(BffError::Conflict(format!(
                            "online volume attach refuses volume {volume_id} because a node \
                             reports observed attachment to VM {owner}"
                        )));
                    }
                    let node = chv_controlplane_types::domain::NodeId::new(row.node_id.clone())
                        .map_err(|e| {
                            BffError::BadRequest(format!(
                                "volume {volume_id} has an invalid owning node_id: {e}"
                            ))
                        })?;
                    let node_repo = chv_controlplane_store::NodeRepository::new(self.pool.clone());
                    let mode = node_repo.get_authority_mode(&node).await.map_err(|e| {
                        BffError::Internal(format!(
                            "failed to read authority mode for node {}: {e}",
                            row.node_id
                        ))
                    })?;
                    if mode.as_deref() != Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED)
                    {
                        return Err(BffError::BadRequest(format!(
                            "online volume attach on node {} requires explicit 'core-managed' \
                             authority with no legacy fallback; found {}",
                            row.node_id,
                            match mode.as_deref() {
                                Some(value) => format!("'{value}'"),
                                None => "missing/NULL".to_string(),
                            }
                        )));
                    }
                    let advertised = node_repo
                        .has_feature_capability(
                            &node,
                            chv_controlplane_store::ONLINE_VOLUME_ATTACH_CAPABILITY,
                        )
                        .await
                        .map_err(|e| {
                            BffError::Internal(format!(
                                "failed to read feature capabilities for node {}: {e}",
                                row.node_id
                            ))
                        })?;
                    if !advertised {
                        return Err(BffError::ClusterApi {
                            status: 501,
                            code: "FEATURE_UNAVAILABLE".to_string(),
                            message: format!(
                                "online-volume-attach capability is not durably advertised by \
                                 owning node {}; refusing online volume attach before journaling",
                                row.node_id
                            ),
                        });
                    }
                    let own_lease =
                        chv_controlplane_store::VolumeLeaseRepository::new(self.pool.clone())
                            .get(
                                &chv_controlplane_types::domain::ResourceId::new(volume_id.clone())
                                    .map_err(|e| {
                                        BffError::Internal(format!("invalid volume id: {e}"))
                                    })?,
                            )
                            .await
                            .map_err(|e| {
                                BffError::Internal(format!(
                                    "failed to read durable lease for volume {volume_id}: {e}"
                                ))
                            })?;
                    if let Some(lease) = own_lease {
                        if let Err(refusal) = chv_controlplane_store::destroy_lease_gate(
                            &volume_id,
                            Some(chv_controlplane_store::DestroyLeaseRow::from(&lease)),
                            chv_common::now_unix_ms(),
                        ) {
                            return Err(BffError::Conflict(format!(
                                "volume {volume_id} has a live storage lease: {}",
                                refusal.message
                            )));
                        }
                    }
                    let (present, desired_power_state, observed_power_state) =
                        crate::lifecycle::load_resize_attached_vm_state(&self.pool, &target_vm_id)
                            .await
                            .map_err(|e| {
                                BffError::Internal(format!(
                                    "failed to read power state for target VM {target_vm_id}: {e}"
                                ))
                            })?;
                    if let Err(refusal) = crate::lifecycle::check_resize_online_vm_state(
                        present,
                        desired_power_state.as_deref(),
                        observed_power_state.as_deref(),
                    ) {
                        return Err(match refusal {
                            crate::lifecycle::ResizeOnlineVmRefusal::NotFound => {
                                BffError::NotFound(refusal.message(&target_vm_id))
                            }
                            _ => BffError::BadRequest(refusal.message(&target_vm_id)),
                        });
                    }
                }
                let dispatch_node_id = crate::attach_placement::resolve_attach_dispatch_node(
                    &volume_id,
                    &target_vm_id,
                    Some(row.node_id.as_str()),
                    vm_node_id.as_deref(),
                    row.storage_class.as_deref(),
                )
                .map_err(|err| match err {
                    ControlPlaneServiceError::ClusterApi {
                        status,
                        code,
                        message,
                    } => BffError::ClusterApi {
                        status,
                        code,
                        message,
                    },
                    other => BffError::Internal(other.to_string()),
                })?;
                let nfs_node_id = dispatch_node_id.as_deref().unwrap_or(row.node_id.as_str());
                // E07/E09: an `nfs` attach carries the same fresh export
                // identity the create carrier sends, resolved through the
                // shared create-path facts gate for the dispatch node.
                let nfs_spec = if row.storage_class.as_deref() == Some("nfs") {
                    let record = match row.export_ref.as_deref() {
                        Some(export_ref) => {
                            let node = chv_controlplane_types::domain::NodeId::new(
                                nfs_node_id.to_string(),
                            )
                            .map_err(|e| {
                                BffError::BadRequest(format!(
                                    "invalid dispatch node_id for attach: {e}"
                                ))
                            })?;
                            chv_controlplane_store::StorageExportRepository::new(self.pool.clone())
                                .resolve_for_node(export_ref, &node, "volume attach dispatch")
                                .await
                                .map_err(Self::map_export_resolve_error)?
                                .mount
                        }
                        None => crate::orchestrator::resolve_nfs_mount_record(
                            &self.pool,
                            nfs_node_id,
                            "volume attach dispatch",
                        )
                        .await
                        .map_err(|error| match error {
                            chv_errors::ChvError::InvalidArgument { reason, .. } => {
                                BffError::BadRequest(reason)
                            }
                            other => BffError::Internal(other.to_string()),
                        })?,
                    };
                    Some(crate::node_client::NfsSpec {
                        mount_path: record.mount_path,
                        fsid: record.fsid,
                        image_type: row.image_type.clone().unwrap_or_else(|| "raw".to_string()),
                        migratable: row.migratable != 0,
                    })
                } else {
                    None
                };
                self.lifecycle_service
                    .attach_volume(
                        proto::AttachVolumeRequest {
                            meta,
                            node_id: row.node_id.clone(),
                            volume: Some(proto::VolumeMutationSpec {
                                volume_id: volume_id.clone(),
                                vm_id: target_vm_id,
                                // #379 PR 2 (A9): the volume's class rides the
                                // attach mutation — the same producer shape as
                                // the orchestrator's A8 dispatch
                                // (`volume_attach_spec_json`): `{}` for a
                                // NULL-class volume (PR 3 correction — parses
                                // at the agent's A4 seam, still key-free),
                                // `{"backend_class": …}` when the volume
                                // carries a class. #533: the volume's KIND
                                // rides it too, so a standalone ('data')
                                // volume's attach opens at the #513 create
                                // carrier's `{volume_id}.img` locator — not
                                // the A4 bare-id default's second file.
                                volume_spec_json:
                                    crate::node_client::volume_attach_spec_json_with_qos(
                                        &volume_id,
                                        row.storage_class.as_deref(),
                                        row.volume_kind.as_deref(),
                                        row.image_type.as_deref(),
                                        nfs_spec.as_ref(),
                                        row_qos.as_ref(),
                                    ),
                            }),
                            attachment_id: online_attachment_id.clone(),
                            online,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "detach" => {
                // The explicit `vm_id` wins over the stored attachment, the
                // same precedence as attach: after a failed node dispatch the
                // CP has already cleared `attached_vm_id`, but stord's session
                // still names the VM, and only an explicit id can detach it
                // (#711 fifth review).
                let target_vm_id = vm_id.or_else(|| row.vm_id.clone()).unwrap_or_default();
                // E07: a linked volume resolves its durable export identity in
                // cleanup mode on the node that actually holds the attachment.
                // A disabled export remains detachable; unknown/ambiguous
                // identity and unavailable facts still fail closed before
                // acceptance.
                if row.storage_class.as_deref() == Some("nfs") {
                    if let Some(export_ref) = row.export_ref.as_deref() {
                        let vm_node_id = crate::attach_placement::resolve_vm_recorded_node(
                            &self.pool,
                            &target_vm_id,
                        )
                        .await
                        .map_err(|e| {
                            BffError::Internal(format!(
                                "failed to resolve the recorded node for vm {target_vm_id}: {e}"
                            ))
                        })?;
                        let dispatch_node_id =
                            crate::attach_placement::resolve_detach_dispatch_node(
                                &volume_id,
                                &target_vm_id,
                                Some(row.node_id.as_str()),
                                vm_node_id.as_deref(),
                                row.storage_class.as_deref(),
                            )
                            .map_err(|err| match err {
                                ControlPlaneServiceError::ClusterApi {
                                    status,
                                    code,
                                    message,
                                } => BffError::ClusterApi {
                                    status,
                                    code,
                                    message,
                                },
                                other => BffError::Internal(other.to_string()),
                            })?;
                        let detach_node_id =
                            dispatch_node_id.as_deref().unwrap_or(row.node_id.as_str());
                        let node =
                            chv_controlplane_types::domain::NodeId::new(detach_node_id.to_string())
                                .map_err(|e| {
                                    BffError::BadRequest(format!(
                                        "invalid dispatch node_id for detach: {e}"
                                    ))
                                })?;
                        chv_controlplane_store::StorageExportRepository::new(self.pool.clone())
                            .resolve_for_node_in_mode(
                                export_ref,
                                &node,
                                "volume detach dispatch",
                                chv_controlplane_store::ExportResolveMode::Cleanup,
                            )
                            .await
                            .map_err(Self::map_export_resolve_error)?;
                    }
                }
                self.lifecycle_service
                    .detach_volume(
                        proto::DetachVolumeRequest {
                            meta,
                            node_id: row.node_id.clone(),
                            vm_id: target_vm_id,
                            volume_id: volume_id.clone(),
                            force,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "resize" => {
                let new_size = resize_bytes.ok_or_else(|| {
                    BffError::BadRequest("resize_bytes is required for resize action".into())
                })?;
                if let Some(expected) = expected_generation {
                    if expected == 0 || i64::try_from(expected).is_err() {
                        return Err(BffError::BadRequest(format!(
                            "expected_generation {expected} must be a positive 64-bit integer"
                        )));
                    }
                }
                let node = chv_controlplane_types::domain::NodeId::new(row.node_id.clone())
                    .map_err(|e| {
                        BffError::BadRequest(format!(
                            "volume {volume_id} has an invalid owning node_id: {e}"
                        ))
                    })?;
                let mode = chv_controlplane_store::NodeRepository::new(self.pool.clone())
                    .get_authority_mode(&node)
                    .await
                    .map_err(|e| {
                        BffError::Internal(format!(
                            "failed to read authority mode for node {}: {e}",
                            row.node_id
                        ))
                    })?;
                // Missing/NULL authority fails OPEN as legacy to preserve
                // the pre-#378 contract. Explicit `core-native`/unknown values
                // fail closed before any journal or side effect.
                let authority = match mode.as_deref() {
                    None | Some(chv_controlplane_store::AUTHORITY_MODE_LEGACY) => {
                        chv_controlplane_store::AUTHORITY_MODE_LEGACY
                    }
                    Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED) => {
                        chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED
                    }
                    other => {
                        return Err(BffError::BadRequest(format!(
                            "volume resize on node {} requires 'legacy' or 'core-managed' \
                             authority (missing/NULL fails open to legacy), found {}",
                            row.node_id,
                            other.unwrap_or("<missing>")
                        )));
                    }
                };
                if online && authority != chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED {
                    return Err(BffError::BadRequest(format!(
                        "online volume resize on node {} requires explicit 'core-managed' \
                         authority with no legacy fallback; found '{}'",
                        row.node_id, authority
                    )));
                }
                if online {
                    let advertised = chv_controlplane_store::NodeRepository::new(self.pool.clone())
                        .has_feature_capability(
                            &node,
                            chv_controlplane_store::ONLINE_VOLUME_RESIZE_CAPABILITY,
                        )
                        .await
                        .map_err(|e| {
                            BffError::Internal(format!(
                                "failed to read feature capabilities for node {}: {e}",
                                row.node_id
                            ))
                        })?;
                    if !advertised {
                        return Err(BffError::ClusterApi {
                            status: 501,
                            code: "FEATURE_UNAVAILABLE".to_string(),
                            message: format!(
                                "online-volume-resize capability is not durably advertised by \
                                 owning node {}; refusing online volume resize before journaling",
                                row.node_id
                            ),
                        });
                    }
                }
                if authority == chv_controlplane_store::AUTHORITY_MODE_LEGACY {
                    // Legacy resize keeps the pre-Row-16 request shape and
                    // direct-stord behavior. `expected_generation` is
                    // optional and forwarded only so the lifecycle can refuse
                    // to downgrade a Core operation accepted on this volume.
                    self.lifecycle_service
                        .resize_volume(
                            proto::ResizeVolumeRequest {
                                meta,
                                node_id: row.node_id.clone(),
                                volume_id: volume_id.clone(),
                                new_size_bytes: new_size,
                                expected_generation: expected_generation.unwrap_or(0),
                                backend_class: String::new(),
                                volume_spec_json: Vec::new(),
                                owner_id: String::new(),
                                volume_kind: String::new(),
                                current_size_bytes: 0,
                                attached_vm_id: String::new(),
                                attachment_id: String::new(),
                                online: false,
                            },
                            coupling.as_ref(),
                        )
                        .await
                } else {
                    use chv_hypervisor_api::resources::{
                        normalize_declared_image_type, normalize_storage_class, MAX_VOLUME_BYTES,
                    };
                    let expected = expected_generation.ok_or_else(|| {
                        BffError::BadRequest(
                            "core-managed volume resize requires expected_generation".into(),
                        )
                    })?;
                    if !chv_common::is_safe_id(&volume_id) {
                        return Err(BffError::BadRequest(format!(
                            "core-managed volume resize requires a safe volume id, got '{volume_id}'"
                        )));
                    }
                    if row.volume_kind.as_deref() != Some("data") {
                        return Err(BffError::BadRequest(format!(
                            "core-managed volume resize requires a standalone volume_kind 'data' \
                             (volume {volume_id} has {:?}); attached/boot volumes remain \
                             legacy-only",
                            row.volume_kind.as_deref().unwrap_or("unknown")
                        )));
                    }
                    let backend_class =
                        normalize_storage_class(row.storage_class.as_deref().unwrap_or("local"));
                    if backend_class != "local" {
                        return Err(BffError::BadRequest(format!(
                            "core-managed volume resize only qualifies backend class 'local', got \
                             '{backend_class}' for volume {volume_id}"
                        )));
                    }
                    if row
                        .export_ref
                        .as_deref()
                        .is_some_and(|export| !export.trim().is_empty())
                    {
                        return Err(BffError::BadRequest(format!(
                            "core-managed local volume resize refuses volume {volume_id} because it \
                             carries durable export provenance"
                        )));
                    }
                    let image_type = normalize_declared_image_type(
                        row.image_type.as_deref().unwrap_or("raw").trim(),
                    )
                    .map_err(|reason| {
                        BffError::BadRequest(format!(
                            "volume {volume_id} has invalid durable image_type: {reason}"
                        ))
                    })?;
                    if image_type != "raw" {
                        return Err(BffError::BadRequest(format!(
                            "core-managed local volume resize only qualifies image_type 'raw', got \
                             '{image_type}' for volume {volume_id}"
                        )));
                    }
                    let owner_id = row
                        .owner_id
                        .as_deref()
                        .filter(|owner| chv_common::is_safe_id(owner))
                        .ok_or_else(|| {
                            BffError::BadRequest(format!(
                                "volume {volume_id} has no safe durable owner provenance"
                            ))
                        })?;
                    let attached_vm_id = match row.vm_id.as_deref() {
                        Some(vm_id) => {
                            if !chv_common::is_safe_id(vm_id) {
                                return Err(BffError::BadRequest(format!(
                                    "volume {volume_id} has unsafe attached VM id '{vm_id}'"
                                )));
                            }
                            if row.attached_vm_present.as_deref() != Some(vm_id) {
                                return Err(BffError::BadRequest(
                                    crate::lifecycle::ResizeAttachedVmRefusal::NotFound
                                        .message(vm_id),
                                ));
                            }
                            if online {
                                if let Err(refusal) = crate::lifecycle::check_resize_online_vm_state(
                                    true,
                                    row.attached_desired_power_state.as_deref(),
                                    row.attached_observed_power_state.as_deref(),
                                ) {
                                    return Err(BffError::BadRequest(refusal.message(vm_id)));
                                }
                            } else if let Err(refusal) =
                                crate::lifecycle::check_resize_attached_vm_state(
                                    true,
                                    row.attached_desired_power_state.as_deref(),
                                    row.attached_observed_power_state.as_deref(),
                                )
                            {
                                return Err(BffError::BadRequest(refusal.message(vm_id)));
                            }
                            vm_id.to_string()
                        }
                        None if online => {
                            return Err(BffError::BadRequest(format!(
                                "online volume resize refuses detached volume {volume_id}; durable \
                                 attachment ownership is required"
                            )));
                        }
                        None => String::new(),
                    };
                    if let Some(owner) = row.resize_operation_id.as_deref() {
                        return Err(BffError::Conflict(format!(
                            "volume {volume_id} already has an in-flight resize operation {owner}"
                        )));
                    }
                    if row.resize_to_bytes.is_some() {
                        return Err(BffError::Conflict(format!(
                            "volume {volume_id} already has a pending resize marker"
                        )));
                    }
                    let max_size = MAX_VOLUME_BYTES as u64;
                    if row.size_bytes <= 0 || row.size_bytes as u64 > max_size {
                        return Err(BffError::BadRequest(format!(
                            "volume {volume_id} current_size_bytes {} must be between 1 and \
                             {max_size} bytes",
                            row.size_bytes
                        )));
                    }
                    if row.desired_generation <= 0 || row.desired_generation as u64 != expected {
                        return Err(BffError::Conflict(format!(
                            "expected_generation {expected} does not match volume {volume_id} \
                             current generation {}",
                            row.desired_generation
                        )));
                    }
                    if new_size == 0 || new_size > max_size || i64::try_from(new_size).is_err() {
                        return Err(BffError::BadRequest(format!(
                            "resize_bytes {new_size} must be between 1 and {max_size} bytes"
                        )));
                    }
                    if new_size <= row.size_bytes as u64 {
                        return Err(BffError::BadRequest(format!(
                            "core-managed volume resize is growth-only: resize_bytes {new_size} \
                             must be greater than current_size_bytes {} for volume {volume_id}",
                            row.size_bytes
                        )));
                    }
                    let spec_json = serde_json::to_vec(&serde_json::json!({
                        "image_type": image_type,
                        "migratable": row.migratable != 0,
                    }))
                    .unwrap_or_default();
                    self.lifecycle_service
                        .resize_volume(
                            proto::ResizeVolumeRequest {
                                meta,
                                node_id: row.node_id.clone(),
                                volume_id: volume_id.clone(),
                                new_size_bytes: new_size,
                                expected_generation: expected,
                                backend_class: backend_class.to_string(),
                                volume_spec_json: spec_json,
                                owner_id: owner_id.to_string(),
                                volume_kind: "data".to_string(),
                                current_size_bytes: row.size_bytes as u64,
                                attached_vm_id,
                                attachment_id: online_attachment_id,
                                online,
                            },
                            coupling.as_ref(),
                        )
                        .await
                }
            }
            _ => return Err(BffError::BadRequest(format!("invalid action: {}", action))),
        };

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVolumeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            volume_id,
            summary: result.human_summary,
        })
    }

    async fn snapshot_volume_inner(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let row = sqlx::query_as::<_, VolumeLookupRow>(
            r#"
            SELECT
                v.node_id as node_id,
                vds.attached_vm_id as vm_id,
                v.capacity_bytes as size_bytes,
                v.storage_class as storage_class,
                v.volume_kind as volume_kind,
                v.image_type as image_type,
                v.migratable as migratable,
                v.export_ref as export_ref,
                v.max_bytes_per_sec as max_bytes_per_sec,
                v.max_iops as max_iops,
                v.max_bytes_burst as max_bytes_burst,
                v.max_iops_burst as max_iops_burst,
                v.owner_id as owner_id,
                vds.desired_generation as desired_generation,
                vds.resize_to_bytes as resize_to_bytes,
                vds.resize_operation_id as resize_operation_id,
                av.vm_id as attached_vm_present,
                avds.desired_power_state as attached_desired_power_state,
                avos.observed_power_state as attached_observed_power_state
            FROM volumes v
            JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
            LEFT JOIN live_vms av ON av.vm_id = vds.attached_vm_id
            LEFT JOIN vm_desired_state avds ON avds.vm_id = vds.attached_vm_id
            LEFT JOIN vm_observed_state avos ON avos.vm_id = vds.attached_vm_id
            WHERE v.volume_id = ?
            "#,
        )
        .bind(&volume_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up volume: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("volume {} not found", volume_id)))?;

        let meta = Some(self.build_meta(row.node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .snapshot_volume(
                proto::SnapshotVolumeRequest {
                    meta,
                    node_id: row.node_id.clone(),
                    volume_id: volume_id.clone(),
                    snapshot_name,
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVolumeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            volume_id,
            summary: result.human_summary,
        })
    }

    async fn restore_volume_snapshot_inner(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: Option<u64>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        if let Some(expected) = expected_generation {
            if i64::try_from(expected).is_err() {
                return Err(BffError::BadRequest(format!(
                    "expected_generation {expected} must fit in a signed 64-bit integer"
                )));
            }
        }
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let row = sqlx::query_as::<_, VolumeLookupRow>(
            r#"
            SELECT
                v.node_id as node_id,
                vds.attached_vm_id as vm_id,
                v.capacity_bytes as size_bytes,
                v.storage_class as storage_class,
                v.volume_kind as volume_kind,
                v.image_type as image_type,
                v.migratable as migratable,
                v.export_ref as export_ref,
                v.max_bytes_per_sec as max_bytes_per_sec,
                v.max_iops as max_iops,
                v.max_bytes_burst as max_bytes_burst,
                v.max_iops_burst as max_iops_burst,
                v.owner_id as owner_id,
                vds.desired_generation as desired_generation,
                vds.resize_to_bytes as resize_to_bytes,
                vds.resize_operation_id as resize_operation_id,
                av.vm_id as attached_vm_present,
                avds.desired_power_state as attached_desired_power_state,
                avos.observed_power_state as attached_observed_power_state
            FROM volumes v
            JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
            LEFT JOIN live_vms av ON av.vm_id = vds.attached_vm_id
            LEFT JOIN vm_desired_state avds ON avds.vm_id = vds.attached_vm_id
            LEFT JOIN vm_observed_state avos ON avos.vm_id = vds.attached_vm_id
            WHERE v.volume_id = ?
            "#,
        )
        .bind(&volume_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up volume: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("volume {} not found", volume_id)))?;

        let meta = Some(self.build_meta(row.node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .restore_volume(
                proto::RestoreVolumeRequest {
                    meta,
                    node_id: row.node_id.clone(),
                    volume_id: volume_id.clone(),
                    snapshot_name,
                    expected_generation: expected_generation.unwrap_or(0),
                    // Durable provenance is resolved by the lifecycle from
                    // the volume/node rows; caller-supplied values would be
                    // an authority claim and are deliberately not trusted.
                    backend_class: String::new(),
                    volume_spec_json: Vec::new(),
                    owner_id: String::new(),
                    volume_kind: String::new(),
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVolumeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            volume_id,
            summary: result.human_summary,
        })
    }

    async fn delete_volume_snapshot_inner(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: u64,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let row = sqlx::query_as::<_, VolumeLookupRow>(
            r#"
            SELECT
                v.node_id as node_id,
                vds.attached_vm_id as vm_id,
                v.capacity_bytes as size_bytes,
                v.storage_class as storage_class,
                v.volume_kind as volume_kind,
                v.image_type as image_type,
                v.migratable as migratable,
                v.export_ref as export_ref,
                v.max_bytes_per_sec as max_bytes_per_sec,
                v.max_iops as max_iops,
                v.max_bytes_burst as max_bytes_burst,
                v.max_iops_burst as max_iops_burst,
                v.owner_id as owner_id,
                vds.desired_generation as desired_generation,
                vds.resize_to_bytes as resize_to_bytes,
                vds.resize_operation_id as resize_operation_id,
                av.vm_id as attached_vm_present,
                avds.desired_power_state as attached_desired_power_state,
                avos.observed_power_state as attached_observed_power_state
            FROM volumes v
            JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
            LEFT JOIN live_vms av ON av.vm_id = vds.attached_vm_id
            LEFT JOIN vm_desired_state avds ON avds.vm_id = vds.attached_vm_id
            LEFT JOIN vm_observed_state avos ON avos.vm_id = vds.attached_vm_id
            WHERE v.volume_id = ?
            "#,
        )
        .bind(&volume_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up volume: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("volume {} not found", volume_id)))?;

        let meta = Some(self.build_meta(row.node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .delete_volume_snapshot(
                proto::DeleteVolumeSnapshotRequest {
                    meta,
                    node_id: row.node_id.clone(),
                    volume_id: volume_id.clone(),
                    snapshot_name,
                    expected_generation,
                    // Durable provenance is resolved by the lifecycle from
                    // the volume/node rows; caller-supplied values would be
                    // an authority claim and are deliberately not trusted.
                    backend_class: String::new(),
                    volume_spec_json: Vec::new(),
                    owner_id: String::new(),
                    volume_kind: String::new(),
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVolumeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            volume_id,
            summary: result.human_summary,
        })
    }

    async fn clone_volume_inner(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let row = sqlx::query_as::<_, VolumeLookupRow>(
            r#"
            SELECT
                v.node_id as node_id,
                vds.attached_vm_id as vm_id,
                v.capacity_bytes as size_bytes,
                v.storage_class as storage_class,
                v.volume_kind as volume_kind,
                v.image_type as image_type,
                v.migratable as migratable,
                v.export_ref as export_ref,
                v.max_bytes_per_sec as max_bytes_per_sec,
                v.max_iops as max_iops,
                v.max_bytes_burst as max_bytes_burst,
                v.max_iops_burst as max_iops_burst,
                v.owner_id as owner_id,
                vds.desired_generation as desired_generation,
                vds.resize_to_bytes as resize_to_bytes,
                vds.resize_operation_id as resize_operation_id,
                av.vm_id as attached_vm_present,
                avds.desired_power_state as attached_desired_power_state,
                avos.observed_power_state as attached_observed_power_state
            FROM volumes v
            JOIN volume_desired_state vds ON v.volume_id = vds.volume_id
            LEFT JOIN live_vms av ON av.vm_id = vds.attached_vm_id
            LEFT JOIN vm_desired_state avds ON avds.vm_id = vds.attached_vm_id
            LEFT JOIN vm_observed_state avos ON avos.vm_id = vds.attached_vm_id
            WHERE v.volume_id = ?
            "#,
        )
        .bind(&source_volume_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up volume: {}", e)))?
        .ok_or_else(|| BffError::NotFound(format!("volume {} not found", source_volume_id)))?;

        let meta = Some(self.build_meta(row.node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .clone_volume(
                proto::CloneVolumeRequest {
                    meta,
                    node_id: row.node_id.clone(),
                    source_volume_id: source_volume_id.clone(),
                    target_volume_id: target_volume_id.clone(),
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVolumeResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            volume_id: target_volume_id,
            summary: result.human_summary,
        })
    }

    async fn reclaim_clone_target_inner(
        &self,
        volume_id: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff::mutations::ReclaimCloneTargetResponse, BffError> {
        // Pre-mint the reclaim journal operation id *before* building the
        // outbox insert so the mutation transaction can enqueue an audit row
        // already carrying the same join key as the durable operation. Clear
        // it again on any refusal so the middleware's direct row for a
        // non-mutating refusal names no operation that was never minted.
        let pre_minted_operation_id = format!("op-reclaim-{}", uuid::Uuid::new_v4());
        if let Some(ticket) = audit {
            ticket.set_operation_id(&pre_minted_operation_id);
        }
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let report = match self
            .lifecycle_service
            .reclaim_clone_target(&volume_id, &requested_by, coupling.as_ref())
            .await
        {
            Ok(report) => report,
            Err(e) => {
                if let Some(ticket) = audit {
                    ticket.set_operation_id("");
                }
                return Err(match e {
                    ControlPlaneServiceError::NotFound(msg) => BffError::NotFound(msg),
                    ControlPlaneServiceError::InvalidArgument(msg) => BffError::BadRequest(msg),
                    ControlPlaneServiceError::Conflict(msg) => BffError::Conflict(msg),
                    ControlPlaneServiceError::NodeUnavailable(msg) => BffError::ClusterApi {
                        status: 503,
                        code: "NODE_UNAVAILABLE".to_string(),
                        message: msg,
                    },
                    other => BffError::Internal(other.to_string()),
                });
            }
        };
        Ok(chv_webui_bff::mutations::ReclaimCloneTargetResponse {
            summary: format!(
                "Reclaimed retained clone target {volume_id} after a clean artifact probe \
                 (node {}, locator {}, exists=false, part_in_flight=false)",
                report.node_id, report.locator
            ),
            volume_id: report.volume_id,
            node_id: report.node_id,
            backend_class: report.backend_class,
            locator: report.locator,
            exists: report.exists,
            part_in_flight: report.part_in_flight,
            size_bytes: report.size_bytes,
            reclaim_operation_id: report.reclaim_operation_id,
        })
    }

    async fn snapshot_vm_inner(
        &self,
        vm_id: String,
        destination: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let node_id =
            // #792: a succeeded-delete tombstone is not mutable.
            sqlx::query_scalar::<_, Option<String>>("SELECT node_id FROM live_vms WHERE vm_id = ?")
                .bind(&vm_id)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| BffError::Internal(format!("failed to look up vm: {}", e)))?
                .ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))?;

        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .snapshot_vm(
                proto::SnapshotVmRequest {
                    meta,
                    node_id: node_id.clone(),
                    vm_id: vm_id.clone(),
                    destination,
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVmResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            vm_id,
            summary: result.human_summary,
        })
    }

    async fn restore_snapshot_inner(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        restore_options
            .validate()
            .map_err(|error| BffError::BadRequest(format!("invalid restore options: {error}")))?;
        if let Some(expected) = expected_generation {
            if i64::try_from(expected).is_err() {
                return Err(BffError::BadRequest(format!(
                    "expected_generation {expected} must fit in a signed 64-bit integer"
                )));
            }
        }
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let node_id =
            // #792: a succeeded-delete tombstone is not mutable.
            sqlx::query_scalar::<_, Option<String>>("SELECT node_id FROM live_vms WHERE vm_id = ?")
                .bind(&vm_id)
                .fetch_one(&self.pool)
                .await
                .map_err(|e| BffError::Internal(format!("failed to look up vm: {}", e)))?
                .ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))?;

        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let memory_restore_mode = match restore_options.memory_restore_mode {
            None => proto::MemoryRestoreMode::Unspecified as i32,
            Some(chv_common::restore_options::MemoryRestoreMode::Copy) => {
                proto::MemoryRestoreMode::Copy as i32
            }
            Some(chv_common::restore_options::MemoryRestoreMode::OnDemand) => {
                proto::MemoryRestoreMode::Ondemand as i32
            }
        };
        let ack = self
            .lifecycle_service
            .restore_snapshot(
                proto::RestoreSnapshotRequest {
                    meta,
                    node_id: node_id.clone(),
                    vm_id: vm_id.clone(),
                    source,
                    expected_generation: expected_generation.unwrap_or(0),
                    prefault: restore_options.prefault,
                    memory_restore_mode,
                },
                coupling.as_ref(),
            )
            .await;

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVmResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            vm_id,
            summary: result.human_summary,
        })
    }

    fn validate_nic_attachment_request(
        request: &VmNicAttachmentRequest,
        require_network: bool,
    ) -> Result<ValidatedNicAttachmentRequest, BffError> {
        let vm_id = request.vm_id.trim().to_string();
        if !chv_common::is_safe_id(&vm_id) {
            return Err(BffError::BadRequest(
                "vm_id must be a safe ASCII identifier".into(),
            ));
        }
        let attachment_id = request.attachment_id.trim().to_string();
        if !chv_common::is_safe_id(&attachment_id) {
            return Err(BffError::BadRequest(
                "attachment_id must be a safe ASCII identifier".into(),
            ));
        }
        let network_id = match request.network_id.as_deref().map(str::trim) {
            Some("") | None if require_network => {
                return Err(BffError::BadRequest(
                    "network_id is required for this network attachment operation".into(),
                ))
            }
            Some("") | None => None,
            Some(network_id) if !chv_common::is_safe_id(network_id) => {
                return Err(BffError::BadRequest(
                    "network_id must be a safe ASCII identifier".into(),
                ))
            }
            Some(network_id) => Some(network_id.to_string()),
        };
        if request.online {
            let network_id = network_id.as_deref().ok_or_else(|| {
                BffError::BadRequest("network_id is required for online NIC attach".into())
            })?;
            let legacy_id = format!("{vm_id}-{network_id}");
            if attachment_id == vm_id || attachment_id == network_id || attachment_id == legacy_id {
                return Err(BffError::BadRequest(
                    "online NIC attach requires an explicit attachment_id not derived from \
                     vm/network identity"
                        .into(),
                ));
            }
        }
        let mac_address = match request.mac_address.as_deref() {
            Some("") | None if require_network => {
                return Err(BffError::BadRequest(
                    "mac_address is required for this network attachment operation".into(),
                ))
            }
            Some("") | None => None,
            Some(mac_address) if request.online => Some({
                cellhv_core_types::require_canonical_mac_address(mac_address, "mac_address")
                    .map_err(|error| BffError::BadRequest(error.to_string()))?;
                mac_address.to_string()
            }),
            Some(mac_address) => Some(
                cellhv_core_types::canonical_mac_address(mac_address, "mac_address")
                    .map_err(|error| BffError::BadRequest(error.to_string()))?,
            ),
        };
        let addressing = match request.addressing.as_ref() {
            Some(addressing) => {
                let ip_address = addressing.ip_address.trim().to_string();
                if ip_address.is_empty() {
                    return Err(BffError::BadRequest(
                        "addressing.ip_address is required for this network attachment operation"
                            .into(),
                    ));
                }
                let cidr = addressing.cidr.trim().to_string();
                let gateway = addressing.gateway.trim().to_string();
                chv_common::validate_ipv4_addressing(&ip_address, &cidr, &gateway).map_err(
                    |reason| {
                        BffError::BadRequest(format!(
                            "addressing is invalid for this network attachment operation: {reason}"
                        ))
                    },
                )?;
                Some(cellhv_core_types::NicAddressing {
                    ip_address,
                    cidr,
                    gateway,
                })
            }
            None if require_network => {
                return Err(BffError::BadRequest(
                    "addressing with a non-empty ip_address is required for this network attachment operation"
                        .into(),
                ))
            }
            None => None,
        };
        if require_network && mac_address.is_none() {
            return Err(BffError::BadRequest(
                "mac_address is required for this network attachment operation".into(),
            ));
        }
        Ok((vm_id, attachment_id, network_id, mac_address, addressing))
    }

    async fn lookup_live_vm_node(&self, vm_id: &str) -> Result<String, BffError> {
        let node_id = sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(vm_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up vm: {}", e)))?
        .flatten();
        node_id.ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))
    }

    fn nic_attachment_spec(
        attachment_id: &str,
        network_id: &str,
        mac_address: Option<String>,
        addressing: Option<cellhv_core_types::NicAddressing>,
    ) -> proto::NetworkAttachmentSpec {
        proto::NetworkAttachmentSpec {
            attachment_id: attachment_id.to_string(),
            network_ref: network_id.to_string(),
            mac_address,
            addressing: addressing.map(|addressing| proto::NicAddressingSpec {
                ip_address: addressing.ip_address,
                cidr: addressing.cidr,
                gateway: addressing.gateway,
            }),
            firewall_policy_json: None,
            l2: None,
        }
    }

    fn nic_mutation_response(
        ack: Result<proto::AckResponse, ControlPlaneServiceError>,
        vm_id: String,
    ) -> Result<MutateVmResponse, BffError> {
        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;
        Ok(MutateVmResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            vm_id,
            summary: result.human_summary,
        })
    }

    async fn attach_vm_nic_inner(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let online = request.online;
        let (vm_id, attachment_id, network_id, mac_address, addressing) =
            Self::validate_nic_attachment_request(&request, true)?;
        if online && !self.online_nic_attach_enabled {
            return Err(BffError::ClusterApi {
                status: 501,
                code: "FEATURE_UNAVAILABLE".to_string(),
                message: "online-nic-attach capability is disabled and not advertised on this \
                          control plane; refusing online NIC attach before journaling"
                    .to_string(),
            });
        }
        let network_id = network_id.ok_or_else(|| {
            BffError::BadRequest("network_id is required for network attach".into())
        })?;
        let node_id = self.lookup_live_vm_node(&vm_id).await?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .attach_network(
                proto::AttachNetworkRequest {
                    meta,
                    node_id,
                    vm_id: vm_id.clone(),
                    attachment: Some(Self::nic_attachment_spec(
                        &attachment_id,
                        &network_id,
                        mac_address,
                        addressing,
                    )),
                    online,
                },
                coupling.as_ref(),
            )
            .await;
        Self::nic_mutation_response(ack, vm_id)
    }

    async fn detach_vm_nic_inner(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if request.online {
            return Err(BffError::BadRequest(
                "online NIC detach is not supported; detach remains stopped-only".into(),
            ));
        }
        let (vm_id, attachment_id, _, _, _) =
            Self::validate_nic_attachment_request(&request, false)?;
        let node_id = self.lookup_live_vm_node(&vm_id).await?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .detach_network(
                proto::DetachNetworkRequest {
                    meta,
                    node_id,
                    vm_id: vm_id.clone(),
                    attachment_id,
                },
                coupling.as_ref(),
            )
            .await;
        Self::nic_mutation_response(ack, vm_id)
    }

    async fn replace_vm_nic_inner(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if request.online {
            return Err(BffError::BadRequest(
                "online NIC replace is not supported; replace remains stopped-only".into(),
            ));
        }
        let (vm_id, attachment_id, network_id, mac_address, addressing) =
            Self::validate_nic_attachment_request(&request, true)?;
        let network_id = network_id.ok_or_else(|| {
            BffError::BadRequest("network_id is required for network replace".into())
        })?;
        let node_id = self.lookup_live_vm_node(&vm_id).await?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        let ack = self
            .lifecycle_service
            .replace_network_attachment(
                proto::ReplaceNetworkAttachmentRequest {
                    meta,
                    node_id,
                    vm_id: vm_id.clone(),
                    attachment_id: attachment_id.clone(),
                    attachment: Some(Self::nic_attachment_spec(
                        &attachment_id,
                        &network_id,
                        mac_address,
                        addressing,
                    )),
                },
                coupling.as_ref(),
            )
            .await;
        Self::nic_mutation_response(ack, vm_id)
    }

    fn validate_iso_media_expected_generation(
        expected_generation: Option<u64>,
    ) -> Result<(), BffError> {
        if let Some(expected) = expected_generation {
            if expected == 0 || i64::try_from(expected).is_err() {
                return Err(BffError::BadRequest(format!(
                    "expected_generation {expected} must be a positive signed 64-bit integer"
                )));
            }
        }
        Ok(())
    }

    fn validate_optional_operation_id(operation_id: Option<&str>) -> Result<(), BffError> {
        if let Some(operation_id) = operation_id {
            if !chv_common::is_safe_id(operation_id) {
                return Err(BffError::BadRequest(
                    "operation_id must be a safe ASCII identifier".into(),
                ));
            }
        }
        Ok(())
    }

    async fn build_media_boot_meta(
        &self,
        node_id: String,
        requested_by: String,
        operation_id: Option<String>,
    ) -> Result<proto::RequestMeta, BffError> {
        // #1213: `meta.desired_state_version` stays `auto` so the control
        // plane allocates the operation/dispatch generation from the durable
        // monotonic sequence. The caller-observed VM generation travels in the
        // additive `expected_generation` request field instead; overloading
        // the dispatch generation with it made media operations stale after
        // ordinary storage operations journaled higher generations.
        let mut meta = self.build_meta(node_id, requested_by).await?;
        if let Some(operation_id) = operation_id {
            meta.operation_id = operation_id;
        }
        Ok(meta)
    }

    async fn attach_iso_media_inner(
        &self,
        request: VmIsoMediaAttachRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let vm_id = request.vm_id.trim().to_string();
        if !chv_common::is_safe_id(&vm_id) {
            return Err(BffError::BadRequest(
                "vm_id must be a safe identifier".into(),
            ));
        }
        let attachment_id = request.attachment_id.trim().to_string();
        if !chv_common::is_safe_id(&attachment_id) {
            return Err(BffError::BadRequest(
                "attachment_id must be a safe identifier".into(),
            ));
        }
        cellhv_core_types::validate_iso_media_source_path(&request.source_path, "source_path")
            .map_err(|error| BffError::BadRequest(error.to_string()))?;
        Self::validate_iso_media_expected_generation(request.expected_generation)?;
        Self::validate_optional_operation_id(request.operation_id.as_deref())?;
        let expected_generation = request.expected_generation.unwrap_or(0);
        let node_id = self.lookup_live_vm_node(&vm_id).await?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(
            self.build_media_boot_meta(node_id.clone(), requested_by, request.operation_id)
                .await?,
        );
        let ack = self
            .lifecycle_service
            .attach_iso_media(
                proto::AttachIsoMediaRequest {
                    meta,
                    node_id,
                    vm_id: vm_id.clone(),
                    attachment: Some(proto::IsoMediaAttachmentSpec {
                        attachment_id,
                        source_path: request.source_path,
                    }),
                    expected_generation,
                },
                coupling.as_ref(),
            )
            .await;
        Self::nic_mutation_response(ack, vm_id)
    }

    async fn detach_iso_media_inner(
        &self,
        request: VmIsoMediaDetachRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let vm_id = request.vm_id.trim().to_string();
        if !chv_common::is_safe_id(&vm_id) {
            return Err(BffError::BadRequest(
                "vm_id must be a safe identifier".into(),
            ));
        }
        let attachment_id = request.attachment_id.trim().to_string();
        if !chv_common::is_safe_id(&attachment_id) {
            return Err(BffError::BadRequest(
                "attachment_id must be a safe identifier".into(),
            ));
        }
        Self::validate_iso_media_expected_generation(request.expected_generation)?;
        Self::validate_optional_operation_id(request.operation_id.as_deref())?;
        let expected_generation = request.expected_generation.unwrap_or(0);
        let node_id = self.lookup_live_vm_node(&vm_id).await?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(
            self.build_media_boot_meta(node_id.clone(), requested_by, request.operation_id)
                .await?,
        );
        let ack = self
            .lifecycle_service
            .detach_iso_media(
                proto::DetachIsoMediaRequest {
                    meta,
                    node_id,
                    vm_id: vm_id.clone(),
                    attachment_id,
                    expected_generation,
                },
                coupling.as_ref(),
            )
            .await;
        Self::nic_mutation_response(ack, vm_id)
    }

    async fn update_boot_order_inner(
        &self,
        request: VmBootOrderRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let vm_id = request.vm_id.trim().to_string();
        if !chv_common::is_safe_id(&vm_id) {
            return Err(BffError::BadRequest(
                "vm_id must be a safe identifier".into(),
            ));
        }
        let encoded_len = serde_json::to_string(&request.ordered_attachment_ids)
            .map(|encoded| encoded.len())
            .unwrap_or(usize::MAX);
        if encoded_len > 65536 {
            return Err(BffError::BadRequest(
                "ordered_attachment_ids exceeds the bounded boot-order payload".into(),
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for id in &request.ordered_attachment_ids {
            if !chv_common::is_safe_id(id) {
                return Err(BffError::BadRequest(format!(
                    "boot-order attachment id '{id}' must be a safe identifier"
                )));
            }
            if !seen.insert(id.as_str()) {
                return Err(BffError::BadRequest(format!(
                    "duplicate boot-order attachment id '{id}'"
                )));
            }
        }
        Self::validate_iso_media_expected_generation(request.expected_generation)?;
        Self::validate_optional_operation_id(request.operation_id.as_deref())?;
        let expected_generation = request.expected_generation.unwrap_or(0);
        let node_id = self.lookup_live_vm_node(&vm_id).await?;
        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let meta = Some(
            self.build_media_boot_meta(node_id.clone(), requested_by, request.operation_id)
                .await?,
        );
        let ack = self
            .lifecycle_service
            .update_boot_order(
                proto::UpdateBootOrderRequest {
                    meta,
                    node_id,
                    vm_id: vm_id.clone(),
                    ordered_attachment_ids: request.ordered_attachment_ids,
                    expected_generation,
                },
                coupling.as_ref(),
            )
            .await;
        Self::nic_mutation_response(ack, vm_id)
    }
}

impl ControlPlaneMutationService {
    /// In-process VM mutation seam with an optional caller-supplied
    /// idempotency key for the journal-only `"nmi"` action.
    ///
    /// NMI does not advance the desired generation, so an empty operation id
    /// would collide on the same per-generation auto key across distinct NMI
    /// invocations. A caller-supplied id must be a safe id and is reused only
    /// for an exact retry; when absent, a fresh `nmi-<resource-id>` key is
    /// minted per request. Other actions reject an operation id here and keep
    /// the trait's empty-id behavior byte-identical.
    pub async fn mutate_vm_with_audit_and_operation_id(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        operation_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let nmi_operation_id = if action == "nmi" {
            Some(match operation_id {
                Some(raw) => {
                    chv_common::validate_safe_id(&raw).map_err(|reason| {
                        BffError::BadRequest(format!("invalid operation_id: {reason}"))
                    })?;
                    raw
                }
                None => format!("nmi-{}", chv_common::gen_resource_id()),
            })
        } else {
            if operation_id.is_some() {
                return Err(BffError::BadRequest(
                    "operation_id is only supported for the nmi action".into(),
                ));
            }
            None
        };
        // Look up the VM's node_id. `vms.node_id` is the last recorded
        // placement; fall back to the desired target so a VM whose vms row
        // was cleared still resolves to the node that owns it (E02 cleanup
        // for a retained VM depends on this).
        let node_id = sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(&vm_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up vm: {}", e)))?
        .flatten()
        // #792: a succeeded-delete tombstone is not mutable.
        .ok_or_else(|| BffError::NotFound(format!("vm {} not found", vm_id)))?;

        let mut meta = Some(self.build_meta(node_id.clone(), requested_by).await?);
        if let Some(operation_id) = nmi_operation_id {
            if let Some(meta) = meta.as_mut() {
                meta.operation_id = operation_id;
            }
        }

        // #706: the intent-writing actions below (start/stop/poweroff/
        // restart/pause/resume/delete) commit this request's pre-minted
        // outbox row inside the power-state intent transaction in the
        // control-plane store. Built once here so every adopted arm shares
        // one outbox_id/audit_id, and so the committed flag the middleware's
        // check-or-insert reads is the one the lifecycle service flips.
        // `insert` is bound for the whole call so the coupling can borrow it.
        let insert = audit.map(|ticket| ticket.outbox_insert());
        let coupling = match (audit, insert.as_ref()) {
            (Some(ticket), Some(insert)) => Some(crate::audit_coupling::AdoptedAudit::new(
                insert,
                ticket.committed_flag(),
            )),
            _ => None,
        };

        let ack = match action.as_str() {
            "start" => {
                self.lifecycle_service
                    .start_vm(
                        proto::StartVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "stop" => {
                self.lifecycle_service
                    .stop_vm(
                        proto::StopVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                            force,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "poweroff" => {
                self.lifecycle_service
                    .stop_vm(
                        proto::StopVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                            force: true,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "restart" => {
                self.lifecycle_service
                    .reboot_vm(
                        proto::RebootVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                            force,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "delete" => {
                self.lifecycle_service
                    .delete_vm(
                        proto::DeleteVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                            force,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "pause" => {
                self.lifecycle_service
                    .pause_vm(
                        proto::PauseVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "resume" => {
                self.lifecycle_service
                    .resume_vm(
                        proto::ResumeVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "nmi" => {
                self.lifecycle_service
                    .inject_nmi_vm(
                        proto::InjectNmiVmRequest {
                            meta,
                            node_id: node_id.clone(),
                            vm_id: vm_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            _ => return Err(BffError::BadRequest(format!("invalid action: {}", action))),
        };

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateVmResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            vm_id,
            summary: result.human_summary,
        })
    }
}

/// #1208: map an image relay error to the BFF error contract. Old-node
/// UNIMPLEMENTED/unsupported maps to HTTP 501 FEATURE_UNAVAILABLE; typed
/// ClusterApi refusals keep their status/code verbatim.
fn map_image_service_error(error: ControlPlaneServiceError) -> BffError {
    match error {
        ControlPlaneServiceError::NotFound(msg) => BffError::NotFound(msg),
        ControlPlaneServiceError::InvalidArgument(msg) => BffError::BadRequest(msg),
        ControlPlaneServiceError::Unauthorized(msg) => BffError::Unauthorized(msg),
        ControlPlaneServiceError::PermissionDenied(msg) => BffError::Forbidden(msg),
        ControlPlaneServiceError::Conflict(msg) => BffError::Conflict(msg),
        ControlPlaneServiceError::FailedPrecondition(msg) => BffError::Conflict(msg),
        ControlPlaneServiceError::StaleGeneration { expected, received } => BffError::Conflict(
            format!("stale generation: expected {expected}, received {received}"),
        ),
        ControlPlaneServiceError::NodeUnavailable(msg) => BffError::ClusterApi {
            status: 503,
            code: "NODE_UNAVAILABLE".to_string(),
            message: msg,
        },
        ControlPlaneServiceError::LeaseRefused { message, .. } => BffError::Conflict(message),
        ControlPlaneServiceError::Unsupported(msg) => BffError::ClusterApi {
            status: 501,
            code: "FEATURE_UNAVAILABLE".to_string(),
            message: if msg.trim().is_empty() {
                "image upload/delete is not available on this control plane".to_string()
            } else {
                msg
            },
        },
        ControlPlaneServiceError::ClusterApi {
            status,
            code,
            message,
        } => BffError::ClusterApi {
            status,
            code,
            message,
        },
        other => BffError::Internal(other.to_string()),
    }
}

#[async_trait]
impl MutationService for ControlPlaneMutationService {
    async fn upload_image(
        &self,
        spec: chv_webui_bff::mutations::ImageUploadSpec,
        chunks: tokio::sync::mpsc::Receiver<
            Result<chv_webui_bff::mutations::ImageUploadChunk, String>,
        >,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff::mutations::ImageUploadResult, BffError> {
        // The BFF validates shapes before dispatch; repeat the hard cap here
        // so alternate callers cannot bypass the 100 GiB per-request bound.
        if spec.expected_size_bytes == 0 || spec.expected_size_bytes > 100 * 1024 * 1024 * 1024 {
            return Err(BffError::BadRequest(
                "expected_size_bytes must be between 1 and 100 GiB".to_string(),
            ));
        }
        if spec.format != "qcow2" {
            return Err(BffError::BadRequest(
                "only format 'qcow2' is supported for streamed image upload".to_string(),
            ));
        }
        if spec.image_id.is_empty()
            || !chv_common::is_safe_id(&spec.image_id)
            || spec.image_id.contains('/')
            || spec.image_id.contains('\\')
            || spec.image_id.contains("..")
        {
            return Err(BffError::BadRequest(
                "image_id must be a single safe path component".to_string(),
            ));
        }
        let reservation = self
            .reserve_image_upload(&spec.operation_id, spec.expected_size_bytes)
            .await?;
        let result = match self
            .lifecycle_service
            .upload_image(spec.clone(), chunks)
            .await
            .map_err(map_image_service_error)
        {
            Ok(result) => result,
            Err(error) => {
                // Pre-result failure: dropping the armed reservation releases
                // the reserved bytes immediately.
                drop(reservation);
                return Err(error);
            }
        };
        if let Err(error) = Self::validate_image_upload_result(&spec, &result) {
            // Invalid result is not a success and the BFF will not commit a
            // row; release the reservation by dropping it armed.
            drop(reservation);
            return Err(error);
        }
        // Keep the reservation counted until the BFF commits its image row
        // (or confirms cleanup of the published artifact).
        reservation.disarm();
        Ok(result)
    }

    async fn release_image_upload(&self, operation_id: &str) -> Result<(), BffError> {
        if operation_id.is_empty() {
            return Err(BffError::BadRequest(
                "operation_id must not be empty".to_string(),
            ));
        }
        let _gate = self.image_budget_gate.lock().await;
        self.image_inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(operation_id);
        Ok(())
    }

    async fn delete_image(
        &self,
        spec: chv_webui_bff::mutations::ImageDeleteSpec,
        _audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff::mutations::ImageDeleteResult, BffError> {
        let result = self
            .lifecycle_service
            .delete_image(spec.clone())
            .await
            .map_err(map_image_service_error)?;
        Self::validate_image_delete_result(&spec, &result)?;
        Ok(result)
    }

    async fn mutate_vm(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.mutate_vm_with_audit_and_operation_id(vm_id, action, force, None, requested_by, audit)
            .await
    }

    async fn mutate_vm_with_audit_and_operation_id(
        &self,
        vm_id: String,
        action: String,
        force: bool,
        operation_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        ControlPlaneMutationService::mutate_vm_with_audit_and_operation_id(
            self,
            vm_id,
            action,
            force,
            operation_id,
            requested_by,
            audit,
        )
        .await
    }

    async fn set_vm_balloon_target(
        &self,
        vm_id: String,
        balloon_size_bytes: u64,
        operation_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        if let Some(raw) = operation_id.as_deref() {
            chv_common::validate_safe_id(raw).map_err(|reason| {
                BffError::BadRequest(format!("invalid operation_id: {reason}"))
            })?;
        }
        if balloon_size_bytes > i64::MAX as u64 {
            return Err(BffError::BadRequest(
                "balloon_size_bytes exceeds the signed 64-bit integer bound".into(),
            ));
        }
        let exact_replay = match operation_id.as_deref() {
            Some(caller) => {
                balloon_target_replay_matches(&self.pool, caller, &vm_id, balloon_size_bytes)
                    .await?
            }
            None => false,
        };
        if !exact_replay {
            // Validate durable device presence and target bounds before any
            // operation journal or audit enqueue.
            let row: Option<BalloonDesiredStateRow> = sqlx::query_as(
                "SELECT vds.memory_bytes, vds.balloon_enabled, vds.balloon_size_bytes, \
                        vds.balloon_deflate_on_oom, vds.balloon_free_page_reporting, \
                        vds.desired_power_state, vos.observed_power_state \
                 FROM vm_desired_state vds \
                 LEFT JOIN vm_observed_state vos ON vos.vm_id = vds.vm_id \
                 WHERE vds.vm_id = ?",
            )
            .bind(&vm_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| {
                BffError::Internal(format!("failed to read balloon desired state: {e}"))
            })?;
            let Some((
                memory_bytes,
                enabled,
                current_size,
                deflate,
                reporting,
                desired_power_state,
                observed_power_state,
            )) = row
            else {
                return Err(BffError::NotFound(format!("vm {vm_id} not found")));
            };
            if enabled != Some(1) {
                return Err(BffError::Conflict(format!(
                    "vm {vm_id} has no configured virtio-balloon device; balloon target mutation is refused"
                )));
            }
            let Some(memory_bytes) = memory_bytes.filter(|memory| *memory > 0) else {
                return Err(BffError::Conflict(format!(
                    "vm {vm_id} has no positive configured memory; balloon target mutation is refused"
                )));
            };
            let (Some(current_size), Some(deflate), Some(reporting)) =
                (current_size, deflate, reporting)
            else {
                return Err(BffError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state: enabled device requires size/features"
                )));
            };
            let current_size = u64::try_from(current_size).map_err(|_| {
                BffError::Internal(format!(
                    "vm {vm_id} has incoherent persisted balloon state: negative balloon size"
                ))
            })?;
            let mut next = chv_common::balloon::BalloonConfig {
                enabled: true,
                size_bytes: current_size,
                deflate_on_oom: deflate != 0,
                free_page_reporting: reporting != 0,
            };
            next.validate_for_memory(memory_bytes as u64)
                .map_err(|reason| {
                    BffError::Internal(format!(
                        "vm {vm_id} has incoherent persisted balloon state: {reason}"
                    ))
                })?;
            next.size_bytes = balloon_size_bytes;
            next.validate_for_memory(memory_bytes as u64)
                .map_err(|reason| BffError::BadRequest(format!("invalid balloon: {reason}")))?;
            if let Err(refusal) = crate::lifecycle::check_balloon_target_vm_state(
                desired_power_state.as_deref(),
                observed_power_state.as_deref(),
            ) {
                return Err(BffError::ClusterApi {
                    status: refusal.status(),
                    code: refusal.code().to_string(),
                    message: refusal.message(&vm_id),
                });
            }
        }

        let node_id = sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT COALESCE(vds.target_node_id, v.node_id)
            FROM live_vms v
            LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
            WHERE v.vm_id = ?
            "#,
        )
        .bind(&vm_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up vm: {e}")))?
        .flatten()
        .ok_or_else(|| BffError::NotFound(format!("vm {vm_id} not found")))?;

        let mut insert = None;
        let coupling = build_coupling(audit, &mut insert);
        let mut meta = self.build_meta(node_id.clone(), requested_by).await?;
        if let Some(operation_id) = operation_id {
            meta.operation_id = operation_id;
        }
        let ack = self
            .lifecycle_service
            .resize_vm(
                proto::ResizeVmRequest {
                    meta: Some(meta),
                    node_id,
                    vm_id: vm_id.clone(),
                    desired_vcpus: None,
                    desired_memory_bytes: None,
                    desired_balloon_bytes: Some(balloon_size_bytes),
                    expected_generation: None,
                },
                coupling.as_ref(),
            )
            .await;
        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;
        Ok(MutateVmResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            vm_id,
            summary: result.human_summary,
        })
    }

    async fn migrate_vm(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError> {
        // Legacy/absent mode: no `mode` is carried, so the #656 gate and the
        // journaled correlation_id stay byte-identical to the pre-E09 path.
        self.migrate_vm_mode_aware(vm_id, target_node_id, pause_first, None, requested_by, None)
            .await
    }

    /// E09: the HTTP route's mode-aware entry point. `mode` is the wire
    /// spelling (`local_precopy` / `shared_storage_memory`); an absent or
    /// empty value is the legacy `None` carrier. Unknown spellings are
    /// refused here rather than silently downgraded to the legacy path.
    async fn migrate_vm_with_mode(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError> {
        let mode = match mode.as_deref().map(str::trim) {
            None | Some("") | Some("local_precopy") => None,
            Some("shared_storage_memory") => Some(proto::MigrationMode::SharedStorageMemory),
            Some(other) => {
                return Err(BffError::BadRequest(format!(
                    "unknown migration mode '{other}': expected local_precopy or \
                     shared_storage_memory"
                )))
            }
        };
        self.migrate_vm_mode_aware(vm_id, target_node_id, pause_first, mode, requested_by, None)
            .await
    }

    /// [`MutationService::migrate_vm_with_mode_and_audit`]: the mode-aware
    /// entry point with the request's audit-outbox ticket committed by the
    /// operation acceptance (#706).
    async fn migrate_vm_with_mode_and_audit(
        &self,
        vm_id: String,
        target_node_id: String,
        pause_first: bool,
        mode: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        let mode = match mode.as_deref().map(str::trim) {
            None | Some("") | Some("local_precopy") => None,
            Some("shared_storage_memory") => Some(proto::MigrationMode::SharedStorageMemory),
            Some(other) => {
                return Err(BffError::BadRequest(format!(
                    "unknown migration mode '{other}': expected local_precopy or \
                     shared_storage_memory"
                )))
            }
        };
        self.migrate_vm_mode_aware(
            vm_id,
            target_node_id,
            pause_first,
            mode,
            requested_by,
            audit,
        )
        .await
    }

    /// Issue #1247: mode-aware migration with optional advanced tuning.
    #[allow(clippy::too_many_arguments)]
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
    ) -> Result<MutateVmResponse, BffError> {
        let mode = match mode.as_deref().map(str::trim) {
            None | Some("") | Some("local_precopy") => None,
            Some("shared_storage_memory") => Some(proto::MigrationMode::SharedStorageMemory),
            Some(other) => {
                return Err(BffError::BadRequest(format!(
                    "unknown migration mode '{other}': expected local_precopy or \
                     shared_storage_memory"
                )))
            }
        };
        self.migrate_vm_mode_aware_with_tuning(
            vm_id,
            target_node_id,
            pause_first,
            mode,
            downtime_ms,
            timeout_s,
            requested_by,
            audit,
        )
        .await
    }

    async fn snapshot_vm(
        &self,
        vm_id: String,
        destination: String,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError> {
        self.snapshot_vm_inner(vm_id, destination, requested_by, None)
            .await
    }

    async fn snapshot_vm_with_audit(
        &self,
        vm_id: String,
        destination: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.snapshot_vm_inner(vm_id, destination, requested_by, audit)
            .await
    }

    async fn restore_snapshot(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        requested_by: String,
    ) -> Result<MutateVmResponse, BffError> {
        self.restore_snapshot_inner(
            vm_id,
            source,
            expected_generation,
            Default::default(),
            requested_by,
            None,
        )
        .await
    }

    async fn restore_snapshot_with_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.restore_snapshot_inner(
            vm_id,
            source,
            expected_generation,
            Default::default(),
            requested_by,
            audit,
        )
        .await
    }

    async fn restore_snapshot_with_options_and_audit(
        &self,
        vm_id: String,
        source: String,
        expected_generation: Option<u64>,
        restore_options: chv_common::restore_options::RestoreOptions,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.restore_snapshot_inner(
            vm_id,
            source,
            expected_generation,
            restore_options,
            requested_by,
            audit,
        )
        .await
    }

    async fn attach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.attach_vm_nic_inner(request, requested_by, audit).await
    }

    async fn detach_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.detach_vm_nic_inner(request, requested_by, audit).await
    }

    async fn replace_vm_nic(
        &self,
        request: VmNicAttachmentRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.replace_vm_nic_inner(request, requested_by, audit)
            .await
    }
    async fn attach_iso_media(
        &self,
        request: VmIsoMediaAttachRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.attach_iso_media_inner(request, requested_by, audit)
            .await
    }

    async fn detach_iso_media(
        &self,
        request: VmIsoMediaDetachRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.detach_iso_media_inner(request, requested_by, audit)
            .await
    }

    async fn update_boot_order(
        &self,
        request: VmBootOrderRequest,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVmResponse, BffError> {
        self.update_boot_order_inner(request, requested_by, audit)
            .await
    }

    async fn mutate_node(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.mutate_node_inner(node_id, action, requested_by, None)
            .await
    }

    async fn mutate_node_with_audit(
        &self,
        node_id: String,
        action: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.mutate_node_inner(node_id, action, requested_by, audit)
            .await
    }

    async fn remove_node(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        reason: String,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.remove_node_inner(node_id, allow_workload_stop, reason, requested_by, None)
            .await
    }

    async fn remove_node_with_audit(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        reason: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.remove_node_inner(node_id, allow_workload_stop, reason, requested_by, audit)
            .await
    }

    async fn drain_node(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.drain_node_inner(node_id, allow_workload_stop, requested_by, None)
            .await
    }

    async fn drain_node_with_audit(
        &self,
        node_id: String,
        allow_workload_stop: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.drain_node_inner(node_id, allow_workload_stop, requested_by, audit)
            .await
    }

    async fn enter_maintenance(
        &self,
        node_id: String,
        reason: String,
        force: bool,
        requested_by: String,
    ) -> Result<MutateNodeResponse, BffError> {
        self.enter_maintenance_inner(node_id, reason, force, requested_by, None)
            .await
    }

    async fn enter_maintenance_with_audit(
        &self,
        node_id: String,
        reason: String,
        force: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNodeResponse, BffError> {
        self.enter_maintenance_inner(node_id, reason, force, requested_by, audit)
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
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.mutate_volume_inner(
            volume_id,
            action,
            force,
            resize_bytes,
            expected_generation,
            vm_id,
            false,
            None,
            requested_by,
            None,
        )
        .await
    }

    async fn mutate_volume_with_audit(
        &self,
        volume_id: String,
        action: String,
        force: bool,
        resize_bytes: Option<u64>,
        expected_generation: Option<u64>,
        vm_id: Option<String>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.mutate_volume_inner(
            volume_id,
            action,
            force,
            resize_bytes,
            expected_generation,
            vm_id,
            false,
            None,
            requested_by,
            audit,
        )
        .await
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
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.mutate_volume_inner(
            volume_id,
            action,
            force,
            resize_bytes,
            expected_generation,
            vm_id,
            online,
            attachment_id,
            requested_by,
            audit,
        )
        .await
    }

    async fn snapshot_volume(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.snapshot_volume_inner(volume_id, snapshot_name, requested_by, None)
            .await
    }

    async fn snapshot_volume_with_audit(
        &self,
        volume_id: String,
        snapshot_name: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.snapshot_volume_inner(volume_id, snapshot_name, requested_by, audit)
            .await
    }

    async fn restore_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: Option<u64>,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.restore_volume_snapshot_inner(
            volume_id,
            snapshot_name,
            expected_generation,
            requested_by,
            None,
        )
        .await
    }

    async fn restore_volume_snapshot_with_audit(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: Option<u64>,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.restore_volume_snapshot_inner(
            volume_id,
            snapshot_name,
            expected_generation,
            requested_by,
            audit,
        )
        .await
    }

    async fn delete_volume_snapshot(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: u64,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.delete_volume_snapshot_inner(
            volume_id,
            snapshot_name,
            expected_generation,
            requested_by,
            None,
        )
        .await
    }

    async fn delete_volume_snapshot_with_audit(
        &self,
        volume_id: String,
        snapshot_name: String,
        expected_generation: u64,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.delete_volume_snapshot_inner(
            volume_id,
            snapshot_name,
            expected_generation,
            requested_by,
            audit,
        )
        .await
    }

    async fn clone_volume(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.clone_volume_inner(source_volume_id, target_volume_id, requested_by, None)
            .await
    }

    async fn clone_volume_with_audit(
        &self,
        source_volume_id: String,
        target_volume_id: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateVolumeResponse, BffError> {
        self.clone_volume_inner(source_volume_id, target_volume_id, requested_by, audit)
            .await
    }

    async fn reclaim_clone_target(
        &self,
        volume_id: String,
        requested_by: String,
    ) -> Result<chv_webui_bff::mutations::ReclaimCloneTargetResponse, BffError> {
        self.reclaim_clone_target_inner(volume_id, requested_by, None)
            .await
    }

    async fn reclaim_clone_target_with_audit(
        &self,
        volume_id: String,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<chv_webui_bff::mutations::ReclaimCloneTargetResponse, BffError> {
        self.reclaim_clone_target_inner(volume_id, requested_by, audit)
            .await
    }

    async fn migrate_volume(
        &self,
        volume_id: String,
        target_class: String,
        expected_generation: u64,
        export_ref: Option<String>,
        requested_by: String,
    ) -> Result<MutateVolumeResponse, BffError> {
        // E08 accept: preflight (detached, local raw, fresh writable export,
        // fully-allocated capacity) + journal + destination lease in the
        // control-plane service. This adapter is the operator-facing 409/501
        // carrier; the module owns the transaction and the contract codes.
        let accepted = crate::volume_migration::accept(
            &self.pool,
            crate::volume_migration::NewVolumeMigration {
                volume_id: volume_id.clone(),
                target_class: target_class.clone(),
                expected_generation,
                requested_by,
                export_ref,
            },
        )
        .await
        .map_err(map_volume_migration_error)?;

        Ok(MutateVolumeResponse {
            accepted: true,
            task_id: accepted.operation_id,
            volume_id,
            summary: format!(
                "volume migration to {target_class} accepted; the volume stays offline until the copy verifies and commits"
            ),
        })
    }

    async fn volume_migration_status(
        &self,
        volume_id: String,
        operation_id: Option<String>,
    ) -> Result<serde_json::Value, BffError> {
        let row = match operation_id {
            Some(operation_id) => {
                crate::volume_migration::load_for_operation(&self.pool, &operation_id)
                    .await
                    .map_err(map_volume_migration_error)?
                    .filter(|row| row.volume_id == volume_id)
                    .ok_or_else(|| {
                        BffError::NotFound(format!(
                    "volume {volume_id} has no migration record for operation {operation_id}"
                ))
                    })?
            }
            None => crate::volume_migration::latest_for_volume(&self.pool, &volume_id)
                .await
                .map_err(map_volume_migration_error)?
                .ok_or_else(|| {
                    BffError::NotFound(format!("volume {volume_id} has no migration record"))
                })?,
        };
        Ok(crate::volume_migration::status_json(&row))
    }

    async fn mutate_network(
        &self,
        network_id: String,
        action: String,
        force: bool,
        requested_by: String,
    ) -> Result<MutateNetworkResponse, BffError> {
        self.mutate_network_inner(network_id, action, force, requested_by, None)
            .await
    }

    async fn mutate_network_with_audit(
        &self,
        network_id: String,
        action: String,
        force: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNetworkResponse, BffError> {
        self.mutate_network_inner(network_id, action, force, requested_by, audit)
            .await
    }
}

impl ControlPlaneMutationService {
    async fn mutate_network_inner(
        &self,
        network_id: String,
        action: String,
        force: bool,
        requested_by: String,
        audit: Option<&chv_webui_bff::audit::AuditOutboxTicket>,
    ) -> Result<MutateNetworkResponse, BffError> {
        // #499: a tombstoned (deleted) network is NotFound here (the
        // NULL-safe DP9 predicate) — the mutation verbs (start/stop/
        // restart) must not reach a deleted network's lifecycle, and
        // the store's `set_network_status` guard backstops this
        // non-transactional read with a loud Conflict at the SQL level.
        // fetch_optional (not the historical fetch_one) so both a
        // missing and a tombstoned network take the clean 404 arm —
        // the old shape surfaced a missing network as a 500.
        let node_id = sqlx::query_scalar::<_, Option<String>>(
            r#"
            SELECT n.node_id FROM networks n
            LEFT JOIN network_desired_state nds ON nds.network_id = n.network_id
            WHERE n.network_id = ?
              AND (nds.desired_status IS NULL OR nds.desired_status != 'Deleting')
            "#,
        )
        .bind(&network_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| BffError::Internal(format!("failed to look up network: {}", e)))?
        .flatten()
        .ok_or_else(|| BffError::NotFound(format!("network {} not found", network_id)))?;

        let meta = Some(self.build_meta(node_id.clone(), requested_by).await?);

        let mut audit_insert = None;
        let coupling = build_coupling(audit, &mut audit_insert);
        let ack = match action.as_str() {
            "start" => {
                self.lifecycle_service
                    .start_network(
                        proto::StartNetworkRequest {
                            meta,
                            node_id: node_id.clone(),
                            network_id: network_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "stop" => {
                self.lifecycle_service
                    .stop_network(
                        proto::StopNetworkRequest {
                            meta,
                            node_id: node_id.clone(),
                            network_id: network_id.clone(),
                            force,
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            "restart" => {
                self.lifecycle_service
                    .restart_network(
                        proto::RestartNetworkRequest {
                            meta,
                            node_id: node_id.clone(),
                            network_id: network_id.clone(),
                        },
                        coupling.as_ref(),
                    )
                    .await
            }
            _ => return Err(BffError::BadRequest(format!("invalid action: {}", action))),
        };

        let ack = Self::map_ack(ack)?;
        let result = ack
            .result
            .ok_or_else(|| BffError::Internal("missing ack result".into()))?;

        Ok(MutateNetworkResponse {
            accepted: result.status == "OK",
            task_id: result.operation_id,
            network_id,
            summary: result.human_summary,
        })
    }
}

/// E08: map the contract's migration refusals onto the HTTP carrier and
/// preserve the greppable code. Statuses follow the E08 epic table:
/// `Precondition`/`LeaseRefused`/`StaleGeneration` → 409, capacity → 409,
/// `Unimplemented` → 501, missing volume → 404, malformed input → 400.
fn map_volume_migration_error(error: chv_errors::ChvError) -> BffError {
    use chv_errors::ChvError;
    match error {
        ChvError::NotFound { resource, id } => {
            BffError::NotFound(format!("{resource} {id} not found"))
        }
        ChvError::InvalidArgument { field, reason } => {
            BffError::BadRequest(format!("{field}: {reason}"))
        }
        ChvError::BadRequest { reason } => BffError::BadRequest(reason),
        ChvError::Precondition { code, reason } => BffError::ClusterApi {
            status: 409,
            code,
            message: reason,
        },
        ChvError::LeaseRefused {
            code,
            volume_id,
            message,
        } => BffError::ClusterApi {
            status: 409,
            code,
            message: format!("volume {volume_id}: {message}"),
        },
        ChvError::StaleGeneration {
            resource,
            id,
            expected,
            got,
        } => BffError::ClusterApi {
            status: 409,
            code: "STALE_GENERATION".into(),
            message: format!(
                "{resource} {id} generation changed: expected {expected}, caller sent {got}"
            ),
        },
        ChvError::StaleGenerationRefused { reason } => BffError::ClusterApi {
            status: 409,
            code: "STALE_GENERATION".into(),
            message: reason,
        },
        ChvError::ResourceExhausted { reason } => BffError::ClusterApi {
            status: 409,
            code: "NFS_CAPACITY_EXHAUSTED".into(),
            message: reason,
        },
        ChvError::Unimplemented { reason } => BffError::ClusterApi {
            status: 501,
            code: "VOLUME_MIGRATION_UNSUPPORTED".into(),
            message: reason,
        },
        other => BffError::Internal(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_client::volume_attach_spec_json;
    use axum::response::IntoResponse;

    /// #379 PR 2 (A8/A9 shared producer): the attach spec_json is
    /// `{"backend_class": …}` — and ONLY that key — when the volume
    /// carries a class. A NULL class emits `{}` (PR 3 correction,
    /// disclosed): PR 2 kept the pre-#379 empty bytes but also disclosed
    /// that they fail the agent's A4 JSON parse (EOF on empty input);
    /// with DP5 attach dispatch real, the NULL-class leg must reach the
    /// open, so it is now the empty JSON object — no keys, no
    /// materialized `"local"`, the agent's B5 defaults apply. (#533
    /// added the standalone locator key on top — pinned in
    /// `volume_attach_spec_json_shapes_the_standalone_carrier_locator`
    /// and here for the embedded legs it must not disturb.)
    #[test]
    fn volume_attach_spec_json_carries_only_the_class() {
        assert_eq!(
            volume_attach_spec_json("vol-a9", Some("lvm"), None, None, None),
            br#"{"backend_class":"lvm"}"#.to_vec(),
            "a class-carrying embedded volume produces exactly the backend_class key"
        );
        assert_eq!(
            volume_attach_spec_json("vol-a9", None, None, None, None),
            b"{}".to_vec(),
            "a NULL-class embedded volume emits the empty JSON object so the agent's A4 parse succeeds and takes the defaults"
        );
    }

    /// E07/E09: an `nfs` attach carries exactly the create carrier's `nfs`
    /// block (`mount_path`, `fsid`, `image_type`, `migratable`) plus the
    /// create path's O_DIRECT intent for a migratable volume (B2).
    #[test]
    fn volume_attach_spec_json_carries_the_nfs_block() {
        let nfs = crate::node_client::NfsSpec {
            mount_path: "/mnt/chv-shared".into(),
            fsid: "00000000000000ab".into(),
            image_type: "raw".into(),
            migratable: true,
        };
        assert_eq!(
            volume_attach_spec_json("vol-nfs", Some("nfs"), None, None, Some(&nfs)),
            br#"{"backend_class":"nfs","direct":true,"nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":true,"mount_path":"/mnt/chv-shared"}}"#.to_vec(),
            "a migratable nfs attach carries the export identity plus direct=true"
        );

        // A non-migratable volume keeps the pre-fix bytes: no `direct` key,
        // so the agent's buffered default applies and the payload is
        // byte-identical to the release that shipped the nfs block.
        let buffered = crate::node_client::NfsSpec {
            migratable: false,
            ..nfs
        };
        assert_eq!(
            volume_attach_spec_json("vol-nfs", Some("nfs"), None, None, Some(&buffered)),
            br#"{"backend_class":"nfs","nfs":{"fsid":"00000000000000ab","image_type":"raw","migratable":false,"mount_path":"/mnt/chv-shared"}}"#.to_vec(),
            "a non-migratable nfs attach must not materialize a direct key"
        );
    }

    /// Records every `AttachVolume` request and answers with the OK ack;
    /// every other lifecycle RPC is unreachable in these tests. Drives
    /// `ControlPlaneMutationService::mutate_volume` so the A9 leg is
    /// pinned at the same trait boundary production uses.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ImageUploadBehavior {
        Unsupported,
        Valid,
        WrongFormat,
        WrongSize,
        WrongSha,
        WrongPath,
        WrongImageId,
        Failure,
    }

    #[derive(Clone, Debug)]
    enum MediaBootCall {
        Attach(proto::AttachIsoMediaRequest),
        Detach(proto::DetachIsoMediaRequest),
        UpdateBootOrder(proto::UpdateBootOrderRequest),
    }

    struct RecordingLifecycle {
        attach_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::AttachVolumeRequest>>>,
        detach_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::DetachVolumeRequest>>>,
        attach_network_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::AttachNetworkRequest>>>,
        detach_network_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::DetachNetworkRequest>>>,
        replace_network_attachment_calls:
            std::sync::Arc<std::sync::Mutex<Vec<proto::ReplaceNetworkAttachmentRequest>>>,
        migrate_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::MigrateVmRequest>>>,
        resize_calls: std::sync::Arc<std::sync::Mutex<Vec<proto::ResizeVolumeRequest>>>,
        media_boot_calls: std::sync::Arc<std::sync::Mutex<Vec<MediaBootCall>>>,
        restore_snapshot_calls:
            std::sync::Arc<std::sync::Mutex<Vec<proto::RestoreSnapshotRequest>>>,
        /// When set, `restore_snapshot` returns this typed lifecycle error
        /// instead of an OK ack (drives map_ack typed-error tests).
        restore_snapshot_error: Option<String>,
        /// #1208: configurable upload result/error for CP adapter lifecycle
        /// tests; default keeps the trait's fail-closed Unsupported behavior.
        image_upload_behavior: ImageUploadBehavior,
    }

    fn ok_ack(operation_id: String) -> proto::AckResponse {
        proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id,
                status: "OK".to_string(),
                node_observed_generation: "1".to_string(),
                error_code: String::new(),
                human_summary: "attach volume accepted".to_string(),
                receiver_url: String::new(),
            }),
        }
    }

    #[tonic::async_trait]
    impl crate::lifecycle::LifecycleService for RecordingLifecycle {
        async fn create_vm(
            &self,
            _request: proto::CreateVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no create_vm in the A9 tests")
        }
        async fn start_vm(
            &self,
            _request: proto::StartVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no start_vm in the A9 tests")
        }
        async fn stop_vm(
            &self,
            _request: proto::StopVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no stop_vm in the A9 tests")
        }
        async fn reboot_vm(
            &self,
            _request: proto::RebootVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no reboot_vm in the A9 tests")
        }
        async fn delete_vm(
            &self,
            _request: proto::DeleteVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no delete_vm in the A9 tests")
        }
        async fn resize_vm(
            &self,
            _request: proto::ResizeVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no resize_vm in the A9 tests")
        }
        async fn attach_volume(
            &self,
            request: proto::AttachVolumeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.attach_calls.lock().unwrap().push(request);
            Ok(ok_ack(operation_id))
        }
        async fn detach_volume(
            &self,
            request: proto::DetachVolumeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.detach_calls.lock().unwrap().push(request);
            Ok(ok_ack(operation_id))
        }
        async fn resize_volume(
            &self,
            request: proto::ResizeVolumeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = format!(
                "ResizeVolume-recorded-{}",
                self.resize_calls.lock().unwrap().len()
            );
            self.resize_calls.lock().unwrap().push(request);
            Ok(ok_ack(operation_id))
        }
        async fn snapshot_volume(
            &self,
            _request: proto::SnapshotVolumeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no snapshot_volume in the A9 tests")
        }
        async fn restore_volume(
            &self,
            _request: proto::RestoreVolumeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no restore_volume in the A9 tests")
        }
        async fn delete_volume_snapshot(
            &self,
            _request: proto::DeleteVolumeSnapshotRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no delete_volume_snapshot in the A9 tests")
        }
        async fn clone_volume(
            &self,
            _request: proto::CloneVolumeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no clone_volume in the A9 tests")
        }
        async fn pause_node_scheduling(
            &self,
            _request: proto::PauseNodeSchedulingRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no pause_node_scheduling in the A9 tests")
        }
        async fn resume_node_scheduling(
            &self,
            _request: proto::ResumeNodeSchedulingRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no resume_node_scheduling in the A9 tests")
        }
        async fn drain_node(
            &self,
            _request: proto::DrainNodeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no drain_node in the A9 tests")
        }
        async fn enter_maintenance(
            &self,
            _request: proto::EnterMaintenanceRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no enter_maintenance in the A9 tests")
        }
        async fn exit_maintenance(
            &self,
            _request: proto::ExitMaintenanceRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no exit_maintenance in the A9 tests")
        }
        async fn remove_node(
            &self,
            _request: proto::RemoveNodeRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no remove_node in the A9 tests")
        }
        async fn pause_vm(
            &self,
            _request: proto::PauseVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no pause_vm in the A9 tests")
        }
        async fn resume_vm(
            &self,
            _request: proto::ResumeVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no resume_vm in the A9 tests")
        }
        async fn power_button_vm(
            &self,
            _request: proto::PowerButtonVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no power_button_vm in the A9 tests")
        }
        async fn inject_nmi_vm(
            &self,
            _request: proto::InjectNmiVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no inject_nmi_vm in the A9 tests")
        }
        async fn add_disk(
            &self,
            _request: proto::AddDiskRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no add_disk in the A9 tests")
        }
        async fn remove_device(
            &self,
            _request: proto::RemoveDeviceRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no remove_device in the A9 tests")
        }
        async fn add_net(
            &self,
            _request: proto::AddNetRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no add_net in the A9 tests")
        }
        async fn attach_network(
            &self,
            request: proto::AttachNetworkRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            self.attach_network_calls.lock().unwrap().push(request);
            Ok(ok_ack("op-attach-network".to_string()))
        }
        async fn detach_network(
            &self,
            request: proto::DetachNetworkRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            self.detach_network_calls.lock().unwrap().push(request);
            Ok(ok_ack("op-detach-network".to_string()))
        }
        async fn replace_network_attachment(
            &self,
            request: proto::ReplaceNetworkAttachmentRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            self.replace_network_attachment_calls
                .lock()
                .unwrap()
                .push(request);
            Ok(ok_ack("op-replace-network".to_string()))
        }

        async fn attach_iso_media(
            &self,
            request: proto::AttachIsoMediaRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| "op-attach-iso-media".to_string());
            self.media_boot_calls
                .lock()
                .unwrap()
                .push(MediaBootCall::Attach(request));
            Ok(ok_ack(operation_id))
        }
        async fn detach_iso_media(
            &self,
            request: proto::DetachIsoMediaRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| "op-detach-iso-media".to_string());
            self.media_boot_calls
                .lock()
                .unwrap()
                .push(MediaBootCall::Detach(request));
            Ok(ok_ack(operation_id))
        }
        async fn update_boot_order(
            &self,
            request: proto::UpdateBootOrderRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|meta| meta.operation_id.clone())
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| "op-update-boot-order".to_string());
            self.media_boot_calls
                .lock()
                .unwrap()
                .push(MediaBootCall::UpdateBootOrder(request));
            Ok(ok_ack(operation_id))
        }
        async fn resize_disk(
            &self,
            _request: proto::ResizeDiskRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no resize_disk in the A9 tests")
        }
        async fn snapshot_vm(
            &self,
            _request: proto::SnapshotVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no snapshot_vm in the A9 tests")
        }
        async fn restore_snapshot(
            &self,
            request: proto::RestoreSnapshotRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.restore_snapshot_calls.lock().unwrap().push(request);
            if let Some(message) = &self.restore_snapshot_error {
                return Err(ControlPlaneServiceError::FailedPrecondition(
                    message.clone(),
                ));
            }
            Ok(ok_ack(operation_id))
        }
        async fn coredump_vm(
            &self,
            _request: proto::CoredumpVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no coredump_vm in the A9 tests")
        }
        async fn start_network(
            &self,
            _request: proto::StartNetworkRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no start_network in the A9 tests")
        }
        async fn stop_network(
            &self,
            _request: proto::StopNetworkRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no stop_network in the A9 tests")
        }
        async fn restart_network(
            &self,
            _request: proto::RestartNetworkRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no restart_network in the A9 tests")
        }
        async fn migrate_vm(
            &self,
            request: proto::MigrateVmRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            let operation_id = request
                .meta
                .as_ref()
                .map(|m| m.operation_id.clone())
                .unwrap_or_default();
            self.migrate_calls.lock().unwrap().push(request);
            Ok(ok_ack(operation_id))
        }
        async fn update_overlay(
            &self,
            _request: proto::UpdateOverlayRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no update_overlay in the A9 tests")
        }
        async fn send_gratuitous_arp(
            &self,
            _request: proto::SendGratuitousArpRequest,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no send_gratuitous_arp in the A9 tests")
        }
        async fn resolve_inspect_required_operation(
            &self,
            _request: proto::ResolveInspectRequiredOperationRequest,
        ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
            unreachable!("no resolve_inspect_required_operation in the A9 tests")
        }
        async fn reclaim_clone_target(
            &self,
            _volume_id: &str,
            _requested_by: &str,
            _audit: Option<&crate::audit_coupling::AdoptedAudit<'_>>,
        ) -> Result<crate::lifecycle::ReclaimCloneTargetReport, ControlPlaneServiceError> {
            unreachable!("no reclaim_clone_target in the A9 tests")
        }
        async fn upload_image(
            &self,
            spec: chv_webui_bff::mutations::ImageUploadSpec,
            _chunks: tokio::sync::mpsc::Receiver<
                Result<chv_webui_bff::mutations::ImageUploadChunk, String>,
            >,
        ) -> Result<chv_webui_bff::mutations::ImageUploadResult, ControlPlaneServiceError> {
            match self.image_upload_behavior {
                ImageUploadBehavior::Unsupported => Err(ControlPlaneServiceError::Unsupported(
                    "streamed image upload is not configured on this control plane".into(),
                )),
                ImageUploadBehavior::Failure => Err(ControlPlaneServiceError::NodeUnavailable(
                    "node upload failed before result".into(),
                )),
                behavior => {
                    let mut result = chv_webui_bff::mutations::ImageUploadResult {
                        image_id: spec.image_id.clone(),
                        node_id: spec.node_id.clone(),
                        format: spec.format.clone(),
                        size_bytes: spec.expected_size_bytes,
                        sha256: format!("sha256:{}", "a".repeat(64)),
                        absolute_path: format!("/var/lib/chv/stord/images/{}.qcow2", spec.image_id),
                        replayed: false,
                    };
                    match behavior {
                        ImageUploadBehavior::Valid => {}
                        ImageUploadBehavior::WrongFormat => result.format = "raw".into(),
                        ImageUploadBehavior::WrongSize => result.size_bytes += 1,
                        ImageUploadBehavior::WrongSha => {
                            result.sha256 = format!("sha256:{}", "b".repeat(64))
                        }
                        ImageUploadBehavior::WrongPath => {
                            result.absolute_path =
                                format!("/var/lib/chv/stord/images/../{}.qcow2", spec.image_id)
                        }
                        ImageUploadBehavior::WrongImageId => result.image_id = "img-other".into(),
                        ImageUploadBehavior::Unsupported | ImageUploadBehavior::Failure => {
                            unreachable!()
                        }
                    }
                    Ok(result)
                }
            }
        }
    }

    #[tokio::test]
    async fn network_attachment_adapter_resolves_vm_node_and_maps_ack() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-nic', 'node-nic', 'node-nic')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) \
             VALUES ('vm-nic', 'vm-nic', 'node-nic')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let attach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let detach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let replace_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_network_calls: attach_calls.clone(),
                detach_network_calls: detach_calls.clone(),
                replace_network_attachment_calls: replace_calls.clone(),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
            }),
        );

        let response = service
            .attach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "vm-nic-net-1".into(),
                    network_id: Some("net-1".into()),
                    mac_address: Some("02:00:00:00:00:11".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.11".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    online: false,
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect("attach adapter should dispatch through lifecycle");
        assert!(response.accepted);
        assert_eq!(response.task_id, "op-attach-network");
        assert_eq!(response.vm_id, "vm-nic");
        {
            let calls = attach_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let request = &calls[0];
            assert_eq!(request.node_id, "node-nic");
            assert_eq!(request.vm_id, "vm-nic");
            let meta = request.meta.as_ref().expect("meta");
            assert_eq!(meta.target_node_id, "node-nic");
            assert_eq!(meta.requested_by, "operator-1");
            let attachment = request.attachment.as_ref().expect("attachment");
            assert_eq!(attachment.attachment_id, "vm-nic-net-1");
            assert_eq!(attachment.network_ref, "net-1");
            assert_eq!(attachment.mac_address.as_deref(), Some("02:00:00:00:00:11"));
            let addressing = attachment.addressing.as_ref().expect("addressing");
            assert_eq!(addressing.ip_address, "10.200.0.11");
            assert_eq!(addressing.cidr, "10.200.0.0/24");
            assert_eq!(addressing.gateway, "10.200.0.1");
        }

        let detach = service
            .detach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "vm-nic-net-1".into(),
                    network_id: None,
                    mac_address: None,
                    addressing: None,
                    online: false,
                },
                "operator-2".into(),
                None,
            )
            .await
            .expect("detach adapter should dispatch through lifecycle");
        assert_eq!(detach.task_id, "op-detach-network");
        assert_eq!(
            detach_calls.lock().unwrap()[0].attachment_id,
            "vm-nic-net-1"
        );

        let replace = service
            .replace_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "vm-nic-net-1".into(),
                    network_id: Some("net-2".into()),
                    mac_address: Some("02:00:00:00:00:11".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.201.0.11".into(),
                        cidr: "10.201.0.0/24".into(),
                        gateway: "10.201.0.1".into(),
                    }),
                    online: false,
                },
                "operator-3".into(),
                None,
            )
            .await
            .expect("replace adapter should dispatch through lifecycle");
        assert_eq!(replace.task_id, "op-replace-network");
        {
            let replace_calls_guard = replace_calls.lock().unwrap();
            assert_eq!(replace_calls_guard[0].attachment_id, "vm-nic-net-1");
            assert_eq!(
                replace_calls_guard[0]
                    .attachment
                    .as_ref()
                    .expect("replacement attachment")
                    .network_ref,
                "net-2"
            );
            let replaced_addressing = replace_calls_guard[0]
                .attachment
                .as_ref()
                .expect("replacement attachment")
                .addressing
                .as_ref()
                .expect("replacement addressing");
            assert_eq!(replaced_addressing.ip_address, "10.201.0.11");
            assert_eq!(replaced_addressing.cidr, "10.201.0.0/24");
            assert_eq!(replaced_addressing.gateway, "10.201.0.1");
        }

        let err = service
            .attach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-missing".into(),
                    attachment_id: "nic-a".into(),
                    network_id: Some("net-1".into()),
                    mac_address: Some("02:00:00:00:00:22".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.22".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    online: false,
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect_err("missing VM must fail before lifecycle dispatch");
        assert!(matches!(err, BffError::NotFound(_)));
        assert_eq!(attach_calls.lock().unwrap().len(), 1);

        // Empty MAC or addressing must fail closed at the adapter boundary
        // before any lifecycle dispatch, so nwd/config never receive an empty
        // reservation.
        let missing_addressing = service
            .attach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "nic-empty-ip".into(),
                    network_id: Some("net-1".into()),
                    mac_address: Some("02:00:00:00:00:33".into()),
                    addressing: None,
                    online: false,
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect_err("attach without addressing must be refused");
        assert!(
            matches!(missing_addressing, BffError::BadRequest(ref message)
                if message.contains("addressing")),
            "unexpected error: {missing_addressing:?}"
        );

        let whitespace_ip = service
            .attach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "nic-empty-ip".into(),
                    network_id: Some("net-1".into()),
                    mac_address: Some("02:00:00:00:00:33".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "   ".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    online: false,
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect_err("attach with whitespace IP must be refused");
        assert!(
            matches!(whitespace_ip, BffError::BadRequest(ref message)
                if message.contains("addressing.ip_address")),
            "unexpected error: {whitespace_ip:?}"
        );

        let missing_mac = service
            .attach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "nic-empty-mac".into(),
                    network_id: Some("net-1".into()),
                    mac_address: Some("  ".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.44".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    online: false,
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect_err("attach with whitespace MAC must be refused");
        assert!(
            matches!(missing_mac, BffError::BadRequest(ref message)
                if message.contains("mac_address")),
            "unexpected error: {missing_mac:?}"
        );

        let replace_empty_ip = service
            .replace_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-nic".into(),
                    attachment_id: "vm-nic-net-1".into(),
                    network_id: Some("net-2".into()),
                    mac_address: Some("02:00:00:00:00:11".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: String::new(),
                        cidr: "10.201.0.0/24".into(),
                        gateway: "10.201.0.1".into(),
                    }),
                    online: false,
                },
                "operator-3".into(),
                None,
            )
            .await
            .expect_err("replace with empty IP must be refused");
        assert!(
            matches!(replace_empty_ip, BffError::BadRequest(ref message)
                if message.contains("addressing.ip_address")),
            "unexpected error: {replace_empty_ip:?}"
        );
        assert_eq!(
            attach_calls.lock().unwrap().len(),
            1,
            "refused attach requests must not dispatch to the lifecycle service"
        );
        assert_eq!(
            replace_calls.lock().unwrap().len(),
            1,
            "refused replace requests must not dispatch to the lifecycle service"
        );
    }

    /// Issue #656: the BFF mutation service rejects the live path at its
    /// own boundary — before the VM lookup and before dispatching
    /// `MigrateVm` — and never coerces `pause_first=false` to true.
    #[tokio::test]
    async fn migrate_vm_rejects_live_path_before_lookup_or_dispatch() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let migrate_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: migrate_calls.clone(),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        // No VM row exists: a lookup-first implementation would return
        // NotFound here. The gate must return BadRequest instead.
        let err = service
            .migrate_vm(
                "vm-does-not-exist".to_string(),
                "n-2".to_string(),
                false,
                "test-user".to_string(),
            )
            .await
            .expect_err("live migration must fail closed");
        match err {
            BffError::BadRequest(msg) => {
                assert!(
                    msg.contains("#394") && msg.contains("pause_first=true"),
                    "the rejection must explain the gate and remedy: {msg}"
                );
            }
            other => panic!("expected bad-request, got {other:?}"),
        }
        assert!(
            migrate_calls.lock().unwrap().is_empty(),
            "a rejected live request must not dispatch a lifecycle RPC"
        );
    }

    /// Issue #656: the stop-the-world path still threads
    /// `pause_first=true` through to the lifecycle request.
    #[tokio::test]
    async fn migrate_vm_forwards_pause_first_true() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-656', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) VALUES ('vm-656', 'vm-656', 'node-656')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let migrate_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: migrate_calls.clone(),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        service
            .migrate_vm(
                "vm-656".to_string(),
                "node-656-b".to_string(),
                true,
                "test-user".to_string(),
            )
            .await
            .expect("pause-first migration must be accepted");

        let calls = migrate_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "exactly one MigrateVm dispatch");
        let request = &calls[0];
        assert_eq!(request.vm_id, "vm-656");
        assert_eq!(request.source_node_id, "node-656");
        assert_eq!(request.destination_node_id, "node-656-b");
        assert!(
            request.config.as_ref().is_some_and(|c| c.pause_first),
            "the stop-the-world flag must be forwarded"
        );
        assert_eq!(
            request.config.as_ref().expect("config").mode,
            proto::MigrationMode::Unspecified as i32,
            "the legacy path must not carry a mode"
        );
    }

    /// Issue #1247: explicit valid tuning is forwarded to the lifecycle
    /// request; invalid tuning fails closed before VM lookup or dispatch.
    #[tokio::test]
    async fn migrate_vm_forwards_explicit_tuning_and_rejects_invalid_locally() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-656', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) VALUES ('vm-656', 'vm-656', 'node-656')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let migrate_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: migrate_calls.clone(),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        service
            .migrate_vm_mode_aware_with_tuning(
                "vm-656".to_string(),
                "node-656-b".to_string(),
                true,
                None,
                Some(750),
                Some(120),
                "test-user".to_string(),
                None,
            )
            .await
            .expect("explicit valid tuning must be forwarded");
        {
            let calls = migrate_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            let config = calls[0].config.as_ref().expect("config");
            assert_eq!(config.downtime_ms, Some(750));
            assert_eq!(config.timeout_s, Some(120));
            assert_eq!(config.timeout_strategy, None);
            assert_eq!(config.connections, None);
            assert_eq!(
                config.mode,
                proto::MigrationMode::Unspecified as i32,
                "legacy mode must stay absent"
            );
        }

        for (label, downtime_ms, timeout_s) in [
            ("zero downtime", Some(0), None),
            ("zero timeout", None, Some(0)),
        ] {
            let err = service
                .migrate_vm_mode_aware_with_tuning(
                    "missing-vm".to_string(),
                    "node-656-b".to_string(),
                    true,
                    None,
                    downtime_ms,
                    timeout_s,
                    "test-user".to_string(),
                    None,
                )
                .await
                .expect_err(label);
            assert!(
                matches!(err, BffError::BadRequest(ref message) if message.contains("invalid migration tuning")),
                "{label} must be rejected as bad request: {err:?}"
            );
        }
        assert_eq!(
            migrate_calls.lock().unwrap().len(),
            1,
            "invalid tuning must not dispatch or look up a VM"
        );
    }

    /// E09 (ADR-033 §3): shared-storage mode is admitted with
    /// `pause_first=false` and carried on the lifecycle config.
    #[tokio::test]
    async fn migrate_vm_with_shared_mode_accepts_pause_first_false() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-e09', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) VALUES ('vm-e09', 'vm-e09', 'node-e09')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let migrate_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: migrate_calls.clone(),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        service
            .migrate_vm_mode_aware(
                "vm-e09".to_string(),
                "node-e09-b".to_string(),
                false,
                Some(proto::MigrationMode::SharedStorageMemory),
                "test-user".to_string(),
                None,
            )
            .await
            .expect("shared-storage mode without pause-first must be accepted");

        let calls = migrate_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "exactly one MigrateVm dispatch");
        let config = calls[0].config.as_ref().expect("config");
        assert_eq!(
            config.mode,
            proto::MigrationMode::SharedStorageMemory as i32,
            "the shared mode must ride the lifecycle config"
        );
        assert!(!config.pause_first);
    }

    /// E09 (ADR-033 §3): `pause_first=true` with shared mode is refused
    /// with the contract code, before any VM lookup or dispatch.
    #[tokio::test]
    async fn migrate_vm_with_shared_mode_refuses_pause_first_true() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let migrate_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: migrate_calls.clone(),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let err = service
            .migrate_vm_mode_aware(
                "vm-does-not-exist".to_string(),
                "n-2".to_string(),
                true,
                Some(proto::MigrationMode::SharedStorageMemory),
                "test-user".to_string(),
                None,
            )
            .await
            .expect_err("pause-first plus shared mode must fail closed");
        match err {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!(
                    status, 409,
                    "chv-live-migration-v1 5.1 maps this code to FAILED_PRECONDITION/409"
                );
                assert_eq!(
                    code,
                    chv_errors::ErrorCode::MIGRATION_PAUSE_FIRST_UNSUPPORTED
                );
            }
            other => panic!("expected the typed contract refusal, got {other:?}"),
        }
        assert!(
            migrate_calls.lock().unwrap().is_empty(),
            "a refused request must not dispatch a lifecycle RPC"
        );
    }

    /// #972: `build_meta` no longer mints from a process-local counter. It
    /// hands the `auto` sentinel to the lifecycle accept path, which reserves
    /// the real generation in the operation-INSERT transaction. Two service
    /// instances sharing one database therefore cannot each mint the same
    /// value from their own cache.
    #[tokio::test]
    async fn build_meta_defers_generation_to_the_store_allocator() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-floor', 'node-floor', 'node-floor')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) \
             VALUES ('vm-floor', 'vm-floor', 'node-floor')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let migrate_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recording = || {
            ControlPlaneMutationService::new(
                pool.clone(),
                std::sync::Arc::new(RecordingLifecycle {
                    media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    migrate_calls: migrate_calls.clone(),
                    resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    image_upload_behavior: ImageUploadBehavior::Unsupported,
                    restore_snapshot_error: None,
                    attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                    replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                        Vec::new(),
                    )),
                }),
            )
        };
        // Two independent service instances: if either still minted from its
        // own counter, the two recorded values could collide.
        for service in [recording(), recording()] {
            service
                .migrate_vm(
                    "vm-floor".to_string(),
                    "node-floor-b".to_string(),
                    true,
                    "test-user".to_string(),
                )
                .await
                .expect("pause-first migration must be accepted");
        }

        let calls = migrate_calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for request in calls.iter() {
            assert_eq!(
                request.meta.as_ref().expect("meta").desired_state_version,
                chv_controlplane_store::DESIRED_GENERATION_AUTO,
                "build_meta must defer the generation to the operation insert"
            );
        }
    }

    /// #972/#664: two service instances sharing one database reserve from the
    /// same durable sequence. Even with a future-dated floor (a clock
    /// rollback), each acceptance carries a strictly higher generation.
    #[tokio::test]
    async fn two_service_instances_share_one_monotonic_allocator() {
        // Larger than wall-clock milliseconds and comfortably inside i64.
        const SEEDED: i64 = 4_000_000_000_000_000;

        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_power_vm(&pool).await;
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES ('vm-power', ?)",
        )
        .bind(SEEDED)
        .execute(&pool)
        .await
        .unwrap();

        let first_service = power_service(&pool);
        let second_service = power_service(&pool);

        let mut task_ids = Vec::new();
        for (service, action) in [
            (&first_service, "start"),
            (&second_service, "stop"),
            (&first_service, "start"),
        ] {
            let response = service
                .mutate_vm(
                    "vm-power".into(),
                    action.into(),
                    false,
                    "test-user".into(),
                    None,
                )
                .await
                .unwrap_or_else(|e| panic!("{action}: mutation failed: {e:?}"));
            assert!(response.accepted);
            task_ids.push(response.task_id);
        }

        let mut generations = Vec::new();
        for task_id in task_ids {
            let generation: Option<i64> = sqlx::query_scalar(
                "SELECT desired_generation FROM operations WHERE operation_id = ?",
            )
            .bind(task_id)
            .fetch_one(&pool)
            .await
            .expect("read operation generation");
            generations.push(generation.expect("operation generation"));
        }
        assert!(
            generations[0] > SEEDED,
            "the first acceptance {} must exceed the durable floor {SEEDED}",
            generations[0]
        );
        assert!(
            generations[1] > generations[0] && generations[2] > generations[1],
            "acceptances must strictly increase across service instances: {generations:?}"
        );

        let sequenced: i64 = sqlx::query_scalar(
            "SELECT last_generation FROM generation_sequence WHERE singleton = 1",
        )
        .fetch_one(&pool)
        .await
        .expect("read generation sequence");
        assert_eq!(
            sequenced, generations[2],
            "the durable sequence must be the authority, not a process-local cache"
        );
    }

    /// #379 PR 2 (A9): the BFF attach mutation populates
    /// `volume_spec_json` with the volume's parsed class — the same
    /// producer shape as the orchestrator's A8 dispatch — and emits the
    /// key-free `{}` for a NULL-class volume (PR 3 correction). #533
    /// adds the standalone leg: a `volume_kind = 'data'` volume's
    /// attach mutation carries the #513 create carrier's relative
    /// `{volume_id}.img` locator, so the BFF accept path and the
    /// orchestrator dispatch agree on the locator (the trait boundary
    /// production uses — the BFF's inline payload and the A8 dispatch
    /// are the same producer).
    #[tokio::test]
    async fn mutate_volume_attach_populates_spec_json_with_the_class() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-a9', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-a9', 'vm-a9')")
            .execute(&pool)
            .await
            .unwrap();
        for (volume_id, class) in [("vol-a9-lvm", Some("lvm")), ("vol-a9-null", None)] {
            sqlx::query(
                "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
                 VALUES (?, 'node-a9', ?, 1024, ?)",
            )
            .bind(volume_id)
            .bind(volume_id)
            .bind(class)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
                 VALUES (?, 1, 'Pending', 'vm-a9', 0)",
            )
            .bind(volume_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        // #533: a standalone 'data' volume in the #513 route's own row
        // shape (NULL class, kind stamped) — the volume whose attach
        // used to mint the stray bare-id file.
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, volume_kind) \
             VALUES ('vol-a9-std', 'node-a9', 'vol-a9-std', 1024, 'data')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
             VALUES ('vol-a9-std', 1, 'Pending', NULL, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let attach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: attach_calls.clone(),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        for volume_id in ["vol-a9-lvm", "vol-a9-null", "vol-a9-std"] {
            service
                .mutate_volume(
                    volume_id.to_string(),
                    "attach".to_string(),
                    false,
                    None,
                    None,
                    Some("vm-a9".to_string()),
                    "test-user".to_string(),
                )
                .await
                .expect("attach mutation must be accepted");
        }

        let calls = attach_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3, "all attach mutations relayed: {calls:?}");
        let spec_json_for = |volume_id: &str| {
            calls
                .iter()
                .find(|c| c.volume.as_ref().map(|v| v.volume_id.as_str()) == Some(volume_id))
                .unwrap_or_else(|| panic!("no attach mutation for {volume_id}: {calls:?}"))
                .volume
                .clone()
                .unwrap()
                .volume_spec_json
        };
        assert_eq!(
            spec_json_for("vol-a9-lvm"),
            br#"{"backend_class":"lvm","image_type":"raw"}"#.to_vec(),
            "the attach mutation must carry the parsed class and known raw format (A9)"
        );
        assert_eq!(
            spec_json_for("vol-a9-null"),
            br#"{"image_type":"raw"}"#.to_vec(),
            "a NULL-class local raw volume must carry its known effective format without a class key"
        );
        assert_eq!(
            spec_json_for("vol-a9-std"),
            br#"{"image_type":"raw","locator":"vol-a9-std.img"}"#.to_vec(),
            "a standalone ('data') raw volume's attach mutation must carry the known format and the create carrier's relative locator (#533)"
        );
    }

    /// #1081: the BFF's synchronous precheck refuses a node-local volume
    /// offered to a VM on another node before calling the lifecycle at all.
    /// The typed 409/code/message survive, and there is no operation or
    /// attachment residue.
    #[tokio::test]
    async fn mutate_volume_attach_refuses_cross_node_local_before_lifecycle() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        for node in ["node-1081-bff-vol", "node-1081-bff-vm"] {
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
            )
            .bind(node)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id)
             VALUES ('vm-1081-bff', 'vm-1081-bff', 'node-1081-bff-vm')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class)
             VALUES ('vol-1081-bff', 'node-1081-bff-vol', 'vol-1081-bff', 1024, 'local')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only)
             VALUES ('vol-1081-bff', 1, 'Pending', NULL, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let attach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: attach_calls.clone(),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let err = service
            .mutate_volume(
                "vol-1081-bff".to_string(),
                "attach".to_string(),
                false,
                None,
                None,
                Some("vm-1081-bff".to_string()),
                "test-user".to_string(),
            )
            .await
            .expect_err("cross-node local attach must be refused synchronously");
        match err {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 409);
                assert_eq!(code, chv_errors::ErrorCode::VOLUME_NODE_MISMATCH);
                assert!(
                    message.contains("node-1081-bff-vol") && message.contains("node-1081-bff-vm"),
                    "the refusal must name both nodes: {message}"
                );
            }
            other => panic!("expected typed VOLUME_NODE_MISMATCH, got {other:?}"),
        }
        assert!(
            attach_calls.lock().unwrap().is_empty(),
            "the synchronous refusal must not reach the lifecycle"
        );
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(ops, 0, "the BFF refusal must not journal an operation");
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-1081-bff'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attached, None, "no attachment intent may be written");
    }

    /// #1081: for a shareable cross-node attach the BFF resolves NFS export
    /// facts from the VM/dispatch node (the host that will open the volume),
    /// not the volume's home node.
    #[tokio::test]
    async fn mutate_volume_attach_nfs_facts_use_vm_dispatch_node() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        for (node, class, fsid) in [
            ("node-1081-nfs-vol", "[\"local\"]", "00000000000000a1"),
            ("node-1081-nfs-vm", "[\"nfs\"]", "00000000000000b2"),
        ] {
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
            )
            .bind(node)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_inventory
                 (node_id, architecture, cpu_count, memory_bytes, storage_classes)
                 VALUES (?, 'x86_64', 1, 1024, ?)",
            )
            .bind(node)
            .bind(class)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_nfs_mounts
                 (node_id, mount_path, export_source, fsid, fstype, version, options,
                  writable, sparse_capable, uid, gid, capacity_bytes, available_bytes,
                  validated_unix_ms, status, detail)
                 VALUES (?, '/mnt/chv-shared', '10.0.0.5:/export/chv', ?, 'nfs4', '4.1',
                  'rw', 1, 1, 9001, 9002, 1099511627776, 824633720832, ?, 'ok', NULL)",
            )
            .bind(node)
            .bind(fsid)
            .bind(chv_common::now_unix_ms())
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id)
             VALUES ('vm-1081-nfs-bff', 'vm-1081-nfs-bff', 'node-1081-nfs-vm')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volumes
             (volume_id, node_id, display_name, capacity_bytes, storage_class, image_type)
             VALUES ('vol-1081-nfs-bff', 'node-1081-nfs-vol', 'vol-1081-nfs-bff', 1024, 'nfs', 'raw')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only)
             VALUES ('vol-1081-nfs-bff', 1, 'Pending', NULL, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let attach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: attach_calls.clone(),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );
        service
            .mutate_volume(
                "vol-1081-nfs-bff".to_string(),
                "attach".to_string(),
                false,
                None,
                None,
                Some("vm-1081-nfs-bff".to_string()),
                "test-user".to_string(),
            )
            .await
            .expect("shareable cross-node attach must pass the BFF precheck");

        let calls = attach_calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "the attach must reach the lifecycle");
        let spec = &calls[0]
            .volume
            .as_ref()
            .expect("volume mutation")
            .volume_spec_json;
        let spec = std::str::from_utf8(spec).unwrap();
        assert!(
            spec.contains("00000000000000b2"),
            "the VM node's export identity must be used: {spec}"
        );
        assert!(
            !spec.contains("00000000000000a1"),
            "the volume node's export identity must not be used: {spec}"
        );
    }

    /// #711 fifth review: a detach mutation must honor an explicit `vm_id`
    /// over the stored attachment, like attach does. After a failed node
    /// dispatch the CP has already cleared `attached_vm_id` while stord's
    /// session still names the dead VM; without the explicit id the detach
    /// no-ops and the volume stays undestroyable.
    #[tokio::test]
    async fn mutate_volume_detach_prefers_an_explicit_vm_id() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-detach', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for vm_id in [
            "vm-stored",
            "vm-explicit",
            "vm-stored-both",
            "vm-explicit-both",
        ] {
            sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
                .bind(vm_id)
                .bind(vm_id)
                .execute(&pool)
                .await
                .unwrap();
        }
        for (volume_id, attached) in [
            ("vol-detach-stored", Some("vm-stored")),
            ("vol-detach-explicit", None),
            ("vol-detach-both", Some("vm-stored-both")),
        ] {
            sqlx::query(
                "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
                 VALUES (?, 'node-detach', ?, 1024)",
            )
            .bind(volume_id)
            .bind(volume_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO volume_desired_state \
                 (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
                 VALUES (?, 1, 'Active', ?, 0)",
            )
            .bind(volume_id)
            .bind(attached)
            .execute(&pool)
            .await
            .unwrap();
        }

        let detach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: detach_calls.clone(),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        service
            .mutate_volume(
                "vol-detach-stored".to_string(),
                "detach".to_string(),
                false,
                None,
                None,
                None,
                "test-user".to_string(),
            )
            .await
            .expect("detach with the stored attachment must be accepted");
        service
            .mutate_volume(
                "vol-detach-explicit".to_string(),
                "detach".to_string(),
                false,
                None,
                None,
                Some("vm-explicit".to_string()),
                "test-user".to_string(),
            )
            .await
            .expect("detach with an explicit vm_id must be accepted");
        service
            .mutate_volume(
                "vol-detach-both".to_string(),
                "detach".to_string(),
                false,
                None,
                None,
                Some("vm-explicit-both".to_string()),
                "test-user".to_string(),
            )
            .await
            .expect("detach with both ids must be accepted");

        let calls = detach_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3, "all detaches relayed: {calls:?}");
        let vm_for = |volume_id: &str| {
            calls
                .iter()
                .find(|c| c.volume_id == volume_id)
                .unwrap_or_else(|| panic!("no detach mutation for {volume_id}: {calls:?}"))
                .vm_id
                .clone()
        };
        assert_eq!(
            vm_for("vol-detach-stored"),
            "vm-stored",
            "no explicit id keeps the stored attachment"
        );
        assert_eq!(
            vm_for("vol-detach-explicit"),
            "vm-explicit",
            "an explicit id wins even when the CP has cleared the stored attachment"
        );
        assert_eq!(
            vm_for("vol-detach-both"),
            "vm-explicit-both",
            "an explicit id wins over a non-empty stored attachment (precedence, not fallback)"
        );
    }

    /// #379 DP4 BFF surface: a storage-class the volume's node does not
    /// offer rejects at the lifecycle's accept time (before journaling)
    /// and surfaces at the BFF tier as `BffError::BadRequest` — HTTP
    /// 400, the same `map_ack` contract as the #495 mode rejections —
    /// instead of a 200-accepted operation that burns dispatch retries.
    /// Drives the REAL lifecycle service (not RecordingLifecycle) so the
    /// whole accept-time path is exercised.
    #[tokio::test]
    async fn mutate_volume_attach_maps_storage_class_rejection_to_bad_request() {
        use crate::lifecycle::LifecycleServiceImplementation;

        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-dp4-bff', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        // The node reports a local-only stord (PR 3's inventory: the
        // REAL backend class); the volume carries ceph.
        sqlx::query(
            "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, storage_classes) \
             VALUES ('node-dp4-bff', 'x86_64', 1, 1024, '[\"local\"]')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES ('vol-dp4-bff', 'node-dp4-bff', 'vol-dp4-bff', 1024, 'ceph')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only) \
             VALUES ('vol-dp4-bff', 1, 'Pending', NULL, 0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(LifecycleServiceImplementation::new(
                chv_controlplane_store::NodeRepository::new(pool.clone()),
                chv_controlplane_store::OperationRepository::new(pool.clone()),
                chv_controlplane_store::EventRepository::new(pool.clone()),
                chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
            )),
        );

        match service
            .mutate_volume(
                "vol-dp4-bff".to_string(),
                "attach".to_string(),
                false,
                None,
                None,
                Some("vm-dp4-bff".to_string()),
                "test-user".to_string(),
            )
            .await
        {
            Err(BffError::BadRequest(msg)) => {
                assert!(
                    msg.contains("does not offer storage class ceph"),
                    "got: {msg}"
                );
            }
            other => panic!("expected bad-request, got {other:?}"),
        }
        // The rejection journaled nothing.
        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(ops, 0, "a rejected attach must not journal an operation");
        let attached: Option<String> = sqlx::query_scalar(
            "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-dp4-bff'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attached, None, "no attachment intent may be written");
    }

    /// #706 PR 6: the real in-process seam (a `ControlPlaneMutationService`
    /// over a real lifecycle service and pool).
    fn power_service(pool: &StorePool) -> ControlPlaneMutationService {
        use crate::lifecycle::LifecycleServiceImplementation;
        ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(LifecycleServiceImplementation::new(
                chv_controlplane_store::NodeRepository::new(pool.clone()),
                chv_controlplane_store::OperationRepository::new(pool.clone()),
                chv_controlplane_store::EventRepository::new(pool.clone()),
                chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
            )),
        )
    }

    fn power_ticket(vm_id: &str) -> chv_webui_bff::audit::AuditOutboxTicket {
        use chv_controlplane_store::AuditLogInsert;
        chv_webui_bff::audit::AuditOutboxTicket::from_payload(AuditLogInsert {
            occurred_at_ms: 1,
            actor_id: "user-1".into(),
            actor_username: "user-1".into(),
            actor_role: "operator".into(),
            action: "vm.mutate".into(),
            method: "POST".into(),
            path: "/api/v1/vms/mutate".into(),
            resource_kind: Some("vm".into()),
            resource_id: Some(vm_id.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        })
    }

    async fn seed_power_vm(pool: &StorePool) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-power', 'host', 'host')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name) \
             VALUES ('vm-power', 'node-power', 'vm-power')",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// #706 PR 6: the in-process `mutate_vm` seam enqueues the BFF ticket's
    /// outbox row inside the power-state intent transaction and flips the
    /// ticket's committed flag — the same contract the gRPC wire adapter
    /// has. Actions that are not adopted pass no coupling and leave the
    /// middleware's direct insert in charge.
    #[tokio::test]
    async fn mutate_vm_power_family_commits_the_ticket_with_the_intent() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_power_vm(&pool).await;
        let service = power_service(&pool);

        // Every action that dispatches an intent-writing lifecycle method
        // must carry the ticket through to the service. A regression that
        // drops the coupling for one arm would leave that action with no
        // outbox row and an uncommitted ticket, which the assertions below
        // catch per action.
        for (index, (action, expected)) in [
            ("start", "Running"),
            ("stop", "Stopped"),
            ("restart", "Running"),
            ("pause", "Paused"),
            ("resume", "Running"),
            ("delete", "Deleted"),
        ]
        .into_iter()
        .enumerate()
        {
            let ticket = power_ticket("vm-power");
            let response = service
                .mutate_vm(
                    "vm-power".into(),
                    action.into(),
                    false,
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .unwrap_or_else(|e| panic!("{action}: adopted mutation failed: {e:?}"));
            assert!(response.accepted, "{action}: accepted");
            assert!(
                ticket.was_committed(),
                "{action}: the intent transaction must commit the evidence"
            );

            let power: Option<String> = sqlx::query_scalar(
                "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-power'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(power.as_deref(), Some(expected), "{action}: intent applied");

            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(
                rows,
                index as i64 + 1,
                "{action}: exactly one outbox row per adopted request"
            );
        }

        // A direct call with no ticket (the unaudited router / a test) must
        // not enqueue evidence; the middleware records that request directly.
        service
            .mutate_vm(
                "vm-power".into(),
                "stop".into(),
                false,
                "user-1".into(),
                None,
            )
            .await
            .expect("the unadopted stop succeeds");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 6, "the None call enqueues nothing");
    }

    /// #706 PR 6: the power-state write and the enqueue share one
    /// transaction, so an enqueue failure rolls the intent back. Through the
    /// BFF seam that is a 500-class error, the ticket stays uncommitted (so
    /// the middleware's direct insert runs), and the journaled operation is
    /// marked failed.
    #[tokio::test]
    async fn mutate_vm_power_family_rolls_back_when_the_outbox_enqueue_fails() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_power_vm(&pool).await;
        let service = power_service(&pool);
        let ticket = power_ticket("vm-power");
        sqlx::query("DROP TABLE audit_outbox")
            .execute(&pool)
            .await
            .expect("drop outbox table");

        let err = service
            .mutate_vm(
                "vm-power".into(),
                "start".into(),
                false,
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect_err("a failed evidence enqueue must fail the mutation");
        assert!(matches!(err, BffError::Internal(_)), "got {err:?}");
        assert!(
            !ticket.was_committed(),
            "a rolled-back enqueue must not mark the ticket committed"
        );

        let intent_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state WHERE vm_id = 'vm-power'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            intent_rows, 0,
            "no power-state intent may survive the failed enqueue"
        );
        let op_status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_type = 'StartVm'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(op_status, "Failed");
    }

    /// #706 review: every new `_with_audit` adapter seam must actually pass
    /// the coupling through to the lifecycle method. A regression that drops
    /// `coupling.as_ref()` would still return success and leave the ticket
    /// uncommitted, so assert the committed flag and the outbox row per
    /// family (volume mutation, clone, node lifecycle, migrate).
    fn audit_ticket(
        action: &str,
        resource_kind: &str,
        resource_id: &str,
    ) -> chv_webui_bff::audit::AuditOutboxTicket {
        use chv_controlplane_store::AuditLogInsert;
        chv_webui_bff::audit::AuditOutboxTicket::from_payload(AuditLogInsert {
            occurred_at_ms: 1,
            actor_id: "user-1".into(),
            actor_username: "user-1".into(),
            actor_role: "operator".into(),
            action: action.into(),
            method: "POST".into(),
            path: "/api/v1/mutate".into(),
            resource_kind: Some(resource_kind.into()),
            resource_id: Some(resource_id.into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        })
    }

    async fn outbox_rows(pool: &StorePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn seed_volume(pool: &StorePool, node_id: &str, volume_id: &str) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES (?, ?, ?, 1024)",
        )
        .bind(volume_id)
        .bind(node_id)
        .bind(volume_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status) \
             VALUES (?, 1, 'Pending')",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mutate_volume_resize_commits_the_ticket_with_the_intent() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_volume(&pool, "node-vol", "vol-resize").await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES ('node-vol', 'x86_64', 1, 1024, 'legacy')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service = power_service(&pool);
        let ticket = audit_ticket("volume.resize", "volume", "vol-resize");

        service
            .mutate_volume_with_audit(
                "vol-resize".into(),
                "resize".into(),
                false,
                Some(4096),
                None,
                None,
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("the adopted resize must succeed");

        assert!(
            ticket.was_committed(),
            "the volume intent transaction must commit the evidence"
        );
        assert_eq!(outbox_rows(&pool).await, 1, "one outbox row per request");
        let resize: Option<i64> = sqlx::query_scalar(
            "SELECT resize_to_bytes FROM volume_desired_state WHERE volume_id = 'vol-resize'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(resize, Some(4096), "the resize intent was written");
    }

    async fn seed_bff_core_resize_volume(pool: &StorePool, node_id: &str, volume_id: &str) {
        seed_volume(pool, node_id, volume_id).await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES (?, 'x86_64', 1, 1024, 'core-managed')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE volumes SET volume_kind = 'data', storage_class = 'local', \
             owner_id = 'owner-core', image_type = 'raw', migratable = 1, export_ref = NULL \
             WHERE volume_id = ?",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)] // shared assertion over the full BFF refusal shape
    async fn assert_bff_core_resize_refused_without_side_effects(
        pool: &StorePool,
        volume_id: &str,
        error: BffError,
        expect_conflict: bool,
        expected_capacity: i64,
        expected_marker: Option<i64>,
        expected_owner: Option<&str>,
        context: &str,
    ) {
        if expect_conflict {
            assert!(
                matches!(error, BffError::Conflict(_)),
                "{context}: expected Conflict, got {error:?}"
            );
        } else {
            assert!(
                matches!(error, BffError::BadRequest(_)),
                "{context}: expected BadRequest, got {error:?}"
            );
        }
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(operations, 0, "{context}: no journal row");
        assert_eq!(outbox_rows(pool).await, 0, "{context}: no outbox row");
        let (marker, owner): (Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(
            marker, expected_marker,
            "{context}: resize marker unchanged"
        );
        assert_eq!(
            owner.as_deref(),
            expected_owner,
            "{context}: resize owner unchanged"
        );
        let capacity: i64 =
            sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = ?")
                .bind(volume_id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(capacity, expected_capacity, "{context}: capacity unchanged");
    }

    #[tokio::test]
    async fn mutate_volume_core_resize_forwards_provenance_and_expected_generation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_core_resize_volume(&pool, "node-bff-core", "vol-bff-core").await;
        let resize_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: resize_calls.clone(),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let response = service
            .mutate_volume(
                "vol-bff-core".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                "user-1".into(),
            )
            .await
            .expect("qualified Core resize must be accepted");
        assert!(response.accepted);
        let calls = resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.node_id, "node-bff-core");
        assert_eq!(call.volume_id, "vol-bff-core");
        assert_eq!(call.new_size_bytes, 2048);
        assert_eq!(call.expected_generation, 1);
        assert_eq!(call.backend_class, "local");
        assert_eq!(call.owner_id, "owner-core");
        assert_eq!(call.volume_kind, "data");
        assert_eq!(call.current_size_bytes, 1024);
        let spec: serde_json::Value = serde_json::from_slice(&call.volume_spec_json).unwrap();
        assert_eq!(spec["image_type"], "raw");
        assert_eq!(spec["migratable"], true);
        let meta = call.meta.as_ref().expect("request meta");
        assert_eq!(meta.target_node_id, "node-bff-core");
        assert_eq!(meta.desired_state_version, "auto");
        let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            operations, 0,
            "recording lifecycle performs no journal writes"
        );
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    /// #1213 regression: BFF media/boot-order mutation adapters keep
    /// `meta.desired_state_version == "auto"` and forward the caller's
    /// observed VM generation in the additive request field. Overloading the
    /// meta generation made media operations stale after ordinary volume
    /// operations journaled higher sequence generations.
    #[tokio::test]
    async fn media_boot_mutations_forward_expected_generation_separately_from_auto_meta() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-media-bff', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) \
             VALUES ('vm-media-bff', 'vm-media-bff', 'node-media-bff')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let media_boot_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut lifecycle = empty_recording_lifecycle();
        lifecycle.media_boot_calls = media_boot_calls.clone();
        let service =
            ControlPlaneMutationService::new(pool.clone(), std::sync::Arc::new(lifecycle));

        // Zero and overflow are rejected at the BFF adapter before dispatch.
        for error in [
            service
                .attach_iso_media(
                    VmIsoMediaAttachRequest {
                        vm_id: "vm-media-bff".into(),
                        attachment_id: "media-a".into(),
                        source_path: "/srv/chv-media/install.iso".into(),
                        expected_generation: Some(0),
                        operation_id: None,
                    },
                    "operator-1".into(),
                    None,
                )
                .await
                .expect_err("explicit zero expected_generation must be rejected"),
            service
                .detach_iso_media(
                    VmIsoMediaDetachRequest {
                        vm_id: "vm-media-bff".into(),
                        attachment_id: "media-a".into(),
                        expected_generation: Some(u64::MAX),
                        operation_id: None,
                    },
                    "operator-1".into(),
                    None,
                )
                .await
                .expect_err("overflowing expected_generation must be rejected"),
        ] {
            assert!(matches!(error, BffError::BadRequest(_)), "{error:?}");
        }
        assert!(media_boot_calls.lock().unwrap().is_empty());

        let attach = service
            .attach_iso_media(
                VmIsoMediaAttachRequest {
                    vm_id: "vm-media-bff".into(),
                    attachment_id: "media-a".into(),
                    source_path: "/srv/chv-media/install.iso".into(),
                    expected_generation: Some(7),
                    operation_id: Some("op-media-attach".into()),
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect("attach adapter forwards to lifecycle");
        assert_eq!(attach.task_id, "op-media-attach");
        let detach = service
            .detach_iso_media(
                VmIsoMediaDetachRequest {
                    vm_id: "vm-media-bff".into(),
                    attachment_id: "media-a".into(),
                    expected_generation: Some(9),
                    operation_id: Some("op-media-detach".into()),
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect("detach adapter forwards to lifecycle");
        assert_eq!(detach.task_id, "op-media-detach");
        let boot_order = service
            .update_boot_order(
                VmBootOrderRequest {
                    vm_id: "vm-media-bff".into(),
                    ordered_attachment_ids: vec!["media-a".into()],
                    expected_generation: None,
                    operation_id: None,
                },
                "operator-1".into(),
                None,
            )
            .await
            .expect("boot-order adapter forwards to lifecycle");
        assert_eq!(boot_order.task_id, "op-update-boot-order");

        let calls = media_boot_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        match &calls[0] {
            MediaBootCall::Attach(request) => {
                assert_eq!(request.node_id, "node-media-bff");
                assert_eq!(request.vm_id, "vm-media-bff");
                assert_eq!(request.expected_generation, 7);
                let meta = request.meta.as_ref().expect("meta");
                assert_eq!(meta.desired_state_version, "auto");
                assert_eq!(meta.operation_id, "op-media-attach");
                assert_eq!(meta.target_node_id, "node-media-bff");
            }
            other => panic!("expected attach call, got {other:?}"),
        }
        match &calls[1] {
            MediaBootCall::Detach(request) => {
                assert_eq!(request.expected_generation, 9);
                let meta = request.meta.as_ref().expect("meta");
                assert_eq!(meta.desired_state_version, "auto");
                assert_eq!(meta.operation_id, "op-media-detach");
            }
            other => panic!("expected detach call, got {other:?}"),
        }
        match &calls[2] {
            MediaBootCall::UpdateBootOrder(request) => {
                assert_eq!(request.expected_generation, 0, "absent wire field is zero");
                assert_eq!(request.ordered_attachment_ids, vec!["media-a"]);
                let meta = request.meta.as_ref().expect("meta");
                assert_eq!(meta.desired_state_version, "auto");
                assert!(meta.operation_id.is_empty());
            }
            other => panic!("expected boot-order call, got {other:?}"),
        }
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    #[tokio::test]
    async fn mutate_volume_core_resize_accepts_and_commits_ticket_journal() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_core_resize_volume(&pool, "node-bff-core", "vol-bff-core").await;
        let service = power_service(&pool);
        let ticket = audit_ticket("volume.resize", "volume", "vol-bff-core");

        let response = service
            .mutate_volume_with_audit(
                "vol-bff-core".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("qualified Core resize must be accepted");
        assert!(response.accepted);
        assert!(
            ticket.was_committed(),
            "Core resize acceptance must commit the audit evidence"
        );
        assert_eq!(outbox_rows(&pool).await, 1);

        let (operation_id, expected, status, correlation, idempotency, desired_generation): (
            String,
            Option<i64>,
            String,
            Option<String>,
            String,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT operation_id, expected_generation, status, correlation_id, \
                        idempotency_key, desired_generation \
                 FROM operations WHERE operation_type = 'ResizeVolume' \
                   AND resource_id = 'vol-bff-core'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(response.task_id, operation_id);
        assert_eq!(expected, Some(1));
        assert_eq!(status, "Accepted");
        let correlation = correlation.expect("correlation marker");
        assert_eq!(
            correlation,
            "size=2048;volume-resize-authority=core-managed"
        );
        assert!(
            idempotency.ends_with(":size=2048;volume-resize-authority=core-managed"),
            "unexpected idempotency key: {idempotency}"
        );
        let (marker, owner, vds_generation): (Option<i64>, Option<String>, i64) = sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-bff-core'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, Some(2048));
        assert_eq!(owner.as_deref(), Some(operation_id.as_str()));
        assert_eq!(desired_generation, Some(vds_generation));
    }

    #[tokio::test]
    async fn mutate_volume_core_resize_refuses_unqualified_requests_without_side_effects() {
        struct RefusalCase {
            name: &'static str,
            setup: &'static [&'static str],
            expected_generation: Option<u64>,
            resize_bytes: u64,
            conflict: bool,
        }
        let cases = [
            RefusalCase {
                name: "missing expected_generation",
                setup: &[],
                expected_generation: None,
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "zero expected_generation",
                setup: &[],
                expected_generation: Some(0),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "expected_generation overflow",
                setup: &[],
                expected_generation: Some(u64::MAX),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "stale expected_generation",
                setup: &[],
                expected_generation: Some(2),
                resize_bytes: 2048,
                conflict: true,
            },
            RefusalCase {
                name: "authority unknown",
                setup: &["UPDATE node_inventory SET authority_mode = 'unknown' \
                          WHERE node_id = 'node-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "authority core-native",
                setup: &["UPDATE node_inventory SET authority_mode = 'core-native' \
                          WHERE node_id = 'node-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "attached volume",
                setup: &[
                    "INSERT INTO vms (vm_id, node_id, display_name) \
                     VALUES ('vm-bff-att', 'node-bff-core', 'vm-bff-att')",
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-bff-att' \
                     WHERE volume_id = 'vol-bff-core'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "attached VM desired running",
                setup: &[
                    "INSERT INTO vms (vm_id, node_id, display_name) \
                     VALUES ('vm-bff-att', 'node-bff-core', 'vm-bff-att')",
                    "INSERT INTO vm_desired_state \
                     (vm_id, desired_generation, desired_power_state, target_node_id) \
                     VALUES ('vm-bff-att', 1, 'Running', 'node-bff-core')",
                    "INSERT INTO vm_observed_state \
                     (vm_id, observed_generation, runtime_status, health_status, node_id, \
                      observed_power_state) \
                     VALUES ('vm-bff-att', 1, 'Stopped', 'healthy', 'node-bff-core', 'Stopped')",
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-bff-att' \
                     WHERE volume_id = 'vol-bff-core'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "attached VM observed running",
                setup: &[
                    "INSERT INTO vms (vm_id, node_id, display_name) \
                     VALUES ('vm-bff-att', 'node-bff-core', 'vm-bff-att')",
                    "INSERT INTO vm_desired_state \
                     (vm_id, desired_generation, desired_power_state, target_node_id) \
                     VALUES ('vm-bff-att', 1, 'Stopped', 'node-bff-core')",
                    "INSERT INTO vm_observed_state \
                     (vm_id, observed_generation, runtime_status, health_status, node_id, \
                      observed_power_state) \
                     VALUES ('vm-bff-att', 1, 'Running', 'healthy', 'node-bff-core', 'Running')",
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-bff-att' \
                     WHERE volume_id = 'vol-bff-core'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "attached VM observed paused",
                setup: &[
                    "INSERT INTO vms (vm_id, node_id, display_name) \
                     VALUES ('vm-bff-att', 'node-bff-core', 'vm-bff-att')",
                    "INSERT INTO vm_desired_state \
                     (vm_id, desired_generation, desired_power_state, target_node_id) \
                     VALUES ('vm-bff-att', 1, 'Stopped', 'node-bff-core')",
                    "INSERT INTO vm_observed_state \
                     (vm_id, observed_generation, runtime_status, health_status, node_id, \
                      observed_power_state) \
                     VALUES ('vm-bff-att', 1, 'Paused', 'healthy', 'node-bff-core', 'Paused')",
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-bff-att' \
                     WHERE volume_id = 'vol-bff-core'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "attached VM observed unobserved",
                setup: &[
                    "INSERT INTO vms (vm_id, node_id, display_name) \
                     VALUES ('vm-bff-att', 'node-bff-core', 'vm-bff-att')",
                    "INSERT INTO vm_desired_state \
                     (vm_id, desired_generation, desired_power_state, target_node_id) \
                     VALUES ('vm-bff-att', 1, 'Stopped', 'node-bff-core')",
                    "INSERT INTO vm_observed_state \
                     (vm_id, observed_generation, runtime_status, health_status, node_id, \
                      observed_power_state) \
                     VALUES ('vm-bff-att', 1, 'Stopped', 'healthy', 'node-bff-core', NULL)",
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-bff-att' \
                     WHERE volume_id = 'vol-bff-core'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "lvm class",
                setup: &["UPDATE volumes SET storage_class = 'lvm' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "ceph class",
                setup: &["UPDATE volumes SET storage_class = 'ceph' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "iscsi class",
                setup: &["UPDATE volumes SET storage_class = 'iscsi' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "nfs class",
                setup: &["UPDATE volumes SET storage_class = 'nfs' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "export-linked volume",
                setup: &["UPDATE volumes SET export_ref = 'exp-bff' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "qcow2 image",
                setup: &["UPDATE volumes SET image_type = 'qcow2' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "unsafe owner",
                setup: &["UPDATE volumes SET owner_id = '../bad' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "missing owner",
                setup: &["UPDATE volumes SET owner_id = NULL \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "boot kind",
                setup: &["UPDATE volumes SET volume_kind = 'boot' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "missing kind",
                setup: &["UPDATE volumes SET volume_kind = NULL \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "zero current capacity",
                setup: &["UPDATE volumes SET capacity_bytes = 0 \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: false,
            },
            RefusalCase {
                name: "equal size",
                setup: &[],
                expected_generation: Some(1),
                resize_bytes: 1024,
                conflict: false,
            },
            RefusalCase {
                name: "shrink",
                setup: &[],
                expected_generation: Some(1),
                resize_bytes: 512,
                conflict: false,
            },
            RefusalCase {
                name: "zero target size",
                setup: &[],
                expected_generation: Some(1),
                resize_bytes: 0,
                conflict: false,
            },
            RefusalCase {
                name: "pending Core marker",
                setup: &["UPDATE volume_desired_state \
                          SET resize_to_bytes = 2048, resize_operation_id = 'op-other' \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: true,
            },
            RefusalCase {
                name: "pending legacy marker",
                setup: &["UPDATE volume_desired_state SET resize_to_bytes = 2048 \
                          WHERE volume_id = 'vol-bff-core'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
                conflict: true,
            },
        ];
        for case in cases {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            seed_bff_core_resize_volume(&pool, "node-bff-core", "vol-bff-core").await;
            for statement in case.setup {
                sqlx::query(*statement).execute(&pool).await.unwrap();
            }
            let (capacity_before, marker_before, owner_before): (i64, Option<i64>, Option<String>) =
                sqlx::query_as(
                    "SELECT v.capacity_bytes, vds.resize_to_bytes, vds.resize_operation_id \
                 FROM volumes v JOIN volume_desired_state vds ON v.volume_id = vds.volume_id \
                 WHERE v.volume_id = 'vol-bff-core'",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
            let service = power_service(&pool);
            let error = service
                .mutate_volume(
                    "vol-bff-core".into(),
                    "resize".into(),
                    false,
                    Some(case.resize_bytes),
                    case.expected_generation,
                    None,
                    "user-1".into(),
                )
                .await
                .expect_err(case.name);
            assert_bff_core_resize_refused_without_side_effects(
                &pool,
                "vol-bff-core",
                error,
                case.conflict,
                capacity_before,
                marker_before,
                owner_before.as_deref(),
                case.name,
            )
            .await;
        }
    }

    #[tokio::test]
    async fn mutate_volume_core_resize_refuses_unsafe_volume_id() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_core_resize_volume(&pool, "node-bff-unsafe", "bad/id").await;
        let service = power_service(&pool);
        let error = service
            .mutate_volume(
                "bad/id".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                "user-1".into(),
            )
            .await
            .expect_err("unsafe volume id must be refused");
        assert!(
            matches!(&error, BffError::BadRequest(message) if message.contains("safe volume id")),
            "unexpected error: {error:?}"
        );
        assert_bff_core_resize_refused_without_side_effects(
            &pool,
            "bad/id",
            error,
            false,
            1024,
            None,
            None,
            "unsafe volume id",
        )
        .await;
    }

    #[tokio::test]
    async fn mutate_volume_core_resize_attached_stopped_forwards_owner_and_replays() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_core_resize_volume(&pool, "node-bff-att", "vol-bff-att").await;
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name) \
             VALUES ('vm-bff-att', 'node-bff-att', 'vm-bff-att')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES ('vm-bff-att', 1, 'Stopped', 'node-bff-att')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES ('vm-bff-att', 1, 'Stopped', 'healthy', 'node-bff-att', 'Stopped')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE volume_desired_state SET attached_vm_id = 'vm-bff-att' \
             WHERE volume_id = 'vol-bff-att'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let resize_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recording = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: resize_calls.clone(),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
            }),
        );
        recording
            .mutate_volume(
                "vol-bff-att".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                "user-1".into(),
            )
            .await
            .expect("stopped-attached Core resize must be admitted");
        let calls = resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].attached_vm_id, "vm-bff-att");
        assert_eq!(calls[0].backend_class, "local");
        assert_eq!(calls[0].volume_kind, "data");

        let service = power_service(&pool);
        let ticket = audit_ticket("volume.resize", "volume", "vol-bff-att");
        let response = service
            .mutate_volume_with_audit(
                "vol-bff-att".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("stopped-attached Core resize must journal");
        assert!(response.accepted);
        assert!(ticket.was_committed());
        let (operation_id, correlation): (String, Option<String>) = sqlx::query_as(
            "SELECT operation_id, correlation_id FROM operations \
             WHERE operation_type = 'ResizeVolume' AND resource_id = 'vol-bff-att'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            correlation.as_deref(),
            Some("size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-bff-att")
        );
        let in_flight = service
            .mutate_volume(
                "vol-bff-att".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                "user-1".into(),
            )
            .await
            .expect_err("in-flight attached resize must conflict at the BFF");
        assert!(
            matches!(&in_flight, BffError::Conflict(message) if message.contains(&operation_id)),
            "unexpected BFF in-flight refusal: {in_flight:?}"
        );
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            operations, 1,
            "in-flight refusal must not journal a second operation"
        );
    }

    async fn seed_bff_online_running_volume(
        pool: &StorePool,
        node_id: &str,
        volume_id: &str,
        vm_id: &str,
    ) {
        seed_bff_core_resize_volume(pool, node_id, volume_id).await;
        sqlx::query(
            "INSERT INTO node_feature_capabilities (node_id, capabilities_json) VALUES (?, ?)",
        )
        .bind(node_id)
        .bind(r#"["online-volume-resize"]"#)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(node_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES (?, 1, 'Running', ?)",
        )
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES (?, 1, 'Running', 'healthy', ?, 'Running')",
        )
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("UPDATE volume_desired_state SET attached_vm_id = ? WHERE volume_id = ?")
            .bind(vm_id)
            .bind(volume_id)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn mutate_volume_online_resize_default_off_gate_refuses_before_journal() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_running_volume(
            &pool,
            "node-bff-online-off",
            "vol-bff-online-off",
            "vm-bff-online-off",
        )
        .await;
        let service = power_service(&pool);
        let ticket = audit_ticket("volume.resize", "volume", "vol-bff-online-off");
        let error = service
            .mutate_volume_with_online_and_audit(
                "vol-bff-online-off".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                true,
                Some("disk-online".into()),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect_err("default-off online resize gate must refuse");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 501);
                assert_eq!(code, "FEATURE_UNAVAILABLE");
                assert!(message.contains("online-volume-resize"));
            }
            other => panic!("expected FEATURE_UNAVAILABLE ClusterApi, got {other:?}"),
        }
        assert!(!ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 0);
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operations, 0, "default-off refusal must journal nothing");
        let (marker, owner): (Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-bff-online-off'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, None);
        assert_eq!(owner, None);
    }

    #[tokio::test]
    async fn mutate_volume_online_resize_refuses_missing_or_stale_capability_before_journal() {
        let cases: [(&str, &str); 5] = [
            (
                "missing capability row",
                "DELETE FROM node_feature_capabilities WHERE node_id = 'node-bff-online-cap'",
            ),
            (
                "empty capability report",
                "UPDATE node_feature_capabilities SET capabilities_json = '[]' \
                 WHERE node_id = 'node-bff-online-cap'",
            ),
            (
                "stale/other capability only",
                r#"UPDATE node_feature_capabilities SET capabilities_json = '["online-volume-resize-v2"]' WHERE node_id = 'node-bff-online-cap'"#,
            ),
            (
                "case-mismatched capability",
                r#"UPDATE node_feature_capabilities SET capabilities_json = '["Online-Volume-Resize"]' WHERE node_id = 'node-bff-online-cap'"#,
            ),
            (
                "malformed capability JSON",
                "UPDATE node_feature_capabilities SET capabilities_json = 'not-json' \
                 WHERE node_id = 'node-bff-online-cap'",
            ),
        ];
        for (label, setup) in cases {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            seed_bff_online_running_volume(
                &pool,
                "node-bff-online-cap",
                "vol-bff-online-cap",
                "vm-bff-online-cap",
            )
            .await;
            sqlx::query(setup).execute(&pool).await.unwrap();
            let service = power_service(&pool).with_online_volume_resize_enabled(true);
            let ticket = audit_ticket("volume.resize", "volume", "vol-bff-online-cap");
            let error = service
                .mutate_volume_with_online_and_audit(
                    "vol-bff-online-cap".into(),
                    "resize".into(),
                    false,
                    Some(2048),
                    Some(1),
                    None,
                    true,
                    Some("disk-online".into()),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err(label);
            match &error {
                BffError::ClusterApi {
                    status,
                    code,
                    message,
                } => {
                    assert_eq!(*status, 501, "{label}");
                    assert_eq!(code, "FEATURE_UNAVAILABLE", "{label}");
                    assert!(
                        message.contains("online-volume-resize"),
                        "{label}: unexpected message {message:?}"
                    );
                }
                other => panic!("{label}: expected FEATURE_UNAVAILABLE ClusterApi, got {other:?}"),
            }
            assert!(!ticket.was_committed(), "{label}: no audit commit");
            assert_bff_core_resize_refused_without_side_effects(
                &pool,
                "vol-bff-online-cap",
                BffError::BadRequest(String::new()),
                false,
                1024,
                None,
                None,
                label,
            )
            .await;
        }
    }

    #[tokio::test]
    async fn mutate_volume_online_resize_refuses_malformed_and_partial_fields_before_lookup() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_running_volume(
            &pool,
            "node-bff-online-bad",
            "vol-bff-online-bad",
            "vm-bff-online-bad",
        )
        .await;
        let service = power_service(&pool).with_online_volume_resize_enabled(true);
        let cases: Vec<(&str, String, bool, Option<String>)> = vec![
            ("online missing attachment_id", "resize".into(), true, None),
            (
                "online empty attachment_id",
                "resize".into(),
                true,
                Some(String::new()),
            ),
            (
                "online unsafe attachment_id",
                "resize".into(),
                true,
                Some("../disk".into()),
            ),
            (
                "attachment_id without online",
                "resize".into(),
                false,
                Some("disk-online".into()),
            ),
            (
                "online attach attachment_id derived from volume",
                "attach".into(),
                true,
                Some("vol-bff-online-bad".into()),
            ),
            (
                "attachment_id on snapshot action",
                "snapshot".into(),
                false,
                Some("disk-online".into()),
            ),
        ];
        for (label, action, online, attachment_id) in cases {
            let ticket = audit_ticket("volume.resize", "volume", "vol-bff-online-bad");
            let error = service
                .mutate_volume_with_online_and_audit(
                    "vol-bff-online-bad".into(),
                    action,
                    false,
                    Some(2048),
                    Some(1),
                    None,
                    online,
                    attachment_id,
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err(label);
            assert!(
                matches!(&error, BffError::BadRequest(message) if message.contains("online") || message.contains("attachment_id")),
                "{label}: expected BadRequest online-field refusal, got {error:?}"
            );
            assert!(!ticket.was_committed(), "{label}: no audit commit");
            assert_eq!(outbox_rows(&pool).await, 0, "{label}: no outbox row");
        }
        // Validation happens before lookup: malformed online fields on a missing
        // volume are still a BadRequest, never a lookup/NotFound side effect.
        let missing = service
            .mutate_volume_with_online_and_audit(
                "vol-missing".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                true,
                None,
                "user-1".into(),
                None,
            )
            .await
            .expect_err("malformed online fields on missing volume");
        assert!(matches!(missing, BffError::BadRequest(_)));
        assert_bff_core_resize_refused_without_side_effects(
            &pool,
            "vol-bff-online-bad",
            BffError::BadRequest(String::new()),
            false,
            1024,
            None,
            None,
            "malformed online fields",
        )
        .await;
    }

    #[tokio::test]
    async fn mutate_volume_online_resize_gate_enabled_forwards_exact_fields_and_journals() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_running_volume(
            &pool,
            "node-bff-online-ok",
            "vol-bff-online-ok",
            "vm-bff-online-ok",
        )
        .await;
        let resize_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recording = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: resize_calls.clone(),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
            }),
        )
        .with_online_volume_resize_enabled(true);
        recording
            .mutate_volume_with_online_and_audit(
                "vol-bff-online-ok".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                true,
                Some("disk-online-ok".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect("gate-enabled online resize forwards to lifecycle");
        let calls = resize_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert!(call.online);
        assert_eq!(call.attachment_id, "disk-online-ok");
        assert_eq!(call.attached_vm_id, "vm-bff-online-ok");
        assert_eq!(call.new_size_bytes, 2048);
        assert_eq!(call.current_size_bytes, 1024);
        assert_eq!(call.expected_generation, 1);
        assert_eq!(call.backend_class, "local");
        assert_eq!(call.owner_id, "owner-core");
        assert_eq!(call.volume_kind, "data");

        let online_lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            chv_controlplane_store::NodeRepository::new(pool.clone()),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            chv_controlplane_store::EventRepository::new(pool.clone()),
            chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
        )
        .with_online_volume_resize_enabled(true);
        let service =
            ControlPlaneMutationService::new(pool.clone(), std::sync::Arc::new(online_lifecycle))
                .with_online_volume_resize_enabled(true);
        let ticket = audit_ticket("volume.resize", "volume", "vol-bff-online-ok");
        let response = service
            .mutate_volume_with_online_and_audit(
                "vol-bff-online-ok".into(),
                "resize".into(),
                false,
                Some(2048),
                Some(1),
                None,
                true,
                Some("disk-online-ok".into()),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("gate-enabled online resize journals");
        assert!(response.accepted);
        assert!(ticket.was_committed());
        let (operation_id, correlation): (String, Option<String>) = sqlx::query_as(
            "SELECT operation_id, correlation_id FROM operations \
             WHERE operation_type = 'ResizeVolume' AND resource_id = 'vol-bff-online-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            correlation.as_deref(),
            Some(
                "size=2048;volume-resize-authority=core-managed;attached_vm_id=vm-bff-online-ok;online=true;attachment_id=disk-online-ok"
            )
        );
        let (marker, owner): (Option<i64>, Option<String>) = sqlx::query_as(
            "SELECT resize_to_bytes, resize_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-bff-online-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, Some(2048));
        assert_eq!(owner.as_deref(), Some(operation_id.as_str()));
    }

    #[tokio::test]
    async fn mutate_volume_online_resize_gate_enabled_refuses_authority_state_and_format() {
        struct Case {
            name: &'static str,
            setup: &'static [&'static str],
            expected_generation: Option<u64>,
            resize_bytes: u64,
        }
        let cases = [
            Case {
                name: "legacy authority",
                setup: &["UPDATE node_inventory SET authority_mode = 'legacy' \
                          WHERE node_id = 'node-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "NULL authority",
                setup: &["UPDATE node_inventory SET authority_mode = NULL \
                          WHERE node_id = 'node-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "core-native authority",
                setup: &["UPDATE node_inventory SET authority_mode = 'core-native' \
                          WHERE node_id = 'node-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "unknown authority",
                setup: &["UPDATE node_inventory SET authority_mode = 'bogus' \
                          WHERE node_id = 'node-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "detached volume",
                setup: &["UPDATE volume_desired_state SET attached_vm_id = NULL \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "desired stopped",
                setup: &[
                    "UPDATE vm_desired_state SET desired_power_state = 'Stopped' \
                          WHERE vm_id = 'vm-bff-online-refuse'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "observed paused",
                setup: &[
                    "UPDATE vm_observed_state SET observed_power_state = 'Paused', \
                          runtime_status = 'Paused' WHERE vm_id = 'vm-bff-online-refuse'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "observed unknown",
                setup: &[
                    "UPDATE vm_observed_state SET observed_power_state = 'unknown' \
                          WHERE vm_id = 'vm-bff-online-refuse'",
                ],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "observed null",
                setup: &["UPDATE vm_observed_state SET observed_power_state = NULL \
                          WHERE vm_id = 'vm-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "missing attached VM row",
                setup: &["DELETE FROM vms WHERE vm_id = 'vm-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "non-local class",
                setup: &["UPDATE volumes SET storage_class = 'lvm' \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "nfs class",
                setup: &["UPDATE volumes SET storage_class = 'nfs' \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "qcow2 image",
                setup: &["UPDATE volumes SET image_type = 'qcow2' \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "export provenance",
                setup: &["UPDATE volumes SET export_ref = 'exp-online' \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "boot kind",
                setup: &["UPDATE volumes SET volume_kind = 'boot' \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
            Case {
                name: "equal size",
                setup: &[],
                expected_generation: Some(1),
                resize_bytes: 1024,
            },
            Case {
                name: "shrink",
                setup: &[],
                expected_generation: Some(1),
                resize_bytes: 512,
            },
            Case {
                name: "missing expected_generation",
                setup: &[],
                expected_generation: None,
                resize_bytes: 2048,
            },
            Case {
                name: "zero expected_generation",
                setup: &[],
                expected_generation: Some(0),
                resize_bytes: 2048,
            },
            Case {
                name: "stale expected_generation",
                setup: &[],
                expected_generation: Some(2),
                resize_bytes: 2048,
            },
            Case {
                name: "pending resize marker",
                setup: &["UPDATE volume_desired_state SET resize_to_bytes = 2048 \
                          WHERE volume_id = 'vol-bff-online-refuse'"],
                expected_generation: Some(1),
                resize_bytes: 2048,
            },
        ];
        for case in cases {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            seed_bff_online_running_volume(
                &pool,
                "node-bff-online-refuse",
                "vol-bff-online-refuse",
                "vm-bff-online-refuse",
            )
            .await;
            for statement in case.setup {
                sqlx::query(*statement).execute(&pool).await.unwrap();
            }
            let (capacity_before, marker_before, owner_before): (i64, Option<i64>, Option<String>) =
                sqlx::query_as(
                    "SELECT v.capacity_bytes, vds.resize_to_bytes, vds.resize_operation_id \
                     FROM volumes v JOIN volume_desired_state vds \
                       ON v.volume_id = vds.volume_id \
                     WHERE v.volume_id = 'vol-bff-online-refuse'",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
            let service = power_service(&pool).with_online_volume_resize_enabled(true);
            let ticket = audit_ticket("volume.resize", "volume", "vol-bff-online-refuse");
            let error = service
                .mutate_volume_with_online_and_audit(
                    "vol-bff-online-refuse".into(),
                    "resize".into(),
                    false,
                    Some(case.resize_bytes),
                    case.expected_generation,
                    None,
                    true,
                    Some("disk-online".into()),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err(case.name);
            assert!(
                matches!(error, BffError::BadRequest(_) | BffError::Conflict(_)),
                "{}: expected BadRequest/Conflict, got {error:?}",
                case.name
            );
            assert!(!ticket.was_committed(), "{}: no audit commit", case.name);
            assert_eq!(outbox_rows(&pool).await, 0, "{}: no outbox", case.name);
            assert_bff_core_resize_refused_without_side_effects(
                &pool,
                "vol-bff-online-refuse",
                BffError::BadRequest(String::new()),
                false,
                capacity_before,
                marker_before,
                owner_before.as_deref(),
                case.name,
            )
            .await;
        }
    }

    #[tokio::test]
    async fn mutate_volume_legacy_resize_accepts_optional_expected_generation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_volume(&pool, "node-bff-legacy", "vol-bff-legacy").await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES ('node-bff-legacy', 'x86_64', 1, 1024, 'legacy')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service = power_service(&pool);
        let ticket = audit_ticket("volume.resize", "volume", "vol-bff-legacy");
        let response = service
            .mutate_volume_with_audit(
                "vol-bff-legacy".into(),
                "resize".into(),
                false,
                Some(4096),
                Some(1),
                None,
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("legacy resize accepts an optional expected_generation");
        assert!(response.accepted);
        assert!(ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 1);
        let (marker, owner, correlation, expected): (
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT vds.resize_to_bytes, vds.resize_operation_id, o.correlation_id, \
                    o.expected_generation \
             FROM volume_desired_state vds \
             JOIN operations o ON o.resource_id = vds.volume_id \
             WHERE vds.volume_id = 'vol-bff-legacy' \
               AND o.operation_type = 'ResizeVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(marker, Some(4096));
        assert_eq!(owner, None, "legacy resize remains ownerless");
        assert_eq!(correlation.as_deref(), Some("size=4096"));
        assert_eq!(
            expected, None,
            "legacy journal row has no Core expected_generation"
        );
    }

    #[tokio::test]
    async fn mutate_volume_null_authority_resize_uses_legacy_path() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_volume(&pool, "node-bff-null", "vol-bff-null").await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES ('node-bff-null', 'x86_64', 1, 1024, NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service = power_service(&pool);
        let response = service
            .mutate_volume(
                "vol-bff-null".into(),
                "resize".into(),
                false,
                Some(4096),
                Some(1),
                None,
                "user-1".into(),
            )
            .await
            .expect("NULL authority keeps the fail-open legacy resize path");
        assert!(response.accepted);
        let (owner, correlation, expected): (Option<String>, Option<String>, Option<i64>) =
            sqlx::query_as(
                "SELECT vds.resize_operation_id, o.correlation_id, o.expected_generation \
                 FROM volume_desired_state vds \
                 JOIN operations o ON o.resource_id = vds.volume_id \
                 WHERE vds.volume_id = 'vol-bff-null' \
                   AND o.operation_type = 'ResizeVolume'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(owner, None, "NULL authority uses legacy ownerless marker");
        assert_eq!(correlation.as_deref(), Some("size=4096"));
        assert_eq!(expected, None);
    }

    /// Row 3: the BFF restore path keeps legacy HTTP compatibility. Absence
    /// (`None`), explicit zero, and an ignored positive value on an explicit
    /// legacy node all journal E = NULL while preserving the snapshot name and
    /// restore marker.
    #[tokio::test]
    async fn restore_volume_snapshot_legacy_expected_generation_is_optional() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = power_service(&pool);

        for (idx, requested) in [None, Some(0), Some(7)].into_iter().enumerate() {
            let node_id = format!("node-bff-restore-legacy-{idx}");
            let volume_id = format!("vol-bff-restore-legacy-{idx}");
            seed_volume(&pool, &node_id, &volume_id).await;
            sqlx::query(
                "INSERT INTO node_inventory \
                 (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
                 VALUES (?, 'x86_64', 1, 1024, 'legacy')",
            )
            .bind(&node_id)
            .execute(&pool)
            .await
            .unwrap();

            let response = service
                .restore_volume_snapshot(
                    volume_id.clone(),
                    "snap-legacy".into(),
                    requested,
                    "user-1".into(),
                )
                .await
                .unwrap_or_else(|e| panic!("legacy restore with {requested:?} must accept: {e:?}"));
            assert!(response.accepted);

            let (expected_generation, correlation_id, operation_id): (
                Option<i64>,
                Option<String>,
                String,
            ) = sqlx::query_as(
                "SELECT expected_generation, correlation_id, operation_id \
                 FROM operations \
                 WHERE operation_type = 'RestoreVolume' AND resource_id = ?",
            )
            .bind(&volume_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                expected_generation, None,
                "legacy restore with {requested:?} must journal E = NULL"
            );
            assert_eq!(correlation_id.as_deref(), Some("snap-legacy"));
            let (snapshot_op, snapshot_name, snapshot_operation_id): (
                Option<String>,
                Option<String>,
                Option<String>,
            ) = sqlx::query_as(
                "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
                 FROM volume_desired_state WHERE volume_id = ?",
            )
            .bind(&volume_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(snapshot_op.as_deref(), Some("restore"));
            assert_eq!(snapshot_name.as_deref(), Some("snap-legacy"));
            assert_eq!(
                snapshot_operation_id.as_deref(),
                Some(operation_id.as_str())
            );
        }
    }

    /// Row 3: a Core-managed restore requires a positive generation at the
    /// lifecycle boundary, which the BFF exposes as a caller error before any
    /// journal or state write.
    #[tokio::test]
    async fn restore_volume_snapshot_core_requires_positive_expected_generation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_core_resize_volume(&pool, "node-bff-restore-core", "vol-bff-restore-core").await;
        let service = power_service(&pool);

        for requested in [None, Some(0)] {
            let err = service
                .restore_volume_snapshot(
                    "vol-bff-restore-core".into(),
                    "snap-core".into(),
                    requested,
                    "user-1".into(),
                )
                .await
                .expect_err("Core restore without positive generation must be refused");
            match err {
                BffError::BadRequest(message) => assert!(
                    message.contains("positive expected_generation"),
                    "unexpected message: {message}"
                ),
                other => panic!("expected BadRequest, got {other:?}"),
            }
            let operations: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM operations WHERE operation_type = 'RestoreVolume'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(operations, 0, "{requested:?}: no journal row");
            assert_eq!(outbox_rows(&pool).await, 0, "{requested:?}: no outbox row");
        }
    }

    /// Row 3: values that cannot fit the durable signed journal column are a
    /// caller error at the BFF seam, before any lookup or lifecycle call.
    #[tokio::test]
    async fn restore_volume_snapshot_rejects_unrepresentable_expected_generation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = power_service(&pool);
        let err = service
            .restore_volume_snapshot(
                "vol-bff-restore-overflow".into(),
                "snap-overflow".into(),
                Some(u64::MAX),
                "user-1".into(),
            )
            .await
            .expect_err("u64::MAX cannot be journaled as i64");
        match err {
            BffError::BadRequest(message) => assert!(
                message.contains("signed 64-bit"),
                "unexpected message: {message}"
            ),
            other => panic!("expected BadRequest, got {other:?}"),
        }
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    /// Row 4: the BFF restore-snapshot seam forwards the optional observed VM
    /// desired generation into the proto request verbatim (`Some(1)` -> 1) and
    /// keeps legacy callers compatible (`None` -> 0). The lifecycle resolves
    /// authority/provenance and decides whether a positive value is required.
    #[tokio::test]
    async fn restore_snapshot_forwards_expected_generation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-bff-restore-snapshot', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) \
             VALUES ('vm-bff-restore-snapshot', 'vm', 'node-bff-restore-snapshot')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let restore_snapshot_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: restore_snapshot_calls.clone(),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        for requested in [Some(1), None, Some(7)] {
            let response = service
                .restore_snapshot(
                    "vm-bff-restore-snapshot".into(),
                    "/var/lib/chv/vms/vm-bff-restore-snapshot/snapshots/snap-1".into(),
                    requested,
                    "user-1".into(),
                )
                .await
                .unwrap_or_else(|e| panic!("restore with {requested:?} must dispatch: {e:?}"));
            assert!(response.accepted);
            assert_eq!(response.vm_id, "vm-bff-restore-snapshot");
        }

        let calls = restore_snapshot_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 3, "all restores dispatched: {calls:?}");
        let expected = [1, 0, 7];
        for (call, forwarded) in calls.iter().zip(expected) {
            assert_eq!(call.expected_generation, forwarded);
            assert_eq!(call.node_id, "node-bff-restore-snapshot");
            assert_eq!(call.vm_id, "vm-bff-restore-snapshot");
            assert_eq!(
                call.source,
                "/var/lib/chv/vms/vm-bff-restore-snapshot/snapshots/snap-1"
            );
            let meta = call.meta.as_ref().expect("request meta");
            assert_eq!(meta.target_node_id, "node-bff-restore-snapshot");
            assert_eq!(meta.requested_by, "user-1");
        }
        let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            operations, 0,
            "recording lifecycle performs no journal writes"
        );
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    /// Row 4: a lifecycle stub returning `FailedPrecondition` reaches the
    /// mutation-service caller as a typed 409 `Conflict`, not a 500 Internal.
    /// This exercises the production `ControlPlaneMutationService::map_ack`
    /// path that the route tests (which stub `MutationService` directly) do
    /// not cover.
    #[tokio::test]
    async fn restore_snapshot_failed_precondition_surfaces_as_conflict() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-bff-restore-precondition', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) \
             VALUES ('vm-bff-restore-precondition', 'vm', 'node-bff-restore-precondition')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let restore_snapshot_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: restore_snapshot_calls.clone(),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: Some(
                    "vm vm-bff-restore-precondition has no owning node; \
                     snapshot restore authority cannot be proven"
                        .into(),
                ),
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let err = service
            .restore_snapshot(
                "vm-bff-restore-precondition".into(),
                "/var/lib/chv/vms/vm-bff-restore-precondition/snapshots/snap-1".into(),
                Some(1),
                "user-1".into(),
            )
            .await
            .expect_err("FailedPrecondition must surface as a typed error");
        match &err {
            BffError::Conflict(message) => assert!(
                message.contains("no owning node"),
                "typed message must survive map_ack: {message}"
            ),
            other => panic!("expected BffError::Conflict, got {other:?}"),
        }
        assert_eq!(
            restore_snapshot_calls.lock().unwrap().len(),
            1,
            "the lifecycle RPC was dispatched exactly once"
        );
        let response = err.into_response();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::CONFLICT,
            "failed precondition must be HTTP 409, not 500"
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(body["code"], serde_json::json!("CONFLICT"));
    }

    /// Row 4: values that cannot fit the durable signed journal column are a
    /// caller error at the BFF seam, before any lookup, journal row, outbox
    /// row, or lifecycle dispatch.
    #[tokio::test]
    async fn restore_snapshot_rejects_unrepresentable_expected_generation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let restore_snapshot_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: restore_snapshot_calls.clone(),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let err = service
            .restore_snapshot(
                "vm-bff-restore-overflow".into(),
                "/var/lib/chv/vms/vm-bff-restore-overflow/snapshots/snap-1".into(),
                Some(u64::MAX),
                "user-1".into(),
            )
            .await
            .expect_err("u64::MAX cannot be journaled as i64");
        match err {
            BffError::BadRequest(message) => assert!(
                message.contains("signed 64-bit"),
                "unexpected message: {message}"
            ),
            other => panic!("expected BadRequest, got {other:?}"),
        }
        assert!(
            restore_snapshot_calls.lock().unwrap().is_empty(),
            "an unrepresentable generation must not dispatch a lifecycle RPC"
        );
        let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operations, 0, "no operation row");
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    #[tokio::test]
    async fn restore_snapshot_forwards_restore_options_and_rejects_invalid_before_dispatch() {
        use chv_common::restore_options::{MemoryRestoreMode, RestoreOptions};

        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-bff-restore-options', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) \
             VALUES ('vm-bff-restore-options', 'vm', 'node-bff-restore-options')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let restore_snapshot_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: restore_snapshot_calls.clone(),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let source = "/var/lib/chv/vms/vm-bff-restore-options/snapshots/snap-1".to_string();
        let cases = [
            (
                RestoreOptions {
                    prefault: Some(true),
                    memory_restore_mode: Some(MemoryRestoreMode::Copy),
                },
                Some(true),
                proto::MemoryRestoreMode::Copy as i32,
            ),
            (
                RestoreOptions {
                    prefault: Some(false),
                    memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
                },
                Some(false),
                proto::MemoryRestoreMode::Ondemand as i32,
            ),
            (
                RestoreOptions::default(),
                None,
                proto::MemoryRestoreMode::Unspecified as i32,
            ),
        ];
        for (options, expected_prefault, expected_mode) in cases {
            service
                .restore_snapshot_with_options_and_audit(
                    "vm-bff-restore-options".into(),
                    source.clone(),
                    Some(1),
                    options,
                    "user-1".into(),
                    None,
                )
                .await
                .expect("valid restore options must dispatch");
            let calls = restore_snapshot_calls.lock().unwrap().clone();
            let request = calls.last().expect("captured restore request");
            assert_eq!(request.prefault, expected_prefault, "{options:?}");
            assert_eq!(request.memory_restore_mode, expected_mode, "{options:?}");
        }

        let calls_before = restore_snapshot_calls.lock().unwrap().len();
        let error = service
            .restore_snapshot_with_options_and_audit(
                "vm-bff-restore-options".into(),
                source,
                Some(1),
                RestoreOptions {
                    prefault: Some(true),
                    memory_restore_mode: Some(MemoryRestoreMode::OnDemand),
                },
                "user-1".into(),
                None,
            )
            .await
            .expect_err("invalid restore options must be rejected");
        assert!(
            matches!(&error, BffError::BadRequest(message)
                if message.contains("'prefault' cannot be combined with 'memory_restore_mode=ondemand'")),
            "unexpected error: {error:?}"
        );
        assert_eq!(
            restore_snapshot_calls.lock().unwrap().len(),
            calls_before,
            "invalid options must not dispatch a lifecycle RPC"
        );
        let operations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operations, 0);
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    #[tokio::test]
    async fn clone_volume_commits_the_ticket_with_the_target_transaction() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_volume(&pool, "node-clone", "vol-source").await;
        sqlx::query(
            "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES ('node-clone', 'x86_64', 1, 1024, 'legacy')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service = power_service(&pool);
        let ticket = audit_ticket("volume.clone", "volume", "vol-clone-target");

        service
            .clone_volume_with_audit(
                "vol-source".into(),
                "vol-clone-target".into(),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("the adopted clone must succeed");

        assert!(
            ticket.was_committed(),
            "the clone target transaction must commit the evidence"
        );
        assert_eq!(outbox_rows(&pool).await, 1, "one outbox row per request");
        let target: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-clone-target'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(target, 1, "the target volume was materialized");
    }

    #[tokio::test]
    async fn mutate_node_pause_commits_the_ticket_with_the_intent() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-pause', 'host', 'host')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO node_desired_state \
             (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
             VALUES ('node-pause', 1, 'TenantReady', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'), 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service = power_service(&pool);
        let ticket = audit_ticket("node.mutate", "node", "node-pause");

        let response = service
            .mutate_node_with_audit(
                "node-pause".into(),
                "pause_scheduling".into(),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("the adopted node pause must succeed");

        assert!(
            ticket.was_committed(),
            "the node intent transaction must commit the evidence"
        );
        assert_eq!(outbox_rows(&pool).await, 1, "one outbox row per request");
        let paused: Option<i64> = sqlx::query_scalar(
            "SELECT scheduling_paused FROM node_desired_state WHERE node_id = 'node-pause'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(paused, Some(1), "the pause intent was written");
        let (status, error_code, error_message, completed_at, dispatch_attempts): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
        ) = sqlx::query_as(
            "SELECT status, error_code, error_message, completed_at, dispatch_attempts \
             FROM operations WHERE operation_id = ?",
        )
        .bind(&response.task_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Succeeded");
        assert_eq!(error_code, None);
        assert_eq!(error_message, None);
        assert!(completed_at.is_some());
        assert_eq!(dispatch_attempts, 0);
    }

    #[tokio::test]
    async fn mutate_node_controls_all_terminalize_succeeded_with_committed_audit() {
        let actions = [
            (
                "pause_scheduling",
                "PauseNodeScheduling",
                "TenantReady",
                "active",
                false,
                None,
            ),
            (
                "resume_scheduling",
                "ResumeNodeScheduling",
                "TenantReady",
                "cordoned",
                true,
                None,
            ),
            ("drain", "DrainNode", "TenantReady", "active", false, None),
            (
                "enter_maintenance",
                "EnterMaintenance",
                "TenantReady",
                "active",
                false,
                None,
            ),
            (
                "exit_maintenance",
                "ExitMaintenance",
                "Maintenance",
                "maintenance",
                false,
                Some("upgrade"),
            ),
        ];

        for (index, (action, operation_type, state, membership, paused, reason)) in
            actions.into_iter().enumerate()
        {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            let node_id = format!("node-bff-ctl-{index}");
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name, membership_state) \
                 VALUES (?, 'host', 'host', ?)",
            )
            .bind(&node_id)
            .bind(membership)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_desired_state \
                 (node_id, desired_generation, desired_state, state_reason, requested_at, \
                  updated_at, scheduling_paused) \
                 VALUES (?, 1, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'), ?)",
            )
            .bind(&node_id)
            .bind(state)
            .bind(reason)
            .bind(paused)
            .execute(&pool)
            .await
            .unwrap();
            // Exit-maintenance requires fresh observed state and inventory.
            sqlx::query(
                "INSERT INTO node_observed_state \
                 (node_id, observed_generation, observed_state, health_status, runtime_status, \
                  last_seen_at) \
                 VALUES (?, 1, 'TenantReady', 'healthy', 'Running', \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
            )
            .bind(&node_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_inventory \
                 (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
                 VALUES (?, 'x86_64', 8, 8192, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
            )
            .bind(&node_id)
            .execute(&pool)
            .await
            .unwrap();

            let service = power_service(&pool);
            let ticket = audit_ticket("node.mutate", "node", &node_id);
            let response = service
                .mutate_node_with_audit(
                    node_id.clone(),
                    action.into(),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .unwrap_or_else(|e| panic!("{action}: BFF node control failed: {e:?}"));
            assert!(response.accepted, "{action}: accepted ack");
            assert!(
                ticket.was_committed(),
                "{action}: intent transaction must commit the audit evidence"
            );
            assert_eq!(
                outbox_rows(&pool).await,
                1,
                "{action}: one outbox row per request"
            );

            let (status, error_code, error_message, completed_at, dispatch_attempts): (
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                i64,
            ) = sqlx::query_as(
                "SELECT status, error_code, error_message, completed_at, dispatch_attempts \
                 FROM operations WHERE operation_id = ?",
            )
            .bind(&response.task_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(status, "Succeeded", "{action}: operation status");
            assert_eq!(error_code, None, "{action}: no error_code");
            assert_eq!(error_message, None, "{action}: no error_message");
            assert!(completed_at.is_some(), "{action}: completed_at stamped");
            assert_eq!(
                dispatch_attempts, 0,
                "{action}: no fabricated agent dispatch attempt"
            );
            let claimed: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM operations \
                 WHERE resource_kind = 'node' AND resource_id = ? AND operation_type = ? \
                   AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')",
            )
            .bind(&node_id)
            .bind(operation_type)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(claimed, 0, "{action}: nothing left claimable");
        }
    }

    #[tokio::test]
    async fn mutate_node_controls_fresh_auto_retry_reconciles_stale_rows_for_all_five() {
        let actions = [
            (
                "pause_scheduling",
                "PauseNodeScheduling",
                "TenantReady",
                "active",
                false,
                None,
            ),
            (
                "resume_scheduling",
                "ResumeNodeScheduling",
                "TenantReady",
                "cordoned",
                true,
                None,
            ),
            ("drain", "DrainNode", "TenantReady", "active", false, None),
            (
                "enter_maintenance",
                "EnterMaintenance",
                "TenantReady",
                "active",
                false,
                None,
            ),
            (
                "exit_maintenance",
                "ExitMaintenance",
                "Maintenance",
                "maintenance",
                false,
                Some("upgrade"),
            ),
        ];

        for (index, (action, operation_type, state, membership, paused, reason)) in
            actions.into_iter().enumerate()
        {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            let node_id = format!("node-bff-retry-{index}");
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name, membership_state) \
                 VALUES (?, 'host', 'host', ?)",
            )
            .bind(&node_id)
            .bind(membership)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_desired_state \
                 (node_id, desired_generation, desired_state, state_reason, requested_at, \
                  updated_at, scheduling_paused) \
                 VALUES (?, 1, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'), ?)",
            )
            .bind(&node_id)
            .bind(state)
            .bind(reason)
            .bind(paused)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_observed_state \
                 (node_id, observed_generation, observed_state, health_status, runtime_status, \
                  last_seen_at) \
                 VALUES (?, 1, 'TenantReady', 'healthy', 'Running', \
                         strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
            )
            .bind(&node_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO node_inventory \
                 (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
                 VALUES (?, 'x86_64', 8, 8192, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
            )
            .bind(&node_id)
            .execute(&pool)
            .await
            .unwrap();

            let pending_id = format!("{operation_type}-stale-pending-{index}");
            let accepted_id = format!("{operation_type}-stale-accepted-{index}");
            let failed_id = format!("{operation_type}-stale-failed-{index}");
            for (id, status, error_code) in [
                (pending_id.as_str(), "Pending", None),
                (accepted_id.as_str(), "Accepted", None),
                (failed_id.as_str(), "Failed", Some("DISPATCH_FAILED")),
            ] {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                      status, error_code, error_message, requested_by, completed_at, \
                      requested_at, created_at, updated_at) \
                     VALUES (?, ?, 'node', ?, ?, ?, ?, \
                             CASE WHEN ? IS NULL THEN NULL ELSE 'legacy failure' END, \
                             'legacy', \
                             CASE WHEN ? = 'Failed' THEN '2026-01-01T00:00:00Z' ELSE NULL END, \
                             '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                             '2026-01-01T00:00:00Z')",
                )
                .bind(id)
                .bind(format!("legacy:{id}"))
                .bind(&node_id)
                .bind(operation_type)
                .bind(status)
                .bind(error_code)
                .bind(error_code)
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
            }

            let service = power_service(&pool);
            let ticket = audit_ticket("node.mutate", "node", &node_id);
            let response = service
                .mutate_node_with_audit(
                    node_id.clone(),
                    action.into(),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .unwrap_or_else(|e| panic!("{action}: BFF fresh retry failed: {e:?}"));
            assert!(response.accepted, "{action}: accepted ack");
            assert_eq!(
                response.task_id, failed_id,
                "{action}: ack must report the newest recorded retryable row"
            );
            assert!(
                ticket.was_committed(),
                "{action}: fresh retry commits the audit evidence with the state write"
            );
            assert_eq!(
                outbox_rows(&pool).await,
                1,
                "{action}: one outbox row per retry"
            );

            let rows: Vec<(String, String, Option<String>, i64)> = sqlx::query_as(
                "SELECT operation_id, status, error_code, dispatch_attempts \
                 FROM operations \
                 WHERE resource_kind = 'node' AND resource_id = ? AND operation_type = ? \
                 ORDER BY rowid ASC",
            )
            .bind(&node_id)
            .bind(operation_type)
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(rows.len(), 3, "{action}: no duplicate operation is minted");
            for (id, status, error_code, dispatch_attempts) in &rows {
                assert_eq!(
                    status, "Succeeded",
                    "{action}: stale row {id} must terminalize truthfully"
                );
                assert!(
                    error_code.is_none(),
                    "{action}: {id} clears legacy error_code"
                );
                assert_eq!(
                    *dispatch_attempts, 0,
                    "{action}: {id} records no fabricated dispatch attempt"
                );
            }
            let claimed: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM operations \
                 WHERE resource_kind = 'node' AND resource_id = ? AND operation_type = ? \
                   AND status IN ('Pending', 'Accepted', 'Running', 'RetryPending')",
            )
            .bind(&node_id)
            .bind(operation_type)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(claimed, 0, "{action}: nothing left claimable");
        }
    }

    #[tokio::test]
    async fn migrate_vm_commits_the_ticket_with_the_acceptance() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        for node_id in ["node-mig", "node-mig-b"] {
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
            )
            .bind(node_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let now_ms = chv_common::now_unix_ms();
        for (node_id, address) in [("node-mig", "10.44.0.11"), ("node-mig-b", "10.44.0.12")] {
            chv_controlplane_store::MigrationEndpointRepository::new(pool.clone())
                .upsert(&chv_controlplane_store::MigrationEndpointInput {
                    node_id: chv_controlplane_types::domain::NodeId::new(node_id).unwrap(),
                    advertise_address: address.parse().unwrap(),
                    validated_unix_ms: now_ms,
                })
                .await
                .unwrap();
            crate::migration_tls::test_support::seed_node_migration_tls(
                &pool, node_id, address, now_ms,
            )
            .await;
        }
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, node_id) VALUES ('vm-mig', 'vm-mig', 'node-mig')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            chv_controlplane_store::NodeRepository::new(pool.clone()),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            chv_controlplane_store::EventRepository::new(pool.clone()),
            chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
        )
        .with_migration_network_cidr(Some("10.44.0.0/24".parse().unwrap()))
        .with_migration_tls_policy(crate::migration_tls::test_support::test_policy());
        let service =
            ControlPlaneMutationService::new(pool.clone(), std::sync::Arc::new(lifecycle));
        let ticket = audit_ticket("vm.migrate", "vm", "vm-mig");

        service
            .migrate_vm_mode_aware(
                "vm-mig".into(),
                "node-mig-b".into(),
                true,
                None,
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("the adopted stop-the-world migrate must succeed");

        assert!(
            ticket.was_committed(),
            "the acceptance transaction must commit the evidence"
        );
        assert_eq!(outbox_rows(&pool).await, 1, "one outbox row per request");
    }

    fn non_ok_ack(status: &str, error_code: &str, summary: &str) -> proto::AckResponse {
        proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: "op-recorded".into(),
                status: status.into(),
                node_observed_generation: String::new(),
                error_code: error_code.into(),
                human_summary: summary.into(),
                receiver_url: String::new(),
            }),
        }
    }

    #[test]
    fn map_ack_preserves_structured_non_ok_status_code_and_reason() {
        for (status, recorded_code, expected_http, expected_code, summary) in [
            (
                "Conflict",
                "ADDRESSING_CONFLICT",
                409,
                "ADDRESSING_CONFLICT",
                "same-network IP is in use",
            ),
            (
                "Stale",
                "STALE_GENERATION",
                409,
                "STALE_GENERATION",
                "newer generation won",
            ),
            (
                "Rejected",
                "ADDRESSING_CONFLICT",
                400,
                "ADDRESSING_CONFLICT",
                "address already reserved",
            ),
            (
                "Failed",
                "AGENT_FAILED",
                409,
                "AGENT_FAILED",
                "agent apply failed",
            ),
            (
                "Rejected",
                "",
                400,
                "REJECTED",
                "request rejected by operation journal",
            ),
        ] {
            let mapped = ControlPlaneMutationService::map_ack(Ok(non_ok_ack(
                status,
                recorded_code,
                summary,
            )))
            .expect_err("non-OK ack must not be accepted");
            match &mapped {
                BffError::ClusterApi {
                    status: http,
                    code,
                    message,
                } => {
                    assert_eq!(*http, expected_http, "{status}: unexpected HTTP status");
                    assert_eq!(code, expected_code, "{status}: code must be preserved");
                    assert!(
                        message.contains(summary),
                        "{status}: reason must be preserved, got {message}"
                    );
                }
                other => panic!("{status}: expected structured ClusterApi error, got {other:?}"),
            }
            let response = mapped.into_response();
            assert_eq!(
                response.status().as_u16(),
                expected_http,
                "{status}: HTTP response status"
            );
        }
    }

    /// #384: the clone race loser surfaces as `Conflict` at the BFF
    /// tier. The control plane's Conflict class (gRPC `ALREADY_EXISTS`)
    /// must map to `BffError::Conflict` — HTTP 409 — not to the generic
    /// internal-error arm, and not to the pre-check's BadRequest (400).
    #[test]
    fn map_ack_conflict_maps_to_bff_conflict() {
        let err = ControlPlaneServiceError::Conflict(
            "volume 'vol-dst': target volume id already materialized by a concurrent request"
                .into(),
        );
        match ControlPlaneMutationService::map_ack(Err(err)) {
            Err(BffError::Conflict(msg)) => {
                assert!(msg.contains("vol-dst"), "got: {msg}");
            }
            other => panic!("expected BffError::Conflict, got {other:?}"),
        }
    }

    /// The pre-check's `InvalidArgument` keeps the 400 contract — the
    /// two paths stay distinguishable.
    #[test]
    fn map_ack_invalid_argument_maps_to_bad_request() {
        let err = ControlPlaneServiceError::InvalidArgument(
            "target volume id already exists: vol-dst".into(),
        );
        match ControlPlaneMutationService::map_ack(Err(err)) {
            Err(BffError::BadRequest(msg)) => {
                assert!(msg.contains("already exists"), "got: {msg}");
            }
            other => panic!("expected BffError::BadRequest, got {other:?}"),
        }
    }

    /// Row 4: a lifecycle `FailedPrecondition` (missing/invalid authority or
    /// owning node, missing desired-state row, VM power gate, malformed replay
    /// provenance) must surface as a typed 409 `Conflict`, never a masked
    /// internal error. The HTTP response carries the stable `CONFLICT` code.
    #[test]
    fn map_ack_failed_precondition_maps_to_bff_conflict() {
        let err = ControlPlaneServiceError::FailedPrecondition(
            "vm vm-1 must be stopped before restore snapshot".into(),
        );
        let mapped = ControlPlaneMutationService::map_ack(Err(err))
            .expect_err("FailedPrecondition must map to an error");
        match &mapped {
            BffError::Conflict(msg) => {
                assert!(msg.contains("must be stopped"), "got: {msg}");
            }
            other => panic!("expected BffError::Conflict, got {other:?}"),
        }
        let response = mapped.into_response();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::CONFLICT,
            "FailedPrecondition must be HTTP 409 at the BFF boundary"
        );
    }

    /// P3-L1: a core-managed refusal of an undispatchable lifecycle surface is
    /// typed `Unsupported` and must cross the BFF boundary as HTTP 501
    /// `NotImplemented`, matching the gRPC `UNIMPLEMENTED` contract.
    #[test]
    fn map_ack_unsupported_maps_to_bff_not_implemented() {
        let err = ControlPlaneServiceError::Unsupported(
            "add_disk is unsupported in core-managed mode".into(),
        );
        let mapped = ControlPlaneMutationService::map_ack(Err(err))
            .expect_err("Unsupported must map to an error");
        match &mapped {
            BffError::NotImplemented(msg) => {
                assert!(msg.contains("add_disk"), "got: {msg}");
                assert!(msg.contains("core-managed mode"), "got: {msg}");
            }
            other => panic!("expected BffError::NotImplemented, got {other:?}"),
        }
        let response = mapped.into_response();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "Unsupported must be HTTP 501 at the BFF boundary"
        );
    }

    /// E07 BLOCKER 3/4 test fixture: one linked NFS volume on a node with
    /// fresh, eligible, advertised NFS facts and a matching registry export.
    #[allow(clippy::too_many_arguments)]
    async fn seed_bff_linked_nfs_fixture(
        pool: &StorePool,
        node_id: &str,
        vm_id: &str,
        volume_id: &str,
        export_id: &str,
        mount_path: &str,
        fsid: &str,
        attached_vm: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_inventory
             (node_id, architecture, cpu_count, memory_bytes, storage_classes)
             VALUES (?, 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_nfs_mounts
             (node_id, mount_path, export_source, fsid, fstype, version, options,
              writable, sparse_capable, uid, gid, capacity_bytes, available_bytes,
              validated_unix_ms, status, detail)
             VALUES (?, ?, '10.0.0.5:/export/chv', ?, 'nfs4', '4.1',
              'rw,hard', 1, 1, 9001, 9002, 1099511627776, 824633720832, ?, 'ok', NULL)",
        )
        .bind(node_id)
        .bind(mount_path)
        .bind(fsid)
        .bind(chv_common::now_unix_ms())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, display_name, node_id) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(vm_id)
            .bind(node_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO volumes
             (volume_id, node_id, display_name, capacity_bytes, volume_kind,
              storage_class, image_type, migratable, export_ref)
             VALUES (?, ?, ?, 1024, 'data', 'nfs', 'raw', 1, ?)",
        )
        .bind(volume_id)
        .bind(node_id)
        .bind(volume_id)
        .bind(export_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state
             (volume_id, desired_generation, desired_status, attached_vm_id, read_only)
             VALUES (?, 1, 'Pending', ?, 0)",
        )
        .bind(volume_id)
        .bind(attached_vm)
        .execute(pool)
        .await
        .unwrap();
        chv_controlplane_store::StorageExportRepository::new(pool.clone())
            .create(&chv_controlplane_store::StorageExportInput {
                export_id: export_id.to_string(),
                server: "10.0.0.5".into(),
                export_path: "/export/chv/".into(),
                mount_path: Some("/mnt/registry-informational".into()),
                nfs_version: Some("4.1".into()),
                options: Some("rw,hard".into()),
                uid: Some(9_001),
                gid: Some(9_002),
                overcommit_ratio: 1.0,
                enabled: true,
            })
            .await
            .expect("register linked export");
    }

    fn assert_linked_error(
        result: Result<MutateVolumeResponse, BffError>,
        expected_status: u16,
        expected_code: &str,
    ) {
        match result {
            Err(BffError::BadRequest(msg)) => {
                assert_eq!(expected_status, 400);
                assert!(
                    msg.contains(expected_code),
                    "expected {expected_code} in bad-request: {msg}"
                );
            }
            Err(BffError::Internal(msg)) => {
                assert_eq!(expected_status, 500);
                assert!(
                    msg.contains(expected_code),
                    "expected {expected_code} in internal error: {msg}"
                );
            }
            Err(BffError::ClusterApi {
                status,
                code,
                message,
            }) => {
                assert_eq!(status, expected_status, "error body: {message}");
                assert_eq!(code, expected_code, "error body: {message}");
            }
            other => {
                panic!("expected status {expected_status} code {expected_code}, got {other:?}")
            }
        }
    }

    /// E07 BLOCKER 3: BFF attach honors `volumes.export_ref` (uses the node's
    /// canonical mount identity, not the legacy same-path lookup or the
    /// registry's informational path) and refuses every resolver failure with
    /// the documented status/code before dispatching a lifecycle RPC.
    #[tokio::test]
    async fn mutate_volume_linked_attach_uses_export_ref_and_maps_refusals() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_linked_nfs_fixture(
            &pool,
            "node-bff-linked",
            "vm-bff-linked",
            "vol-bff-linked",
            "exp-bff-linked",
            "/mnt/node-linked",
            "00000000000000ee",
            None,
        )
        .await;
        let attach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: attach_calls.clone(),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        service
            .mutate_volume(
                "vol-bff-linked".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-linked".into()),
                "test-user".into(),
            )
            .await
            .expect("linked disabled=false attach must be accepted");
        {
            let calls = attach_calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "one lifecycle attach dispatch");
            let spec = String::from_utf8(
                calls[0]
                    .volume
                    .as_ref()
                    .expect("volume")
                    .volume_spec_json
                    .clone(),
            )
            .unwrap();
            assert!(
                spec.contains("/mnt/node-linked") && spec.contains("00000000000000ee"),
                "attach must carry the node's resolved linked identity: {spec}"
            );
            assert!(
                !spec.contains("/mnt/registry-informational"),
                "the registry mount_path is informational and never dispatched: {spec}"
            );
        }

        let dispatched = || attach_calls.lock().unwrap().len();
        let attach = |volume: String| {
            let service = &service;
            async move {
                service
                    .mutate_volume(
                        volume,
                        "attach".into(),
                        false,
                        None,
                        None,
                        Some("vm-bff-linked".into()),
                        "test-user".into(),
                    )
                    .await
            }
        };

        // Unknown export_ref -> 400 NFS_EXPORT_UNKNOWN.
        sqlx::query(
            "UPDATE volumes SET export_ref = 'exp-missing' WHERE volume_id = 'vol-bff-linked'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            400,
            "NFS_EXPORT_UNKNOWN",
        );
        assert_eq!(dispatched(), 1, "unknown refusal must not dispatch");
        sqlx::query(
            "UPDATE volumes SET export_ref = 'exp-bff-linked' WHERE volume_id = 'vol-bff-linked'",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Disabled export -> 400 NFS_EXPORT_DISABLED (placement only).
        sqlx::query("UPDATE exports SET enabled = 0 WHERE export_id = 'exp-bff-linked'")
            .execute(&pool)
            .await
            .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            400,
            "NFS_EXPORT_DISABLED",
        );
        assert_eq!(dispatched(), 1, "disabled refusal must not dispatch");
        sqlx::query("UPDATE exports SET enabled = 1 WHERE export_id = 'exp-bff-linked'")
            .execute(&pool)
            .await
            .unwrap();

        // Ambiguous canonical identity -> 409 NFS_EXPORT_IDENTITY_MISMATCH.
        sqlx::query(
            "INSERT INTO exports (export_id, server, export_path, enabled)
             VALUES ('exp-bff-twin', '10.0.0.5', '/export/chv/', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            409,
            "NFS_EXPORT_IDENTITY_MISMATCH",
        );
        assert_eq!(dispatched(), 1, "ambiguous refusal must not dispatch");
        sqlx::query("DELETE FROM exports WHERE export_id = 'exp-bff-twin'")
            .execute(&pool)
            .await
            .unwrap();

        // UID mismatch across fresh nodes for the same canonical identity -> 403.
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-bff-peer', 'host', 'host')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO node_inventory
             (node_id, architecture, cpu_count, memory_bytes, storage_classes)
             VALUES ('node-bff-peer', 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_nfs_mounts
             (node_id, mount_path, export_source, fsid, fstype, version, options,
              writable, sparse_capable, uid, gid, capacity_bytes, available_bytes,
              validated_unix_ms, status, detail)
             VALUES ('node-bff-peer', '/mnt/peer', '10.0.0.5:/export/chv', '00000000000000ef',
                     'nfs4', '4.1', 'rw,hard', 1, 1, 9101, 9102,
                     1099511627776, 824633720832, ?, 'ok', NULL)",
        )
        .bind(chv_common::now_unix_ms())
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            403,
            "NFS_UID_MISMATCH",
        );
        assert_eq!(dispatched(), 1, "UID refusal must not dispatch");
        sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'node-bff-peer'")
            .execute(&pool)
            .await
            .unwrap();

        // Stale facts -> 503 NFS_FACTS_STALE.
        sqlx::query(
            "UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'node-bff-linked'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            503,
            "NFS_FACTS_STALE",
        );
        assert_eq!(dispatched(), 1, "stale refusal must not dispatch");
        sqlx::query(
            "UPDATE node_nfs_mounts SET validated_unix_ms = ? WHERE node_id = 'node-bff-linked'",
        )
        .bind(chv_common::now_unix_ms())
        .execute(&pool)
        .await
        .unwrap();

        // Different observed canonical export -> 503 NFS_EXPORT_UNMOUNTED.
        sqlx::query("UPDATE node_nfs_mounts SET export_source = '10.0.0.9:/export/other' WHERE node_id = 'node-bff-linked'")
            .execute(&pool)
            .await
            .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            503,
            "NFS_EXPORT_UNMOUNTED",
        );
        assert_eq!(dispatched(), 1, "unmounted refusal must not dispatch");

        // Store failure -> 500 (BffError::Internal).
        sqlx::query("DROP TABLE exports")
            .execute(&pool)
            .await
            .unwrap();
        assert_linked_error(
            attach("vol-bff-linked".into()).await,
            500,
            "failed to resolve export_ref",
        );
        assert_eq!(dispatched(), 1, "store refusal must not dispatch");
    }

    /// E07 BLOCKER 4: BFF detach uses cleanup mode — a disabled linked export
    /// with unchanged canonical identity still detaches, while unknown,
    /// ambiguous, stale, UID-divergent, and store failures retain the exact
    /// status/code mapping and never dispatch.
    #[tokio::test]
    async fn mutate_volume_linked_detach_allows_disabled_and_maps_refusals() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_linked_nfs_fixture(
            &pool,
            "node-bff-detach",
            "vm-bff-detach",
            "vol-bff-detach",
            "exp-bff-detach",
            "/mnt/node-detach",
            "00000000000000dd",
            Some("vm-bff-detach"),
        )
        .await;
        let detach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: detach_calls.clone(),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );
        let detach = || {
            let service = &service;
            async move {
                service
                    .mutate_volume(
                        "vol-bff-detach".into(),
                        "detach".into(),
                        false,
                        None,
                        None,
                        None,
                        "test-user".into(),
                    )
                    .await
            }
        };

        // Disabled export with unchanged canonical identity still detaches.
        sqlx::query("UPDATE exports SET enabled = 0 WHERE export_id = 'exp-bff-detach'")
            .execute(&pool)
            .await
            .unwrap();
        detach()
            .await
            .expect("cleanup must allow disabled linked export");
        assert_eq!(detach_calls.lock().unwrap().len(), 1);
        sqlx::query("UPDATE exports SET enabled = 1 WHERE export_id = 'exp-bff-detach'")
            .execute(&pool)
            .await
            .unwrap();

        // Unknown export_ref -> 400 NFS_EXPORT_UNKNOWN.
        sqlx::query(
            "UPDATE volumes SET export_ref = 'exp-missing' WHERE volume_id = 'vol-bff-detach'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(detach().await, 400, "NFS_EXPORT_UNKNOWN");
        sqlx::query(
            "UPDATE volumes SET export_ref = 'exp-bff-detach' WHERE volume_id = 'vol-bff-detach'",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Ambiguous canonical identity -> 409.
        sqlx::query(
            "INSERT INTO exports (export_id, server, export_path, enabled)
             VALUES ('exp-bff-detach-twin', '10.0.0.5', '/export/chv/', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(detach().await, 409, "NFS_EXPORT_IDENTITY_MISMATCH");
        sqlx::query("DELETE FROM exports WHERE export_id = 'exp-bff-detach-twin'")
            .execute(&pool)
            .await
            .unwrap();

        // UID mismatch -> 403.
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-bff-det-peer', 'host', 'host')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO node_inventory
             (node_id, architecture, cpu_count, memory_bytes, storage_classes)
             VALUES ('node-bff-det-peer', 'x86_64', 1, 1024, '[\"nfs\"]')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_nfs_mounts
             (node_id, mount_path, export_source, fsid, fstype, version, options,
              writable, sparse_capable, uid, gid, capacity_bytes, available_bytes,
              validated_unix_ms, status, detail)
             VALUES ('node-bff-det-peer', '/mnt/peer', '10.0.0.5:/export/chv', '00000000000000df',
                     'nfs4', '4.1', 'rw,hard', 1, 1, 9101, 9102,
                     1099511627776, 824633720832, ?, 'ok', NULL)",
        )
        .bind(chv_common::now_unix_ms())
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(detach().await, 403, "NFS_UID_MISMATCH");
        sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'node-bff-det-peer'")
            .execute(&pool)
            .await
            .unwrap();

        // Stale facts -> 503.
        sqlx::query(
            "UPDATE node_nfs_mounts SET validated_unix_ms = 1 WHERE node_id = 'node-bff-detach'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_linked_error(detach().await, 503, "NFS_FACTS_STALE");
        sqlx::query(
            "UPDATE node_nfs_mounts SET validated_unix_ms = ? WHERE node_id = 'node-bff-detach'",
        )
        .bind(chv_common::now_unix_ms())
        .execute(&pool)
        .await
        .unwrap();

        // Store failure -> 500.
        sqlx::query("DROP TABLE exports")
            .execute(&pool)
            .await
            .unwrap();
        assert_linked_error(detach().await, 500, "failed to resolve export_ref");
        assert_eq!(
            detach_calls.lock().unwrap().len(),
            1,
            "every cleanup refusal must fail before lifecycle dispatch"
        );
    }

    /// E08: the migration closure maps contract refusals to the documented
    /// HTTP statuses (epic §7) and preserves the greppable code, so the CLI
    /// and UI can distinguish a stale generation from a capacity refusal
    /// from an unsupported target.
    #[test]
    fn volume_migration_errors_map_to_the_documented_http_statuses() {
        use chv_errors::ChvError;

        fn mapped(error: ChvError) -> (u16, String) {
            match map_volume_migration_error(error) {
                BffError::ClusterApi {
                    status,
                    code,
                    message,
                } => {
                    assert!(!message.is_empty(), "a refusal must carry a message");
                    (status, code)
                }
                BffError::NotFound(message) => (404, message),
                BffError::BadRequest(message) => (400, message),
                other => panic!("unexpected mapping: {other:?}"),
            }
        }

        assert_eq!(
            mapped(ChvError::Precondition {
                code: crate::volume_migration::VOLUME_MIGRATION_IN_PROGRESS.into(),
                reason: "already copying".into(),
            }),
            (409, "VOLUME_MIGRATION_IN_PROGRESS".into())
        );
        assert_eq!(
            mapped(ChvError::LeaseRefused {
                code: "NFS_LEASE_HELD".into(),
                volume_id: "vol-1".into(),
                message: "held".into(),
            }),
            (409, "NFS_LEASE_HELD".into())
        );
        assert_eq!(
            mapped(ChvError::StaleGeneration {
                resource: "volume".into(),
                id: "vol-1".into(),
                expected: "8".into(),
                got: "7".into(),
            }),
            (409, "STALE_GENERATION".into())
        );
        assert_eq!(
            mapped(ChvError::ResourceExhausted {
                reason: "NFS_CAPACITY_EXHAUSTED: need 1 GiB".into(),
            }),
            (409, "NFS_CAPACITY_EXHAUSTED".into())
        );
        assert_eq!(
            mapped(ChvError::Unimplemented {
                reason: "VOLUME_MIGRATION_UNSUPPORTED: target class 'ceph' is not nfs".into(),
            }),
            (501, "VOLUME_MIGRATION_UNSUPPORTED".into())
        );
        assert_eq!(
            mapped(ChvError::NotFound {
                resource: "volume".into(),
                id: "vol-1".into(),
            })
            .0,
            404
        );
        assert_eq!(
            mapped(ChvError::InvalidArgument {
                field: "volume_id".into(),
                reason: "malformed".into(),
            })
            .0,
            400
        );
    }

    /// #893 lower-priority: `--wait` polls by the accepted operation id so a
    /// later attempt for the same volume cannot hijack the observation, and
    /// the BFF must not leak a row belonging to a different volume.
    #[tokio::test]
    async fn volume_migration_status_filters_by_operation_id_and_volume() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-a', 'host', 'host')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
             VALUES ('vol-status', 'node-a', 'vol-status', 1024, 'local')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (operation_id, phase, created_at) in [
            ("op-mig-old", "completed", "2026-01-01T00:00:00Z"),
            ("op-mig-new", "copying", "2026-01-02T00:00:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO volume_migrations \
                 (operation_id, volume_id, node_id, source_class, target_class, \
                  expected_generation, capacity_bytes, phase, nfs_mount_path, nfs_fsid, \
                  export_ref, export_identity, created_at) \
                 VALUES (?, 'vol-status', 'node-a', 'local', 'nfs', 1, 1024, ?, \
                         '/mnt/shared', '00000000000000ab', 'exp-shared', \
                         '10.0.0.5:/export/chv', ?)",
            )
            .bind(operation_id)
            .bind(phase)
            .bind(created_at)
            .execute(&pool)
            .await
            .unwrap();
        }
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
            }),
        );

        let old = service
            .volume_migration_status("vol-status".into(), Some("op-mig-old".into()))
            .await
            .expect("explicit old operation id");
        assert_eq!(old["operation_id"], "op-mig-old");
        assert_eq!(old["phase"], "completed");

        let new = service
            .volume_migration_status("vol-status".into(), Some("op-mig-new".into()))
            .await
            .expect("explicit new operation id");
        assert_eq!(new["operation_id"], "op-mig-new");
        assert_eq!(new["phase"], "copying");

        let latest = service
            .volume_migration_status("vol-status".into(), None)
            .await
            .expect("latest attempt");
        assert_eq!(latest["operation_id"], "op-mig-new");

        match service
            .volume_migration_status("vol-status".into(), Some("op-mig-unknown".into()))
            .await
        {
            Err(BffError::NotFound(message)) => assert!(message.contains("op-mig-unknown")),
            other => panic!("missing operation must be 404, got {other:?}"),
        }
        match service
            .volume_migration_status("vol-other".into(), Some("op-mig-old".into()))
            .await
        {
            Err(BffError::NotFound(_)) => {}
            other => panic!("cross-volume operation id must be 404, got {other:?}"),
        }
    }
    async fn seed_bff_online_attach_volume(
        pool: &StorePool,
        node_id: &str,
        volume_id: &str,
        vm_id: &str,
    ) {
        seed_volume(pool, node_id, volume_id).await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES (?, 'x86_64', 1, 1024, 'core-managed')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_feature_capabilities (node_id, capabilities_json) VALUES (?, ?)",
        )
        .bind(node_id)
        .bind(r#"["online-volume-attach"]"#)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE volumes SET capacity_bytes = 1024, volume_kind = 'data', \
             storage_class = 'local', owner_id = 'owner-core', image_type = 'raw', \
             migratable = 0, export_ref = NULL WHERE volume_id = ?",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE volume_desired_state SET desired_status = 'Active', attached_vm_id = NULL \
             WHERE volume_id = ?",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(node_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES (?, 1, 'Running', ?)",
        )
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES (?, 1, 'Running', 'healthy', ?, 'Running')",
        )
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn assert_bff_online_attach_no_side_effects(
        pool: &StorePool,
        volume_id: &str,
        label: &str,
    ) {
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(ops, 0, "{label}: refusal must journal nothing");
        let (attached, owner): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT attached_vm_id, attachment_operation_id \
             FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(attached, None, "{label}: no attachment intent written");
        assert_eq!(owner, None, "{label}: no attachment owner written");
    }

    #[tokio::test]
    async fn mutate_volume_online_attach_default_off_gate_refuses_before_journal() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_attach_volume(
            &pool,
            "node-bff-attach-off",
            "vol-bff-attach-off",
            "vm-bff-attach-off",
        )
        .await;
        let service = power_service(&pool);
        let ticket = audit_ticket("volume.attach", "volume", "vol-bff-attach-off");
        let error = service
            .mutate_volume_with_online_and_audit(
                "vol-bff-attach-off".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-attach-off".into()),
                true,
                Some("disk-online-off".into()),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect_err("default-off online attach gate must refuse");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 501);
                assert_eq!(code, "FEATURE_UNAVAILABLE");
                assert!(message.contains("online-volume-attach"));
            }
            other => panic!("expected FEATURE_UNAVAILABLE ClusterApi, got {other:?}"),
        }
        assert!(!ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 0);
        assert_bff_online_attach_no_side_effects(&pool, "vol-bff-attach-off", "default-off").await;
    }

    #[tokio::test]
    async fn mutate_volume_online_attach_refuses_malformed_and_partial_fields_before_lookup() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_attach_volume(
            &pool,
            "node-bff-attach-bad",
            "vol-bff-attach-bad",
            "vm-bff-attach-bad",
        )
        .await;
        let service = power_service(&pool).with_online_volume_attach_enabled(true);
        type Case = (
            &'static str,
            &'static str,
            Option<&'static str>,
            bool,
            Option<&'static str>,
        );
        let cases: Vec<Case> = vec![
            (
                "online missing attachment_id",
                "attach",
                Some("vm-bff-attach-bad"),
                true,
                None,
            ),
            (
                "online empty attachment_id",
                "attach",
                Some("vm-bff-attach-bad"),
                true,
                Some(""),
            ),
            (
                "online unsafe attachment_id",
                "attach",
                Some("vm-bff-attach-bad"),
                true,
                Some("../disk"),
            ),
            (
                "online derived attachment_id",
                "attach",
                Some("vm-bff-attach-bad"),
                true,
                Some("vol-bff-attach-bad"),
            ),
            (
                "online missing vm_id",
                "attach",
                None,
                true,
                Some("disk-online"),
            ),
            (
                "attachment_id without online",
                "attach",
                Some("vm-bff-attach-bad"),
                false,
                Some("disk-online"),
            ),
            (
                "online fields on snapshot action",
                "snapshot",
                None,
                true,
                Some("disk-online"),
            ),
        ];
        for (label, action, vm_id, online, attachment_id) in cases {
            let ticket = audit_ticket("volume.attach", "volume", "vol-bff-attach-bad");
            let error = service
                .mutate_volume_with_online_and_audit(
                    "vol-bff-attach-bad".into(),
                    action.into(),
                    false,
                    None,
                    None,
                    vm_id.map(str::to_string),
                    online,
                    attachment_id.map(str::to_string),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err(label);
            assert!(
                matches!(&error, BffError::BadRequest(message) if message.contains("online") || message.contains("attachment_id")),
                "{label}: expected BadRequest online-field refusal, got {error:?}"
            );
            assert!(!ticket.was_committed(), "{label}: no audit commit");
            assert_eq!(outbox_rows(&pool).await, 0, "{label}: no outbox row");
        }
        let missing = service
            .mutate_volume_with_online_and_audit(
                "vol-missing".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-missing".into()),
                true,
                None,
                "user-1".into(),
                None,
            )
            .await
            .expect_err("malformed online fields on missing volume");
        assert!(matches!(missing, BffError::BadRequest(_)));
        assert_bff_online_attach_no_side_effects(&pool, "vol-bff-attach-bad", "malformed").await;
    }

    #[tokio::test]
    async fn mutate_volume_online_attach_refuses_capability_authority_and_qualification() {
        let cases: [(&str, &str, &str); 16] = [
            (
                "missing capability row",
                "DELETE FROM node_feature_capabilities WHERE node_id = 'node-bff-attach-refuse'",
                "cap",
            ),
            (
                "empty capability report",
                "UPDATE node_feature_capabilities SET capabilities_json = '[]' WHERE node_id = 'node-bff-attach-refuse'",
                "cap",
            ),
            (
                "stale capability",
                r#"UPDATE node_feature_capabilities SET capabilities_json = '["online-volume-attach-v2"]' WHERE node_id = 'node-bff-attach-refuse'"#,
                "cap",
            ),
            (
                "case-mismatched capability",
                r#"UPDATE node_feature_capabilities SET capabilities_json = '["Online-Volume-Attach"]' WHERE node_id = 'node-bff-attach-refuse'"#,
                "cap",
            ),
            (
                "malformed capability JSON",
                "UPDATE node_feature_capabilities SET capabilities_json = 'not-json' WHERE node_id = 'node-bff-attach-refuse'",
                "cap",
            ),
            (
                "legacy authority",
                "UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-bff-attach-refuse'",
                "bad",
            ),
            (
                "NULL authority",
                "UPDATE node_inventory SET authority_mode = NULL WHERE node_id = 'node-bff-attach-refuse'",
                "bad",
            ),
            (
                "core-native authority",
                "UPDATE node_inventory SET authority_mode = 'core-native' WHERE node_id = 'node-bff-attach-refuse'",
                "bad",
            ),
            (
                "unknown authority",
                "UPDATE node_inventory SET authority_mode = 'bogus' WHERE node_id = 'node-bff-attach-refuse'",
                "bad",
            ),
            (
                "boot kind",
                "UPDATE volumes SET volume_kind = 'boot' WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
            (
                "lvm class",
                "UPDATE volumes SET storage_class = 'lvm' WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
            (
                "nfs class",
                "UPDATE volumes SET storage_class = 'nfs' WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
            (
                "export provenance",
                "UPDATE volumes SET export_ref = 'exp-online' WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
            (
                "migratable volume",
                "UPDATE volumes SET migratable = 1 WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
            (
                "qcow2 image",
                "UPDATE volumes SET image_type = 'qcow2' WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
            (
                "unsafe owner",
                "UPDATE volumes SET owner_id = '../owner' WHERE volume_id = 'vol-bff-attach-refuse'",
                "bad",
            ),
        ];
        for (label, setup, kind) in cases {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            seed_bff_online_attach_volume(
                &pool,
                "node-bff-attach-refuse",
                "vol-bff-attach-refuse",
                "vm-bff-attach-refuse",
            )
            .await;
            sqlx::query(setup).execute(&pool).await.unwrap();
            let service = power_service(&pool).with_online_volume_attach_enabled(true);
            let ticket = audit_ticket("volume.attach", "volume", "vol-bff-attach-refuse");
            let error = service
                .mutate_volume_with_online_and_audit(
                    "vol-bff-attach-refuse".into(),
                    "attach".into(),
                    false,
                    None,
                    None,
                    Some("vm-bff-attach-refuse".into()),
                    true,
                    Some("disk-online".into()),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err(label);
            if kind == "cap" {
                match &error {
                    BffError::ClusterApi {
                        status,
                        code,
                        message,
                    } => {
                        assert_eq!(*status, 501, "{label}");
                        assert_eq!(code, "FEATURE_UNAVAILABLE", "{label}");
                        assert!(
                            message.contains("online-volume-attach"),
                            "{label}: unexpected message {message:?}"
                        );
                    }
                    other => panic!("{label}: expected ClusterApi 501, got {other:?}"),
                }
            } else {
                assert!(
                    matches!(error, BffError::BadRequest(_)),
                    "{label}: expected BadRequest online volume attach refusal, got {error:?}"
                );
            }
            assert!(!ticket.was_committed(), "{label}: no audit commit");
            assert_eq!(outbox_rows(&pool).await, 0, "{label}: no outbox");
            assert_bff_online_attach_no_side_effects(&pool, "vol-bff-attach-refuse", label).await;
        }
    }

    #[tokio::test]
    async fn mutate_volume_online_attach_refuses_unqualified_state_ownership_and_conflicts() {
        let cases: [(&str, &[&str], &str); 17] = [
            (
                "desired attached to another vm",
                &[
                    "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-other-attach', 'node-bff-attach-refuse2', 'vm-other-attach')",
                    "UPDATE volume_desired_state SET attached_vm_id = 'vm-other-attach' WHERE volume_id = 'vol-bff-attach-refuse2'",
                ],
                "Conflict",
            ),
            (
                "attachment operation provenance",
                &["UPDATE volume_desired_state SET attachment_operation_id = 'op-old' WHERE volume_id = 'vol-bff-attach-refuse2'"],
                "Conflict",
            ),
            (
                "snapshot operation provenance",
                &["UPDATE volume_desired_state SET snapshot_operation_id = 'op-snap' WHERE volume_id = 'vol-bff-attach-refuse2'"],
                "Conflict",
            ),
            (
                "resize operation provenance",
                &["UPDATE volume_desired_state SET resize_operation_id = 'op-resize' WHERE volume_id = 'vol-bff-attach-refuse2'"],
                "Conflict",
            ),
            (
                "clone provenance",
                &["UPDATE volume_desired_state SET clone_source_volume_id = 'vol-src' WHERE volume_id = 'vol-bff-attach-refuse2'"],
                "Conflict",
            ),
            (
                "active operation conflict",
                &["INSERT INTO operations (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, requested_by, desired_generation, requested_at, created_at, updated_at) VALUES ('op-active-a', 'op-active-a', 'volume', 'vol-bff-attach-refuse2', 'ResizeVolume', 'Running', 'test', 1, strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))"],
                "Conflict",
            ),
            (
                "live lease conflict",
                &["INSERT INTO volume_lease (volume_id, owner_node_id, epoch, state, operation_id, purpose, acquired_unix_ms, renewed_unix_ms, expires_unix_ms) VALUES ('vol-bff-attach-refuse2', 'node-bff-attach-refuse2', 1, 'held', 'op-lease', 'write', 1, 1, 9999999999999)"],
                "Conflict",
            ),
            (
                "active migration conflict",
                &["INSERT INTO volume_migrations (operation_id, volume_id, node_id, source_class, target_class, expected_generation, capacity_bytes, phase, nfs_mount_path, nfs_fsid, export_ref, export_identity) VALUES ('op-mig', 'vol-bff-attach-refuse2', 'node-bff-attach-refuse2', 'local', 'nfs', 1, 1024, 'copying', '/mnt/chv-shared', '00000000000000b2', 'exp-x', 'id-x')"],
                "Migration",
            ),
            (
                "observed scalar attachment",
                &[
                    "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-observed-attach', 'node-bff-attach-refuse2', 'vm-observed-attach')",
                    "INSERT INTO volume_observed_state (volume_id, observed_generation, runtime_status, attached_vm_id) VALUES ('vol-bff-attach-refuse2', 1, 'Ready', 'vm-observed-attach')",
                ],
                "Conflict",
            ),
            (
                "observed source attachment",
                &[
                    "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-source-attach', 'node-bff-attach-refuse2', 'vm-source-attach')",
                    "INSERT INTO volume_attachment_observed_state (volume_id, source_node_id, observed_generation, runtime_status, attached_vm_id) VALUES ('vol-bff-attach-refuse2', 'node-bff-attach-refuse2', 1, 'Ready', 'vm-source-attach')",
                ],
                "Conflict",
            ),
            (
                "desired stopped",
                &["UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-bff-attach-refuse2'"],
                "Bad",
            ),
            (
                "observed paused",
                &["UPDATE vm_observed_state SET observed_power_state = 'Paused', runtime_status = 'Paused' WHERE vm_id = 'vm-bff-attach-refuse2'"],
                "Bad",
            ),
            (
                "observed unknown",
                &["UPDATE vm_observed_state SET observed_power_state = 'unknown' WHERE vm_id = 'vm-bff-attach-refuse2'"],
                "Bad",
            ),
            (
                "observed null",
                &["UPDATE vm_observed_state SET observed_power_state = NULL WHERE vm_id = 'vm-bff-attach-refuse2'"],
                "Bad",
            ),
            (
                "missing target vm row",
                &["DELETE FROM vms WHERE vm_id = 'vm-bff-attach-refuse2'"],
                "Bad",
            ),
            (
                "vm placed on another node",
                &[
                    "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-bff-attach-other', 'host', 'host')",
                    "UPDATE vm_desired_state SET target_node_id = 'node-bff-attach-other' WHERE vm_id = 'vm-bff-attach-refuse2'",
                ],
                "Bad",
            ),
            (
                "missing volume desired row",
                &["DELETE FROM volume_desired_state WHERE volume_id = 'vol-bff-attach-refuse2'"],
                "NotFound",
            ),
        ];
        for (label, setup, kind) in cases {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            seed_bff_online_attach_volume(
                &pool,
                "node-bff-attach-refuse2",
                "vol-bff-attach-refuse2",
                "vm-bff-attach-refuse2",
            )
            .await;
            for statement in setup {
                sqlx::query(*statement)
                    .execute(&pool)
                    .await
                    .unwrap_or_else(|e| panic!("{label}: {e}"));
            }
            let service = power_service(&pool).with_online_volume_attach_enabled(true);
            let ticket = audit_ticket("volume.attach", "volume", "vol-bff-attach-refuse2");
            let error = service
                .mutate_volume_with_online_and_audit(
                    "vol-bff-attach-refuse2".into(),
                    "attach".into(),
                    false,
                    None,
                    None,
                    Some("vm-bff-attach-refuse2".into()),
                    true,
                    Some("disk-online".into()),
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err(label);
            match kind {
                "Conflict" => assert!(
                    matches!(error, BffError::Conflict(_)),
                    "{label}: expected Conflict, got {error:?}"
                ),
                "NotFound" => assert!(
                    matches!(error, BffError::NotFound(_)),
                    "{label}: expected NotFound, got {error:?}"
                ),
                "Migration" => assert!(
                    matches!(&error, BffError::ClusterApi { status: 409, code, .. } if code == "VOLUME_MIGRATION_IN_PROGRESS"),
                    "{label}: expected ClusterApi VOLUME_MIGRATION_IN_PROGRESS, got {error:?}"
                ),
                _ => assert!(
                    matches!(error, BffError::BadRequest(_)),
                    "{label}: expected BadRequest, got {error:?}"
                ),
            }
            assert!(!ticket.was_committed(), "{label}: no audit commit");
            assert_eq!(outbox_rows(&pool).await, 0, "{label}: no outbox");
        }
    }

    #[tokio::test]
    async fn mutate_volume_online_attach_gate_enabled_forwards_exact_fields_and_journals() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_attach_volume(
            &pool,
            "node-bff-attach-ok",
            "vol-bff-attach-ok",
            "vm-bff-attach-ok",
        )
        .await;
        let attach_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recording = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: attach_calls.clone(),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
            }),
        )
        .with_online_volume_attach_enabled(true);
        recording
            .mutate_volume_with_online_and_audit(
                "vol-bff-attach-ok".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-attach-ok".into()),
                true,
                Some("disk-online-ok".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect("gate-enabled online attach forwards to lifecycle");
        let calls = attach_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].online);
        assert_eq!(calls[0].attachment_id, "disk-online-ok");
        let volume = calls[0].volume.as_ref().expect("volume spec");
        assert_eq!(volume.volume_id, "vol-bff-attach-ok");
        assert_eq!(volume.vm_id, "vm-bff-attach-ok");
        let spec = std::str::from_utf8(&volume.volume_spec_json).unwrap();
        assert!(spec.contains("\"backend_class\":\"local\""), "{spec}");
        assert!(
            spec.contains("\"locator\":\"vol-bff-attach-ok.img\""),
            "{spec}"
        );

        // Offline attach remains byte-compatible: no online/attachment_id.
        recording
            .mutate_volume_with_online_and_audit(
                "vol-bff-attach-ok".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-attach-ok".into()),
                false,
                None,
                "user-1".into(),
                None,
            )
            .await
            .expect("offline attach remains admitted without online fields");
        let calls = attach_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert!(!calls[1].online);
        assert!(calls[1].attachment_id.is_empty());

        let online_lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            chv_controlplane_store::NodeRepository::new(pool.clone()),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            chv_controlplane_store::EventRepository::new(pool.clone()),
            chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
        )
        .with_online_volume_attach_enabled(true);
        let service =
            ControlPlaneMutationService::new(pool.clone(), std::sync::Arc::new(online_lifecycle))
                .with_online_volume_attach_enabled(true);
        let ticket = audit_ticket("volume.attach", "volume", "vol-bff-attach-ok");
        let response = service
            .mutate_volume_with_online_and_audit(
                "vol-bff-attach-ok".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-attach-ok".into()),
                true,
                Some("disk-online-ok".into()),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("gate-enabled online attach journals");
        assert!(response.accepted);
        assert!(ticket.was_committed());
        let (operation_id, correlation): (String, Option<String>) = sqlx::query_as(
            "SELECT operation_id, correlation_id FROM operations \
             WHERE operation_type = 'AttachVolume' AND resource_id = 'vol-bff-attach-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            correlation.as_deref(),
            Some(
                "vm=vm-bff-attach-ok:attach-online=true;attachment_id=disk-online-ok;attach-authority=core-managed:prev="
            )
        );
        let (attached, owner): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT attached_vm_id, attachment_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-bff-attach-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attached.as_deref(), Some("vm-bff-attach-ok"));
        assert_eq!(owner.as_deref(), Some(operation_id.as_str()));

        // Exact retry replays the journal row; changed attachment identity
        // conflicts without journaling another operation.
        let replay = service
            .mutate_volume_with_online_and_audit(
                "vol-bff-attach-ok".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-attach-ok".into()),
                true,
                Some("disk-online-ok".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect("exact online attach replay must succeed");
        assert!(replay.accepted);
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operations, 1, "replay must not journal a second operation");
        let conflict = service
            .mutate_volume_with_online_and_audit(
                "vol-bff-attach-ok".into(),
                "attach".into(),
                false,
                None,
                None,
                Some("vm-bff-attach-ok".into()),
                true,
                Some("disk-online-other".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect_err("changed online attachment identity must conflict");
        assert!(
            matches!(conflict, BffError::Conflict(_)),
            "expected Conflict, got {conflict:?}"
        );
        let operations: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachVolume'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operations, 1, "conflict must not journal another operation");
    }
    // ── ADR-053 O2c: BFF adapter online NIC attach gate/admission ────────

    async fn seed_bff_online_nic_fixture(
        pool: &StorePool,
        node_id: &str,
        network_id: &str,
        vm_id: &str,
    ) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(node_id)
            .bind(node_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES (?, 'x86_64', 1, 1024, 'core-managed')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_feature_capabilities (node_id, capabilities_json) VALUES (?, ?)",
        )
        .bind(node_id)
        .bind(r#"["online-nic-attach"]"#)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(network_id)
            .bind(node_id)
            .bind(network_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO network_desired_state \
             (network_id, desired_generation, desired_status, cidr, gateway) \
             VALUES (?, 1, 'Ready', '10.200.0.0/24', '10.200.0.1')",
        )
        .bind(network_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE networks SET vlan_id = 400, uplink_iface = 'eth0', \
             dhcp_mode = 'external', role = 'tenant' WHERE network_id = ?",
        )
        .bind(network_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
            .bind(vm_id)
            .bind(node_id)
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES (?, 1, 'Running', ?)",
        )
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES (?, 1, 'Running', 'healthy', ?, 'Running')",
        )
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    }

    fn bff_online_nic_request(
        vm_id: &str,
        network_id: &str,
        attachment_id: &str,
        mac_address: &str,
        ip_address: &str,
    ) -> chv_webui_bff::mutations::VmNicAttachmentRequest {
        chv_webui_bff::mutations::VmNicAttachmentRequest {
            vm_id: vm_id.into(),
            attachment_id: attachment_id.into(),
            network_id: Some(network_id.into()),
            mac_address: Some(mac_address.into()),
            addressing: Some(cellhv_core_types::NicAddressing {
                ip_address: ip_address.into(),
                cidr: "10.200.0.0/24".into(),
                gateway: "10.200.0.1".into(),
            }),
            online: true,
        }
    }

    async fn assert_bff_online_nic_no_side_effects(pool: &StorePool, label: &str) {
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachNetwork'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(ops, 0, "{label}: refusal must journal nothing");
        let nics: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(nics, 0, "{label}: refusal must not write NIC desired state");
        assert_eq!(
            outbox_rows(pool).await,
            0,
            "{label}: refusal must not commit audit"
        );
    }

    #[tokio::test]
    async fn mutate_nic_online_attach_default_off_gate_refuses_before_journal() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_nic_fixture(
            &pool,
            "node-bff-nic-off",
            "net-bff-nic-off",
            "vm-bff-nic-off",
        )
        .await;
        let service = power_service(&pool);
        let ticket = audit_ticket("vm.nic_attach", "vm", "vm-bff-nic-off");
        let error = service
            .attach_vm_nic(
                bff_online_nic_request(
                    "vm-bff-nic-off",
                    "net-bff-nic-off",
                    "nic-bff-off",
                    "02:00:00:00:02:01",
                    "10.200.0.101",
                ),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect_err("default-off online NIC gate must refuse");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 501);
                assert_eq!(code, "FEATURE_UNAVAILABLE");
                assert!(message.contains("online-nic-attach"));
                assert!(message.contains("disabled and not advertised"));
            }
            other => panic!("expected FEATURE_UNAVAILABLE ClusterApi, got {other:?}"),
        }
        assert!(!ticket.was_committed());
        assert_bff_online_nic_no_side_effects(&pool, "default-off").await;
    }

    #[tokio::test]
    async fn mutate_nic_online_attach_refuses_malformed_partial_and_live_detach_replace_before_lookup(
    ) {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_nic_fixture(
            &pool,
            "node-bff-nic-bad",
            "net-bff-nic-bad",
            "vm-bff-nic-bad",
        )
        .await;
        let service = power_service(&pool).with_online_nic_attach_enabled(true);
        let base = bff_online_nic_request(
            "vm-bff-nic-bad",
            "net-bff-nic-bad",
            "nic-bff-bad",
            "02:00:00:00:02:11",
            "10.200.0.111",
        );
        let mut cases: Vec<(&str, chv_webui_bff::mutations::VmNicAttachmentRequest, &str)> = vec![
            (
                "online missing network_id",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    network_id: None,
                    ..base.clone()
                },
                "network_id is required",
            ),
            (
                "online derived attachment_id",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    attachment_id: "vm-bff-nic-bad-net-bff-nic-bad".into(),
                    ..base.clone()
                },
                "not derived from vm/network identity",
            ),
            (
                "online attachment_id equals network",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    attachment_id: "net-bff-nic-bad".into(),
                    ..base.clone()
                },
                "not derived from vm/network identity",
            ),
            (
                "online attachment_id equals vm",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    attachment_id: "vm-bff-nic-bad".into(),
                    ..base.clone()
                },
                "not derived from vm/network identity",
            ),
            (
                "online missing MAC",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    mac_address: None,
                    ..base.clone()
                },
                "mac_address is required",
            ),
            (
                "online empty MAC",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    mac_address: Some(String::new()),
                    ..base.clone()
                },
                "mac_address is required",
            ),
            (
                "online non-canonical uppercase MAC",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    mac_address: Some("02:00:00:00:02:AB".into()),
                    ..base.clone()
                },
                "lowercase canonical",
            ),
            (
                "online malformed MAC",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    mac_address: Some("not-a-mac".into()),
                    ..base.clone()
                },
                "mac_address",
            ),
            (
                "online missing addressing",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    addressing: None,
                    ..base.clone()
                },
                "addressing",
            ),
            (
                "online empty addressing ip",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "   ".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    ..base.clone()
                },
                "addressing.ip_address is required",
            ),
            (
                "online partial addressing missing cidr",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.111".into(),
                        cidr: String::new(),
                        gateway: "10.200.0.1".into(),
                    }),
                    ..base.clone()
                },
                "addressing is invalid",
            ),
            (
                "online partial addressing missing gateway",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.111".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: String::new(),
                    }),
                    ..base.clone()
                },
                "addressing is invalid",
            ),
        ];
        for (label, request, needle) in cases.drain(..) {
            let ticket = audit_ticket("vm.nic_attach", "vm", "vm-bff-nic-bad");
            let error = service
                .attach_vm_nic(request, "user-1".into(), Some(&ticket))
                .await
                .expect_err(label);
            assert!(
                matches!(&error, BffError::BadRequest(message) if message.contains(needle)),
                "{label}: expected BadRequest containing {needle:?}, got {error:?}"
            );
            assert!(!ticket.was_committed(), "{label}: no audit commit");
        }

        // Online detach/replace are refused at the adapter boundary too,
        // before any VM lookup/journal.
        for (label, request, needle) in [
            (
                "online detach",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-bff-nic-bad".into(),
                    attachment_id: "nic-bff-bad".into(),
                    network_id: None,
                    mac_address: None,
                    addressing: None,
                    online: true,
                },
                "online NIC detach is not supported; detach remains stopped-only",
            ),
            (
                "online replace",
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-bff-nic-bad".into(),
                    attachment_id: "nic-bff-bad".into(),
                    network_id: Some("net-bff-nic-bad".into()),
                    mac_address: Some("02:00:00:00:02:11".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.111".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    online: true,
                },
                "online NIC replace is not supported; replace remains stopped-only",
            ),
        ] {
            let error = if label == "online detach" {
                service.detach_vm_nic(request, "user-1".into(), None).await
            } else {
                service.replace_vm_nic(request, "user-1".into(), None).await
            }
            .expect_err(label);
            assert!(
                matches!(&error, BffError::BadRequest(message) if message.contains(needle)),
                "{label}: expected BadRequest containing {needle:?}, got {error:?}"
            );
        }
        assert_bff_online_nic_no_side_effects(&pool, "malformed/live-detach-replace").await;
    }

    #[tokio::test]
    async fn mutate_nic_online_attach_gate_enabled_forwards_online_and_journals_replays() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_bff_online_nic_fixture(&pool, "node-bff-nic-ok", "net-bff-nic-ok", "vm-bff-nic-ok")
            .await;

        // Adapter dispatch shape: online=true reaches the lifecycle request
        // with exact attachment bytes; online=false keeps offline shape.
        let attach_network_calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recording = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(RecordingLifecycle {
                media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                attach_network_calls: attach_network_calls.clone(),
                detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                replace_network_attachment_calls: std::sync::Arc::new(std::sync::Mutex::new(
                    Vec::new(),
                )),
                migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                image_upload_behavior: ImageUploadBehavior::Unsupported,
                restore_snapshot_error: None,
            }),
        )
        .with_online_nic_attach_enabled(true);
        recording
            .attach_vm_nic(
                bff_online_nic_request(
                    "vm-bff-nic-ok",
                    "net-bff-nic-ok",
                    "nic-bff-ok",
                    "02:00:00:00:02:21",
                    "10.200.0.121",
                ),
                "user-1".into(),
                None,
            )
            .await
            .expect("gate-enabled online NIC attach forwards to lifecycle");
        let calls = attach_network_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].online, "online intent must reach lifecycle");
        assert_eq!(calls[0].node_id, "node-bff-nic-ok");
        assert_eq!(calls[0].vm_id, "vm-bff-nic-ok");
        let attachment = calls[0].attachment.as_ref().expect("attachment");
        assert_eq!(attachment.attachment_id, "nic-bff-ok");
        assert_eq!(attachment.network_ref, "net-bff-nic-ok");
        assert_eq!(attachment.mac_address.as_deref(), Some("02:00:00:00:02:21"));
        let addressing = attachment.addressing.as_ref().expect("addressing");
        assert_eq!(addressing.ip_address, "10.200.0.121");
        assert_eq!(addressing.cidr, "10.200.0.0/24");
        assert_eq!(addressing.gateway, "10.200.0.1");

        recording
            .attach_vm_nic(
                chv_webui_bff::mutations::VmNicAttachmentRequest {
                    vm_id: "vm-bff-nic-ok".into(),
                    attachment_id: "nic-bff-offline".into(),
                    network_id: Some("net-bff-nic-ok".into()),
                    mac_address: Some("02:00:00:00:02:22".into()),
                    addressing: Some(cellhv_core_types::NicAddressing {
                        ip_address: "10.200.0.122".into(),
                        cidr: "10.200.0.0/24".into(),
                        gateway: "10.200.0.1".into(),
                    }),
                    online: false,
                },
                "user-1".into(),
                None,
            )
            .await
            .expect("offline NIC attach remains admitted without online intent");
        let calls = attach_network_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert!(
            !calls[1].online,
            "offline attach must not carry online intent"
        );

        // Real lifecycle: journals exact online correlation/NIC, exact retry
        // replays without a second operation or NIC, changed identity conflicts.
        let lifecycle = crate::lifecycle::LifecycleServiceImplementation::new(
            chv_controlplane_store::NodeRepository::new(pool.clone()),
            chv_controlplane_store::OperationRepository::new(pool.clone()),
            chv_controlplane_store::EventRepository::new(pool.clone()),
            chv_controlplane_store::DesiredStateRepository::new(pool.clone()),
        )
        .with_online_nic_attach_enabled(true);
        let service =
            ControlPlaneMutationService::new(pool.clone(), std::sync::Arc::new(lifecycle))
                .with_online_nic_attach_enabled(true);
        let ticket = audit_ticket("vm.nic_attach", "vm", "vm-bff-nic-ok");
        let response = service
            .attach_vm_nic(
                bff_online_nic_request(
                    "vm-bff-nic-ok",
                    "net-bff-nic-ok",
                    "nic-bff-ok",
                    "02:00:00:00:02:21",
                    "10.200.0.121",
                ),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("gate-enabled online NIC attach journals");
        assert!(response.accepted);
        assert!(ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 1);
        let (operation_id, correlation, status, dispatch_node): (
            String,
            Option<String>,
            String,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT operation_id, correlation_id, status, dispatch_node_id FROM operations \
             WHERE operation_type = 'AttachNetwork' AND resource_id = 'vm-bff-nic-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(response.task_id, operation_id);
        assert_eq!(status, "Accepted");
        assert_eq!(dispatch_node.as_deref(), Some("node-bff-nic-ok"));
        let correlation = correlation.expect("online NIC correlation");
        assert!(correlation.contains(r#""online":true"#), "{correlation}");
        assert!(
            correlation.contains(r#""online_authority":"core-managed""#),
            "{correlation}"
        );
        assert!(
            correlation.contains(r#""online_node_id":"node-bff-nic-ok""#),
            "{correlation}"
        );
        assert!(
            correlation.contains(r#""attachment_id":"nic-bff-ok""#)
                && correlation.contains(r#""network_ref":"net-bff-nic-ok""#),
            "{correlation}"
        );
        let nic: (String, String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT vm_id, network_id, mac_address, ip_address FROM vm_nic_desired_state \
             WHERE nic_id = 'nic-bff-ok'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(nic.0, "vm-bff-nic-ok");
        assert_eq!(nic.1, "net-bff-nic-ok");
        assert_eq!(nic.2.as_deref(), Some("02:00:00:00:02:21"));
        assert_eq!(nic.3.as_deref(), Some("10.200.0.121"));

        let replay = service
            .attach_vm_nic(
                bff_online_nic_request(
                    "vm-bff-nic-ok",
                    "net-bff-nic-ok",
                    "nic-bff-ok",
                    "02:00:00:00:02:21",
                    "10.200.0.121",
                ),
                "user-1".into(),
                None,
            )
            .await
            .expect("exact online NIC attach replay must succeed");
        assert!(replay.accepted);
        assert_eq!(
            replay.task_id, operation_id,
            "replay must return the journaled operation id"
        );
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachNetwork'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ops, 1, "replay must not journal a second operation");
        let nics: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(nics, 1, "replay must not duplicate the desired NIC row");

        let conflict = service
            .attach_vm_nic(
                bff_online_nic_request(
                    "vm-bff-nic-ok",
                    "net-bff-nic-ok",
                    "nic-bff-ok",
                    "02:00:00:00:02:29",
                    "10.200.0.129",
                ),
                "user-1".into(),
                None,
            )
            .await
            .expect_err("changed online NIC attachment identity must conflict");
        assert!(
            matches!(conflict, BffError::Conflict(_)),
            "expected Conflict, got {conflict:?}"
        );
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'AttachNetwork'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ops, 1, "conflict must not journal another operation");
    }

    async fn seed_nmi_vm(pool: &StorePool) {
        seed_power_vm(pool).await;
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
             VALUES ('node-power', 'x86_64', 1, 1024, 'legacy')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id) \
             VALUES ('vm-power', 1, 'Running', 'node-power')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES ('vm-power', 1, 'Running', 'healthy', 'node-power', 'Running')",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mutate_vm_nmi_mints_distinct_operations_and_commits_audit_ticket() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_nmi_vm(&pool).await;
        let service = power_service(&pool);

        let first_ticket = power_ticket("vm-power");
        let first = service
            .mutate_vm(
                "vm-power".into(),
                "nmi".into(),
                false,
                "user-1".into(),
                Some(&first_ticket),
            )
            .await
            .expect("first NMI must be accepted");
        assert!(first.accepted);
        assert!(
            first.task_id.starts_with("InjectNmiVm-"),
            "reported operation id: {}",
            first.task_id
        );
        assert!(
            first_ticket.was_committed(),
            "fresh NMI acceptance must commit the audit ticket"
        );
        assert_eq!(outbox_rows(&pool).await, 1);

        let second_ticket = power_ticket("vm-power");
        let second = service
            .mutate_vm(
                "vm-power".into(),
                "nmi".into(),
                false,
                "user-1".into(),
                Some(&second_ticket),
            )
            .await
            .expect("second NMI must be accepted");
        assert!(second.accepted);
        assert_ne!(
            first.task_id, second.task_id,
            "two distinct NMI invocations must journal two operations"
        );
        assert!(second_ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 2);

        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT operation_id, operation_type, status, idempotency_key \
             FROM operations WHERE operation_type = 'InjectNmiVm' ORDER BY rowid ASC",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, first.task_id);
        assert_eq!(rows[1].0, second.task_id);
        assert_eq!(rows[0].1, "InjectNmiVm");
        assert_eq!(rows[1].1, "InjectNmiVm");
        assert_eq!(rows[0].2, "Accepted");
        assert_eq!(rows[1].2, "Accepted");
        for row in &rows {
            assert!(row.3.starts_with("request:nmi-"), "key: {}", row.3);
        }
        assert_ne!(rows[0].3, rows[1].3);

        let desired: (i64, Option<String>) = sqlx::query_as(
            "SELECT desired_generation, desired_power_state \
             FROM vm_desired_state WHERE vm_id = 'vm-power'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(desired, (1, Some("Running".into())));
        let observed: (String, Option<String>) = sqlx::query_as(
            "SELECT runtime_status, observed_power_state \
             FROM vm_observed_state WHERE vm_id = 'vm-power'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(observed, ("Running".into(), Some("Running".into())));
    }

    #[tokio::test]
    async fn mutate_vm_nmi_caller_operation_id_replays_and_survives_guest_stop() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_nmi_vm(&pool).await;
        let service = power_service(&pool);

        let first = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "nmi".into(),
                false,
                Some("bff-nmi-caller".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect("caller-id NMI must accept");
        let operation_id = first.task_id;
        let key: String =
            sqlx::query_scalar("SELECT idempotency_key FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(key, "request:bff-nmi-caller");

        // NMI may stop/crash the guest; the exact caller-id retry must replay.
        sqlx::query(
            "UPDATE vm_desired_state SET desired_power_state = 'Stopped' \
             WHERE vm_id = 'vm-power'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE vm_observed_state SET runtime_status = 'Stopped', \
             observed_power_state = 'Stopped' WHERE vm_id = 'vm-power'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let replay_ticket = power_ticket("vm-power");
        let replay = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "nmi".into(),
                false,
                Some("bff-nmi-caller".into()),
                "user-1".into(),
                Some(&replay_ticket),
            )
            .await
            .expect("exact caller-id replay must succeed after guest stop");
        assert_eq!(replay.task_id, operation_id);
        assert!(
            !replay_ticket.was_committed(),
            "a pure replay must leave its ticket for the direct path"
        );
        assert_eq!(outbox_rows(&pool).await, 0);
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'InjectNmiVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ops, 1, "replay must not journal another NMI");

        // A fresh caller id after the guest stopped hits the strict power gate.
        let error = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "nmi".into(),
                false,
                Some("bff-nmi-fresh".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect_err("a fresh NMI on a stopped VM must be refused");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 409);
                assert_eq!(code, "INJECT_NMI_VM_NOT_RUNNING");
                assert!(message.contains("vm-power"), "{message}");
            }
            other => panic!("expected typed NMI refusal, got {other:?}"),
        }
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'InjectNmiVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ops, 1, "refusal must not journal another NMI");
    }

    #[tokio::test]
    async fn mutate_vm_nmi_refusal_preserves_typed_codes_and_status() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_nmi_vm(&pool).await;
        let service = power_service(&pool);

        sqlx::query(
            "UPDATE vm_desired_state SET desired_power_state = 'Stopped' \
             WHERE vm_id = 'vm-power'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let error = service
            .mutate_vm(
                "vm-power".into(),
                "nmi".into(),
                false,
                "user-1".into(),
                None,
            )
            .await
            .expect_err("stopped VM must refuse NMI");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 409);
                assert_eq!(code, "INJECT_NMI_VM_NOT_RUNNING");
                assert!(message.contains("vm-power"), "{message}");
            }
            other => panic!("expected ClusterApi 409, got {other:?}"),
        }

        sqlx::query(
            "UPDATE vm_desired_state SET desired_power_state = 'Running' \
             WHERE vm_id = 'vm-power'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE vm_observed_state SET observed_power_state = NULL WHERE vm_id = 'vm-power'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let error = service
            .mutate_vm(
                "vm-power".into(),
                "nmi".into(),
                false,
                "user-1".into(),
                None,
            )
            .await
            .expect_err("unobserved VM must refuse NMI");
        match error {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 409);
                assert_eq!(code, "INJECT_NMI_VM_STATE_UNOBSERVED");
                assert!(message.contains("vm-power"), "{message}");
            }
            other => panic!("expected ClusterApi 409, got {other:?}"),
        }

        let error = service
            .mutate_vm(
                "vm-missing".into(),
                "nmi".into(),
                false,
                "user-1".into(),
                None,
            )
            .await
            .expect_err("missing VM must be refused with 404");
        assert!(
            matches!(&error, BffError::NotFound(message) if message.contains("vm-missing")),
            "expected NotFound for missing VM, got {error:?}"
        );
        let ops: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'InjectNmiVm'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ops, 0, "refusals must not journal an NMI operation");
        assert_eq!(outbox_rows(&pool).await, 0);
    }

    #[tokio::test]
    async fn mutate_vm_nmi_validates_operation_id_and_rejects_non_nmi_supply() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_nmi_vm(&pool).await;
        let service = power_service(&pool);

        for (label, raw) in [
            ("colon", "bad:id".to_string()),
            ("empty", String::new()),
            ("too-long", "x".repeat(129)),
        ] {
            let error = service
                .mutate_vm_with_audit_and_operation_id(
                    "vm-power".into(),
                    "nmi".into(),
                    false,
                    Some(raw),
                    "user-1".into(),
                    None,
                )
                .await
                .expect_err("malformed operation_id must be rejected");
            match error {
                BffError::BadRequest(message) => {
                    assert!(
                        message.contains("invalid operation_id"),
                        "{label}: {message}"
                    );
                }
                other => panic!("{label}: expected BadRequest, got {other:?}"),
            }
        }

        let error = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "stop".into(),
                false,
                Some("op-not-nmi".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect_err("operation_id on a non-nmi action must be rejected");
        assert!(
            matches!(&error, BffError::BadRequest(message)
                if message.contains("only supported for the nmi action")),
            "expected BadRequest, got {error:?}"
        );

        let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(ops, 0, "rejected requests must not journal operations");
        assert_eq!(outbox_rows(&pool).await, 0);
        let power: Option<String> = sqlx::query_scalar(
            "SELECT desired_power_state FROM vm_desired_state WHERE vm_id = 'vm-power'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(power.as_deref(), Some("Running"));
    }

    #[tokio::test]
    async fn mutate_vm_nmi_audit_coupling_commits_and_replay_leaves_ticket_uncommitted() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_nmi_vm(&pool).await;
        let service = power_service(&pool);

        let ticket = power_ticket("vm-power");
        let first = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "nmi".into(),
                false,
                Some("bff-nmi-audit".into()),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect("audited NMI must accept");
        assert!(ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 1);

        let replay_ticket = power_ticket("vm-power");
        let replay = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "nmi".into(),
                false,
                Some("bff-nmi-audit".into()),
                "user-1".into(),
                Some(&replay_ticket),
            )
            .await
            .expect("replay must succeed");
        assert_eq!(replay.task_id, first.task_id);
        assert!(
            !replay_ticket.was_committed(),
            "a pure replay must leave its ticket uncommitted"
        );
        assert_eq!(outbox_rows(&pool).await, 1);
    }

    #[tokio::test]
    async fn mutate_vm_nmi_rolls_back_acceptance_when_outbox_enqueue_fails() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_nmi_vm(&pool).await;
        let service = power_service(&pool);
        let ticket = power_ticket("vm-power");
        sqlx::query("DROP TABLE audit_outbox")
            .execute(&pool)
            .await
            .expect("drop outbox table");

        let error = service
            .mutate_vm_with_audit_and_operation_id(
                "vm-power".into(),
                "nmi".into(),
                false,
                Some("bff-nmi-rollback".into()),
                "user-1".into(),
                Some(&ticket),
            )
            .await
            .expect_err("a failed evidence enqueue must fail the mutation");
        assert!(matches!(error, BffError::Internal(_)), "got {error:?}");
        assert!(
            !ticket.was_committed(),
            "a rolled-back enqueue must not mark the ticket committed"
        );

        let (status, operation_type): (String, String) = sqlx::query_as(
            "SELECT status, operation_type FROM operations WHERE idempotency_key = ?",
        )
        .bind("request:bff-nmi-rollback")
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(operation_type, "InjectNmiVm");
        assert_eq!(
            status, "Pending",
            "operation acceptance must roll back with the failed enqueue"
        );
        let desired: (i64, Option<String>) = sqlx::query_as(
            "SELECT desired_generation, desired_power_state \
             FROM vm_desired_state WHERE vm_id = 'vm-power'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(desired, (1, Some("Running".into())));
    }

    async fn seed_balloon_vm(pool: &StorePool, vm_id: &str, balloon: Option<(i64, i64, i64)>) {
        sqlx::query(
            "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-balloon', 'host', 'host')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name) \
             VALUES (?, 'node-balloon', ?)",
        )
        .bind(vm_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
        let (enabled, size, deflate, reporting) = match balloon {
            Some((size, deflate, reporting)) => {
                (Some(1i64), Some(size), Some(deflate), Some(reporting))
            }
            None => (None, None, None, None),
        };
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state, target_node_id, cpu_count, \
              memory_bytes, balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
              balloon_free_page_reporting) \
             VALUES (?, 1, 'Running', 'node-balloon', 2, 4096, ?, ?, ?, ?)",
        )
        .bind(vm_id)
        .bind(enabled)
        .bind(size)
        .bind(deflate)
        .bind(reporting)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, health_status, node_id, \
              observed_power_state) \
             VALUES (?, 1, 'Running', 'healthy', 'node-balloon', 'Running')",
        )
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
    }

    /// #1254: the real in-process `MutationService::set_vm_balloon_target`
    /// validates persisted device/bounds before journaling, commits the
    /// audit ticket with the adopted target write, replays exact caller
    /// operation ids without a second operation, and refuses mismatched or
    /// balloon-less requests with typed errors.
    #[tokio::test]
    async fn set_vm_balloon_target_validates_audits_replays_and_refuses() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_balloon_vm(&pool, "vm-balloon", Some((0, 0, 1))).await;
        seed_balloon_vm(&pool, "vm-plain", None).await;
        let service = power_service(&pool);

        let first_ticket = power_ticket("vm-balloon");
        let first = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                512,
                None,
                "user-1".into(),
                Some(&first_ticket),
            )
            .await
            .expect("balloon target must be accepted");
        assert!(first.accepted);
        assert!(first_ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 1);
        let desired: (i64, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes, balloon_deflate_on_oom, \
                    balloon_free_page_reporting \
             FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(desired.0 > 1, "generation must advance: {}", desired.0);
        assert_eq!(
            (desired.1, desired.2, desired.3),
            (Some(512), Some(0), Some(1))
        );
        let operation_id = first.task_id.clone();
        let correlation: String =
            sqlx::query_scalar("SELECT correlation_id FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            correlation.contains("balloon_bytes=512"),
            "unexpected correlation: {correlation}"
        );

        // Explicit caller operation id: accepted once, exact replay returns
        // the same task without committing the replay ticket, mismatched
        // target is refused as Conflict and leaves state/operations intact.
        let explicit = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                1024,
                Some("bff-balloon-op".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect("explicit-id balloon target accepted");
        assert!(
            explicit.task_id.starts_with("ResizeVm-"),
            "CP mints the operation id: {}",
            explicit.task_id
        );
        let explicit_key: String =
            sqlx::query_scalar("SELECT idempotency_key FROM operations WHERE operation_id = ?")
                .bind(&explicit.task_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(explicit_key, "request:bff-balloon-op");
        let replay_ticket = power_ticket("vm-balloon");
        let replay = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                1024,
                Some("bff-balloon-op".into()),
                "user-1".into(),
                Some(&replay_ticket),
            )
            .await
            .expect("exact replay must succeed");
        assert_eq!(replay.task_id, explicit.task_id);
        assert!(
            !replay_ticket.was_committed(),
            "a pure replay must leave its ticket uncommitted"
        );
        assert_eq!(
            outbox_rows(&pool).await,
            1,
            "a pure replay must not journal another adopted audit row"
        );
        let ops_before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-balloon'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let conflict = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                2048,
                Some("bff-balloon-op".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect_err("mismatched replay must conflict");
        assert!(
            matches!(conflict, BffError::Conflict(_)),
            "got {conflict:?}"
        );
        let ops_after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE resource_id = 'vm-balloon'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            ops_after, ops_before,
            "refusal must not journal an operation"
        );
        let stored: i64 = sqlx::query_scalar(
            "SELECT balloon_size_bytes FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, 1024);

        // Refusals validate before journaling and preserve typed status.
        let outbox_before = outbox_rows(&pool).await;
        let ops_before_refusals: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        for (vm_id, target, expected_bad_request) in [
            ("vm-balloon", 4096u64, true),
            ("vm-balloon", 4097, true),
            ("vm-balloon", (i64::MAX as u64) + 1, true),
            ("vm-plain", 512, false),
        ] {
            let error = service
                .set_vm_balloon_target(vm_id.into(), target, None, "user-1".into(), None)
                .await
                .expect_err("invalid balloon target must be refused");
            if expected_bad_request {
                assert!(
                    matches!(error, BffError::BadRequest(_)),
                    "{vm_id}/{target}: {error:?}"
                );
            } else {
                assert!(
                    matches!(error, BffError::Conflict(_)),
                    "{vm_id}/{target}: {error:?}"
                );
            }
        }
        let unknown = service
            .set_vm_balloon_target("vm-missing".into(), 512, None, "user-1".into(), None)
            .await
            .expect_err("unknown vm must be NotFound");
        assert!(matches!(unknown, BffError::NotFound(_)), "got {unknown:?}");
        let bad_op = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                512,
                Some("bad:id".into()),
                "user-1".into(),
                None,
            )
            .await
            .expect_err("unsafe operation id must be BadRequest");
        assert!(matches!(bad_op, BffError::BadRequest(_)), "got {bad_op:?}");
        assert_eq!(outbox_rows(&pool).await, outbox_before);
        let ops_final: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            ops_final, ops_before_refusals,
            "refused requests must not journal operations"
        );
        assert_eq!(ops_before_refusals, ops_after);
    }

    #[tokio::test]
    async fn set_vm_balloon_target_refuses_non_running_power_states_before_journaling() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_balloon_vm(&pool, "vm-balloon", Some((0, 0, 1))).await;
        let service = power_service(&pool);

        for (label, desired, observed, expected_code) in [
            (
                "stopped",
                "Stopped",
                Some("Stopped"),
                "BALLOON_TARGET_VM_NOT_RUNNING",
            ),
            (
                "paused",
                "Running",
                Some("Paused"),
                "BALLOON_TARGET_VM_NOT_RUNNING",
            ),
            (
                "unknown",
                "Running",
                Some("Unknown"),
                "BALLOON_TARGET_VM_STATE_UNOBSERVED",
            ),
            (
                "desired-unknown",
                "Unknown",
                Some("Running"),
                "BALLOON_TARGET_VM_STATE_UNOBSERVED",
            ),
            (
                "missing-observed",
                "Running",
                None,
                "BALLOON_TARGET_VM_STATE_UNOBSERVED",
            ),
        ] {
            sqlx::query(
                "UPDATE vm_desired_state SET desired_power_state = ? WHERE vm_id = 'vm-balloon'",
            )
            .bind(desired)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("DELETE FROM vm_observed_state WHERE vm_id = 'vm-balloon'")
                .execute(&pool)
                .await
                .unwrap();
            if let Some(observed) = observed {
                sqlx::query(
                    "INSERT INTO vm_observed_state \
                     (vm_id, observed_generation, runtime_status, health_status, node_id, \
                      observed_power_state) \
                     VALUES ('vm-balloon', 1, 'Running', 'healthy', 'node-balloon', ?)",
                )
                .bind(observed)
                .execute(&pool)
                .await
                .unwrap();
            }
            let ticket = power_ticket("vm-balloon");
            let error = service
                .set_vm_balloon_target(
                    "vm-balloon".into(),
                    1024,
                    None,
                    "user-1".into(),
                    Some(&ticket),
                )
                .await
                .expect_err("non-running VM must refuse balloon target");
            match error {
                BffError::ClusterApi { status, code, .. } => {
                    assert_eq!(status, 409, "{label}");
                    assert_eq!(code, expected_code, "{label}");
                }
                other => panic!("{label}: expected typed ClusterApi refusal, got {other:?}"),
            }
            assert!(
                !ticket.was_committed(),
                "{label}: refusal must not commit audit"
            );
            let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(ops, 0, "{label}: refusal must journal nothing");
            assert_eq!(outbox_rows(&pool).await, 0, "{label}: no audit outbox row");
            let (generation, target): (i64, Option<i64>) = sqlx::query_as(
                "SELECT desired_generation, balloon_size_bytes \
                 FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!((generation, target), (1, Some(0)), "{label}: target intact");
        }
    }

    /// #1254 review (finding 1): the CP BFF's duplicated balloon gates must
    /// not reject an exact caller-id replay after the VM stops or pauses.
    /// Replay returns the stored task id without committing the replay ticket,
    /// journaling state/operations, or changing target/generation. Mismatched
    /// id reuse still conflicts and a fresh non-Running request still refuses
    /// typed with no journal.
    #[tokio::test]
    async fn set_vm_balloon_target_exact_replay_survives_stop_and_pause_without_journaling() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        seed_balloon_vm(&pool, "vm-balloon", Some((0, 0, 1))).await;
        seed_balloon_vm(&pool, "vm-other", Some((0, 0, 1))).await;
        let service = power_service(&pool);

        let first_ticket = power_ticket("vm-balloon");
        let first = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                1024,
                Some("bff-balloon-replay".into()),
                "user-1".into(),
                Some(&first_ticket),
            )
            .await
            .expect("fresh explicit balloon target accepted");
        assert!(first_ticket.was_committed());
        assert!(first.task_id.starts_with("ResizeVm-"));
        assert_eq!(outbox_rows(&pool).await, 1);
        let (generation_before, target_before): (i64, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes \
             FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(target_before, Some(1024));
        let operations_before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE resource_id != 'unused'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let events_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap();

        // Seed an unrelated operation type under another caller key.
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, correlation_id, requested_at)
               VALUES ('StopVm-bff-type', 'request:bff-balloon-wrong-type', 'vm', 'vm-balloon',
                       'StopVm', 'Accepted', NULL,
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&pool)
        .await
        .expect("seed unrelated operation for type-conflict check");
        let operations_before_checks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
            .fetch_one(&pool)
            .await
            .unwrap();
        let events_before_checks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(operations_before, operations_before_checks - 1);
        assert_eq!(events_before, events_before_checks);

        for (label, desired, observed) in [
            ("stopped", "Stopped", "Stopped"),
            ("paused", "Running", "Paused"),
        ] {
            sqlx::query(
                "UPDATE vm_desired_state SET desired_power_state = ? WHERE vm_id = 'vm-balloon'",
            )
            .bind(desired)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE vm_observed_state SET observed_power_state = ? WHERE vm_id = 'vm-balloon'",
            )
            .bind(observed)
            .execute(&pool)
            .await
            .unwrap();

            let replay_ticket = power_ticket("vm-balloon");
            let replay = service
                .set_vm_balloon_target(
                    "vm-balloon".into(),
                    1024,
                    Some("bff-balloon-replay".into()),
                    "user-1".into(),
                    Some(&replay_ticket),
                )
                .await
                .unwrap_or_else(|e| panic!("{label}: exact replay must succeed, got {e:?}"));
            assert_eq!(replay.task_id, first.task_id, "{label}: same stored id");
            assert!(
                !replay_ticket.was_committed(),
                "{label}: replay ticket stays uncommitted"
            );
            assert_eq!(
                outbox_rows(&pool).await,
                1,
                "{label}: replay must not enqueue audit"
            );
            let (generation_now, target_now): (i64, Option<i64>) = sqlx::query_as(
                "SELECT desired_generation, balloon_size_bytes \
                 FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                (generation_now, target_now),
                (generation_before, target_before),
                "{label}: replay leaves target/generation unchanged"
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM operations")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                operations_before_checks,
                "{label}: replay must not journal operations"
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                events_before_checks,
                "{label}: replay must not emit events"
            );

            for (conflict_label, vm_id, target) in [
                ("target", "vm-balloon", 2048u64),
                ("vm", "vm-other", 1024u64),
            ] {
                let error = service
                    .set_vm_balloon_target(
                        vm_id.into(),
                        target,
                        Some("bff-balloon-replay".into()),
                        "user-1".into(),
                        None,
                    )
                    .await
                    .expect_err("mismatched replay must conflict");
                assert!(
                    matches!(error, BffError::Conflict(_)),
                    "{label}/{conflict_label}: expected Conflict, got {error:?}"
                );
            }
            let error = service
                .set_vm_balloon_target(
                    "vm-balloon".into(),
                    1024,
                    Some("bff-balloon-wrong-type".into()),
                    "user-1".into(),
                    None,
                )
                .await
                .expect_err("operation-type mismatch must conflict");
            assert!(
                matches!(error, BffError::Conflict(_)),
                "{label}/type: expected Conflict, got {error:?}"
            );
            assert_eq!(outbox_rows(&pool).await, 1);
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM operations")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                operations_before_checks
            );
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                events_before_checks
            );
        }

        // Fresh extras while stopped still refuse with typed 409 and neither
        // journal nor commit audit.
        sqlx::query(
            "UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-balloon'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE vm_observed_state SET observed_power_state = 'Stopped' WHERE vm_id = 'vm-balloon'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let fresh_ticket = power_ticket("vm-balloon");
        let error = service
            .set_vm_balloon_target(
                "vm-balloon".into(),
                1024,
                Some("bff-balloon-fresh-stopped".into()),
                "user-1".into(),
                Some(&fresh_ticket),
            )
            .await
            .expect_err("fresh stopped request must refuse");
        match error {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!(status, 409);
                assert_eq!(code, "BALLOON_TARGET_VM_NOT_RUNNING");
            }
            other => panic!("expected typed ClusterApi refusal, got {other:?}"),
        }
        assert!(!fresh_ticket.was_committed());
        assert_eq!(outbox_rows(&pool).await, 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM operations")
                .fetch_one(&pool)
                .await
                .unwrap(),
            operations_before_checks
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM events")
                .fetch_one(&pool)
                .await
                .unwrap(),
            events_before_checks
        );
        let (generation_final, target_final): (i64, Option<i64>) = sqlx::query_as(
            "SELECT desired_generation, balloon_size_bytes \
             FROM vm_desired_state WHERE vm_id = 'vm-balloon'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (generation_final, target_final),
            (generation_before, target_before)
        );
    }

    fn empty_recording_lifecycle() -> RecordingLifecycle {
        RecordingLifecycle {
            media_boot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            detach_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            attach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            detach_network_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            replace_network_attachment_calls: std::sync::Arc::new(
                std::sync::Mutex::new(Vec::new()),
            ),
            migrate_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            resize_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            restore_snapshot_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            image_upload_behavior: ImageUploadBehavior::Unsupported,
            restore_snapshot_error: None,
        }
    }

    fn recording_lifecycle_with_upload(behavior: ImageUploadBehavior) -> RecordingLifecycle {
        let mut lifecycle = empty_recording_lifecycle();
        lifecycle.image_upload_behavior = behavior;
        lifecycle
    }

    fn image_upload_spec(
        image_id: &str,
        operation_id: &str,
        size: u64,
    ) -> chv_webui_bff::mutations::ImageUploadSpec {
        chv_webui_bff::mutations::ImageUploadSpec {
            image_id: image_id.into(),
            operation_id: operation_id.into(),
            node_id: "node-1".into(),
            format: "qcow2".into(),
            expected_size_bytes: size,
            expected_sha256: None,
            requested_by: "operator-1".into(),
        }
    }

    #[tokio::test]
    async fn image_budget_accounts_committed_inflight_and_releases_on_drop() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        sqlx::query(
            "INSERT INTO images (image_id, display_name, size_bytes, status) \
             VALUES ('img-a', 'img-a', 60, 'available'), \
                    ('img-del', 'img-del', 500, 'deleted'), \
                    ('img-null', 'img-null', NULL, 'available')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(empty_recording_lifecycle()),
        )
        .with_image_storage_budget_bytes(100);

        // Committed 60 bytes leaves 40 bytes of budget.
        let reservation = service.reserve_image_upload("op-1", 30).await.unwrap();
        assert_eq!(
            service.image_inflight.lock().unwrap().get("op-1"),
            Some(&30)
        );

        // Duplicate operation id while in flight refuses 409.
        match service.reserve_image_upload("op-1", 1).await.unwrap_err() {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (409, "IMAGE_UPLOAD_IN_FLIGHT"));
            }
            other => panic!("expected in-flight refusal, got {other:?}"),
        }

        // Another upload that would push committed+inflight above budget is
        // refused with 507 before touching the lifecycle service.
        match service.reserve_image_upload("op-2", 11).await.unwrap_err() {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (507, "INSUFFICIENT_STORAGE"));
            }
            other => panic!("expected budget refusal, got {other:?}"),
        }

        // Exactly filling the remaining budget is allowed, then refused once
        // the reservation is live.
        let second = service.reserve_image_upload("op-2", 10).await.unwrap();
        assert!(service.reserve_image_upload("op-3", 1).await.is_err());

        // Dropping reservations releases in-flight bytes immediately.
        drop(reservation);
        assert_eq!(service.image_inflight.lock().unwrap().len(), 1);
        drop(second);
        assert!(service.image_inflight.lock().unwrap().is_empty());
        let fresh = service.reserve_image_upload("op-3", 40).await.unwrap();
        drop(fresh);
    }

    #[tokio::test]
    async fn image_adapter_default_unsupported_maps_501_and_releases_inflight() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(empty_recording_lifecycle()),
        );
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        let error = service
            .upload_image(image_upload_spec("img-1", "op-1", 16), rx, None)
            .await
            .unwrap_err();
        match error {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (501, "FEATURE_UNAVAILABLE"));
            }
            other => panic!("expected 501 FEATURE_UNAVAILABLE, got {other:?}"),
        }
        assert!(service.image_inflight.lock().unwrap().is_empty());

        let error = service
            .delete_image(
                chv_webui_bff::mutations::ImageDeleteSpec {
                    image_id: "img-1".into(),
                    operation_id: "op-del".into(),
                    node_id: "node-1".into(),
                    requested_by: "operator-1".into(),
                },
                None,
            )
            .await
            .unwrap_err();
        match error {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (501, "FEATURE_UNAVAILABLE"));
            }
            other => panic!("expected 501 FEATURE_UNAVAILABLE, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn image_adapter_rejects_bad_specs_before_lifecycle_or_reservation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(empty_recording_lifecycle()),
        );
        for (label, spec) in [
            ("zero", image_upload_spec("img-1", "op-1", 0)),
            (
                "oversize",
                image_upload_spec("img-1", "op-1", 100 * 1024 * 1024 * 1024 + 1),
            ),
            (
                "format",
                chv_webui_bff::mutations::ImageUploadSpec {
                    format: "raw".into(),
                    ..image_upload_spec("img-1", "op-1", 16)
                },
            ),
            ("traversal", image_upload_spec("../escape", "op-1", 16)),
            ("slash", image_upload_spec("a/b", "op-1", 16)),
        ] {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            let error = service.upload_image(spec, rx, None).await.unwrap_err();
            assert!(
                matches!(error, BffError::BadRequest(_)),
                "{label}: got {error:?}"
            );
            assert!(
                service.image_inflight.lock().unwrap().is_empty(),
                "{label}: rejected spec must not leave an in-flight reservation"
            );
        }
    }

    #[test]
    fn image_delete_result_validation_rejects_mismatched_identity_and_paths() {
        let spec = chv_webui_bff::mutations::ImageDeleteSpec {
            image_id: "img-1".into(),
            operation_id: "op-del".into(),
            node_id: "node-1".into(),
            requested_by: "operator-1".into(),
        };
        let valid = chv_webui_bff::mutations::ImageDeleteResult {
            image_id: "img-1".into(),
            node_id: "node-1".into(),
            existed: true,
            deleted: true,
            replayed: false,
            absolute_path: "/var/lib/chv/stord/images/img-1.qcow2".into(),
        };
        assert!(ControlPlaneMutationService::validate_image_delete_result(&spec, &valid).is_ok());
        let mut wrong_id = valid.clone();
        wrong_id.image_id = "img-2".into();
        assert!(
            ControlPlaneMutationService::validate_image_delete_result(&spec, &wrong_id).is_err()
        );
        let mut wrong_node = valid.clone();
        wrong_node.node_id = "node-2".into();
        assert!(
            ControlPlaneMutationService::validate_image_delete_result(&spec, &wrong_node).is_err()
        );
        for bad_path in [
            "",
            "relative/img-1.qcow2",
            "/var/lib/chv/stord/images/../img-1.qcow2",
            "/var/lib/chv/stord/images/img-2.qcow2",
        ] {
            let mut bad = valid.clone();
            bad.absolute_path = bad_path.into();
            assert!(
                ControlPlaneMutationService::validate_image_delete_result(&spec, &bad).is_err(),
                "path should be rejected: {bad_path}"
            );
        }
    }

    #[tokio::test]
    async fn image_success_keeps_reservation_until_explicit_release_across_bff_window() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(recording_lifecycle_with_upload(ImageUploadBehavior::Valid)),
        )
        .with_image_storage_budget_bytes(100);

        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        let result = service
            .upload_image(image_upload_spec("img-1", "op-1", 60), rx, None)
            .await
            .unwrap();
        assert_eq!(result.image_id, "img-1");

        // The CP returns success to the BFF but keeps the reservation counted
        // across the window before the BFF metadata row commits/cleans up.
        assert_eq!(
            service.image_inflight.lock().unwrap().get("op-1"),
            Some(&60)
        );

        // A concurrent upload that would overcommit the remaining 40 bytes is
        // refused while the first is still in that BFF window.
        let (_tx2, rx2) = tokio::sync::mpsc::channel(1);
        let error = service
            .upload_image(image_upload_spec("img-2", "op-2", 41), rx2, None)
            .await
            .unwrap_err();
        match error {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (507, "INSUFFICIENT_STORAGE"));
            }
            other => panic!("expected budget refusal, got {other:?}"),
        }
        assert_eq!(
            service
                .image_inflight
                .lock()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec!["op-1"],
            "refused concurrent upload must not replace/leak reservations"
        );

        // Only after the BFF confirms metadata commit or cleanup may the CP
        // release the reservation, allowing the pending concurrent upload.
        service.release_image_upload("op-1").await.unwrap();
        assert!(service.image_inflight.lock().unwrap().is_empty());
        let (_tx3, rx3) = tokio::sync::mpsc::channel(1);
        let concurrent = service
            .upload_image(image_upload_spec("img-2", "op-2", 41), rx3, None)
            .await
            .unwrap();
        assert_eq!(concurrent.image_id, "img-2");
        assert_eq!(
            service.image_inflight.lock().unwrap().get("op-2"),
            Some(&41)
        );
        service.release_image_upload("op-2").await.unwrap();

        assert!(matches!(
            service.release_image_upload("").await.unwrap_err(),
            BffError::BadRequest(_)
        ));
    }

    #[tokio::test]
    async fn image_pre_result_error_and_invalid_results_release_reservation() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = ControlPlaneMutationService::new(
            pool,
            std::sync::Arc::new(recording_lifecycle_with_upload(
                ImageUploadBehavior::Failure,
            )),
        );
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        let error = service
            .upload_image(image_upload_spec("img-1", "op-fail", 16), rx, None)
            .await
            .unwrap_err();
        match error {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (503, "NODE_UNAVAILABLE"));
            }
            other => panic!("expected 503 NODE_UNAVAILABLE, got {other:?}"),
        }
        assert!(service.image_inflight.lock().unwrap().is_empty());

        for (label, behavior) in [
            ("format", ImageUploadBehavior::WrongFormat),
            ("size", ImageUploadBehavior::WrongSize),
            ("sha", ImageUploadBehavior::WrongSha),
            ("path", ImageUploadBehavior::WrongPath),
            ("image_id", ImageUploadBehavior::WrongImageId),
        ] {
            let pool = chv_controlplane_store::test_util::create_test_pool().await;
            let service = ControlPlaneMutationService::new(
                pool,
                std::sync::Arc::new(recording_lifecycle_with_upload(behavior)),
            );
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            let mut spec = image_upload_spec("img-1", "op-invalid", 16);
            spec.expected_sha256 = Some("a".repeat(64));
            let error = service.upload_image(spec, rx, None).await.unwrap_err();
            assert!(
                matches!(error, BffError::Internal(_)),
                "{label}: expected internal refusal, got {error:?}"
            );
            assert!(
                service.image_inflight.lock().unwrap().is_empty(),
                "{label}: invalid result must release reservation"
            );
        }
    }

    #[tokio::test]
    async fn image_budget_serializes_reservation_with_metadata_commit_and_release() {
        let pool = chv_controlplane_store::test_util::create_test_pool().await;
        let service = ControlPlaneMutationService::new(
            pool.clone(),
            std::sync::Arc::new(empty_recording_lifecycle()),
        )
        .with_image_storage_budget_bytes(100);

        // Existing reservation op-b holds 60 bytes while no image row is
        // committed yet.
        let existing = service.reserve_image_upload("op-b", 60).await.unwrap();
        assert_eq!(
            service.image_inflight.lock().unwrap().get("op-b"),
            Some(&60)
        );

        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        *service.image_budget_probe.lock().unwrap() = Some((entered.clone(), release.clone()));
        let service_a = service.clone();
        let reserve_a =
            tokio::spawn(async move { service_a.reserve_image_upload("op-a", 60).await });
        tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
            .await
            .expect("reservation reaches committed-sum read");

        // Interleave the BFF metadata commit (inserting the 60-byte image
        // row) and the post-commit release of op-b while op-a is between the
        // committed read and reservation insertion. The gate must keep
        // release blocked so op-a still sees op-b's in-flight reservation and
        // refuses instead of using a stale zero committed sum to overcommit.
        sqlx::query(
            "INSERT INTO images (image_id, display_name, size_bytes, status) \
             VALUES ('img-b', 'img-b', 60, 'available')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let service_release = service.clone();
        let release_task =
            tokio::spawn(async move { service_release.release_image_upload("op-b").await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !release_task.is_finished(),
            "explicit release must serialize with reserve accounting"
        );
        release.notify_one();
        *service.image_budget_probe.lock().unwrap() = None;
        match reserve_a.await.unwrap() {
            Err(BffError::ClusterApi { status, code, .. }) => {
                assert_eq!((status, code.as_str()), (507, "INSUFFICIENT_STORAGE"));
            }
            other => panic!("expected budget refusal, got {other:?}"),
        }
        release_task.await.unwrap().unwrap();
        assert!(service.image_inflight.lock().unwrap().is_empty());
        drop(existing);

        // Now committed=60 and in-flight is empty, leaving exactly 40 bytes.
        let fits = service.reserve_image_upload("op-c", 40).await.unwrap();
        assert!(service.reserve_image_upload("op-d", 1).await.is_err());
        drop(fits);
        assert!(service.image_inflight.lock().unwrap().is_empty());
    }

    #[test]
    fn map_image_service_error_maps_old_node_and_typed_refusals() {
        let unsupported = map_image_service_error(ControlPlaneServiceError::Unsupported(
            "old node says unimplemented".into(),
        ));
        match unsupported {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 501);
                assert_eq!(code, "FEATURE_UNAVAILABLE");
                assert_eq!(message, "old node says unimplemented");
            }
            other => panic!("expected 501 FEATURE_UNAVAILABLE, got {other:?}"),
        }
        let unavailable = map_image_service_error(ControlPlaneServiceError::NodeUnavailable(
            "node down".into(),
        ));
        match unavailable {
            BffError::ClusterApi { status, code, .. } => {
                assert_eq!((status, code.as_str()), (503, "NODE_UNAVAILABLE"));
            }
            other => panic!("expected 503 NODE_UNAVAILABLE, got {other:?}"),
        }
        let typed = map_image_service_error(ControlPlaneServiceError::ClusterApi {
            status: 422,
            code: "IMAGE_SIZE_MISMATCH".into(),
            message: "too short".into(),
        });
        match typed {
            BffError::ClusterApi {
                status,
                code,
                message,
            } => {
                assert_eq!(status, 422);
                assert_eq!(code, "IMAGE_SIZE_MISMATCH");
                assert_eq!(message, "too short");
            }
            other => panic!("expected verbatim typed refusal, got {other:?}"),
        }
    }
}

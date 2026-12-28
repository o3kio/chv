//! #1213: control-plane helpers for stopped-VM ISO media and firmware
//! boot-order operations.
//!
//! The control plane validates and normalizes the additive request carriers,
//! persists the complete correlation envelope used by dispatch and by the
//! failure-only optimistic-state revert, and enforces the default-off
//! capability gates before journaling.

use cellhv_core_types::{require_safe_id, validate_iso_media_source_path, IsoMediaAttachmentRef};
use chv_controlplane_store::{MediaBootRevert, StoreError, StorePool, VmMediaDesiredStateRow};
use control_plane_node_api::control_plane_node_api as proto;
use serde::{Deserialize, Serialize};

use crate::error::ControlPlaneServiceError;

/// Exact operator-facing refusal for a stopped-only ISO media / boot-order
/// mutation that cannot prove the VM is stopped.
pub(crate) const MEDIA_BOOT_STOPPED_MESSAGE: &str =
    "stop the VM before changing ISO media or boot order";

/// Complete dispatch/correlation envelope stored in `operations.correlation_id`
/// for `AttachIsoMedia`, `DetachIsoMedia`, and `UpdateBootOrder`.
///
/// The store extracts the `revert` object for failure-only optimistic-state
/// rollback; dispatch parses `attachment` / `attachment_id` /
/// `ordered_attachment_ids` for the agent RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MediaBootCorrelation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<IsoMediaAttachmentRef>,
    pub attachment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordered_attachment_ids: Option<Vec<String>>,
    pub revert: MediaBootRevert,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<u64>,
}

/// Convert the additive proto media carrier into the validated Core media
/// attachment model. `read_only` is implicit: the type is read-only by
/// definition and no caller-settable flag exists.
pub(crate) fn iso_media_attachment_from_proto(
    attachment: proto::IsoMediaAttachmentSpec,
) -> Result<IsoMediaAttachmentRef, ControlPlaneServiceError> {
    let converted = IsoMediaAttachmentRef {
        attachment_id: attachment.attachment_id.trim().to_string(),
        source_path: attachment.source_path,
    };
    converted.validate().map_err(core_validation_error)?;
    Ok(converted)
}

pub(crate) fn core_validation_error(error: chv_errors::ChvError) -> ControlPlaneServiceError {
    ControlPlaneServiceError::InvalidArgument(error.to_string())
}

/// Decode the additive `expected_generation` wire field for media/boot-order
/// requests. Proto3 absence is `0`, so zero is the compatible legacy/auto
/// shape (`None`); positive values must fit the durable signed journal column
/// and overflow fails closed as an invalid argument. The explicit JSON `0`
/// rejection is enforced at the BFF route before this wire conversion.
pub(crate) fn expected_generation_from_proto(
    expected_generation: u64,
) -> Result<Option<u64>, ControlPlaneServiceError> {
    if expected_generation == 0 {
        return Ok(None);
    }
    if i64::try_from(expected_generation).is_err() {
        return Err(ControlPlaneServiceError::InvalidArgument(format!(
            "expected_generation {expected_generation} must fit in a signed 64-bit integer"
        )));
    }
    Ok(Some(expected_generation))
}

/// Validate an ordered boot-order list: safe unique ids, bounded, and
/// storage/media-only references checked separately against durable state.
pub(crate) fn validate_boot_order_ids(
    ordered_attachment_ids: &[String],
) -> Result<(), ControlPlaneServiceError> {
    let encoded_len = serde_json::to_string(ordered_attachment_ids)
        .map(|encoded| encoded.len())
        .unwrap_or(usize::MAX);
    if encoded_len > 65536 {
        return Err(ControlPlaneServiceError::InvalidArgument(
            "boot_order encoded list exceeds 65536 bytes".into(),
        ));
    }
    let mut seen = std::collections::HashSet::with_capacity(ordered_attachment_ids.len());
    for id in ordered_attachment_ids {
        require_safe_id(id, "boot_order.attachment_id").map_err(core_validation_error)?;
        if !seen.insert(id.as_str()) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "duplicate boot_order attachment_id {id}"
            )));
        }
    }
    Ok(())
}

/// Serialize the correlation envelope stored on the operation row.
pub(crate) fn encode_correlation(
    correlation: &MediaBootCorrelation,
) -> Result<String, ControlPlaneServiceError> {
    serde_json::to_string(correlation).map_err(|error| {
        ControlPlaneServiceError::Internal(format!(
            "failed to encode ISO media/boot-order correlation: {error}"
        ))
    })
}

/// Parse the correlation envelope written by the lifecycle accept path.
pub(crate) fn decode_correlation(raw: Option<&str>) -> Result<MediaBootCorrelation, StoreError> {
    let Some(raw) = raw else {
        return Err(StoreError::InvalidConfiguration {
            reason: "ISO media/boot-order operation has no correlation payload".to_string(),
        });
    };
    let correlation: MediaBootCorrelation =
        serde_json::from_str(raw).map_err(|error| StoreError::InvalidConfiguration {
            reason: format!(
                "ISO media/boot-order operation correlation payload is malformed: {error}"
            ),
        })?;
    validate_correlation(&correlation)?;
    Ok(correlation)
}

fn validate_correlation(correlation: &MediaBootCorrelation) -> Result<(), StoreError> {
    if correlation.revert.media.is_none() && correlation.revert.boot_order.is_none() {
        return Err(StoreError::InvalidConfiguration {
            reason: "ISO media/boot-order correlation has no revert payload".to_string(),
        });
    }
    if let Some(attachment) = correlation.attachment.as_ref() {
        attachment
            .validate()
            .map_err(|error| StoreError::InvalidConfiguration {
                reason: format!(
                    "ISO media/boot-order correlation has an invalid attachment: {error}"
                ),
            })?;
        if attachment.attachment_id != correlation.attachment_id {
            return Err(StoreError::InvalidConfiguration {
                reason: "ISO media/boot-order correlation attachment identity is inconsistent"
                    .to_string(),
            });
        }
        if correlation.ordered_attachment_ids.is_some() {
            return Err(StoreError::InvalidConfiguration {
                reason: "ISO media attach correlation must not carry a boot-order list".to_string(),
            });
        }
    }
    if let Some(ids) = correlation.ordered_attachment_ids.as_ref() {
        for id in ids {
            require_safe_id(id, "boot_order.attachment_id").map_err(|error| {
                StoreError::InvalidConfiguration {
                    reason: format!(
                        "ISO media/boot-order correlation has an invalid boot_order id: {error}"
                    ),
                }
            })?;
        }
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                return Err(StoreError::InvalidConfiguration {
                    reason: "ISO media/boot-order correlation has duplicate boot_order ids"
                        .to_string(),
                });
            }
        }
    }
    if let Some(media) = correlation.revert.media.as_ref() {
        if media.vm_id.trim().is_empty() || !chv_common::is_safe_id(&media.vm_id) {
            return Err(StoreError::InvalidConfiguration {
                reason: "ISO media correlation has no safe VM binding".to_string(),
            });
        }
        if media.attachment_id != correlation.attachment_id {
            return Err(StoreError::InvalidConfiguration {
                reason: "ISO media correlation revert attachment identity is inconsistent"
                    .to_string(),
            });
        }
    }
    if let Some(order) = correlation.revert.boot_order.as_ref() {
        if order.vm_id.trim().is_empty() || !chv_common::is_safe_id(&order.vm_id) {
            return Err(StoreError::InvalidConfiguration {
                reason: "boot-order correlation has no safe VM binding".to_string(),
            });
        }
    }
    Ok(())
}

/// Whether a recorded correlation is the same stable request as `candidate`.
/// `prior` state is deliberately not compared: a replay may observe a newer
/// desired-state value while still binding the same target intent.
pub(crate) fn replay_correlation_matches(
    recorded: &MediaBootCorrelation,
    candidate: &MediaBootCorrelation,
) -> bool {
    recorded.expected_generation == candidate.expected_generation
        && recorded.attachment == candidate.attachment
        && recorded.attachment_id == candidate.attachment_id
        && recorded.ordered_attachment_ids == candidate.ordered_attachment_ids
        && recorded.revert.media.as_ref().map(|media| &media.vm_id)
            == candidate.revert.media.as_ref().map(|media| &media.vm_id)
        && recorded
            .revert
            .boot_order
            .as_ref()
            .map(|order| &order.vm_id)
            == candidate
                .revert
                .boot_order
                .as_ref()
                .map(|order| &order.vm_id)
}

/// Durable VM boot identity and power state needed for stopped/firmware
/// admission.
#[derive(Debug, Clone)]
pub(crate) struct MediaBootVmState {
    pub desired_power_state: Option<String>,
    pub runtime_status: Option<String>,
    pub observed_power_state: Option<String>,
    pub boot_mode: Option<String>,
    pub boot_v1_mode: Option<String>,
    pub boot_contract_version: Option<i64>,
    pub desired_generation: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct MediaBootVmStateRow {
    desired_power_state: Option<String>,
    runtime_status: Option<String>,
    observed_power_state: Option<String>,
    boot_mode: Option<String>,
    boot_v1_mode: Option<String>,
    boot_contract_version: Option<i64>,
    desired_generation: Option<i64>,
}

pub(crate) async fn load_media_boot_vm_state(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Option<MediaBootVmState>, ControlPlaneServiceError> {
    let row = sqlx::query_as::<_, MediaBootVmStateRow>(
        r#"
        SELECT vds.desired_power_state,
               vos.runtime_status,
               vos.observed_power_state,
               vds.boot_mode,
               vds.boot_v1_mode,
               vds.boot_contract_version,
               vds.desired_generation
        FROM live_vms v
        JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        LEFT JOIN vm_observed_state vos ON vos.vm_id = v.vm_id
        WHERE v.vm_id = ?
        "#,
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "failed to read ISO media/boot-order VM state for {vm_id}: {e}"
        ))
    })?;
    Ok(row.map(|row| MediaBootVmState {
        desired_power_state: row.desired_power_state,
        runtime_status: row.runtime_status,
        observed_power_state: row.observed_power_state,
        boot_mode: row.boot_mode,
        boot_v1_mode: row.boot_v1_mode,
        boot_contract_version: row.boot_contract_version,
        desired_generation: row.desired_generation,
    }))
}

impl MediaBootVmState {
    /// Same stopped-state precedence as the B1 stopped advertisement: a
    /// missing observed row fails closed, authority runtime
    /// `Failed`/`Pending` fails closed, otherwise explicit observed power
    /// overrides legacy runtime_status.
    pub(crate) fn is_durably_stopped(&self) -> bool {
        let Some(runtime_status) = self.runtime_status.as_deref() else {
            return false;
        };
        let runtime = runtime_status.trim();
        if matches!(runtime, "Failed" | "Pending") {
            return false;
        }
        let explicit_observed = self
            .observed_power_state
            .as_deref()
            .map(str::trim)
            .filter(|state| !state.is_empty() && !state.eq_ignore_ascii_case("unknown"));
        let observed = match explicit_observed {
            Some(state) => Some(state),
            None => (!runtime.is_empty()).then_some(runtime),
        };
        let desired_stopped = self
            .desired_power_state
            .as_deref()
            .map(str::trim)
            .is_some_and(|state| matches!(state, "Stopped" | "Created"));
        let observed_stopped =
            observed.is_some_and(|state| matches!(state, "Stopped" | "Created" | "Shutdown"));
        desired_stopped && observed_stopped
    }

    /// Direct-kernel boot has no device selection; non-empty boot order and
    /// boot-order edits are refused for it.
    pub(crate) fn is_direct_kernel(&self) -> bool {
        if self.boot_contract_version == Some(1) {
            return self.boot_v1_mode.as_deref() == Some("direct_kernel");
        }
        self.boot_mode.as_deref() == Some("direct_kernel")
    }
}

/// Reject explicit expected generation when it no longer matches the durable
/// VM desired generation. `auto` (absent explicit generation) skips this
/// pre-check and lets the operation journal reserve one.
pub(crate) fn ensure_expected_generation_matches(
    state: &MediaBootVmState,
    expected_generation: Option<u64>,
    vm_id: &str,
) -> Result<(), ControlPlaneServiceError> {
    if let Some(expected) = expected_generation {
        let current = state
            .desired_generation
            .and_then(|value| u64::try_from(value).ok())
            .ok_or_else(|| {
                ControlPlaneServiceError::FailedPrecondition(format!(
                    "vm {vm_id} has no positive durable desired_generation; refusing stale \
                     generation {expected}"
                ))
            })?;
        if current != expected {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "expected_generation {expected} does not match vm {vm_id} current desired \
                 generation {current}"
            )));
        }
    }
    Ok(())
}

/// Verify that an admin-approved media registration exists for the target
/// node: `images` row with `image_type='iso_media'`, `format='raw'`,
/// `status='available'`, exact registered absolute path, and either node-wide
/// (`node_id IS NULL`) or bound to the target node.
pub(crate) async fn ensure_media_registered_for_node(
    pool: &StorePool,
    attachment: &IsoMediaAttachmentRef,
    node_id: &str,
) -> Result<(), ControlPlaneServiceError> {
    validate_iso_media_source_path(&attachment.source_path, "media.source_path")
        .map_err(core_validation_error)?;
    let exists: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM images
        WHERE status = 'available'
          AND image_type = 'iso_media'
          AND format = 'raw'
          AND source_url = ?
          AND (node_id IS NULL OR node_id = ?)
        "#,
    )
    .bind(&attachment.source_path)
    .bind(node_id)
    .fetch_one(pool)
    .await
    .map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "failed to check ISO media registration for '{}': {e}",
            attachment.source_path
        ))
    })?;
    if exists == 0 {
        return Err(ControlPlaneServiceError::FailedPrecondition(format!(
            "ISO media source path '{}' is not registered/approved for node {node_id}; an \
             administrator must register the media before attach",
            attachment.source_path
        )));
    }
    Ok(())
}

/// Collect the attachment ids eligible for firmware boot ordering: attached
/// storage volumes plus attached media attachments.
pub(crate) async fn load_bootable_attachment_ids(
    pool: &StorePool,
    vm_id: &str,
) -> Result<std::collections::BTreeSet<String>, ControlPlaneServiceError> {
    let mut eligible =
        chv_controlplane_store::resolve_attached_storage_attachment_ids(pool, vm_id)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to resolve attached storage attachment ids for boot order on vm {vm_id}: {e}"
                ))
            })?;
    let media_ids: Vec<String> = sqlx::query_scalar(
        "SELECT attachment_id FROM vm_media_desired_state \
         WHERE vm_id = ? AND desired_status = 'Attached' ORDER BY attachment_id",
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| {
        ControlPlaneServiceError::Internal(format!(
            "failed to read media attachments for boot order on vm {vm_id}: {e}"
        ))
    })?;
    eligible.extend(media_ids);
    Ok(eligible)
}

pub(crate) async fn ensure_boot_order_references_exist(
    pool: &StorePool,
    vm_id: &str,
    ordered_attachment_ids: &[String],
) -> Result<(), ControlPlaneServiceError> {
    if ordered_attachment_ids.is_empty() {
        return Ok(());
    }
    let eligible = load_bootable_attachment_ids(pool, vm_id).await?;
    for id in ordered_attachment_ids {
        if !eligible.contains(id) {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "boot_order attachment_id '{id}' does not reference an existing storage or \
                 media attachment on vm {vm_id}; network/PXE boot entries are not eligible"
            )));
        }
    }
    Ok(())
}

async fn load_boot_order_json(
    pool: &StorePool,
    vm_id: &str,
) -> Result<Option<Vec<String>>, ControlPlaneServiceError> {
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT boot_order_json FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to read boot order for vm {vm_id}: {e}"
                ))
            })?;
    match raw.flatten() {
        None => Ok(None),
        Some(text) => serde_json::from_str(&text).map(Some).map_err(|error| {
            ControlPlaneServiceError::Internal(format!(
                "stored boot_order_json for vm {vm_id} is malformed: {error}"
            ))
        }),
    }
}

/// Reject detaching a media attachment still referenced by the VM's current
/// boot order until the order is edited first.
pub(crate) async fn ensure_media_not_referenced_by_boot_order(
    pool: &StorePool,
    vm_id: &str,
    attachment_id: &str,
) -> Result<(), ControlPlaneServiceError> {
    let order = load_boot_order_json(pool, vm_id).await?;
    if order
        .as_ref()
        .is_some_and(|order| order.iter().any(|id| id == attachment_id))
    {
        return Err(ControlPlaneServiceError::InvalidArgument(format!(
            "ISO media attachment '{attachment_id}' is still referenced by boot_order on vm \
             {vm_id}; update boot order first"
        )));
    }
    Ok(())
}

/// Reject detaching an ordinary storage volume still referenced by the VM's
/// current firmware boot order. Resolves the authoritative attachment id
/// (explicit online id or legacy volume id) from the durable attach
/// correlation before comparing; an empty/absent boot order is unaffected.
pub(crate) async fn ensure_storage_not_referenced_by_boot_order(
    pool: &StorePool,
    vm_id: &str,
    volume_id: &str,
) -> Result<(), ControlPlaneServiceError> {
    let Some(order) = load_boot_order_json(pool, vm_id).await? else {
        return Ok(());
    };
    if order.is_empty() {
        return Ok(());
    }
    let attachment_id =
        chv_controlplane_store::resolve_attached_storage_attachment_id(pool, vm_id, volume_id)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to resolve storage attachment id for volume {volume_id} on vm {vm_id} \
             before detach admission: {e}"
                ))
            })?
            .unwrap_or_else(|| volume_id.to_string());
    let referenced = order
        .iter()
        .find(|id| id.as_str() == attachment_id.as_str() || id.as_str() == volume_id)
        .cloned();
    if let Some(referenced) = referenced {
        return Err(ControlPlaneServiceError::InvalidArgument(format!(
            "STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER: storage attachment '{referenced}' is still \
             referenced by boot_order on vm {vm_id}; update boot order first"
        )));
    }
    Ok(())
}

/// Ensure a fresh media attachment id does not collide with existing media,
/// storage volume, or network attachment ids on the same VM.
pub(crate) async fn ensure_media_attachment_id_unique(
    pool: &StorePool,
    vm_id: &str,
    attachment_id: &str,
) -> Result<(), ControlPlaneServiceError> {
    let existing_media = sqlx::query_scalar::<_, Option<String>>(
        "SELECT vm_id FROM vm_media_desired_state WHERE vm_id = ? AND attachment_id = ?",
    )
    .bind(vm_id)
    .bind(attachment_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ControlPlaneServiceError::Internal(format!("failed to check media id: {e}")))?;
    if existing_media.is_some() {
        return Ok(());
    }
    let storage_attachment_ids =
        chv_controlplane_store::resolve_attached_storage_attachment_ids(pool, vm_id)
            .await
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to resolve storage attachment ids for media collision check on vm \
                     {vm_id}: {e}"
                ))
            })?;
    if storage_attachment_ids.contains(attachment_id) {
        return Err(ControlPlaneServiceError::Conflict(format!(
            "attachment_id '{attachment_id}' is already used by a storage attachment on vm {vm_id}"
        )));
    }
    let nic_collision: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM vm_nic_desired_state WHERE vm_id = ? AND nic_id = ?",
    )
    .bind(vm_id)
    .bind(attachment_id)
    .fetch_one(pool)
    .await
    .map_err(|e| ControlPlaneServiceError::Internal(format!("failed to check nic id: {e}")))?;
    if nic_collision > 0 {
        return Err(ControlPlaneServiceError::Conflict(format!(
            "attachment_id '{attachment_id}' is already used by a network attachment on vm {vm_id}"
        )));
    }
    Ok(())
}

pub(crate) fn media_row_from_attachment(
    vm_id: &str,
    attachment: &IsoMediaAttachmentRef,
) -> VmMediaDesiredStateRow {
    VmMediaDesiredStateRow {
        vm_id: vm_id.to_string(),
        attachment_id: attachment.attachment_id.clone(),
        source_path: attachment.source_path.clone(),
        desired_status: "Attached".to_string(),
    }
}

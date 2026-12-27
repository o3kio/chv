use crate::error::ControlPlaneServiceError;
use async_trait::async_trait;
use chv_controlplane_store::{
    AlertCreateInput, AlertRepository, EventAppendInput, EventRepository,
    NetworkObservedStateInput, NodeObservedStateInput, NodeRepository, ObservedStateRepository,
    VmMetricsInput, VmObservedStateInput, VolumeObservedStateInput,
};
use chv_controlplane_types::domain::{
    EventSeverity, EventType, Generation, NodeId, NodeState, OperationId, ResourceId,
};
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::str::FromStr;
use tracing::{debug, warn};

/// Normalize the additive wire observation into the stored canonical
/// PascalCase value. Empty/whitespace and `unknown` (case-insensitive) mean
/// "no explicit observation" and are stored as SQL NULL rather than being
/// inferred from the desired projection.
fn normalize_observed_power_state(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "created" => "Created",
        "running" => "Running",
        "stopped" => "Stopped",
        "paused" => "Paused",
        "failed" => "Failed",
        "deleted" => "Deleted",
        _ => return Some(trimmed.to_string()),
    };
    Some(canonical.to_string())
}

/// Clamp an agent-supplied report timestamp to control-plane receive time.
/// Historical timestamps are preserved verbatim; future timestamps are capped
/// at receipt so clock skew cannot persist future-dated operational rows or
/// keep a freshness gate open on observed state.
fn clamp_reported_timestamp(reported_unix_ms: i64, received_unix_ms: i64) -> i64 {
    reported_unix_ms.min(received_unix_ms)
}

#[async_trait]
pub trait TelemetryService: Send + Sync {
    async fn report_node_state(
        &self,
        request: proto::NodeStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn report_vm_state(
        &self,
        request: proto::VmStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn report_volume_state(
        &self,
        request: proto::VolumeStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn report_network_state(
        &self,
        request: proto::NetworkStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn publish_event(
        &self,
        request: proto::PublishEventRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn publish_alert(
        &self,
        request: proto::PublishAlertRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    async fn report_migration_progress(
        &self,
        request: proto::MigrationProgress,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;
}

#[derive(Clone)]
pub struct TelemetryServiceImplementation {
    node_repo: NodeRepository,
    observed_state_repo: ObservedStateRepository,
    event_repo: EventRepository,
    alert_repo: AlertRepository,
}

impl TelemetryServiceImplementation {
    pub fn new(
        node_repo: NodeRepository,
        observed_state_repo: ObservedStateRepository,
        event_repo: EventRepository,
        alert_repo: AlertRepository,
    ) -> Self {
        Self {
            node_repo,
            observed_state_repo,
            event_repo,
            alert_repo,
        }
    }

    async fn ensure_reporting_node(
        &self,
        node_id: &NodeId,
        observed_unix_ms: i64,
    ) -> Result<(), ControlPlaneServiceError> {
        self.node_repo
            .ensure_node_record(node_id, None, None, observed_unix_ms)
            .await?;
        Ok(())
    }
}

use chv_controlplane_types::constants::{
    ALERT_STATUS_OPEN, STATUS_OK, SUMMARY_ALERT_PUBLISHED, SUMMARY_EVENT_PUBLISHED,
    SUMMARY_NETWORK_STATE_REPORTED, SUMMARY_NODE_STATE_REPORTED, SUMMARY_VM_STATE_REPORTED,
    SUMMARY_VOLUME_STATE_REPORTED,
};

#[async_trait]
impl TelemetryService for TelemetryServiceImplementation {
    async fn report_node_state(
        &self,
        request: proto::NodeStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let gen = if request.observed_generation.is_empty() {
            Generation::new(0)
        } else {
            Generation::from_str(&request.observed_generation).map_err(|_| {
                ControlPlaneServiceError::InvalidArgument("invalid observed_generation".into())
            })?
        };

        let state = NodeState::from_str(&request.state).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid node state: {}",
                request.state
            ))
        })?;

        let received_unix_ms = chv_common::now_unix_ms();
        let observed_unix_ms = clamp_reported_timestamp(request.reported_unix_ms, received_unix_ms);

        self.ensure_reporting_node(&node_id, observed_unix_ms)
            .await?;

        self.observed_state_repo
            .upsert_node(&NodeObservedStateInput {
                node_id,
                observed_generation: gen,
                observed_state: state,
                health_status: Some(request.health_status),
                runtime_status: None,
                state_reason: if request.last_error.is_empty() {
                    None
                } else {
                    Some(request.last_error)
                },
                entered_unix_ms: None,
                observed_unix_ms,
            })
            .await?;

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: "".into(),
                status: STATUS_OK.into(),
                node_observed_generation: gen.to_string(),
                error_code: "".into(),
                human_summary: SUMMARY_NODE_STATE_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn report_vm_state(
        &self,
        request: proto::VmStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let vm_id = ResourceId::new(request.vm_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid vm_id: {}", e))
        })?;

        let gen = if request.observed_generation.is_empty() {
            Generation::new(0)
        } else {
            Generation::from_str(&request.observed_generation).map_err(|_| {
                ControlPlaneServiceError::InvalidArgument("invalid observed_generation".into())
            })?
        };

        // #1249 review: VM observed timestamps are agent-clock supplied, so a
        // skewed/future `reported_unix_ms` must not be persisted verbatim and
        // keep the NMI freshness gate open. Clamp future timestamps to the
        // control-plane receive time while preserving legitimate historical
        // reports. Admission still fails closed on any future persisted row.
        let received_unix_ms = chv_common::now_unix_ms();
        let observed_unix_ms = clamp_reported_timestamp(request.reported_unix_ms, received_unix_ms);

        self.ensure_reporting_node(&node_id, observed_unix_ms)
            .await?;

        let memory_actual_bytes = request
            .memory_actual_bytes
            .and_then(|bytes| i64::try_from(bytes).ok());
        self.observed_state_repo
            .upsert_vm(&VmObservedStateInput {
                node_id: Some(node_id),
                vm_id: vm_id.clone(),
                observed_generation: gen,
                runtime_status: request.runtime_status,
                health_status: Some(request.health_status),
                observed_power_state: normalize_observed_power_state(&request.observed_power_state),
                // #1254: carry live actual memory only when the runtime
                // reported it; absent stays NULL (readback null, never 0).
                memory_actual_bytes,
                cloud_hypervisor_pid: None,
                api_socket_path: None,
                last_error: if request.last_error.is_empty() {
                    None
                } else {
                    Some(request.last_error)
                },
                last_transition_unix_ms: None,
                observed_unix_ms,
            })
            .await?;

        // Store runtime counters if any are present (non-zero/reported).
        if request.memory_bytes_total > 0
            || memory_actual_bytes.is_some()
            || request.disk_bytes_read > 0
            || request.disk_bytes_written > 0
            || request.net_bytes_rx > 0
            || request.net_bytes_tx > 0
        {
            let _ = self
                .observed_state_repo
                .insert_vm_metrics(&VmMetricsInput {
                    vm_id: vm_id.clone(),
                    collected_unix_ms: observed_unix_ms,
                    cpu_percent: request.cpu_percent,
                    memory_bytes_used: request.memory_bytes_used,
                    memory_bytes_total: request.memory_bytes_total,
                    memory_actual_bytes,
                    disk_bytes_read: request.disk_bytes_read,
                    disk_bytes_written: request.disk_bytes_written,
                    net_bytes_rx: request.net_bytes_rx,
                    net_bytes_tx: request.net_bytes_tx,
                })
                .await;
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: "".into(),
                status: STATUS_OK.into(),
                node_observed_generation: gen.to_string(),
                error_code: "".into(),
                human_summary: SUMMARY_VM_STATE_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn report_volume_state(
        &self,
        request: proto::VolumeStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let volume_id = ResourceId::new(request.volume_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid volume_id: {}", e))
        })?;

        let gen = if request.observed_generation.is_empty() {
            Generation::new(0)
        } else {
            Generation::from_str(&request.observed_generation).map_err(|_| {
                ControlPlaneServiceError::InvalidArgument("invalid observed_generation".into())
            })?
        };

        // #1081: an empty field is unknown/unattached. A non-empty value is
        // an identity the agent claims, so validate it instead of silently
        // persisting a malformed FK.
        let attached_vm_id = if request.attached_vm_id.is_empty() {
            None
        } else {
            Some(
                ResourceId::new(request.attached_vm_id.as_str()).map_err(|e| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "invalid attached_vm_id: {e}"
                    ))
                })?,
            )
        };

        let received_unix_ms = chv_common::now_unix_ms();
        let observed_unix_ms = clamp_reported_timestamp(request.reported_unix_ms, received_unix_ms);

        self.ensure_reporting_node(&node_id, observed_unix_ms)
            .await?;

        self.observed_state_repo
            .upsert_volume(&VolumeObservedStateInput {
                volume_id,
                observed_generation: gen,
                runtime_status: request.runtime_status,
                health_status: Some(request.health_status),
                attached_vm_id,
                device_path: None,
                export_path: None,
                last_transition_unix_ms: None,
                observed_unix_ms,
                reporting_node_id: Some(node_id.clone()),
            })
            .await?;

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: "".into(),
                status: STATUS_OK.into(),
                node_observed_generation: gen.to_string(),
                error_code: "".into(),
                human_summary: SUMMARY_VOLUME_STATE_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn report_network_state(
        &self,
        request: proto::NetworkStateReport,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let network_id = ResourceId::new(request.network_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid network_id: {}", e))
        })?;

        let gen = if request.observed_generation.is_empty() {
            Generation::new(0)
        } else {
            Generation::from_str(&request.observed_generation).map_err(|_| {
                ControlPlaneServiceError::InvalidArgument("invalid observed_generation".into())
            })?
        };

        let received_unix_ms = chv_common::now_unix_ms();
        let observed_unix_ms = clamp_reported_timestamp(request.reported_unix_ms, received_unix_ms);

        self.ensure_reporting_node(&node_id, observed_unix_ms)
            .await?;

        let upsert = self
            .observed_state_repo
            .upsert_network(&NetworkObservedStateInput {
                network_id,
                observed_generation: gen,
                runtime_status: request.runtime_status,
                health_status: Some(request.health_status),
                exposure_status: None,
                applied_unix_ms: None,
                observed_unix_ms,
            })
            .await;
        match upsert {
            Ok(()) => {}
            // A stale nwd topology can outlive its `networks` row (hard delete
            // or out-of-band churn), and the observed-state FK then maps to
            // `NotFound`. Network observed state is best-effort: drop the
            // report instead of returning NOT_FOUND, which the agent treats as
            // retryable and would permanently wedge the head of its ordered
            // telemetry queue.
            Err(chv_controlplane_store::StoreError::NotFound { id, .. }) => {
                // Debug, not warn: the agent re-reports the same stale nwd
                // topology every tick, so a warning would spam the log.
                debug!(network_id = %id, "dropping network observed state for unknown network");
            }
            Err(e) => return Err(e.into()),
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: "".into(),
                status: STATUS_OK.into(),
                node_observed_generation: gen.to_string(),
                error_code: "".into(),
                human_summary: SUMMARY_NETWORK_STATE_REPORTED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn publish_event(
        &self,
        request: proto::PublishEventRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let meta = request
            .meta
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))?;

        // Agent-generated events use synthetic operation_ids that don't exist in the
        // operations table. Skip the FK to avoid constraint failures.
        let op_id: Option<OperationId> = None;

        let severity = EventSeverity::from_str(&request.severity).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid severity: {}",
                request.severity
            ))
        })?;

        let event_type = EventType::from_str(&request.event_type).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid event_type: {}",
                request.event_type
            ))
        })?;

        let received_unix_ms = chv_common::now_unix_ms();
        let occurred_unix_ms = clamp_reported_timestamp(meta.request_unix_ms, received_unix_ms);

        self.ensure_reporting_node(&node_id, occurred_unix_ms)
            .await?;

        if let Err(e) = self
            .event_repo
            .append(&EventAppendInput {
                operation_id: op_id,
                node_id: Some(node_id),
                resource_kind: None,
                resource_id: None,
                severity,
                event_type,
                message: request.summary,
                details: if request.details_json.is_empty() {
                    None
                } else {
                    Some(String::from_utf8(request.details_json).map_err(|_| {
                        ControlPlaneServiceError::InvalidArgument(
                            "details_json is not valid UTF-8".into(),
                        )
                    })?)
                },
                occurred_unix_ms,
                actor_id: None,
                requested_by: Some(meta.requested_by),
                correlation_id: None,
            })
            .await
        {
            warn!(error = %e, node_id = %request.node_id, "failed to persist event, skipping");
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_EVENT_PUBLISHED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn publish_alert(
        &self,
        request: proto::PublishAlertRequest,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let node_id = NodeId::new(request.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let meta = request
            .meta
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))?;

        let operation_id = meta.operation_id.trim();
        if operation_id.is_empty() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "operation_id cannot be empty".into(),
            ));
        }
        let op_id = OperationId::new(operation_id.to_string()).ok();

        let severity = EventSeverity::from_str(&request.severity).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid severity: {}",
                request.severity
            ))
        })?;

        let received_unix_ms = chv_common::now_unix_ms();
        let request_unix_ms = clamp_reported_timestamp(meta.request_unix_ms, received_unix_ms);

        self.ensure_reporting_node(&node_id, request_unix_ms)
            .await?;

        // CREATE PERSISTENT ALERT
        if let Err(e) = self
            .alert_repo
            .create(&AlertCreateInput {
                alert_type: request.alert_type.clone(),
                severity,
                resource_kind: None, // Could infer from alert_type if standard
                resource_id: None,
                node_id: Some(node_id.clone()),
                status: ALERT_STATUS_OPEN.into(),
                message: request.summary.clone(),
                operation_id: Some(operation_id.to_string()),
                opened_unix_ms: request_unix_ms,
            })
            .await
        {
            warn!(error = %e, node_id = %request.node_id, "failed to persist alert, skipping");
        }

        // Also emit event for the alert
        if let Err(e) = self
            .event_repo
            .append(&EventAppendInput {
                operation_id: op_id,
                node_id: Some(node_id),
                resource_kind: None,
                resource_id: None,
                severity,
                event_type: EventType::Health,
                message: format!("[ALERT] {}", request.summary),
                details: if request.details_json.is_empty() {
                    None
                } else {
                    Some(
                        String::from_utf8(request.details_json.clone()).map_err(|_| {
                            ControlPlaneServiceError::InvalidArgument(
                                "details_json is not valid UTF-8".into(),
                            )
                        })?,
                    )
                },
                occurred_unix_ms: request_unix_ms,
                actor_id: None,
                requested_by: Some(meta.requested_by),
                correlation_id: None,
            })
            .await
        {
            warn!(error = %e, node_id = %request.node_id, "failed to persist alert event, skipping");
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: SUMMARY_ALERT_PUBLISHED.into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn report_migration_progress(
        &self,
        request: proto::MigrationProgress,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        // Update the migrations table with progress from the agent
        let pool = self.observed_state_repo.pool();

        match crate::migration::update_migration_progress(
            pool,
            &request.node_id,
            &request.vm_id,
            &request.operation_id,
            request.phase,
            request.bytes_transferred,
            request.total_bytes,
            request.convergence_round,
            request.dirty_blocks_remaining,
        )
        .await
        {
            Ok(()) => {}
            Err(ChvError::AccessDenied { resource, reason }) => {
                warn!(
                    vm_id = %request.vm_id,
                    operation_id = %request.operation_id,
                    node_id = %request.node_id,
                    %reason,
                    "rejected migration progress from a node that does not own the migration"
                );
                return Err(ControlPlaneServiceError::PermissionDenied(format!(
                    "access denied: {resource} — {reason}"
                )));
            }
            Err(e) => {
                // Do not acknowledge a progress update that was not persisted:
                // an ACK would tell the agent the row is fresh, the reaper
                // would see a false stall, and the report would be lost. The
                // agent retries on error.
                warn!(
                    vm_id = %request.vm_id,
                    operation_id = %request.operation_id,
                    error = %e,
                    "failed to update migration progress"
                );
                return Err(ControlPlaneServiceError::Internal(format!(
                    "failed to persist migration progress: {e}"
                )));
            }
        }

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: request.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: "migration progress updated".into(),
                receiver_url: String::new(),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_reported_timestamp, normalize_observed_power_state};

    #[test]
    fn normalize_observed_power_state_treats_empty_and_unknown_as_no_observation() {
        assert_eq!(normalize_observed_power_state(""), None);
        assert_eq!(normalize_observed_power_state("   "), None);
        assert_eq!(normalize_observed_power_state("unknown"), None);
        assert_eq!(normalize_observed_power_state(" UnKnOwN "), None);
    }

    #[test]
    fn normalize_observed_power_state_canonicalizes_wire_values() {
        assert_eq!(
            normalize_observed_power_state("running"),
            Some("Running".to_string())
        );
        assert_eq!(
            normalize_observed_power_state("STOPPED"),
            Some("Stopped".to_string())
        );
        assert_eq!(
            normalize_observed_power_state("Paused"),
            Some("Paused".to_string())
        );
        assert_eq!(
            normalize_observed_power_state("Created"),
            Some("Created".to_string())
        );
        assert_eq!(
            normalize_observed_power_state("Failed"),
            Some("Failed".to_string())
        );
    }

    #[test]
    fn clamp_reported_timestamp_caps_future_and_preserves_historical() {
        assert_eq!(clamp_reported_timestamp(2_000, 1_000), 1_000);
        assert_eq!(clamp_reported_timestamp(1_000, 2_000), 1_000);
        assert_eq!(clamp_reported_timestamp(1_000, 1_000), 1_000);
    }
}

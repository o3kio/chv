use crate::audit_coupling::AdoptedAudit;
use crate::error::ControlPlaneServiceError;
use async_trait::async_trait;
use chv_controlplane_store::{
    DesiredStateRepository, EventAppendInput, EventRepository, NetworkDesiredStateInput,
    NetworkExposureInput, NetworkL2Input, NodeRepository, NodeStatePatchInput,
    ObservedStateRepository, OperationRepository, OperationStatusUpdateInput, VmDesiredStateInput,
    VolumeDesiredStateInput,
};
use chv_controlplane_types::constants::STATUS_OK;
use chv_controlplane_types::domain::{
    EventSeverity, EventType, Generation, NodeId, NodeState, OperationId, OperationStatus,
    ResourceId, ResourceKind,
};
use chv_controlplane_types::fragment::{NetworkSpec, NodeSpec, VmSpec, VolumeSpec};
use control_plane_node_api::control_plane_node_api as proto;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

/// `(vlan_id, uplink_iface, l2_segment_id, role)` read from `networks`.
type NetworkL2Row = (Option<i64>, Option<String>, Option<String>, String);

#[async_trait]
pub trait ReconcileService: Send + Sync {
    /// Persist a node desired-state fragment.
    ///
    /// `audit` is the request's pre-minted audit-outbox row (#706). When
    /// present, the implementation enqueues it inside the desired-state
    /// write's transaction, so the evidence commits with the fragment
    /// or not at all. The convergence event appended afterwards is a
    /// separate commit (see the residual window documented in
    /// `docs/specs/component/audit-log.md`).
    async fn apply_node_desired_state(
        &self,
        request: proto::ApplyNodeDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::apply_node_desired_state`].
    async fn apply_vm_desired_state(
        &self,
        request: proto::ApplyVmDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::apply_node_desired_state`].
    async fn apply_volume_desired_state(
        &self,
        request: proto::ApplyVolumeDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// `audit` follows [`Self::apply_node_desired_state`].
    async fn apply_network_desired_state(
        &self,
        request: proto::ApplyNetworkDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;

    /// Acknowledge an observed desired-state generation.
    ///
    /// `audit` follows [`Self::apply_node_desired_state`]: the row is
    /// enqueued with the observed-state acknowledgement. The operation
    /// status update and convergence event that follow are separate
    /// commits.
    async fn acknowledge_desired_state_version(
        &self,
        request: proto::AcknowledgeDesiredStateVersionRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError>;
}

#[derive(Clone)]
pub struct ReconcileServiceImplementation {
    node_repo: NodeRepository,
    desired_state_repo: DesiredStateRepository,
    event_repo: EventRepository,
    observed_state_repo: ObservedStateRepository,
    operation_repo: OperationRepository,
    /// Control-plane `[network]` declaration. The fragment apply path is the
    /// last CP gate before desired state is committed, so it must enforce the
    /// same feature gate and resolved-shape invariants as the BFF.
    network_features: chv_config::NetworkFeatures,
    /// #1204 B4.1 internal support-fence cache shared with inventory. `None`
    /// keeps every reservation-bearing CP boundary fail-closed.
    compute_reservation_support_cache:
        Option<std::sync::Arc<crate::compute_reservation::NodeComputeReservationSupportCache>>,
}

struct EventContext {
    operation_id: Option<OperationId>,
    node_id: Option<NodeId>,
    resource_kind: Option<ResourceKind>,
    resource_id: Option<ResourceId>,
    severity: EventSeverity,
    event_type: EventType,
    message: String,
    details: Option<String>,
    occurred_unix_ms: i64,
    requested_by: Option<String>,
}

impl EventContext {
    fn into_input(self) -> EventAppendInput {
        EventAppendInput {
            operation_id: self.operation_id,
            node_id: self.node_id,
            resource_kind: self.resource_kind,
            resource_id: self.resource_id,
            severity: self.severity,
            event_type: self.event_type,
            message: self.message,
            details: self.details,
            occurred_unix_ms: self.occurred_unix_ms,
            actor_id: None,
            requested_by: self.requested_by,
            correlation_id: None,
        }
    }
}

impl ReconcileServiceImplementation {
    pub fn new(
        node_repo: NodeRepository,
        desired_state_repo: DesiredStateRepository,
        event_repo: EventRepository,
        observed_state_repo: ObservedStateRepository,
        operation_repo: OperationRepository,
    ) -> Self {
        Self {
            node_repo,
            desired_state_repo,
            event_repo,
            observed_state_repo,
            operation_repo,
            network_features: chv_config::NetworkFeatures::default(),
            compute_reservation_support_cache: None,
        }
    }

    /// Wire the shared process-local compute-reservation support cache.
    pub fn with_compute_reservation_support_cache(
        mut self,
        cache: std::sync::Arc<crate::compute_reservation::NodeComputeReservationSupportCache>,
    ) -> Self {
        self.compute_reservation_support_cache = Some(cache);
        self
    }

    /// Wire the control plane's `[network]` declaration into the fragment
    /// apply gate. Tests/embedders that never call this keep the fail-closed
    /// default (VLAN disabled).
    pub fn with_network_features(mut self, features: chv_config::NetworkFeatures) -> Self {
        self.network_features = features;
        self
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    }

    fn meta_from_request(
        &self,
        meta: Option<proto::RequestMeta>,
    ) -> Result<proto::RequestMeta, ControlPlaneServiceError> {
        meta.ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing meta".into()))
    }

    fn parse_operation_id(
        meta: &proto::RequestMeta,
    ) -> Result<Option<OperationId>, ControlPlaneServiceError> {
        if meta.operation_id.is_empty() {
            Ok(None)
        } else {
            Ok(Some(OperationId::new(meta.operation_id.clone()).map_err(
                |e| {
                    ControlPlaneServiceError::InvalidArgument(format!(
                        "invalid operation_id: {}",
                        e
                    ))
                },
            )?))
        }
    }

    fn normalize_requested_by(meta: &proto::RequestMeta) -> Option<String> {
        if meta.requested_by.is_empty() {
            None
        } else {
            Some(meta.requested_by.clone())
        }
    }

    fn parse_apply_status(apply_status: &str) -> Result<OperationStatus, ControlPlaneServiceError> {
        match apply_status.trim().to_ascii_lowercase().as_str() {
            "" | "ok" => Ok(OperationStatus::Succeeded),
            "stale" => Ok(OperationStatus::Stale),
            "conflict" => Ok(OperationStatus::Conflict),
            "rejected" => Ok(OperationStatus::Rejected),
            "failed" => Ok(OperationStatus::Failed),
            _ => Err(ControlPlaneServiceError::InvalidArgument(format!(
                "invalid apply_status: {}",
                apply_status
            ))),
        }
    }

    fn validate_fragment(
        meta: &proto::RequestMeta,
        fragment: &proto::DesiredStateFragment,
        node_id: &NodeId,
        expected_resource_id: &ResourceId,
        expected_kind: ResourceKind,
    ) -> Result<(), ControlPlaneServiceError> {
        if meta.target_node_id != node_id.as_str() {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "target_node_id mismatch: expected {}",
                node_id.as_str()
            )));
        }
        if fragment.id != expected_resource_id.as_str() {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "fragment.id mismatch: expected {}",
                expected_resource_id.as_str()
            )));
        }
        let fragment_kind = ResourceKind::from_str(&fragment.kind).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid fragment.kind: {}",
                fragment.kind
            ))
        })?;
        if fragment_kind != expected_kind {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "fragment.kind mismatch: expected {}",
                expected_kind.as_str()
            )));
        }
        Ok(())
    }

    async fn emit_event(&self, ctx: EventContext) -> Result<(), ControlPlaneServiceError> {
        self.event_repo.append(&ctx.into_input()).await?;
        Ok(())
    }
}

impl ReconcileServiceImplementation {
    /// An access-mode identity declaration: any field that asserts the L2 is
    /// carried by a host NIC/uplink rather than a host-local bridge.
    fn network_fragment_is_access_mode(spec: &NetworkSpec) -> bool {
        spec.vlan_id.is_some()
            || spec
                .uplink_iface
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
            || spec
                .l2_segment_id
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
            || spec.migratable.unwrap_or(false)
            || spec
                .role
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty() && r.trim() != "tenant")
    }

    /// Resolve the fragment's effective DHCP mode exactly once, so validation
    /// and the store write agree (E03 review M2 round 2). An access-mode
    /// fragment that omits `dhcp_mode` means `external` — never the store's
    /// historical `chv` default, which would trip the segment/migratable
    /// refusal as an after-commit `Internal` error. A legacy fragment keeps
    /// `None` ("match whatever the row already has").
    fn resolved_fragment_dhcp_mode(spec: &NetworkSpec, access_mode: bool) -> Option<&str> {
        match spec.dhcp_mode.as_deref() {
            Some(mode) => Some(mode),
            None => access_mode.then_some("external"),
        }
    }

    /// Definition-time gate for the network fragment path (E03 review M1).
    /// The BFF already validates, but a direct/legacy fragment writer reaches
    /// this RPC without passing through it. Refuse an access-mode declaration
    /// while `network.vlan` is disabled and reject shapes that nwd would
    /// reject after the intent was already committed.
    fn validate_network_fragment_l2(
        spec: &NetworkSpec,
        features: &chv_config::NetworkFeatures,
    ) -> Result<(), ControlPlaneServiceError> {
        let access_mode = Self::network_fragment_is_access_mode(spec);
        if access_mode && !features.vlan.enabled {
            return Err(ControlPlaneServiceError::FailedPrecondition(
                "network.vlan is disabled on the control plane; access-mode VLAN \
                 fragments are refused (enable [network.vlan])"
                    .to_string(),
            ));
        }

        if let Some(vlan) = spec.vlan_id {
            if !(1..=4094).contains(&vlan) {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "vlan_id {vlan} is outside the valid range 1-4094"
                )));
            }
        }
        if let Some(mtu) = spec.mtu {
            if !(1280..=9000).contains(&mtu) {
                return Err(ControlPlaneServiceError::InvalidArgument(format!(
                    "mtu {mtu} is outside the valid range 1280-9000"
                )));
            }
        }
        let dhcp_mode = Self::resolved_fragment_dhcp_mode(spec, access_mode).unwrap_or("chv");
        if !matches!(dhcp_mode, "external" | "chv" | "none") {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "dhcp_mode {dhcp_mode:?} is not one of external/chv/none"
            )));
        }
        let role = spec.role.as_deref().unwrap_or("tenant");
        if !matches!(role, "management" | "migration" | "storage" | "tenant") {
            return Err(ControlPlaneServiceError::InvalidArgument(format!(
                "role {role:?} is not one of management/migration/storage/tenant"
            )));
        }
        let uplink = spec
            .uplink_iface
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let segment = spec
            .l2_segment_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let migratable = spec.migratable.unwrap_or(false);
        let untagged = spec.untagged.unwrap_or(spec.vlan_id.is_none());

        if spec.vlan_id.is_some() && untagged {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "untagged=true is only valid when vlan_id is null".to_string(),
            ));
        }
        // A no-tag declaration that explicitly says untagged=false while
        // naming an uplink is contradictory: nwd would realize the native
        // VLAN but the row would claim a tag. Refuse instead of guessing.
        if spec.vlan_id.is_none() && !untagged && uplink.is_some() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "untagged=false with no vlan_id is contradictory; omit untagged or set it true"
                    .to_string(),
            ));
        }
        if spec.vlan_id.is_some() && uplink.is_none() {
            return Err(ControlPlaneServiceError::FailedPrecondition(
                "a tagged network requires uplink_iface".to_string(),
            ));
        }
        let needs_uplink =
            spec.vlan_id.is_some() || migratable || segment.is_some() || role != "tenant";
        if needs_uplink && uplink.is_none() {
            return Err(ControlPlaneServiceError::FailedPrecondition(
                "an access-mode/cluster network requires uplink_iface".to_string(),
            ));
        }
        if migratable && segment.is_none() {
            return Err(ControlPlaneServiceError::InvalidArgument(
                "a migratable network requires an operator-declared l2_segment_id".to_string(),
            ));
        }
        if dhcp_mode == "chv" && (migratable || segment.is_some()) {
            return Err(ControlPlaneServiceError::FailedPrecondition(
                "a migratable/cluster-scoped network cannot use CHV DHCP".to_string(),
            ));
        }
        Ok(())
    }

    /// Refuse a fragment that changes the L2 identity of an existing network.
    /// `vlan_id`/`role` are never mutable; `uplink_iface`/`l2_segment_id` may
    /// be filled exactly once from NULL (legacy row gaining metadata). An
    /// omitted field is "no intent to change" (additive fragments from older
    /// writers), so it preserves what the row already recorded.
    async fn enforce_network_fragment_identity(
        &self,
        network_id: &ResourceId,
        spec: &NetworkSpec,
    ) -> Result<(), ControlPlaneServiceError> {
        let existing: Option<NetworkL2Row> = sqlx::query_as(
            "SELECT vlan_id, uplink_iface, l2_segment_id, role FROM networks \
                 WHERE network_id = ?",
        )
        .bind(network_id.as_str())
        .fetch_optional(self.desired_state_repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!("failed to read network L2 identity: {e}"))
        })?;
        let Some((vlan, uplink, segment, role)) = existing else {
            return Ok(());
        };
        if let Some(reason) = Self::network_fragment_identity_violation(
            (vlan, uplink.as_deref(), segment.as_deref(), &role),
            spec,
        ) {
            return Err(ControlPlaneServiceError::Conflict(reason.to_string()));
        }
        Ok(())
    }

    /// Pure identity-immutability decision, split out so the additive-fragment
    /// semantics are testable without a database.
    fn network_fragment_identity_violation(
        existing: (Option<i64>, Option<&str>, Option<&str>, &str),
        spec: &NetworkSpec,
    ) -> Option<&'static str> {
        let (vlan, uplink, segment, role) = existing;
        if let Some(incoming) = spec.vlan_id {
            if vlan.is_some() && vlan != Some(i64::from(incoming)) {
                return Some("vlan_id is immutable; create a new network and migrate VMs instead");
            }
        }
        let incoming_uplink = spec
            .uplink_iface
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let (Some(current), Some(incoming)) = (uplink, incoming_uplink) {
            if current != incoming {
                return Some("uplink_iface is part of the network identity and is immutable");
            }
        }
        let incoming_segment = spec
            .l2_segment_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let (Some(current), Some(incoming)) = (segment, incoming_segment) {
            if current != incoming {
                return Some("l2_segment_id is part of the network identity and is immutable");
            }
        }
        let incoming_role = spec
            .role
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(incoming) = incoming_role {
            if role != incoming {
                return Some("role is immutable after creation");
            }
        }
        None
    }
}

#[async_trait]
impl ReconcileService for ReconcileServiceImplementation {
    async fn apply_node_desired_state(
        &self,
        request: proto::ApplyNodeDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        let resource_id = ResourceId::new(node_id.as_str()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;

        let fragment = request
            .fragment
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing fragment".into()))?;

        Self::validate_fragment(&meta, &fragment, &node_id, &resource_id, ResourceKind::Node)?;

        let generation = Generation::from_str(&fragment.generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument("generation must be numeric".into())
        })?;

        let spec: NodeSpec = serde_json::from_slice(&fragment.spec_json).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid spec_json: {}", e))
        })?;

        let desired_state = NodeState::from_str(&spec.desired_state).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid node state: {}",
                spec.desired_state
            ))
        })?;

        let now = Self::now_ms();

        if let Err(e) = self
            .node_repo
            .set_state_preserving_policy(
                &NodeStatePatchInput {
                    node_id: node_id.clone(),
                    desired_state,
                    desired_generation: generation,
                    requested_by: Self::normalize_requested_by(&meta),
                    updated_by: if fragment.updated_by.is_empty() {
                        None
                    } else {
                        Some(fragment.updated_by)
                    },
                    state_reason: spec.state_reason,
                    requested_unix_ms: now,
                },
                audit.map(AdoptedAudit::insert),
            )
            .await
        {
            let op_id = Self::parse_operation_id(&meta)?;
            self.emit_event(EventContext {
                operation_id: op_id,
                node_id: Some(node_id.clone()),
                resource_kind: Some(ResourceKind::Node),
                resource_id: Some(ResourceId::new(node_id.as_str()).map_err(|error| {
                    ControlPlaneServiceError::Internal(format!("invalid node resource id: {error}"))
                })?),
                severity: EventSeverity::Warning,
                event_type: EventType::DesiredStateRejected,
                message: "failed to apply node desired state".into(),
                details: None,
                occurred_unix_ms: now,
                requested_by: Self::normalize_requested_by(&meta),
            })
            .await?;
            tracing::warn!(
                resource_kind = "node",
                resource_id = %node_id.as_str(),
                error = %e,
                "desired state application failed — divergence detected"
            );
            return Err(ControlPlaneServiceError::Internal(format!(
                "persistence error: {e}"
            )));
        }
        // The desired-state write (and, when adopted, its audit row)
        // committed. Everything after this point — the convergence event
        // append — is a separate commit.
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        let op_id = Self::parse_operation_id(&meta)?;
        self.emit_event(EventContext {
            operation_id: op_id,
            node_id: Some(node_id.clone()),
            resource_kind: Some(ResourceKind::Node),
            resource_id: Some(ResourceId::new(node_id.as_str()).map_err(|error| {
                ControlPlaneServiceError::Internal(format!("invalid node resource id: {error}"))
            })?),
            severity: EventSeverity::Info,
            event_type: EventType::DesiredStateApplied,
            message: "node desired state applied".into(),
            details: None,
            occurred_unix_ms: now,
            requested_by: Self::normalize_requested_by(&meta),
        })
        .await?;

        tracing::info!(
            resource_kind = "node",
            resource_id = %node_id.as_str(),
            generation = %generation,
            "desired state applied — awaiting convergence"
        );

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: "node desired state applied".into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn apply_vm_desired_state(
        &self,
        request: proto::ApplyVmDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        let vm_id = ResourceId::new(request.vm_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid vm_id: {}", e))
        })?;

        let fragment = request
            .fragment
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing fragment".into()))?;

        // #1204 B4.1: reject raw reservation keys before tolerant `VmSpec`
        // deserialization and before any desired-state or audit write. The CP
        // has no durable reservation carrier.
        if cellhv_core_types::json_bytes_have_compute_reservation_fields(&fragment.spec_json) {
            return Err(
                crate::compute_reservation::refuse_reservation_bearing_cp_spec(
                    Some(node_id.as_str()),
                    self.compute_reservation_support_cache.as_ref(),
                    Self::now_ms(),
                    "vm desired-state apply",
                ),
            );
        }

        Self::validate_fragment(&meta, &fragment, &node_id, &vm_id, ResourceKind::Vm)?;

        let generation = Generation::from_str(&fragment.generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument("generation must be numeric".into())
        })?;

        let spec: VmSpec = serde_json::from_slice(&fragment.spec_json).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid spec_json: {}", e))
        })?;
        let balloon = crate::lifecycle::validated_vm_spec_balloon(&spec)?;

        let now = Self::now_ms();

        if let Err(e) = self
            .desired_state_repo
            .upsert_vm(
                &VmDesiredStateInput {
                    vm_id: vm_id.clone(),
                    node_id: Some(node_id.clone()),
                    display_name: fragment.id.clone(),
                    tenant_id: None,
                    placement_policy: None,
                    desired_generation: generation,
                    desired_status: None,
                    requested_by: Self::normalize_requested_by(&meta),
                    updated_by: if fragment.updated_by.is_empty() {
                        None
                    } else {
                        Some(fragment.updated_by)
                    },
                    target_node_id: Some(node_id.clone()),
                    cpu_count: spec.cpu_count,
                    memory_bytes: spec.memory_bytes,
                    image_ref: spec.image_ref,
                    boot_mode: spec.boot_mode,
                    desired_power_state: spec.desired_power_state,
                    vsock_enabled: None,
                    balloon,
                    platform_uuid: None,
                    boot_order: None,
                    requested_unix_ms: now,
                    boot: None,
                },
                audit.map(AdoptedAudit::insert),
            )
            .await
        {
            let op_id = Self::parse_operation_id(&meta)?;
            self.emit_event(EventContext {
                operation_id: op_id,
                node_id: Some(node_id.clone()),
                resource_kind: Some(ResourceKind::Vm),
                resource_id: Some(vm_id.clone()),
                severity: EventSeverity::Warning,
                event_type: EventType::DesiredStateRejected,
                message: "failed to apply vm desired state".into(),
                details: None,
                occurred_unix_ms: now,
                requested_by: Self::normalize_requested_by(&meta),
            })
            .await?;
            tracing::warn!(
                resource_kind = "vm",
                resource_id = %vm_id.as_str(),
                error = %e,
                "desired state application failed — divergence detected"
            );
            return Err(ControlPlaneServiceError::Internal(format!(
                "persistence error: {e}"
            )));
        }
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        let op_id = Self::parse_operation_id(&meta)?;
        self.emit_event(EventContext {
            operation_id: op_id,
            node_id: Some(node_id.clone()),
            resource_kind: Some(ResourceKind::Vm),
            resource_id: Some(vm_id.clone()),
            severity: EventSeverity::Info,
            event_type: EventType::DesiredStateApplied,
            message: "vm desired state applied".into(),
            details: None,
            occurred_unix_ms: now,
            requested_by: Self::normalize_requested_by(&meta),
        })
        .await?;

        tracing::info!(
            resource_kind = "vm",
            resource_id = %vm_id.as_str(),
            generation = %generation,
            "desired state applied — awaiting convergence"
        );

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: "vm desired state applied".into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn apply_volume_desired_state(
        &self,
        request: proto::ApplyVolumeDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        let volume_id = ResourceId::new(request.volume_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid volume_id: {}", e))
        })?;

        let fragment = request
            .fragment
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing fragment".into()))?;

        Self::validate_fragment(&meta, &fragment, &node_id, &volume_id, ResourceKind::Volume)?;

        let generation = Generation::from_str(&fragment.generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument("generation must be numeric".into())
        })?;

        let spec: VolumeSpec = serde_json::from_slice(&fragment.spec_json).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid spec_json: {}", e))
        })?;

        let volume_qos =
            chv_common::disk_qos::DiskQos::validated_option(Some(chv_common::disk_qos::DiskQos {
                max_bytes_per_sec: spec.max_bytes_per_sec,
                max_iops: spec.max_iops,
                max_bytes_burst: spec.max_bytes_burst,
                max_iops_burst: spec.max_iops_burst,
            }))
            .map_err(|reason| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "invalid volume disk QoS: {reason}"
                ))
            })?
            .unwrap_or_default();

        let attached_vm_id = spec
            .attached_vm_id
            .as_ref()
            .map(|id| ResourceId::new(id.clone()))
            .transpose()
            .map_err(|e| {
                ControlPlaneServiceError::InvalidArgument(format!("invalid attached_vm_id: {}", e))
            })?;

        let now = Self::now_ms();

        let clone_source_volume_id = spec
            .clone_source_volume_id
            .as_ref()
            .map(|id| ResourceId::new(id.clone()))
            .transpose()
            .map_err(|e| {
                ControlPlaneServiceError::InvalidArgument(format!(
                    "invalid clone_source_volume_id: {}",
                    e
                ))
            })?;

        if let Err(e) = self
            .desired_state_repo
            .upsert_volume(
                &VolumeDesiredStateInput {
                    max_bytes_per_sec: volume_qos.max_bytes_per_sec,
                    max_iops: volume_qos.max_iops,
                    max_bytes_burst: volume_qos.max_bytes_burst,
                    max_iops_burst: volume_qos.max_iops_burst,
                    volume_id: volume_id.clone(),
                    node_id: Some(node_id.clone()),
                    display_name: fragment.id.clone(),
                    capacity_bytes: spec.capacity_bytes,
                    volume_kind: spec.volume_kind,
                    storage_class: spec.storage_class,
                    // Fragments do not carry ownership; NULL here preserves the
                    // owner a BFF creation or clone set (COALESCE in the upsert).
                    owner_id: None,
                    export_ref: None,
                    desired_generation: generation,
                    desired_status: None,
                    requested_by: Self::normalize_requested_by(&meta),
                    updated_by: if fragment.updated_by.is_empty() {
                        None
                    } else {
                        Some(fragment.updated_by)
                    },
                    attached_vm_id,
                    attachment_mode: spec.attachment_mode,
                    device_name: spec.device_name,
                    read_only: spec.read_only,
                    resize_to_bytes: None,
                    // Marker ownership is lifecycle-only (#993/#996). An
                    // agent fragment may still carry these for wire
                    // compatibility, but the CP never applies them.
                    snapshot_op: None,
                    snapshot_name: None,
                    clone_source_volume_id,
                    image_type: None,
                    migratable: None,
                    requested_unix_ms: now,
                },
                audit.map(AdoptedAudit::insert),
            )
            .await
        {
            let op_id = Self::parse_operation_id(&meta)?;
            self.emit_event(EventContext {
                operation_id: op_id,
                node_id: Some(node_id.clone()),
                resource_kind: Some(ResourceKind::Volume),
                resource_id: Some(volume_id.clone()),
                severity: EventSeverity::Warning,
                event_type: EventType::DesiredStateRejected,
                message: "failed to apply volume desired state".into(),
                details: None,
                occurred_unix_ms: now,
                requested_by: Self::normalize_requested_by(&meta),
            })
            .await?;
            tracing::warn!(
                resource_kind = "volume",
                resource_id = %volume_id.as_str(),
                error = %e,
                "desired state application failed — divergence detected"
            );
            return Err(ControlPlaneServiceError::Internal(format!(
                "persistence error: {e}"
            )));
        }
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        let op_id = Self::parse_operation_id(&meta)?;
        self.emit_event(EventContext {
            operation_id: op_id,
            node_id: Some(node_id.clone()),
            resource_kind: Some(ResourceKind::Volume),
            resource_id: Some(volume_id.clone()),
            severity: EventSeverity::Info,
            event_type: EventType::DesiredStateApplied,
            message: "volume desired state applied".into(),
            details: None,
            occurred_unix_ms: now,
            requested_by: Self::normalize_requested_by(&meta),
        })
        .await?;

        tracing::info!(
            resource_kind = "volume",
            resource_id = %volume_id.as_str(),
            generation = %generation,
            "desired state applied — awaiting convergence"
        );

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: "volume desired state applied".into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn apply_network_desired_state(
        &self,
        request: proto::ApplyNetworkDesiredStateRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        let network_id = ResourceId::new(request.network_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid network_id: {}", e))
        })?;

        let fragment = request
            .fragment
            .ok_or_else(|| ControlPlaneServiceError::InvalidArgument("missing fragment".into()))?;

        Self::validate_fragment(
            &meta,
            &fragment,
            &node_id,
            &network_id,
            ResourceKind::Network,
        )?;

        let generation = Generation::from_str(&fragment.generation).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument("generation must be numeric".into())
        })?;

        let spec: NetworkSpec = serde_json::from_slice(&fragment.spec_json).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid spec_json: {}", e))
        })?;

        // E03 (review M1): enforce the gate, the resolved access-mode shape,
        // and L2 identity immutability before any desired state is written.
        Self::validate_network_fragment_l2(&spec, &self.network_features)?;
        self.enforce_network_fragment_identity(&network_id, &spec)
            .await?;

        let now = Self::now_ms();

        // E03: the placement class follows the L2 identity, exactly like the
        // BFF create/update path. A fragment that declares VLAN/uplink/L2
        // metadata must bind to the `vlan-access` capability; otherwise a
        // VLAN-incapable node could be selected and nwd would fail at apply.
        // Legacy fragments keep their own class unchanged (and a fragment
        // that omits the class no longer clobbers an existing one because the
        // upsert COALESCEs it).
        let access_mode = Self::network_fragment_is_access_mode(&spec);
        let network_class = if access_mode {
            Some("vlan-access".to_string())
        } else {
            spec.network_class.clone()
        };
        // Resolve once, before any `spec` field is moved into the store input.
        let resolved_dhcp_mode =
            Self::resolved_fragment_dhcp_mode(&spec, access_mode).map(str::to_string);

        let exposures: Vec<NetworkExposureInput> = spec
            .exposures
            .unwrap_or_default()
            .into_iter()
            .map(|exposure| NetworkExposureInput {
                network_id: network_id.clone(),
                service_name: exposure.service_name,
                protocol: exposure.protocol,
                listen_address: exposure.listen_address,
                listen_port: exposure.listen_port,
                target_address: exposure.target_address,
                target_port: exposure.target_port,
                exposure_policy: exposure.exposure_policy,
                updated_unix_ms: now,
            })
            .collect();

        let firewall_rules_json = spec
            .firewall_rules
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!(
                    "failed to serialize firewall_rules: {e}"
                ))
            })?;
        let nat_rules_json = spec
            .nat_rules
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to serialize nat_rules: {e}"))
            })?;
        let dhcp_scope_json = spec
            .dhcp_scope
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to serialize dhcp_scope: {e}"))
            })?;
        let dns_scope_json = spec
            .dns_scope
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| {
                ControlPlaneServiceError::Internal(format!("failed to serialize dns_scope: {e}"))
            })?;

        if let Err(e) = self
            .desired_state_repo
            .upsert_network_with_exposures(
                &NetworkDesiredStateInput {
                    network_id: network_id.clone(),
                    node_id: Some(node_id.clone()),
                    display_name: fragment.id.clone(),
                    network_class,
                    l2: NetworkL2Input {
                        vlan_id: spec.vlan_id,
                        uplink_iface: spec.uplink_iface,
                        l2_segment_id: spec.l2_segment_id,
                        mtu: spec.mtu,
                        dhcp_mode: resolved_dhcp_mode,
                        migratable: spec.migratable,
                        untagged: spec.untagged,
                        role: spec.role,
                    },
                    desired_generation: generation,
                    desired_status: None,
                    requested_by: Self::normalize_requested_by(&meta),
                    updated_by: if fragment.updated_by.is_empty() {
                        None
                    } else {
                        Some(fragment.updated_by)
                    },
                    firewall_rules_json,
                    nat_rules_json,
                    dhcp_scope_json,
                    dns_enabled: spec.dns_enabled,
                    dns_scope_json,
                    requested_unix_ms: now,
                },
                &exposures,
                audit.map(AdoptedAudit::insert),
            )
            .await
        {
            let op_id = Self::parse_operation_id(&meta)?;
            self.emit_event(EventContext {
                operation_id: op_id,
                node_id: Some(node_id.clone()),
                resource_kind: Some(ResourceKind::Network),
                resource_id: Some(network_id.clone()),
                severity: EventSeverity::Warning,
                event_type: EventType::DesiredStateRejected,
                message: "failed to apply network desired state".into(),
                details: None,
                occurred_unix_ms: now,
                requested_by: Self::normalize_requested_by(&meta),
            })
            .await?;
            tracing::warn!(
                resource_kind = "network",
                resource_id = %network_id.as_str(),
                error = %e,
                "desired state application failed — divergence detected"
            );
            return Err(ControlPlaneServiceError::Internal(format!(
                "persistence error: {e}"
            )));
        }
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        let op_id = Self::parse_operation_id(&meta)?;
        self.emit_event(EventContext {
            operation_id: op_id,
            node_id: Some(node_id.clone()),
            resource_kind: Some(ResourceKind::Network),
            resource_id: Some(network_id.clone()),
            severity: EventSeverity::Info,
            event_type: EventType::DesiredStateApplied,
            message: "network desired state applied".into(),
            details: None,
            occurred_unix_ms: now,
            requested_by: Self::normalize_requested_by(&meta),
        })
        .await?;

        tracing::info!(
            resource_kind = "network",
            resource_id = %network_id.as_str(),
            generation = %generation,
            "desired state applied — awaiting convergence"
        );

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: "".into(),
                error_code: "".into(),
                human_summary: "network desired state applied".into(),
                receiver_url: String::new(),
            }),
        })
    }

    async fn acknowledge_desired_state_version(
        &self,
        request: proto::AcknowledgeDesiredStateVersionRequest,
        audit: Option<&AdoptedAudit<'_>>,
    ) -> Result<proto::AckResponse, ControlPlaneServiceError> {
        let meta = self.meta_from_request(request.meta)?;
        let node_id = NodeId::new(request.node_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid node_id: {}", e))
        })?;
        let resource_id = ResourceId::new(request.fragment_id).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid fragment_id: {}", e))
        })?;
        let resource_kind = ResourceKind::from_str(&request.fragment_kind).map_err(|_| {
            ControlPlaneServiceError::InvalidArgument(format!(
                "invalid fragment_kind: {}",
                request.fragment_kind
            ))
        })?;

        let observed_generation =
            Generation::from_str(&request.observed_generation).map_err(|_| {
                ControlPlaneServiceError::InvalidArgument(
                    "observed_generation must be numeric".into(),
                )
            })?;

        let parsed_status = Self::parse_apply_status(&request.apply_status)?;

        let now = Self::now_ms();
        let op_id = Self::parse_operation_id(&meta)?;

        match resource_kind {
            ResourceKind::Node => {
                self.observed_state_repo
                    .acknowledge_node_generation(
                        &node_id,
                        observed_generation,
                        now,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await?;
            }
            ResourceKind::Vm => {
                self.observed_state_repo
                    .acknowledge_vm_generation(
                        &resource_id,
                        observed_generation,
                        now,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await?;
            }
            ResourceKind::Volume => {
                self.observed_state_repo
                    .acknowledge_volume_generation(
                        &resource_id,
                        observed_generation,
                        now,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await?;
            }
            ResourceKind::Network => {
                self.observed_state_repo
                    .acknowledge_network_generation(
                        &resource_id,
                        observed_generation,
                        now,
                        audit.map(AdoptedAudit::insert),
                    )
                    .await?;
            }
        }
        // The acknowledgement (and, when adopted, its audit row)
        // committed. The operation-status update and the convergence
        // event below are separate commits.
        if let Some(audit) = audit {
            audit.mark_committed();
        }

        if let Some(ref operation_id) = op_id {
            self.operation_repo
                .update_status(&OperationStatusUpdateInput {
                    operation_id: operation_id.clone(),
                    status: parsed_status,
                    observed_generation: Some(observed_generation),
                    updated_unix_ms: now,
                    error_code: None,
                    error_message: None,
                    updated_by: None,
                })
                .await?;
        }

        self.emit_event(EventContext {
            operation_id: op_id,
            node_id: Some(node_id.clone()),
            resource_kind: Some(resource_kind),
            resource_id: Some(resource_id),
            severity: EventSeverity::Info,
            event_type: EventType::DesiredStateAcknowledged,
            message: format!(
                "desired state version {} acknowledged",
                request.observed_generation
            ),
            details: None,
            occurred_unix_ms: now,
            requested_by: Self::normalize_requested_by(&meta),
        })
        .await?;

        tracing::info!(
            node_id = %node_id.as_str(),
            generation = %observed_generation,
            "convergence confirmed — node acknowledged desired state version"
        );

        Ok(proto::AckResponse {
            result: Some(proto::ResultMeta {
                operation_id: meta.operation_id,
                status: STATUS_OK.into(),
                node_observed_generation: request.observed_generation,
                error_code: "".into(),
                human_summary: "desired state version acknowledged".into(),
                receiver_url: String::new(),
            }),
        })
    }
}

#[cfg(test)]
mod network_fragment_tests {
    use super::*;
    use chv_config::{FeatureGate, NetworkFeatures};

    fn spec(json: serde_json::Value) -> NetworkSpec {
        serde_json::from_value(json).expect("network spec")
    }

    fn gated(enabled: bool) -> NetworkFeatures {
        NetworkFeatures {
            vlan: FeatureGate { enabled },
            ..NetworkFeatures::default()
        }
    }

    #[test]
    fn gate_off_refuses_an_access_mode_fragment_but_accepts_legacy() {
        let legacy = spec(serde_json::json!({
            "network_class": "bridge",
            "exposures": null
        }));
        ReconcileServiceImplementation::validate_network_fragment_l2(&legacy, &gated(false))
            .expect("a legacy bridge fragment stays valid with the gate off");

        let tagged = spec(serde_json::json!({
            "network_class": "vlan-access",
            "exposures": null,
            "vlan_id": 100,
            "uplink_iface": "eno1"
        }));
        let err =
            ReconcileServiceImplementation::validate_network_fragment_l2(&tagged, &gated(false))
                .unwrap_err();
        assert!(err.to_string().contains("network.vlan"), "{err}");

        ReconcileServiceImplementation::validate_network_fragment_l2(&tagged, &gated(true))
            .expect("the same fragment is valid once the gate is on");
    }

    #[test]
    fn resolved_shape_invariants_are_enforced_at_the_fragment_boundary() {
        let cases = [
            (
                serde_json::json!({"network_class": null, "exposures": null, "vlan_id": 100}),
                "requires uplink_iface",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null,
                    "vlan_id": 100, "uplink_iface": "eno1", "untagged": true
                }),
                "untagged=true",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null,
                    "uplink_iface": "eno1", "untagged": false
                }),
                "contradictory",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null,
                    "vlan_id": 100, "uplink_iface": "eno1", "migratable": true
                }),
                "l2_segment_id",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null,
                    "vlan_id": 100, "uplink_iface": "eno1", "mtu": 9001
                }),
                "1280-9000",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null,
                    "vlan_id": 100, "uplink_iface": "eno1", "dhcp_mode": "bogus"
                }),
                "external/chv/none",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null,
                    "vlan_id": 100, "uplink_iface": "eno1", "role": "bogus"
                }),
                "management/migration/storage/tenant",
            ),
        ];
        for (json, needle) in cases {
            let err = ReconcileServiceImplementation::validate_network_fragment_l2(
                &spec(json.clone()),
                &gated(true),
            )
            .unwrap_err();
            assert!(err.to_string().contains(needle), "{json}: {err}");
        }

        // A valid untagged access network (native VLAN) is accepted.
        ReconcileServiceImplementation::validate_network_fragment_l2(
            &spec(serde_json::json!({
                "network_class": null, "exposures": null,
                "uplink_iface": "eno1", "untagged": true
            })),
            &gated(true),
        )
        .expect("native-VLAN access network is valid");
    }

    #[test]
    fn l2_identity_is_immutable_and_omitted_fields_are_preserved() {
        let existing = (Some(100_i64), Some("eno1"), Some("seg-a"), "tenant");

        let unchanged = spec(serde_json::json!({
            "network_class": null, "exposures": null,
            "vlan_id": 100, "uplink_iface": "eno1", "l2_segment_id": "seg-a",
            "role": "tenant", "mtu": 9000
        }));
        assert_eq!(
            ReconcileServiceImplementation::network_fragment_identity_violation(
                existing, &unchanged
            ),
            None
        );

        // An additive fragment that omits the identity (an older policy-only
        // writer) must not be mistaken for a change.
        let partial = spec(serde_json::json!({
            "network_class": null, "exposures": null,
            "firewall_rules": []
        }));
        assert_eq!(
            ReconcileServiceImplementation::network_fragment_identity_violation(existing, &partial),
            None
        );

        for (json, needle) in [
            (
                serde_json::json!({
                    "network_class": null, "exposures": null, "vlan_id": 200
                }),
                "vlan_id",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null, "uplink_iface": "eno2"
                }),
                "uplink_iface",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null, "l2_segment_id": "seg-b"
                }),
                "l2_segment_id",
            ),
            (
                serde_json::json!({
                    "network_class": null, "exposures": null, "role": "storage"
                }),
                "role",
            ),
        ] {
            let violation = ReconcileServiceImplementation::network_fragment_identity_violation(
                existing,
                &spec(json.clone()),
            )
            .unwrap_or_else(|| panic!("{json} must be refused"));
            assert!(violation.contains(needle), "{json}: {violation}");
        }
    }
}

#[allow(dead_code)]
pub(crate) mod preflight {
    //! P7-6 strict, read-only re-home preflight.
    //!
    //! This module is the control-plane preflight gate used before a core-managed
    //! node re-home plan journals a migration for a VM. It intentionally layers
    //! the P7-6 destination/CPU/capacity/conflict gates on top of the existing
    //! shared-storage migration preflight ([`crate::migration_shared::shared_preflight_for`])
    //! rather than reimplementing or weakening any shared/NFS/network/VM check.
    //!
    //! # Contract
    //!
    //! * [`evaluate_rehome_preflight`] is **strictly read-only**: every operation
    //!   is a `SELECT`/repository read and no VM, node, lease, placement, migration,
    //!   or operation row is mutated.
    //! * An explicit [`RehomePreflightInput::explicit_target_node_id`] is evaluated
    //!   exactly; a refusal never falls back to another node. An automatic request
    //!   evaluates every non-removed node other than the source using the existing
    //!   [`PlacementRepository`] predicate and selects deterministically by
    //!   `(cpu_ratio, memory_ratio, node_id)`, matching `least-allocated`.
    //! * Both source and destination must be live, active members (`membership_state
    //!   == "active"`, not removed), derive `healthy`, report a heartbeat no older
    //!   than 15 s and inventory no older than 45 s **against
    //!   [`RehomePreflightInput::now_ms`]**, and report explicit `core-managed`
    //!   authority mode. Unknown, missing, legacy, or mixed authority modes refuse
    //!   with `MIGRATION_AUTHORITY_MODE_MISMATCH`; there is no silent legacy
    //!   fallback.
    //! * A **destination** must be `TenantReady` in desired and observed state,
    //!   scheduling-enabled, and schedulable under the canonical cluster helper.
    //!   A **source** is expressly allowed to be `Draining` (or still
    //!   `TenantReady`) in desired and observed state, because `DrainNode` writes
    //!   the `Draining` intent before re-home preflight/admission runs; it must
    //!   still be healthy, fresh, active, and not in `Maintenance`. Source
    //!   scheduling-paused does not block evacuation, while destination
    //!   scheduling-paused/cordoned/draining/maintenance always refuses.
    //! * Re-home-specific freshness and timestamps use
    //!   [`RehomePreflightInput::now_ms`]. The reused legacy shared preflight,
    //!   its NFS resolution helpers, and the existing placement predicate still
    //!   call wall-clock time internally, so the whole evaluator is deterministic
    //!   for supplied input/time only to the extent those existing legacy checks
    //!   are; callers/tests that need the shared/placement checks to pass must
    //!   supply fresh real-time facts as well as an appropriate `now_ms`.
    //! * Refusals are returned as `Ok(RehomePreflightDecision)` with
    //!   `eligible = false`, `destination_node_id = None`, and a stable contract
    //!   `refusal_code` / `refusal_message`. Infrastructure/store failures remain
    //!   `Err(ChvError)` and fail closed.
    //! * Per candidate the order is: destination reachability/health/freshness/
    //!   authority gate, same-VM destination conflict, strict destination capacity,
    //!   the reused shared preflight (preserving its internal check order and
    //!   refusal codes), read-only volume-lease handoff preflight, strict CPU
    //!   baseline, destination network bindings, anti-affinity, then the existing
    //!   placement predicate. Capacity runs before the shared preflight so missing,
    //!   stale, or ineligible destination inventory/NFS facts always fail closed as
    //!   `MIGRATION_DEST_CAPACITY`.
    //!
    //! # CPU baseline convention
    //!
    //! No proto/schema change adds a CPU-baseline column. The durable node fact is
    //! the existing JSON object in `node_inventory.labels`, using the key
    //! [`REHOME_CPU_BASELINE_LABEL`] (`cpu_baseline`). Its value must be a JSON
    //! string containing a non-empty canonical token of at most 128 ASCII
    //! characters from `[A-Za-z0-9._:+-]` (no whitespace), for example
    //! `"x86-64-v2"`. Both the fresh source and fresh destination inventory must
    //! carry it and the exact token strings must match. Missing labels/key/value,
    //! non-string values, empty/malformed tokens, stale inventory (refused earlier
    //! by the freshness gate), or differing values refuse with
    //! `MIGRATION_CPU_INCOMPATIBLE`. The baseline is never inferred from
    //! architecture, CPU count, empty capability lists, or missing labels.
    //!
    //! # Destination capacity formula
    //!
    //! Capacity is checked fresh (using `input.now_ms` and live committed rows) and
    //! fails closed with `MIGRATION_DEST_CAPACITY` when inventory, VM resources,
    //! storage classes, or NFS facts are missing, stale, malformed, or
    //! insufficient:
    //!
    //! * **vCPU:** `committed_cpu + vm_desired_state.cpu_count <=
    //!   node_inventory.cpu_count`.
    //! * **Memory:** `committed_memory + vm_desired_state.memory_bytes +
    //!   REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES <= node_inventory.memory_bytes`,
    //!   where the bounded migration overhead/headroom is
    //!   [`REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES`] (64 MiB).
    //! * **Committed:** sums of `cpu_count`/`memory_bytes` over `live_vms` joined to
    //!   `vm_desired_state` where `COALESCE(target_node_id, node_id)` is the
    //!   destination.
    //! * **Storage class:** destination inventory `storage_classes` must parse as
    //!   a JSON string array and include normalized `nfs`.
    //! * **NFS free space:** the destination's `NfsMountRecord` must exist, be
    //!   fresh at `input.now_ms` within [`NFS_MOUNT_STALE_AFTER_MS`] (45 s), be
    //!   eligible (`status == ok`, `writable`, `sparse_capable`), and report
    //!   `available_bytes >= sum(attached volume capacity_bytes) +
    //!   NFS_MIGRATION_HEADROOM_BYTES`, where the headroom is the existing
    //!   64 MiB [`crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES`].
    //!
    //! # Conflict checks and truthful limits
    //!
    //! * Any non-terminal `migrations` row for the VM on **any** lane refuses with
    //!   `MIGRATION_IN_PROGRESS`.
    //! * Any active attached-volume migration refuses with `MIGRATION_IN_PROGRESS`.
    //! * Attached volumes must have live source-owned write claims that can
    //!   produce one uniform positive `E+1` handoff epoch. A missing source
    //!   claim, wrong owner, live destination ticket, fenced/suspect/active
    //!   handoff, or mixed epoch refuses with `MIGRATION_LEASE_CONFLICT`; this
    //!   reuses the repository's read-only preflight and mutates no lease.
    //! * Destination conflict evidence available to this control plane (the target
    //!   equals the source, or the VM is already observed/desired on the
    //!   destination) refuses with `MIGRATION_DEST_CONFLICT`. The control plane has
    //!   no destination-agent tap/VM-definition inventory, so this evaluator makes
    //!   no claim that the destination agent's tap check (cluster spec check 15)
    //!   was performed; destination staging/pre-create remains authoritative and
    //!   must still fail closed.
    //! * A host-pair concurrent-migration limit is not modeled by the current
    //!   schema/control plane; it is documented here as not enforced rather than
    //!   claimed.
    //!
    //! # Dispatch-time revalidation
    //!
    //! [`revalidate_rehome_preflight`] pins the previously chosen destination by
    //! cloning the input with `explicit_target_node_id = Some(expected_destination_node_id)`
    //! and re-running [`evaluate_rehome_preflight`]. It is read-only and never
    //! falls back: if the destination, source, VM, capacity, baseline, lease, or
    //! shared state changed, it returns the ineligible decision for that exact
    //! destination (or an `Err` for infrastructure failure).

    use chv_controlplane_store::{
        MigrationRepository, NfsMountRepository, PlacementError, PlacementPolicy, PlacementRefusal,
        PlacementRepository, PlacementRequest, StorePool, VolumeLeaseError, VolumeLeaseRepository,
        AUTHORITY_MODE_CORE_MANAGED, NFS_MOUNT_STALE_AFTER_MS,
    };
    use chv_controlplane_types::cluster::{
        derive_node_health, node_is_schedulable, HEALTH_HEALTHY, HEARTBEAT_SUSPECT_AFTER_SECONDS,
        INVENTORY_STALE_AFTER_SECONDS,
    };
    use chv_controlplane_types::domain::{NodeId, ResourceId};
    use chv_errors::ChvError;
    use chv_hypervisor_api::resources::node_offers_storage_class;

    /// Durable `node_inventory.labels` JSON object key carrying the CPU baseline
    /// token. See the module documentation for the exact canonical token rules.
    pub(crate) const REHOME_CPU_BASELINE_LABEL: &str = "cpu_baseline";

    /// Fixed, bounded migration memory overhead/headroom required at the
    /// destination in addition to the VM's configured memory. 64 MiB matches the
    /// existing NFS migration headroom discipline and is deliberately conservative
    /// rather than a percentage watermark.
    pub(crate) const REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES: i64 = 64 * 1024 * 1024;

    const FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;
    const MAX_CPU_BASELINE_TOKEN_LEN: usize = 128;

    /// Inputs to one strict re-home preflight evaluation.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct RehomePreflightInput {
        pub vm_id: String,
        pub source_node_id: String,
        pub explicit_target_node_id: Option<String>,
        pub now_ms: i64,
    }

    /// Result of a strict re-home preflight evaluation.
    ///
    /// An eligible decision has `eligible = true`, `destination_node_id = Some(id)`,
    /// and no refusal fields. A refusal has `eligible = false`,
    /// `destination_node_id = None`, and `refusal_code`/`refusal_message` set.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct RehomePreflightDecision {
        pub eligible: bool,
        pub destination_node_id: Option<String>,
        pub refusal_code: Option<String>,
        pub refusal_message: Option<String>,
        pub evaluated_at_ms: i64,
    }

    #[derive(Debug, Clone)]
    struct PreflightRefusal {
        code: String,
        message: String,
        /// The shared preflight already recorded `chv_migration_preflight_refusal_total`
        /// when it produced its structured refusal. Projecting that refusal into a
        /// decision must not count it a second time.
        metric_recorded: bool,
    }

    impl PreflightRefusal {
        fn new(code: &str, message: impl Into<String>) -> Self {
            Self {
                code: code.to_string(),
                message: message.into(),
                metric_recorded: false,
            }
        }

        fn from_shared(code: String, message: String) -> Self {
            Self {
                code,
                message,
                metric_recorded: true,
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum NodeRole {
        Source,
        Destination,
    }

    impl NodeRole {
        fn label(self) -> &'static str {
            match self {
                Self::Source => "source",
                Self::Destination => "destination",
            }
        }

        fn unreachable_code(self) -> &'static str {
            match self {
                Self::Source => "MIGRATION_SOURCE_UNREACHABLE",
                Self::Destination => "MIGRATION_DEST_UNREACHABLE",
            }
        }
    }

    #[derive(Debug, sqlx::FromRow)]
    struct NodeGateFacts {
        node_id: String,
        removed_at: Option<String>,
        membership_state: String,
        desired_state: String,
        observed_state: String,
        health_status: Option<String>,
        last_seen_at: Option<String>,
        scheduling_paused: i64,
        has_inventory: i64,
        inventory_last_reported_at: Option<String>,
        authority_mode: Option<String>,
        labels: Option<String>,
        storage_classes: Option<String>,
        network_capabilities: Option<String>,
        cpu_count: Option<i64>,
        memory_bytes: Option<i64>,
    }

    #[derive(Debug, sqlx::FromRow)]
    struct VmRehomeFacts {
        node_id: Option<String>,
        target_node_id: Option<String>,
        cpu_count: Option<i64>,
        memory_bytes: Option<i64>,
        desired_power_state: Option<String>,
        observed_node_id: Option<String>,
    }

    #[derive(Debug, Clone)]
    struct AttachedVolumeFact {
        volume_id: String,
        capacity_bytes: i64,
        storage_class: Option<String>,
    }

    #[derive(Debug, sqlx::FromRow)]
    struct NetworkBindingFact {
        network_id: String,
        network_class: Option<String>,
        uplink_iface: Option<String>,
        dhcp_mode: Option<String>,
        mtu: Option<i64>,
        role: Option<String>,
        migratable: Option<i64>,
        l2_segment_id: Option<String>,
        vlan_id: Option<i64>,
    }

    impl NetworkBindingFact {
        fn class(&self) -> Option<&str> {
            self.network_class
                .as_deref()
                .map(str::trim)
                .filter(|class| !class.is_empty())
        }

        fn uplink(&self) -> Option<&str> {
            self.uplink_iface
                .as_deref()
                .map(str::trim)
                .filter(|uplink| !uplink.is_empty())
        }

        /// Mirrors the BFF placement request's pre-E03 compatibility predicate so
        /// the shared placement predicate applies the same binding here.
        fn legacy_compatible(&self) -> bool {
            let class_ok = self.network_class.as_deref().is_none_or(|class| {
                class.trim().is_empty() || class.trim().eq_ignore_ascii_case("bridge")
            });
            let dhcp_ok = self.dhcp_mode.as_deref().is_none_or(|mode| {
                let mode = mode.trim();
                mode.is_empty() || mode.eq_ignore_ascii_case("chv")
            });
            let mtu_ok = self.mtu.is_none_or(|mtu| mtu == 1500);
            let role_ok = self.role.as_deref().is_none_or(|role| {
                let role = role.trim();
                role.is_empty() || role.eq_ignore_ascii_case("tenant")
            });
            let migratable_ok = self.migratable.unwrap_or(0) == 0;
            let segment_ok = self
                .l2_segment_id
                .as_deref()
                .is_none_or(|segment| segment.trim().is_empty());
            let untagged = self.vlan_id.is_none();
            let no_uplink = self.uplink().is_none();

            class_ok
                && dhcp_ok
                && mtu_ok
                && role_ok
                && migratable_ok
                && segment_ok
                && untagged
                && no_uplink
        }
    }

    #[derive(Debug, Clone)]
    struct DestinationCandidateEval {
        node_id: String,
        refusal: Option<PreflightRefusal>,
        ratios: Option<(f64, f64)>,
    }

    impl DestinationCandidateEval {
        fn refused(node_id: &str, refusal: PreflightRefusal) -> Self {
            Self {
                node_id: node_id.to_string(),
                refusal: Some(refusal),
                ratios: None,
            }
        }
    }

    /// Evaluate strict re-home preflight for one VM/source request.
    ///
    /// See the module documentation for the complete read-only, refusal,
    /// capacity, CPU-baseline, and truthful-conflict contract.
    pub(crate) async fn evaluate_rehome_preflight(
        pool: &StorePool,
        migration_network_cidr: Option<chv_config::Ipv4Cidr>,
        input: &RehomePreflightInput,
    ) -> Result<RehomePreflightDecision, ChvError> {
        let source_node = parse_node_id("source_node_id", &input.source_node_id)?;

        let Some(source_facts) = load_node_gate_facts(pool, &input.source_node_id).await? else {
            return Ok(decision_refused(
                input,
                PreflightRefusal::new(
                    NodeRole::Source.unreachable_code(),
                    format!("source node {} does not exist", input.source_node_id),
                ),
            ));
        };
        if let Err(refusal) = evaluate_node_gate(NodeRole::Source, &source_facts, input.now_ms) {
            return Ok(decision_refused(input, refusal));
        }

        let vm_facts = load_vm_facts(pool, &input.vm_id).await?;
        if let Some(placed_node) = vm_facts.node_id.as_deref() {
            if placed_node != input.source_node_id {
                return Ok(decision_refused(
                    input,
                    PreflightRefusal::new(
                        "MIGRATION_PRECONDITION_FAILED",
                        format!(
                            "vm {} is placed on node {placed_node}, not the requested source {}",
                            input.vm_id, input.source_node_id
                        ),
                    ),
                ));
            }
        } else {
            return Ok(decision_refused(
                input,
                PreflightRefusal::new(
                    "MIGRATION_PRECONDITION_FAILED",
                    format!(
                        "vm {} has no durable node placement for source {}",
                        input.vm_id, input.source_node_id
                    ),
                ),
            ));
        }

        let (vm_cpu, vm_memory) = match (vm_facts.cpu_count, vm_facts.memory_bytes) {
            (Some(cpu), Some(memory)) if cpu > 0 && memory > 0 => (cpu, memory),
            _ => {
                return Ok(decision_refused(
                input,
                PreflightRefusal::new(
                    "MIGRATION_DEST_CAPACITY",
                    format!(
                        "vm {} has missing or non-positive capacity resources (cpu_count={:?}, memory_bytes={:?})",
                        input.vm_id, vm_facts.cpu_count, vm_facts.memory_bytes
                    ),
                ),
            ));
            }
        };

        if let Some(refusal) = check_active_migration(pool, &input.vm_id).await? {
            return Ok(decision_refused(input, refusal));
        }
        if let Some(refusal) = check_volume_migrations(pool, &input.vm_id).await? {
            return Ok(decision_refused(input, refusal));
        }

        let volumes = load_attached_volumes(pool, &input.vm_id).await?;
        let network_bindings = load_network_bindings(pool, &input.vm_id).await?;
        let anti_affinity_group = load_anti_affinity_group(pool, &input.vm_id).await?;

        let chosen_destination = if let Some(explicit) = input.explicit_target_node_id.as_deref() {
            if explicit == input.source_node_id {
                return Ok(decision_refused(
                    input,
                    PreflightRefusal::new(
                        "MIGRATION_DEST_CONFLICT",
                        format!(
                            "explicit destination {explicit} is the migration source for vm {}",
                            input.vm_id
                        ),
                    ),
                ));
            }
            let evaluated = evaluate_destination_candidate(
                pool,
                migration_network_cidr,
                input,
                &source_node,
                &source_facts,
                &vm_facts,
                vm_cpu,
                vm_memory,
                &volumes,
                &network_bindings,
                anti_affinity_group.as_deref(),
                explicit,
            )
            .await?;
            if let Some(refusal) = evaluated.refusal {
                return Ok(decision_refused(input, refusal));
            }
            explicit.to_string()
        } else {
            let candidate_ids = load_destination_node_ids(pool, &input.source_node_id).await?;
            if candidate_ids.is_empty() {
                return Ok(decision_refused(
                    input,
                    PreflightRefusal::new(
                        "MIGRATION_DEST_UNREACHABLE",
                        format!(
                            "no non-removed destination node candidates exist for source {}",
                            input.source_node_id
                        ),
                    ),
                ));
            }
            let mut evaluations = Vec::with_capacity(candidate_ids.len());
            for candidate_id in candidate_ids {
                evaluations.push(
                    evaluate_destination_candidate(
                        pool,
                        migration_network_cidr,
                        input,
                        &source_node,
                        &source_facts,
                        &vm_facts,
                        vm_cpu,
                        vm_memory,
                        &volumes,
                        &network_bindings,
                        anti_affinity_group.as_deref(),
                        &candidate_id,
                    )
                    .await?,
                );
            }
            let mut eligible: Vec<DestinationCandidateEval> = evaluations
                .iter()
                .filter(|evaluation| evaluation.refusal.is_none() && evaluation.ratios.is_some())
                .cloned()
                .collect();
            if eligible.is_empty() {
                // Candidate ids are loaded in deterministic ascending order; use
                // that first candidate's refusal without inventing a fallback.
                let refusal = evaluations
                    .into_iter()
                    .find_map(|evaluation| evaluation.refusal)
                    .unwrap_or_else(|| {
                        PreflightRefusal::new(
                            "PLACEMENT_UNSATISFIABLE",
                            "no destination candidate satisfied re-home placement constraints",
                        )
                    });
                return Ok(decision_refused(input, refusal));
            }
            eligible.sort_by(|left, right| {
                let (left_cpu, left_mem) = left.ratios.unwrap_or((f64::INFINITY, f64::INFINITY));
                let (right_cpu, right_mem) = right.ratios.unwrap_or((f64::INFINITY, f64::INFINITY));
                left_cpu
                    .total_cmp(&right_cpu)
                    .then_with(|| left_mem.total_cmp(&right_mem))
                    .then_with(|| left.node_id.cmp(&right.node_id))
            });
            eligible[0].node_id.clone()
        };

        Ok(RehomePreflightDecision {
            eligible: true,
            destination_node_id: Some(chosen_destination),
            refusal_code: None,
            refusal_message: None,
            evaluated_at_ms: input.now_ms,
        })
    }

    /// Revalidate a previously selected destination at dispatch time.
    ///
    /// This is a thin, strictly read-only wrapper around
    /// [`evaluate_rehome_preflight`]: it clones `input` with
    /// `explicit_target_node_id = Some(expected_destination_node_id)` and
    /// re-evaluates that exact destination. A changed destination state refuses
    /// with an ineligible decision and never falls back to another node; an
    /// infrastructure failure is returned as `Err(ChvError)`.
    pub(crate) async fn revalidate_rehome_preflight(
        pool: &StorePool,
        migration_network_cidr: Option<chv_config::Ipv4Cidr>,
        input: &RehomePreflightInput,
        expected_destination_node_id: &str,
    ) -> Result<RehomePreflightDecision, ChvError> {
        let pinned = RehomePreflightInput {
            vm_id: input.vm_id.clone(),
            source_node_id: input.source_node_id.clone(),
            explicit_target_node_id: Some(expected_destination_node_id.to_string()),
            now_ms: input.now_ms,
        };
        evaluate_rehome_preflight(pool, migration_network_cidr, &pinned).await
    }

    fn parse_node_id(field: &str, value: &str) -> Result<NodeId, ChvError> {
        NodeId::new(value.to_string()).map_err(|error| ChvError::InvalidArgument {
            field: field.to_string(),
            reason: error.to_string(),
        })
    }

    fn decision_refused(
        input: &RehomePreflightInput,
        refusal: PreflightRefusal,
    ) -> RehomePreflightDecision {
        // Reuse the shared migration refusal helper so the refusal counter and
        // contract code discipline stay identical; a refusal already produced by
        // the shared preflight is projected without counting its metric twice.
        let error = if refusal.metric_recorded {
            ChvError::Precondition {
                code: refusal.code.clone(),
                reason: refusal.message.clone(),
            }
        } else {
            crate::migration_shared::refusal(&refusal.code, &refusal.message)
        };
        match error {
            ChvError::Precondition { code, reason } => RehomePreflightDecision {
                eligible: false,
                destination_node_id: None,
                refusal_code: Some(code),
                refusal_message: Some(reason),
                evaluated_at_ms: input.now_ms,
            },
            other => RehomePreflightDecision {
                eligible: false,
                destination_node_id: None,
                refusal_code: Some(other.to_string()),
                refusal_message: Some(
                    "failed to construct a structured preflight refusal; failing closed"
                        .to_string(),
                ),
                evaluated_at_ms: input.now_ms,
            },
        }
    }

    async fn load_node_gate_facts(
        pool: &StorePool,
        node_id: &str,
    ) -> Result<Option<NodeGateFacts>, ChvError> {
        sqlx::query_as::<_, NodeGateFacts>(
            r#"
        SELECT
            n.node_id,
            n.removed_at,
            n.membership_state,
            COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
            COALESCE(NULLIF(nos.observed_state, ''), 'Unknown') AS observed_state,
            nos.health_status,
            nos.last_seen_at,
            COALESCE(nds.scheduling_paused, 0) AS scheduling_paused,
            CASE WHEN ni.node_id IS NULL THEN 0 ELSE 1 END AS has_inventory,
            ni.last_reported_at AS inventory_last_reported_at,
            ni.authority_mode,
            ni.labels,
            ni.storage_classes,
            ni.network_capabilities,
            ni.cpu_count,
            ni.memory_bytes
        FROM nodes n
        LEFT JOIN node_observed_state nos ON nos.node_id = n.node_id
        LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id
        LEFT JOIN node_inventory ni ON ni.node_id = n.node_id
        WHERE n.node_id = ?
        "#,
        )
        .bind(node_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read re-home node facts for {node_id}: {error}"),
        })
    }

    fn age_seconds_at(now_ms: i64, timestamp: &str) -> Option<i64> {
        let parsed = chv_common::datetime::parse_rfc3339(timestamp).ok()?;
        let timestamp_ms = chv_common::datetime::unix_timestamp_millis(parsed);
        if timestamp_ms > now_ms.saturating_add(FUTURE_SKEW_MS) {
            return None;
        }
        let age_ms = now_ms.saturating_sub(timestamp_ms).max(0);
        Some((age_ms + 999) / 1000)
    }

    fn evaluate_node_gate(
        role: NodeRole,
        facts: &NodeGateFacts,
        now_ms: i64,
    ) -> Result<(), PreflightRefusal> {
        let code = role.unreachable_code();
        let label = role.label();
        if facts.removed_at.is_some() || facts.membership_state != "active" {
            return Err(PreflightRefusal::new(
                code,
                format!(
                    "{label} node {} is not an active member (membership_state={:?}, removed={})",
                    facts.node_id,
                    facts.membership_state,
                    facts.removed_at.is_some()
                ),
            ));
        }
        if facts.has_inventory == 0 {
            return Err(PreflightRefusal::new(
                code,
                format!("{label} node {} has no inventory report", facts.node_id),
            ));
        }
        let Some(last_seen_at) = facts.last_seen_at.as_deref() else {
            return Err(PreflightRefusal::new(
                code,
                format!("{label} node {} has no heartbeat timestamp", facts.node_id),
            ));
        };
        let Some(heartbeat_age_seconds) = age_seconds_at(now_ms, last_seen_at) else {
            return Err(PreflightRefusal::new(
                code,
                format!(
                "{label} node {} has an unparseable or future heartbeat timestamp {last_seen_at:?}",
                facts.node_id
            ),
            ));
        };
        if heartbeat_age_seconds > HEARTBEAT_SUSPECT_AFTER_SECONDS {
            return Err(PreflightRefusal::new(
                code,
                format!(
                    "{label} node {} heartbeat is {heartbeat_age_seconds}s old (max {}s)",
                    facts.node_id, HEARTBEAT_SUSPECT_AFTER_SECONDS
                ),
            ));
        }
        let Some(inventory_at) = facts.inventory_last_reported_at.as_deref() else {
            return Err(PreflightRefusal::new(
                code,
                format!("{label} node {} has no inventory timestamp", facts.node_id),
            ));
        };
        let Some(inventory_age_seconds) = age_seconds_at(now_ms, inventory_at) else {
            return Err(PreflightRefusal::new(
                code,
                format!(
                "{label} node {} has an unparseable or future inventory timestamp {inventory_at:?}",
                facts.node_id
            ),
            ));
        };
        if inventory_age_seconds > INVENTORY_STALE_AFTER_SECONDS {
            return Err(PreflightRefusal::new(
                code,
                format!(
                    "{label} node {} inventory is {inventory_age_seconds}s old (max {}s)",
                    facts.node_id, INVENTORY_STALE_AFTER_SECONDS
                ),
            ));
        }
        if facts.authority_mode.as_deref() != Some(AUTHORITY_MODE_CORE_MANAGED) {
            return Err(PreflightRefusal::new(
                "MIGRATION_AUTHORITY_MODE_MISMATCH",
                format!(
                "{label} node {} reported authority mode {:?}; re-home requires both source and \
                 destination to report explicit {AUTHORITY_MODE_CORE_MANAGED} and never falls \
                 back to the legacy lane",
                facts.node_id,
                facts.authority_mode.as_deref().unwrap_or("<missing>")
            ),
            ));
        }
        match role {
            NodeRole::Source => {
                // DrainNode writes `Draining` as desired state before preflight
                // and leaves the observed state at TenantReady until the agent
                // reports the transition (or Draining afterwards). Both are valid
                // source lifecycle states for a bounded re-home; Maintenance is
                // not, and health/freshness/membership are still mandatory.
                let source_state_allowed =
                    |state: &str| matches!(state, "TenantReady" | "Draining");
                if !source_state_allowed(&facts.desired_state)
                    || !source_state_allowed(&facts.observed_state)
                {
                    return Err(PreflightRefusal::new(
                        code,
                        format!(
                            "{label} node {} is not a live evacuation source \
                         (desired={}, observed={}; only TenantReady or Draining are allowed)",
                            facts.node_id, facts.desired_state, facts.observed_state
                        ),
                    ));
                }
            }
            NodeRole::Destination => {
                if facts.scheduling_paused != 0 {
                    return Err(PreflightRefusal::new(
                        code,
                        format!("{label} node {} has scheduling paused", facts.node_id),
                    ));
                }
                if facts.desired_state != "TenantReady" || facts.observed_state != "TenantReady" {
                    return Err(PreflightRefusal::new(
                        code,
                        format!(
                            "{label} node {} is not TenantReady (desired={}, observed={})",
                            facts.node_id, facts.desired_state, facts.observed_state
                        ),
                    ));
                }
            }
        }
        let health = derive_node_health(
            true,
            &facts.observed_state,
            facts.health_status.as_deref(),
            Some(heartbeat_age_seconds),
            Some(inventory_age_seconds),
        );
        if health != HEALTH_HEALTHY {
            return Err(PreflightRefusal::new(
                code,
                format!(
                    "{label} node {} is not healthy (derived health {health}, health_status={:?})",
                    facts.node_id, facts.health_status
                ),
            ));
        }
        if matches!(role, NodeRole::Destination)
            && !node_is_schedulable(
                &facts.observed_state,
                Some(&facts.desired_state),
                health,
                Some(heartbeat_age_seconds),
                Some(inventory_age_seconds),
                facts.scheduling_paused != 0,
            )
        {
            return Err(PreflightRefusal::new(
                code,
                format!(
                "{label} node {} is not schedulable (derived health {health}, health_status={:?})",
                facts.node_id, facts.health_status
            ),
            ));
        }
        Ok(())
    }

    async fn load_vm_facts(pool: &StorePool, vm_id: &str) -> Result<VmRehomeFacts, ChvError> {
        let facts = sqlx::query_as::<_, VmRehomeFacts>(
            r#"
        SELECT
            v.node_id,
            vds.target_node_id,
            vds.cpu_count,
            vds.memory_bytes,
            vds.desired_power_state,
            (SELECT vos.node_id FROM vm_observed_state vos WHERE vos.vm_id = v.vm_id)
                AS observed_node_id
        FROM vms v
        JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE v.vm_id = ?
        "#,
        )
        .bind(vm_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read re-home VM facts for {vm_id}: {error}"),
        })?;
        facts.ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })
    }

    async fn load_attached_volumes(
        pool: &StorePool,
        vm_id: &str,
    ) -> Result<Vec<AttachedVolumeFact>, ChvError> {
        #[derive(sqlx::FromRow)]
        struct Row {
            volume_id: String,
            capacity_bytes: i64,
            storage_class: Option<String>,
        }
        let rows = sqlx::query_as::<_, Row>(
            r#"
        SELECT v.volume_id, v.capacity_bytes, v.storage_class
        FROM volume_desired_state vds
        JOIN volumes v ON v.volume_id = vds.volume_id
        WHERE vds.attached_vm_id = ?
        ORDER BY v.volume_id
        "#,
        )
        .bind(vm_id)
        .fetch_all(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read attached volumes for {vm_id}: {error}"),
        })?;
        Ok(rows
            .into_iter()
            .map(|row| AttachedVolumeFact {
                volume_id: row.volume_id,
                capacity_bytes: row.capacity_bytes,
                storage_class: row.storage_class,
            })
            .collect())
    }

    async fn load_network_bindings(
        pool: &StorePool,
        vm_id: &str,
    ) -> Result<Vec<NetworkBindingFact>, ChvError> {
        sqlx::query_as::<_, NetworkBindingFact>(
            r#"
        SELECT
            n.network_id,
            n.network_class,
            n.uplink_iface,
            n.dhcp_mode,
            n.mtu,
            n.role,
            n.migratable,
            n.l2_segment_id,
            n.vlan_id
        FROM vm_nic_desired_state vn
        JOIN networks n ON n.network_id = vn.network_id
        WHERE vn.vm_id = ?
        ORDER BY n.network_id
        "#,
        )
        .bind(vm_id)
        .fetch_all(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read network bindings for {vm_id}: {error}"),
        })
    }

    async fn load_anti_affinity_group(
        pool: &StorePool,
        vm_id: &str,
    ) -> Result<Option<String>, ChvError> {
        sqlx::query_scalar::<_, String>(
            "SELECT group_id FROM anti_affinity_members WHERE vm_id = ? LIMIT 1",
        )
        .bind(vm_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read anti-affinity group for {vm_id}: {error}"),
        })
    }

    async fn load_destination_node_ids(
        pool: &StorePool,
        source_node_id: &str,
    ) -> Result<Vec<String>, ChvError> {
        sqlx::query_scalar::<_, String>(
            "SELECT node_id FROM nodes WHERE removed_at IS NULL AND node_id != ? ORDER BY node_id",
        )
        .bind(source_node_id)
        .fetch_all(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to enumerate destination candidates: {error}"),
        })
    }

    async fn check_active_migration(
        pool: &StorePool,
        vm_id: &str,
    ) -> Result<Option<PreflightRefusal>, ChvError> {
        let migrations = MigrationRepository::new(pool.clone())
            .list_non_terminal()
            .await
            .map_err(|error| ChvError::Internal {
                reason: format!("failed to read non-terminal migrations for {vm_id}: {error}"),
            })?;
        if let Some(row) = migrations.into_iter().find(|row| row.vm_id == vm_id) {
            return Ok(Some(PreflightRefusal::new(
                "MIGRATION_IN_PROGRESS",
                format!(
                    "vm {vm_id} already has a non-terminal migration {} in phase {} (lane {})",
                    row.migration_id, row.phase, row.migration_lane
                ),
            )));
        }
        Ok(None)
    }

    async fn check_volume_migrations(
        pool: &StorePool,
        vm_id: &str,
    ) -> Result<Option<PreflightRefusal>, ChvError> {
        match crate::volume_migration::ensure_vm_volumes_not_migrating(pool, vm_id).await {
            Ok(()) => Ok(None),
            Err(ChvError::Precondition { code, reason }) => Ok(Some(PreflightRefusal::new(
                "MIGRATION_IN_PROGRESS",
                format!("vm {vm_id} has an active volume migration conflict ({code}): {reason}"),
            ))),
            Err(other) => Err(other),
        }
    }

    async fn check_destination_capacity(
        pool: &StorePool,
        destination_facts: &NodeGateFacts,
        destination_node: &NodeId,
        vm_cpu: i64,
        vm_memory: i64,
        volumes: &[AttachedVolumeFact],
        now_ms: i64,
    ) -> Result<Option<PreflightRefusal>, ChvError> {
        let capacity_refusal =
            |message: String| Some(PreflightRefusal::new("MIGRATION_DEST_CAPACITY", message));

        let classes: Vec<String> = destination_facts
            .storage_classes
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if destination_facts.storage_classes.is_none()
            || node_offers_storage_class(&classes, Some("nfs")) != Some(true)
        {
            return Ok(capacity_refusal(format!(
                "destination node {} does not advertise storage class nfs in fresh inventory \
             (storage_classes={:?})",
                destination_facts.node_id, destination_facts.storage_classes
            )));
        }

        let Some(total_cpu) = destination_facts.cpu_count.filter(|cpu| *cpu > 0) else {
            return Ok(capacity_refusal(format!(
                "destination node {} has missing or invalid inventory cpu_count {:?}",
                destination_facts.node_id, destination_facts.cpu_count
            )));
        };
        let Some(total_memory) = destination_facts.memory_bytes.filter(|memory| *memory > 0) else {
            return Ok(capacity_refusal(format!(
                "destination node {} has missing or invalid inventory memory_bytes {:?}",
                destination_facts.node_id, destination_facts.memory_bytes
            )));
        };

        let (committed_cpu, committed_memory): (i64, i64) = sqlx::query_as(
            r#"
        SELECT
            COALESCE(SUM(COALESCE(vds.cpu_count, 0)), 0),
            COALESCE(SUM(COALESCE(vds.memory_bytes, 0)), 0)
        FROM live_vms v
        JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE COALESCE(vds.target_node_id, v.node_id) = ?
        "#,
        )
        .bind(destination_facts.node_id.as_str())
        .fetch_one(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!(
                "failed to compute committed capacity for destination {}: {error}",
                destination_facts.node_id
            ),
        })?;
        if committed_cpu < 0 || committed_memory < 0 {
            return Ok(capacity_refusal(format!(
                "destination node {} has invalid negative committed capacity",
                destination_facts.node_id
            )));
        }
        let Some(required_cpu) = committed_cpu.checked_add(vm_cpu) else {
            return Ok(capacity_refusal(format!(
                "destination node {} vCPU capacity overflow",
                destination_facts.node_id
            )));
        };
        if required_cpu > total_cpu {
            return Ok(capacity_refusal(format!(
                "destination node {} lacks vCPU headroom: committed {committed_cpu} + requested \
             {vm_cpu} = {required_cpu} > inventory {total_cpu}",
                destination_facts.node_id
            )));
        }
        let Some(required_memory) = committed_memory
            .checked_add(vm_memory)
            .and_then(|value| value.checked_add(REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES))
        else {
            return Ok(capacity_refusal(format!(
                "destination node {} memory capacity overflow",
                destination_facts.node_id
            )));
        };
        if required_memory > total_memory {
            return Ok(capacity_refusal(format!(
                "destination node {} lacks memory headroom: committed {committed_memory} + vm \
             {vm_memory} + migration overhead {REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES} = \
             {required_memory} > inventory {total_memory}",
                destination_facts.node_id
            )));
        }

        let mut volumes_capacity = 0i64;
        for volume in volumes {
            if volume.capacity_bytes < 0 {
                return Ok(capacity_refusal(format!(
                    "volume {} has invalid negative capacity_bytes {}",
                    volume.volume_id, volume.capacity_bytes
                )));
            }
            let Some(next) = volumes_capacity.checked_add(volume.capacity_bytes) else {
                return Ok(capacity_refusal(format!(
                    "attached volume capacity sum overflow at volume {}",
                    volume.volume_id
                )));
            };
            volumes_capacity = next;
        }
        let Some(required_storage) =
            volumes_capacity.checked_add(crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES)
        else {
            return Ok(capacity_refusal(
                "required NFS storage capacity overflow".to_string(),
            ));
        };

        let mount = NfsMountRepository::new(pool.clone())
            .get(destination_node)
            .await
            .map_err(|error| ChvError::Internal {
                reason: format!(
                    "failed to read destination NFS facts for {}: {error}",
                    destination_facts.node_id
                ),
            })?;
        let Some(mount) = mount else {
            return Ok(capacity_refusal(format!(
                "destination node {} has no NFS mount facts",
                destination_facts.node_id
            )));
        };
        if !mount.is_fresh(now_ms, NFS_MOUNT_STALE_AFTER_MS) {
            return Ok(capacity_refusal(format!(
                "destination node {} NFS facts are stale or future-dated (validated_unix_ms={}, \
             now_ms={now_ms}, max age {NFS_MOUNT_STALE_AFTER_MS} ms)",
                destination_facts.node_id, mount.validated_unix_ms
            )));
        }
        if !mount.is_eligible() {
            return Ok(capacity_refusal(format!(
                "destination node {} NFS export is not eligible (status={}, writable={}, \
             sparse_capable={})",
                destination_facts.node_id,
                mount.status.as_str(),
                mount.writable,
                mount.sparse_capable
            )));
        }
        if mount.available_bytes < 0 || mount.available_bytes < required_storage {
            return Ok(capacity_refusal(format!(
            "destination node {} export has insufficient free space: available {} < required {} \
             (attached volumes {} + NFS headroom {})",
            destination_facts.node_id,
            mount.available_bytes,
            required_storage,
            volumes_capacity,
            crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES
        )));
        }
        Ok(None)
    }

    fn parse_cpu_baseline(labels: Option<&str>) -> Result<String, String> {
        let raw = labels.ok_or_else(|| "missing node_inventory.labels".to_string())?;
        let value: serde_json::Value =
            serde_json::from_str(raw).map_err(|error| format!("malformed labels JSON: {error}"))?;
        let object = value
            .as_object()
            .ok_or_else(|| "node_inventory.labels is not a JSON object".to_string())?;
        let baseline = object
            .get(REHOME_CPU_BASELINE_LABEL)
            .ok_or_else(|| format!("missing labels key {REHOME_CPU_BASELINE_LABEL:?}"))?;
        let Some(token) = baseline.as_str() else {
            return Err(format!(
                "labels key {REHOME_CPU_BASELINE_LABEL:?} must be a JSON string"
            ));
        };
        if token.is_empty() {
            return Err(format!("labels key {REHOME_CPU_BASELINE_LABEL:?} is empty"));
        }
        if token.len() > MAX_CPU_BASELINE_TOKEN_LEN {
            return Err(format!(
            "labels key {REHOME_CPU_BASELINE_LABEL:?} exceeds {MAX_CPU_BASELINE_TOKEN_LEN} characters"
        ));
        }
        if !token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-' | b'+')
        }) {
            return Err(format!(
                "labels key {REHOME_CPU_BASELINE_LABEL:?} is not a canonical token (got {token:?})"
            ));
        }
        Ok(token.to_string())
    }

    fn check_cpu_baseline(
        source_facts: &NodeGateFacts,
        destination_facts: &NodeGateFacts,
    ) -> Result<(), PreflightRefusal> {
        let source = parse_cpu_baseline(source_facts.labels.as_deref()).map_err(|reason| {
            PreflightRefusal::new(
                "MIGRATION_CPU_INCOMPATIBLE",
                format!(
                    "source node {} CPU baseline is unusable: {reason}",
                    source_facts.node_id
                ),
            )
        })?;
        let destination =
            parse_cpu_baseline(destination_facts.labels.as_deref()).map_err(|reason| {
                PreflightRefusal::new(
                    "MIGRATION_CPU_INCOMPATIBLE",
                    format!(
                        "destination node {} CPU baseline is unusable: {reason}",
                        destination_facts.node_id
                    ),
                )
            })?;
        if source != destination {
            return Err(PreflightRefusal::new(
                "MIGRATION_CPU_INCOMPATIBLE",
                format!(
                    "source node {} CPU baseline {source:?} differs from destination node {} CPU \
                 baseline {destination:?}",
                    source_facts.node_id, destination_facts.node_id
                ),
            ));
        }
        Ok(())
    }

    fn node_offers_network_class(
        advertised: &[String],
        requested: Option<&str>,
        legacy_compatible: bool,
    ) -> bool {
        let requested = requested.map(str::trim).filter(|class| !class.is_empty());
        if advertised.is_empty() {
            let is_bridge = requested.is_none_or(|class| class.eq_ignore_ascii_case("bridge"));
            return is_bridge && legacy_compatible;
        }
        let Some(requested) = requested else {
            return true;
        };
        advertised
            .iter()
            .any(|class| class.trim().eq_ignore_ascii_case(requested))
    }

    fn node_offers_network_uplink(advertised: &[String], requested: Option<&str>) -> bool {
        let Some(requested) = requested.map(str::trim).filter(|uplink| !uplink.is_empty()) else {
            return true;
        };
        let wanted = format!("vlan-uplink:{requested}");
        advertised
            .iter()
            .any(|cap| cap.trim().eq_ignore_ascii_case(&wanted))
    }

    fn check_network_bindings(
        destination_facts: &NodeGateFacts,
        bindings: &[NetworkBindingFact],
    ) -> Result<(), PreflightRefusal> {
        if bindings.is_empty() {
            return Ok(());
        }
        let advertised: Vec<String> = destination_facts
            .network_capabilities
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        for binding in bindings {
            if !node_offers_network_class(&advertised, binding.class(), binding.legacy_compatible())
            {
                return Err(PreflightRefusal::new(
                    "MIGRATION_UNSUPPORTED_NETWORK",
                    format!(
                    "destination node {} does not offer network class {:?} required by network \
                     {} (advertised: {})",
                    destination_facts.node_id,
                    binding.class(),
                    binding.network_id,
                    advertised.join(", ")
                ),
                ));
            }
            if !node_offers_network_uplink(&advertised, binding.uplink()) {
                return Err(PreflightRefusal::new(
                    "MIGRATION_UNSUPPORTED_NETWORK",
                    format!(
                    "destination node {} does not advertise uplink {:?} required by network {} \
                     (advertised: {})",
                    destination_facts.node_id,
                    binding.uplink(),
                    binding.network_id,
                    advertised.join(", ")
                ),
                ));
            }
        }
        Ok(())
    }

    fn build_placement_request(
        input: &RehomePreflightInput,
        destination_node_id: &str,
        anti_affinity_group: Option<&str>,
        vm_cpu: i64,
        vm_memory: i64,
        volumes: &[AttachedVolumeFact],
        network_bindings: &[NetworkBindingFact],
    ) -> PlacementRequest {
        let storage_class = volumes
            .first()
            .and_then(|volume| volume.storage_class.clone());
        let first_binding = network_bindings.first();
        PlacementRequest {
            vm_id: input.vm_id.clone(),
            policy: PlacementPolicy::Explicit,
            node_id: Some(destination_node_id.to_string()),
            anti_affinity_group: anti_affinity_group.map(str::to_string),
            cpu_count: vm_cpu,
            memory_bytes: vm_memory,
            storage_class,
            network_class: first_binding
                .and_then(NetworkBindingFact::class)
                .map(str::to_string),
            network_uplink: first_binding
                .and_then(NetworkBindingFact::uplink)
                .map(str::to_string),
            network_legacy_compatible: first_binding
                .map(NetworkBindingFact::legacy_compatible)
                .unwrap_or(true),
        }
    }

    fn map_placement_error(
        error: PlacementError,
        destination_node_id: &str,
    ) -> Result<PreflightRefusal, ChvError> {
        match error {
            PlacementError::Store(error) => Err(ChvError::Internal {
                reason: format!(
                    "destination placement evaluation failed for {destination_node_id}: {error}"
                ),
            }),
            PlacementError::Refused(refusal) => Ok(match refusal {
                PlacementRefusal::AntiAffinityViolation { group_id, node_id } => {
                    PreflightRefusal::new(
                        "MIGRATION_ANTI_AFFINITY",
                        format!(
                            "destination node {node_id} violates anti-affinity group {group_id:?} \
                     for the migrating VM"
                        ),
                    )
                }
                PlacementRefusal::NodeNotFound { node_id } => PreflightRefusal::new(
                    "MIGRATION_DEST_UNREACHABLE",
                    format!("destination node {node_id} was not found by placement"),
                ),
                PlacementRefusal::NodeNotSchedulable { node_id, reason } => PreflightRefusal::new(
                    "MIGRATION_DEST_UNREACHABLE",
                    format!("destination node {node_id} is not schedulable: {reason}"),
                ),
                PlacementRefusal::PlacementUnsatisfiable { reason } => {
                    let code = if reason.contains("vCPU committed")
                        || reason.contains("bytes committed")
                        || reason.contains("does not offer storage class")
                    {
                        "MIGRATION_DEST_CAPACITY"
                    } else if reason.contains("network class") || reason.contains("uplink") {
                        "MIGRATION_UNSUPPORTED_NETWORK"
                    } else if reason.contains("unaccounted live VM") {
                        "MIGRATION_DEST_CONFLICT"
                    } else {
                        "PLACEMENT_UNSATISFIABLE"
                    };
                    PreflightRefusal::new(
                        code,
                        format!("destination node {destination_node_id}: {reason}"),
                    )
                }
                PlacementRefusal::InvalidRequest { reason } => {
                    let code = if reason.contains("anti_affinity_group") {
                        "MIGRATION_ANTI_AFFINITY"
                    } else {
                        "MIGRATION_PRECONDITION_FAILED"
                    };
                    PreflightRefusal::new(
                        code,
                        format!(
                            "invalid placement request for node {destination_node_id}: {reason}"
                        ),
                    )
                }
                PlacementRefusal::ExplicitNodeRequired { schedulable_nodes } => {
                    PreflightRefusal::new(
                        "MIGRATION_PRECONDITION_FAILED",
                        format!(
                            "explicit destination placement was ambiguous ({schedulable_nodes} \
                         schedulable nodes)"
                        ),
                    )
                }
                PlacementRefusal::StaleGeneration { expected, current } => PreflightRefusal::new(
                    "MIGRATION_PRECONDITION_FAILED",
                    format!(
                    "stale placement generation during preflight: expected {expected}, current \
                     {current}"
                ),
                ),
            }),
        }
    }

    async fn check_anti_affinity_conflict(
        pool: &StorePool,
        vm_id: &str,
        anti_affinity_group: Option<&str>,
        destination_node_id: &str,
    ) -> Result<Option<PreflightRefusal>, ChvError> {
        let Some(group_id) = anti_affinity_group else {
            return Ok(None);
        };
        let live_conflict: Option<String> = sqlx::query_scalar(
            r#"
        SELECT m.vm_id
        FROM anti_affinity_members m
        JOIN live_vms v ON v.vm_id = m.vm_id
        LEFT JOIN vm_desired_state vds ON vds.vm_id = v.vm_id
        WHERE m.group_id = ?
          AND m.vm_id != ?
          AND COALESCE(vds.target_node_id, v.node_id) = ?
        LIMIT 1
        "#,
        )
        .bind(group_id)
        .bind(vm_id)
        .bind(destination_node_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!("failed to read live anti-affinity members for {vm_id}: {error}"),
        })?;
        if let Some(other_vm_id) = live_conflict {
            return Ok(Some(PreflightRefusal::new(
                "MIGRATION_ANTI_AFFINITY",
                format!(
                    "anti-affinity group {group_id:?} already has live member {other_vm_id} on \
                 destination node {destination_node_id}"
                ),
            )));
        }
        let migration_conflict: Option<String> = sqlx::query_scalar(
            r#"
        SELECT m.vm_id
        FROM anti_affinity_members m
        JOIN migrations mg ON mg.vm_id = m.vm_id
        WHERE m.group_id = ?
          AND m.vm_id != ?
          AND mg.destination_node_id = ?
          AND mg.phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention')
        LIMIT 1
        "#,
        )
        .bind(group_id)
        .bind(vm_id)
        .bind(destination_node_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| ChvError::Internal {
            reason: format!(
                "failed to read in-flight anti-affinity migrations for {vm_id}: {error}"
            ),
        })?;
        if let Some(other_vm_id) = migration_conflict {
            return Ok(Some(PreflightRefusal::new(
                "MIGRATION_ANTI_AFFINITY",
                format!(
                "anti-affinity group {group_id:?} has member {other_vm_id} with a non-terminal \
                 migration targeting destination node {destination_node_id}"
            ),
            )));
        }
        Ok(None)
    }

    fn check_destination_conflict(
        destination_node_id: &str,
        source_node_id: &str,
        vm_facts: &VmRehomeFacts,
    ) -> Option<PreflightRefusal> {
        if destination_node_id == source_node_id {
            return Some(PreflightRefusal::new(
                "MIGRATION_DEST_CONFLICT",
                format!("destination node {destination_node_id} is the migration source"),
            ));
        }
        if vm_facts.observed_node_id.as_deref() == Some(destination_node_id) {
            return Some(PreflightRefusal::new(
                "MIGRATION_DEST_CONFLICT",
                format!(
                    "vm observed state names destination node {destination_node_id}; refusing a \
                 destination that already has same-VM evidence"
                ),
            ));
        }
        if vm_facts.target_node_id.as_deref() == Some(destination_node_id) {
            return Some(PreflightRefusal::new(
                "MIGRATION_DEST_CONFLICT",
                format!(
                    "vm desired placement already targets destination node {destination_node_id}; \
                 refusing a same-VM destination conflict"
                ),
            ));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_destination_candidate(
        pool: &StorePool,
        migration_network_cidr: Option<chv_config::Ipv4Cidr>,
        input: &RehomePreflightInput,
        source_node: &NodeId,
        source_facts: &NodeGateFacts,
        vm_facts: &VmRehomeFacts,
        vm_cpu: i64,
        vm_memory: i64,
        volumes: &[AttachedVolumeFact],
        network_bindings: &[NetworkBindingFact],
        anti_affinity_group: Option<&str>,
        destination_node_id: &str,
    ) -> Result<DestinationCandidateEval, ChvError> {
        let Some(destination_facts) = load_node_gate_facts(pool, destination_node_id).await? else {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                PreflightRefusal::new(
                    "MIGRATION_DEST_UNREACHABLE",
                    format!("destination node {destination_node_id} does not exist"),
                ),
            ));
        };
        if let Err(refusal) =
            evaluate_node_gate(NodeRole::Destination, &destination_facts, input.now_ms)
        {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }
        if let Some(refusal) =
            check_destination_conflict(destination_node_id, &input.source_node_id, vm_facts)
        {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }
        let destination_node = NodeId::new(destination_node_id.to_string()).map_err(|error| {
            ChvError::InvalidArgument {
                field: "destination_node_id".to_string(),
                reason: error.to_string(),
            }
        })?;
        // Strict re-home destination capacity runs before the shared preflight so
        // missing/stale/ineligible destination inventory or NFS facts always fail
        // closed as `MIGRATION_DEST_CAPACITY`; once capacity passes, the reused
        // shared preflight below preserves all of its own checks, codes, and order.
        if let Some(refusal) = check_destination_capacity(
            pool,
            &destination_facts,
            &destination_node,
            vm_cpu,
            vm_memory,
            volumes,
            input.now_ms,
        )
        .await?
        {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }

        let target = crate::migration_shared::PreflightTarget {
            vm_id: input.vm_id.clone(),
            source_node_id: input.source_node_id.clone(),
            dest_node_id: destination_node_id.to_string(),
        };
        match crate::migration_shared::shared_preflight_for(pool, migration_network_cidr, &target)
            .await
        {
            Ok(_) => {}
            Err(ChvError::Precondition { code, reason }) => {
                return Ok(DestinationCandidateEval::refused(
                    destination_node_id,
                    PreflightRefusal::from_shared(code, reason),
                ));
            }
            Err(other) => return Err(other),
        }

        if let Some(refusal) =
            check_volume_leases(pool, volumes, source_node, &destination_node).await?
        {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }

        if let Err(refusal) = check_cpu_baseline(source_facts, &destination_facts) {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }
        if let Err(refusal) = check_network_bindings(&destination_facts, network_bindings) {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }
        if let Some(refusal) = check_anti_affinity_conflict(
            pool,
            &input.vm_id,
            anti_affinity_group,
            destination_node_id,
        )
        .await?
        {
            return Ok(DestinationCandidateEval::refused(
                destination_node_id,
                refusal,
            ));
        }

        let placement_request = build_placement_request(
            input,
            destination_node_id,
            anti_affinity_group,
            vm_cpu,
            vm_memory,
            volumes,
            network_bindings,
        );
        let placement = match PlacementRepository::new(pool.clone())
            .decide(&placement_request)
            .await
        {
            Ok(decision) => decision,
            Err(error) => {
                let refusal = map_placement_error(error, destination_node_id)?;
                return Ok(DestinationCandidateEval::refused(
                    destination_node_id,
                    refusal,
                ));
            }
        };
        if placement.chosen_node_id != destination_node_id {
            return Err(ChvError::Internal {
                reason: format!(
                    "explicit re-home placement selected {} instead of requested destination {}",
                    placement.chosen_node_id, destination_node_id
                ),
            });
        }
        let Some(candidate) = placement
            .candidates
            .iter()
            .find(|candidate| candidate.node_id == destination_node_id)
        else {
            return Err(ChvError::Internal {
                reason: format!(
                    "placement decision for {destination_node_id} omitted the chosen candidate"
                ),
            });
        };
        Ok(DestinationCandidateEval {
            node_id: destination_node_id.to_string(),
            refusal: None,
            ratios: Some((candidate.cpu_ratio, candidate.memory_ratio)),
        })
    }

    async fn check_volume_leases(
        pool: &StorePool,
        volumes: &[AttachedVolumeFact],
        source_node_id: &NodeId,
        destination_node_id: &NodeId,
    ) -> Result<Option<PreflightRefusal>, ChvError> {
        if volumes.is_empty() {
            return Ok(None);
        }
        let mut volume_ids = Vec::with_capacity(volumes.len());
        for volume in volumes {
            let volume_id =
                ResourceId::new(volume.volume_id.clone()).map_err(|error| ChvError::Internal {
                    reason: format!("invalid attached volume id {:?}: {error}", volume.volume_id),
                })?;
            volume_ids.push(volume_id);
        }
        let repository = VolumeLeaseRepository::new(pool.clone());
        match repository
            .preflight_uniform_handoff(&volume_ids, source_node_id, destination_node_id, None)
            .await
        {
            Ok(_epoch) => Ok(None),
            Err(error @ (VolumeLeaseError::Database(_) | VolumeLeaseError::Audit(_))) => {
                Err(ChvError::Internal {
                    reason: format!(
                        "failed to read uniform volume handoff lease evidence for destination \
                     {destination_node_id}: {error}"
                    ),
                })
            }
            Err(error) => Ok(Some(PreflightRefusal::new(
                "MIGRATION_LEASE_CONFLICT",
                format!(
                    "attached volumes cannot establish one uniform positive handoff epoch from \
                 source {source_node_id} to destination {destination_node_id}: {error}"
                ),
            ))),
        }
    }
}

use crate::audit_coupling::AdoptedAudit;
use crate::error::ControlPlaneServiceError;
use crate::lifecycle::LifecycleServiceImplementation;
use chv_controlplane_store::{
    AddNodeRehomePlanEntryInput, AuditLogInsert, AuditOutboxInsert, BindNodeRehomeMigrationInput,
    BlockNodeRehomeEntryInput, CancelNodeRehomeEntryInput, CompleteNodeRehomePlanInput,
    ConvergeNodeRehomeEntryInput, CreateNodeRehomePlanInput,
    MarkNodeRehomeEntryNeedsAttentionInput, MigrationRecord, MigrationRepository,
    NodeDrainIntentInput, NodeEmptyProofInput, NodeRehomeConvergenceCandidate,
    NodeRehomeEntryState, NodeRehomePlanEntryRow, NodeRehomePlanRow, NodeRehomePlanState,
    NodeRehomeRepository, StartNodeRehomeEntryPreflightInput, StoreError, AUDIT_ANONYMOUS_ACTOR_ID,
    AUDIT_ANONYMOUS_ROLE, AUDIT_ANONYMOUS_USERNAME, AUDIT_OUTCOME_FAILED, AUDIT_OUTCOME_SUCCESS,
    DESIRED_GENERATION_AUTO,
};
use chv_controlplane_types::domain::{Generation, NodeId, OperationId, ResourceId, ResourceKind};
use control_plane_node_api::control_plane_node_api as proto;
use std::sync::atomic::AtomicBool;

const REHOME_SERVICE_PATH: &str = "chv.controlplane.node.v1.LifecycleService";
const REHOME_AUDIT_OBJECT_LIMIT: usize = 500;

/// Summary of one bounded re-home service tick.
#[derive(Debug, Clone, Default)]
pub struct NodeRehomeTickReport {
    pub observed_entries: usize,
    pub converged_entries: usize,
    pub driven_entries: usize,
    pub blocked_entries: usize,
    pub completed_plans: usize,
    pub reconciled_bindings: usize,
    pub errors: usize,
}

/// Frozen P7-6 control-plane re-home service.
#[derive(Clone)]
pub struct NodeRehomeService {
    lifecycle: LifecycleServiceImplementation,
}

impl NodeRehomeService {
    pub fn new(lifecycle: LifecycleServiceImplementation) -> Self {
        Self { lifecycle }
    }

    /// Converge durable plan entries from persisted migration/P7-5 evidence,
    /// reconcile interrupted bindings, and complete plans only with a fresh
    /// node-empty proof. Never changes node desired state.
    pub async fn observe_outcomes(
        &self,
        now_ms: i64,
    ) -> Result<NodeRehomeTickReport, ControlPlaneServiceError> {
        let pool = self.lifecycle.rehome_pool();
        let repo = NodeRehomeRepository::new(pool.clone());
        let migrations = MigrationRepository::new(pool.clone());
        let mut report = NodeRehomeTickReport::default();

        let candidates = repo.list_convergence_candidates(500).await?;
        for candidate in candidates {
            if candidate.entry_state == "Pending" || candidate.entry_state == "Blocked" {
                continue;
            }
            if candidate.entry_state == "Preflighting" {
                report.observed_entries += 1;
                self.reconcile_preflighting_entry(&repo, &migrations, &candidate, &mut report)
                    .await?;
                continue;
            }
            report.observed_entries += 1;
            self.converge_candidate(&repo, &candidate, &mut report)
                .await?;
        }

        // Reconcile any Preflighting entries not returned by the bounded
        // candidate window: list unresolved plans and their entries.
        if let Ok(plans) = repo.list_unresolved_plans().await {
            for plan in plans {
                if let Ok(entries) = repo.list_entries_for_plan(&plan.plan_id).await {
                    for entry in entries {
                        if entry.state == "Preflighting" {
                            let candidate = NodeRehomeConvergenceCandidate {
                                plan_id: plan.plan_id.clone(),
                                node_id: plan.node_id.clone(),
                                plan_state: plan.state.clone(),
                                plan_generation: plan.generation,
                                vm_id: entry.vm_id.clone(),
                                entry_state: entry.state.clone(),
                                entry_generation: entry.generation,
                                migration_id: entry.migration_id.clone(),
                                destination_node_id: entry.destination_node_id.clone(),
                                entry_updated_at: entry.updated_at.clone(),
                            };
                            self.reconcile_preflighting_entry(
                                &repo,
                                &migrations,
                                &candidate,
                                &mut report,
                            )
                            .await?;
                        }
                    }
                }
            }
        }

        // Complete settled Active/Blocked plans with fresh node-empty proof.
        let unresolved = repo.list_unresolved_plans().await?;
        for plan in unresolved {
            let state = plan.state_enum()?;
            if !matches!(
                state,
                NodeRehomePlanState::Active | NodeRehomePlanState::Blocked
            ) {
                continue;
            }
            let entries = repo.list_entries_for_plan(&plan.plan_id).await?;
            let settled = entries
                .iter()
                .all(|entry| matches!(entry.state.as_str(), "Completed" | "Cancelled"));
            if !settled {
                continue;
            }
            if self.try_complete_plan(&repo, &plan, &entries).await? {
                report.completed_plans += 1;
            }
        }
        tracing::debug!(
            now_ms,
            observed = report.observed_entries,
            converged = report.converged_entries,
            completed = report.completed_plans,
            "node re-home observation tick"
        );
        Ok(report)
    }

    /// Observe first, then drive at most one eligible Pending entry per Active
    /// plan through strict preflight and atomic P7-5 Core admission + binding.
    pub async fn drive_plans(
        &self,
        now_ms: i64,
    ) -> Result<NodeRehomeTickReport, ControlPlaneServiceError> {
        let mut report = self.observe_outcomes(now_ms).await?;
        let pool = self.lifecycle.rehome_pool();
        let repo = NodeRehomeRepository::new(pool);
        let plans = repo.list_unresolved_plans().await?;
        for plan in plans {
            let state = plan.state_enum()?;
            if state != NodeRehomePlanState::Active {
                continue;
            }
            let entries = repo.list_entries_for_plan(&plan.plan_id).await?;
            if entries.iter().any(|entry| {
                matches!(
                    entry.state.as_str(),
                    "Preflighting" | "Migrating" | "NeedsAttention"
                ) || entry
                    .state_enum()
                    .is_ok_and(|s| s == NodeRehomeEntryState::NeedsAttention)
            }) {
                continue;
            }
            let mut pending: Vec<NodeRehomePlanEntryRow> = entries
                .into_iter()
                .filter(|entry| entry.state == "Pending")
                .collect();
            pending.sort_by(|left, right| left.vm_id.cmp(&right.vm_id));
            let Some(entry) = pending.into_iter().next() else {
                continue;
            };
            self.drive_entry(&repo, &plan, &entry, now_ms, &mut report)
                .await?;
        }
        Ok(report)
    }

    async fn converge_candidate(
        &self,
        repo: &NodeRehomeRepository,
        candidate: &NodeRehomeConvergenceCandidate,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let mut current = candidate.clone();
        for attempt in 1..=3 {
            let candidate = &current;
            let audit_row = rehome_audit(
                "node_rehome.converge_entry",
                &candidate.plan_id,
                Some(&format!("plan:{}", candidate.plan_id)),
                Some(serde_json::json!({
                    "node_id": candidate.node_id,
                    "plan_id": candidate.plan_id,
                    "vm_id": candidate.vm_id,
                    "migration_id": candidate.migration_id,
                    "destination_node_id": candidate.destination_node_id,
                    "generation": candidate.entry_generation,
                })),
                AUDIT_OUTCOME_SUCCESS,
            );
            let outcome = repo
                .converge_entry_from_migration(
                    &ConvergeNodeRehomeEntryInput {
                        plan_id: candidate.plan_id.clone(),
                        vm_id: candidate.vm_id.clone(),
                        expected_entry_generation: candidate.entry_generation,
                        expected_plan_generation: candidate.plan_generation,
                        actor: Some("reconcile".to_string()),
                    },
                    Some(&audit_row),
                )
                .await;
            match outcome {
                Ok(outcome) => {
                    if outcome.mutated {
                        report.converged_entries += 1;
                        tracing::info!(
                            node_id = %candidate.node_id,
                            plan_id = %candidate.plan_id,
                            vm_id = %candidate.vm_id,
                            migration_id = ?candidate.migration_id,
                            destination = ?candidate.destination_node_id,
                            refusal_code = ?outcome.entry.refusal_code,
                            generation = outcome.entry.generation,
                            state = %outcome.entry.state,
                            "node re-home entry converged"
                        );
                    }
                    return Ok(());
                }
                Err(StoreError::StaleVersion { .. }) if attempt < 3 => {
                    if let Some(entry) =
                        repo.get_entry(&candidate.plan_id, &candidate.vm_id).await?
                    {
                        if !matches!(entry.state.as_str(), "Migrating" | "NeedsAttention") {
                            return Ok(());
                        }
                        let Some(plan) = repo.get_plan(&candidate.plan_id).await? else {
                            return Ok(());
                        };
                        current = NodeRehomeConvergenceCandidate {
                            plan_generation: plan.generation,
                            entry_generation: entry.generation,
                            entry_state: entry.state.clone(),
                            ..candidate.clone()
                        };
                        continue;
                    }
                    return Ok(());
                }
                Err(StoreError::StaleVersion { .. }) => {
                    report.errors += 1;
                    return Ok(());
                }
                Err(StoreError::Conflict { reason, .. }) => {
                    tracing::warn!(
                        plan_id = %candidate.plan_id,
                        vm_id = %candidate.vm_id,
                        error = %reason,
                        "node re-home convergence refused by current state"
                    );
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    async fn reconcile_preflighting_entry(
        &self,
        repo: &NodeRehomeRepository,
        migrations: &MigrationRepository,
        candidate: &NodeRehomeConvergenceCandidate,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let Some(entry) = repo.get_entry(&candidate.plan_id, &candidate.vm_id).await? else {
            return Ok(());
        };
        if entry.state != "Preflighting" {
            return Ok(());
        }
        let op_id_owned = deterministic_migration_operation_id(
            &candidate.plan_id,
            &candidate.vm_id,
            entry.generation,
        );
        let op_id = op_id_owned.as_str();
        let migration_id = format!("mig-{op_id}");
        let migration = migrations.get(&migration_id).await?;
        let Some(migration) = migration else {
            // Crash before admission journaled anything: never leave an orphan
            // Preflighting reservation. Block it deterministically so the plan
            // can be inspected/resolved.
            let audit_row = rehome_audit(
                "node_rehome.preflight_interrupted",
                &candidate.plan_id,
                Some(op_id),
                Some(serde_json::json!({
                    "node_id": candidate.node_id,
                    "plan_id": candidate.plan_id,
                    "operation_id": op_id,
                    "vm_id": candidate.vm_id,
                    "refusal_code": "MIGRATION_PRECONDITION_FAILED",
                    "generation": entry.generation,
                })),
                AUDIT_OUTCOME_FAILED,
            );
            match repo
                .block_entry(
                    &BlockNodeRehomeEntryInput {
                        plan_id: candidate.plan_id.clone(),
                        vm_id: candidate.vm_id.clone(),
                        expected_generation: entry.generation,
                        refusal_code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        refusal_reason: "re-home preflight reservation was interrupted before \
                                          Core migration admission; failing closed"
                            .to_string(),
                        actor: Some("reconcile".to_string()),
                    },
                    Some(&audit_row),
                )
                .await
            {
                Ok(row) => {
                    report.blocked_entries += 1;
                    tracing::warn!(
                        node_id = %candidate.node_id,
                        plan_id = %candidate.plan_id,
                        vm_id = %candidate.vm_id,
                        operation_id = %op_id,
                        generation = row.generation,
                        "blocked interrupted re-home preflight reservation"
                    );
                }
                Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {}
                Err(error) => return Err(error.into()),
            }
            return Ok(());
        };

        if migration.vm_id != candidate.vm_id
            || migration.source_node_id != candidate.node_id
            || migration.operation_id != op_id
        {
            self.park_bind_failure(
                repo,
                &candidate.plan_id,
                &entry,
                op_id,
                &migration_id,
                "MIGRATION_BIND_FAILED",
                "persisted Core migration identity does not match the re-home entry",
                report,
            )
            .await?;
            return Ok(());
        }
        if matches!(
            migration.phase.as_str(),
            "Completed" | "Failed" | "RolledBack" | "NeedsAttention"
        ) {
            self.park_bind_failure(
                repo,
                &candidate.plan_id,
                &entry,
                op_id,
                &migration_id,
                "MIGRATION_POST_SEND_AMBIGUOUS",
                "Core migration reached a terminal state before the re-home entry bound its \
                 fences; explicit operator inspection is required",
                report,
            )
            .await?;
            return Ok(());
        }
        match self
            .bind_entry_to_migration(
                repo,
                &candidate.plan_id,
                &candidate.vm_id,
                &entry,
                &migration,
            )
            .await
        {
            Ok(_) => {
                report.reconciled_bindings += 1;
                tracing::info!(
                    node_id = %candidate.node_id,
                    plan_id = %candidate.plan_id,
                    vm_id = %candidate.vm_id,
                    migration_id = %migration_id,
                    operation_id = %op_id,
                    destination = %migration.destination_node_id,
                    generation = entry.generation,
                    "reconciled unbound re-home Core migration"
                );
            }
            Err(StoreError::StaleVersion { .. }) => {}
            Err(error @ (StoreError::Conflict { .. } | StoreError::NotFound { .. }))
                if matches!(
                    repo.get_entry(&candidate.plan_id, &candidate.vm_id).await?,
                    Some(current)
                        if current.migration_id.as_deref() == Some(migration_id.as_str())
                            && matches!(
                                current.state.as_str(),
                                "Migrating" | "NeedsAttention" | "Completed"
                            )
                ) =>
            {
                let _ = error;
                // A concurrent reconciler/tick already bound this exact
                // migration. Never cancel a bound attempt.
                return Ok(());
            }
            Err(StoreError::Conflict { reason, .. }) => {
                self.cancel_unbound_migration_if_safe(repo, &migration_id)
                    .await?;
                if let Some(current) = repo.get_entry(&candidate.plan_id, &candidate.vm_id).await? {
                    if current.state == "Preflighting" {
                        self.park_bind_failure(
                            repo,
                            &candidate.plan_id,
                            &current,
                            op_id,
                            &migration_id,
                            "MIGRATION_BIND_FAILED",
                            &format!("cannot bind admitted Core migration: {reason}"),
                            report,
                        )
                        .await?;
                    }
                }
            }
            Err(StoreError::NotFound { entity, id }) => {
                self.cancel_unbound_migration_if_safe(repo, &migration_id)
                    .await?;
                if let Some(current) = repo.get_entry(&candidate.plan_id, &candidate.vm_id).await? {
                    if current.state == "Preflighting" {
                        self.park_bind_failure(
                            repo,
                            &candidate.plan_id,
                            &current,
                            op_id,
                            &migration_id,
                            "MIGRATION_BIND_FAILED",
                            &format!("cannot bind admitted Core migration: missing {entity} {id}"),
                            report,
                        )
                        .await?;
                    }
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// Request cancellation of an admitted but unbound Core migration only.
    /// Bound `Migrating`/`NeedsAttention`/`Completed` attempts are never
    /// cancelled here; P7-5 cancel semantics handle pre-/post-send boundaries.
    async fn cancel_unbound_migration_if_safe(
        &self,
        repo: &NodeRehomeRepository,
        migration_id: &str,
    ) -> Result<(), ControlPlaneServiceError> {
        let bound: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM node_rehome_plan_entries \
             WHERE migration_id = ? AND state IN ('Migrating', 'NeedsAttention', 'Completed') \
             LIMIT 1",
        )
        .bind(migration_id)
        .fetch_optional(repo.pool())
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to check whether migration {migration_id} is bound before cancel: {e}"
            ))
        })?;
        if bound.is_some() {
            return Ok(());
        }
        if let Err(error) =
            crate::migration::request_migration_cancel(repo.pool(), migration_id).await
        {
            tracing::warn!(
                migration_id = %migration_id,
                error = %error,
                "failed to request cancellation of unbound re-home Core migration"
            );
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn park_bind_failure(
        &self,
        repo: &NodeRehomeRepository,
        plan_id: &str,
        entry: &NodeRehomePlanEntryRow,
        op_id: &str,
        migration_id: &str,
        code: &str,
        reason: &str,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let Some(plan) = repo.get_plan(plan_id).await? else {
            return Ok(());
        };
        let audit_row = rehome_audit(
            "node_rehome.entry_needs_attention",
            plan_id,
            Some(op_id),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan_id,
                "operation_id": op_id,
                "vm_id": entry.vm_id,
                "migration_id": migration_id,
                "destination_node_id": entry.destination_node_id,
                "refusal_code": code,
                "generation": entry.generation,
            })),
            AUDIT_OUTCOME_FAILED,
        );
        match repo
            .mark_entry_needs_attention(
                &MarkNodeRehomeEntryNeedsAttentionInput {
                    plan_id: plan_id.to_string(),
                    vm_id: entry.vm_id.clone(),
                    expected_entry_generation: entry.generation,
                    expected_plan_generation: plan.generation,
                    refusal_code: Some(code.to_string()),
                    refusal_reason: reason.to_string(),
                    actor: Some("reconcile".to_string()),
                },
                Some(&audit_row),
            )
            .await
        {
            Ok(outcome) => {
                report.errors += 1;
                tracing::warn!(
                    node_id = %plan.node_id,
                    plan_id = %plan_id,
                    vm_id = %entry.vm_id,
                    migration_id = %migration_id,
                    destination = ?entry.destination_node_id,
                    refusal_code = code,
                    generation = outcome.entry.generation,
                    "re-home binding failed; entry parked NeedsAttention"
                );
            }
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn bind_entry_to_migration(
        &self,
        repo: &NodeRehomeRepository,
        plan_id: &str,
        vm_id: &str,
        entry: &NodeRehomePlanEntryRow,
        migration: &MigrationRecord,
    ) -> Result<NodeRehomePlanEntryRow, StoreError> {
        let placement_generation = migration.core_placement_generation.unwrap_or(0);
        let source_expected = migration.source_expected_vm_version.unwrap_or(0);
        let destination_expected = migration.destination_expected_vm_version.unwrap_or(0);
        let handoff_epoch = migration.core_handoff_epoch.unwrap_or(0);
        let audit_row = rehome_audit(
            "node_rehome.bind_migration",
            plan_id,
            Some(&migration.operation_id),
            Some(serde_json::json!({
                "plan_id": plan_id,
                "vm_id": vm_id,
                "operation_id": migration.operation_id,
                "migration_id": migration.migration_id,
                "destination_node_id": migration.destination_node_id,
                "generation": entry.generation,
                "placement_generation": placement_generation,
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        repo.bind_entry_migration(
            &BindNodeRehomeMigrationInput {
                plan_id: plan_id.to_string(),
                vm_id: vm_id.to_string(),
                expected_generation: entry.generation,
                destination_node_id: migration.destination_node_id.clone(),
                migration_id: migration.migration_id.clone(),
                operation_id: migration.operation_id.clone(),
                placement_generation,
                source_expected_vm_version: source_expected,
                destination_expected_vm_version: destination_expected,
                handoff_epoch,
                preflight_report_json: migration.preflight_report_json.clone(),
                actor: Some("reconcile".to_string()),
            },
            Some(&audit_row),
        )
        .await
    }

    async fn drive_entry(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        entry: &NodeRehomePlanEntryRow,
        now_ms: i64,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let started = repo
            .start_entry_preflight(
                &StartNodeRehomeEntryPreflightInput {
                    plan_id: plan.plan_id.clone(),
                    vm_id: entry.vm_id.clone(),
                    expected_generation: entry.generation,
                    actor: Some("reconcile".to_string()),
                },
                Some(&rehome_audit(
                    "node_rehome.preflight_started",
                    &plan.plan_id,
                    plan.operation_id.as_deref(),
                    Some(serde_json::json!({
                        "node_id": plan.node_id,
                        "plan_id": plan.plan_id,
                        "vm_id": entry.vm_id,
                        "generation": entry.generation,
                        "target_node_id": plan.target_node_id,
                    })),
                    AUDIT_OUTCOME_SUCCESS,
                )),
            )
            .await;
        let preflighting = match started {
            Ok(row) => row,
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        report.driven_entries += 1;

        let decision = preflight::evaluate_rehome_preflight(
            &self.lifecycle.rehome_pool(),
            self.lifecycle.rehome_migration_network_cidr(),
            &preflight::RehomePreflightInput {
                vm_id: entry.vm_id.clone(),
                source_node_id: plan.node_id.clone(),
                explicit_target_node_id: plan.target_node_id.clone(),
                now_ms,
            },
        )
        .await;
        let decision = match decision {
            Ok(decision) => decision,
            Err(error) => {
                let (code, reason) = match error {
                    chv_errors::ChvError::Precondition { code, reason } => (code, reason),
                    other => (
                        "MIGRATION_PRECONDITION_FAILED".to_string(),
                        other.to_string(),
                    ),
                };
                self.block_preflighting(repo, plan, &preflighting, &code, &reason, report)
                    .await?;
                return Ok(());
            }
        };
        if !decision.eligible {
            let code = decision
                .refusal_code
                .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string());
            let reason = decision
                .refusal_message
                .unwrap_or_else(|| "strict re-home preflight refused this VM".to_string());
            self.block_preflighting(repo, plan, &preflighting, &code, &reason, report)
                .await?;
            return Ok(());
        }
        let Some(destination_node_id) = decision.destination_node_id else {
            self.block_preflighting(
                repo,
                plan,
                &preflighting,
                "PLACEMENT_UNSATISFIABLE",
                "strict re-home preflight returned no destination",
                report,
            )
            .await?;
            return Ok(());
        };

        // Re-validate the plan/entry reservation immediately before admission:
        // a concurrent cancel/park must never journal a migration for a
        // cancelled or superseded entry.
        let Some(plan_now) = repo.get_plan(&plan.plan_id).await? else {
            return Ok(());
        };
        let Some(entry_now) = repo.get_entry(&plan.plan_id, &entry.vm_id).await? else {
            return Ok(());
        };
        if entry_now.state != "Preflighting" || entry_now.generation != preflighting.generation {
            return Ok(());
        }
        let plan_state = plan_now.state_enum()?;
        if plan_state != NodeRehomePlanState::Active {
            if plan_state.is_terminal() {
                // cancel_plan atomically cancels Preflighting entries; a
                // terminal plan must never admit a new migration.
                return Ok(());
            }
            self.block_preflighting(
                repo,
                &plan_now,
                &entry_now,
                "DRAIN_BLOCKED",
                "re-home plan is no longer Active; explicit operator resume is required",
                report,
            )
            .await?;
            return Ok(());
        }

        let token = admission_token(&plan.plan_id, &entry.vm_id, preflighting.generation);
        let operation_id = deterministic_migration_operation_id(
            &plan.plan_id,
            &entry.vm_id,
            preflighting.generation,
        );
        let expected_migration_id = format!("mig-{operation_id}");
        let pool = self.lifecycle.rehome_pool();
        let migrations = MigrationRepository::new(pool.clone());
        let correlation = format!(
            "source={}:dest={}:mode=shared_storage_memory",
            plan.node_id, destination_node_id
        );
        let admission_meta = proto::RequestMeta {
            operation_id: token,
            requested_by: plan.requested_by.clone().unwrap_or_default(),
            target_node_id: String::new(),
            desired_state_version: DESIRED_GENERATION_AUTO.to_string(),
            request_unix_ms: now_ms,
        };
        let admission_audit = rehome_audit(
            "node_rehome.migration_admitted",
            &plan.plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "operation_id": operation_id.as_str(),
                "vm_id": entry.vm_id,
                "destination_node_id": destination_node_id,
                "generation": preflighting.generation,
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let committed = AtomicBool::new(false);
        let adopted_admission = AdoptedAudit::new(&admission_audit, &committed);
        let node_id = NodeId::new(plan.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid plan source node id: {e}"))
        })?;
        let vm_id = ResourceId::new(entry.vm_id.clone()).map_err(|e| {
            ControlPlaneServiceError::InvalidArgument(format!("invalid vm_id: {e}"))
        })?;
        let outcome = match self
            .lifecycle
            .admit_rehome_core_migration(
                &admission_meta,
                node_id,
                &vm_id,
                &plan.node_id,
                &destination_node_id,
                operation_id.clone(),
                correlation,
                Some(&adopted_admission),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let (code, reason) = match &error {
                    ControlPlaneServiceError::ClusterApi { code, message, .. } => {
                        (code.clone(), message.clone())
                    }
                    other => (
                        "MIGRATION_PRECONDITION_FAILED".to_string(),
                        other.to_string(),
                    ),
                };
                // The admission transaction is atomic, but re-check the
                // deterministic migration id before failing closed so an
                // ambiguous post-commit error reconciles/binds the persisted
                // migration instead of leaving it orphaned or blocking a
                // journaled attempt.
                let persisted = migrations.get(&expected_migration_id).await?;
                if let Some(migration) = persisted.filter(|migration| {
                    migration.vm_id == entry.vm_id
                        && migration.source_node_id == plan.node_id
                        && migration.operation_id == operation_id.as_str()
                }) {
                    let candidate = NodeRehomeConvergenceCandidate {
                        plan_id: plan.plan_id.clone(),
                        node_id: plan.node_id.clone(),
                        plan_state: plan.state.clone(),
                        plan_generation: plan.generation,
                        vm_id: entry.vm_id.clone(),
                        entry_state: preflighting.state.clone(),
                        entry_generation: preflighting.generation,
                        migration_id: Some(migration.migration_id.clone()),
                        destination_node_id: Some(migration.destination_node_id.clone()),
                        entry_updated_at: preflighting.updated_at.clone(),
                    };
                    self.reconcile_preflighting_entry(repo, &migrations, &candidate, report)
                        .await?;
                    return Ok(());
                }
                self.block_preflighting(repo, plan, &preflighting, &code, &reason, report)
                    .await?;
                return Ok(());
            }
        };

        let migration = match migrations.get(&outcome.migration_id).await? {
            Some(row) => row,
            None => {
                self.cancel_unbound_migration_if_safe(repo, &outcome.migration_id)
                    .await?;
                self.park_bind_failure(
                    repo,
                    &plan.plan_id,
                    &preflighting,
                    outcome.operation_id.as_str(),
                    &outcome.migration_id,
                    "MIGRATION_BIND_FAILED",
                    "admitted Core migration row disappeared before binding",
                    report,
                )
                .await?;
                return Ok(());
            }
        };
        match self
            .bind_entry_to_migration(repo, &plan.plan_id, &entry.vm_id, &preflighting, &migration)
            .await
        {
            Ok(bound) => {
                tracing::info!(
                    node_id = %plan.node_id,
                    plan_id = %plan.plan_id,
                    operation_id = %bound.operation_id.as_deref().unwrap_or(""),
                    vm_id = %entry.vm_id,
                    migration_id = %outcome.migration_id,
                    destination = %outcome.destination_node_id,
                    generation = bound.generation,
                    "re-home Core migration admitted and bound"
                );
            }
            Err(error) => {
                let current = repo.get_entry(&plan.plan_id, &entry.vm_id).await?;
                let already_bound_same = current.as_ref().is_some_and(|current| {
                    current.migration_id.as_deref() == Some(outcome.migration_id.as_str())
                        && matches!(
                            current.state.as_str(),
                            "Migrating" | "NeedsAttention" | "Completed"
                        )
                });
                if !already_bound_same {
                    self.cancel_unbound_migration_if_safe(repo, &outcome.migration_id)
                        .await?;
                }
                if let Some(current) = current {
                    if current.state == "Preflighting" {
                        if let Some(plan_now) = repo.get_plan(&plan.plan_id).await? {
                            if plan_now.state_enum()?.is_terminal() {
                                // cancel_plan atomically cancels Preflighting
                                // entries; do not leave NeedsAttention under a
                                // terminal plan if a racing edge is observed.
                                let audit_row = rehome_audit(
                                    "node_rehome.entry_cancelled",
                                    &plan.plan_id,
                                    Some(outcome.operation_id.as_str()),
                                    Some(serde_json::json!({
                                        "node_id": plan.node_id,
                                        "plan_id": plan.plan_id,
                                        "vm_id": entry.vm_id,
                                        "migration_id": outcome.migration_id,
                                        "destination_node_id": outcome.destination_node_id,
                                        "refusal_code": "MIGRATION_BIND_FAILED",
                                        "generation": current.generation,
                                    })),
                                    AUDIT_OUTCOME_FAILED,
                                );
                                let _ = repo
                                    .cancel_entry(
                                        &CancelNodeRehomeEntryInput {
                                            plan_id: plan.plan_id.clone(),
                                            vm_id: entry.vm_id.clone(),
                                            expected_generation: current.generation,
                                            reason: format!(
                                                "plan reached {} before migration binding: {error}",
                                                plan_now.state
                                            ),
                                            actor: Some("reconcile".to_string()),
                                        },
                                        Some(&audit_row),
                                    )
                                    .await;
                            } else {
                                self.park_bind_failure(
                                    repo,
                                    &plan.plan_id,
                                    &current,
                                    outcome.operation_id.as_str(),
                                    &outcome.migration_id,
                                    "MIGRATION_BIND_FAILED",
                                    &format!("Core migration bind failed: {error}"),
                                    report,
                                )
                                .await?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn block_preflighting(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        entry: &NodeRehomePlanEntryRow,
        code: &str,
        reason: &str,
        report: &mut NodeRehomeTickReport,
    ) -> Result<(), ControlPlaneServiceError> {
        let audit_row = rehome_audit(
            "node_rehome.preflight_blocked",
            &plan.plan_id,
            plan.operation_id.as_deref(),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "vm_id": entry.vm_id,
                "destination_node_id": entry.destination_node_id,
                "refusal_code": code,
                "generation": entry.generation,
            })),
            AUDIT_OUTCOME_FAILED,
        );
        match repo
            .block_entry(
                &BlockNodeRehomeEntryInput {
                    plan_id: plan.plan_id.clone(),
                    vm_id: entry.vm_id.clone(),
                    expected_generation: entry.generation,
                    refusal_code: code.to_string(),
                    refusal_reason: reason.to_string(),
                    actor: Some("reconcile".to_string()),
                },
                Some(&audit_row),
            )
            .await
        {
            Ok(row) => {
                report.blocked_entries += 1;
                tracing::info!(
                    node_id = %plan.node_id,
                    plan_id = %plan.plan_id,
                    vm_id = %entry.vm_id,
                    destination = ?entry.destination_node_id,
                    refusal_code = code,
                    generation = row.generation,
                    "re-home preflight refused entry; VM left running"
                );
            }
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    async fn try_complete_plan(
        &self,
        repo: &NodeRehomeRepository,
        plan: &NodeRehomePlanRow,
        entries: &[NodeRehomePlanEntryRow],
    ) -> Result<bool, ControlPlaneServiceError> {
        let node_id = NodeId::new(plan.node_id.clone()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid plan node id: {e}"))
        })?;
        let lifecycle_row = self
            .lifecycle
            .rehome_node_repo()
            .get_node_lifecycle(&node_id)
            .await?;
        if lifecycle_row.is_removed()
            || !lifecycle_row.desired_state.eq_ignore_ascii_case("Draining")
        {
            return Ok(false);
        }
        let workloads = self
            .lifecycle
            .rehome_node_repo()
            .list_node_workloads(&node_id)
            .await?;
        let may_run = workloads
            .iter()
            .filter(|row| LifecycleServiceImplementation::workload_may_run(row))
            .count();
        if may_run != 0 {
            return Ok(false);
        }
        let observed_at_ms = chv_common::now_unix_ms();
        let evidence = serde_json::json!({
            "schema": "node_rehome_node_empty_proof_v1",
            "node_id": plan.node_id,
            "plan_id": plan.plan_id,
            "observed_at_ms": observed_at_ms,
            "desired_state": lifecycle_row.desired_state,
            "may_run_workloads": may_run,
            "entries": entries.iter().map(|entry| serde_json::json!({
                "vm_id": entry.vm_id,
                "state": entry.state,
                "destination_node_id": entry.destination_node_id,
                "migration_id": entry.migration_id,
            })).collect::<Vec<_>>(),
        });
        let evidence_json = serde_json::to_string(&evidence).map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to serialize node-empty proof evidence: {e}"
            ))
        })?;
        let expected_state = plan.state_enum()?;
        let audit_row = rehome_audit(
            "node_rehome.plan_completed",
            &plan.plan_id,
            plan.operation_id.as_deref(),
            Some(serde_json::json!({
                "node_id": plan.node_id,
                "plan_id": plan.plan_id,
                "generation": plan.generation,
                "observed_at_ms": observed_at_ms,
                "may_run_workloads": may_run,
                "result": "completed",
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        match repo
            .complete_plan(
                &CompleteNodeRehomePlanInput {
                    plan_id: plan.plan_id.clone(),
                    expected_state,
                    expected_generation: plan.generation,
                    proof: NodeEmptyProofInput {
                        observed_at_ms,
                        evidence_json,
                    },
                    actor: Some("reconcile".to_string()),
                },
                Some(&audit_row),
            )
            .await
        {
            Ok(_) => {
                let duration_secs = elapsed_plan_seconds(plan);
                metrics::histogram!(
                    "chv_cluster_drain_duration_seconds",
                    "result" => "success"
                )
                .record(duration_secs);
                tracing::info!(
                    node_id = %plan.node_id,
                    plan_id = %plan.plan_id,
                    operation_id = %plan.operation_id.as_deref().unwrap_or(""),
                    generation = plan.generation,
                    observed_at_ms,
                    "node re-home plan completed with fresh node-empty proof"
                );
                Ok(true)
            }
            Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

/// Core-managed `DrainNode` path. Legacy/missing authority never reaches this.
pub(crate) async fn handle_core_managed_drain(
    lifecycle: &LifecycleServiceImplementation,
    meta: &proto::RequestMeta,
    node_id: &NodeId,
    lifecycle_row: &chv_controlplane_store::NodeLifecycleRow,
    allow_workload_stop: bool,
    audit: Option<&AdoptedAudit<'_>>,
) -> Result<proto::AckResponse, ControlPlaneServiceError> {
    let now_ms = LifecycleServiceImplementation::now_ms();
    let target_node_id = {
        let trimmed = meta.target_node_id.trim();
        if trimmed.is_empty() || trimmed == node_id.as_str() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let pool = lifecycle.rehome_pool();
    let repo = NodeRehomeRepository::new(pool.clone());
    let node_repo = lifecycle.rehome_node_repo();
    let already_draining = lifecycle_row.desired_state.eq_ignore_ascii_case("Draining");

    let workloads = node_repo.list_node_workloads(node_id).await?;
    let may_run: Vec<chv_controlplane_store::NodeWorkloadRow> = workloads
        .into_iter()
        .filter(LifecycleServiceImplementation::workload_may_run)
        .collect();

    let existing_plan = repo.find_unresolved_plan_for_node(node_id.as_str()).await?;
    let (plan, operation_id, fresh_generation) = if let Some(plan) = existing_plan {
        if plan.target_node_id != target_node_id || plan.allow_workload_stop != allow_workload_stop
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} already has an unresolved re-home plan {} with a different immutable \
                 drain context (target {:?}, allow_workload_stop {})",
                node_id, plan.plan_id, plan.target_node_id, plan.allow_workload_stop
            )));
        }
        let Some(op_id) = plan.operation_id.as_deref() else {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} has no linked drain operation; refusing \
                 to synthesize an operation identity",
                node_id, plan.plan_id
            )));
        };
        let operation_id = OperationId::new(op_id.to_string()).map_err(|e| {
            ControlPlaneServiceError::Internal(format!("invalid plan operation_id: {e}"))
        })?;
        let linked: Option<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT operation_type, resource_kind, resource_id, correlation_id \
             FROM operations WHERE operation_id = ?",
        )
        .bind(op_id)
        .fetch_optional(&pool)
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read re-home drain operation linkage: {e}"
            ))
        })?;
        let Some((operation_type, resource_kind, resource_id, correlation_id)) = linked else {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} references missing drain operation {}",
                node_id, plan.plan_id, op_id
            )));
        };
        if operation_type != "DrainNode"
            || resource_kind != "node"
            || resource_id.as_deref() != Some(node_id.as_str())
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} operation {} is not a DrainNode operation \
                 for this node",
                node_id, plan.plan_id, op_id
            )));
        }
        let caller_operation_id = meta.operation_id.trim();
        if !caller_operation_id.is_empty() && correlation_id.as_deref() != Some(caller_operation_id)
        {
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} unresolved re-home plan {} is linked to a different drain request \
                 operation",
                node_id, plan.plan_id
            )));
        }
        (plan, operation_id, None)
    } else {
        let resource_id = LifecycleServiceImplementation::resource_id_from_node_id(node_id)?;
        let (operation_id, generation, _created) = lifecycle
            .create_operation_and_emit_node_control(
                "DrainNode",
                node_id.clone(),
                ResourceKind::Node,
                Some(resource_id),
                meta,
                Some(format!(
                    "node-rehome:target={}:allow_workload_stop={}",
                    target_node_id.as_deref().unwrap_or(""),
                    allow_workload_stop
                )),
            )
            .await?;
        let plan_id = deterministic_plan_id(
            node_id.as_str(),
            operation_id.as_str(),
            target_node_id.as_deref(),
            allow_workload_stop,
            generation.get(),
        );
        let plan_audit = rehome_audit(
            "node_rehome.plan_requested",
            &plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": node_id.as_str(),
                "plan_id": plan_id,
                "operation_id": operation_id.as_str(),
                "target_node_id": target_node_id,
                "allow_workload_stop": allow_workload_stop,
                "generation": generation.get(),
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let outcome = match repo
            .create_or_reuse_plan(
                &CreateNodeRehomePlanInput {
                    plan_id: plan_id.clone(),
                    node_id: node_id.as_str().to_string(),
                    target_node_id: target_node_id.clone(),
                    allow_workload_stop,
                    requested_by: LifecycleServiceImplementation::normalize_requested_by(meta),
                    reason: meta
                        .target_node_id
                        .trim()
                        .is_empty()
                        .then(|| "operator drain".to_string()),
                    operation_id: Some(operation_id.as_str().to_string()),
                },
                Some(&plan_audit),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let message = error.to_string();
                let fail_result = lifecycle
                    .fail_rehome_node_control_operation(&operation_id, "DRAIN_BLOCKED", &message)
                    .await;
                match fail_result {
                    Ok(()) => return Err(error.into()),
                    Err(node_error) => return Err(node_error),
                }
            }
        };
        if outcome.plan.state_enum()?.is_terminal() {
            if outcome.reused {
                let status: Option<String> =
                    sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                        .bind(operation_id.as_str())
                        .fetch_optional(&pool)
                        .await
                        .map_err(|e| {
                            ControlPlaneServiceError::Internal(format!(
                                "failed to read terminal re-home drain operation status: {e}"
                            ))
                        })?;
                if status.as_deref() == Some("Succeeded") {
                    return Ok(LifecycleServiceImplementation::ok_ack(
                        &operation_id,
                        "drain node already completed",
                    ));
                }
            }
            return Err(ControlPlaneServiceError::Conflict(format!(
                "node {} already has terminal re-home plan {} for this drain request context",
                node_id, outcome.plan.plan_id
            )));
        }
        (outcome.plan, operation_id, Some(generation))
    };

    // Set drain intent/Draining immediately; preserve node tuning because
    // set_drain_intent only patches drain fields. Persist the intent/audit but
    // do not terminalize the new operation until per-VM processing succeeds.
    if let Some(desired_generation) = fresh_generation {
        let local_audit_row = rehome_audit(
            "node_rehome.drain_started",
            &plan.plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": node_id.as_str(),
                "plan_id": plan.plan_id,
                "operation_id": operation_id.as_str(),
                "target_node_id": plan.target_node_id,
                "allow_workload_stop": allow_workload_stop,
                "generation": desired_generation.get(),
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let local_committed = AtomicBool::new(false);
        let local_adopted = AdoptedAudit::new(&local_audit_row, &local_committed);
        let effective_audit = match audit {
            Some(audit) => audit,
            None => &local_adopted,
        };
        let audit_insert = effective_audit.insert();
        lifecycle
            .persist_node_control_intent_adopted(&operation_id, Some(effective_audit), || async {
                node_repo
                    .set_drain_intent(
                        &NodeDrainIntentInput {
                            node_id: node_id.clone(),
                            desired_generation,
                            allow_workload_stop: Some(allow_workload_stop),
                            requested_by: LifecycleServiceImplementation::normalize_requested_by(
                                meta,
                            ),
                            updated_by: None,
                            requested_unix_ms: now_ms,
                        },
                        Some(audit_insert),
                    )
                    .await
            })
            .await?;
    } else if !already_draining {
        let existing_gen: Option<i64> = sqlx::query_scalar(
            "SELECT desired_generation FROM node_desired_state WHERE node_id = ?",
        )
        .bind(node_id.as_str())
        .fetch_optional(&pool)
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to read node desired generation for re-home drain: {e}"
            ))
        })?;
        let next_gen = Generation::new(existing_gen.unwrap_or(0).saturating_add(1).max(1) as u64);
        let drain_audit_row = rehome_audit(
            "node_rehome.drain_started",
            &plan.plan_id,
            Some(operation_id.as_str()),
            Some(serde_json::json!({
                "node_id": node_id.as_str(),
                "plan_id": plan.plan_id,
                "operation_id": operation_id.as_str(),
                "allow_workload_stop": allow_workload_stop,
                "generation": next_gen.get(),
            })),
            AUDIT_OUTCOME_SUCCESS,
        );
        let local_committed = AtomicBool::new(false);
        let local_adopted = AdoptedAudit::new(&drain_audit_row, &local_committed);
        let effective_audit = match audit {
            Some(audit) => audit,
            None => &local_adopted,
        };
        let audit_insert = effective_audit.insert();
        lifecycle
            .persist_node_control_intent_adopted(&operation_id, Some(effective_audit), || async {
                node_repo
                    .set_drain_intent(
                        &NodeDrainIntentInput {
                            node_id: node_id.clone(),
                            desired_generation: next_gen,
                            allow_workload_stop: Some(allow_workload_stop),
                            requested_by: LifecycleServiceImplementation::normalize_requested_by(
                                meta,
                            ),
                            updated_by: None,
                            requested_unix_ms: now_ms,
                        },
                        Some(audit_insert),
                    )
                    .await
            })
            .await?;
    }

    let mut refusals: Vec<String> = Vec::new();
    for workload in &may_run {
        let vm_id = workload.vm_id.clone();
        let entry = match repo.get_entry(&plan.plan_id, &vm_id).await? {
            Some(existing) => existing,
            None => {
                let add_audit = rehome_audit(
                    "node_rehome.entry_added",
                    &plan.plan_id,
                    Some(operation_id.as_str()),
                    Some(serde_json::json!({
                        "node_id": node_id.as_str(),
                        "plan_id": plan.plan_id,
                        "operation_id": operation_id.as_str(),
                        "vm_id": vm_id,
                        "target_node_id": plan.target_node_id,
                        "generation": 1,
                    })),
                    AUDIT_OUTCOME_SUCCESS,
                );
                repo.add_entry(
                    &AddNodeRehomePlanEntryInput {
                        plan_id: plan.plan_id.clone(),
                        vm_id: vm_id.clone(),
                        requested_by: LifecycleServiceImplementation::normalize_requested_by(meta),
                    },
                    Some(&add_audit),
                )
                .await?
                .entry
            }
        };

        let state = entry.state_enum()?;
        let has_active_migration: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM migrations WHERE vm_id = ? \
             AND phase NOT IN ('Completed', 'Failed', 'RolledBack', 'NeedsAttention') LIMIT 1",
        )
        .bind(&vm_id)
        .fetch_optional(&pool)
        .await
        .map_err(|e| {
            ControlPlaneServiceError::Internal(format!(
                "failed to check active migrations for re-home VM {vm_id}: {e}"
            ))
        })?;
        match state {
            NodeRehomeEntryState::Migrating
            | NodeRehomeEntryState::NeedsAttention
            | NodeRehomeEntryState::Completed
            | NodeRehomeEntryState::Preflighting => {
                // Never stop an implicit migration target or post-send
                // ambiguous VM.
                continue;
            }
            NodeRehomeEntryState::Pending => {
                let decision = preflight::evaluate_rehome_preflight(
                    &pool,
                    lifecycle.rehome_migration_network_cidr(),
                    &preflight::RehomePreflightInput {
                        vm_id: vm_id.clone(),
                        source_node_id: node_id.as_str().to_string(),
                        explicit_target_node_id: plan.target_node_id.clone(),
                        now_ms,
                    },
                )
                .await;
                let refusal = match decision {
                    Ok(decision) if decision.eligible => None,
                    Ok(decision) => Some((
                        decision
                            .refusal_code
                            .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string()),
                        decision.refusal_message.unwrap_or_else(|| {
                            "strict re-home preflight refused this VM".to_string()
                        }),
                    )),
                    Err(error) => Some(match error {
                        chv_errors::ChvError::Precondition { code, reason } => (code, reason),
                        other => (
                            "MIGRATION_PRECONDITION_FAILED".to_string(),
                            other.to_string(),
                        ),
                    }),
                };
                if let Some((code, reason)) = refusal {
                    let blocked =
                        self_start_and_block_entry(&repo, &plan, &entry, &code, &reason).await?;
                    if !matches!(blocked.state.as_str(), "Blocked" | "Pending") {
                        // The entry raced into Preflighting/Migrating/Completed/
                        // NeedsAttention (or another terminal state); do not
                        // report a refusal/stop for state this drain no longer
                        // owns. A Pending entry that could not be started (for
                        // example because another entry is in flight) still
                        // counts as a refusal so a no-stop drain never falsely
                        // reports success.
                        continue;
                    }
                    refusals.push(format!("{vm_id}: {code}: {reason}"));
                    if allow_workload_stop && has_active_migration.is_none() {
                        if let Err(error) = lifecycle
                            .journal_workload_stop(
                                node_id,
                                &vm_id,
                                false,
                                meta,
                                Some(&operation_id),
                            )
                            .await
                        {
                            let message =
                                format!("failed to journal StopVm for drain of {vm_id}: {error}");
                            lifecycle
                                .fail_all_retryable_node_control_operations(
                                    "DrainNode",
                                    node_id,
                                    "DRAIN_BLOCKED",
                                    &message,
                                )
                                .await?;
                            return Err(LifecycleServiceImplementation::cluster_refusal(
                                409,
                                "DRAIN_BLOCKED",
                                message,
                            ));
                        }
                    }
                    tracing::info!(
                        node_id = %node_id,
                        plan_id = %plan.plan_id,
                        operation_id = %operation_id,
                        vm_id = %vm_id,
                        destination = ?plan.target_node_id,
                        refusal_code = %code,
                        generation = blocked.generation,
                        entry_state = %blocked.state,
                        "node re-home drain left refused VM running"
                    );
                }
            }
            NodeRehomeEntryState::Blocked => {
                let code = entry
                    .refusal_code
                    .clone()
                    .unwrap_or_else(|| "MIGRATION_PRECONDITION_FAILED".to_string());
                let reason = entry
                    .refusal_reason
                    .clone()
                    .unwrap_or_else(|| "VM is blocked in the re-home plan".to_string());
                refusals.push(format!("{vm_id}: {code}: {reason}"));
                if allow_workload_stop && has_active_migration.is_none() {
                    if let Err(error) = lifecycle
                        .journal_workload_stop(node_id, &vm_id, false, meta, Some(&operation_id))
                        .await
                    {
                        let message =
                            format!("failed to journal StopVm for drain of {vm_id}: {error}");
                        lifecycle
                            .fail_all_retryable_node_control_operations(
                                "DrainNode",
                                node_id,
                                "DRAIN_BLOCKED",
                                &message,
                            )
                            .await?;
                        return Err(LifecycleServiceImplementation::cluster_refusal(
                            409,
                            "DRAIN_BLOCKED",
                            message,
                        ));
                    }
                }
            }
            NodeRehomeEntryState::Failed
            | NodeRehomeEntryState::RolledBack
            | NodeRehomeEntryState::Cancelled => {
                // Migration outcomes are never silently converted into a
                // workload stop.
                continue;
            }
        }
    }

    if !refusals.is_empty() && !allow_workload_stop {
        let message = format!(
            "node {} re-home drain is blocked by {} workload(s): {}",
            node_id,
            refusals.len(),
            refusals.join("; ")
        );
        lifecycle
            .fail_all_retryable_node_control_operations(
                "DrainNode",
                node_id,
                "DRAIN_BLOCKED",
                &message,
            )
            .await?;
        metrics::histogram!(
            "chv_cluster_drain_duration_seconds",
            "result" => "blocked"
        )
        .record(elapsed_plan_seconds(&plan));
        tracing::warn!(
            node_id = %node_id,
            plan_id = %plan.plan_id,
            operation_id = %operation_id,
            refusal_code = "DRAIN_BLOCKED",
            generation = plan.generation,
            "core-managed drain blocked with truthful per-VM refusals"
        );
        return Err(LifecycleServiceImplementation::cluster_refusal(
            409,
            "DRAIN_BLOCKED",
            message,
        ));
    }

    lifecycle
        .complete_rehome_node_control_operation("DrainNode", node_id, &operation_id)
        .await?;
    metrics::histogram!(
        "chv_cluster_drain_duration_seconds",
        "result" => "success"
    )
    .record(0.0);
    tracing::info!(
        node_id = %node_id,
        plan_id = %plan.plan_id,
        operation_id = %operation_id,
        allow_workload_stop,
        generation = plan.generation,
        "core-managed drain accepted"
    );

    // Complete a no-workload/empty plan only with fresh node-empty proof.
    let service = NodeRehomeService::new(lifecycle.clone());
    let _ = service.observe_outcomes(now_ms).await?;

    let summary = if already_draining {
        "drain node already requested"
    } else {
        "drain node accepted"
    };
    Ok(LifecycleServiceImplementation::ok_ack(
        &operation_id,
        summary,
    ))
}

async fn self_start_and_block_entry(
    repo: &NodeRehomeRepository,
    plan: &NodeRehomePlanRow,
    entry: &NodeRehomePlanEntryRow,
    code: &str,
    reason: &str,
) -> Result<NodeRehomePlanEntryRow, ControlPlaneServiceError> {
    if plan.state != "Active" {
        return Ok(entry.clone());
    }
    let preflighting = match repo
        .start_entry_preflight(
            &StartNodeRehomeEntryPreflightInput {
                plan_id: plan.plan_id.clone(),
                vm_id: entry.vm_id.clone(),
                expected_generation: entry.generation,
                actor: Some("drain".to_string()),
            },
            Some(&rehome_audit(
                "node_rehome.preflight_started",
                &plan.plan_id,
                plan.operation_id.as_deref(),
                Some(serde_json::json!({
                    "node_id": plan.node_id,
                    "plan_id": plan.plan_id,
                    "vm_id": entry.vm_id,
                    "generation": entry.generation,
                })),
                AUDIT_OUTCOME_SUCCESS,
            )),
        )
        .await
    {
        Ok(row) => row,
        Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => {
            return repo
                .get_entry(&plan.plan_id, &entry.vm_id)
                .await?
                .ok_or_else(|| {
                    ControlPlaneServiceError::Internal(format!(
                        "re-home entry {} disappeared while blocking",
                        entry.vm_id
                    ))
                });
        }
        Err(error) => return Err(error.into()),
    };
    let audit_row = rehome_audit(
        "node_rehome.preflight_blocked",
        &plan.plan_id,
        plan.operation_id.as_deref(),
        Some(serde_json::json!({
            "node_id": plan.node_id,
            "plan_id": plan.plan_id,
            "operation_id": plan.operation_id,
            "vm_id": entry.vm_id,
            "refusal_code": code,
            "generation": preflighting.generation,
        })),
        AUDIT_OUTCOME_FAILED,
    );
    match repo
        .block_entry(
            &BlockNodeRehomeEntryInput {
                plan_id: plan.plan_id.clone(),
                vm_id: entry.vm_id.clone(),
                expected_generation: preflighting.generation,
                refusal_code: code.to_string(),
                refusal_reason: reason.to_string(),
                actor: Some("drain".to_string()),
            },
            Some(&audit_row),
        )
        .await
    {
        Ok(row) => Ok(row),
        Err(StoreError::StaleVersion { .. } | StoreError::Conflict { .. }) => repo
            .get_entry(&plan.plan_id, &entry.vm_id)
            .await?
            .ok_or_else(|| {
                ControlPlaneServiceError::Internal(format!(
                    "re-home entry {} disappeared while blocking",
                    entry.vm_id
                ))
            }),
        Err(error) => Err(error.into()),
    }
}

const REHOME_AUDIT_METADATA_KEYS: &[&str] = &[
    "allow_workload_stop",
    "desired_state",
    "destination_node_id",
    "entry_state",
    "force",
    "generation",
    "may_run_workloads",
    "migration_id",
    "migration_phase",
    "node_id",
    "observed_at_ms",
    "operation_id",
    "placement_generation",
    "plan_id",
    "reason",
    "refusal_code",
    "result",
    "state",
    "target_node_id",
    "vm_id",
];

const REHOME_AUDIT_METADATA_MAX_BYTES: usize = 16 * 1024;
const REHOME_AUDIT_STRING_LIMITS: &[usize] = &[1024, 256, 64, 16];

/// Redact re-home audit metadata to the allowlisted scalar keys and bound its
/// size. The maintenance force `reason` is allowlisted and only truncated when
/// needed to keep the row within the audit metadata budget.
fn sanitize_rehome_audit_metadata(value: serde_json::Value, max_string_chars: usize) -> String {
    let serde_json::Value::Object(map) = value else {
        return "{}".to_string();
    };
    let mut sanitized = serde_json::Map::new();
    for (key, value) in map {
        if !REHOME_AUDIT_METADATA_KEYS.contains(&key.as_str()) {
            continue;
        }
        let scalar = match value {
            serde_json::Value::String(text) => {
                serde_json::Value::String(text.chars().take(max_string_chars).collect::<String>())
            }
            serde_json::Value::Number(number) => serde_json::Value::Number(number),
            serde_json::Value::Bool(flag) => serde_json::Value::Bool(flag),
            serde_json::Value::Null => serde_json::Value::Null,
            _ => continue,
        };
        sanitized.insert(key, scalar);
    }
    serde_json::Value::Object(sanitized).to_string()
}

pub(crate) fn rehome_audit(
    action: &str,
    resource_id: &str,
    operation_id: Option<&str>,
    metadata: Option<serde_json::Value>,
    outcome: &str,
) -> AuditOutboxInsert {
    let now = chv_common::now_unix_ms();
    let metadata = metadata
        .map(|value| {
            for limit in REHOME_AUDIT_STRING_LIMITS {
                let rendered = sanitize_rehome_audit_metadata(value.clone(), *limit);
                if rendered.len() <= REHOME_AUDIT_METADATA_MAX_BYTES {
                    return rendered;
                }
            }
            "{}".to_string()
        })
        .unwrap_or_else(|| "{}".to_string());
    let truncated_resource: String = resource_id
        .chars()
        .take(REHOME_AUDIT_OBJECT_LIMIT)
        .collect();
    AuditOutboxInsert {
        outbox_id: chv_common::gen_resource_id(),
        audit_id: chv_common::gen_resource_id(),
        created_at_ms: now,
        payload: AuditLogInsert {
            occurred_at_ms: now,
            actor_id: AUDIT_ANONYMOUS_ACTOR_ID.to_string(),
            actor_username: AUDIT_ANONYMOUS_USERNAME.to_string(),
            actor_role: AUDIT_ANONYMOUS_ROLE.to_string(),
            action: action.to_string(),
            method: "gRPC".to_string(),
            path: format!("{REHOME_SERVICE_PATH}/{action}"),
            resource_kind: Some("node_rehome_plan".to_string()),
            resource_id: Some(truncated_resource),
            outcome: outcome.to_string(),
            status_code: if outcome == AUDIT_OUTCOME_SUCCESS {
                200
            } else {
                409
            },
            correlation_id: None,
            operation_id: operation_id.map(str::to_string),
            source_ip: None,
            metadata,
        },
    }
}

fn deterministic_plan_id(
    node_id: &str,
    operation_id: &str,
    target_node_id: Option<&str>,
    allow_workload_stop: bool,
    generation: u64,
) -> String {
    let digest = chv_common::sha256_hex(&format!(
        "{node_id}\n{operation_id}\n{}\n{allow_workload_stop}\n{generation}",
        target_node_id.unwrap_or("")
    ));
    format!("rehome-{}", &digest[..32])
}

fn admission_token(plan_id: &str, vm_id: &str, entry_generation: i64) -> String {
    format!("node-rehome:{plan_id}:{vm_id}:g{entry_generation}")
}

#[allow(
    clippy::expect_used,
    reason = "sha256 hex prefix is a non-empty safe operation id"
)]
pub(crate) fn deterministic_migration_operation_id(
    plan_id: &str,
    vm_id: &str,
    entry_generation: i64,
) -> OperationId {
    let digest = chv_common::sha256_hex(&admission_token(plan_id, vm_id, entry_generation));
    OperationId::new(format!("RehomeMigrate-{}", &digest[..32]))
        .expect("sha256 hex prefix is a non-empty safe operation id")
}

fn elapsed_plan_seconds(plan: &NodeRehomePlanRow) -> f64 {
    let Ok(parsed) = chv_common::datetime::parse_rfc3339(&plan.requested_at) else {
        return 0.0;
    };
    let requested_ms = chv_common::datetime::unix_timestamp_millis(parsed);
    let elapsed = chv_common::now_unix_ms().saturating_sub(requested_ms);
    (elapsed.max(0) as f64) / 1000.0
}

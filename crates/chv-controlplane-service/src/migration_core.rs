//! P7-5 Core-managed shared-storage migration lane support.
//!
//! This module owns the additive pieces shared by CP admission, execution,
//! recovery, cancel, and reaper:
//! - explicit durable lane selection from node authority modes (legacy vs
//!   Core, unknown/mixed refused, never a silent legacy fallback);
//! - read-only observation validation for `ObserveVmCoreState` responses;
//! - the canonical destination `VmDefinition` builder mirroring the legacy
//!   agent-spec converter, validated through the shared migration validator;
//! - schema/identity strictness helpers for durable migration observations.

use crate::migration_boot_identity::{
    validate_boot_contract, BootContractFields, ValidatedBootContract,
};
use cellhv_core_types::{
    migration_cancel_operation_id, migration_operation_id, BootSpec, ComputeSpec, HypervisorTuning,
    MigrationId, MigrationRole, NetworkAttachmentL2, NetworkAttachmentRef, NicAddressing,
    ObservedPowerState, PlatformIdentity, RequestedPowerState, ResourceVersion,
    StorageAttachmentRef, VmDefinition, VmId, VsockDeviceSpec,
};
use chv_controlplane_store::{
    DesiredStateRepository, HypervisorSettingsRepository, HypervisorSettingsRow, MigrationRecord,
    NfsMountRecord, NodeRepository, StorePool,
};
use chv_controlplane_types::domain::{NodeId, OperationId, ResourceId};
use chv_errors::ChvError;
use control_plane_node_api::control_plane_node_api as proto;
use std::collections::{BTreeMap, HashMap, HashSet};

pub(crate) const MIGRATION_LANE_LEGACY: &str = "legacy";
pub(crate) const MIGRATION_LANE_CORE: &str = "core";

/// Explicit durable lane decision for a migration request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MigrationLane {
    Legacy,
    Core,
}

impl MigrationLane {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => MIGRATION_LANE_LEGACY,
            Self::Core => MIGRATION_LANE_CORE,
        }
    }

    pub(crate) fn from_persisted(value: &str) -> Result<Self, ChvError> {
        match value {
            MIGRATION_LANE_LEGACY => Ok(Self::Legacy),
            MIGRATION_LANE_CORE => Ok(Self::Core),
            other => Err(ChvError::Precondition {
                code: "MIGRATION_LANE_UNKNOWN".to_string(),
                reason: format!("unknown persisted migration lane {other:?}"),
            }),
        }
    }
}

/// Select the migration lane from the two nodes' durable authority modes.
///
/// Both `core-managed` selects Core. Both `legacy`/missing selects the
/// explicit legacy lane (preserving existing behavior). Every other
/// combination — exactly one `core-managed`, `core-native`, or any unknown
/// non-NULL value — fails closed before journaling; a Core-capable request
/// never silently enters legacy.
pub(crate) async fn select_migration_lane(
    pool: &StorePool,
    source_node_id: &str,
    destination_node_id: &str,
) -> Result<MigrationLane, ChvError> {
    let repo = NodeRepository::new(pool.clone());
    let source = NodeId::new(source_node_id).map_err(|e| ChvError::InvalidArgument {
        field: "source_node_id".to_string(),
        reason: e.to_string(),
    })?;
    let destination = NodeId::new(destination_node_id).map_err(|e| ChvError::InvalidArgument {
        field: "destination_node_id".to_string(),
        reason: e.to_string(),
    })?;
    let source_mode = repo
        .get_authority_mode(&source)
        .await
        .map_err(|e| ChvError::Internal {
            reason: format!("failed to read source node authority mode: {e}"),
        })?;
    let destination_mode =
        repo.get_authority_mode(&destination)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to read destination node authority mode: {e}"),
            })?;
    let legacy_or_missing = |mode: Option<&str>| {
        matches!(
            mode,
            None | Some(chv_controlplane_store::AUTHORITY_MODE_LEGACY)
        )
    };
    if source_mode.as_deref() == Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED)
        && destination_mode.as_deref() == Some(chv_controlplane_store::AUTHORITY_MODE_CORE_MANAGED)
    {
        return Ok(MigrationLane::Core);
    }
    if legacy_or_missing(source_mode.as_deref()) && legacy_or_missing(destination_mode.as_deref()) {
        return Ok(MigrationLane::Legacy);
    }
    Err(ChvError::Precondition {
        code: "MIGRATION_AUTHORITY_MODE_MISMATCH".to_string(),
        reason: format!(
            "migration requires both nodes to report the same explicit authority mode; \
             source {source_node_id} reported {}, destination {destination_node_id} reported {}; \
             core-managed requests never fall back to the legacy lane",
            source_mode.as_deref().unwrap_or("<missing>"),
            destination_mode.as_deref().unwrap_or("<missing>")
        ),
    })
}

/// Server-observed source/destination Core VM version from preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CorePreflightVersion {
    pub expected_vm_version: u64,
    pub observed_at_ms: i64,
}

fn validate_observation_envelope(
    response: &proto::ObserveVmCoreStateResponse,
    expected_operation_id: &str,
    expected_node_id: &str,
    expected_vm_id: &str,
    now_ms: i64,
) -> Result<(), ChvError> {
    let refusal = |reason: String| ChvError::Precondition {
        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
        reason,
    };
    let meta = response
        .meta
        .as_ref()
        .ok_or_else(|| refusal("Core VM observation omitted result metadata".to_string()))?;
    if meta.status != "ok" {
        return Err(refusal(format!(
            "Core VM observation returned non-ok status {:?}",
            meta.status
        )));
    }
    if meta.operation_id != expected_operation_id {
        return Err(refusal(format!(
            "Core VM observation echoed operation_id {:?}, expected {:?}",
            meta.operation_id, expected_operation_id
        )));
    }
    if response.node_id != expected_node_id || response.vm_id != expected_vm_id {
        return Err(refusal(format!(
            "Core VM observation identity mismatch: got node {:?} vm {:?}, expected node \
             {expected_node_id:?} vm {expected_vm_id:?}",
            response.node_id, response.vm_id
        )));
    }
    if response.observed_at_ms <= 0 {
        return Err(refusal(
            "Core VM observation has no positive server timestamp".to_string(),
        ));
    }
    let max_age_ms =
        chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS.saturating_mul(1000);
    if response.observed_at_ms > now_ms.saturating_add(5 * 60 * 1000)
        || now_ms.saturating_sub(response.observed_at_ms) > max_age_ms
    {
        return Err(refusal(format!(
            "Core VM observation timestamp {} is stale or in the future relative to {now_ms}",
            response.observed_at_ms
        )));
    }
    Ok(())
}

/// Validate the source observation for synchronous read-only preflight.
///
/// Source must be a live identity-bound `FOUND` Core VM at a positive
/// resource version in the `running` requested/observed state.
pub(crate) fn validate_source_core_observation(
    response: &proto::ObserveVmCoreStateResponse,
    expected_operation_id: &str,
    expected_node_id: &str,
    expected_vm_id: &str,
    now_ms: i64,
) -> Result<CorePreflightVersion, ChvError> {
    validate_observation_envelope(
        response,
        expected_operation_id,
        expected_node_id,
        expected_vm_id,
        now_ms,
    )?;
    let status = proto::ObserveVmCoreStateStatus::try_from(response.status).map_err(|_| {
        ChvError::Precondition {
            code: "MIGRATION_VM_UNHEALTHY".to_string(),
            reason: format!("unknown Core VM observation status {}", response.status),
        }
    })?;
    match status {
        proto::ObserveVmCoreStateStatus::Found => {}
        proto::ObserveVmCoreStateStatus::ObservationUnsupported => {
            return Err(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!(
                    "source node {expected_node_id} agent does not support Core VM observation"
                ),
            });
        }
        proto::ObserveVmCoreStateStatus::IdentityMismatch => {
            return Err(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!(
                    "source agent identity mismatched node {expected_node_id} during Core VM observation"
                ),
            });
        }
        other => {
            return Err(ChvError::Precondition {
                code: "MIGRATION_VM_UNHEALTHY".to_string(),
                reason: format!(
                    "source Core VM {expected_vm_id} is {:?}, not a live FOUND VM",
                    other
                ),
            });
        }
    }
    if response.resource_version == 0 {
        return Err(ChvError::Precondition {
            code: "MIGRATION_VM_UNHEALTHY".to_string(),
            reason: format!("source Core VM {expected_vm_id} has no positive resource version"),
        });
    }
    if !response
        .requested_power_state
        .eq_ignore_ascii_case("running")
        || !response
            .observed_power_state
            .eq_ignore_ascii_case("running")
    {
        return Err(ChvError::Precondition {
            code: "MIGRATION_VM_UNHEALTHY".to_string(),
            reason: format!(
                "source Core VM {expected_vm_id} must be running; requested={:?} observed={:?}",
                response.requested_power_state, response.observed_power_state
            ),
        });
    }
    Ok(CorePreflightVersion {
        expected_vm_version: response.resource_version,
        observed_at_ms: response.observed_at_ms,
    })
}

/// Validate the destination observation for synchronous read-only preflight.
///
/// Destination must be absent (`expected_vm_version = 1`), a provenance-bound
/// clean staging tombstone (`expected_vm_version = observed version`), an exact
/// cleaned staging tombstone owned by a prior canonical migration, or a live VM
/// exactly proven to be a completed migration source at its current version.
/// Clean and reclaimable staging provenance must name a canonical destination
/// operation with the Destination role; missing, self-mismatched, non-canonical,
/// or malformed provenance is refused. A live destination without exact
/// completed-source proof or a normal tombstone conflicts.
pub(crate) fn validate_destination_core_observation(
    response: &proto::ObserveVmCoreStateResponse,
    expected_operation_id: &str,
    expected_node_id: &str,
    expected_vm_id: &str,
    expected_migration_id: &str,
    now_ms: i64,
) -> Result<CorePreflightVersion, ChvError> {
    validate_observation_envelope(
        response,
        expected_operation_id,
        expected_node_id,
        expected_vm_id,
        now_ms,
    )?;
    let status = proto::ObserveVmCoreStateStatus::try_from(response.status).map_err(|_| {
        ChvError::Precondition {
            code: "MIGRATION_DEST_CONFLICT".to_string(),
            reason: format!("unknown Core VM observation status {}", response.status),
        }
    })?;
    match status {
        proto::ObserveVmCoreStateStatus::Absent => {
            if response.resource_version != 0 {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "absent destination Core VM {expected_vm_id} reported unexpected resource \
                         version {}",
                        response.resource_version
                    ),
                });
            }
            Ok(CorePreflightVersion {
                expected_vm_version: 1,
                observed_at_ms: response.observed_at_ms,
            })
        }
        proto::ObserveVmCoreStateStatus::CleanStagingTombstone => {
            if response.resource_version == 0 {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "clean staging tombstone for destination Core VM {expected_vm_id} has no \
                         positive resource version"
                    ),
                });
            }
            let expected_migration_id =
                MigrationId::new(expected_migration_id).map_err(|error| {
                    ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "cannot bind clean staging tombstone for destination Core VM \
                         {expected_vm_id} to invalid migration id {expected_migration_id:?}: \
                         {error}"
                        ),
                    }
                })?;
            let expected_destination_operation =
                migration_operation_id(&expected_migration_id, MigrationRole::Destination)
                    .map_err(|error| ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "cannot derive canonical destination operation id for migration \
                             {expected_migration_id}: {error}"
                        ),
                    })?;
            if response.staging_migration_id != expected_migration_id.as_str()
                || response.staging_operation_id != expected_destination_operation.as_str()
                || response.staging_role != proto::MigrationRole::Destination as i32
            {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "clean staging tombstone for destination Core VM {expected_vm_id} lacks \
                         exact provenance for migration {expected_migration_id} destination \
                         operation {expected_destination_operation} (response migration={:?} \
                         operation={:?} role={})",
                        response.staging_migration_id,
                        response.staging_operation_id,
                        response.staging_role
                    ),
                });
            }
            Ok(CorePreflightVersion {
                expected_vm_version: response.resource_version,
                observed_at_ms: response.observed_at_ms,
            })
        }
        proto::ObserveVmCoreStateStatus::ReclaimableCleanStagingTombstone => {
            if response.resource_version == 0 {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "reclaimable clean staging tombstone for destination Core VM \
                         {expected_vm_id} has no positive resource version"
                    ),
                });
            }
            let expected_migration_id =
                MigrationId::new(expected_migration_id).map_err(|error| {
                    ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "cannot bind reclaimable staging tombstone for destination Core VM \
                             {expected_vm_id} to invalid migration id {expected_migration_id:?}: \
                             {error}"
                        ),
                    }
                })?;
            let owner_migration_id = MigrationId::new(response.staging_migration_id.clone())
                .map_err(|error| ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "reclaimable clean staging tombstone for destination Core VM \
                             {expected_vm_id} has invalid owner migration id {:?}: {error}",
                        response.staging_migration_id
                    ),
                })?;
            let canonical_destination_operation =
                migration_operation_id(&owner_migration_id, MigrationRole::Destination).map_err(
                    |error| ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "cannot derive canonical destination operation id for reclaimable \
                             tombstone owner migration {owner_migration_id}: {error}"
                        ),
                    },
                )?;
            if owner_migration_id == expected_migration_id
                || response.staging_operation_id != canonical_destination_operation.as_str()
                || response.staging_role != proto::MigrationRole::Destination as i32
            {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "reclaimable clean staging tombstone for destination Core VM \
                         {expected_vm_id} lacks canonical foreign provenance (response \
                         migration={:?} operation={:?} role={}, expected \
                         migration={expected_migration_id})",
                        response.staging_migration_id,
                        response.staging_operation_id,
                        response.staging_role
                    ),
                });
            }
            Ok(CorePreflightVersion {
                expected_vm_version: response.resource_version,
                observed_at_ms: response.observed_at_ms,
            })
        }
        proto::ObserveVmCoreStateStatus::CompletedSource => {
            if response.resource_version == 0 {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "completed-source destination Core VM {expected_vm_id} has no positive \
                         resource version"
                    ),
                });
            }
            let expected_migration_id =
                MigrationId::new(expected_migration_id).map_err(|error| {
                    ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "cannot bind completed-source destination Core VM {expected_vm_id} \
                             to invalid migration id {expected_migration_id:?}: {error}"
                        ),
                    }
                })?;
            let owner_migration_id = MigrationId::new(response.source_migration_id.clone())
                .map_err(|error| ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "completed-source destination Core VM {expected_vm_id} has invalid \
                             owner migration id {:?}: {error}",
                        response.source_migration_id
                    ),
                })?;
            let canonical_source_operation =
                migration_operation_id(&owner_migration_id, MigrationRole::Source).map_err(
                    |error| ChvError::Precondition {
                        code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                        reason: format!(
                            "cannot derive canonical source operation id for completed-source \
                             owner migration {owner_migration_id}: {error}"
                        ),
                    },
                )?;
            if owner_migration_id == expected_migration_id
                || response.source_operation_id != canonical_source_operation.as_str()
                || response.source_role != proto::MigrationRole::Source as i32
            {
                return Err(ChvError::Precondition {
                    code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                    reason: format!(
                        "completed-source destination Core VM {expected_vm_id} lacks canonical \
                         foreign source provenance (response migration={:?} operation={:?} \
                         role={}, expected migration={expected_migration_id})",
                        response.source_migration_id,
                        response.source_operation_id,
                        response.source_role
                    ),
                });
            }
            Ok(CorePreflightVersion {
                expected_vm_version: response.resource_version,
                observed_at_ms: response.observed_at_ms,
            })
        }
        proto::ObserveVmCoreStateStatus::ObservationUnsupported => Err(ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!(
                "destination node {expected_node_id} agent does not support Core VM observation"
            ),
        }),
        proto::ObserveVmCoreStateStatus::IdentityMismatch => Err(ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!(
                "destination agent identity mismatched node {expected_node_id} during Core VM \
                 observation"
            ),
        }),
        proto::ObserveVmCoreStateStatus::Found => Err(ChvError::Precondition {
            code: "MIGRATION_DEST_CONFLICT".to_string(),
            reason: format!(
                "destination Core VM {expected_vm_id} already exists on node {expected_node_id}"
            ),
        }),
        proto::ObserveVmCoreStateStatus::Unspecified => Err(ChvError::Precondition {
            code: "MIGRATION_DEST_CONFLICT".to_string(),
            reason: format!(
                "destination Core VM {expected_vm_id} observation is unspecified on node \
                 {expected_node_id}"
            ),
        }),
    }
}

#[derive(sqlx::FromRow)]
struct VmRow {
    display_name: Option<String>,
    description: Option<String>,
    labels: Option<String>,
    cpu_count: Option<i32>,
    memory_bytes: Option<i64>,
    image_ref: Option<String>,
    desired_power_state: Option<String>,
    cloud_init_userdata: Option<String>,
    vsock_enabled: Option<bool>,
    platform_uuid: Option<String>,
    /// #1253 / ADR-022 additive v1 boot identity columns (migration 0112).
    boot_contract_version: Option<i64>,
    boot_v1_mode: Option<String>,
    boot_ref_digest: Option<String>,
    boot_cmdline: Option<String>,
    boot_kernel_release: Option<String>,
    boot_ref_size_bytes: Option<i64>,
    boot_ref_media_type: Option<String>,
    boot_ref_architecture: Option<String>,
    /// #1254: optional virtio-balloon desired state (migration 0113).
    balloon_enabled: Option<bool>,
    balloon_size_bytes: Option<i64>,
    balloon_deflate_on_oom: Option<bool>,
    balloon_free_page_reporting: Option<bool>,
    hv_cpu_nested: Option<bool>,
    hv_cpu_amx: Option<bool>,
    hv_cpu_kvm_hyperv: Option<bool>,
    hv_memory_mergeable: Option<bool>,
    hv_memory_hugepages: Option<bool>,
    hv_memory_hugepage_size_bytes: Option<i64>,
    hv_memory_shared: Option<bool>,
    hv_memory_prefault: Option<bool>,
    hv_iommu: Option<bool>,
    hv_rng_src: Option<String>,
    hv_watchdog: Option<bool>,
    hv_landlock_enable: Option<bool>,
    hv_console_mode: Option<String>,
    hv_pvpanic: Option<bool>,
    hv_tpm_type: Option<String>,
    hv_tpm_socket_path: Option<String>,
}

#[derive(sqlx::FromRow)]
struct VolumeRow {
    volume_id: String,
    read_only: Option<bool>,
    capacity_bytes: Option<i64>,
    storage_class: Option<String>,
    image_type: String,
    migratable: bool,
    export_ref: Option<String>,
    /// #1258: durable per-volume disk QoS columns (migration 0111).
    max_bytes_per_sec: Option<i64>,
    max_iops: Option<i64>,
    max_bytes_burst: Option<i64>,
    max_iops_burst: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct NicRow {
    nic_id: String,
    network_id: String,
    mac_address: Option<String>,
    ip_address: Option<String>,
}

#[derive(sqlx::FromRow)]
struct NetworkRow {
    network_id: String,
    cidr: Option<String>,
    gateway: Option<String>,
    firewall_rules_json: Option<String>,
    vlan_id: Option<i64>,
    uplink_iface: Option<String>,
    l2_segment_id: Option<String>,
    mtu: Option<i64>,
    dhcp_mode: Option<String>,
    migratable: Option<i64>,
    role: Option<String>,
    overlay_type: Option<String>,
}

#[derive(Default, Clone)]
struct NetworkConfig {
    cidr: String,
    gateway: String,
    firewall_policy_json: Option<String>,
    vlan_id: Option<u32>,
    uplink_iface: Option<String>,
    l2_segment_id: Option<String>,
    mtu: Option<u32>,
    dhcp_mode: Option<String>,
    migratable: bool,
    role: Option<String>,
}

fn invalid(field: &str, reason: impl Into<String>) -> ChvError {
    ChvError::InvalidArgument {
        field: field.to_string(),
        reason: reason.into(),
    }
}

/// #1253 / ADR-022: fail closed on partially populated, incomplete, or
/// cross-mode v1 boot identity columns using the shared validator.
fn validate_boot_contract_identity(
    vm_id: &str,
    vm: &VmRow,
) -> Result<ValidatedBootContract, ChvError> {
    validate_boot_contract(
        vm_id,
        BootContractFields {
            boot_contract_version: vm.boot_contract_version,
            boot_v1_mode: vm.boot_v1_mode.as_deref(),
            boot_ref_digest: vm.boot_ref_digest.as_deref(),
            boot_cmdline: vm.boot_cmdline.as_deref(),
            boot_kernel_release: vm.boot_kernel_release.as_deref(),
            boot_ref_size_bytes: vm.boot_ref_size_bytes,
            boot_ref_media_type: vm.boot_ref_media_type.as_deref(),
            boot_ref_architecture: vm.boot_ref_architecture.as_deref(),
        },
    )
}

fn resolve_kernel_path(kernel_path: &str, image_ref: Option<&str>) -> Result<String, ChvError> {
    let Some(image_ref) = image_ref else {
        return Ok(kernel_path.to_string());
    };
    if image_ref == "default"
        || image_ref.is_empty()
        || image_ref.starts_with('/')
        || image_ref.starts_with("file://")
    {
        return Ok(kernel_path.to_string());
    }
    if !chv_common::is_safe_path_component(image_ref) {
        return Err(invalid(
            "image_ref",
            format!("'{image_ref}' is not a safe image name (must be a single path component)"),
        ));
    }
    Ok(format!("/var/lib/chv/kernels/{image_ref}"))
}

fn default_hypervisor_settings() -> HypervisorSettingsRow {
    HypervisorSettingsRow {
        id: 1,
        cpu_nested: chv_common::hypervisor::DEFAULT_CPU_NESTED,
        cpu_amx: chv_common::hypervisor::DEFAULT_CPU_AMX,
        cpu_kvm_hyperv: chv_common::hypervisor::DEFAULT_CPU_KVM_HYPERV,
        memory_mergeable: chv_common::hypervisor::DEFAULT_MEMORY_MERGEABLE,
        memory_hugepages: chv_common::hypervisor::DEFAULT_MEMORY_HUGEPAGES,
        memory_shared: chv_common::hypervisor::DEFAULT_MEMORY_SHARED,
        memory_prefault: chv_common::hypervisor::DEFAULT_MEMORY_PREFAULT,
        iommu: chv_common::hypervisor::DEFAULT_IOMMU,
        rng_src: chv_common::hypervisor::DEFAULT_RNG_SRC.to_string(),
        watchdog: chv_common::hypervisor::DEFAULT_WATCHDOG,
        landlock_enable: chv_common::hypervisor::DEFAULT_LANDLOCK_ENABLE,
        serial_mode: chv_common::hypervisor::DEFAULT_SERIAL_MODE.to_string(),
        console_mode: chv_common::hypervisor::DEFAULT_CONSOLE_MODE.to_string(),
        pvpanic: chv_common::hypervisor::DEFAULT_PVPANIC,
        tpm_type: chv_common::hypervisor::DEFAULT_TPM_TYPE.map(|s| s.to_string()),
        tpm_socket_path: chv_common::hypervisor::DEFAULT_TPM_SOCKET_PATH.map(|s| s.to_string()),
        profile_id: None,
        updated_at: String::new(),
    }
}

/// Build the canonical Core destination `VmDefinition` for a shared-storage
/// migration from durable CP state, mirroring the legacy agent-spec converter
/// (`build_agent_vm_spec_inner` + `convert_create_spec`) field for field.
///
/// This is never the legacy standby provisioning path: it only produces the
/// validated definition payload carried to Core destination staging, which
/// creates no VM/VMM/volume/NIC side effects.
pub(crate) async fn build_core_destination_definition(
    pool: &StorePool,
    vm_id: &str,
    destination_node_id: &str,
    kernel_path: &str,
    firmware_path: &str,
) -> Result<(VmDefinition, String), ChvError> {
    let vm = sqlx::query_as::<_, VmRow>(
        r#"
        SELECT
            v.display_name,
            v.description,
            v.labels,
            vds.cpu_count,
            vds.memory_bytes,
            vds.image_ref,
            vds.desired_power_state,
            vds.cloud_init_userdata,
            vds.vsock_enabled,
            vds.platform_uuid,
            vds.boot_contract_version,
            vds.boot_v1_mode,
            vds.boot_ref_digest,
            vds.boot_cmdline,
            vds.boot_kernel_release,
            vds.boot_ref_size_bytes,
            vds.boot_ref_media_type,
            vds.boot_ref_architecture,
            vds.balloon_enabled,
            vds.balloon_size_bytes,
            vds.balloon_deflate_on_oom,
            vds.balloon_free_page_reporting,
            v.hv_cpu_nested,
            v.hv_cpu_amx,
            v.hv_cpu_kvm_hyperv,
            v.hv_memory_mergeable,
            v.hv_memory_hugepages,
            v.hv_memory_hugepage_size_bytes,
            v.hv_memory_shared,
            v.hv_memory_prefault,
            v.hv_iommu,
            v.hv_rng_src,
            v.hv_watchdog,
            v.hv_landlock_enable,
            v.hv_console_mode,
            v.hv_pvpanic,
            v.hv_tpm_type,
            v.hv_tpm_socket_path
        FROM vms v
        JOIN vm_desired_state vds ON v.vm_id = vds.vm_id
        WHERE v.vm_id = ?
        "#,
    )
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query vm desired state: {e}"),
    })?
    .ok_or_else(|| ChvError::NotFound {
        resource: "vm_desired_state".to_string(),
        id: vm_id.to_string(),
    })?;
    let global = HypervisorSettingsRepository::new(pool.clone())
        .get_settings()
        .await
        .unwrap_or_else(|_| default_hypervisor_settings());

    let volume_rows = sqlx::query_as::<_, VolumeRow>(
        r#"
        SELECT
            vds.volume_id,
            vds.read_only,
            v.capacity_bytes,
            v.storage_class,
            v.image_type,
            v.migratable,
            v.export_ref,
            v.max_bytes_per_sec,
            v.max_iops,
            v.max_bytes_burst,
            v.max_iops_burst
        FROM volume_desired_state vds
        JOIN volumes v ON v.volume_id = vds.volume_id
        WHERE vds.attached_vm_id = ?
        ORDER BY vds.volume_id
        "#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query volume desired state: {e}"),
    })?;
    for v in &volume_rows {
        if v.migratable && v.image_type != "raw" {
            return Err(invalid(
                "image_type",
                format!(
                    "NFS_WRONG_IMAGE_TYPE: volume {} is migratable but has image_type '{}'; \
                     a migratable volume must be raw",
                    v.volume_id, v.image_type
                ),
            ));
        }
        if v.read_only.unwrap_or(false) && v.storage_class.as_deref() == Some("nfs") {
            return Err(invalid(
                "read_only",
                format!(
                    "NFS_READ_ONLY_UNSUPPORTED: volume {} is read_only and class nfs; v1 does \
                     not support shared read-only nfs disks",
                    v.volume_id
                ),
            ));
        }
        if v.storage_class.as_deref() != Some("nfs") {
            return Err(ChvError::Precondition {
                code: "MIGRATION_UNSUPPORTED_LOCAL_STORAGE".to_string(),
                reason: format!(
                    "volume {} is class {:?}; shared-storage migration needs every disk on the \
                     nfs class",
                    v.volume_id, v.storage_class
                ),
            });
        }
    }

    let nic_rows = sqlx::query_as::<_, NicRow>(
        r#"
        SELECT nic_id, network_id, mac_address, ip_address
        FROM vm_nic_desired_state
        WHERE vm_id = ?
        ORDER BY nic_id
        "#,
    )
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .map_err(|e| ChvError::Internal {
        reason: format!("failed to query vm nic desired state: {e}"),
    })?;

    // Destination node NFS identity: linked exports resolve through their
    // registry identity, unlinked volumes use the node's fresh mount report.
    let mut nfs_records: HashMap<Option<String>, NfsMountRecord> = HashMap::new();
    for v in &volume_rows {
        let key = v.export_ref.clone();
        if nfs_records.contains_key(&key) {
            continue;
        }
        let record = match key.as_deref() {
            Some(export_ref) => {
                crate::orchestrator::resolve_linked_nfs_mount_record(
                    pool,
                    export_ref,
                    destination_node_id,
                    "core migration destination definition",
                    chv_controlplane_store::ExportResolveMode::Placement,
                )
                .await?
            }
            None => {
                crate::orchestrator::resolve_nfs_mount_record(
                    pool,
                    destination_node_id,
                    "core migration destination definition",
                )
                .await?
            }
        };
        nfs_records.insert(key, record);
    }

    let mut network_configs: HashMap<String, NetworkConfig> = HashMap::new();
    let unique_network_ids: Vec<String> = nic_rows
        .iter()
        .map(|n| n.network_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !unique_network_ids.is_empty() {
        let placeholders = unique_network_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        let query_str = format!(
            "SELECT nds.network_id, nds.cidr, nds.gateway, nds.firewall_rules_json, \
             n.vlan_id, n.uplink_iface, n.l2_segment_id, n.mtu, n.dhcp_mode, \
             n.migratable, n.role, n.overlay_type \
             FROM network_desired_state nds \
             LEFT JOIN networks n ON n.network_id = nds.network_id \
             WHERE nds.network_id IN ({})",
            placeholders
        );
        let mut query = sqlx::query_as::<_, NetworkRow>(sqlx::AssertSqlSafe(query_str.as_str()));
        for id in &unique_network_ids {
            query = query.bind(id);
        }
        let net_rows = query
            .fetch_all(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!("failed to query network desired states: {e}"),
            })?;
        for nr in net_rows {
            let access_mode = nr.vlan_id.is_some()
                || nr
                    .uplink_iface
                    .as_deref()
                    .is_some_and(|v| !v.trim().is_empty())
                || nr
                    .l2_segment_id
                    .as_deref()
                    .is_some_and(|v| !v.trim().is_empty())
                || nr.migratable.unwrap_or(0) != 0
                || nr
                    .role
                    .as_deref()
                    .is_some_and(|v| !v.trim().is_empty() && v.trim() != "tenant");
            let effective_mtu = crate::fabric_planner::resolve_projected_network_mtu(
                pool,
                &nr.network_id,
                nr.overlay_type.as_deref(),
                nr.mtu,
            )
            .await
            .map_err(|error| match error {
                crate::error::ControlPlaneServiceError::InvalidArgument(reason) => {
                    invalid("mtu", reason)
                }
                other => ChvError::Internal {
                    reason: format!("failed to resolve network MTU: {other}"),
                },
            })?;
            network_configs.insert(
                nr.network_id,
                NetworkConfig {
                    cidr: nr.cidr.unwrap_or_default(),
                    gateway: nr.gateway.unwrap_or_default(),
                    firewall_policy_json: nr.firewall_rules_json,
                    vlan_id: nr.vlan_id.map(|v| v as u32),
                    uplink_iface: nr
                        .uplink_iface
                        .and_then(|v| (!v.trim().is_empty()).then_some(v)),
                    l2_segment_id: nr
                        .l2_segment_id
                        .and_then(|v| (!v.trim().is_empty()).then_some(v)),
                    mtu: effective_mtu,
                    dhcp_mode: if access_mode {
                        nr.dhcp_mode
                    } else {
                        nr.dhcp_mode.filter(|v| v != "chv")
                    },
                    migratable: nr.migratable.unwrap_or(0) != 0,
                    role: nr.role.filter(|v| v != "tenant"),
                },
            );
        }
    }

    // #1253 / ADR-022: preserve the exact v1 boot identity in the destination
    // definition. The destination runtime resolves and verifies the same
    // artifact digests before any VMM mutation; a missing/corrupt artifact is
    // a typed precondition refusal, never a configured-default substitution.
    let boot = match validate_boot_contract_identity(vm_id, &vm)? {
        ValidatedBootContract::DirectKernel {
            boot_set, cmdline, ..
        } => BootSpec::direct_kernel(boot_set, cmdline)?,
        ValidatedBootContract::Firmware { firmware } => BootSpec::firmware_v1(firmware)?,
        ValidatedBootContract::Legacy => {
            let kernel = resolve_kernel_path(kernel_path, vm.image_ref.as_deref())?;
            BootSpec {
                kernel,
                firmware: Some(firmware_path.to_string()),
                initial_disk: None,
                v1: None,
            }
        }
    };

    let storage = volume_rows
        .iter()
        .map(|v| {
            let record = nfs_records.get(&v.export_ref.clone()).ok_or_else(|| {
                invalid(
                    "nfs",
                    format!("missing nfs identity for volume {}", v.volume_id),
                )
            })?;
            Ok(StorageAttachmentRef {
                attachment_id: v.volume_id.clone(),
                storage_ref: v.volume_id.clone(),
                read_only: v.read_only.unwrap_or(false),
                size_bytes: v.capacity_bytes.and_then(|bytes| {
                    if bytes > 0 {
                        Some(bytes as u64)
                    } else {
                        None
                    }
                }),
                // Shared-storage migration never seeds a destination disk:
                // the guest data already lives on the shared NFS export.
                seed_from: None,
                backend_class: v.storage_class.clone(),
                nfs_mount_path: Some(record.mount_path.clone()),
                nfs_fsid: Some(record.fsid.clone()),
                image_type: Some(v.image_type.clone()),
                migratable: Some(v.migratable),
                direct: (v.migratable && v.storage_class.as_deref() == Some("nfs")).then_some(true),
                locator: None,
                qos: chv_hypervisor_api::DiskQos::validated_option(Some(
                    chv_hypervisor_api::DiskQos {
                        max_bytes_per_sec: v.max_bytes_per_sec,
                        max_iops: v.max_iops,
                        max_bytes_burst: v.max_bytes_burst,
                        max_iops_burst: v.max_iops_burst,
                    },
                ))
                .map_err(|reason| {
                    invalid(
                        "qos",
                        format!("volume {} disk QoS is invalid: {reason}", v.volume_id),
                    )
                })?,
            })
        })
        .collect::<Result<Vec<_>, ChvError>>()?;

    let networks = nic_rows
        .iter()
        .map(|n| {
            let config = network_configs
                .get(&n.network_id)
                .cloned()
                .unwrap_or_default();
            let ip_address = n.ip_address.clone().unwrap_or_default();
            let addressing =
                if ip_address.is_empty() && config.cidr.is_empty() && config.gateway.is_empty() {
                    None
                } else {
                    Some(NicAddressing {
                        ip_address,
                        cidr: config.cidr.clone(),
                        gateway: config.gateway.clone(),
                    })
                };
            let attachment_id = if n.nic_id != format!("{vm_id}-{}", n.network_id) {
                n.nic_id.clone()
            } else {
                format!("{vm_id}-{}", n.network_id)
            };
            NetworkAttachmentRef {
                attachment_id,
                network_ref: n.network_id.clone(),
                mac_address: Some(n.mac_address.clone().unwrap_or_default()),
                addressing,
                firewall_policy_json: config
                    .firewall_policy_json
                    .filter(|policy| !policy.trim().is_empty()),
                l2: NetworkAttachmentL2 {
                    vlan_id: config.vlan_id,
                    uplink_iface: config.uplink_iface,
                    l2_segment_id: config.l2_segment_id,
                    mtu: config.mtu,
                    dhcp_mode: config.dhcp_mode,
                    migratable: config.migratable,
                    role: config.role,
                }
                .normalize(),
            }
        })
        .collect::<Vec<_>>();

    let requested_power_state = match vm.desired_power_state.as_deref().unwrap_or("Running") {
        "Running" => RequestedPowerState::Running,
        "Stopped" => RequestedPowerState::Stopped,
        "Paused" => RequestedPowerState::Paused,
        other => {
            return Err(invalid(
                "desired_power_state",
                format!("must be Running, Stopped, or Paused, got {other:?}"),
            ))
        }
    };

    let memory_hugepages_effective = vm.hv_memory_hugepages.unwrap_or(global.memory_hugepages);
    let memory_hugepage_size_bytes = match vm.hv_memory_hugepage_size_bytes {
        Some(size) if size > 0 => Some(size as u64),
        Some(size) => {
            return Err(invalid(
                "memory_hugepage_size_bytes",
                format!("persisted hugepage size {size} must be positive"),
            ))
        }
        None => None,
    };
    if memory_hugepage_size_bytes.is_some() && !memory_hugepages_effective {
        return Err(invalid(
            "memory_hugepage_size_bytes",
            "memory_hugepage_size_bytes requires effective memory_hugepages=true".to_string(),
        ));
    }
    let memory_bytes = vm.memory_bytes.unwrap_or(0).max(0) as u64;
    crate::hugepage::validate_vm_hugepage_policy_fields(
        Some(memory_hugepages_effective),
        memory_hugepage_size_bytes,
        memory_bytes,
        "",
    )?;
    let tuning = HypervisorTuning {
        cpu_nested: Some(vm.hv_cpu_nested.unwrap_or(global.cpu_nested)),
        cpu_amx: Some(vm.hv_cpu_amx.unwrap_or(global.cpu_amx)),
        cpu_kvm_hyperv: Some(vm.hv_cpu_kvm_hyperv.unwrap_or(global.cpu_kvm_hyperv)),
        memory_mergeable: Some(vm.hv_memory_mergeable.unwrap_or(global.memory_mergeable)),
        memory_hugepages: Some(memory_hugepages_effective),
        memory_hugepage_size_bytes,
        memory_shared: Some(vm.hv_memory_shared.unwrap_or(global.memory_shared)),
        memory_prefault: Some(vm.hv_memory_prefault.unwrap_or(global.memory_prefault)),
        iommu: Some(vm.hv_iommu.unwrap_or(global.iommu)),
        rng_src: Some(vm.hv_rng_src.unwrap_or_else(|| global.rng_src.clone())),
        watchdog: Some(vm.hv_watchdog.unwrap_or(global.watchdog)),
        landlock_enable: Some(vm.hv_landlock_enable.unwrap_or(global.landlock_enable)),
        // Destination standby parity: the migration destination runtime is
        // serial-off; the canonical staged definition records that explicitly.
        serial_mode: Some("Off".to_string()),
        console_mode: Some(
            vm.hv_console_mode
                .unwrap_or_else(|| global.console_mode.clone()),
        ),
        pvpanic: Some(vm.hv_pvpanic.unwrap_or(global.pvpanic)),
        tpm_type: vm
            .hv_tpm_type
            .clone()
            .or_else(|| global.tpm_type.clone())
            .or_else(|| chv_common::hypervisor::DEFAULT_TPM_TYPE.map(|s| s.to_string())),
        tpm_socket_path: vm
            .hv_tpm_socket_path
            .clone()
            .or_else(|| global.tpm_socket_path.clone())
            .or_else(|| chv_common::hypervisor::DEFAULT_TPM_SOCKET_PATH.map(|s| s.to_string())),
    };
    if tuning.iommu == Some(true) && tuning.memory_shared != Some(true) {
        return Err(invalid(
            "hypervisor_overrides",
            "iommu=true requires memory_shared=true",
        ));
    }

    let labels: BTreeMap<String, String> = match vm.labels.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str(raw).map_err(|e| ChvError::Internal {
                reason: format!("failed to parse vm labels for {vm_id}: {e}"),
            })?
        }
        _ => BTreeMap::new(),
    };
    let display_name = vm.display_name.clone().unwrap_or_else(|| vm_id.to_string());
    let platform_uuid = match vm.platform_uuid.clone() {
        Some(platform_uuid) => {
            chv_common::platform::validate_platform_uuid(&platform_uuid)
                .map_err(|reason| invalid("platform_uuid", reason))?;
            platform_uuid
        }
        None => {
            let resource_id = ResourceId::new(vm_id.to_string())
                .map_err(|error| invalid("vm_id", error.to_string()))?;
            DesiredStateRepository::new(pool.clone())
                .ensure_vm_platform_uuid(&resource_id)
                .await
                .map_err(|error| ChvError::Internal {
                    reason: format!("failed to ensure platform_uuid for {vm_id}: {error}"),
                })?
        }
    };
    chv_common::platform::validate_platform_serial_number(vm_id)
        .map_err(|reason| invalid("vm_id", reason))?;
    let compute = ComputeSpec::new(
        vm.cpu_count.unwrap_or(1) as u32,
        vm.memory_bytes.unwrap_or(512 * 1024 * 1024) as u64,
    )?;
    let balloon = crate::orchestrator::decode_persisted_balloon(
        vm_id,
        compute.memory_bytes,
        vm.balloon_enabled,
        vm.balloon_size_bytes,
        vm.balloon_deflate_on_oom,
        vm.balloon_free_page_reporting,
    )?;
    let definition = VmDefinition {
        balloon,
        id: VmId::new(vm_id)?,
        name: display_name.clone(),
        display_name: Some(display_name),
        description: vm.description.clone(),
        labels,
        boot,
        compute,
        storage,
        networks,
        requested_power_state,
        observed_power_state: ObservedPowerState::Unknown,
        resource_version: ResourceVersion::ONE,
        cloud_init_userdata: vm.cloud_init_userdata.clone(),
        hypervisor_tuning: Some(tuning),
        vsock: vm
            .vsock_enabled
            .unwrap_or(false)
            .then_some(VsockDeviceSpec { enabled: true }),
        platform: Some(PlatformIdentity::new(platform_uuid)),
        media: Vec::new(),
        boot_order: Vec::new(),
    };
    definition.validate()?;
    cellhv_core_types::validate_migration_definition(&definition, "local").map_err(|error| {
        match error {
            ChvError::Precondition { code, reason } => ChvError::Precondition { code, reason },
            other => ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: other.to_string(),
            },
        }
    })?;
    let serialized = serde_json::to_string(&definition).map_err(|e| ChvError::Internal {
        reason: format!("failed to serialize canonical Core destination VmDefinition: {e}"),
    })?;
    Ok((definition, serialized))
}

/// Parse and validate a persisted canonical `VmDefinition` JSON payload.
pub(crate) fn parse_core_vm_definition(bytes: &[u8]) -> Result<VmDefinition, ChvError> {
    let definition: VmDefinition =
        serde_json::from_slice(bytes).map_err(|e| ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!("invalid canonical Core VmDefinition payload: {e}"),
        })?;
    definition.validate()?;
    cellhv_core_types::validate_migration_definition(&definition, "local").map_err(|error| {
        match error {
            ChvError::Precondition { code, reason } => ChvError::Precondition { code, reason },
            other => ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: other.to_string(),
            },
        }
    })?;
    Ok(definition)
}

pub(crate) const CORE_MIGRATION_PREFLIGHT_SCHEMA_VERSION: u32 = 1;

/// Persisted side-effect-free Core migration preflight evidence.
///
/// Stored in `migrations.preflight_report_json`, which is part of the
/// immutable Core fence set. It carries the canonical destination
/// `VmDefinition` JSON plus every fence selected by synchronous read-only
/// preflight so retry/replay/restart can reuse them without re-observing live
/// Core versions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CoreMigrationPreflightReport {
    pub schema_version: u32,
    pub destination_vm_definition_json: String,
    pub expected_placement_generation: u64,
    pub source_expected_vm_version: u64,
    pub destination_expected_vm_version: u64,
    pub handoff_epoch: u64,
}

impl CoreMigrationPreflightReport {
    pub(crate) fn new(
        destination_vm_definition_json: String,
        expected_placement_generation: u64,
        source_expected_vm_version: u64,
        destination_expected_vm_version: u64,
        handoff_epoch: u64,
    ) -> Self {
        Self {
            schema_version: CORE_MIGRATION_PREFLIGHT_SCHEMA_VERSION,
            destination_vm_definition_json,
            expected_placement_generation,
            source_expected_vm_version,
            destination_expected_vm_version,
            handoff_epoch,
        }
    }

    pub(crate) fn to_json(&self) -> Result<String, ChvError> {
        serde_json::to_string(self).map_err(|e| ChvError::Internal {
            reason: format!("failed to serialize Core migration preflight report: {e}"),
        })
    }

    pub(crate) fn parse(json: &str) -> Result<Self, ChvError> {
        let report: Self = serde_json::from_str(json).map_err(|e| ChvError::Precondition {
            code: "MIGRATION_PRECONDITION_FAILED".to_string(),
            reason: format!("invalid persisted Core migration preflight report: {e}"),
        })?;
        if report.schema_version != CORE_MIGRATION_PREFLIGHT_SCHEMA_VERSION {
            return Err(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: format!(
                    "unsupported Core migration preflight report schema version {}",
                    report.schema_version
                ),
            });
        }
        if report.expected_placement_generation == 0
            || report.source_expected_vm_version == 0
            || report.destination_expected_vm_version == 0
            || report.handoff_epoch == 0
        {
            return Err(ChvError::Precondition {
                code: "MIGRATION_PRECONDITION_FAILED".to_string(),
                reason: "persisted Core migration preflight report has a non-positive fence"
                    .to_string(),
            });
        }
        Ok(report)
    }

    pub(crate) fn destination_definition(&self) -> Result<VmDefinition, ChvError> {
        parse_core_vm_definition(self.destination_vm_definition_json.as_bytes())
    }
}

/// Deterministic Core role and cancel operation identities derived from one
/// durable CP migration id (`mig-<operation_id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoreOperationIds {
    pub source: String,
    pub destination: String,
    pub cancel_source: String,
    pub cancel_destination: String,
}

pub(crate) fn core_operation_ids(migration_id: &str) -> Result<CoreOperationIds, ChvError> {
    let migration_id = MigrationId::new(migration_id)?;
    Ok(CoreOperationIds {
        source: migration_operation_id(&migration_id, MigrationRole::Source)?
            .as_str()
            .to_string(),
        destination: migration_operation_id(&migration_id, MigrationRole::Destination)?
            .as_str()
            .to_string(),
        cancel_source: migration_cancel_operation_id(&migration_id, MigrationRole::Source)?
            .as_str()
            .to_string(),
        cancel_destination: migration_cancel_operation_id(
            &migration_id,
            MigrationRole::Destination,
        )?
        .as_str()
        .to_string(),
    })
}

/// Known durable migration phases across both lanes.
pub(crate) const MIGRATION_PHASE_PREFLIGHT_PASSED: &str = "PreflightPassed";

/// Persisted Core migration row revalidated against its immutable fences and
/// canonical preflight report. Executor/replay/recovery/reaper all reuse this
/// validation instead of re-reading live Core VM versions.
#[derive(Debug, Clone)]
pub(crate) struct ValidatedCoreMigrationRow {
    pub report: CoreMigrationPreflightReport,
    pub report_json: String,
    pub definition: VmDefinition,
    pub operation_ids: CoreOperationIds,
    pub source_expected_vm_version: u64,
    pub destination_expected_vm_version: u64,
    pub placement_generation: u64,
    pub handoff_epoch: u64,
    pub source_observed_at_ms: i64,
    pub destination_observed_at_ms: i64,
    /// Global control-plane lifecycle generation of the migration operation
    /// (`operations.desired_generation`). Loaded durably by
    /// [`load_validated_core_migration_row`]; `None` for the pure intrinsics
    /// validator and for callers that never dispatch/observe/converge.
    pub migration_generation: Option<u64>,
}

impl ValidatedCoreMigrationRow {
    /// Require the migration operation's positive global desired generation.
    ///
    /// Core dispatch, observation identity, and completion convergence must
    /// use this single global generation domain. Missing or non-positive
    /// durable state fails closed rather than silently substituting the
    /// placement generation (a different domain).
    pub(crate) fn require_migration_generation(&self) -> Result<u64, ChvError> {
        self.migration_generation
            .filter(|generation| *generation > 0)
            .ok_or_else(|| {
                core_row_violation(
                    "MIGRATION_CORE_FENCE_MISMATCH",
                    format!(
                        "Core migration operation for VM {} has no positive global desired_generation; refusing to mix generation domains",
                        self.definition.id.as_str()
                    ),
                )
            })
    }
}

fn core_row_violation(code: &str, reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: code.to_string(),
        reason: reason.into(),
    }
}

/// Validate the intrinsic integrity and immutable fences of a persisted Core
/// migration row. Errors carry stable codes so callers can map them to their
/// surface without re-implementing the checks:
/// - `MIGRATION_CORE_LANE_MISMATCH`: row is not on the Core lane;
/// - `MIGRATION_CORE_ACCEPT_INCOMPLETE`: row is still `Pending`;
/// - `MIGRATION_CORE_FENCE_MISMATCH`: any fence/report/identity disagreement.
pub(crate) fn validate_persisted_core_migration_row(
    row: &MigrationRecord,
) -> Result<ValidatedCoreMigrationRow, ChvError> {
    if row.migration_lane != MIGRATION_LANE_CORE {
        return Err(core_row_violation(
            "MIGRATION_CORE_LANE_MISMATCH",
            format!(
                "persisted migration {} is not on the Core lane",
                row.migration_id
            ),
        ));
    }
    let operation_id =
        OperationId::new(row.operation_id.clone()).map_err(|e| ChvError::Internal {
            reason: format!("invalid persisted operation id: {e}"),
        })?;
    if row.migration_id != format!("mig-{}", operation_id) {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core migration id does not match its operation id",
        ));
    }
    if row.phase == "Pending" {
        return Err(core_row_violation(
            "MIGRATION_CORE_ACCEPT_INCOMPLETE",
            "persisted Core migration row is still Pending",
        ));
    }
    if !matches!(
        row.phase.as_str(),
        MIGRATION_PHASE_PREFLIGHT_PASSED
            | "Prepared"
            | "Transferring"
            | "Cutover"
            | "Activating"
            | "Completed"
            | "Failed"
            | "RolledBack"
            | "NeedsAttention"
    ) {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            format!("persisted Core migration has unknown phase {:?}", row.phase),
        ));
    }
    if row.mode != "shared_storage_memory" {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core migration row is not shared_storage_memory",
        ));
    }
    let report_json = row.preflight_report_json.as_deref().ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core migration has no preflight report",
        )
    })?;
    let report = CoreMigrationPreflightReport::parse(report_json)?;
    let definition = report.destination_definition()?;
    if definition.id.as_str() != row.vm_id.as_str() {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted destination definition names a different VM",
        ));
    }
    let source_version = row.source_expected_vm_version.ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row lacks source version",
        )
    })?;
    let destination_version = row.destination_expected_vm_version.ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row lacks destination version",
        )
    })?;
    let placement_generation = row.core_placement_generation.ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row lacks placement generation",
        )
    })?;
    let handoff_epoch = row.core_handoff_epoch.ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row lacks handoff epoch",
        )
    })?;
    if source_version <= 0
        || destination_version <= 0
        || placement_generation <= 0
        || handoff_epoch <= 0
    {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row has a non-positive fence",
        ));
    }
    if report.source_expected_vm_version != source_version as u64
        || report.destination_expected_vm_version != destination_version as u64
        || report.expected_placement_generation != placement_generation as u64
        || report.handoff_epoch != handoff_epoch as u64
    {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core report fences disagree with row",
        ));
    }
    let expected_ids = core_operation_ids(&row.migration_id)?;
    if row.source_core_operation_id.as_deref() != Some(expected_ids.source.as_str())
        || row.destination_core_operation_id.as_deref() != Some(expected_ids.destination.as_str())
        || row.cancel_source_core_operation_id.as_deref()
            != Some(expected_ids.cancel_source.as_str())
        || row.cancel_destination_core_operation_id.as_deref()
            != Some(expected_ids.cancel_destination.as_str())
    {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core role operation ids are not deterministic for this migration",
        ));
    }
    let source_observed_at_ms = row.source_observed_at_ms.ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row lacks source observation",
        )
    })?;
    let destination_observed_at_ms = row.destination_observed_at_ms.ok_or_else(|| {
        core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core row lacks destination observation",
        )
    })?;
    if source_observed_at_ms <= 0 || destination_observed_at_ms <= 0 {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core observations are not positive",
        ));
    }
    if row.source_node_id == row.destination_node_id
        || row.source_node_id.is_empty()
        || row.destination_node_id.is_empty()
        || row.vm_id.is_empty()
    {
        return Err(core_row_violation(
            "MIGRATION_CORE_FENCE_MISMATCH",
            "persisted Core migration node/VM identity is invalid",
        ));
    }
    Ok(ValidatedCoreMigrationRow {
        report,
        report_json: report_json.to_string(),
        definition,
        operation_ids: expected_ids,
        source_expected_vm_version: source_version as u64,
        destination_expected_vm_version: destination_version as u64,
        placement_generation: placement_generation as u64,
        handoff_epoch: handoff_epoch as u64,
        source_observed_at_ms,
        destination_observed_at_ms,
        migration_generation: None,
    })
}

/// Validate a persisted Core migration row and load its migration operation's
/// durable global `desired_generation`.
///
/// The placement generation and the lifecycle generation are distinct
/// domains: `core_placement_generation` fences volume placement and handoff,
/// while the migration operation's global generation is the one CP dispatch,
/// Core observation identity, and observed-state convergence share.
pub(crate) async fn load_validated_core_migration_row(
    pool: &StorePool,
    row: &MigrationRecord,
) -> Result<ValidatedCoreMigrationRow, ChvError> {
    let mut validated = validate_persisted_core_migration_row(row)?;
    let raw: Option<i64> =
        sqlx::query_scalar("SELECT desired_generation FROM operations WHERE operation_id = ?")
            .bind(&row.operation_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ChvError::Internal {
                reason: format!(
                    "failed to read desired_generation for Core migration operation {}: {e}",
                    row.operation_id
                ),
            })?
            .flatten();
    validated.migration_generation = raw
        .and_then(|generation| u64::try_from(generation).ok())
        .filter(|generation| *generation > 0);
    validated.require_migration_generation()?;
    Ok(validated)
}

/// Expected identity/fence binding for a Core migration observation read.
///
/// Every field comes from the immutable persisted CP Core migration row plus
/// the request envelope; the validator refuses any response that does not
/// match all of them exactly (fail closed, never a legacy fallback).
#[derive(Debug, Clone)]
pub(crate) struct MigrationObservationExpectation<'a> {
    pub node_id: &'a str,
    pub operation_id: &'a str,
    pub kind: proto::CoreOperationKind,
    pub subject_id: &'a str,
    pub generation: u64,
    pub migration_id: &'a str,
    pub role: proto::MigrationRole,
    pub peer_node_id: &'a str,
    /// The role's deterministic migrate operation id (the durable Core
    /// record's `operation_id`). For a cancel read this is the *target* role
    /// operation id; the cancel operation id is derived by the caller.
    pub migration_core_operation_id: &'a str,
    /// The Core operation id the journal observation must echo (the role
    /// operation id for role reads, the cancel operation id for cancel reads).
    pub journal_core_operation_id: &'a str,
    pub placement_generation: u64,
    pub handoff_epoch: u64,
}

/// A strictly validated Core migration observation.
#[derive(Debug, Clone)]
pub(crate) struct ValidatedMigrationObservation {
    pub operation_state: proto::CoreOperationState,
    pub operation_error_code: String,
    pub operation_error_message: String,
    pub observation: proto::MigrationObservation,
    pub local_phase: cellhv_core_types::MigrationPhase,
}

fn observation_invalid(reason: impl Into<String>) -> ChvError {
    ChvError::Precondition {
        code: "MIGRATION_OBSERVATION_INVALID".to_string(),
        reason: reason.into(),
    }
}

fn validate_optional_timestamp(field: &str, value: &str) -> Result<(), ChvError> {
    if value.is_empty() {
        return Ok(());
    }
    if chv_common::datetime::parse_rfc3339(value).is_err() {
        return Err(observation_invalid(format!(
            "Core migration observation {field} is not a valid RFC3339 timestamp: {value:?}"
        )));
    }
    Ok(())
}

fn proto_migration_role_matches(value: i32, expected: proto::MigrationRole) -> bool {
    proto::MigrationRole::try_from(value)
        .map(|role| role == expected)
        .unwrap_or(false)
}

/// Strictly validate one `GetOperationStatus` response for a Core migration
/// read. Any missing, mismatched, unknown, legacy-unsupported, or malformed
/// field is refused; only an exact `AVAILABLE` observation bound to the
/// persisted identity/fences is accepted as proof.
pub(crate) fn validate_migration_operation_response(
    response: &proto::GetOperationStatusResponse,
    expected: &MigrationObservationExpectation<'_>,
) -> Result<ValidatedMigrationObservation, ChvError> {
    let result = response
        .result
        .as_ref()
        .ok_or_else(|| observation_invalid("Core migration observation omitted result meta"))?;
    if !result.status.eq_ignore_ascii_case("ok") {
        return Err(observation_invalid(format!(
            "Core migration observation returned non-ok status {:?}",
            result.status
        )));
    }
    if result.operation_id != expected.operation_id {
        return Err(observation_invalid(format!(
            "Core migration observation echoed external operation_id {:?}, expected {:?}",
            result.operation_id, expected.operation_id
        )));
    }
    if response.node_id != expected.node_id {
        return Err(observation_invalid(format!(
            "Core migration observation node identity mismatch: got {:?}, expected {:?}",
            response.node_id, expected.node_id
        )));
    }
    let operation = response.operation.as_ref().ok_or_else(|| {
        observation_invalid("Core migration observation omitted journal operation observation")
    })?;
    if operation.core_operation_id != expected.journal_core_operation_id {
        return Err(observation_invalid(format!(
            "Core migration journal operation id mismatch: got {:?}, expected {:?}",
            operation.core_operation_id, expected.journal_core_operation_id
        )));
    }
    if operation.external_operation_id != expected.operation_id
        || operation.kind != expected.kind as i32
        || operation.subject_id != expected.subject_id
        || operation.generation != expected.generation
    {
        return Err(observation_invalid(
            "Core migration journal observation identity does not match the request",
        ));
    }
    let operation_state = proto::CoreOperationState::try_from(operation.state).map_err(|_| {
        observation_invalid(format!(
            "Core migration journal observation returned unknown state {}",
            operation.state
        ))
    })?;
    if operation_state == proto::CoreOperationState::Unspecified {
        return Err(observation_invalid(
            "Core migration journal observation returned UNSPECIFIED state",
        ));
    }

    let observation = response.migration.as_ref().ok_or_else(|| {
        observation_invalid("Core migration observation omitted durable migration observation")
    })?;
    let state = proto::MigrationObservationState::try_from(observation.state).map_err(|_| {
        observation_invalid(format!(
            "Core migration observation returned unknown state {}",
            observation.state
        ))
    })?;
    if state != proto::MigrationObservationState::Available {
        return Err(observation_invalid(format!(
            "Core migration observation is not AVAILABLE: {:?}",
            state
        )));
    }
    if observation.migration_id != expected.migration_id {
        return Err(observation_invalid(format!(
            "Core migration observation migration_id mismatch: got {:?}, expected {:?}",
            observation.migration_id, expected.migration_id
        )));
    }
    if !proto_migration_role_matches(observation.role, expected.role) {
        return Err(observation_invalid(format!(
            "Core migration observation role mismatch: got {}, expected {:?}",
            observation.role, expected.role as i32
        )));
    }
    if observation.core_operation_id != expected.migration_core_operation_id {
        return Err(observation_invalid(format!(
            "Core migration observation role operation id mismatch: got {:?}, expected {:?}",
            observation.core_operation_id, expected.migration_core_operation_id
        )));
    }
    if observation.vm_id != expected.subject_id {
        return Err(observation_invalid(format!(
            "Core migration observation vm_id mismatch: got {:?}, expected {:?}",
            observation.vm_id, expected.subject_id
        )));
    }
    if observation.peer_node_id != expected.peer_node_id {
        return Err(observation_invalid(format!(
            "Core migration observation peer_node_id mismatch: got {:?}, expected {:?}",
            observation.peer_node_id, expected.peer_node_id
        )));
    }
    if observation.placement_generation != expected.placement_generation
        || observation.handoff_epoch != expected.handoff_epoch
    {
        return Err(observation_invalid(format!(
            "Core migration observation fences mismatch: got placement={} epoch={}, expected \
             placement={} epoch={}",
            observation.placement_generation,
            observation.handoff_epoch,
            expected.placement_generation,
            expected.handoff_epoch
        )));
    }
    let local_phase =
        cellhv_core_types::MigrationPhase::parse(&observation.local_phase).map_err(|_| {
            observation_invalid(format!(
                "Core migration observation returned unknown local_phase {:?}",
                observation.local_phase
            ))
        })?;
    let terminal_consistent = observation.terminal == !observation.terminal_at.is_empty();
    if !terminal_consistent {
        return Err(observation_invalid(
            "Core migration observation terminal flag disagrees with terminal_at",
        ));
    }
    if observation.active && observation.terminal {
        return Err(observation_invalid(
            "Core migration observation is both active and terminal",
        ));
    }
    for (field, value) in [
        (
            "intent_recorded_at",
            observation.intent_recorded_at.as_str(),
        ),
        ("intent_cleared_at", observation.intent_cleared_at.as_str()),
        ("send_invoked_at", observation.send_invoked_at.as_str()),
        ("receiver_ready_at", observation.receiver_ready_at.as_str()),
        (
            "receive_started_at",
            observation.receive_started_at.as_str(),
        ),
        (
            "receive_completed_at",
            observation.receive_completed_at.as_str(),
        ),
        (
            "cutover_observed_at",
            observation.cutover_observed_at.as_str(),
        ),
        (
            "activation_observed_at",
            observation.activation_observed_at.as_str(),
        ),
        ("activated_at", observation.activated_at.as_str()),
        (
            "resolution_recorded_at",
            observation.resolution_recorded_at.as_str(),
        ),
        ("terminal_at", observation.terminal_at.as_str()),
    ] {
        validate_optional_timestamp(field, value)?;
    }
    if observation.intent_cleared_at.is_empty() != observation.intent_clear_reason.is_empty() {
        return Err(observation_invalid(
            "Core migration observation intent_cleared_at and intent_clear_reason must be paired",
        ));
    }
    if observation.refusal_code.is_empty() != observation.refusal_reason.is_empty() {
        return Err(observation_invalid(
            "Core migration observation refusal_code and refusal_reason must be paired",
        ));
    }
    if matches!(
        local_phase,
        cellhv_core_types::MigrationPhase::Refused
            | cellhv_core_types::MigrationPhase::CleanupPending
            | cellhv_core_types::MigrationPhase::NeedsAttention
    ) && (observation.refusal_code.is_empty() || observation.refusal_reason.is_empty())
    {
        return Err(observation_invalid(format!(
            "Core migration observation phase {:?} requires paired refusal evidence",
            local_phase
        )));
    }
    if observation.resolution_completed
        && (observation.resolution_note.is_empty() || observation.resolution_recorded_at.is_empty())
    {
        return Err(observation_invalid(
            "Core migration observation claims completed resolution without note/timestamp",
        ));
    }
    if observation.resolution_completed
        && local_phase != cellhv_core_types::MigrationPhase::Completed
    {
        return Err(observation_invalid(format!(
            "Core migration observation claims completed resolution in phase {:?}",
            local_phase
        )));
    }

    let ids = core_operation_ids(expected.migration_id)?;
    for cancel in &observation.cancellations {
        if cancel.operation_id.is_empty()
            || cancel.migration_id != expected.migration_id
            || cancel.vm_id != expected.subject_id
            || cancel.placement_generation != expected.placement_generation
            || cancel.handoff_epoch != expected.handoff_epoch
        {
            return Err(observation_invalid(
                "Core migration cancellation observation identity/fences mismatch",
            ));
        }
        let target_role = proto::MigrationRole::try_from(cancel.target_role).map_err(|_| {
            observation_invalid(format!(
                "Core migration cancellation observation has unknown target_role {}",
                cancel.target_role
            ))
        })?;
        let (expected_operation, expected_cancel) = match target_role {
            proto::MigrationRole::Source => (&ids.source, &ids.cancel_source),
            proto::MigrationRole::Destination => (&ids.destination, &ids.cancel_destination),
            proto::MigrationRole::Unspecified => {
                return Err(observation_invalid(
                    "Core migration cancellation observation has UNSPECIFIED target_role",
                ))
            }
        };
        if cancel.target_operation_id != *expected_operation
            || cancel.operation_id != *expected_cancel
        {
            return Err(observation_invalid(
                "Core migration cancellation observation operation ids are not deterministic",
            ));
        }
        if cancel.requested_at.is_empty() {
            return Err(observation_invalid(
                "Core migration cancellation observation has no requested_at",
            ));
        }
        validate_optional_timestamp("cancellation.requested_at", &cancel.requested_at)?;
        validate_optional_timestamp("cancellation.consumed_at", &cancel.consumed_at)?;
        match cancel.outcome.as_str() {
            "" => {}
            "pre_send_rollback" | "post_send_forward" | "needs_attention" => {
                if cancel.consumed_at.is_empty() {
                    return Err(observation_invalid(
                        "Core migration cancellation outcome is recorded without consumed_at",
                    ));
                }
            }
            other => {
                return Err(observation_invalid(format!(
                    "Core migration cancellation observation has unknown outcome {other:?}"
                )))
            }
        }
    }

    if let Some(fence) = observation.start_fence.as_ref() {
        if fence.migration_id != expected.migration_id || fence.operation_id.is_empty() {
            return Err(observation_invalid(
                "Core migration start-fence observation identity mismatch",
            ));
        }
        let fence_role = proto::MigrationRole::try_from(fence.role).map_err(|_| {
            observation_invalid(format!(
                "Core migration start-fence observation has unknown role {}",
                fence.role
            ))
        })?;
        if fence_role == proto::MigrationRole::Unspecified {
            return Err(observation_invalid(
                "Core migration start-fence observation has UNSPECIFIED role",
            ));
        }
        if fence_role != expected.role {
            return Err(observation_invalid(
                "Core migration start-fence observation role does not match the inspected record",
            ));
        }
        if fence.operation_id != expected.migration_core_operation_id {
            return Err(observation_invalid(
                "Core migration start-fence observation operation id is not deterministic",
            ));
        }
        cellhv_core_types::MigrationPhase::parse(&fence.phase).map_err(|_| {
            observation_invalid(format!(
                "Core migration start-fence observation has unknown phase {:?}",
                fence.phase
            ))
        })?;
        match fence.restart_class.as_str() {
            "presend"
            | "sendinvokedambiguous"
            | "precutover"
            | "postcutover"
            | "postcutoverobserved" => {}
            other => {
                return Err(observation_invalid(format!(
                    "Core migration start-fence observation has unknown restart_class {other:?}"
                )))
            }
        }
        if fence.reason.trim().is_empty() {
            return Err(observation_invalid(
                "Core migration start-fence observation has an empty reason",
            ));
        }
    }

    Ok(ValidatedMigrationObservation {
        operation_state,
        operation_error_code: operation.error_code.clone(),
        operation_error_message: operation.error_message.clone(),
        observation: observation.clone(),
        local_phase,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use cellhv_core_types::{
        BootSpec, ComputeSpec, HypervisorTuning, NetworkAttachmentRef, ObservedPowerState,
        RequestedPowerState, ResourceVersion, StorageAttachmentRef, VmDefinition, VmId,
    };
    use chv_controlplane_store::test_util::TestDb;
    use chv_controlplane_store::MigrationRecord;
    use control_plane_node_api::control_plane_node_api as proto;
    use std::collections::BTreeMap;

    pub(crate) fn core_migration_test_definition(vm_id: &str) -> VmDefinition {
        VmDefinition {
            balloon: None,
            id: VmId::new(vm_id).unwrap(),
            name: vm_id.to_string(),
            display_name: Some(vm_id.to_string()),
            description: None,
            labels: BTreeMap::new(),
            boot: BootSpec::new("/var/lib/chv/kernels/vmlinux").unwrap(),
            compute: ComputeSpec::new(1, 512 * 1024 * 1024).unwrap(),
            storage: vec![StorageAttachmentRef {
                attachment_id: "disk-0".to_string(),
                storage_ref: "vol-1".to_string(),
                read_only: false,
                size_bytes: Some(1024),
                seed_from: None,
                backend_class: Some("nfs".to_string()),
                nfs_mount_path: Some("/mnt/chv-shared".to_string()),
                nfs_fsid: Some("00000000000000ab".to_string()),
                image_type: Some("raw".to_string()),
                migratable: Some(true),
                direct: Some(true),
                locator: None,
                qos: None,
            }],
            networks: Vec::<NetworkAttachmentRef>::new(),
            requested_power_state: RequestedPowerState::Running,
            observed_power_state: ObservedPowerState::Unknown,
            resource_version: ResourceVersion::ONE,
            cloud_init_userdata: None,
            hypervisor_tuning: Some(HypervisorTuning {
                memory_shared: Some(true),
                ..Default::default()
            }),
            vsock: None,
            platform: None,
            media: Vec::new(),
            boot_order: Vec::new(),
        }
    }

    pub(crate) fn core_migration_test_row(vm_id: &str) -> MigrationRecord {
        let operation_id = format!("MigrateVm-{vm_id}");
        let migration_id = format!("mig-{operation_id}");
        let definition = core_migration_test_definition(vm_id);
        let report = CoreMigrationPreflightReport::new(
            serde_json::to_string(&definition).unwrap(),
            7,
            11,
            1,
            8,
        )
        .to_json()
        .unwrap();
        let ids = core_operation_ids(&migration_id).unwrap();
        MigrationRecord {
            migration_id,
            operation_id,
            vm_id: vm_id.to_string(),
            source_node_id: "node-a".to_string(),
            destination_node_id: "node-b".to_string(),
            phase: "PreflightPassed".to_string(),
            started_at: "2026-12-25T00:00:00Z".to_string(),
            updated_at: "2026-12-25T00:00:00Z".to_string(),
            completed_at: None,
            error_message: None,
            cancel_requested_at: None,
            reaper_resume_state: None,
            interrupted_from_phase: None,
            interrupted_at: None,
            agent_cancel_pending: 0,
            agent_cancel_confirmed_at: None,
            agent_cancel_attempts: 0,
            agent_cancel_last_error: None,
            mode: "shared_storage_memory".to_string(),
            cutover_at: None,
            blackout_guest_ms: None,
            blackout_clock_verified: 0,
            preflight_report_json: Some(report),
            intent_recorded_at: None,
            send_invoked_at: None,
            migration_lane: "core".to_string(),
            source_expected_vm_version: Some(11),
            destination_expected_vm_version: Some(1),
            core_placement_generation: Some(7),
            core_handoff_epoch: Some(8),
            source_core_operation_id: Some(ids.source),
            destination_core_operation_id: Some(ids.destination),
            cancel_source_core_operation_id: Some(ids.cancel_source),
            cancel_destination_core_operation_id: Some(ids.cancel_destination),
            source_observed_at_ms: Some(1000),
            destination_observed_at_ms: Some(1000),
            destination_receiver_ready_at: None,
            destination_activation_observed_at: None,
            destination_promoted_at: None,
            core_cleanup_pending: 0,
            core_cleanup_error: None,
            core_cancel_state: "none".to_string(),
            core_cancel_observed_at: None,
        }
    }

    fn expect_core_code(err: ChvError, code: &str) {
        match err {
            ChvError::Precondition { code: actual, .. } => assert_eq!(actual, code),
            other => panic!("expected precondition {code}, got {other:?}"),
        }
    }

    #[test]
    fn persisted_core_row_validates_all_fences_and_canonical_definition() {
        let row = core_migration_test_row("vm-core-validate");
        let validated = validate_persisted_core_migration_row(&row).expect("valid Core row");
        assert_eq!(validated.source_expected_vm_version, 11);
        assert_eq!(validated.destination_expected_vm_version, 1);
        assert_eq!(validated.placement_generation, 7);
        assert_eq!(validated.handoff_epoch, 8);
        assert_eq!(validated.definition.id.as_str(), "vm-core-validate");
        assert_eq!(
            validated.operation_ids.destination,
            "migration:mig-MigrateVm-vm-core-validate:destination"
        );
        assert!(validated.report.destination_definition().is_ok());
    }

    #[tokio::test]
    async fn persisted_core_row_generation_loader_requires_positive_operation_generation() {
        let test_db = TestDb::new().await;
        let row = core_migration_test_row("vm-core-load-generation");
        let pure = validate_persisted_core_migration_row(&row).expect("pure validation");
        assert_eq!(pure.migration_generation, None);
        expect_core_code(
            pure.require_migration_generation().unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        // Missing operation row fails closed rather than falling back to the
        // placement generation.
        expect_core_code(
            load_validated_core_migration_row(&test_db.pool, &row)
                .await
                .unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        sqlx::query(
            r#"INSERT INTO operations
               (operation_id, idempotency_key, resource_kind, resource_id,
                operation_type, status, desired_generation, requested_at)
               VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running', NULL,
                       strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
        )
        .bind(&row.operation_id)
        .bind(format!("idem-{}", row.operation_id))
        .bind(&row.vm_id)
        .execute(&test_db.pool)
        .await
        .unwrap();
        expect_core_code(
            load_validated_core_migration_row(&test_db.pool, &row)
                .await
                .unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        for invalid in [0i64, -7] {
            sqlx::query("UPDATE operations SET desired_generation = ? WHERE operation_id = ?")
                .bind(invalid)
                .bind(&row.operation_id)
                .execute(&test_db.pool)
                .await
                .unwrap();
            expect_core_code(
                load_validated_core_migration_row(&test_db.pool, &row)
                    .await
                    .unwrap_err(),
                "MIGRATION_CORE_FENCE_MISMATCH",
            );
        }

        sqlx::query("UPDATE operations SET desired_generation = 9000 WHERE operation_id = ?")
            .bind(&row.operation_id)
            .execute(&test_db.pool)
            .await
            .unwrap();
        let loaded = load_validated_core_migration_row(&test_db.pool, &row)
            .await
            .expect("positive global generation loads");
        assert_eq!(loaded.placement_generation, 7);
        assert_eq!(loaded.migration_generation, Some(9000));
        assert_eq!(loaded.require_migration_generation().unwrap(), 9000);
    }

    #[test]
    fn persisted_core_row_refuses_invalid_destination_disk_qos() {
        let mut row = core_migration_test_row("vm-core-qos-invalid");
        let mut definition = core_migration_test_definition("vm-core-qos-invalid");
        definition.storage[0].qos = Some(chv_hypervisor_api::DiskQos {
            max_iops_burst: Some(10),
            ..Default::default()
        });
        let report = CoreMigrationPreflightReport::new(
            serde_json::to_string(&definition).unwrap(),
            7,
            11,
            1,
            8,
        );
        row.preflight_report_json = Some(report.to_json().unwrap());
        let err = validate_persisted_core_migration_row(&row).unwrap_err();
        assert!(
            matches!(
                &err,
                ChvError::Precondition { code, reason }
                    if code == "MIGRATION_PRECONDITION_FAILED"
                        && reason.contains("storage.qos")
                        && reason.contains("max_iops_burst requires max_iops")
            ),
            "expected migration precondition refusal naming invalid storage.qos, got {err:?}"
        );
    }

    #[test]
    fn persisted_core_row_refuses_lane_mismatch_pending_and_fence_tampering() {
        let mut row = core_migration_test_row("vm-core-lane");
        row.migration_lane = "legacy".to_string();
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_LANE_MISMATCH",
        );

        let mut row = core_migration_test_row("vm-core-pending");
        row.phase = "Pending".to_string();
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_ACCEPT_INCOMPLETE",
        );

        let mut row = core_migration_test_row("vm-core-mode");
        row.mode = "local_precopy".to_string();
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        let mut row = core_migration_test_row("vm-core-version");
        row.source_expected_vm_version = Some(12);
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        let mut row = core_migration_test_row("vm-core-id");
        row.source_core_operation_id = Some("migration:forged:source".to_string());
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        let mut row = core_migration_test_row("vm-core-report");
        row.preflight_report_json = None;
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        let mut row = core_migration_test_row("vm-core-observe");
        row.source_observed_at_ms = Some(0);
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );

        let mut row = core_migration_test_row("vm-core-phase");
        row.phase = "Mystery".to_string();
        expect_core_code(
            validate_persisted_core_migration_row(&row).unwrap_err(),
            "MIGRATION_CORE_FENCE_MISMATCH",
        );
    }

    #[tokio::test]
    async fn lane_selection_requires_explicit_matching_authority_and_never_falls_back() {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for (node, mode) in [
            ("node-core-a", Some("core-managed")),
            ("node-core-b", Some("core-managed")),
            ("node-legacy-a", Some("legacy")),
            ("node-missing-a", None),
            ("node-native-a", Some("core-native")),
            ("node-unknown-a", Some("future")),
        ] {
            sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
                .bind(node)
                .bind(node)
                .bind(node)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO node_inventory (node_id, architecture, cpu_count, memory_bytes, \
                 authority_mode) VALUES (?, 'x86_64', 4, 8589934592, ?)",
            )
            .bind(node)
            .bind(mode)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            select_migration_lane(&pool, "node-core-a", "node-core-b")
                .await
                .unwrap(),
            MigrationLane::Core
        );
        for (source, dest) in [
            ("node-legacy-a", "node-legacy-a"),
            ("node-legacy-a", "node-missing-a"),
            ("node-missing-a", "node-missing-a"),
        ] {
            assert_eq!(
                select_migration_lane(&pool, source, dest).await.unwrap(),
                MigrationLane::Legacy
            );
        }
        for (source, dest) in [
            ("node-core-a", "node-legacy-a"),
            ("node-legacy-a", "node-core-a"),
            ("node-core-a", "node-native-a"),
            ("node-core-a", "node-unknown-a"),
            ("node-native-a", "node-native-a"),
            ("node-core-a", "node-missing-a"),
        ] {
            expect_core_code(
                select_migration_lane(&pool, source, dest)
                    .await
                    .unwrap_err(),
                "MIGRATION_AUTHORITY_MODE_MISMATCH",
            );
        }
        assert_eq!(
            MigrationLane::from_persisted("core").unwrap(),
            MigrationLane::Core
        );
        assert_eq!(
            MigrationLane::from_persisted("legacy").unwrap(),
            MigrationLane::Legacy
        );
        expect_core_code(
            MigrationLane::from_persisted("mystery").unwrap_err(),
            "MIGRATION_LANE_UNKNOWN",
        );
    }

    fn observe_response(
        operation_id: &str,
        node_id: &str,
        vm_id: &str,
        status: proto::ObserveVmCoreStateStatus,
        version: u64,
        observed_at_ms: i64,
    ) -> proto::ObserveVmCoreStateResponse {
        proto::ObserveVmCoreStateResponse {
            meta: Some(proto::ResultMeta {
                operation_id: operation_id.to_string(),
                status: "ok".to_string(),
                ..Default::default()
            }),
            node_id: node_id.to_string(),
            vm_id: vm_id.to_string(),
            status: status as i32,
            resource_version: version,
            requested_power_state: "running".to_string(),
            observed_power_state: "running".to_string(),
            observed_at_ms,
            ..Default::default()
        }
    }

    #[test]
    fn source_and_destination_observations_enforce_identity_and_status_fences() {
        let now = 1_000_000;
        let src = observe_response(
            "op-src",
            "node-a",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Found,
            11,
            now - 100,
        );
        let version = validate_source_core_observation(&src, "op-src", "node-a", "vm-1", now)
            .expect("valid source");
        assert_eq!(version.expected_vm_version, 11);
        assert_eq!(version.observed_at_ms, now - 100);

        let wrong_identity = observe_response(
            "op-src",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Found,
            11,
            now,
        );
        expect_core_code(
            validate_source_core_observation(&wrong_identity, "op-src", "node-a", "vm-1", now)
                .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let not_running = observe_response(
            "op-src",
            "node-a",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Found,
            11,
            now,
        )
        .tap_not_running();
        expect_core_code(
            validate_source_core_observation(&not_running, "op-src", "node-a", "vm-1", now)
                .unwrap_err(),
            "MIGRATION_VM_UNHEALTHY",
        );
        let zero_version = observe_response(
            "op-src",
            "node-a",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Found,
            0,
            now,
        );
        expect_core_code(
            validate_source_core_observation(&zero_version, "op-src", "node-a", "vm-1", now)
                .unwrap_err(),
            "MIGRATION_VM_UNHEALTHY",
        );

        let migration_id = "mig-dst";
        let destination_operation = "migration:mig-dst:destination";
        let absent = observe_response(
            "op-dst",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Absent,
            0,
            now,
        );
        assert_eq!(
            validate_destination_core_observation(
                &absent,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap()
            .expected_vm_version,
            1
        );
        let exact_tombstone = observe_response(
            "op-dst",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::CleanStagingTombstone,
            4,
            now,
        );
        let mut tombstone = exact_tombstone.clone();
        tombstone.staging_migration_id = migration_id.to_string();
        tombstone.staging_operation_id = destination_operation.to_string();
        tombstone.staging_role = proto::MigrationRole::Destination as i32;
        assert_eq!(
            validate_destination_core_observation(
                &tombstone,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap()
            .expected_vm_version,
            4
        );
        expect_core_code(
            validate_destination_core_observation(
                &exact_tombstone,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut foreign_tombstone = tombstone.clone();
        foreign_tombstone.staging_migration_id = "mig-foreign".to_string();
        foreign_tombstone.staging_operation_id = "migration:mig-foreign:destination".to_string();
        expect_core_code(
            validate_destination_core_observation(
                &foreign_tombstone,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut mismatched_operation = tombstone.clone();
        mismatched_operation.staging_operation_id = "migration:mig-dst:source".to_string();
        expect_core_code(
            validate_destination_core_observation(
                &mismatched_operation,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut mismatched_role = tombstone.clone();
        mismatched_role.staging_role = proto::MigrationRole::Source as i32;
        expect_core_code(
            validate_destination_core_observation(
                &mismatched_role,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        // A foreign canonical cleaned staging tombstone carries explicit
        // owner provenance and is accepted as a reclaimable staging base at
        // its exact observed version.
        let mut reclaimable = observe_response(
            "op-dst",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::ReclaimableCleanStagingTombstone,
            4,
            now,
        );
        reclaimable.staging_migration_id = "mig-prior".to_string();
        reclaimable.staging_operation_id = "migration:mig-prior:destination".to_string();
        reclaimable.staging_role = proto::MigrationRole::Destination as i32;
        assert_eq!(
            validate_destination_core_observation(
                &reclaimable,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap()
            .expected_vm_version,
            4
        );
        let mut reclaimable_missing = reclaimable.clone();
        reclaimable_missing.staging_migration_id.clear();
        reclaimable_missing.staging_operation_id.clear();
        reclaimable_missing.staging_role = proto::MigrationRole::Unspecified as i32;
        expect_core_code(
            validate_destination_core_observation(
                &reclaimable_missing,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut reclaimable_self = reclaimable.clone();
        reclaimable_self.staging_migration_id = migration_id.to_string();
        reclaimable_self.staging_operation_id = destination_operation.to_string();
        expect_core_code(
            validate_destination_core_observation(
                &reclaimable_self,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut reclaimable_bad_operation = reclaimable.clone();
        reclaimable_bad_operation.staging_operation_id = "migration:mig-prior:source".to_string();
        expect_core_code(
            validate_destination_core_observation(
                &reclaimable_bad_operation,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut reclaimable_bad_role = reclaimable.clone();
        reclaimable_bad_role.staging_role = proto::MigrationRole::Source as i32;
        expect_core_code(
            validate_destination_core_observation(
                &reclaimable_bad_role,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );

        // A live row proven to be a completed foreign source at its exact
        // version is accepted as a destination staging base. Missing,
        // self-owned, non-canonical, or zero-version provenance fails closed.
        let mut completed_source = observe_response(
            "op-dst",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::CompletedSource,
            3,
            now,
        );
        completed_source.source_migration_id = "mig-prior-src".to_string();
        completed_source.source_operation_id = "migration:mig-prior-src:source".to_string();
        completed_source.source_role = proto::MigrationRole::Source as i32;
        assert_eq!(
            validate_destination_core_observation(
                &completed_source,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap()
            .expected_vm_version,
            3
        );
        let mut completed_missing = completed_source.clone();
        completed_missing.source_migration_id.clear();
        completed_missing.source_operation_id.clear();
        completed_missing.source_role = proto::MigrationRole::Unspecified as i32;
        expect_core_code(
            validate_destination_core_observation(
                &completed_missing,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut completed_self = completed_source.clone();
        completed_self.source_migration_id = migration_id.to_string();
        completed_self.source_operation_id = "migration:mig-dst:source".to_string();
        expect_core_code(
            validate_destination_core_observation(
                &completed_self,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut completed_bad_operation = completed_source.clone();
        completed_bad_operation.source_operation_id =
            "migration:mig-prior-src:destination".to_string();
        expect_core_code(
            validate_destination_core_observation(
                &completed_bad_operation,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut completed_bad_role = completed_source.clone();
        completed_bad_role.source_role = proto::MigrationRole::Destination as i32;
        expect_core_code(
            validate_destination_core_observation(
                &completed_bad_role,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        let mut completed_zero_version = completed_source.clone();
        completed_zero_version.resource_version = 0;
        expect_core_code(
            validate_destination_core_observation(
                &completed_zero_version,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
        expect_core_code(
            validate_source_core_observation(&completed_source, "op-dst", "node-b", "vm-1", now)
                .unwrap_err(),
            "MIGRATION_VM_UNHEALTHY",
        );

        let found = observe_response(
            "op-dst",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Found,
            4,
            now,
        );
        expect_core_code(
            validate_destination_core_observation(
                &found,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_DEST_CONFLICT",
        );
        let absent_with_version = observe_response(
            "op-dst",
            "node-b",
            "vm-1",
            proto::ObserveVmCoreStateStatus::Absent,
            2,
            now,
        );
        expect_core_code(
            validate_destination_core_observation(
                &absent_with_version,
                "op-dst",
                "node-b",
                "vm-1",
                migration_id,
                now,
            )
            .unwrap_err(),
            "MIGRATION_PRECONDITION_FAILED",
        );
    }

    trait NotRunningExt {
        fn tap_not_running(self) -> Self;
    }
    impl NotRunningExt for proto::ObserveVmCoreStateResponse {
        fn tap_not_running(mut self) -> Self {
            self.observed_power_state = "paused".to_string();
            self
        }
    }

    fn valid_migration_observation(
        row: &MigrationRecord,
        role: proto::MigrationRole,
    ) -> proto::MigrationObservation {
        let ids = core_operation_ids(&row.migration_id).unwrap();
        let (target_operation, peer) = match role {
            proto::MigrationRole::Source => (ids.source.clone(), "node-b".to_string()),
            proto::MigrationRole::Destination => (ids.destination.clone(), "node-a".to_string()),
            _ => unreachable!(),
        };
        proto::MigrationObservation {
            state: proto::MigrationObservationState::Available as i32,
            migration_id: row.migration_id.clone(),
            role: role as i32,
            core_operation_id: target_operation,
            vm_id: row.vm_id.clone(),
            peer_node_id: peer,
            placement_generation: 7,
            handoff_epoch: 8,
            local_phase: "prepared".to_string(),
            active: true,
            terminal: false,
            receiver_ready_at: "2026-12-25T00:00:01Z".to_string(),
            ..Default::default()
        }
    }

    fn observation_expectation<'a>(
        row: &'a MigrationRecord,
        role: proto::MigrationRole,
        operation_id: &'a str,
        journal_core_operation_id: &'a str,
        kind: proto::CoreOperationKind,
    ) -> MigrationObservationExpectation<'a> {
        let peer = match role {
            proto::MigrationRole::Source => row.destination_node_id.as_str(),
            _ => row.source_node_id.as_str(),
        };
        MigrationObservationExpectation {
            node_id: "node-a",
            operation_id,
            kind,
            subject_id: row.vm_id.as_str(),
            generation: 7,
            migration_id: row.migration_id.as_str(),
            role,
            peer_node_id: peer,
            migration_core_operation_id: journal_core_operation_id,
            journal_core_operation_id,
            placement_generation: 7,
            handoff_epoch: 8,
        }
    }

    fn observation_response(
        row: &MigrationRecord,
        role: proto::MigrationRole,
        operation_id: &str,
        journal_core_operation_id: &str,
        kind: proto::CoreOperationKind,
    ) -> proto::GetOperationStatusResponse {
        proto::GetOperationStatusResponse {
            result: Some(proto::ResultMeta {
                operation_id: operation_id.to_string(),
                status: "ok".to_string(),
                ..Default::default()
            }),
            node_id: "node-a".to_string(),
            operation: Some(proto::CoreOperationObservation {
                state: proto::CoreOperationState::Succeeded as i32,
                core_operation_id: journal_core_operation_id.to_string(),
                external_operation_id: operation_id.to_string(),
                kind: kind as i32,
                subject_id: row.vm_id.clone(),
                generation: 7,
                ..Default::default()
            }),
            migration: Some(valid_migration_observation(row, role)),
        }
    }

    #[test]
    fn strict_core_migration_observation_accepts_exact_identity_and_refuses_mutations() {
        let row = core_migration_test_row("vm-observe");
        let ids = core_operation_ids(&row.migration_id).unwrap();
        let operation_id = "op-observe";
        let expected = observation_expectation(
            &row,
            proto::MigrationRole::Source,
            operation_id,
            &ids.source,
            proto::CoreOperationKind::MigrateVmSource,
        );
        let response = observation_response(
            &row,
            proto::MigrationRole::Source,
            operation_id,
            &ids.source,
            proto::CoreOperationKind::MigrateVmSource,
        );
        let validated = validate_migration_operation_response(&response, &expected)
            .expect("exact Core observation");
        assert_eq!(
            validated.operation_state,
            proto::CoreOperationState::Succeeded
        );
        assert!(validated.observation.active);
        assert_eq!(
            validated.local_phase,
            cellhv_core_types::MigrationPhase::Prepared
        );

        // A bare non-AVAILABLE observation is never proof.
        let mut unavailable = response.clone();
        unavailable.migration.as_mut().unwrap().state =
            proto::MigrationObservationState::IdentityMismatch as i32;
        expect_core_code(
            validate_migration_operation_response(&unavailable, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        // Identity/fence mismatches are refused in every field.
        let mutations: Vec<fn(&mut proto::GetOperationStatusResponse)> = vec![
            |r| r.node_id = "node-other".to_string(),
            |r| r.operation.as_mut().unwrap().core_operation_id = "forged".to_string(),
            |r| r.operation.as_mut().unwrap().kind = 0,
            |r| r.operation.as_mut().unwrap().state = proto::CoreOperationState::Unspecified as i32,
            |r| {
                r.migration.as_mut().unwrap().placement_generation = 9;
            },
            |r| {
                r.migration.as_mut().unwrap().role = proto::MigrationRole::Destination as i32;
            },
            |r| {
                r.migration.as_mut().unwrap().terminal = true;
                r.migration.as_mut().unwrap().active = true;
                r.migration.as_mut().unwrap().terminal_at = "2026-12-25T00:00:02Z".to_string();
            },
            |r| {
                let m = r.migration.as_mut().unwrap();
                m.refusal_code = "MIGRATION_FAILED".to_string();
                // unpaired refusal reason is invalid
            },
            |r| {
                let m = r.migration.as_mut().unwrap();
                m.local_phase = "cleanup_pending".to_string();
                // cleanup_pending requires paired refusal evidence
            },
        ];
        for mutate in mutations {
            let mut mutated = response.clone();
            mutate(&mut mutated);
            expect_core_code(
                validate_migration_operation_response(&mutated, &expected).unwrap_err(),
                "MIGRATION_OBSERVATION_INVALID",
            );
        }
    }

    #[test]
    fn strict_observation_validates_cancel_identity_outcomes_and_start_fence() {
        let row = core_migration_test_row("vm-observe-cancel");
        let ids = core_operation_ids(&row.migration_id).unwrap();
        let operation_id = "op-cancel";
        let mut expected = observation_expectation(
            &row,
            proto::MigrationRole::Source,
            operation_id,
            &ids.cancel_source,
            proto::CoreOperationKind::CancelMigration,
        );
        // A cancel read targets the role operation in the durable migration
        // observation while the journal echoes the cancel operation id.
        expected.migration_core_operation_id = ids.source.as_str();
        let mut response = observation_response(
            &row,
            proto::MigrationRole::Source,
            operation_id,
            &ids.cancel_source,
            proto::CoreOperationKind::CancelMigration,
        );
        // The migration observation still names the target role operation id.
        response.migration.as_mut().unwrap().cancellations =
            vec![proto::MigrationCancellationObservation {
                operation_id: ids.cancel_source.clone(),
                migration_id: row.migration_id.clone(),
                target_role: proto::MigrationRole::Source as i32,
                target_operation_id: ids.source.clone(),
                vm_id: row.vm_id.clone(),
                placement_generation: 7,
                handoff_epoch: 8,
                requested_at: "2026-12-25T00:00:01Z".to_string(),
                consumed_at: String::new(),
                outcome: String::new(),
            }];
        response.migration.as_mut().unwrap().start_fence =
            Some(proto::MigrationStartFenceObservation {
                migration_id: row.migration_id.clone(),
                role: proto::MigrationRole::Source as i32,
                operation_id: ids.source.clone(),
                phase: "prepared".to_string(),
                restart_class: "presend".to_string(),
                reason: "durable recovery assessment".to_string(),
            });
        validate_migration_operation_response(&response, &expected)
            .expect("valid cancel observation");

        // An exact destination start fence (for example a return migration
        // staging over a completed historical source) validates under its own
        // destination operation identity; a fence naming a different
        // historical source migration is refused.
        let destination_row = core_migration_test_row("vm-observe-destination");
        let destination_ids = core_operation_ids(&destination_row.migration_id).unwrap();
        let destination_expected = observation_expectation(
            &destination_row,
            proto::MigrationRole::Destination,
            "op-observe-destination",
            &destination_ids.destination,
            proto::CoreOperationKind::MigrateVmDestination,
        );
        let mut destination_response = observation_response(
            &destination_row,
            proto::MigrationRole::Destination,
            "op-observe-destination",
            &destination_ids.destination,
            proto::CoreOperationKind::MigrateVmDestination,
        );
        destination_response.migration.as_mut().unwrap().start_fence =
            Some(proto::MigrationStartFenceObservation {
                migration_id: destination_row.migration_id.clone(),
                role: proto::MigrationRole::Destination as i32,
                operation_id: destination_ids.destination.clone(),
                phase: "prepared".to_string(),
                restart_class: "precutover".to_string(),
                reason: "destination standby is not CP-activated".to_string(),
            });
        validate_migration_operation_response(&destination_response, &destination_expected)
            .expect("exact destination start fence observation");
        let mut historical_destination_fence = destination_response.clone();
        historical_destination_fence
            .migration
            .as_mut()
            .unwrap()
            .start_fence
            .as_mut()
            .unwrap()
            .migration_id = "mig-historical-source".to_string();
        expect_core_code(
            validate_migration_operation_response(
                &historical_destination_fence,
                &destination_expected,
            )
            .unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        let mut role_mismatched_fence = destination_response.clone();
        let mismatched_fence = role_mismatched_fence
            .migration
            .as_mut()
            .unwrap()
            .start_fence
            .as_mut()
            .unwrap();
        mismatched_fence.role = proto::MigrationRole::Source as i32;
        mismatched_fence.operation_id = destination_ids.source.clone();
        expect_core_code(
            validate_migration_operation_response(&role_mismatched_fence, &destination_expected)
                .unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );

        let mut bad_outcome = response.clone();
        bad_outcome.migration.as_mut().unwrap().cancellations[0].outcome =
            "unknown_outcome".to_string();
        expect_core_code(
            validate_migration_operation_response(&bad_outcome, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        let mut consumed_without_time = response.clone();
        consumed_without_time
            .migration
            .as_mut()
            .unwrap()
            .cancellations[0]
            .outcome = "pre_send_rollback".to_string();
        expect_core_code(
            validate_migration_operation_response(&consumed_without_time, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        let mut forged_cancel = response.clone();
        forged_cancel.migration.as_mut().unwrap().cancellations[0].operation_id =
            "migration:forged:cancel:source".to_string();
        expect_core_code(
            validate_migration_operation_response(&forged_cancel, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        let mut bad_fence = response.clone();
        bad_fence
            .migration
            .as_mut()
            .unwrap()
            .start_fence
            .as_mut()
            .unwrap()
            .restart_class = "made_up".to_string();
        expect_core_code(
            validate_migration_operation_response(&bad_fence, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        // A start fence that names a different (for example historical source)
        // migration is refused even when every other observation field matches
        // the inspected migration exactly.
        let mut historical_source_fence = response.clone();
        historical_source_fence
            .migration
            .as_mut()
            .unwrap()
            .start_fence
            .as_mut()
            .unwrap()
            .migration_id = "mig-historical-source".to_string();
        expect_core_code(
            validate_migration_operation_response(&historical_source_fence, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        let mut forged_fence_operation = response.clone();
        forged_fence_operation
            .migration
            .as_mut()
            .unwrap()
            .start_fence
            .as_mut()
            .unwrap()
            .operation_id = "migration:forged:destination".to_string();
        expect_core_code(
            validate_migration_operation_response(&forged_fence_operation, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
        let mut empty_fence_reason = response.clone();
        empty_fence_reason
            .migration
            .as_mut()
            .unwrap()
            .start_fence
            .as_mut()
            .unwrap()
            .reason = "  ".to_string();
        expect_core_code(
            validate_migration_operation_response(&empty_fence_reason, &expected).unwrap_err(),
            "MIGRATION_OBSERVATION_INVALID",
        );
    }

    #[tokio::test]
    async fn core_destination_definition_carries_stable_platform_identity() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let vm_id = "vm-mig-platform";
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, hv_memory_shared) \
             VALUES (?, 'VM mig', 1)",
        )
        .bind(vm_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES (?, 1)")
            .bind(vm_id)
            .execute(&pool)
            .await
            .unwrap();

        let (definition, serialized) =
            build_core_destination_definition(&pool, vm_id, "node-b", "/kernel", "/firmware")
                .await
                .expect("destination definition");
        let platform = definition
            .platform
            .clone()
            .expect("destination definition must carry platform identity");
        chv_common::platform::validate_platform_uuid(&platform.uuid).unwrap();
        assert_eq!(platform.uuid.as_bytes()[14], b'4');
        assert_eq!(platform.uuid.len(), 36);
        definition.validate().unwrap();
        let parsed = parse_core_vm_definition(serialized.as_bytes()).unwrap();
        assert_eq!(parsed.platform, Some(platform.clone()));

        let persisted: Option<String> =
            sqlx::query_scalar("SELECT platform_uuid FROM vm_desired_state WHERE vm_id = ?")
                .bind(vm_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(persisted.as_deref(), Some(platform.uuid.as_str()));

        let (again, _) =
            build_core_destination_definition(&pool, vm_id, "node-b", "/kernel", "/firmware")
                .await
                .expect("repeat destination definition");
        assert_eq!(again.platform, Some(platform));

        sqlx::query("UPDATE vm_desired_state SET platform_uuid = ? WHERE vm_id = ?")
            .bind("550E8400-E29B-41D4-A716-446655440000")
            .bind(vm_id)
            .execute(&pool)
            .await
            .unwrap();
        let error =
            build_core_destination_definition(&pool, vm_id, "node-b", "/kernel", "/firmware")
                .await
                .expect_err("malformed persisted uuid must fail closed");
        assert!(
            matches!(
                error,
                ChvError::InvalidArgument { ref field, .. } if field == "platform_uuid"
            ),
            "unexpected error: {error:?}"
        );
    }

    async fn seed_migration_vxlan_vm(
        pool: &StorePool,
        suffix: &str,
        underlay_mtu: u32,
        network_mtu: Option<i64>,
    ) {
        let node_id = format!("node-{suffix}");
        let vm_id = format!("vm-{suffix}");
        let network_id = format!("net-{suffix}");
        let nic_id = format!("nic-{suffix}");
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(&node_id)
            .bind(format!("host-{suffix}"))
            .bind(format!("Node {suffix}"))
            .execute(pool)
            .await
            .expect("insert node");
        sqlx::query("INSERT INTO vms (vm_id, display_name, hv_memory_shared) VALUES (?, ?, 1)")
            .bind(&vm_id)
            .bind(format!("VM {suffix}"))
            .execute(pool)
            .await
            .expect("insert vm");
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, target_node_id, desired_power_state) \
             VALUES (?, 1, ?, 'Running')",
        )
        .bind(&vm_id)
        .bind(&node_id)
        .execute(pool)
        .await
        .expect("insert vm desired state");
        // Shared-storage migration only accepts access-mode migratable
        // networks; combine that identity with the VXLAN overlay under test.
        sqlx::query(
            "INSERT INTO networks \
             (network_id, node_id, display_name, overlay_type, mtu, migratable, \
              dhcp_mode, l2_segment_id, uplink_iface, role) \
             VALUES (?, ?, ?, 'vxlan', ?, 1, 'none', ?, ?, 'tenant')",
        )
        .bind(&network_id)
        .bind(&node_id)
        .bind(format!("Net {suffix}"))
        .bind(network_mtu.unwrap_or(1500))
        .bind(format!("seg-{suffix}"))
        .bind(format!("eth-{suffix}"))
        .execute(pool)
        .await
        .expect("insert vxlan network");
        sqlx::query(
            "INSERT INTO network_desired_state (network_id, desired_generation, desired_status) \
             VALUES (?, 1, 'Ready')",
        )
        .bind(&network_id)
        .execute(pool)
        .await
        .expect("insert network desired state");
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id, mac_address) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(&nic_id)
        .bind(&vm_id)
        .bind(&network_id)
        .bind(format!(
            "02:00:00:00:03:{:02x}",
            suffix
                .bytes()
                .fold(0u8, |acc, byte| acc.wrapping_mul(31).wrapping_add(byte))
        ))
        .execute(pool)
        .await
        .expect("insert vm nic desired state");
        chv_controlplane_store::VtepRepository::new(pool.clone())
            .register_fabric_identity(
                &node_id,
                &format!("pub-{suffix}AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
                underlay_mtu,
                Some(&format!(
                    "10.0.0.{}:{}",
                    10 + underlay_mtu % 200,
                    65000 + suffix.len() as u32
                )),
                None,
            )
            .await
            .expect("register fabric identity");
    }

    /// #1252b: Core migration destination staging must carry the same
    /// fabric-effective VXLAN MTU as legacy agent projection, and a conflicting
    /// explicit row MTU must fail closed before the destination definition is
    /// built.
    #[tokio::test]
    async fn core_destination_definition_propagates_effective_fabric_vxlan_mtu() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();

        seed_migration_vxlan_vm(&pool, "default", 0, None).await;
        let (default_definition, _) = build_core_destination_definition(
            &pool,
            "vm-default",
            "node-b",
            "/kernel",
            "/firmware",
        )
        .await
        .expect("default-underlay destination definition");
        assert_eq!(
            default_definition.networks[0]
                .l2
                .as_ref()
                .and_then(|l2| l2.mtu),
            Some(1380),
            "unmeasured VXLAN underlay must project the default fabric tenant MTU"
        );

        seed_migration_vxlan_vm(&pool, "measured", 1500, Some(1500)).await;
        let (measured_definition, _) = build_core_destination_definition(
            &pool,
            "vm-measured",
            "node-b",
            "/kernel",
            "/firmware",
        )
        .await
        .expect("measured-underlay destination definition");
        assert_eq!(
            measured_definition.networks[0]
                .l2
                .as_ref()
                .and_then(|l2| l2.mtu),
            Some(1390),
            "measured underlay 1500 must derive tenant MTU 1390"
        );

        seed_migration_vxlan_vm(&pool, "conflict", 0, Some(1400)).await;
        let error = build_core_destination_definition(
            &pool,
            "vm-conflict",
            "node-b",
            "/kernel",
            "/firmware",
        )
        .await
        .expect_err("conflicting explicit VXLAN row MTU must fail closed");
        assert!(
            matches!(
                error,
                ChvError::InvalidArgument { ref field, ref reason }
                    if field == "mtu" && reason.contains("1400") && reason.contains("1380")
            ),
            "unexpected conflict error: {error:?}"
        );
    }

    async fn seed_boot_vm(pool: &StorePool, vm_id: &str) {
        sqlx::query(
            "INSERT INTO vms (vm_id, display_name, hv_memory_shared) VALUES (?, 'Boot VM', 1)",
        )
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES (?, 1)")
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn boot_digest(ch: char) -> String {
        format!("sha256:{}", ch.to_string().repeat(64))
    }

    #[tokio::test]
    async fn core_destination_definition_preserves_v1_direct_kernel_identity() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let vm_id = "vm-mig-dk";
        seed_boot_vm(&pool, vm_id).await;
        let digest = boot_digest('d');
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'direct_kernel', \
             boot_ref_digest = ?, boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
             boot_kernel_release = '6.8.0-147-generic' WHERE vm_id = ?",
        )
        .bind(&digest)
        .bind(vm_id)
        .execute(&pool)
        .await
        .unwrap();

        let (definition, serialized) = build_core_destination_definition(
            &pool,
            vm_id,
            "node-b",
            "/configured/kernel",
            "/configured/firmware",
        )
        .await
        .expect("destination definition");
        assert_eq!(
            definition.boot.v1,
            Some(cellhv_core_types::VmBootSpecV1::DirectKernel {
                boot_set: cellhv_core_types::BootArtifactSetRef {
                    digest: digest.clone()
                },
                cmdline: "console=hvc0 root=/dev/vda1 rw".to_string(),
            }),
            "destination must carry the exact source boot-set digest and cmdline, never a configured default"
        );
        assert_eq!(definition.boot.kernel, "");
        assert!(definition.boot.firmware.is_none());
        definition.validate().expect("definition valid");
        let parsed = parse_core_vm_definition(serialized.as_bytes()).unwrap();
        assert_eq!(parsed.boot.v1, definition.boot.v1);
        assert!(
            !String::from_utf8_lossy(serialized.as_bytes()).contains("/configured/kernel")
                && !String::from_utf8_lossy(serialized.as_bytes()).contains("/configured/firmware"),
            "configured host default paths must not leak into v1 destination definition"
        );
    }

    #[tokio::test]
    async fn core_destination_definition_preserves_v1_firmware_identity() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let vm_id = "vm-mig-fw";
        seed_boot_vm(&pool, vm_id).await;
        let digest = boot_digest('f');
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'firmware', \
             boot_ref_digest = ?, boot_ref_size_bytes = 4194304, \
             boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
             boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
        )
        .bind(&digest)
        .bind(vm_id)
        .execute(&pool)
        .await
        .unwrap();

        let (definition, serialized) = build_core_destination_definition(
            &pool,
            vm_id,
            "node-b",
            "/configured/kernel",
            "/configured/firmware",
        )
        .await
        .expect("destination definition");
        assert_eq!(
            definition.boot.v1,
            Some(cellhv_core_types::VmBootSpecV1::Firmware {
                firmware: cellhv_core_types::BootArtifactRef {
                    digest: digest.clone(),
                    size_bytes: 4194304,
                    media_type: cellhv_core_types::BootArtifactMediaType::Firmware,
                    architecture: "x86_64".to_string(),
                }
            }),
            "destination firmware v1 must carry full content identity"
        );
        assert!(definition.boot.kernel.is_empty());
        definition.validate().expect("definition valid");
        let parsed = parse_core_vm_definition(serialized.as_bytes()).unwrap();
        assert_eq!(parsed.boot.v1, definition.boot.v1);
        assert!(!String::from_utf8_lossy(serialized.as_bytes()).contains("/configured/firmware"));
    }

    #[tokio::test]
    async fn core_destination_definition_refuses_incomplete_or_invalid_v1_boot_identity() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();

        // direct_kernel without digest -> typed BOOT_ARTIFACT_SET_MISSING.
        seed_boot_vm(&pool, "vm-dk-nodigest").await;
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'direct_kernel', \
             boot_cmdline = 'root=/dev/vda1' WHERE vm_id = 'vm-dk-nodigest'",
        )
        .execute(&pool)
        .await
        .unwrap();
        expect_core_code(
            build_core_destination_definition(
                &pool,
                "vm-dk-nodigest",
                "node-b",
                "/kernel",
                "/firmware",
            )
            .await
            .unwrap_err(),
            "BOOT_ARTIFACT_SET_MISSING",
        );

        // firmware without full artifact identity -> typed BOOT_ARTIFACT_UNAVAILABLE.
        seed_boot_vm(&pool, "vm-fw-partial").await;
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'firmware', \
             boot_ref_digest = ? WHERE vm_id = 'vm-fw-partial'",
        )
        .bind(boot_digest('e'))
        .execute(&pool)
        .await
        .unwrap();
        expect_core_code(
            build_core_destination_definition(
                &pool,
                "vm-fw-partial",
                "node-b",
                "/kernel",
                "/firmware",
            )
            .await
            .unwrap_err(),
            "BOOT_ARTIFACT_UNAVAILABLE",
        );

        // Unknown contract version / mode refused as invalid.
        seed_boot_vm(&pool, "vm-fw-badmode").await;
        sqlx::query(
            "UPDATE vm_desired_state SET boot_contract_version = 1, boot_v1_mode = 'legacy_magic' \
             WHERE vm_id = 'vm-fw-badmode'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(matches!(
            build_core_destination_definition(
                &pool,
                "vm-fw-badmode",
                "node-b",
                "/kernel",
                "/firmware",
            )
            .await
            .unwrap_err(),
            ChvError::InvalidArgument { ref field, .. } if field == "boot_v1_mode"
        ));
    }

    #[tokio::test]
    async fn core_destination_definition_refuses_partial_v1_identity_without_contract_version() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();

        let partial_cases: Vec<(&str, &'static str, Option<String>)> = vec![
            (
                "mode",
                "UPDATE vm_desired_state SET boot_v1_mode = 'direct_kernel' WHERE vm_id = ?",
                None,
            ),
            (
                "digest",
                "UPDATE vm_desired_state SET boot_ref_digest = ? WHERE vm_id = ?",
                Some(boot_digest('a')),
            ),
            (
                "cmdline",
                "UPDATE vm_desired_state SET boot_cmdline = 'console=hvc0 root=/dev/vda1 rw' WHERE vm_id = ?",
                None,
            ),
            (
                "kernel-release",
                "UPDATE vm_desired_state SET boot_kernel_release = '6.8.0-147-generic' WHERE vm_id = ?",
                None,
            ),
            (
                "size",
                "UPDATE vm_desired_state SET boot_ref_size_bytes = 4194304 WHERE vm_id = ?",
                None,
            ),
            (
                "media-type",
                "UPDATE vm_desired_state SET boot_ref_media_type = 'application/vnd.chv.boot.firmware' WHERE vm_id = ?",
                None,
            ),
            (
                "architecture",
                "UPDATE vm_desired_state SET boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
                None,
            ),
            (
                "empty-mode",
                "UPDATE vm_desired_state SET boot_v1_mode = '' WHERE vm_id = ?",
                None,
            ),
        ];

        for (suffix, sql, bind_value) in partial_cases {
            let vm_id = format!("vm-partial-boot-{suffix}");
            seed_boot_vm(&pool, &vm_id).await;
            let mut query = sqlx::query(sql);
            if let Some(value) = bind_value {
                query = query.bind(value);
            }
            query.bind(&vm_id).execute(&pool).await.unwrap();

            let error = build_core_destination_definition(
                &pool,
                &vm_id,
                "node-b",
                "/configured/kernel",
                "/configured/firmware",
            )
            .await
            .expect_err("partially populated v1 boot identity must fail closed");
            assert!(
                matches!(
                    error,
                    ChvError::InvalidArgument { ref field, ref reason }
                        if field == "boot_contract_version"
                            && reason.contains(&vm_id)
                            && reason.contains("refusing legacy fallback")
                ),
                "unexpected partial boot error for {suffix}: {error:?}"
            );
        }

        seed_boot_vm(&pool, "vm-legacy-all-null").await;
        let (legacy, _) = build_core_destination_definition(
            &pool,
            "vm-legacy-all-null",
            "node-b",
            "/configured/kernel",
            "/configured/firmware",
        )
        .await
        .expect("all-null legacy row must continue to dispatch");
        assert_eq!(legacy.boot.v1, None);
        assert_eq!(legacy.boot.kernel, "/configured/kernel");
        assert_eq!(
            legacy.boot.firmware.as_deref(),
            Some("/configured/firmware")
        );
    }

    #[tokio::test]
    async fn core_destination_definition_refuses_cross_mode_v1_columns() {
        let db = TestDb::new().await;
        let pool = db.pool.clone();
        let digest = boot_digest('c');

        let cases: Vec<(&str, &str, &'static str)> = vec![
            (
                "dk-size",
                "UPDATE vm_desired_state SET boot_contract_version = 1, \
                 boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
                 boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
                 boot_ref_size_bytes = 4194304 WHERE vm_id = ?",
                "boot_ref_size_bytes",
            ),
            (
                "dk-media",
                "UPDATE vm_desired_state SET boot_contract_version = 1, \
                 boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
                 boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
                 boot_ref_media_type = 'application/vnd.chv.boot.firmware' WHERE vm_id = ?",
                "boot_ref_media_type",
            ),
            (
                "dk-arch",
                "UPDATE vm_desired_state SET boot_contract_version = 1, \
                 boot_v1_mode = 'direct_kernel', boot_ref_digest = ?, \
                 boot_cmdline = 'console=hvc0 root=/dev/vda1 rw', \
                 boot_ref_architecture = 'x86_64' WHERE vm_id = ?",
                "boot_ref_architecture",
            ),
            (
                "fw-cmdline",
                "UPDATE vm_desired_state SET boot_contract_version = 1, \
                 boot_v1_mode = 'firmware', boot_ref_digest = ?, \
                 boot_ref_size_bytes = 4194304, \
                 boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
                 boot_ref_architecture = 'x86_64', \
                 boot_cmdline = 'console=hvc0 root=/dev/vda1 rw' WHERE vm_id = ?",
                "boot_cmdline",
            ),
            (
                "fw-kernel-release",
                "UPDATE vm_desired_state SET boot_contract_version = 1, \
                 boot_v1_mode = 'firmware', boot_ref_digest = ?, \
                 boot_ref_size_bytes = 4194304, \
                 boot_ref_media_type = 'application/vnd.chv.boot.firmware', \
                 boot_ref_architecture = 'x86_64', \
                 boot_kernel_release = '6.8.0-147-generic' WHERE vm_id = ?",
                "boot_kernel_release",
            ),
        ];

        for &(suffix, sql, expected_field) in &cases {
            let vm_id = format!("vm-cross-boot-{suffix}");
            seed_boot_vm(&pool, &vm_id).await;
            sqlx::query(sql)
                .bind(&digest)
                .bind(&vm_id)
                .execute(&pool)
                .await
                .unwrap();
            let error = build_core_destination_definition(
                &pool,
                &vm_id,
                "node-b",
                "/configured/kernel",
                "/configured/firmware",
            )
            .await
            .expect_err("cross-mode v1 boot columns must be refused");
            assert!(
                matches!(
                    error,
                    ChvError::InvalidArgument { ref field, ref reason }
                        if field == expected_field
                            && reason.contains(&vm_id)
                            && reason.contains("forbidden")
                ),
                "unexpected cross-mode error for {suffix}: {error:?}"
            );
        }
    }
}

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, PartialEq, Default, Serialize)]
pub struct HypervisorOverrides {
    pub cpu_nested: Option<bool>,
    pub cpu_amx: Option<bool>,
    pub cpu_kvm_hyperv: Option<bool>,
    pub memory_mergeable: Option<bool>,
    pub memory_hugepages: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_hugepage_size_bytes: Option<u64>,
    pub memory_shared: Option<bool>,
    pub memory_prefault: Option<bool>,
    pub iommu: Option<bool>,
    pub rng_src: Option<String>,
    pub watchdog: Option<bool>,
    pub landlock_enable: Option<bool>,
    pub serial_mode: Option<String>,
    pub console_mode: Option<String>,
    pub pvpanic: Option<bool>,
    pub tpm_type: Option<String>,
    pub tpm_socket_path: Option<String>,
}

pub const DEFAULT_CPU_NESTED: bool = true;
pub const DEFAULT_CPU_AMX: bool = false;
pub const DEFAULT_CPU_KVM_HYPERV: bool = false;
pub const DEFAULT_MEMORY_MERGEABLE: bool = false;
pub const DEFAULT_MEMORY_HUGEPAGES: bool = false;
/// Explicit supported hugepage sizes (ADR-055 §6, slice 2).
pub const HUGEPAGE_SIZE_2MIB_BYTES: u64 = 2_097_152;
pub const HUGEPAGE_SIZE_1GIB_BYTES: u64 = 1_073_741_824;
pub const SUPPORTED_HUGEPAGE_SIZES_BYTES: &[u64] =
    &[HUGEPAGE_SIZE_2MIB_BYTES, HUGEPAGE_SIZE_1GIB_BYTES];
/// Compatibility-matrix feature token advertised by slice-2 agents that
/// enforce host hugepage inventory and durable reservation accounting.
pub const HUGE_PAGE_ACCOUNTING_CAPABILITY: &str = "hugepage-accounting";
/// Compatibility-matrix feature token reserved for #1256 slice 3 CPU
/// allocation. Slice 3b defines it only; no agent advertises it and no
/// control-plane surface enables it until the later qualification gate.
pub const CPU_ALLOCATION_CAPABILITY: &str = "cpu-allocation";
/// Maximum number of possible host CPUs accepted in the bounded CPU topology
/// inventory (and the maximum host CPU id is `MAX - 1`).
pub const CPU_TOPOLOGY_MAX_CPUS: usize = 4096;
/// Maximum number of SMT siblings accepted for one logical CPU. Bounded so the
/// canonical JSON array always fits the CP `smt_siblings_json` length CHECK.
pub const CPU_TOPOLOGY_MAX_SMT_SIBLINGS: usize = 32;
/// Maximum bytes accepted for the topology architecture identifier.
pub const CPU_TOPOLOGY_MAX_ARCHITECTURE_BYTES: usize = 64;
/// Maximum bytes accepted for topology probe degradation detail.
pub const CPU_TOPOLOGY_MAX_DETAIL_BYTES: usize = 1024;
pub const DEFAULT_MEMORY_SHARED: bool = false;
pub const DEFAULT_MEMORY_PREFAULT: bool = false;
pub const DEFAULT_IOMMU: bool = false;
pub const DEFAULT_RNG_SRC: &str = "/dev/urandom";
pub const DEFAULT_WATCHDOG: bool = false;
pub const DEFAULT_LANDLOCK_ENABLE: bool = false;
/// Default serial transport for cloud-hypervisor. `Socket` streams the
/// guest serial console over a unix-stream socket that cloud-hypervisor
/// binds at VM creation and the agent connects to as a client. Unlike
/// `Pty` — whose output cloud-hypervisor gates until input arrives on the
/// pty, leaving passive readers (the agent's console capture) with
/// nothing — `Socket` delivers output to a connected client immediately.
pub const DEFAULT_SERIAL_MODE: &str = "Socket";
pub const DEFAULT_CONSOLE_MODE: &str = "Off";
pub const DEFAULT_PVPANIC: bool = false;
pub const DEFAULT_TPM_TYPE: Option<&str> = None;
pub const DEFAULT_TPM_SOCKET_PATH: Option<&str> = None;

/// Valid serial modes for cloud-hypervisor. `Socket` streams the guest
/// serial console over a unix-stream socket that cloud-hypervisor binds at
/// VM creation; the agent connects as a client. Unlike `Pty` (whose output
/// cloud-hypervisor gates until input arrives on the pty, so a passive
/// reader receives nothing), `Socket` delivers output to a connected client
/// immediately and is the agent's default transport.
pub const VALID_SERIAL_MODES: &[&str] = &["Socket", "Pty", "File", "Off", "Null"];
pub const VALID_CONSOLE_MODES: &[&str] = &["Pty", "File", "Off", "Null"];
pub const VALID_TPM_TYPES: &[&str] = &["swtpm"];

pub fn validate_rng_src(src: &str) -> Result<(), String> {
    if src.is_empty() {
        return Err("rng_src must be non-empty".to_string());
    }
    if !src.starts_with('/') {
        return Err("rng_src must be an absolute path".to_string());
    }
    Ok(())
}

pub fn validate_serial_mode(mode: &str) -> Result<(), String> {
    if VALID_SERIAL_MODES.contains(&mode) {
        Ok(())
    } else {
        Err(format!(
            "serial_mode must be one of {:?}",
            VALID_SERIAL_MODES
        ))
    }
}

pub fn validate_console_mode(mode: &str) -> Result<(), String> {
    if VALID_CONSOLE_MODES.contains(&mode) {
        Ok(())
    } else {
        Err(format!(
            "console_mode must be one of {:?}",
            VALID_CONSOLE_MODES
        ))
    }
}

pub fn validate_tpm_type(tpm: &str) -> Result<(), String> {
    if VALID_TPM_TYPES.contains(&tpm) {
        Ok(())
    } else {
        Err(format!("tpm_type must be one of {:?}", VALID_TPM_TYPES))
    }
}

/// Validate an explicit hugepage size against the fixed slice-2 supported
/// constant set (2 MiB or 1 GiB bytes). Host architecture/hstate support is
/// intentionally not inspected here; node admission checks the live probe.
pub fn validate_hugepage_size_bytes(size: u64) -> Result<(), String> {
    if SUPPORTED_HUGEPAGE_SIZES_BYTES.contains(&size) && size.is_power_of_two() {
        Ok(())
    } else {
        Err(format!(
            "must be one of the supported hugepage sizes {:?} bytes",
            SUPPORTED_HUGEPAGE_SIZES_BYTES
        ))
    }
}

/// Validate the hugepage policy coherence and memory alignment rules shared
/// by the legacy spec boundary and Core definition validation.
pub fn validate_hugepage_policy(
    memory_hugepages: Option<bool>,
    memory_hugepage_size_bytes: Option<u64>,
    memory_bytes: Option<u64>,
) -> Result<(), String> {
    if let Some(size) = memory_hugepage_size_bytes {
        validate_hugepage_size_bytes(size)?;
        if memory_hugepages != Some(true) {
            return Err("memory_hugepage_size_bytes requires memory_hugepages=true".to_string());
        }
        if let Some(memory_bytes) = memory_bytes {
            if memory_bytes == 0 || memory_bytes % size != 0 {
                return Err(format!(
                    "memory_bytes ({memory_bytes}) must be a positive exact multiple of hugepage size {size}"
                ));
            }
        }
    }
    Ok(())
}

/// Maximum vCPU count supported by the pinned Cloud Hypervisor configuration
/// and the snapshot/restore normalizer. Mirrors Cloud Hypervisor v53's
/// architecture bound: x86_64 Linux supports up to 8192 vCPUs, other
/// supported targets cap at 255.
#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
pub const MAX_SUPPORTED_VCPUS: u32 = 8192;
#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
pub const MAX_SUPPORTED_VCPUS: u32 = 255;

/// Explicit guest CPU topology (`cpus.topology` in the Cloud Hypervisor
/// configuration payload). All four dimensions are required when a topology
/// is configured; partial topologies are rejected at the model boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuTopology {
    pub threads_per_core: u16,
    pub cores_per_die: u16,
    pub dies_per_package: u16,
    pub packages: u16,
}

/// Explicit Cloud Hypervisor `cpus.core_scheduling` policy. The wire spelling
/// is the exact PascalCase string Cloud Hypervisor accepts (`Vm`, `Vcpu`,
/// `Off`); the enum prevents any other value from reaching the payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum CoreScheduling {
    Vm,
    Vcpu,
    Off,
}

impl CoreScheduling {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vm => "Vm",
            Self::Vcpu => "Vcpu",
            Self::Off => "Off",
        }
    }
}

/// Named VM performance profile (ADR-055). Profiles are resolved at the
/// domain/API boundary into the explicit supported knobs; the durable model
/// stores only the resolved explicit fields, never a raw Cloud Hypervisor
/// configuration blob or an unresolved profile name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PerformanceProfile {
    Standard,
    Dedicated,
    NumaAligned,
}

impl PerformanceProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Dedicated => "dedicated",
            Self::NumaAligned => "numa-aligned",
        }
    }
}

/// Validate the vCPU count bound shared by the domain model, payload builder,
/// and snapshot/restore normalizer.
pub fn validate_vcpu_count(vcpus: u32) -> Result<(), String> {
    if vcpus == 0 {
        return Err("must be greater than zero".to_string());
    }
    if vcpus > MAX_SUPPORTED_VCPUS {
        return Err(format!(
            "must not exceed {MAX_SUPPORTED_VCPUS} on this target"
        ));
    }
    Ok(())
}

/// Validate an explicit CPU topology against the configured vCPU count using
/// the same rules as the pinned Cloud Hypervisor v53 validator and restore
/// normalizer: non-zero dimensions, architecture bounds, and an exact
/// `threads * cores * dies * packages == vcpus` product.
pub fn validate_cpu_topology(topology: &CpuTopology, vcpus: u32) -> Result<(), String> {
    validate_vcpu_count(vcpus)?;
    if topology.threads_per_core == 0
        || topology.cores_per_die == 0
        || topology.dies_per_package == 0
        || topology.packages == 0
    {
        return Err("all topology dimensions must be non-zero".to_string());
    }
    #[cfg(target_arch = "x86_64")]
    if topology.threads_per_core > 2 {
        return Err("threads_per_core must not exceed 2 on x86_64".to_string());
    }
    #[cfg(target_arch = "aarch64")]
    if topology.dies_per_package != 1 {
        return Err("dies_per_package must be 1 on aarch64".to_string());
    }
    let product = u64::from(topology.threads_per_core)
        * u64::from(topology.cores_per_die)
        * u64::from(topology.dies_per_package)
        * u64::from(topology.packages);
    if product != u64::from(vcpus) {
        return Err(format!(
            "threads_per_core * cores_per_die * dies_per_package * packages must equal vcpus ({vcpus})"
        ));
    }
    Ok(())
}

/// Explicit placement fields resolved from either a named profile or explicit
/// slice-1 knobs. Both fields are `None` for the `standard` profile and for an
/// unconfigured VM, preserving today's payload bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResolvedCpuPlacement {
    pub topology: Option<CpuTopology>,
    pub core_scheduling: Option<CoreScheduling>,
}

/// Typed placement-resolution failure. `Invalid` maps to `InvalidArgument`;
/// `Unsupported` maps to `Unimplemented`. `chv-common` stays free of
/// `chv-errors`; boundaries perform the mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuPlacementError {
    Invalid {
        field: &'static str,
        reason: String,
    },
    Unsupported {
        profile: PerformanceProfile,
        reason: String,
    },
}

/// Resolve an optional named profile or explicit slice-1 placement fields
/// into the canonical explicit values.
///
/// Slice 1 supports only the two explicit knobs `cpus.topology` and
/// `cpus.core_scheduling`. `standard` resolves to both absent (today's
/// behavior). `dedicated` and `numa-aligned` are defined by ADR-055 but require
/// host scheduler/pinning, hugepage accounting, or guest NUMA support that is
/// intentionally not implemented in this slice, so they are refused with a
/// truthful `Unsupported` result rather than mapped to weaker knobs.
pub fn resolve_cpu_placement(
    vcpus: u32,
    profile: Option<PerformanceProfile>,
    topology: Option<CpuTopology>,
    core_scheduling: Option<CoreScheduling>,
) -> Result<ResolvedCpuPlacement, CpuPlacementError> {
    validate_vcpu_count(vcpus).map_err(|reason| CpuPlacementError::Invalid {
        field: "compute.vcpus",
        reason,
    })?;
    if let Some(profile) = profile {
        if topology.is_some() || core_scheduling.is_some() {
            return Err(CpuPlacementError::Invalid {
                field: "compute.profile",
                reason: format!(
                    "profile '{}' cannot be combined with explicit topology or core_scheduling",
                    profile.as_str()
                ),
            });
        }
        return match profile {
            PerformanceProfile::Standard => Ok(ResolvedCpuPlacement::default()),
            PerformanceProfile::Dedicated => Err(CpuPlacementError::Unsupported {
                profile,
                reason: format!(
                    "performance profile '{}' requires dedicated host vCPU pinning and scheduler allocation (ADR-055 slice 3), which is not implemented in slice 1; no pinning or scheduler exclusivity is claimed",
                    profile.as_str()
                ),
            }),
            PerformanceProfile::NumaAligned => Err(CpuPlacementError::Unsupported {
                profile,
                reason: format!(
                    "performance profile '{}' requires guest NUMA topology, host NUMA memory binding, and optional 1G hugepage capacity accounting (ADR-055 slices 2 and 4), which is not implemented in slice 1; no NUMA or hugepage claim is made",
                    profile.as_str()
                ),
            }),
        };
    }
    if let Some(topology) = topology {
        validate_cpu_topology(&topology, vcpus).map_err(|reason| CpuPlacementError::Invalid {
            field: "compute.topology",
            reason,
        })?;
    }
    Ok(ResolvedCpuPlacement {
        topology,
        core_scheduling,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_topology_and_core_scheduling_serde_are_strict_and_exact() {
        let topology: CpuTopology = serde_json::from_str(
            r#"{"threads_per_core":2,"cores_per_die":2,"dies_per_package":1,"packages":1}"#,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&topology).unwrap(),
            r#"{"threads_per_core":2,"cores_per_die":2,"dies_per_package":1,"packages":1}"#
        );
        for partial in [
            r#"{"threads_per_core":1,"cores_per_die":2,"dies_per_package":1}"#,
            r#"{"threads_per_core":1,"cores_per_die":2,"dies_per_package":1,"packages":1,"extra":1}"#,
        ] {
            assert!(
                serde_json::from_str::<CpuTopology>(partial).is_err(),
                "partial/unknown topology must be rejected: {partial}"
            );
        }
        for (value, wire) in [
            (CoreScheduling::Vm, "Vm"),
            (CoreScheduling::Vcpu, "Vcpu"),
            (CoreScheduling::Off, "Off"),
        ] {
            assert_eq!(
                serde_json::to_string(&value).unwrap(),
                format!("\"{wire}\"")
            );
            assert_eq!(value.as_str(), wire);
            assert_eq!(
                serde_json::from_str::<CoreScheduling>(&format!("\"{wire}\"")).unwrap(),
                value
            );
        }
        for bad in ["\"vm\"", "\"vcpu\"", "\"off\"", "\"Bogus\""] {
            assert!(
                serde_json::from_str::<CoreScheduling>(bad).is_err(),
                "invalid core_scheduling must be rejected: {bad}"
            );
        }
        for (profile, wire) in [
            (PerformanceProfile::Standard, "standard"),
            (PerformanceProfile::Dedicated, "dedicated"),
            (PerformanceProfile::NumaAligned, "numa-aligned"),
        ] {
            assert_eq!(profile.as_str(), wire);
            assert_eq!(
                serde_json::to_value(profile).unwrap(),
                serde_json::json!(wire)
            );
        }
    }

    #[test]
    fn cpu_topology_validation_enforces_bounds_and_vcpu_product() {
        let valid = CpuTopology {
            threads_per_core: 2,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        };
        assert!(validate_cpu_topology(&valid, 4).is_ok());
        assert!(validate_cpu_topology(&valid, 8).is_err());
        assert!(validate_cpu_topology(&valid, 0).is_err());
        assert!(validate_cpu_topology(&valid, MAX_SUPPORTED_VCPUS + 1).is_err());
        let zero = CpuTopology {
            threads_per_core: 2,
            cores_per_die: 0,
            dies_per_package: 1,
            packages: 1,
        };
        assert!(validate_cpu_topology(&zero, 4).is_err());
        #[cfg(target_arch = "x86_64")]
        {
            let smt4 = CpuTopology {
                threads_per_core: 4,
                cores_per_die: 1,
                dies_per_package: 1,
                packages: 1,
            };
            let error = validate_cpu_topology(&smt4, 4).unwrap_err();
            assert!(error.contains("threads_per_core"), "{error}");
        }
        #[cfg(target_arch = "aarch64")]
        {
            let dies2 = CpuTopology {
                threads_per_core: 1,
                cores_per_die: 2,
                dies_per_package: 2,
                packages: 1,
            };
            let error = validate_cpu_topology(&dies2, 4).unwrap_err();
            assert!(error.contains("dies_per_package"), "{error}");
        }
    }

    #[test]
    fn named_profile_resolution_is_truthful_for_slice_one() {
        assert_eq!(
            resolve_cpu_placement(2, Some(PerformanceProfile::Standard), None, None).unwrap(),
            ResolvedCpuPlacement::default()
        );
        for profile in [
            PerformanceProfile::Dedicated,
            PerformanceProfile::NumaAligned,
        ] {
            let error = resolve_cpu_placement(2, Some(profile), None, None).unwrap_err();
            match error {
                CpuPlacementError::Unsupported {
                    profile: got,
                    reason,
                } => {
                    assert_eq!(got, profile);
                    assert!(reason.contains("not implemented in slice 1"), "{reason}");
                }
                other => panic!("expected Unsupported, got {other:?}"),
            }
        }
        let error = resolve_cpu_placement(
            2,
            Some(PerformanceProfile::Standard),
            None,
            Some(CoreScheduling::Off),
        )
        .unwrap_err();
        assert!(matches!(
            error,
            CpuPlacementError::Invalid {
                field: "compute.profile",
                ..
            }
        ));
        let topology = CpuTopology {
            threads_per_core: 1,
            cores_per_die: 2,
            dies_per_package: 1,
            packages: 1,
        };
        let error = resolve_cpu_placement(4, None, Some(topology), None).unwrap_err();
        assert!(matches!(
            error,
            CpuPlacementError::Invalid {
                field: "compute.topology",
                ..
            }
        ));
        let resolved =
            resolve_cpu_placement(2, None, Some(topology), Some(CoreScheduling::Vm)).unwrap();
        assert_eq!(resolved.topology, Some(topology));
        assert_eq!(resolved.core_scheduling, Some(CoreScheduling::Vm));
    }

    #[test]
    fn hugepage_constants_and_validation_match_slice_two_contract() {
        assert_eq!(HUGEPAGE_SIZE_2MIB_BYTES, 2_097_152);
        assert_eq!(HUGEPAGE_SIZE_1GIB_BYTES, 1_073_741_824);
        assert_eq!(
            SUPPORTED_HUGEPAGE_SIZES_BYTES,
            &[HUGEPAGE_SIZE_2MIB_BYTES, HUGEPAGE_SIZE_1GIB_BYTES]
        );
        assert_eq!(HUGE_PAGE_ACCOUNTING_CAPABILITY, "hugepage-accounting");
        for size in SUPPORTED_HUGEPAGE_SIZES_BYTES {
            assert!(validate_hugepage_size_bytes(*size).is_ok());
        }
        for bad in [0u64, 1, 4_096, 4_194_304, 1_048_576, u64::MAX] {
            assert!(
                validate_hugepage_size_bytes(bad).is_err(),
                "size {bad} must be refused"
            );
        }
        assert!(validate_hugepage_policy(None, None, None).is_ok());
        assert!(validate_hugepage_policy(Some(false), None, Some(1_073_741_824)).is_ok());
        assert!(validate_hugepage_policy(Some(true), None, Some(1_073_741_824)).is_ok());
        assert!(validate_hugepage_policy(
            Some(true),
            Some(HUGEPAGE_SIZE_2MIB_BYTES),
            Some(4_194_304)
        )
        .is_ok());
        assert!(validate_hugepage_policy(
            Some(true),
            Some(HUGEPAGE_SIZE_2MIB_BYTES),
            Some(4_194_305)
        )
        .is_err());
        assert!(
            validate_hugepage_policy(Some(true), Some(HUGEPAGE_SIZE_2MIB_BYTES), Some(0)).is_err()
        );
        assert!(validate_hugepage_policy(None, Some(HUGEPAGE_SIZE_2MIB_BYTES), None).is_err());
        assert!(
            validate_hugepage_policy(Some(false), Some(HUGEPAGE_SIZE_2MIB_BYTES), None).is_err()
        );
    }

    #[test]
    fn hugepage_size_serde_is_additive_and_omits_when_absent() {
        let legacy = HypervisorOverrides {
            memory_hugepages: Some(true),
            ..Default::default()
        };
        let encoded = serde_json::to_value(&legacy).unwrap();
        assert!(
            encoded.get("memory_hugepage_size_bytes").is_none(),
            "absent size must omit key: {encoded}"
        );
        assert_eq!(
            encoded.get("memory_hugepages"),
            Some(&serde_json::json!(true))
        );
        let decoded: HypervisorOverrides = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, legacy);

        let sized = HypervisorOverrides {
            memory_hugepages: Some(true),
            memory_hugepage_size_bytes: Some(HUGEPAGE_SIZE_2MIB_BYTES),
            ..Default::default()
        };
        let encoded = serde_json::to_value(&sized).unwrap();
        assert_eq!(
            encoded.get("memory_hugepage_size_bytes"),
            Some(&serde_json::json!(HUGEPAGE_SIZE_2MIB_BYTES))
        );
        let decoded: HypervisorOverrides = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, sized);

        let pre_field: HypervisorOverrides =
            serde_json::from_str(r#"{"memory_hugepages":true}"#).unwrap();
        assert_eq!(pre_field.memory_hugepage_size_bytes, None);
    }
}

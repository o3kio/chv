//! Shared validation for #1256 slice 3b bounded host CPU topology facts.
//!
//! Both the agent probe and the control-plane ingest/store boundary validate
//! reports through this module so "no fabricated topology" means the same
//! thing everywhere: canonical sorted unique id sets, all-possible-CPU
//! records (online and offline), symmetric/closed SMT sibling groups, and
//! package/die/core facts that do not contradict sibling grouping.

use std::collections::BTreeMap;

use crate::hypervisor::{
    CPU_TOPOLOGY_MAX_ARCHITECTURE_BYTES, CPU_TOPOLOGY_MAX_CPUS, CPU_TOPOLOGY_MAX_DETAIL_BYTES,
    CPU_TOPOLOGY_MAX_SMT_SIBLINGS,
};

/// One possible logical CPU's topology facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTopologyCpuFacts {
    pub cpu_id: u32,
    pub online: bool,
    pub isolated: bool,
    pub package_id: u32,
    pub die_id: Option<u32>,
    pub core_id: u32,
    pub smt_siblings: Vec<u32>,
}

/// Transport-neutral CPU topology facts for an `OK` report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTopologyFacts {
    pub architecture: String,
    pub probed_unix_ms: i64,
    pub detail: Option<String>,
    pub possible_cpu_ids: Vec<u32>,
    pub online_cpu_ids: Vec<u32>,
    pub offline_cpu_ids: Vec<u32>,
    pub isolated_cpu_ids: Vec<u32>,
    pub cpus: Vec<CpuTopologyCpuFacts>,
}

/// Validate the bounded architecture identifier.
pub fn validate_cpu_topology_architecture(architecture: &str) -> Result<(), String> {
    if architecture.is_empty() {
        return Err("architecture must not be empty".into());
    }
    if architecture.len() > CPU_TOPOLOGY_MAX_ARCHITECTURE_BYTES {
        return Err(format!(
            "architecture exceeds {CPU_TOPOLOGY_MAX_ARCHITECTURE_BYTES} bytes"
        ));
    }
    if !architecture
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("architecture contains invalid characters".into());
    }
    Ok(())
}

/// Validate optional degradation detail bounds.
pub fn validate_cpu_topology_detail(detail: Option<&str>) -> Result<(), String> {
    if let Some(detail) = detail {
        if detail.len() > CPU_TOPOLOGY_MAX_DETAIL_BYTES {
            return Err(format!(
                "detail exceeds {CPU_TOPOLOGY_MAX_DETAIL_BYTES} bytes"
            ));
        }
    }
    Ok(())
}

/// Validate a host CPU id is inside the bounded possible-CPU namespace.
pub fn validate_host_cpu_id(cpu_id: u32) -> Result<(), String> {
    if cpu_id as usize >= CPU_TOPOLOGY_MAX_CPUS {
        return Err(format!(
            "host CPU id {cpu_id} exceeds maximum {}",
            CPU_TOPOLOGY_MAX_CPUS - 1
        ));
    }
    Ok(())
}

/// Validate a sorting/unique CPU-id collection. Empty is allowed unless the
/// caller separately requires a non-empty set.
pub fn validate_sorted_unique_cpu_ids(ids: &[u32], label: &str) -> Result<(), String> {
    if ids.len() > CPU_TOPOLOGY_MAX_CPUS {
        return Err(format!(
            "{label} exceeds maximum {CPU_TOPOLOGY_MAX_CPUS} CPUs"
        ));
    }
    let mut previous = None;
    for &id in ids {
        validate_host_cpu_id(id)?;
        if let Some(previous) = previous {
            if id <= previous {
                return Err(format!(
                    "{label} must be sorted strictly ascending with unique ids"
                ));
            }
        }
        previous = Some(id);
    }
    Ok(())
}

fn is_subset(ids: &[u32], of: &[u32]) -> bool {
    ids.iter().all(|id| of.binary_search(id).is_ok())
}

/// Validate a complete `OK` host CPU topology report. Any missing offline CPU
/// fact, asymmetry, duplicate/out-of-range id, contradictory sibling grouping,
/// or oversized bounded fact is rejected.
pub fn validate_cpu_topology_facts(facts: &CpuTopologyFacts) -> Result<(), String> {
    validate_cpu_topology_architecture(&facts.architecture)?;
    if facts.probed_unix_ms < 0 {
        return Err("probed_unix_ms must be non-negative".into());
    }
    validate_cpu_topology_detail(facts.detail.as_deref())?;

    validate_sorted_unique_cpu_ids(&facts.possible_cpu_ids, "possible_cpu_ids")?;
    validate_sorted_unique_cpu_ids(&facts.online_cpu_ids, "online_cpu_ids")?;
    validate_sorted_unique_cpu_ids(&facts.offline_cpu_ids, "offline_cpu_ids")?;
    validate_sorted_unique_cpu_ids(&facts.isolated_cpu_ids, "isolated_cpu_ids")?;

    if facts.possible_cpu_ids.is_empty() {
        return Err("possible_cpu_ids must not be empty for an OK report".into());
    }
    if !is_subset(&facts.online_cpu_ids, &facts.possible_cpu_ids) {
        return Err("online_cpu_ids contains a CPU outside possible_cpu_ids".into());
    }
    if !is_subset(&facts.offline_cpu_ids, &facts.possible_cpu_ids) {
        return Err("offline_cpu_ids contains a CPU outside possible_cpu_ids".into());
    }
    if !is_subset(&facts.isolated_cpu_ids, &facts.possible_cpu_ids) {
        return Err("isolated_cpu_ids contains a CPU outside possible_cpu_ids".into());
    }

    let mut partition =
        Vec::with_capacity(facts.online_cpu_ids.len() + facts.offline_cpu_ids.len());
    partition.extend_from_slice(&facts.online_cpu_ids);
    partition.extend_from_slice(&facts.offline_cpu_ids);
    partition.sort_unstable();
    if partition != facts.possible_cpu_ids {
        return Err(
            "online_cpu_ids and offline_cpu_ids must exactly partition possible_cpu_ids".into(),
        );
    }

    if facts.cpus.len() > CPU_TOPOLOGY_MAX_CPUS {
        return Err(format!(
            "cpu records exceed maximum {CPU_TOPOLOGY_MAX_CPUS} CPUs"
        ));
    }
    if facts.cpus.len() != facts.possible_cpu_ids.len() {
        return Err("cpu records must cover every possible CPU (online and offline)".into());
    }

    let mut die_presence: Option<bool> = None;
    let mut previous_cpu_id: Option<u32> = None;
    for (index, cpu) in facts.cpus.iter().enumerate() {
        validate_host_cpu_id(cpu.cpu_id)?;
        if let Some(previous) = previous_cpu_id {
            if cpu.cpu_id <= previous {
                return Err("cpu records must be sorted strictly ascending by cpu_id".into());
            }
        }
        previous_cpu_id = Some(cpu.cpu_id);
        if facts.possible_cpu_ids.get(index) != Some(&cpu.cpu_id) {
            return Err(
                "cpu records must correspond exactly, in order, to possible_cpu_ids".into(),
            );
        }
        let expected_online = facts.online_cpu_ids.binary_search(&cpu.cpu_id).is_ok();
        if cpu.online != expected_online {
            return Err(format!(
                "cpu {} online flag contradicts online_cpu_ids",
                cpu.cpu_id
            ));
        }
        let expected_isolated = facts.isolated_cpu_ids.binary_search(&cpu.cpu_id).is_ok();
        if cpu.isolated != expected_isolated {
            return Err(format!(
                "cpu {} isolated flag contradicts isolated_cpu_ids",
                cpu.cpu_id
            ));
        }
        let present = cpu.die_id.is_some();
        match die_presence {
            None => die_presence = Some(present),
            Some(expected) if expected != present => {
                return Err(
                    "die_id exposure is inconsistent across CPUs (all present or all absent required)"
                        .into(),
                );
            }
            Some(_) => {}
        }
        if cpu.smt_siblings.is_empty() {
            return Err(format!("cpu {} smt_siblings must not be empty", cpu.cpu_id));
        }
        if cpu.smt_siblings.len() > CPU_TOPOLOGY_MAX_SMT_SIBLINGS {
            return Err(format!(
                "cpu {} smt_siblings exceeds maximum {}",
                cpu.cpu_id, CPU_TOPOLOGY_MAX_SMT_SIBLINGS
            ));
        }
        validate_sorted_unique_cpu_ids(&cpu.smt_siblings, "smt_siblings")?;
        if cpu.smt_siblings.binary_search(&cpu.cpu_id).is_err() {
            return Err(format!(
                "cpu {} smt_siblings must include the CPU itself",
                cpu.cpu_id
            ));
        }
        if !is_subset(&cpu.smt_siblings, &facts.possible_cpu_ids) {
            return Err(format!(
                "cpu {} smt_siblings contains a CPU outside possible_cpu_ids",
                cpu.cpu_id
            ));
        }
    }

    // Sibling symmetry/closure and topology consistency. Every sibling must
    // list back the exact same group and share the same physical core facts;
    // a physical core key must not map to two different sibling groups.
    let mut core_groups: BTreeMap<(u32, Option<u32>, u32), Vec<u32>> = BTreeMap::new();
    for cpu in &facts.cpus {
        let core_key = (cpu.package_id, cpu.die_id, cpu.core_id);
        match core_groups.get(&core_key) {
            Some(existing) if existing != &cpu.smt_siblings => {
                return Err(format!(
                    "cpu {} package/die/core key maps to conflicting SMT sibling groups",
                    cpu.cpu_id
                ));
            }
            Some(_) => {}
            None => {
                core_groups.insert(core_key, cpu.smt_siblings.clone());
            }
        }
        for &sibling_id in &cpu.smt_siblings {
            let sibling = facts
                .cpus
                .binary_search_by_key(&sibling_id, |record| record.cpu_id)
                .ok()
                .and_then(|index| facts.cpus.get(index))
                .ok_or_else(|| {
                    format!(
                        "cpu {} sibling {sibling_id} has no possible CPU record",
                        cpu.cpu_id
                    )
                })?;
            if sibling.smt_siblings != cpu.smt_siblings {
                return Err(format!(
                    "cpu {} and sibling {sibling_id} report asymmetric SMT sibling sets",
                    cpu.cpu_id
                ));
            }
            if sibling.package_id != cpu.package_id
                || sibling.die_id != cpu.die_id
                || sibling.core_id != cpu.core_id
            {
                return Err(format!(
                    "cpu {} and SMT sibling {sibling_id} contradict package/die/core ids",
                    cpu.cpu_id
                ));
            }
        }
    }

    Ok(())
}

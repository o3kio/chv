//! #1256 slice 3b host CPU topology/SMT/offline/isolated probe.
//!
//! The probe is strict and bounded: it parses canonical CPU lists, per-CPU
//! sysfs topology and SMT sibling facts for **every possible CPU** (online and
//! offline), and `/proc/cmdline` isolation evidence. Any missing, unreadable,
//! malformed, asymmetric, or contradictory fact degrades the report to
//! `PARTIAL`/`UNAVAILABLE` with detail and never fabricates topology.

use std::collections::BTreeSet;
use std::path::Path;

use chv_common::cpu_topology::{
    validate_cpu_topology_architecture, validate_cpu_topology_facts, validate_host_cpu_id,
    CpuTopologyCpuFacts, CpuTopologyFacts,
};
use chv_common::hypervisor::{
    CPU_TOPOLOGY_MAX_CPUS, CPU_TOPOLOGY_MAX_DETAIL_BYTES, CPU_TOPOLOGY_MAX_SMT_SIBLINGS,
};
use control_plane_node_api::control_plane_node_api as proto;

/// Parse a strict canonical comma-separated CPU list/range (`0-3,8,10-11`).
///
/// Canonical means ASCII decimal quantities with no leading zeroes (except
/// `"0"`), no whitespace/signs, strictly ascending non-overlapping tokens,
/// ranges with `start < end`, and every expanded CPU id inside the bounded
/// possible-CPU namespace.
pub fn parse_cpu_list(raw: &str) -> Result<Vec<u32>, String> {
    let content = raw.strip_suffix('\n').unwrap_or(raw);
    if content.is_empty() {
        return Err("CPU list is empty".into());
    }
    let mut ids = Vec::new();
    let mut previous_end: Option<u32> = None;
    for token in content.split(',') {
        if token.is_empty() {
            return Err("CPU list contains an empty token".into());
        }
        let (start, end) = match token.split_once('-') {
            Some((start, end)) => {
                if end.contains('-') {
                    return Err(format!("malformed CPU range {token:?}"));
                }
                let start = parse_canonical_decimal(start)?;
                let end = parse_canonical_decimal(end)?;
                if end <= start {
                    return Err(format!(
                        "CPU range {token:?} must be strictly ascending (not reversed or degenerate)"
                    ));
                }
                (start, end)
            }
            None => {
                let value = parse_canonical_decimal(token)?;
                (value, value)
            }
        };
        validate_host_cpu_id(end)?;
        if let Some(previous) = previous_end {
            if start <= previous {
                return Err("CPU list tokens overlap or are out of order".into());
            }
        }
        let additional = (end - start) as usize + 1;
        if ids.len().saturating_add(additional) > CPU_TOPOLOGY_MAX_CPUS {
            return Err(format!(
                "CPU list expands beyond the maximum {CPU_TOPOLOGY_MAX_CPUS} CPUs"
            ));
        }
        for id in start..=end {
            ids.push(id);
        }
        previous_end = Some(end);
    }
    Ok(ids)
}

fn parse_canonical_decimal(token: &str) -> Result<u32, String> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("malformed decimal CPU token {token:?}"));
    }
    if token.len() > 1 && token.starts_with('0') {
        return Err(format!("CPU token {token:?} has a leading zero"));
    }
    token
        .parse::<u32>()
        .map_err(|error| format!("CPU token {token:?} out of range: {error}"))
}

/// Parse the older `thread_siblings` sysfs hex CPU bitmap (32-bit groups,
/// most significant group first, comma separated).
pub fn parse_cpu_bitmap(raw: &str) -> Result<Vec<u32>, String> {
    let content = raw.strip_suffix('\n').unwrap_or(raw);
    if content.is_empty() {
        return Err("CPU bitmap is empty".into());
    }
    let mut chunks = Vec::new();
    for chunk in content.split(',') {
        if chunk.is_empty() || chunk.len() > 8 {
            return Err(format!("malformed CPU bitmap chunk {chunk:?}"));
        }
        if !chunk.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("malformed CPU bitmap chunk {chunk:?}"));
        }
        let value = u32::from_str_radix(chunk, 16)
            .map_err(|error| format!("CPU bitmap chunk {chunk:?} out of range: {error}"))?;
        chunks.push(value);
    }
    let mut ids = BTreeSet::new();
    for (reverse_index, chunk) in chunks.iter().rev().enumerate() {
        let base = reverse_index
            .checked_mul(32)
            .ok_or_else(|| "CPU bitmap is too large".to_string())?;
        for bit in 0..32u32 {
            if chunk & (1u32 << bit) != 0 {
                let id = base
                    .checked_add(bit as usize)
                    .ok_or_else(|| "CPU bitmap id overflow".to_string())?;
                let id = u32::try_from(id).map_err(|_| "CPU bitmap id overflow".to_string())?;
                validate_host_cpu_id(id)?;
                ids.insert(id);
            }
        }
    }
    if ids.is_empty() {
        return Err("CPU bitmap contains no CPUs".into());
    }
    Ok(ids.into_iter().collect())
}

fn parse_strict_sysfs_u32(content: &str, label: &str) -> Result<u32, String> {
    let trimmed = content.strip_suffix('\n').unwrap_or(content);
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "{label} is not a strict unsigned decimal integer: {content:?}"
        ));
    }
    trimmed
        .parse::<u32>()
        .map_err(|error| format!("{label} out of range: {error}"))
}

fn parse_strict_online_flag(content: &str, label: &str) -> Result<bool, String> {
    match parse_strict_sysfs_u32(content, label)? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(format!("{label} must be 0 or 1, got {other}")),
    }
}

fn read_optional_file(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{} unreadable: {error}", path.display())),
    }
}

fn read_required_file(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{} unreadable: {error}", path.display()))
}

fn parse_isolcpus_value(value: &str) -> Result<Vec<u32>, String> {
    let mut parts = value.split(',').peekable();
    while let Some(part) = parts.peek() {
        if matches!(*part, "nohz" | "domain" | "managed_irq") {
            parts.next();
        } else {
            break;
        }
    }
    let remainder: Vec<&str> = parts.collect();
    if remainder.is_empty() {
        return Err("isolcpus= has flags but no CPU list".into());
    }
    parse_cpu_list(&remainder.join(","))
}

struct CmdlineIsolation {
    isolcpus: Vec<u32>,
    nohz_full: Vec<u32>,
    rcu_nocbs: Vec<u32>,
}

fn parse_cmdline_isolation(cmdline: &str) -> Result<CmdlineIsolation, String> {
    let mut isolcpus = BTreeSet::new();
    let mut nohz_full = BTreeSet::new();
    let mut rcu_nocbs = BTreeSet::new();
    for token in cmdline.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        let target = match key {
            "isolcpus" => &mut isolcpus,
            "nohz_full" => &mut nohz_full,
            "rcu_nocbs" => &mut rcu_nocbs,
            _ => continue,
        };
        let listed = if key == "isolcpus" {
            parse_isolcpus_value(value)?
        } else {
            parse_cpu_list(value)?
        };
        target.extend(listed);
    }
    Ok(CmdlineIsolation {
        isolcpus: isolcpus.into_iter().collect(),
        nohz_full: nohz_full.into_iter().collect(),
        rcu_nocbs: rcu_nocbs.into_iter().collect(),
    })
}

fn append_detail(detail: &mut String, message: &str) {
    if detail.len() >= CPU_TOPOLOGY_MAX_DETAIL_BYTES {
        return;
    }
    if !detail.is_empty() {
        if detail.len() + 2 > CPU_TOPOLOGY_MAX_DETAIL_BYTES {
            return;
        }
        detail.push_str("; ");
    }
    let remaining = CPU_TOPOLOGY_MAX_DETAIL_BYTES.saturating_sub(detail.len());
    if message.len() <= remaining {
        detail.push_str(message);
    } else {
        let mut end = remaining;
        while end > 0 && !message.is_char_boundary(end) {
            end -= 1;
        }
        detail.push_str(&message[..end]);
    }
}

struct ProbeBuilder {
    status: proto::CpuTopologyProbeStatus,
    detail: String,
}

impl ProbeBuilder {
    fn new() -> Self {
        Self {
            status: proto::CpuTopologyProbeStatus::Ok,
            detail: String::new(),
        }
    }

    fn degrade(&mut self, message: impl AsRef<str>) {
        if self.status == proto::CpuTopologyProbeStatus::Ok {
            self.status = proto::CpuTopologyProbeStatus::Partial;
        }
        append_detail(&mut self.detail, message.as_ref());
    }

    fn unavailable(&mut self, message: impl AsRef<str>) {
        self.status = proto::CpuTopologyProbeStatus::Unavailable;
        append_detail(&mut self.detail, message.as_ref());
    }
}

fn empty_inventory(
    builder: &mut ProbeBuilder,
    architecture: &str,
    probed_unix_ms: i64,
    possible: Vec<u32>,
    online: Vec<u32>,
    offline: Vec<u32>,
    isolated: Vec<u32>,
) -> proto::CpuTopologyInventory {
    proto::CpuTopologyInventory {
        status: builder.status as i32,
        architecture: architecture.to_string(),
        probed_unix_ms,
        detail: builder.detail.clone(),
        possible_cpu_ids: possible,
        online_cpu_ids: online,
        offline_cpu_ids: offline,
        isolated_cpu_ids: isolated,
        cpus: Vec::new(),
    }
}

fn subset_of(ids: &[u32], possible: &[u32]) -> bool {
    ids.iter().all(|id| possible.binary_search(id).is_ok())
}

fn read_topology_u32(path: &Path, label: &str) -> Result<u32, String> {
    let content = read_required_file(path)?;
    parse_strict_sysfs_u32(&content, label)
}

/// Pure probe over injected sysfs (`/sys/devices/system/cpu`) and cmdline
/// (`/proc/cmdline`) roots. Never panics on hostile/unreadable host content.
pub fn parse_cpu_topology_inventory(
    sysfs_root: &Path,
    cmdline_path: &Path,
    architecture: &str,
    probed_unix_ms: i64,
) -> proto::CpuTopologyInventory {
    let mut builder = ProbeBuilder::new();
    if let Err(error) = validate_cpu_topology_architecture(architecture) {
        builder.unavailable(format!("architecture invalid: {error}"));
        return empty_inventory(
            &mut builder,
            architecture,
            probed_unix_ms,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
    }

    let possible_path = sysfs_root.join("possible");
    let possible = match read_required_file(&possible_path).and_then(|c| parse_cpu_list(&c)) {
        Ok(possible) => possible,
        Err(error) => {
            builder.unavailable(format!("possible CPUs: {error}"));
            return empty_inventory(
                &mut builder,
                architecture,
                probed_unix_ms,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
        }
    };

    let online_path = sysfs_root.join("online");
    let online = match read_required_file(&online_path).and_then(|c| parse_cpu_list(&c)) {
        Ok(online) => online,
        Err(error) => {
            builder.unavailable(format!("online CPUs: {error}"));
            return empty_inventory(
                &mut builder,
                architecture,
                probed_unix_ms,
                possible,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
        }
    };

    if !subset_of(&online, &possible) {
        builder.degrade("online_cpu_ids contains a CPU outside possible_cpu_ids");
    }
    let offline: Vec<u32> = possible
        .iter()
        .copied()
        .filter(|id| online.binary_search(id).is_err())
        .collect();

    // `present` is supplemental: validate it when exposed, but do not invent
    // online/offline state from it.
    match read_optional_file(&sysfs_root.join("present")) {
        Ok(Some(content)) => match parse_cpu_list(&content) {
            Ok(present) => {
                if !subset_of(&present, &possible) {
                    builder.degrade("present contains a CPU outside possible_cpu_ids");
                } else if !subset_of(&online, &present) {
                    builder.degrade("online CPUs are not all present");
                }
            }
            Err(error) => builder.degrade(format!("present CPUs: {error}")),
        },
        Ok(None) => {}
        Err(error) => builder.degrade(error),
    }

    // `isolated` sysfs list is optional on older kernels. When present it is
    // cross-checked against cmdline `isolcpus=`.
    let sysfs_isolated: Option<Vec<u32>> = match read_optional_file(&sysfs_root.join("isolated")) {
        Ok(Some(content)) => {
            let trimmed = content.strip_suffix('\n').unwrap_or(&content);
            if trimmed.is_empty() {
                Some(Vec::new())
            } else {
                match parse_cpu_list(&content) {
                    Ok(ids) => {
                        if !subset_of(&ids, &possible) {
                            builder
                                .degrade("sysfs isolated contains a CPU outside possible_cpu_ids");
                        }
                        Some(ids)
                    }
                    Err(error) => {
                        builder.degrade(format!("sysfs isolated CPUs: {error}"));
                        None
                    }
                }
            }
        }
        Ok(None) => None,
        Err(error) => {
            builder.degrade(error);
            None
        }
    };

    let mut isolated_set: BTreeSet<u32> = sysfs_isolated
        .iter()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>();
    match read_required_file(cmdline_path).and_then(|c| parse_cmdline_isolation(&c)) {
        Ok(cmdline) => {
            for (label, ids) in [
                ("isolcpus", &cmdline.isolcpus),
                ("nohz_full", &cmdline.nohz_full),
                ("rcu_nocbs", &cmdline.rcu_nocbs),
            ] {
                if !subset_of(ids, &possible) {
                    builder.degrade(format!(
                        "cmdline {label}= contains a CPU outside possible_cpu_ids"
                    ));
                }
                isolated_set.extend(ids.iter().copied());
            }
            if let Some(sysfs_ids) = &sysfs_isolated {
                if sysfs_ids.as_slice() != cmdline.isolcpus.as_slice() {
                    builder.degrade("sysfs isolated contradicts cmdline isolcpus= CPU ids");
                }
            }
        }
        Err(error) => builder.degrade(format!("cmdline isolation: {error}")),
    }
    let isolated: Vec<u32> = isolated_set.into_iter().collect();

    let mut cpus = Vec::with_capacity(possible.len());
    let mut die_present: Option<bool> = None;
    for &cpu_id in &possible {
        let cpu_dir = sysfs_root.join(format!("cpu{cpu_id}"));
        let expected_online = online.binary_search(&cpu_id).is_ok();
        let mut cpu_failed = false;

        match read_optional_file(&cpu_dir.join("online")) {
            Ok(Some(content)) => {
                match parse_strict_online_flag(&content, &format!("cpu{cpu_id}/online")) {
                    Ok(actual) if actual == expected_online => {}
                    Ok(_) => {
                        builder.degrade(format!(
                            "cpu{cpu_id}/online contradicts the online CPU list"
                        ));
                        cpu_failed = true;
                    }
                    Err(error) => {
                        builder.degrade(error);
                        cpu_failed = true;
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                builder.degrade(error);
                cpu_failed = true;
            }
        }

        let topology_dir = cpu_dir.join("topology");
        let package_id = match read_topology_u32(
            &topology_dir.join("physical_package_id"),
            &format!("cpu{cpu_id} physical_package_id"),
        ) {
            Ok(value) => value,
            Err(error) => {
                builder.degrade(error);
                cpu_failed = true;
                0
            }
        };
        let core_id = match read_topology_u32(
            &topology_dir.join("core_id"),
            &format!("cpu{cpu_id} core_id"),
        ) {
            Ok(value) => value,
            Err(error) => {
                builder.degrade(error);
                cpu_failed = true;
                0
            }
        };
        let die_id = match read_optional_file(&topology_dir.join("die_id")) {
            Ok(Some(content)) => {
                match parse_strict_sysfs_u32(&content, &format!("cpu{cpu_id} die_id")) {
                    Ok(value) => Some(value),
                    Err(error) => {
                        builder.degrade(error);
                        cpu_failed = true;
                        None
                    }
                }
            }
            Ok(None) => None,
            Err(error) => {
                builder.degrade(error);
                cpu_failed = true;
                None
            }
        };
        if !cpu_failed {
            let present = die_id.is_some();
            match die_present {
                None => die_present = Some(present),
                Some(expected) if expected != present => {
                    builder.degrade(format!(
                        "cpu{cpu_id} die_id exposure is inconsistent across CPUs"
                    ));
                    cpu_failed = true;
                }
                Some(_) => {}
            }
        }

        let siblings_path = topology_dir.join("thread_siblings_list");
        let siblings = match read_optional_file(&siblings_path) {
            Ok(Some(content)) => parse_cpu_list(&content)
                .map_err(|error| format!("cpu{cpu_id} thread_siblings_list: {error}")),
            Ok(None) => match read_optional_file(&topology_dir.join("thread_siblings")) {
                Ok(Some(content)) => parse_cpu_bitmap(&content)
                    .map_err(|error| format!("cpu{cpu_id} thread_siblings: {error}")),
                Ok(None) => Err(format!(
                    "cpu{cpu_id} topology has neither thread_siblings_list nor thread_siblings"
                )),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        let siblings = match siblings {
            Ok(siblings) => siblings,
            Err(error) => {
                builder.degrade(error);
                cpu_failed = true;
                Vec::new()
            }
        };

        if !cpu_failed {
            if siblings.len() > CPU_TOPOLOGY_MAX_SMT_SIBLINGS {
                builder.degrade(format!(
                    "cpu{cpu_id} smt_siblings exceeds maximum {CPU_TOPOLOGY_MAX_SMT_SIBLINGS}"
                ));
                cpu_failed = true;
            } else if siblings.binary_search(&cpu_id).is_err() {
                builder.degrade(format!(
                    "cpu{cpu_id} smt_siblings does not include the CPU itself"
                ));
                cpu_failed = true;
            } else if !subset_of(&siblings, &possible) {
                builder.degrade(format!(
                    "cpu{cpu_id} smt_siblings contains a CPU outside possible_cpu_ids"
                ));
                cpu_failed = true;
            }
        }

        if !cpu_failed {
            cpus.push(CpuTopologyCpuFacts {
                cpu_id,
                online: expected_online,
                isolated: isolated.binary_search(&cpu_id).is_ok(),
                package_id,
                die_id,
                core_id,
                smt_siblings: siblings,
            });
        }
    }

    if builder.status == proto::CpuTopologyProbeStatus::Ok {
        if cpus.len() != possible.len() {
            builder.degrade("not every possible CPU produced complete topology facts");
        }
        let facts = CpuTopologyFacts {
            architecture: architecture.to_string(),
            probed_unix_ms,
            detail: None,
            possible_cpu_ids: possible.clone(),
            online_cpu_ids: online.clone(),
            offline_cpu_ids: offline.clone(),
            isolated_cpu_ids: isolated.clone(),
            cpus: cpus.clone(),
        };
        if let Err(error) = validate_cpu_topology_facts(&facts) {
            builder.degrade(format!("CPU topology consistency: {error}"));
        }
    }

    if builder.status != proto::CpuTopologyProbeStatus::Ok {
        // Never expose a partial/fabricated record set; CP withdraws on any
        // non-OK report and future consumers fail closed.
        cpus.clear();
    }

    let cpus = cpus
        .into_iter()
        .map(|cpu| proto::CpuTopologyCpu {
            cpu_id: cpu.cpu_id,
            online: cpu.online,
            isolated: cpu.isolated,
            package_id: cpu.package_id,
            die_id: cpu.die_id,
            core_id: cpu.core_id,
            smt_siblings: cpu.smt_siblings,
        })
        .collect();

    proto::CpuTopologyInventory {
        status: builder.status as i32,
        architecture: architecture.to_string(),
        probed_unix_ms,
        detail: builder.detail,
        possible_cpu_ids: possible,
        online_cpu_ids: online,
        offline_cpu_ids: offline,
        isolated_cpu_ids: isolated,
        cpus,
    }
}

/// Probe the live host CPU topology for the periodic inventory report.
pub fn probe_cpu_topology_inventory() -> proto::CpuTopologyInventory {
    parse_cpu_topology_inventory(
        Path::new("/sys/devices/system/cpu"),
        Path::new("/proc/cmdline"),
        std::env::consts::ARCH,
        chv_common::now_unix_ms(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn ok_fixture(root: &Path, cmdline: &str) {
        let sysfs = root.join("cpu");
        write_file(&sysfs.join("possible"), "0-3\n");
        write_file(&sysfs.join("online"), "0-1\n");
        write_file(&sysfs.join("present"), "0-1\n");
        write_file(&sysfs.join("isolated"), "1\n");
        for (cpu, online, core, siblings) in [
            (0u32, None, 0u32, "0,2\n"),
            (1, Some("1\n"), 1, "1,3\n"),
            (2, Some("0\n"), 0, "0,2\n"),
            (3, Some("0\n"), 1, "1,3\n"),
        ] {
            let dir = sysfs.join(format!("cpu{cpu}"));
            if let Some(online) = online {
                write_file(&dir.join("online"), online);
            }
            write_file(&dir.join("topology/physical_package_id"), "0\n");
            write_file(&dir.join("topology/die_id"), "0\n");
            write_file(&dir.join("topology/core_id"), &format!("{core}\n"));
            write_file(&dir.join("topology/thread_siblings_list"), siblings);
        }
        write_file(&root.join("cmdline"), cmdline);
    }

    #[test]
    fn cpu_list_parse_expands_canonical_ranges_and_ids() {
        assert_eq!(parse_cpu_list("0\n").unwrap(), vec![0]);
        assert_eq!(
            parse_cpu_list("0-3,8,10-11\n").unwrap(),
            vec![0, 1, 2, 3, 8, 10, 11]
        );
    }

    #[test]
    fn cpu_list_parse_rejects_malformed_duplicate_overlap_or_out_of_range() {
        for bad in [
            "", ",", "0,", "0-", "-1", "+1", "01", "0-0", "3-1", "0-1,1-2", "2,1", " 0", "0 ",
            "0,,1", "0-4096", "0-8191",
        ] {
            assert!(parse_cpu_list(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn cpu_bitmap_parse_handles_older_thread_siblings_format() {
        assert_eq!(parse_cpu_bitmap("00000009\n").unwrap(), vec![0, 3]);
        assert_eq!(parse_cpu_bitmap("00000000,00000003\n").unwrap(), vec![0, 1]);
        for bad in ["", "\n", "0", "zz", "123456789", "1,"] {
            assert!(parse_cpu_bitmap(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn probe_ok_covers_online_and_offline_possible_cpus_and_die_absent() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1\n");
        let inventory = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1234,
        );
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Ok as i32,
            "{}",
            inventory.detail
        );
        assert_eq!(inventory.architecture, "x86_64");
        assert_eq!(inventory.probed_unix_ms, 1234);
        assert_eq!(inventory.possible_cpu_ids, vec![0, 1, 2, 3]);
        assert_eq!(inventory.online_cpu_ids, vec![0, 1]);
        assert_eq!(inventory.offline_cpu_ids, vec![2, 3]);
        assert_eq!(inventory.isolated_cpu_ids, vec![1]);
        assert_eq!(inventory.cpus.len(), 4);
        let offline = inventory.cpus.iter().find(|c| c.cpu_id == 2).unwrap();
        assert!(!offline.online);
        assert_eq!(offline.smt_siblings, vec![0, 2]);
        let cpu1 = inventory.cpus.iter().find(|c| c.cpu_id == 1).unwrap();
        assert!(cpu1.isolated);
        assert_eq!(cpu1.die_id, Some(0));
    }

    #[test]
    fn probe_ok_with_all_die_ids_absent() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1\n");
        for cpu in 0..4 {
            std::fs::remove_file(dir.path().join(format!("cpu/cpu{cpu}/topology/die_id"))).unwrap();
        }
        let inventory = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Ok as i32,
            "{}",
            inventory.detail
        );
        assert!(inventory.cpus.iter().all(|c| c.die_id.is_none()));
    }

    #[test]
    fn probe_falls_back_to_older_thread_siblings_bitmap() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1\n");
        std::fs::remove_file(dir.path().join("cpu/cpu0/topology/thread_siblings_list")).unwrap();
        write_file(
            &dir.path().join("cpu/cpu0/topology/thread_siblings"),
            "00000005\n",
        );
        let inventory = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Ok as i32,
            "{}",
            inventory.detail
        );
        assert_eq!(inventory.cpus[0].smt_siblings, vec![0, 2]);
    }

    #[test]
    fn probe_missing_offline_cpu_topology_is_partial_and_emits_no_records() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1\n");
        std::fs::remove_dir_all(dir.path().join("cpu/cpu2/topology")).unwrap();
        let inventory = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );
        assert!(inventory.cpus.is_empty());
        assert!(!inventory.detail.is_empty());
    }

    #[test]
    fn probe_asymmetric_or_non_symmetric_siblings_is_partial() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1\n");
        write_file(
            &dir.path().join("cpu/cpu1/topology/thread_siblings_list"),
            "1\n",
        );
        let inventory = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );
        assert!(inventory.cpus.is_empty());
        assert!(!inventory.detail.is_empty());
    }

    #[test]
    fn probe_contradictory_online_file_and_die_exposure_is_partial() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1\n");
        write_file(&dir.path().join("cpu/cpu2/online"), "1\n");
        let before = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(before.status, proto::CpuTopologyProbeStatus::Partial as i32);
        write_file(&dir.path().join("cpu/cpu2/online"), "0\n");
        std::fs::remove_file(dir.path().join("cpu/cpu2/topology/die_id")).unwrap();
        let mismatched = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            mismatched.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );
    }

    #[test]
    fn probe_cmdline_isolation_supplements_and_cross_checks_sysfs() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=1 nohz_full=2 rcu_nocbs=3\n");
        std::fs::remove_file(dir.path().join("cpu/isolated")).unwrap();
        let inventory = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Ok as i32,
            "{}",
            inventory.detail
        );
        assert_eq!(inventory.isolated_cpu_ids, vec![1, 2, 3]);

        write_file(&dir.path().join("cpu/isolated"), "2\n");
        let mismatch = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            mismatch.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );
    }

    #[test]
    fn probe_malformed_or_out_of_possible_isolation_and_missing_root_degrade() {
        let dir = tempdir().unwrap();
        ok_fixture(dir.path(), "isolcpus=9\n");
        let out_of_possible = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            out_of_possible.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );
        write_file(&dir.path().join("cmdline"), "isolcpus=0-1,1\n");
        let malformed = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            malformed.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );

        let missing = parse_cpu_topology_inventory(
            &dir.path().join("does-not-exist"),
            &dir.path().join("cmdline"),
            "x86_64",
            1,
        );
        assert_eq!(
            missing.status,
            proto::CpuTopologyProbeStatus::Unavailable as i32
        );
        let bad_arch = parse_cpu_topology_inventory(
            &dir.path().join("cpu"),
            &dir.path().join("cmdline"),
            "",
            1,
        );
        assert_eq!(
            bad_arch.status,
            proto::CpuTopologyProbeStatus::Unavailable as i32
        );
    }

    #[test]
    fn probe_detail_is_bounded_for_many_broken_cpus() {
        let dir = tempdir().unwrap();
        let sysfs = dir.path().join("cpu");
        write_file(
            &sysfs.join("possible"),
            &format!("0-{}\n", CPU_TOPOLOGY_MAX_CPUS - 1),
        );
        write_file(&sysfs.join("online"), "0\n");
        write_file(&dir.path().join("cmdline"), "");
        let inventory =
            parse_cpu_topology_inventory(&sysfs, &dir.path().join("cmdline"), "x86_64", 1);
        assert_eq!(
            inventory.status,
            proto::CpuTopologyProbeStatus::Partial as i32
        );
        assert!(inventory.detail.len() <= CPU_TOPOLOGY_MAX_DETAIL_BYTES);
        assert!(inventory.cpus.is_empty());
    }
}

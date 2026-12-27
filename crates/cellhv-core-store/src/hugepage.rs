//! #1256 slice 2: host hugepage inventory snapshot types and durable
//! reservation projection/admission over existing Core rows.
//!
//! No Core SQLite migration is added. Every reservation is derived from
//! durable `vms` rows (including unproven tombstones) and
//! `migration_destination_staging` rows in `state='staged'` inside the same
//! `BEGIN IMMEDIATE` transaction that accepts the mutation.

use cellhv_core_types::{
    validate_hugepage_size_bytes, MigrationRole, ObservedPowerState, Operation, OperationKind,
    VmDefinition,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Result, StoreError};

/// CP/agent freshness bound for persisted inventory facts.
pub const HUGEPAGE_INVENTORY_STALE_AFTER_SECONDS: u64 = 45;
/// Node-admission freshness bound for the fresh host probe snapshot.
pub const HUGEPAGE_INVENTORY_STALE_AFTER_MS: u64 = 45_000;
/// Bounded future-skew tolerance for probe timestamps.
pub const HUGEPAGE_INVENTORY_FUTURE_SKEW_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HugePageProbeStatus {
    Ok,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugePagePoolSnapshot {
    pub page_size_bytes: u64,
    pub total_pages: u64,
    pub free_pages: u64,
    pub reserved_pages: u64,
    pub surplus_pages: u64,
}

/// Transport-neutral copy of one live host hugepage probe result supplied by
/// the agent composition at the Core admission boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugePageHostSnapshot {
    pub status: HugePageProbeStatus,
    pub default_page_size_bytes: u64,
    pub probed_unix_ms: u64,
    pub pools: Vec<HugePagePoolSnapshot>,
    pub detail: Option<String>,
}

impl HugePageHostSnapshot {
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            status: HugePageProbeStatus::Unavailable,
            default_page_size_bytes: 0,
            probed_unix_ms: 0,
            pools: Vec::new(),
            detail: Some(detail.into()),
        }
    }

    pub fn ok(
        default_page_size_bytes: u64,
        probed_unix_ms: u64,
        pools: Vec<HugePagePoolSnapshot>,
    ) -> Self {
        Self {
            status: HugePageProbeStatus::Ok,
            default_page_size_bytes,
            probed_unix_ms,
            pools,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugePageReservationOwner {
    pub vm_id: String,
    pub page_size_bytes: u64,
    pub pages: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HugePageReservationProjection {
    pub owners: Vec<HugePageReservationOwner>,
}

impl HugePageReservationProjection {
    pub fn reserved_pages(&self, page_size_bytes: u64) -> u64 {
        self.owners
            .iter()
            .filter(|owner| owner.page_size_bytes == page_size_bytes)
            .fold(0u64, |sum, owner| sum.saturating_add(owner.pages))
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn version_i64(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| StoreError::InvalidDomain(format!("resource version {value} exceeds i64")))
}

fn refusal(code: &str, reason: impl Into<String>) -> StoreError {
    StoreError::InvalidDomain(format!("{code}: {}", reason.into()))
}

fn parse_definitions(
    rows: Vec<(String, String, i64, Option<String>)>,
) -> Result<Vec<(VmDefinition, i64, bool)>> {
    let mut out = Vec::with_capacity(rows.len());
    for (expected_id, definition_json, version, deleted_at) in rows {
        let definition: VmDefinition = serde_json::from_str(&definition_json)?;
        if definition.id.as_str() != expected_id {
            return Err(StoreError::Integrity(format!(
                "VM {expected_id} definition_json id disagrees with vms row"
            )));
        }
        out.push((definition, version, deleted_at.is_some()));
    }
    Ok(out)
}

/// All live (non-tombstoned) `vms` row definitions keyed by VM id. Used to
/// resolve the subject definition for start/restore even when its reservation
/// was released by durable source-completion proof.
fn collect_live_definitions(conn: &Connection) -> Result<BTreeMap<String, VmDefinition>> {
    let mut statement = conn.prepare(
        "SELECT vm_id,definition_json,resource_version,deleted_at FROM vms WHERE deleted_at IS NULL ORDER BY vm_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let parsed = parse_definitions(rows)?;
    Ok(parsed
        .into_iter()
        .map(|(definition, _, _)| (definition.id.as_str().to_owned(), definition))
        .collect())
}

/// Durable reservation owners keyed by VM id so a staged destination row and
/// its canonical VM row are never double-counted. Tombstoned rows are counted
/// unless durable cleanup/VMM-absence proof exists. A live source row is
/// released only after a durable terminal source migration completion at the
/// exact row version (send returned after VMM exit and cutover was observed).
fn collect_owner_definitions(conn: &Connection) -> Result<BTreeMap<String, VmDefinition>> {
    let mut statement = conn.prepare(
        "SELECT vm_id,definition_json,resource_version,deleted_at FROM vms ORDER BY vm_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let parsed = parse_definitions(rows)?;
    let mut owners: BTreeMap<String, VmDefinition> = BTreeMap::new();
    let mut tombstone_candidates: Vec<(VmDefinition, i64)> = Vec::new();
    for (definition, version, tombstoned) in parsed {
        if !tombstoned {
            let version = crate::resource_version(version)?;
            let source_completed: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM migration_records r JOIN operations o ON o.operation_id=r.operation_id WHERE r.vm_id=?1 AND r.role='source' AND r.local_phase='completed' AND r.active=0 AND r.terminal_at IS NOT NULL AND r.send_invoked_at IS NOT NULL AND r.cutover_observed_at IS NOT NULL AND o.kind='migrate_vm' AND o.vm_id=r.vm_id AND CAST(json_extract(o.request_json,'$.expected_vm_version') AS INTEGER)=?2)",
                params![definition.id.as_str(), version_i64(version.get())?],
                |row| row.get(0),
            )?;
            if !source_completed {
                owners.insert(definition.id.as_str().to_owned(), definition);
            }
        } else {
            tombstone_candidates.push((definition, version));
        }
    }
    // Staging rows in state='staged' own a standby reservation unless a live
    // canonical row with the same VM id already owns it.
    let mut staging_statement = conn.prepare(
        "SELECT vm_id,definition_json FROM migration_destination_staging WHERE state='staged' ORDER BY vm_id,migration_id",
    )?;
    let staging_rows = staging_statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (expected_id, definition_json) in staging_rows {
        if owners.contains_key(&expected_id) {
            continue;
        }
        let definition: VmDefinition = serde_json::from_str(&definition_json)?;
        if definition.id.as_str() != expected_id {
            return Err(StoreError::Integrity(format!(
                "staging definition for VM {expected_id} disagrees with staging row"
            )));
        }
        owners.insert(expected_id, definition);
    }
    for (definition, version) in tombstone_candidates {
        let vm_id = definition.id.clone();
        let version = crate::resource_version(version)?;
        if super::staging_tombstone_is_exact_cleaned_row(conn, &vm_id, version)? {
            continue;
        }
        let expected_previous = version.get().checked_sub(1).ok_or_else(|| {
            StoreError::Integrity(format!("tombstoned VM {vm_id} has resource_version 0"))
        })?;
        let delete_succeeded: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE kind='delete_vm' AND vm_id=?1 AND status='succeeded' AND CAST(json_extract(request_json,'$.expected_vm_version') AS INTEGER)=?2)",
            params![vm_id.as_str(), version_i64(expected_previous)?],
            |row| row.get(0),
        )?;
        if delete_succeeded {
            continue;
        }
        owners
            .entry(vm_id.as_str().to_owned())
            .or_insert(definition);
    }
    Ok(owners)
}

fn effective_hugepage_policy(definition: &VmDefinition) -> Option<(Option<u64>, u64)> {
    let tuning = definition.hypervisor_tuning.as_ref()?;
    if tuning.memory_hugepages != Some(true) {
        return None;
    }
    Some((
        tuning.memory_hugepage_size_bytes,
        definition.compute.memory_bytes,
    ))
}

fn resolve_pages(
    definition: &VmDefinition,
    snapshot: &HugePageHostSnapshot,
) -> Result<Option<(u64, u64)>> {
    let Some((explicit_size, memory_bytes)) = effective_hugepage_policy(definition) else {
        return Ok(None);
    };
    let page_size = match explicit_size {
        Some(size) => size,
        None => snapshot.default_page_size_bytes,
    };
    if page_size == 0 {
        return Err(refusal(
            "HUGE_PAGE_SIZE_UNSUPPORTED",
            format!(
                "vm {} requests hugepages without an explicit size and host default hugepage size is unknown",
                definition.id
            ),
        ));
    }
    if let Err(reason) = validate_hugepage_size_bytes(page_size) {
        return Err(refusal(
            "HUGE_PAGE_SIZE_UNSUPPORTED",
            format!(
                "vm {} hugepage size {page_size} bytes is unsupported: {reason}",
                definition.id
            ),
        ));
    }
    if memory_bytes == 0 || memory_bytes % page_size != 0 {
        return Err(refusal(
            "HUGE_PAGE_SIZE_UNSUPPORTED",
            format!(
                "vm {} memory_bytes {memory_bytes} is not a positive exact multiple of hugepage size {page_size}",
                definition.id
            ),
        ));
    }
    Ok(Some((page_size, memory_bytes / page_size)))
}

fn validate_probe(snapshot: &HugePageHostSnapshot) -> Result<BTreeMap<u64, &HugePagePoolSnapshot>> {
    if snapshot.status != HugePageProbeStatus::Ok {
        return Err(refusal(
            "HUGE_PAGE_INVENTORY_UNAVAILABLE",
            format!(
                "host hugepage inventory is not OK ({:?}): {}",
                snapshot.status,
                snapshot.detail.as_deref().unwrap_or("no detail")
            ),
        ));
    }
    let now = now_unix_ms();
    if snapshot.probed_unix_ms == 0
        || snapshot.probed_unix_ms > now.saturating_add(HUGEPAGE_INVENTORY_FUTURE_SKEW_MS)
        || now.saturating_sub(snapshot.probed_unix_ms) > HUGEPAGE_INVENTORY_STALE_AFTER_MS
    {
        return Err(refusal(
            "HUGE_PAGE_INVENTORY_UNAVAILABLE",
            format!(
                "host hugepage inventory probe timestamp {} is stale or in the future relative to now {now}",
                snapshot.probed_unix_ms
            ),
        ));
    }
    let mut pools = BTreeMap::new();
    for pool in &snapshot.pools {
        if pool.page_size_bytes == 0 {
            return Err(refusal(
                "HUGE_PAGE_INVENTORY_UNAVAILABLE",
                format!(
                    "host hugepage inventory pool {} bytes is internally inconsistent",
                    pool.page_size_bytes
                ),
            ));
        }
        if pools.insert(pool.page_size_bytes, pool).is_some() {
            return Err(refusal(
                "HUGE_PAGE_INVENTORY_UNAVAILABLE",
                format!(
                    "host hugepage inventory reports duplicate pool {} bytes",
                    pool.page_size_bytes
                ),
            ));
        }
    }
    Ok(pools)
}

fn node_id(conn: &Connection) -> String {
    conn.query_row(
        "SELECT host_id FROM host_identity WHERE singleton_key=1",
        [],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or_else(|| "<unknown>".to_owned())
}

fn check_admission(
    conn: &Connection,
    owners: &BTreeMap<String, VmDefinition>,
    snapshot: &HugePageHostSnapshot,
    requested: Option<(u64, u64, &VmDefinition)>,
    require_free: bool,
) -> Result<()> {
    let pools = validate_probe(snapshot)?;
    let mut totals: BTreeMap<u64, u64> = BTreeMap::new();
    for definition in owners.values() {
        if let Some((page_size, pages)) = resolve_pages(definition, snapshot)? {
            let entry = totals.entry(page_size).or_insert(0);
            *entry = entry.checked_add(pages).ok_or_else(|| {
                refusal(
                    "HUGE_PAGE_CAPACITY_EXHAUSTED",
                    format!("hugepage reservation page-sum overflow for size {page_size}"),
                )
            })?;
        }
    }
    let node = node_id(conn);
    for (page_size, reserved) in &totals {
        let Some(pool) = pools.get(page_size) else {
            return Err(refusal(
                "HUGE_PAGE_SIZE_UNSUPPORTED",
                format!("node {node}: host has no hugepage pool for size {page_size} bytes"),
            ));
        };
        if *reserved > pool.total_pages {
            return Err(refusal(
                "HUGE_PAGE_CAPACITY_EXHAUSTED",
                format!(
                    "node {node}: size {page_size} bytes reserved_pages={reserved} exceeds total_pages={} (free_pages={})",
                    pool.total_pages, pool.free_pages
                ),
            ));
        }
    }
    if let Some((page_size, pages, definition)) = requested {
        let Some(pool) = pools.get(&page_size) else {
            return Err(refusal(
                "HUGE_PAGE_SIZE_UNSUPPORTED",
                format!(
                    "node {node}: vm {} requested hugepage size {page_size} bytes but host has no such pool",
                    definition.id
                ),
            ));
        };
        let reserved = totals.get(&page_size).copied().unwrap_or(0);
        if require_free && pool.free_pages < pages {
            return Err(refusal(
                "HUGE_PAGE_CAPACITY_EXHAUSTED",
                format!(
                    "node {node}: vm {} size={page_size} bytes requested_pages={pages} required_pages={pages} reserved_pages={reserved} total_pages={} free_pages={}",
                    definition.id, pool.total_pages, pool.free_pages
                ),
            ));
        }
    }
    Ok(())
}

/// Validate the #1256 slice 2 `UpdateVm` hugepage-policy contract inside the
/// acceptance transaction. Only the coherent hugepage pair may change, only
/// while the VM is non-live (Created/Stopped/Failed) and has no in-flight
/// operation or active migration. Every other tuning field stays immutable.
fn validate_update_vm_hugepage_transition(conn: &Connection, desired: &VmDefinition) -> Result<()> {
    desired
        .validate()
        .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
    let current_json: Option<String> = conn
        .query_row(
            "SELECT definition_json FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
            [desired.id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    let Some(current_json) = current_json else {
        return Ok(());
    };
    let current: VmDefinition = serde_json::from_str(&current_json)?;
    let pair = |definition: &VmDefinition| {
        definition
            .hypervisor_tuning
            .as_ref()
            .map(|tuning| (tuning.memory_hugepages, tuning.memory_hugepage_size_bytes))
            .unwrap_or((None, None))
    };
    let normalized = |definition: &VmDefinition| {
        let mut tuning = definition.hypervisor_tuning.clone().unwrap_or_default();
        tuning.memory_hugepages = None;
        tuning.memory_hugepage_size_bytes = None;
        tuning
    };
    if desired.hypervisor_tuning == current.hypervisor_tuning {
        return Ok(());
    }
    let pair_changed = pair(desired) != pair(&current);
    if !pair_changed || normalized(desired) != normalized(&current) {
        return Err(StoreError::InvalidDomain(
            "update definitions cannot change hypervisor tuning; only the coherent hugepage policy pair (memory_hugepages and memory_hugepage_size_bytes) is mutable".to_owned(),
        ));
    }
    if desired.compute != current.compute || desired.balloon != current.balloon {
        return Err(StoreError::InvalidDomain(
            "update definitions cannot change hugepage policy together with compute or balloon target".to_owned(),
        ));
    }
    let observed: String = conn.query_row(
        "SELECT observed_power_state FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
        [desired.id.as_str()],
        |row| row.get(0),
    )?;
    let live = !matches!(observed.as_str(), "created" | "stopped" | "failed");
    let in_flight: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operations WHERE vm_id=?1 AND status IN ('accepted','running'))",
        [desired.id.as_str()],
        |row| row.get(0),
    )?;
    let active_migration: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM migration_records WHERE vm_id=?1 AND active=1)",
        [desired.id.as_str()],
        |row| row.get(0),
    )?;
    if live || in_flight || active_migration {
        return Err(refusal(
            "HUGE_PAGE_UPDATE_REQUIRES_STOPPED",
            format!(
                "hugepage policy update requires a non-live VM with no in-flight lifecycle, migration, restore, or snapshot operation (observed state {observed})"
            ),
        ));
    }
    Ok(())
}

/// Enforce host inventory/size/reservation invariants for an ordinary
/// `accept_operation` mutation before it writes desired state or journal rows.
pub(crate) fn enforce_operation_admission(
    conn: &Connection,
    operation: &Operation,
    desired_vm: Option<&VmDefinition>,
    snapshot: Option<&HugePageHostSnapshot>,
) -> Result<()> {
    let vm_id = operation.vm_id().map(|id| id.as_str());
    let current_owners = collect_owner_definitions(conn)?;
    let live_definitions = collect_live_definitions(conn)?;
    let current_definition = vm_id.and_then(|id| live_definitions.get(id).cloned());

    let (relevant, require_free, owners) = match operation.kind {
        OperationKind::CreateVm => {
            let Some(definition) = desired_vm else {
                return Ok(());
            };
            definition
                .validate()
                .map_err(|error| StoreError::InvalidDomain(error.to_string()))?;
            if effective_hugepage_policy(definition).is_none() {
                return Ok(());
            }
            let mut projected = current_owners.clone();
            projected.insert(definition.id.as_str().to_owned(), definition.clone());
            (true, true, projected)
        }
        OperationKind::UpdateVm => {
            let Some(definition) = desired_vm else {
                return Ok(());
            };
            validate_update_vm_hugepage_transition(conn, definition)?;
            let new_effective = effective_hugepage_policy(definition);
            if new_effective.is_none() {
                // Disabling/clearing hugepages releases reservation; no new
                // host capacity or probe is required.
                return Ok(());
            }
            let old_pages = current_definition.as_ref().and_then(|old| {
                let old_policy = effective_hugepage_policy(old);
                match (old_policy, snapshot) {
                    (Some((Some(size), bytes)), _) if bytes % size == 0 => {
                        Some((size, bytes / size))
                    }
                    (Some((None, bytes)), Some(snapshot)) => {
                        let size = snapshot.default_page_size_bytes;
                        if size != 0 && bytes % size == 0 {
                            Some((size, bytes / size))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            });
            let new_pages =
                snapshot.and_then(|snapshot| resolve_pages(definition, snapshot).ok().flatten());
            let require_free = match (old_pages, new_pages) {
                (Some(old), Some(new)) => old != new,
                _ => true,
            };
            let mut projected = current_owners.clone();
            projected.insert(definition.id.as_str().to_owned(), definition.clone());
            (true, require_free, projected)
        }
        OperationKind::StartVm | OperationKind::RebootVm | OperationKind::ResumeVm => {
            let Some(definition) = current_definition.as_ref() else {
                return Ok(());
            };
            if effective_hugepage_policy(definition).is_none() {
                return Ok(());
            }
            let observed: Option<ObservedPowerState> = conn
                .query_row(
                    "SELECT observed_power_state FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
                    [definition.id.as_str()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|raw| super::parse_observed_power_state(&raw).ok());
            let require_free = !matches!(
                observed,
                Some(ObservedPowerState::Running | ObservedPowerState::Paused)
            );
            let mut projected = current_owners.clone();
            projected
                .entry(definition.id.as_str().to_owned())
                .or_insert_with(|| definition.clone());
            (true, require_free, projected)
        }
        OperationKind::RestoreSnapshot => {
            let Some(definition) = current_definition.as_ref() else {
                return Ok(());
            };
            if effective_hugepage_policy(definition).is_none() {
                return Ok(());
            }
            let observed: Option<ObservedPowerState> = conn
                .query_row(
                    "SELECT observed_power_state FROM vms WHERE vm_id=?1 AND deleted_at IS NULL",
                    [definition.id.as_str()],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .and_then(|raw| super::parse_observed_power_state(&raw).ok());
            let require_free = !matches!(
                observed,
                Some(ObservedPowerState::Running | ObservedPowerState::Paused)
            );
            let mut projected = current_owners.clone();
            projected
                .entry(definition.id.as_str().to_owned())
                .or_insert_with(|| definition.clone());
            (true, require_free, projected)
        }
        _ => return Ok(()),
    };
    if !relevant {
        return Ok(());
    }
    let Some(snapshot) = snapshot else {
        return Err(refusal(
            "HUGE_PAGE_INVENTORY_UNAVAILABLE",
            "host hugepage probe is unavailable at Core admission",
        ));
    };
    let requested_definition = vm_id.and_then(|id| owners.get(id)).or(desired_vm);
    let requested = match requested_definition {
        Some(definition) => resolve_pages(definition, snapshot)?
            .map(|(page_size, pages)| (page_size, pages, definition)),
        None => None,
    };
    check_admission(conn, &owners, snapshot, requested, require_free)
}

/// Enforce hugepage admission for a migration role acceptance transaction.
pub(crate) fn enforce_migration_admission(
    conn: &Connection,
    role: MigrationRole,
    peer_node_id: &str,
    staged_definition: Option<&VmDefinition>,
    vm_id: &str,
    snapshot: Option<&HugePageHostSnapshot>,
) -> Result<()> {
    let current_owners = collect_owner_definitions(conn)?;
    let mut owners = current_owners.clone();
    let live_definitions = collect_live_definitions(conn)?;
    if let Some(definition) = live_definitions.get(vm_id) {
        owners
            .entry(vm_id.to_owned())
            .or_insert_with(|| definition.clone());
    }
    if let Some(definition) = staged_definition {
        owners.insert(definition.id.as_str().to_owned(), definition.clone());
    }
    let subject = owners
        .get(vm_id)
        .cloned()
        .or_else(|| staged_definition.cloned());
    let Some(subject_definition) = subject else {
        return Ok(());
    };
    if effective_hugepage_policy(&subject_definition).is_none() {
        return Ok(());
    }
    let local_node = node_id(conn);
    if peer_node_id == local_node {
        return Err(refusal(
            "MIGRATION_HUGE_PAGE_UNSUPPORTED",
            format!(
                "node {local_node}: same-node hugepage transfer for vm {vm_id} is not supported"
            ),
        ));
    }
    let Some(snapshot) = snapshot else {
        return Err(refusal(
            "HUGE_PAGE_INVENTORY_UNAVAILABLE",
            "host hugepage probe is unavailable at Core migration admission",
        ));
    };
    let requested_pair = resolve_pages(&subject_definition, snapshot)?;
    let require_free = role == MigrationRole::Destination;
    let requested =
        requested_pair.map(|(page_size, pages)| (page_size, pages, &subject_definition));
    check_admission(conn, &owners, snapshot, requested, require_free)
}

/// #1256 slice 2: runtime-supplied evidence for materialization-time
/// admission revalidation. Durable `observed_power_state` alone is never
/// trusted for free-page admission: stale `Running`/`Paused` after VMM death
/// must still require fresh free pages before any new VMM is materialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HugePageMaterializationEvidence {
    /// No live VMM is proven to own the VM's hugepage allocation. The
    /// materialization path must have `free_pages >= requested_pages` before
    /// creating/respawning/restoring a VMM.
    RequiresFreePages,
    /// The runtime proved a live VMM already owns this VM's hugepage
    /// allocation (adapter `vm_info` or the `/proc` socket-owner probe), and
    /// this operation only mutates that existing VMM. Start/reboot/resume may
    /// reuse the reservation without fresh free pages; create/migrate/restore
    /// materialization still always requires free pages.
    ProvenLiveVmmOwner,
}

/// #1256 slice 2: materialization-time admission revalidation. The runtime
/// holds its node-local materialization lock around this check and the actual
/// VMM materialization call, so parallel create/start/restore/standby attempts
/// are serialized and only one can consume the remaining host free pages.
/// Runs inside a fresh `BEGIN IMMEDIATE` transaction with a fresh host probe.
pub(crate) fn enforce_materialization_admission(
    conn: &Connection,
    vm_id: &str,
    operation_kind: OperationKind,
    evidence: HugePageMaterializationEvidence,
    snapshot: Option<&HugePageHostSnapshot>,
) -> Result<()> {
    let owners = collect_owner_definitions(conn)?;
    let live_definitions = collect_live_definitions(conn)?;
    let Some(definition) = owners.get(vm_id).or_else(|| live_definitions.get(vm_id)) else {
        return Ok(());
    };
    if effective_hugepage_policy(definition).is_none() {
        return Ok(());
    }
    let require_free = match operation_kind {
        OperationKind::CreateVm | OperationKind::MigrateVm | OperationKind::RestoreSnapshot => true,
        OperationKind::StartVm | OperationKind::RebootVm | OperationKind::ResumeVm => {
            evidence != HugePageMaterializationEvidence::ProvenLiveVmmOwner
        }
        _ => return Ok(()),
    };
    let Some(snapshot) = snapshot else {
        return Err(refusal(
            "HUGE_PAGE_INVENTORY_UNAVAILABLE",
            "host hugepage probe is unavailable at Core materialization revalidation",
        ));
    };
    let Some((page_size, pages)) = resolve_pages(definition, snapshot)? else {
        return Ok(());
    };
    let requested = Some((page_size, pages, definition));
    check_admission(conn, &owners, snapshot, requested, require_free)
}

impl crate::CoreStore {
    /// Read-only durable reservation projection over existing Core rows for
    /// operator inspection and tests. Size resolution of legacy boolean-only
    /// rows requires the supplied host snapshot's default page size.
    pub fn hugepage_reservation_projection(
        &self,
        default_page_size_bytes: u64,
    ) -> Result<HugePageReservationProjection> {
        let owners = collect_owner_definitions(&self.conn)?;
        let snapshot = HugePageHostSnapshot {
            status: HugePageProbeStatus::Ok,
            default_page_size_bytes,
            probed_unix_ms: now_unix_ms(),
            pools: Vec::new(),
            detail: None,
        };
        let mut reservations = Vec::new();
        for definition in owners.values() {
            if let Some((page_size_bytes, pages)) = resolve_pages(definition, &snapshot)? {
                reservations.push(HugePageReservationOwner {
                    vm_id: definition.id.as_str().to_owned(),
                    page_size_bytes,
                    pages,
                });
            }
        }
        Ok(HugePageReservationProjection {
            owners: reservations,
        })
    }
}

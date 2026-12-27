// P7-6 recovery wiring: orchestrator/reaper convergence against real store rows.

use std::time::Duration;

use chv_controlplane_store::test_util::TestDb;
use chv_controlplane_store::{
    AddNodeRehomePlanEntryInput, BindNodeRehomeMigrationInput, BlockNodeRehomeEntryInput,
    CancelNodeRehomeEntryInput, CreateNodeRehomePlanInput, DesiredStateRepository, EventRepository,
    LeasePurpose, MarkNodeRehomeEntryNeedsAttentionInput, MarkNodeRehomePlanBlockedInput,
    MigrationEndpointInput, MigrationEndpointRepository, NfsMountInput, NfsMountRepository,
    NfsMountStatus, NodeRehomePlanEntryRow, NodeRehomePlanRow, NodeRehomePlanState,
    NodeRehomeRepository, NodeRepository, OperationRepository,
    ResolveNodeRehomeEntryAttentionInput, StartNodeRehomeEntryPreflightInput, StorePool,
    VolumeLeaseRepository,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};

use crate::{
    LifecycleServiceImplementation, MigrationReaper, NodeClientPool, NodeRehomeService,
    Orchestrator,
};

const GIB: i64 = 1024 * 1024 * 1024;
const SOURCE_EXPECTED_VERSION: i64 = 11;
const DESTINATION_EXPECTED_VERSION: i64 = 7;
const CORE_PLACEMENT_GENERATION: i64 = 1;
const CORE_HANDOFF_EPOCH: i64 = 1;

fn rfc(ms: i64) -> String {
    let seconds = ms.div_euclid(1_000);
    let instant = time::OffsetDateTime::from_unix_timestamp(seconds).expect("valid epoch seconds");
    chv_common::datetime::format_rfc3339_seconds(instant)
}

fn cidr() -> chv_config::Ipv4Cidr {
    "10.44.0.0/24".parse().expect("valid migration cidr")
}

async fn seed_node(
    pool: &StorePool,
    node_id: &str,
    migration_address: &str,
    management_address: &str,
    now_ms: i64,
) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "INSERT INTO nodes \
         (node_id, hostname, display_name, agent_advertise_addr, agent_grpc_address, \
          membership_state) \
         VALUES (?, ?, ?, ?, ?, 'active')",
    )
    .bind(node_id)
    .bind(format!("host-{node_id}"))
    .bind(format!("Node {node_id}"))
    .bind(management_address)
    .bind(management_address)
    .execute(pool)
    .await
    .expect("insert node");

    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, scheduling_paused) \
         VALUES (?, 1, 'TenantReady', 0)",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .expect("insert node desired state");

    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, health_status, last_seen_at, observed_at) \
         VALUES (?, 1, 'TenantReady', 'healthy', ?, ?)",
    )
    .bind(node_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert node observed state");

    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, storage_classes, \
          network_capabilities, labels, authority_mode, last_reported_at) \
         VALUES (?, 'x86_64', 8, ?, '[\"nfs\"]', \
                 '[\"bridge\",\"vlan-access\",\"vlan-uplink:eno1:mtu=1500\"]', \
                 '{\"cpu_baseline\":\"x86-64-v2\"}', 'core-managed', ?)",
    )
    .bind(node_id)
    .bind(8 * GIB)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert node inventory");

    NfsMountRepository::new(pool.clone())
        .upsert(&NfsMountInput {
            node_id: NodeId::new(node_id).expect("valid node id"),
            mount_path: "/mnt/chv-shared".into(),
            export_source: "10.0.0.5:/export/chv".into(),
            fsid: "00000000000000ab".into(),
            fstype: "nfs4".into(),
            version: "4.2".into(),
            options: Some("rw,vers=4.2,hard,proto=tcp".into()),
            writable: true,
            sparse_capable: true,
            uid: Some(9_001),
            gid: Some(9_002),
            capacity_bytes: 1024 * GIB,
            available_bytes: 768 * GIB,
            validated_unix_ms: now_ms,
            status: NfsMountStatus::Ok,
            detail: None,
        })
        .await
        .expect("seed nfs facts");

    MigrationEndpointRepository::new(pool.clone())
        .upsert(&MigrationEndpointInput {
            node_id: NodeId::new(node_id).expect("valid node id"),
            advertise_address: migration_address.parse().expect("valid migration IPv4"),
            validated_unix_ms: now_ms,
        })
        .await
        .expect("seed migration endpoint");
    crate::migration_tls::test_support::seed_node_migration_tls(
        pool,
        node_id,
        migration_address,
        now_ms,
    )
    .await;
}

async fn seed_vm(pool: &StorePool, vm_id: &str, source_node_id: &str, now_ms: i64) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "INSERT INTO vms \
         (vm_id, node_id, display_name, hv_memory_shared, placement_generation) \
         VALUES (?, ?, ?, 1, 1)",
    )
    .bind(vm_id)
    .bind(source_node_id)
    .bind(vm_id)
    .execute(pool)
    .await
    .expect("insert vm");

    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, target_node_id, cpu_count, memory_bytes, \
          desired_power_state) \
         VALUES (?, 1, ?, 1, ?, 'Running')",
    )
    .bind(vm_id)
    .bind(source_node_id)
    .bind(GIB)
    .execute(pool)
    .await
    .expect("insert vm desired state");

    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, observed_at) \
         VALUES (?, 1, 'Running', ?, ?)",
    )
    .bind(vm_id)
    .bind(source_node_id)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert vm observed state");
}

async fn seed_volume(pool: &StorePool, volume_id: &str, vm_id: &str, storage_class: &str) {
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, display_name, capacity_bytes, storage_class, image_type, migratable) \
         VALUES (?, ?, ?, ?, 'raw', 1)",
    )
    .bind(volume_id)
    .bind(volume_id)
    .bind(GIB)
    .bind(storage_class)
    .execute(pool)
    .await
    .expect("insert volume");

    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, attached_vm_id, read_only) \
         VALUES (?, 1, ?, 0)",
    )
    .bind(volume_id)
    .bind(vm_id)
    .execute(pool)
    .await
    .expect("attach volume");
}

async fn seed_lease(pool: &StorePool, volume_id: &str, node_id: &str, now_ms: i64) {
    VolumeLeaseRepository::new(pool.clone())
        .acquire(
            &ResourceId::new(volume_id).expect("valid volume id"),
            &NodeId::new(node_id).expect("valid node id"),
            "op-rehome-convergence-lease",
            LeasePurpose::Write,
            now_ms,
        )
        .await
        .expect("acquire source volume lease");
}

async fn seed_fixture() -> (StorePool, i64) {
    let db = TestDb::new().await;
    let pool = db.pool.clone();
    let now_ms = chv_common::now_unix_ms();
    seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11", now_ms).await;
    seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12", now_ms).await;
    seed_vm(&pool, "vm-a", "node-a", now_ms).await;
    seed_volume(&pool, "vol-a", "vm-a", "nfs").await;
    seed_lease(&pool, "vol-a", "node-a", now_ms).await;
    (pool, now_ms)
}

fn lifecycle_service(pool: &StorePool) -> LifecycleServiceImplementation {
    LifecycleServiceImplementation::new(
        NodeRepository::new(pool.clone()),
        OperationRepository::new(pool.clone()),
        EventRepository::new(pool.clone()),
        DesiredStateRepository::new(pool.clone()),
    )
    .with_migration_network_cidr(Some(cidr()))
    .with_migration_tls_policy(crate::migration_tls::test_support::test_policy())
}

fn orchestrator_without_rehome(pool: &StorePool) -> Orchestrator {
    Orchestrator::new(
        pool.clone(),
        OperationRepository::new(pool.clone()),
        String::new(),
        "/kernel".to_string(),
        String::new(),
        NodeClientPool::new(),
        crate::convergence_metrics::new_shared(),
    )
}

fn orchestrator_with_rehome(
    pool: &StorePool,
    service: LifecycleServiceImplementation,
) -> Orchestrator {
    orchestrator_without_rehome(pool).with_node_rehome_service(NodeRehomeService::new(service))
}

fn reaper_with_rehome(
    pool: &StorePool,
    service: LifecycleServiceImplementation,
) -> MigrationReaper {
    MigrationReaper::new(pool.clone(), NodeClientPool::new(), String::new())
        .with_pending_cancel_timeout(Duration::from_millis(1))
        .with_node_rehome_service(NodeRehomeService::new(service))
}

#[allow(clippy::let_unit_value)]
async fn tick_reaper_once(reaper: &MigrationReaper) {
    let _ = reaper.tick_once_for_test().await;
}

async fn create_plan(
    pool: &StorePool,
    plan_id: &str,
    node_id: &str,
    target_node_id: Option<&str>,
    vm_ids: &[&str],
) -> NodeRehomePlanRow {
    let repo = NodeRehomeRepository::new(pool.clone());
    let created = repo
        .create_or_reuse_plan(
            &CreateNodeRehomePlanInput {
                plan_id: plan_id.to_string(),
                node_id: node_id.to_string(),
                target_node_id: target_node_id.map(str::to_string),
                allow_workload_stop: false,
                requested_by: Some("operator".to_string()),
                reason: Some("convergence test".to_string()),
                operation_id: Some(format!("op-{plan_id}")),
            },
            None,
        )
        .await
        .expect("create plan");
    for vm_id in vm_ids {
        repo.add_entry(
            &AddNodeRehomePlanEntryInput {
                plan_id: plan_id.to_string(),
                vm_id: (*vm_id).to_string(),
                requested_by: Some("operator".to_string()),
            },
            None,
        )
        .await
        .expect("add plan entry");
    }
    created.plan
}

async fn entry_for(pool: &StorePool, plan_id: &str, vm_id: &str) -> NodeRehomePlanEntryRow {
    NodeRehomeRepository::new(pool.clone())
        .get_entry(plan_id, vm_id)
        .await
        .expect("read entry")
        .expect("entry exists")
}

async fn plan_by_id(pool: &StorePool, plan_id: &str) -> NodeRehomePlanRow {
    NodeRehomeRepository::new(pool.clone())
        .get_plan(plan_id)
        .await
        .expect("read plan")
        .expect("plan exists")
}

async fn count_rows(pool: &StorePool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

async fn start_preflighting(
    pool: &StorePool,
    plan_id: &str,
    vm_id: &str,
) -> NodeRehomePlanEntryRow {
    let entry = entry_for(pool, plan_id, vm_id).await;
    NodeRehomeRepository::new(pool.clone())
        .start_entry_preflight(
            &StartNodeRehomeEntryPreflightInput {
                plan_id: plan_id.to_string(),
                vm_id: vm_id.to_string(),
                expected_generation: entry.generation,
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("start entry preflight")
}

async fn insert_core_migration(
    pool: &StorePool,
    migration_id: &str,
    operation_id: &str,
    vm_id: &str,
    destination_node_id: &str,
    phase: &str,
    now_ms: i64,
) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_at, updated_at) \
         VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running', ?, ?)",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(vm_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert migration operation");

    sqlx::query(
        "INSERT INTO migrations \
         (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, mode, \
          migration_lane, source_expected_vm_version, destination_expected_vm_version, \
          core_placement_generation, core_handoff_epoch, source_core_operation_id, \
          destination_core_operation_id, started_at, updated_at) \
         VALUES (?, ?, ?, 'node-a', ?, ?, 'shared_storage_memory', 'core', ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(migration_id)
    .bind(operation_id)
    .bind(vm_id)
    .bind(destination_node_id)
    .bind(phase)
    .bind(SOURCE_EXPECTED_VERSION)
    .bind(DESTINATION_EXPECTED_VERSION)
    .bind(CORE_PLACEMENT_GENERATION)
    .bind(CORE_HANDOFF_EPOCH)
    .bind(format!("src-{operation_id}"))
    .bind(format!("dst-{operation_id}"))
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert core migration");
}

async fn insert_legacy_migration(
    pool: &StorePool,
    migration_id: &str,
    operation_id: &str,
    vm_id: &str,
    phase: &str,
    now_ms: i64,
) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_at, updated_at) \
         VALUES (?, ?, 'vm', ?, 'MigrateVm', 'Running', ?, ?)",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(vm_id)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert legacy migration operation");

    sqlx::query(
        "INSERT INTO migrations \
         (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, mode, \
          migration_lane, started_at, updated_at) \
         VALUES (?, ?, ?, 'node-a', 'node-b', ?, 'local_precopy', 'legacy', ?, ?)",
    )
    .bind(migration_id)
    .bind(operation_id)
    .bind(vm_id)
    .bind(phase)
    .bind(&timestamp)
    .bind(&timestamp)
    .execute(pool)
    .await
    .expect("insert legacy migration");
}

async fn bind_core_migration(
    pool: &StorePool,
    plan_id: &str,
    vm_id: &str,
    destination_node_id: &str,
    migration_id: &str,
    operation_id: &str,
    now_ms: i64,
) -> NodeRehomePlanEntryRow {
    let preflighting = start_preflighting(pool, plan_id, vm_id).await;
    insert_core_migration(
        pool,
        migration_id,
        operation_id,
        vm_id,
        destination_node_id,
        "PreflightPassed",
        now_ms,
    )
    .await;
    NodeRehomeRepository::new(pool.clone())
        .bind_entry_migration(
            &BindNodeRehomeMigrationInput {
                plan_id: plan_id.to_string(),
                vm_id: vm_id.to_string(),
                expected_generation: preflighting.generation,
                destination_node_id: destination_node_id.to_string(),
                migration_id: migration_id.to_string(),
                operation_id: operation_id.to_string(),
                placement_generation: CORE_PLACEMENT_GENERATION,
                source_expected_vm_version: SOURCE_EXPECTED_VERSION,
                destination_expected_vm_version: DESTINATION_EXPECTED_VERSION,
                handoff_epoch: CORE_HANDOFF_EPOCH,
                preflight_report_json: None,
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("bind entry migration")
}

async fn set_migration_phase(
    pool: &StorePool,
    migration_id: &str,
    phase: &str,
    error_message: Option<&str>,
    now_ms: i64,
) {
    sqlx::query(
        "UPDATE migrations \
            SET phase = ?, error_message = ?, updated_at = ? \
          WHERE migration_id = ?",
    )
    .bind(phase)
    .bind(error_message)
    .bind(rfc(now_ms))
    .bind(migration_id)
    .execute(pool)
    .await
    .expect("update migration phase");
}

async fn mark_post_send(pool: &StorePool, migration_id: &str, now_ms: i64) {
    sqlx::query("UPDATE migrations SET send_invoked_at = ?, updated_at = ? WHERE migration_id = ?")
        .bind(rfc(now_ms))
        .bind(rfc(now_ms))
        .bind(migration_id)
        .execute(pool)
        .await
        .expect("mark post-send");
}

async fn mark_completed_proof(pool: &StorePool, migration_id: &str, now_ms: i64) {
    let timestamp = rfc(now_ms);
    sqlx::query(
        "UPDATE migrations \
            SET phase = 'Completed', error_message = NULL, send_invoked_at = ?, \
                destination_receiver_ready_at = ?, destination_activation_observed_at = ?, \
                destination_promoted_at = ?, updated_at = ? \
          WHERE migration_id = ?",
    )
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(&timestamp)
    .bind(migration_id)
    .execute(pool)
    .await
    .expect("mark completed proof");
}

async fn node_desired_state(pool: &StorePool, node_id: &str) -> String {
    sqlx::query_scalar("SELECT desired_state FROM node_desired_state WHERE node_id = ?")
        .bind(node_id)
        .fetch_one(pool)
        .await
        .expect("read node desired state")
}

async fn assert_vm_running_on(pool: &StorePool, vm_id: &str, node_id: &str) {
    let (runtime_status, observed_node, desired_power): (String, Option<String>, String) =
        sqlx::query_as(
            "SELECT vos.runtime_status, vos.node_id, vds.desired_power_state \
               FROM vm_observed_state vos \
               JOIN vm_desired_state vds ON vds.vm_id = vos.vm_id \
              WHERE vos.vm_id = ?",
        )
        .bind(vm_id)
        .fetch_one(pool)
        .await
        .expect("read VM state");
    assert_eq!(runtime_status, "Running", "{vm_id} must remain running");
    assert_eq!(
        observed_node.as_deref(),
        Some(node_id),
        "{vm_id} stayed on {node_id}"
    );
    assert_eq!(desired_power, "Running", "{vm_id} desired power unchanged");
}

#[tokio::test]
async fn orchestrator_tick_converges_migrating_entry_from_terminal_evidence() {
    let (pool, now_ms) = seed_fixture().await;
    create_plan(&pool, "plan-a", "node-a", Some("node-b"), &["vm-a"]).await;
    bind_core_migration(
        &pool,
        "plan-a",
        "vm-a",
        "node-b",
        "mig-plan-a",
        "op-plan-a",
        now_ms,
    )
    .await;
    set_migration_phase(
        &pool,
        "mig-plan-a",
        "Failed",
        Some("pre-send failure"),
        now_ms,
    )
    .await;
    let desired_before = node_desired_state(&pool, "node-a").await;
    let orchestrator = orchestrator_with_rehome(&pool, lifecycle_service(&pool));

    orchestrator.tick().await.expect("orchestrator tick");

    let entry = entry_for(&pool, "plan-a", "vm-a").await;
    assert_eq!(entry.state, "RolledBack", "{entry:?}");
    assert_eq!(entry.refusal_code, None, "{entry:?}");
    assert!(
        entry
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("pre-send failure")),
        "{entry:?}"
    );
    assert_eq!(
        plan_by_id(&pool, "plan-a").await.state,
        "Active",
        "RolledBack alone does not settle an Active plan"
    );
    assert_eq!(desired_before, "TenantReady");
    assert_eq!(node_desired_state(&pool, "node-a").await, desired_before);
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
    assert_vm_running_on(&pool, "vm-a", "node-a").await;

    let generation = entry.generation;
    orchestrator.tick().await.expect("second orchestrator tick");
    let after = entry_for(&pool, "plan-a", "vm-a").await;
    assert_eq!(after.state, "RolledBack");
    assert_eq!(after.generation, generation);
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
}

#[tokio::test]
async fn orchestrator_tick_does_not_create_plans_for_draining_or_unreachable_nodes() {
    let db = TestDb::new().await;
    let pool = db.pool.clone();
    let now_ms = chv_common::now_unix_ms();
    seed_node(&pool, "node-draining", "10.44.0.21", "192.0.2.21", now_ms).await;
    seed_node(
        &pool,
        "node-unreachable",
        "10.44.0.22",
        "192.0.2.22",
        now_ms,
    )
    .await;
    seed_node(&pool, "node-stale", "10.44.0.23", "192.0.2.23", now_ms).await;
    seed_vm(&pool, "vm-draining", "node-draining", now_ms).await;
    seed_vm(&pool, "vm-unreachable", "node-unreachable", now_ms).await;
    seed_vm(&pool, "vm-stale", "node-stale", now_ms).await;
    sqlx::query(
        "UPDATE node_desired_state SET desired_state = 'Draining' WHERE node_id = 'node-draining'",
    )
    .execute(&pool)
    .await
    .expect("mark desired draining");
    sqlx::query(
        "UPDATE node_observed_state SET observed_state = 'Unreachable', health_status = 'unreachable' \
         WHERE node_id = 'node-unreachable'",
    )
    .execute(&pool)
    .await
    .expect("mark observed unreachable");
    sqlx::query("UPDATE node_observed_state SET last_seen_at = ? WHERE node_id = 'node-stale'")
        .bind(rfc(now_ms - 120_000))
        .execute(&pool)
        .await
        .expect("age stale heartbeat");

    let orchestrator = orchestrator_with_rehome(&pool, lifecycle_service(&pool));
    orchestrator.tick().await.expect("orchestrator tick");

    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM node_rehome_plans").await,
        0,
        "the tick must never synthesize re-home plans"
    );
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM node_rehome_plan_entries").await,
        0
    );
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert_eq!(node_desired_state(&pool, "node-draining").await, "Draining");
    assert_eq!(
        node_desired_state(&pool, "node-unreachable").await,
        "TenantReady"
    );
    assert_eq!(node_desired_state(&pool, "node-stale").await, "TenantReady");
    let stale_observed: String = sqlx::query_scalar(
        "SELECT observed_state FROM node_observed_state WHERE node_id = 'node-stale'",
    )
    .fetch_one(&pool)
    .await
    .expect("read stale node observed state");
    assert_eq!(stale_observed, "Unreachable");
    assert_vm_running_on(&pool, "vm-draining", "node-draining").await;
    assert_vm_running_on(&pool, "vm-unreachable", "node-unreachable").await;
    assert_vm_running_on(&pool, "vm-stale", "node-stale").await;
}

#[tokio::test]
async fn orchestrator_tick_drives_pending_entry_to_truthful_preflight_block() {
    let (pool, _now_ms) = seed_fixture().await;
    sqlx::query("UPDATE volumes SET storage_class = 'local' WHERE volume_id = 'vol-a'")
        .execute(&pool)
        .await
        .expect("make volume local");
    create_plan(&pool, "plan-drive", "node-a", Some("node-b"), &["vm-a"]).await;
    let desired_before = node_desired_state(&pool, "node-a").await;
    let orchestrator = orchestrator_with_rehome(&pool, lifecycle_service(&pool));

    orchestrator.tick().await.expect("orchestrator drive tick");

    let blocked = entry_for(&pool, "plan-drive", "vm-a").await;
    assert_eq!(blocked.state, "Blocked", "{blocked:?}");
    assert_eq!(
        blocked.refusal_code.as_deref(),
        Some("MIGRATION_UNSUPPORTED_LOCAL_STORAGE"),
        "{blocked:?}"
    );
    assert!(blocked.started_at.is_some(), "{blocked:?}");
    assert_eq!(plan_by_id(&pool, "plan-drive").await.state, "Active");
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
    assert_eq!(node_desired_state(&pool, "node-a").await, desired_before);
    assert_eq!(desired_before, "TenantReady");
    assert_vm_running_on(&pool, "vm-a", "node-a").await;

    let generation = blocked.generation;
    orchestrator.tick().await.expect("second orchestrator tick");
    let after = entry_for(&pool, "plan-drive", "vm-a").await;
    assert_eq!(after.state, "Blocked");
    assert_eq!(after.generation, generation);
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );
}

#[tokio::test]
async fn orchestrator_tick_never_drives_blocked_plan_or_needs_attention_entries() {
    let (pool, now_ms) = seed_fixture().await;
    seed_vm(&pool, "vm-b", "node-a", now_ms).await;
    create_plan(
        &pool,
        "plan-blocked",
        "node-a",
        Some("node-b"),
        &["vm-a", "vm-b"],
    )
    .await;
    let plan = plan_by_id(&pool, "plan-blocked").await;
    NodeRehomeRepository::new(pool.clone())
        .mark_plan_blocked(
            &MarkNodeRehomePlanBlockedInput {
                plan_id: "plan-blocked".to_string(),
                expected_state: NodeRehomePlanState::Active,
                expected_generation: plan.generation,
                refusal_code: "TEST_BLOCKED".to_string(),
                refusal_reason: "operator test block".to_string(),
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("block plan");
    let orchestrator = orchestrator_with_rehome(&pool, lifecycle_service(&pool));
    orchestrator.tick().await.expect("blocked plan tick");
    for vm_id in ["vm-a", "vm-b"] {
        let entry = entry_for(&pool, "plan-blocked", vm_id).await;
        assert_eq!(entry.state, "Pending", "{vm_id}: {entry:?}");
        assert_eq!(entry.generation, 1, "{vm_id}: {entry:?}");
    }
    assert_eq!(plan_by_id(&pool, "plan-blocked").await.state, "Blocked");
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        0
    );

    let db = TestDb::new().await;
    let pool2 = db.pool.clone();
    let now2 = chv_common::now_unix_ms();
    seed_node(&pool2, "node-a", "10.44.0.11", "192.0.2.11", now2).await;
    seed_node(&pool2, "node-b", "10.44.0.12", "192.0.2.12", now2).await;
    seed_vm(&pool2, "vm-a", "node-a", now2).await;
    seed_vm(&pool2, "vm-b", "node-a", now2).await;
    seed_volume(&pool2, "vol-a", "vm-a", "nfs").await;
    seed_lease(&pool2, "vol-a", "node-a", now2).await;
    create_plan(
        &pool2,
        "plan-attention",
        "node-a",
        Some("node-b"),
        &["vm-a", "vm-b"],
    )
    .await;
    let preflighting = start_preflighting(&pool2, "plan-attention", "vm-a").await;
    let attention_plan = plan_by_id(&pool2, "plan-attention").await;
    NodeRehomeRepository::new(pool2.clone())
        .mark_entry_needs_attention(
            &MarkNodeRehomeEntryNeedsAttentionInput {
                plan_id: "plan-attention".to_string(),
                vm_id: "vm-a".to_string(),
                expected_entry_generation: preflighting.generation,
                expected_plan_generation: attention_plan.generation,
                refusal_code: Some("TEST_ATTENTION".to_string()),
                refusal_reason: "operator attention required".to_string(),
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("park attention");
    let attention_entry_before = entry_for(&pool2, "plan-attention", "vm-a").await;
    let attention_plan_before = plan_by_id(&pool2, "plan-attention").await;
    assert_eq!(attention_entry_before.state, "NeedsAttention");
    assert_eq!(attention_plan_before.state, "NeedsAttention");

    let orchestrator2 = orchestrator_with_rehome(&pool2, lifecycle_service(&pool2));
    orchestrator2.tick().await.expect("attention plan tick");

    let attention_entry_after = entry_for(&pool2, "plan-attention", "vm-a").await;
    let pending_sibling = entry_for(&pool2, "plan-attention", "vm-b").await;
    let attention_plan_after = plan_by_id(&pool2, "plan-attention").await;
    assert_eq!(attention_entry_after.state, "NeedsAttention");
    assert_eq!(
        attention_entry_after.generation,
        attention_entry_before.generation
    );
    assert_eq!(pending_sibling.state, "Pending");
    assert_eq!(pending_sibling.generation, 1);
    assert_eq!(attention_plan_after.state, "NeedsAttention");
    assert_eq!(
        attention_plan_after.generation,
        attention_plan_before.generation
    );
    assert_eq!(
        count_rows(&pool2, "SELECT COUNT(*) FROM migrations").await,
        0
    );
}

#[tokio::test]
async fn needs_attention_stays_sticky_across_orchestrator_and_reaper_ticks() {
    let (pool, now_ms) = seed_fixture().await;
    create_plan(&pool, "plan-attn", "node-a", Some("node-b"), &["vm-a"]).await;
    bind_core_migration(
        &pool,
        "plan-attn",
        "vm-a",
        "node-b",
        "mig-attn",
        "op-attn",
        now_ms,
    )
    .await;
    mark_post_send(&pool, "mig-attn", now_ms).await;
    set_migration_phase(
        &pool,
        "mig-attn",
        "Failed",
        Some("post-send failure"),
        now_ms,
    )
    .await;
    let service = lifecycle_service(&pool);
    let orchestrator = orchestrator_with_rehome(&pool, service.clone());

    orchestrator.tick().await.expect("convergence tick");
    let entry = entry_for(&pool, "plan-attn", "vm-a").await;
    assert_eq!(entry.state, "NeedsAttention", "{entry:?}");
    assert_eq!(
        entry.refusal_code.as_deref(),
        Some("MIGRATION_POST_SEND_AMBIGUOUS"),
        "{entry:?}"
    );
    let plan = plan_by_id(&pool, "plan-attn").await;
    assert_eq!(plan.state, "NeedsAttention");
    let entry_generation = entry.generation;
    let plan_generation = plan.generation;

    for _ in 0..2 {
        orchestrator
            .tick()
            .await
            .expect("repeated orchestrator tick");
    }
    let after_orchestrator_entry = entry_for(&pool, "plan-attn", "vm-a").await;
    let after_orchestrator_plan = plan_by_id(&pool, "plan-attn").await;
    assert_eq!(after_orchestrator_entry.state, "NeedsAttention");
    assert_eq!(
        after_orchestrator_entry.generation, entry_generation,
        "NeedsAttention must not be re-mutated"
    );
    assert_eq!(after_orchestrator_plan.state, "NeedsAttention");
    assert_eq!(after_orchestrator_plan.generation, plan_generation);

    let reaper = reaper_with_rehome(&pool, service);
    for _ in 0..2 {
        tick_reaper_once(&reaper).await;
    }
    let after_reaper_entry = entry_for(&pool, "plan-attn", "vm-a").await;
    let after_reaper_plan = plan_by_id(&pool, "plan-attn").await;
    assert_eq!(after_reaper_entry.state, "NeedsAttention");
    assert_eq!(after_reaper_entry.generation, entry_generation);
    assert_eq!(
        after_reaper_entry.refusal_code.as_deref(),
        Some("MIGRATION_POST_SEND_AMBIGUOUS")
    );
    assert_eq!(after_reaper_plan.state, "NeedsAttention");
    assert_eq!(after_reaper_plan.generation, plan_generation);
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
    let migration_phase: String =
        sqlx::query_scalar("SELECT phase FROM migrations WHERE migration_id = 'mig-attn'")
            .fetch_one(&pool)
            .await
            .expect("read migration phase");
    assert_eq!(migration_phase, "Failed");
    assert_eq!(node_desired_state(&pool, "node-a").await, "TenantReady");
    assert_vm_running_on(&pool, "vm-a", "node-a").await;
}

#[tokio::test]
async fn unset_service_and_wired_service_without_plans_are_noops() {
    let (pool, now_ms) = seed_fixture().await;
    create_plan(&pool, "plan-unset", "node-a", Some("node-b"), &["vm-a"]).await;
    bind_core_migration(
        &pool,
        "plan-unset",
        "vm-a",
        "node-b",
        "mig-unset",
        "op-unset",
        now_ms,
    )
    .await;
    set_migration_phase(&pool, "mig-unset", "Failed", Some("terminal"), now_ms).await;
    let entry_before = entry_for(&pool, "plan-unset", "vm-a").await;
    let plan_before = plan_by_id(&pool, "plan-unset").await;
    let orchestrator = orchestrator_without_rehome(&pool);

    orchestrator.tick().await.expect("unset service tick");

    let entry_after = entry_for(&pool, "plan-unset", "vm-a").await;
    let plan_after = plan_by_id(&pool, "plan-unset").await;
    assert_eq!(entry_after.state, "Migrating");
    assert_eq!(entry_after.generation, entry_before.generation);
    assert_eq!(plan_after.state, "Active");
    assert_eq!(plan_after.generation, plan_before.generation);
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );

    let db = TestDb::new().await;
    let pool2 = db.pool.clone();
    let now2 = chv_common::now_unix_ms();
    seed_node(&pool2, "node-fresh", "10.44.0.31", "192.0.2.31", now2).await;
    seed_node(&pool2, "node-stale", "10.44.0.32", "192.0.2.32", now2).await;
    sqlx::query("UPDATE node_observed_state SET last_seen_at = ? WHERE node_id = 'node-stale'")
        .bind(rfc(now2 - 120_000))
        .execute(&pool2)
        .await
        .expect("age stale heartbeat");
    let orchestrator2 = orchestrator_with_rehome(&pool2, lifecycle_service(&pool2));

    orchestrator2.tick().await.expect("wired no-plan tick");

    assert_eq!(
        count_rows(&pool2, "SELECT COUNT(*) FROM node_rehome_plans").await,
        0
    );
    assert_eq!(
        count_rows(&pool2, "SELECT COUNT(*) FROM node_rehome_plan_entries").await,
        0
    );
    assert_eq!(
        node_desired_state(&pool2, "node-fresh").await,
        "TenantReady"
    );
    assert_eq!(
        node_desired_state(&pool2, "node-stale").await,
        "TenantReady"
    );
    let stale_observed: String = sqlx::query_scalar(
        "SELECT observed_state FROM node_observed_state WHERE node_id = 'node-stale'",
    )
    .fetch_one(&pool2)
    .await
    .expect("read stale observed state");
    assert_eq!(
        stale_observed, "Unreachable",
        "normal orchestrator liveness still runs alongside the re-home hook"
    );
}

#[tokio::test]
async fn reaper_tick_converges_existing_plan_and_never_creates_or_auto_evacuates() {
    let (pool, now_ms) = seed_fixture().await;
    create_plan(&pool, "plan-reap", "node-a", Some("node-b"), &["vm-a"]).await;
    bind_core_migration(
        &pool,
        "plan-reap",
        "vm-a",
        "node-b",
        "mig-reap",
        "op-reap",
        now_ms,
    )
    .await;
    mark_completed_proof(&pool, "mig-reap", now_ms).await;
    sqlx::query(
        "UPDATE node_desired_state SET desired_state = 'Draining' WHERE node_id = 'node-a'",
    )
    .execute(&pool)
    .await
    .expect("mark plan source draining");
    sqlx::query("UPDATE vm_desired_state SET desired_power_state = 'Stopped' WHERE vm_id = 'vm-a'")
        .execute(&pool)
        .await
        .expect("mark vm desired stopped");
    sqlx::query("UPDATE vm_observed_state SET runtime_status = 'Stopped' WHERE vm_id = 'vm-a'")
        .execute(&pool)
        .await
        .expect("mark vm observed stopped");

    seed_node(&pool, "node-drain-idle", "10.44.0.33", "192.0.2.33", now_ms).await;
    seed_vm(&pool, "vm-drain-idle", "node-drain-idle", now_ms).await;
    sqlx::query(
        "UPDATE node_desired_state SET desired_state = 'Draining' WHERE node_id = 'node-drain-idle'",
    )
    .execute(&pool)
    .await
    .expect("mark idle node draining");
    seed_node(
        &pool,
        "node-unreach-idle",
        "10.44.0.34",
        "192.0.2.34",
        now_ms,
    )
    .await;
    seed_vm(&pool, "vm-unreach-idle", "node-unreach-idle", now_ms).await;
    sqlx::query(
        "UPDATE node_observed_state SET observed_state = 'Unreachable', health_status = 'unreachable' \
         WHERE node_id = 'node-unreach-idle'",
    )
    .execute(&pool)
    .await
    .expect("mark idle node unreachable");

    let reaper = reaper_with_rehome(&pool, lifecycle_service(&pool));
    tick_reaper_once(&reaper).await;

    let entry = entry_for(&pool, "plan-reap", "vm-a").await;
    assert_eq!(entry.state, "Completed", "{entry:?}");
    let plan = plan_by_id(&pool, "plan-reap").await;
    assert_eq!(plan.state, "Completed", "{plan:?}");
    assert!(plan.node_empty_proof_observed_at_ms.is_some());
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM node_rehome_plans").await,
        1
    );
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM node_rehome_plan_entries").await,
        1
    );
    assert_eq!(node_desired_state(&pool, "node-a").await, "Draining");
    assert_eq!(
        node_desired_state(&pool, "node-drain-idle").await,
        "Draining"
    );
    assert_eq!(
        node_desired_state(&pool, "node-unreach-idle").await,
        "TenantReady"
    );
    assert_vm_running_on(&pool, "vm-drain-idle", "node-drain-idle").await;
    assert_vm_running_on(&pool, "vm-unreach-idle", "node-unreach-idle").await;
}

#[tokio::test]
async fn restart_converges_interrupted_preflighting_and_bound_entries_without_legacy_fallback() {
    let (pool, now_ms) = seed_fixture().await;
    create_plan(&pool, "plan-restart", "node-a", Some("node-b"), &["vm-a"]).await;
    let preflighting = start_preflighting(&pool, "plan-restart", "vm-a").await;
    let operation_id = crate::node_rehome::deterministic_migration_operation_id(
        "plan-restart",
        "vm-a",
        preflighting.generation,
    )
    .to_string();
    let migration_id = format!("mig-{operation_id}");
    insert_core_migration(
        &pool,
        &migration_id,
        &operation_id,
        "vm-a",
        "node-b",
        "PreflightPassed",
        now_ms,
    )
    .await;
    let before_bind = entry_for(&pool, "plan-restart", "vm-a").await;
    assert_eq!(before_bind.state, "Preflighting");
    assert!(before_bind.migration_id.is_none());

    let fresh_service = lifecycle_service(&pool);
    let fresh_orchestrator = orchestrator_with_rehome(&pool, fresh_service);
    fresh_orchestrator
        .tick()
        .await
        .expect("restart orchestrator tick");

    let bound = entry_for(&pool, "plan-restart", "vm-a").await;
    assert_eq!(bound.state, "Migrating", "{bound:?}");
    assert_eq!(bound.migration_id.as_deref(), Some(migration_id.as_str()));
    assert_eq!(bound.operation_id.as_deref(), Some(operation_id.as_str()));
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
    let lane: String =
        sqlx::query_scalar("SELECT migration_lane FROM migrations WHERE migration_id = ?")
            .bind(&migration_id)
            .fetch_one(&pool)
            .await
            .expect("read migration lane");
    assert_eq!(lane, "core");
    assert_eq!(
        count_rows(
            &pool,
            "SELECT COUNT(*) FROM migrations WHERE migration_lane = 'legacy'"
        )
        .await,
        0
    );

    set_migration_phase(
        &pool,
        &migration_id,
        "Failed",
        Some("restart pre-send failure"),
        now_ms,
    )
    .await;
    let fresh_service_after = lifecycle_service(&pool);
    let fresh_reaper = reaper_with_rehome(&pool, fresh_service_after);
    tick_reaper_once(&fresh_reaper).await;

    let rolled = entry_for(&pool, "plan-restart", "vm-a").await;
    assert_eq!(rolled.state, "RolledBack", "{rolled:?}");
    assert!(
        rolled
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("restart pre-send failure")),
        "{rolled:?}"
    );
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        1
    );
    assert_eq!(
        count_rows(
            &pool,
            "SELECT COUNT(*) FROM node_rehome_plan_entries WHERE state = 'Pending'"
        )
        .await,
        0
    );
    let rolled_generation = rolled.generation;
    tick_reaper_once(&fresh_reaper).await;
    let after = entry_for(&pool, "plan-restart", "vm-a").await;
    assert_eq!(after.state, "RolledBack");
    assert_eq!(after.generation, rolled_generation);

    let db = TestDb::new().await;
    let pool2 = db.pool.clone();
    let now2 = chv_common::now_unix_ms();
    seed_node(&pool2, "node-a", "10.44.0.11", "192.0.2.11", now2).await;
    seed_node(&pool2, "node-b", "10.44.0.12", "192.0.2.12", now2).await;
    seed_vm(&pool2, "vm-a", "node-a", now2).await;
    create_plan(
        &pool2,
        "plan-interrupted",
        "node-a",
        Some("node-b"),
        &["vm-a"],
    )
    .await;
    start_preflighting(&pool2, "plan-interrupted", "vm-a").await;
    let fresh_service2 = lifecycle_service(&pool2);
    let fresh_orchestrator2 = orchestrator_with_rehome(&pool2, fresh_service2);
    fresh_orchestrator2
        .tick()
        .await
        .expect("interrupted preflight restart tick");
    let blocked = entry_for(&pool2, "plan-interrupted", "vm-a").await;
    assert_eq!(blocked.state, "Blocked", "{blocked:?}");
    assert_eq!(
        blocked.refusal_code.as_deref(),
        Some("MIGRATION_PRECONDITION_FAILED")
    );
    assert_eq!(plan_by_id(&pool2, "plan-interrupted").await.state, "Active");
    assert_eq!(
        count_rows(&pool2, "SELECT COUNT(*) FROM migrations").await,
        0
    );
}

#[tokio::test]
async fn blocked_failed_rolled_back_cancelled_and_legacy_rows_stay_untouched() {
    let (pool, now_ms) = seed_fixture().await;
    for vm_id in ["vm-b", "vm-c", "vm-d", "vm-legacy"] {
        seed_vm(&pool, vm_id, "node-a", now_ms).await;
    }
    create_plan(
        &pool,
        "plan-untouched",
        "node-a",
        Some("node-b"),
        &["vm-a", "vm-b", "vm-c", "vm-d"],
    )
    .await;
    let service = lifecycle_service(&pool);
    let repo = NodeRehomeRepository::new(pool.clone());

    let vm_a = entry_for(&pool, "plan-untouched", "vm-a").await;
    let vm_a = repo
        .start_entry_preflight(
            &StartNodeRehomeEntryPreflightInput {
                plan_id: "plan-untouched".to_string(),
                vm_id: "vm-a".to_string(),
                expected_generation: vm_a.generation,
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("start vm-a preflight");
    repo.block_entry(
        &BlockNodeRehomeEntryInput {
            plan_id: "plan-untouched".to_string(),
            vm_id: "vm-a".to_string(),
            expected_generation: vm_a.generation,
            refusal_code: "TEST_BLOCKED".to_string(),
            refusal_reason: "deterministic refusal".to_string(),
            actor: Some("test".to_string()),
        },
        None,
    )
    .await
    .expect("block vm-a");

    bind_core_migration(
        &pool,
        "plan-untouched",
        "vm-b",
        "node-b",
        "mig-untouched",
        "op-untouched",
        now_ms,
    )
    .await;
    set_migration_phase(
        &pool,
        "mig-untouched",
        "Failed",
        Some("pre-send failure"),
        now_ms,
    )
    .await;
    NodeRehomeService::new(service.clone())
        .observe_outcomes(now_ms)
        .await
        .expect("converge rolled back fixture");
    assert_eq!(
        entry_for(&pool, "plan-untouched", "vm-b").await.state,
        "RolledBack"
    );

    let vm_c = entry_for(&pool, "plan-untouched", "vm-c").await;
    repo.cancel_entry(
        &CancelNodeRehomeEntryInput {
            plan_id: "plan-untouched".to_string(),
            vm_id: "vm-c".to_string(),
            expected_generation: vm_c.generation,
            reason: "operator cancelled".to_string(),
            actor: Some("test".to_string()),
        },
        None,
    )
    .await
    .expect("cancel vm-c");

    let vm_d = start_preflighting(&pool, "plan-untouched", "vm-d").await;
    let plan_before_attention = plan_by_id(&pool, "plan-untouched").await;
    let attention = repo
        .mark_entry_needs_attention(
            &MarkNodeRehomeEntryNeedsAttentionInput {
                plan_id: "plan-untouched".to_string(),
                vm_id: "vm-d".to_string(),
                expected_entry_generation: vm_d.generation,
                expected_plan_generation: plan_before_attention.generation,
                refusal_code: Some("TEST_ATTENTION".to_string()),
                refusal_reason: "operator attention required".to_string(),
                actor: Some("test".to_string()),
            },
            None,
        )
        .await
        .expect("park vm-d attention");
    repo.resolve_entry_attention(
        &ResolveNodeRehomeEntryAttentionInput {
            plan_id: "plan-untouched".to_string(),
            vm_id: "vm-d".to_string(),
            expected_entry_generation: attention.entry.generation,
            expected_plan_generation: attention.plan.generation,
            reason: "operator resolved as failed".to_string(),
            actor: Some("test".to_string()),
        },
        None,
    )
    .await
    .expect("resolve vm-d failed");
    assert_eq!(
        entry_for(&pool, "plan-untouched", "vm-d").await.state,
        "Failed"
    );

    insert_legacy_migration(
        &pool,
        "mig-legacy-untouched",
        "op-legacy-untouched",
        "vm-legacy",
        "Prepared",
        now_ms,
    )
    .await;

    let entries_before: Vec<NodeRehomePlanEntryRow> = vec![
        entry_for(&pool, "plan-untouched", "vm-a").await,
        entry_for(&pool, "plan-untouched", "vm-b").await,
        entry_for(&pool, "plan-untouched", "vm-c").await,
        entry_for(&pool, "plan-untouched", "vm-d").await,
    ];
    assert_eq!(
        entries_before
            .iter()
            .map(|entry| entry.state.as_str())
            .collect::<Vec<_>>(),
        vec!["Blocked", "RolledBack", "Cancelled", "Failed"]
    );
    let plan_before = plan_by_id(&pool, "plan-untouched").await;
    assert_eq!(plan_before.state, "NeedsAttention");
    let legacy_snapshot: (String, String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT phase, migration_lane, updated_at, error_message, cancel_requested_at \
               FROM migrations WHERE migration_id = 'mig-legacy-untouched'",
    )
    .fetch_one(&pool)
    .await
    .expect("read legacy migration");
    let migration_count_before = count_rows(&pool, "SELECT COUNT(*) FROM migrations").await;
    assert_eq!(migration_count_before, 2);

    let orchestrator = orchestrator_with_rehome(&pool, service.clone());
    for _ in 0..2 {
        orchestrator.tick().await.expect("orchestrator tick");
    }
    let reaper = reaper_with_rehome(&pool, service);
    for _ in 0..2 {
        tick_reaper_once(&reaper).await;
    }

    for before in &entries_before {
        let after = entry_for(&pool, "plan-untouched", &before.vm_id).await;
        assert_eq!(after.state, before.state, "{}", before.vm_id);
        assert_eq!(after.generation, before.generation, "{}", before.vm_id);
        assert_eq!(after.refusal_code, before.refusal_code, "{}", before.vm_id);
        assert_eq!(after.updated_at, before.updated_at, "{}", before.vm_id);
    }
    assert_eq!(
        count_rows(
            &pool,
            "SELECT COUNT(*) FROM node_rehome_plan_entries WHERE state = 'Pending'"
        )
        .await,
        0
    );
    let plan_after = plan_by_id(&pool, "plan-untouched").await;
    assert_eq!(plan_after.state, "NeedsAttention");
    assert_eq!(plan_after.generation, plan_before.generation);
    let legacy_after: (String, String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT phase, migration_lane, updated_at, error_message, cancel_requested_at \
               FROM migrations WHERE migration_id = 'mig-legacy-untouched'",
    )
    .fetch_one(&pool)
    .await
    .expect("read legacy migration after ticks");
    assert_eq!(legacy_after, legacy_snapshot);
    assert_eq!(
        count_rows(&pool, "SELECT COUNT(*) FROM migrations").await,
        migration_count_before
    );
}

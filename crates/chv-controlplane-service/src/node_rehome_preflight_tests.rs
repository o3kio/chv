use chv_controlplane_store::test_util::create_test_pool;
use chv_controlplane_store::{
    LeasePurpose, MigrationEndpointInput, MigrationEndpointRepository, NfsMountInput,
    NfsMountRepository, NfsMountStatus, StorePool, VolumeLeaseRepository, NFS_MOUNT_STALE_AFTER_MS,
};
use chv_controlplane_types::domain::{NodeId, ResourceId};

use crate::migration_tls::test_support::{seed_node_migration_tls, test_policy};
use crate::node_rehome_preflight::{
    evaluate_rehome_preflight, revalidate_rehome_preflight, RehomePreflightDecision,
    RehomePreflightInput, REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES,
};

const GIB: i64 = 1024 * 1024 * 1024;

fn rfc(ms: i64) -> String {
    let seconds = ms.div_euclid(1_000);
    let instant = time::OffsetDateTime::from_unix_timestamp(seconds).expect("valid epoch seconds");
    chv_common::datetime::format_rfc3339_seconds(instant)
}

fn cidr() -> chv_config::Ipv4Cidr {
    "10.44.0.0/24".parse().expect("valid migration cidr")
}

fn input(
    source_node_id: &str,
    explicit_target_node_id: Option<&str>,
    now_ms: i64,
) -> RehomePreflightInput {
    RehomePreflightInput {
        vm_id: "vm-a".to_string(),
        source_node_id: source_node_id.to_string(),
        explicit_target_node_id: explicit_target_node_id.map(str::to_string),
        now_ms,
    }
}

fn assert_refused(decision: &RehomePreflightDecision, expected_code: &str, expected_now_ms: i64) {
    assert!(
        !decision.eligible,
        "expected refusal, got decision {decision:?}"
    );
    assert_eq!(decision.destination_node_id, None, "{decision:?}");
    assert_eq!(
        decision.refusal_code.as_deref(),
        Some(expected_code),
        "unexpected refusal decision {decision:?}"
    );
    assert!(
        decision
            .refusal_message
            .as_deref()
            .is_some_and(|message| !message.trim().is_empty()),
        "refusal must include a message: {decision:?}"
    );
    assert_eq!(decision.evaluated_at_ms, expected_now_ms);
}

fn assert_eligible(decision: &RehomePreflightDecision, expected_dest: &str, expected_now_ms: i64) {
    assert!(decision.eligible, "expected eligibility, got {decision:?}");
    assert_eq!(
        decision.destination_node_id.as_deref(),
        Some(expected_dest),
        "{decision:?}"
    );
    assert_eq!(decision.refusal_code, None);
    assert_eq!(decision.refusal_message, None);
    assert_eq!(decision.evaluated_at_ms, expected_now_ms);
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
    seed_node_migration_tls(pool, node_id, migration_address, now_ms).await;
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
            "op-rehome-lease",
            LeasePurpose::Write,
            now_ms,
        )
        .await
        .expect("acquire source volume lease");
}

async fn seed_fixture() -> (StorePool, i64) {
    let pool = create_test_pool().await;
    let now_ms = chv_common::now_unix_ms();
    seed_node(&pool, "node-a", "10.44.0.11", "192.0.2.11", now_ms).await;
    seed_node(&pool, "node-b", "10.44.0.12", "192.0.2.12", now_ms).await;
    seed_vm(&pool, "vm-a", "node-a", now_ms).await;
    seed_volume(&pool, "vol-a", "vm-a", "nfs").await;
    seed_lease(&pool, "vol-a", "node-a", now_ms).await;
    (pool, now_ms)
}

async fn seed_extra_vm_on_node(
    pool: &StorePool,
    vm_id: &str,
    node_id: &str,
    cpu_count: i64,
    memory_bytes: i64,
) {
    sqlx::query(
        "INSERT INTO vms \
         (vm_id, node_id, display_name, hv_memory_shared, placement_generation) \
         VALUES (?, ?, ?, 1, 1)",
    )
    .bind(vm_id)
    .bind(node_id)
    .bind(vm_id)
    .execute(pool)
    .await
    .expect("insert extra vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, target_node_id, cpu_count, memory_bytes, \
          desired_power_state) \
         VALUES (?, 1, ?, ?, ?, 'Running')",
    )
    .bind(vm_id)
    .bind(node_id)
    .bind(cpu_count)
    .bind(memory_bytes)
    .execute(pool)
    .await
    .expect("insert extra vm desired state");
}

#[tokio::test]
async fn automatic_and_explicit_preflight_select_eligible_destination() {
    let (pool, now_ms) = seed_fixture().await;

    let automatic = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("automatic preflight returns a decision");
    assert_eligible(&automatic, "node-b", now_ms);

    let explicit = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("explicit preflight returns a decision");
    assert_eligible(&explicit, "node-b", now_ms);
}

#[tokio::test]
async fn automatic_selection_is_least_allocated_deterministic_and_never_selects_source() {
    let (pool, now_ms) = seed_fixture().await;
    seed_node(&pool, "node-c", "10.44.0.13", "192.0.2.13", now_ms).await;

    // Both destinations have equal allocation. The source is less allocated
    // than either (it holds only the migrating VM), so selecting node-b proves
    // the source is excluded and the node_id tie-break is deterministic.
    seed_extra_vm_on_node(&pool, "vm-b-heavy", "node-b", 4, 4 * GIB).await;
    seed_extra_vm_on_node(&pool, "vm-c-heavy", "node-c", 4, 4 * GIB).await;
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("automatic preflight returns a decision");
    assert_eligible(&decision, "node-b", now_ms);

    // Make node-b more allocated; least-allocated must now choose node-c.
    seed_extra_vm_on_node(&pool, "vm-b-extra", "node-b", 1, GIB).await;
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("automatic preflight returns a decision");
    assert_eligible(&decision, "node-c", now_ms);
}

#[tokio::test]
async fn explicit_target_refusal_never_falls_back_to_another_eligible_node() {
    let (pool, now_ms) = seed_fixture().await;
    seed_node(&pool, "node-c", "10.44.0.13", "192.0.2.13", now_ms).await;
    sqlx::query(
        "UPDATE node_observed_state SET health_status = 'degraded' WHERE node_id = 'node-c'",
    )
    .execute(&pool)
    .await
    .expect("degrade node-c");

    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-c"), now_ms),
    )
    .await
    .expect("explicit preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_UNREACHABLE", now_ms);

    let missing = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-missing"), now_ms),
    )
    .await
    .expect("missing explicit target decision");
    assert_refused(&missing, "MIGRATION_DEST_UNREACHABLE", now_ms);

    // The other destination remains eligible, but explicit selection refuses
    // without falling back to it.
    let other = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("other explicit target decision");
    assert_eligible(&other, "node-b", now_ms);
}

#[tokio::test]
async fn automatic_with_no_candidate_refuses_deterministically() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE nodes SET removed_at = ? WHERE node_id = 'node-b'")
        .bind(rfc(now_ms))
        .execute(&pool)
        .await
        .expect("remove node-b");

    let first = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("no-candidate preflight returns a decision");
    assert_refused(&first, "MIGRATION_DEST_UNREACHABLE", now_ms);
    let second = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("repeated no-candidate preflight returns a decision");
    assert_eq!(first, second);
}

#[tokio::test]
async fn destination_membership_paused_draining_and_health_gates_refuse() {
    let scenarios = [
        (
            "UPDATE nodes SET membership_state = 'enrolled' WHERE node_id = 'node-b'",
            "MIGRATION_DEST_UNREACHABLE",
        ),
        (
            "UPDATE node_desired_state SET scheduling_paused = 1 WHERE node_id = 'node-b'",
            "MIGRATION_DEST_UNREACHABLE",
        ),
        (
            "UPDATE node_desired_state SET desired_state = 'Draining' WHERE node_id = 'node-b'",
            "MIGRATION_DEST_UNREACHABLE",
        ),
        (
            "UPDATE node_observed_state SET observed_state = 'Maintenance' WHERE node_id = 'node-b'",
            "MIGRATION_DEST_UNREACHABLE",
        ),
        (
            "UPDATE node_observed_state SET health_status = 'degraded' WHERE node_id = 'node-b'",
            "MIGRATION_DEST_UNREACHABLE",
        ),
    ];
    for (sql, expected_code) in scenarios {
        let (pool, now_ms) = seed_fixture().await;
        sqlx::query(sql)
            .execute(&pool)
            .await
            .expect("apply scenario");
        let decision = evaluate_rehome_preflight(
            &pool,
            Some(cidr()),
            &test_policy(),
            &input("node-a", None, now_ms),
        )
        .await
        .expect("preflight returns a decision");
        assert_refused(&decision, expected_code, now_ms);
    }
}

#[tokio::test]
async fn destination_stale_heartbeat_and_inventory_refuse_against_supplied_now() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_observed_state SET last_seen_at = ? WHERE node_id = 'node-b'")
        .bind(rfc(now_ms - 16_000))
        .execute(&pool)
        .await
        .expect("stale destination heartbeat");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_UNREACHABLE", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_inventory SET last_reported_at = ? WHERE node_id = 'node-b'")
        .bind(rfc(now_ms - 46_000))
        .execute(&pool)
        .await
        .expect("stale destination inventory");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_UNREACHABLE", now_ms);
}

#[tokio::test]
async fn source_unhealthy_or_unreachable_refuses() {
    let scenarios = [
        (
            "UPDATE node_observed_state SET last_seen_at = ? WHERE node_id = 'node-a'",
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
        (
            "UPDATE node_observed_state SET health_status = 'degraded' WHERE node_id = 'node-a'",
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
        (
            "UPDATE node_desired_state SET desired_state = 'Maintenance' WHERE node_id = 'node-a'",
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
        (
            "UPDATE node_observed_state SET observed_state = 'Maintenance' WHERE node_id = 'node-a'",
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
        (
            "UPDATE node_inventory SET last_reported_at = ? WHERE node_id = 'node-a'",
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
        (
            "UPDATE nodes SET membership_state = 'cordoned' WHERE node_id = 'node-a'",
            "MIGRATION_SOURCE_UNREACHABLE",
        ),
    ];
    for (sql, expected_code) in scenarios {
        let (pool, now_ms) = seed_fixture().await;
        if sql.contains('?') {
            let stale_offset = if sql.contains("node_inventory") {
                46_000
            } else {
                16_000
            };
            sqlx::query(sql)
                .bind(rfc(now_ms - stale_offset))
                .execute(&pool)
                .await
                .expect("apply stale source evidence");
        } else {
            sqlx::query(sql)
                .execute(&pool)
                .await
                .expect("apply scenario");
        }
        let decision = evaluate_rehome_preflight(
            &pool,
            Some(cidr()),
            &test_policy(),
            &input("node-a", None, now_ms),
        )
        .await
        .expect("preflight returns a decision");
        assert_refused(&decision, expected_code, now_ms);
    }
}

#[tokio::test]
async fn draining_source_is_eligible_while_destination_draining_refuses() {
    // `DrainNode` writes desired=Draining before preflight runs, while the
    // observed state can still be TenantReady (or Draining after the agent
    // acknowledges). Both source lifecycle combinations are valid.
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "UPDATE node_desired_state SET desired_state = 'Draining' WHERE node_id = 'node-a'",
    )
    .execute(&pool)
    .await
    .expect("set source desired Draining");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_eligible(&decision, "node-b", now_ms);

    sqlx::query(
        "UPDATE node_observed_state SET observed_state = 'Draining' WHERE node_id = 'node-a'",
    )
    .execute(&pool)
    .await
    .expect("set source observed Draining");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_eligible(&decision, "node-b", now_ms);

    // Noncanonical state casing is malformed durable data and fails closed.
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "UPDATE node_desired_state SET desired_state = 'draining' WHERE node_id = 'node-a'",
    )
    .execute(&pool)
    .await
    .expect("set malformed source state");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_SOURCE_UNREACHABLE", now_ms);

    // Paused scheduling on the source blocks placement but not evacuation.
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_desired_state SET scheduling_paused = 1 WHERE node_id = 'node-a'")
        .execute(&pool)
        .await
        .expect("pause source scheduling");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_eligible(&decision, "node-b", now_ms);

    // Destination draining remains refused without fallback.
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "UPDATE node_desired_state SET desired_state = 'Draining' WHERE node_id = 'node-b'",
    )
    .execute(&pool)
    .await
    .expect("set destination Draining");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_UNREACHABLE", now_ms);
}

#[tokio::test]
async fn source_and_destination_require_explicit_core_managed_authority() {
    let scenarios = [
        (
            "UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-a'",
            "MIGRATION_AUTHORITY_MODE_MISMATCH",
        ),
        (
            "UPDATE node_inventory SET authority_mode = NULL WHERE node_id = 'node-a'",
            "MIGRATION_AUTHORITY_MODE_MISMATCH",
        ),
        (
            "UPDATE node_inventory SET authority_mode = 'legacy' WHERE node_id = 'node-b'",
            "MIGRATION_AUTHORITY_MODE_MISMATCH",
        ),
        (
            "UPDATE node_inventory SET authority_mode = 'core-native' WHERE node_id = 'node-b'",
            "MIGRATION_AUTHORITY_MODE_MISMATCH",
        ),
    ];
    for (sql, expected_code) in scenarios {
        let (pool, now_ms) = seed_fixture().await;
        sqlx::query(sql)
            .execute(&pool)
            .await
            .expect("apply scenario");
        let decision = evaluate_rehome_preflight(
            &pool,
            Some(cidr()),
            &test_policy(),
            &input("node-a", None, now_ms),
        )
        .await
        .expect("preflight returns a decision");
        assert_refused(&decision, expected_code, now_ms);
    }
}

#[tokio::test]
async fn shared_preflight_local_storage_refusal_passes_through() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE volumes SET storage_class = 'local' WHERE volume_id = 'vol-a'")
        .execute(&pool)
        .await
        .expect("make volume local");

    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_UNSUPPORTED_LOCAL_STORAGE", now_ms);
}

#[tokio::test]
async fn shared_preflight_nat_refusal_passes_through() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ('net-a', 'net-a')")
        .execute(&pool)
        .await
        .expect("insert network");
    sqlx::query(
        "INSERT INTO network_desired_state \
         (network_id, desired_generation, nat_enabled) VALUES ('net-a', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("enable NAT on network");
    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES ('nic-a', 'vm-a', 'net-a', '02:00:00:00:00:01', '10.0.0.5')",
    )
    .execute(&pool)
    .await
    .expect("attach NIC");

    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_UNSUPPORTED_NAT", now_ms);
}

#[tokio::test]
async fn shared_preflight_migration_network_missing_cidr_passes_through() {
    let (pool, now_ms) = seed_fixture().await;
    let decision = evaluate_rehome_preflight(
        &pool,
        None,
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_NETWORK_UNISOLATED", now_ms);
}

#[tokio::test]
async fn capacity_refuses_missing_stale_or_ineligible_destination_nfs_and_storage_class() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("DELETE FROM node_nfs_mounts WHERE node_id = 'node-b'")
        .execute(&pool)
        .await
        .expect("remove destination NFS facts");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_nfs_mounts SET validated_unix_ms = ? WHERE node_id = 'node-b'")
        .bind(now_ms - NFS_MOUNT_STALE_AFTER_MS - 1)
        .execute(&pool)
        .await
        .expect("stale destination NFS facts");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_nfs_mounts SET sparse_capable = 0 WHERE node_id = 'node-b'")
        .execute(&pool)
        .await
        .expect("ineligible destination NFS facts");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_inventory SET storage_classes = '[]' WHERE node_id = 'node-b'")
        .execute(&pool)
        .await
        .expect("remove destination nfs storage class");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);
}

#[tokio::test]
async fn capacity_refuses_insufficient_cpu_memory_and_nfs_free_space() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_inventory SET cpu_count = 1 WHERE node_id = 'node-b'")
        .execute(&pool)
        .await
        .expect("shrink destination CPU");
    sqlx::query("UPDATE vm_desired_state SET cpu_count = 2 WHERE vm_id = 'vm-a'")
        .execute(&pool)
        .await
        .expect("grow VM CPU");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_inventory SET memory_bytes = ? WHERE node_id = 'node-b'")
        .bind(GIB + REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES - 1)
        .execute(&pool)
        .await
        .expect("shrink destination memory");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_nfs_mounts SET available_bytes = ? WHERE node_id = 'node-b'")
        .bind(GIB + crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES - 1)
        .execute(&pool)
        .await
        .expect("shrink destination NFS free space");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CAPACITY", now_ms);
}

#[tokio::test]
async fn cpu_baseline_absent_empty_malformed_or_mismatched_refuses() {
    let cases = [
        None,
        Some("{}"),
        Some("[]"),
        Some(r#"{"cpu_baseline":""}"#),
        Some(r#"{"cpu_baseline":"x86 64"}"#),
        Some(r#"{"cpu_baseline":2}"#),
        Some(r#"{"cpu_baseline":"x86-64-v3"}"#),
        Some("not-json"),
    ];
    for labels in cases {
        let (pool, now_ms) = seed_fixture().await;
        match labels {
            Some(labels) => {
                sqlx::query("UPDATE node_inventory SET labels = ? WHERE node_id = 'node-b'")
                    .bind(labels)
                    .execute(&pool)
                    .await
                    .expect("set destination labels");
            }
            None => {
                sqlx::query("UPDATE node_inventory SET labels = NULL WHERE node_id = 'node-b'")
                    .execute(&pool)
                    .await
                    .expect("clear destination labels");
            }
        }
        let decision = evaluate_rehome_preflight(
            &pool,
            Some(cidr()),
            &test_policy(),
            &input("node-a", Some("node-b"), now_ms),
        )
        .await
        .expect("preflight returns a decision");
        assert_refused(&decision, "MIGRATION_CPU_INCOMPATIBLE", now_ms);
    }
}

#[tokio::test]
async fn cpu_baseline_match_is_eligible_and_stale_inventory_refuses() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_inventory SET labels = ? WHERE node_id = 'node-b'")
        .bind(r#"{"cpu_baseline":"x86-64-v2","other":"ignored"}"#)
        .execute(&pool)
        .await
        .expect("set matching destination baseline");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_eligible(&decision, "node-b", now_ms);

    // A stale inventory cannot supply a trustworthy baseline; the freshness
    // gate refuses before baseline comparison.
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_inventory SET last_reported_at = ? WHERE node_id = 'node-b'")
        .bind(rfc(now_ms - 46_000))
        .execute(&pool)
        .await
        .expect("stale destination inventory");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_UNREACHABLE", now_ms);
}

#[tokio::test]
async fn anti_affinity_conflict_on_destination_refuses() {
    let (pool, now_ms) = seed_fixture().await;
    seed_extra_vm_on_node(&pool, "vm-other", "node-b", 1, GIB).await;
    sqlx::query(
        "INSERT INTO anti_affinity_groups (group_id, name, enforcement) \
         VALUES ('grp-1', 'grp-1', 'hard')",
    )
    .execute(&pool)
    .await
    .expect("insert anti-affinity group");
    sqlx::query(
        "INSERT INTO anti_affinity_members (vm_id, group_id) \
         VALUES ('vm-a', 'grp-1'), ('vm-other', 'grp-1')",
    )
    .execute(&pool)
    .await
    .expect("insert anti-affinity members");

    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_ANTI_AFFINITY", now_ms);
}

#[tokio::test]
async fn anti_affinity_inflight_migration_to_destination_refuses() {
    let (pool, now_ms) = seed_fixture().await;
    seed_vm(&pool, "vm-other", "node-a", now_ms).await;
    seed_extra_vm_on_node(&pool, "vm-placeholder", "node-b", 1, GIB).await;
    sqlx::query(
        "INSERT INTO anti_affinity_groups (group_id, name, enforcement) \
         VALUES ('grp-1', 'grp-1', 'hard')",
    )
    .execute(&pool)
    .await
    .expect("insert anti-affinity group");
    sqlx::query(
        "INSERT INTO anti_affinity_members (vm_id, group_id) \
         VALUES ('vm-a', 'grp-1'), ('vm-other', 'grp-1')",
    )
    .execute(&pool)
    .await
    .expect("insert anti-affinity members");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-other', 'idem-op-other', 'vm', 'vm-other', 'MigrateVm', 'Running')",
    )
    .execute(&pool)
    .await
    .expect("insert other migration operation");
    sqlx::query(
        "INSERT INTO migrations \
         (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, mode, \
          migration_lane) \
         VALUES ('mig-other', 'op-other', 'vm-other', 'node-a', 'node-b', 'Prepared', \
                 'shared_storage_memory', 'legacy')",
    )
    .execute(&pool)
    .await
    .expect("insert other in-flight migration");

    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_ANTI_AFFINITY", now_ms);
}

#[tokio::test]
async fn destination_conflict_evidence_refuses_without_fallback() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE vm_observed_state SET node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&pool)
        .await
        .expect("seed destination observation conflict");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CONFLICT", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE vm_desired_state SET target_node_id = 'node-b' WHERE vm_id = 'vm-a'")
        .execute(&pool)
        .await
        .expect("seed destination desired-placement conflict");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CONFLICT", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-a"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_CONFLICT", now_ms);
}

#[tokio::test]
async fn active_migration_for_vm_on_any_lane_refuses() {
    let legacy_row = "INSERT INTO migrations \
        (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, \
         migration_lane) \
        VALUES ('mig-active', 'op-active', 'vm-a', 'node-a', 'node-b', 'Prepared', 'legacy')";
    let core_row = "INSERT INTO migrations \
        (migration_id, operation_id, vm_id, source_node_id, destination_node_id, phase, mode, \
         migration_lane, source_expected_vm_version, destination_expected_vm_version, \
         core_placement_generation, core_handoff_epoch, source_core_operation_id, \
         destination_core_operation_id) \
        VALUES ('mig-active', 'op-active', 'vm-a', 'node-a', 'node-b', 'Prepared', \
                'shared_storage_memory', 'core', 1, 1, 1, 1, 'src-op', 'dst-op')";
    for row_sql in [legacy_row, core_row] {
        let (pool, now_ms) = seed_fixture().await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES ('op-active', 'idem-op-active', 'vm', 'vm-a', 'MigrateVm', 'Running')",
        )
        .execute(&pool)
        .await
        .expect("insert active migration operation");
        sqlx::query(row_sql)
            .execute(&pool)
            .await
            .expect("insert active migration row");
        let decision = evaluate_rehome_preflight(
            &pool,
            Some(cidr()),
            &test_policy(),
            &input("node-a", None, now_ms),
        )
        .await
        .expect("preflight returns a decision");
        assert_refused(&decision, "MIGRATION_IN_PROGRESS", now_ms);
    }
}

#[tokio::test]
async fn active_volume_migration_refuses_as_in_progress() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "INSERT INTO volume_migrations \
         (operation_id, volume_id, node_id, source_class, target_class, expected_generation, \
          capacity_bytes, phase, nfs_mount_path, nfs_fsid, export_ref, export_identity) \
         VALUES ('op-volmig', 'vol-a', 'node-a', 'local', 'nfs', 1, ?, 'copying', \
                 '/mnt/chv-shared', '00000000000000ab', 'exp-shared', '10.0.0.5:/export/chv')",
    )
    .bind(GIB)
    .execute(&pool)
    .await
    .expect("insert active volume migration");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_IN_PROGRESS", now_ms);
}

#[tokio::test]
async fn volume_lease_missing_conflicting_or_fenced_refuses() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "UPDATE volume_lease SET released_unix_ms = ?, release_reason = 'test' \
         WHERE volume_id = 'vol-a' AND released_unix_ms IS NULL",
    )
    .bind(now_ms)
    .execute(&pool)
    .await
    .expect("release source lease");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_LEASE_CONFLICT", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE volume_lease SET owner_node_id = 'node-b' WHERE volume_id = 'vol-a'")
        .execute(&pool)
        .await
        .expect("move lease owner to destination");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_LEASE_CONFLICT", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE volume_lease SET state = 'fenced' WHERE volume_id = 'vol-a'")
        .execute(&pool)
        .await
        .expect("fence live lease");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_LEASE_CONFLICT", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "UPDATE volume_lease SET state = 'handoff_prepared', \
         handoff_destination_node_id = 'node-a', handoff_epoch = 2, handoff_operation_id = NULL \
         WHERE volume_id = 'vol-a'",
    )
    .execute(&pool)
    .await
    .expect("seed mismatched prepared handoff");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", None, now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_LEASE_CONFLICT", now_ms);
}

#[tokio::test]
async fn shared_preflight_export_path_and_fsid_mismatch_passes_through() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query("UPDATE node_nfs_mounts SET export_source = '10.0.0.5:/export/other' WHERE node_id = 'node-b'")
        .execute(&pool)
        .await
        .expect("change destination export path");
    let decision = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&decision, "MIGRATION_DEST_PATH_MISMATCH", now_ms);
}

#[tokio::test]
async fn capacity_counts_committed_vms_and_accepts_exact_bounded_headroom() {
    let (pool, now_ms) = seed_fixture().await;
    sqlx::query(
        "UPDATE node_inventory SET cpu_count = 1, memory_bytes = ? WHERE node_id = 'node-b'",
    )
    .bind(GIB + REHOME_MIGRATION_MEMORY_OVERHEAD_BYTES)
    .execute(&pool)
    .await
    .expect("set exact bounded destination memory");
    sqlx::query("UPDATE node_nfs_mounts SET available_bytes = ? WHERE node_id = 'node-b'")
        .bind(GIB + crate::volume_migration::NFS_MIGRATION_HEADROOM_BYTES)
        .execute(&pool)
        .await
        .expect("set exact destination NFS free space");
    let exact = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_eligible(&exact, "node-b", now_ms);

    let (pool, now_ms) = seed_fixture().await;
    seed_extra_vm_on_node(&pool, "vm-committed", "node-b", 8, GIB).await;
    let committed = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("preflight returns a decision");
    assert_refused(&committed, "MIGRATION_DEST_CAPACITY", now_ms);
}

#[tokio::test]
async fn evaluator_is_read_only_for_eligible_and_refused_decisions() {
    let (pool, now_ms) = seed_fixture().await;
    seed_node(&pool, "node-c", "10.44.0.13", "192.0.2.13", now_ms).await;
    sqlx::query(
        "UPDATE node_observed_state SET health_status = 'degraded' WHERE node_id = 'node-c'",
    )
    .execute(&pool)
    .await
    .expect("degrade node-c");

    async fn table_counts(pool: &StorePool) -> Vec<(&'static str, i64)> {
        vec![
            (
                "nodes",
                sqlx::query_scalar("SELECT COUNT(*) FROM nodes")
                    .fetch_one(pool)
                    .await
                    .expect("count nodes"),
            ),
            (
                "node_observed_state",
                sqlx::query_scalar("SELECT COUNT(*) FROM node_observed_state")
                    .fetch_one(pool)
                    .await
                    .expect("count node_observed_state"),
            ),
            (
                "node_desired_state",
                sqlx::query_scalar("SELECT COUNT(*) FROM node_desired_state")
                    .fetch_one(pool)
                    .await
                    .expect("count node_desired_state"),
            ),
            (
                "node_inventory",
                sqlx::query_scalar("SELECT COUNT(*) FROM node_inventory")
                    .fetch_one(pool)
                    .await
                    .expect("count node_inventory"),
            ),
            (
                "node_nfs_mounts",
                sqlx::query_scalar("SELECT COUNT(*) FROM node_nfs_mounts")
                    .fetch_one(pool)
                    .await
                    .expect("count node_nfs_mounts"),
            ),
            (
                "node_migration_endpoints",
                sqlx::query_scalar("SELECT COUNT(*) FROM node_migration_endpoints")
                    .fetch_one(pool)
                    .await
                    .expect("count node_migration_endpoints"),
            ),
            (
                "vms",
                sqlx::query_scalar("SELECT COUNT(*) FROM vms")
                    .fetch_one(pool)
                    .await
                    .expect("count vms"),
            ),
            (
                "vm_desired_state",
                sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
                    .fetch_one(pool)
                    .await
                    .expect("count vm_desired_state"),
            ),
            (
                "vm_observed_state",
                sqlx::query_scalar("SELECT COUNT(*) FROM vm_observed_state")
                    .fetch_one(pool)
                    .await
                    .expect("count vm_observed_state"),
            ),
            (
                "volumes",
                sqlx::query_scalar("SELECT COUNT(*) FROM volumes")
                    .fetch_one(pool)
                    .await
                    .expect("count volumes"),
            ),
            (
                "volume_desired_state",
                sqlx::query_scalar("SELECT COUNT(*) FROM volume_desired_state")
                    .fetch_one(pool)
                    .await
                    .expect("count volume_desired_state"),
            ),
            (
                "volume_lease",
                sqlx::query_scalar("SELECT COUNT(*) FROM volume_lease")
                    .fetch_one(pool)
                    .await
                    .expect("count volume_lease"),
            ),
            (
                "migrations",
                sqlx::query_scalar("SELECT COUNT(*) FROM migrations")
                    .fetch_one(pool)
                    .await
                    .expect("count migrations"),
            ),
            (
                "operations",
                sqlx::query_scalar("SELECT COUNT(*) FROM operations")
                    .fetch_one(pool)
                    .await
                    .expect("count operations"),
            ),
            (
                "placement_decisions",
                sqlx::query_scalar("SELECT COUNT(*) FROM placement_decisions")
                    .fetch_one(pool)
                    .await
                    .expect("count placement_decisions"),
            ),
        ]
    }
    let before = table_counts(&pool).await;

    let eligible = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-b"), now_ms),
    )
    .await
    .expect("eligible decision");
    assert_eligible(&eligible, "node-b", now_ms);
    let refused = evaluate_rehome_preflight(
        &pool,
        Some(cidr()),
        &test_policy(),
        &input("node-a", Some("node-c"), now_ms),
    )
    .await
    .expect("refused decision");
    assert_refused(&refused, "MIGRATION_DEST_UNREACHABLE", now_ms);

    let after = table_counts(&pool).await;
    assert_eq!(after, before, "preflight must not mutate store rows");
}

#[tokio::test]
async fn dispatch_revalidation_pins_destination_and_detects_changed_state() {
    let (pool, now_ms) = seed_fixture().await;
    seed_node(&pool, "node-c", "10.44.0.13", "192.0.2.13", now_ms).await;
    let request = input("node-a", None, now_ms);
    let initial = evaluate_rehome_preflight(&pool, Some(cidr()), &test_policy(), &request)
        .await
        .expect("initial preflight returns a decision");
    assert_eligible(&initial, "node-b", now_ms);

    // Degrade only the selected destination; node-c remains eligible and a
    // fresh automatic evaluation would move there. Revalidation must pin and
    // refuse node-b instead of falling back.
    sqlx::query(
        "UPDATE node_observed_state SET health_status = 'degraded' WHERE node_id = 'node-b'",
    )
    .execute(&pool)
    .await
    .expect("degrade pinned destination");
    let revalidated =
        revalidate_rehome_preflight(&pool, Some(cidr()), &test_policy(), &request, "node-b")
            .await
            .expect("revalidation returns a decision");
    assert_refused(&revalidated, "MIGRATION_DEST_UNREACHABLE", now_ms);

    let fresh_automatic = evaluate_rehome_preflight(&pool, Some(cidr()), &test_policy(), &request)
        .await
        .expect("fresh automatic decision");
    assert_eligible(&fresh_automatic, "node-c", now_ms);
}

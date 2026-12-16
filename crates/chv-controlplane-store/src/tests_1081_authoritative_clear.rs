// ── #1081 durable 0099 authoritative-clear cross-review regressions ──────────

async fn review1081_authoritative_clear(
    pool: &StorePool,
    volume_id: &str,
    vm_id: &str,
) -> Option<(i64, Option<String>)> {
    sqlx::query_as(
        "SELECT cleared_through_generation, source_node_id
         FROM volume_attachment_authoritative_clear
         WHERE volume_id = ?1 AND vm_id = ?2",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn review1081_move_vm(pool: &StorePool, vm_id: &str, target_node_id: &str) {
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id)
         VALUES (?1, 1, ?2)
         ON CONFLICT (vm_id) DO UPDATE SET target_node_id = excluded.target_node_id",
    )
    .bind(vm_id)
    .bind(target_node_id)
    .execute(pool)
    .await
    .unwrap();
}

/// HIGH 1: a stale named row on the VM's old placement node must not become
/// live again when the VM moves back. The 0099 clear is durable, so deleting
/// the authoritative source row cannot resurrect the older named evidence.
#[tokio::test]
async fn cross_review_named_stale_source_cannot_cross_durable_clear_after_move_back() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-clear-home", "node-cr-clear-a", "node-cr-clear-b"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-clear-named", Some("node-cr-clear-a")).await;
    review1081_seed_volume_row(&pool, "vol-cr-clear-named", "node-cr-clear-home").await;

    review1081_report_volume(
        &pool,
        "vol-cr-clear-named",
        "node-cr-clear-a",
        5,
        "Attached",
        Some("vm-cr-clear-named"),
    )
    .await;
    review1081_move_vm(&pool, "vm-cr-clear-named", "node-cr-clear-b").await;
    review1081_report_volume(
        &pool,
        "vol-cr-clear-named",
        "node-cr-clear-b",
        10,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-clear-named", "vm-cr-clear-named").await,
        Some((10, Some("node-cr-clear-b".into()))),
        "the VM's current placement node must own the clear"
    );

    review1081_move_vm(&pool, "vm-cr-clear-named", "node-cr-clear-a").await;
    review1081_report_volume(
        &pool,
        "vol-cr-clear-named",
        "node-cr-clear-home",
        11,
        "Available",
        None,
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-cr-clear-named").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "moving back must not make the stale named source authoritative again"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-clear-named",
            "vm-cr-clear-named",
            "op-cr-clear-named-check",
            20,
        )
        .await,
        "the stale named source must remain fenced after moving back"
    );

    sqlx::query(
        "DELETE FROM volume_attachment_observed_state WHERE volume_id = 'vol-cr-clear-named'",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-cr-clear-named",
        "node-cr-clear-home",
        12,
        "Available",
        None,
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-cr-clear-named").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "source-row cleanup must not resurrect the named attachment"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-clear-named",
            "vm-cr-clear-named",
            "op-cr-clear-named-check-after-cleanup",
            20,
        )
        .await,
        "the durable clear must keep establishment fenced after source cleanup"
    );
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-clear-named", "vm-cr-clear-named").await,
        Some((10, Some("node-cr-clear-b".into()))),
        "cleanup must not remove the durable clear"
    );
}

/// HIGH 1: only a report from the VM's own placement node may create or raise
/// its authoritative clear. A volume home node can neither clear the VM nor
/// advance an existing clear with a higher-generation local report.
#[tokio::test]
async fn cross_review_only_vm_placement_node_may_create_or_raise_clear() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-owner-home", "node-cr-owner-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-owner", Some("node-cr-owner-vm")).await;
    review1081_seed_volume_row(&pool, "vol-cr-owner", "node-cr-owner-home").await;

    review1081_report_volume(
        &pool,
        "vol-cr-owner",
        "node-cr-owner-home",
        10,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-owner", "vm-cr-owner").await,
        None,
        "a non-authoritative home report must not create a clear"
    );

    review1081_report_volume(
        &pool,
        "vol-cr-owner",
        "node-cr-owner-vm",
        5,
        "Attached",
        Some("vm-cr-owner"),
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-owner", "vm-cr-owner").await,
        None,
        "an Attached report does not create a clear"
    );
    review1081_report_volume(
        &pool,
        "vol-cr-owner",
        "node-cr-owner-vm",
        6,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-owner", "vm-cr-owner").await,
        Some((6, Some("node-cr-owner-vm".into())))
    );

    review1081_report_volume(
        &pool,
        "vol-cr-owner",
        "node-cr-owner-home",
        99,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-owner", "vm-cr-owner").await,
        Some((6, Some("node-cr-owner-vm".into()))),
        "a higher-generation home report must not raise the VM's clear"
    );
}

/// HIGH 2: a successful journal attach is only an establishment baseline
/// while it is above the durable clear. A genuine post-clear attachment
/// re-establishes it, and revert must follow the same decision.
#[tokio::test]
async fn cross_review_authoritative_clear_fences_successful_journal_baseline() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-journal-home", "node-cr-journal-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-journal", Some("node-cr-journal-vm")).await;
    review1081_seed_volume_row(&pool, "vol-cr-journal", "node-cr-journal-home").await;
    review1081_seed_vds(
        &pool,
        "vol-cr-journal",
        5,
        "Attached",
        Some("vm-cr-journal"),
        Some("op-cr-journal-attach"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-journal-attach",
        "AttachVolume",
        "vol-cr-journal",
        "Succeeded",
        5,
        Some("node-cr-journal-vm"),
        "vm=vm-cr-journal:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-journal",
        "node-cr-journal-vm",
        10,
        "Available",
        None,
    )
    .await;

    assert_eq!(
        review1081_scalar(&pool, "vol-cr-journal").await,
        (10, "Available".into(), None)
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-journal",
            "vm-cr-journal",
            "op-cr-journal-check",
            20,
        )
        .await,
        "a successful attach below the clear must not establish"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        crate::operations::volume_topology_revert_attachment_in(
            &mut conn,
            "AttachVolume",
            "vol-cr-journal",
            Some("vm-cr-journal"),
            "op-cr-journal-revert",
            20,
        )
        .await
        .unwrap(),
        Some(None),
        "revert must not restore an attachment fenced by the durable clear"
    );
    drop(conn);

    review1081_report_volume(
        &pool,
        "vol-cr-journal",
        "node-cr-journal-vm",
        12,
        "Attached",
        Some("vm-cr-journal"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-journal").await,
        (12, "Attached".into(), Some("vm-cr-journal".into())),
        "evidence strictly above the clear is a genuine re-attach"
    );
    assert!(
        review1081_established(
            &pool,
            "vol-cr-journal",
            "vm-cr-journal",
            "op-cr-journal-check-after-reattach",
            20,
        )
        .await,
        "a genuine post-clear attachment must establish"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        crate::operations::volume_topology_revert_attachment_in(
            &mut conn,
            "AttachVolume",
            "vol-cr-journal",
            Some("vm-cr-journal"),
            "op-cr-journal-revert-after-reattach",
            20,
        )
        .await
        .unwrap(),
        Some(Some("vm-cr-journal".into())),
        "revert must preserve genuine post-clear attachment evidence"
    );
    drop(conn);

    // A successful attach journal row is still a valid baseline when it is
    // strictly above the clear, even with no post-clear source row for it.
    review1081_report_volume(
        &pool,
        "vol-cr-journal",
        "node-cr-journal-vm",
        13,
        "Available",
        None,
    )
    .await;
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-journal",
            "vm-cr-journal",
            "op-cr-journal-check-after-second-clear",
            20,
        )
        .await,
        "the newer clear must fence the earlier post-clear observation"
    );
    review1081_seed_attachment_op(
        &pool,
        "op-cr-journal-attach-above-clear",
        "AttachVolume",
        "vol-cr-journal",
        "Succeeded",
        14,
        Some("node-cr-journal-vm"),
        "vm=vm-cr-journal:prev=",
        1,
    )
    .await;
    assert!(
        review1081_established(
            &pool,
            "vol-cr-journal",
            "vm-cr-journal",
            "op-cr-journal-check-above-clear",
            20,
        )
        .await,
        "a successful attach strictly above the clear must remain a baseline"
    );
    review1081_report_volume(
        &pool,
        "vol-cr-journal",
        "node-cr-journal-vm",
        15,
        "Available",
        None,
    )
    .await;
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-journal",
            "vm-cr-journal",
            "op-cr-journal-check-after-third-clear",
            20,
        )
        .await,
        "a clear above the successful journal baseline must fence it"
    );
}

/// HIGH 1/HIGH 2: source rows are not the durable clear. Journal and desired
/// evidence below the clear must stay fenced after the authoritative source
/// row is cleaned up.
#[tokio::test]
async fn cross_review_durable_clear_survives_source_cleanup_for_journal_and_desired() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-cleanup-home", "node-cr-cleanup-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-cleanup", Some("node-cr-cleanup-vm")).await;
    review1081_seed_volume_row(&pool, "vol-cr-cleanup", "node-cr-cleanup-home").await;
    review1081_seed_vds(
        &pool,
        "vol-cr-cleanup",
        7,
        "Attached",
        Some("vm-cr-cleanup"),
        Some("op-cr-cleanup-attach"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-cleanup-attach",
        "AttachVolume",
        "vol-cr-cleanup",
        "Succeeded",
        6,
        Some("node-cr-cleanup-vm"),
        "vm=vm-cr-cleanup:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-cleanup",
        "node-cr-cleanup-vm",
        10,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-cleanup", "vm-cr-cleanup").await,
        Some((10, Some("node-cr-cleanup-vm".into())))
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-cleanup",
            "vm-cr-cleanup",
            "op-cr-cleanup-check",
            20,
        )
        .await
    );

    sqlx::query(
        "DELETE FROM volume_attachment_observed_state WHERE volume_id = 'vol-cr-cleanup'",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-cr-cleanup",
        "node-cr-cleanup-home",
        11,
        "Available",
        None,
    )
    .await;

    assert_eq!(
        review1081_scalar(&pool, "vol-cr-cleanup").await,
        (11, "Available".into(), None),
        "durable clear must keep journal/desired survivors cleared"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-cleanup",
            "vm-cr-cleanup",
            "op-cr-cleanup-check-after-cleanup",
            20,
        )
        .await,
        "journal/desired evidence below the durable clear must stay unestablished"
    );
}

/// HIGH 1/HIGH 2: an old-agent identity-less row on a previous placement node
/// must not reattach when the VM moves back or when source rows disappear.
#[tokio::test]
async fn identity_less_authoritative_clear_survives_move_back_and_source_cleanup() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in [
        "node-cr-identity-less-home",
        "node-cr-identity-less-a",
        "node-cr-identity-less-b",
    ] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-identity-less", Some("node-cr-identity-less-a")).await;
    review1081_seed_volume_row(
        &pool,
        "vol-cr-identity-less",
        "node-cr-identity-less-home",
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-identity-less-attach",
        "AttachVolume",
        "vol-cr-identity-less",
        "Succeeded",
        5,
        Some("node-cr-identity-less-a"),
        "vm=vm-cr-identity-less:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-identity-less",
        "node-cr-identity-less-a",
        5,
        "Attached",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-identity-less").await,
        (5, "Attached".into(), None)
    );

    review1081_move_vm(&pool, "vm-cr-identity-less", "node-cr-identity-less-b").await;
    review1081_report_volume(
        &pool,
        "vol-cr-identity-less",
        "node-cr-identity-less-b",
        10,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(&pool, "vol-cr-identity-less", "vm-cr-identity-less")
            .await,
        Some((10, Some("node-cr-identity-less-b".into())))
    );
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-identity-less").await,
        (10, "Available".into(), None)
    );

    review1081_move_vm(&pool, "vm-cr-identity-less", "node-cr-identity-less-a").await;
    review1081_report_volume(
        &pool,
        "vol-cr-identity-less",
        "node-cr-identity-less-home",
        11,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-identity-less").await,
        (11, "Available".into(), None),
        "an old identity-less row must stay below the durable clear after moving back"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-identity-less",
            "vm-cr-identity-less",
            "op-cr-identity-less-check",
            20,
        )
        .await
    );

    sqlx::query(
        "DELETE FROM volume_attachment_observed_state
         WHERE volume_id = 'vol-cr-identity-less'",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-cr-identity-less",
        "node-cr-identity-less-home",
        12,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-identity-less").await,
        (12, "Available".into(), None),
        "identity-less evidence must stay cleared after source cleanup"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-identity-less",
            "vm-cr-identity-less",
            "op-cr-identity-less-check-after-cleanup",
            20,
        )
        .await
    );
}

/// HIGH 1/HIGH 2: an identity-less frozen legacy baseline cannot cross a
/// durable clear. The clear must also remain effective after the source row
/// that established it is removed.
#[tokio::test]
async fn identity_less_frozen_legacy_baseline_cannot_cross_authoritative_clear() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-frozen-home", "node-cr-frozen-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-frozen", Some("node-cr-frozen-vm")).await;
    review1081_seed_volume_row(&pool, "vol-cr-frozen", "node-cr-frozen-home").await;
    sqlx::query(
        "INSERT INTO volume_observed_state
         (volume_id, observed_generation, runtime_status, attached_vm_id,
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id,
          observed_at, updated_at)
         VALUES ('vol-cr-frozen', 5, 'Attached', NULL, 5, 'Attached', NULL,
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    review1081_report_volume(
        &pool,
        "vol-cr-frozen",
        "node-cr-frozen-vm",
        10,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-frozen").await,
        (10, "Available".into(), None),
        "an authoritative clear must consume the identity-less legacy baseline"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-frozen",
            "vm-cr-frozen",
            "op-cr-frozen-check",
            20,
        )
        .await
    );

    sqlx::query("DELETE FROM volume_attachment_observed_state WHERE volume_id = 'vol-cr-frozen'")
        .execute(&pool)
        .await
        .unwrap();
    review1081_report_volume(
        &pool,
        "vol-cr-frozen",
        "node-cr-frozen-home",
        11,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-frozen").await,
        (11, "Available".into(), None),
        "the frozen legacy baseline must not return after source cleanup"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-frozen",
            "vm-cr-frozen",
            "op-cr-frozen-check-after-cleanup",
            20,
        )
        .await
    );
}

/// HIGH 2: terminal failure reverts must apply the durable clear even after
/// the authoritative source row that created it has been removed. Both the
/// attach `prev=` path and the detach target path use the same fenced
/// establishment decision.
#[tokio::test]
async fn cross_review_authoritative_clear_fences_terminal_revert_after_source_cleanup() {
    for (suffix, operation_type, correlation, optimistic_status, optimistic_vm) in [
        (
            "attach",
            "AttachVolume",
            "vm=vm-cr-revert-attach:prev=vm-cr-revert-attach",
            "Attached",
            Some("vm-cr-revert-attach"),
        ),
        (
            "detach",
            "DetachVolume",
            "vm=vm-cr-revert-detach:force=false",
            "Detached",
            None,
        ),
    ] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let volume_id = format!("vol-cr-revert-{suffix}");
        let vm_id = format!("vm-cr-revert-{suffix}");
        let operation_id = format!("op-cr-revert-{suffix}");
        let home_node = format!("node-cr-revert-{suffix}-home");
        let vm_node = format!("node-cr-revert-{suffix}-vm");
        for node in [&home_node, &vm_node] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, &vm_id, Some(&vm_node)).await;
        review1081_seed_volume_row(&pool, &volume_id, &home_node).await;
        review1081_seed_vds(
            &pool,
            &volume_id,
            5,
            "Attached",
            Some(&vm_id),
            Some("op-cr-revert-attach-baseline"),
        )
        .await;
        review1081_seed_attachment_op(
            &pool,
            "op-cr-revert-attach-baseline",
            "AttachVolume",
            &volume_id,
            "Succeeded",
            5,
            Some(&vm_node),
            &format!("vm={vm_id}:prev="),
            1,
        )
        .await;
        review1081_report_volume(
            &pool,
            &volume_id,
            &vm_node,
            5,
            "Attached",
            Some(&vm_id),
        )
        .await;
        review1081_report_volume(&pool, &volume_id, &vm_node, 10, "Available", None).await;
        assert_eq!(
            review1081_authoritative_clear(&pool, &volume_id, &vm_id).await,
            Some((10, Some(vm_node.clone())))
        );

        sqlx::query("DELETE FROM volume_attachment_observed_state WHERE volume_id = ?1")
            .bind(&volume_id)
            .execute(&pool)
            .await
            .unwrap();
        review1081_seed_vds(
            &pool,
            &volume_id,
            11,
            optimistic_status,
            optimistic_vm,
            Some(&operation_id),
        )
        .await;
        review1081_seed_attachment_op(
            &pool,
            &operation_id,
            operation_type,
            &volume_id,
            "Accepted",
            11,
            Some(&vm_node),
            correlation,
            0,
        )
        .await;
        review1081_terminal(&pool, &operation_id, operation_type, &volume_id, 11).await;

        assert_eq!(
            review1081_desired(&pool, &volume_id).await,
            (11, None, Some(operation_id)),
            "{operation_type} revert restored evidence fenced by the durable clear"
        );
    }
}

async fn review1081_observation(
    pool: &StorePool,
    volume_id: &str,
    vm_id: &str,
    current_operation_id: Option<&str>,
) -> Option<(i64, crate::operations::AttachmentObservationKind)> {
    let mut conn = pool.acquire().await.unwrap();
    crate::operations::volume_attachment_observation_in(
        &mut conn,
        volume_id,
        vm_id,
        current_operation_id,
    )
    .await
    .unwrap()
    .map(|observation| (observation.generation, observation.kind))
}

/// An embedded/pre-journal attachment has no successful AttachVolume or
/// desired-state claimant. The detach being resolved supplies ownership
/// context for an old-agent `Attached`/NULL report from the VM's own node;
/// the observation means "identity unknown", not "detached".
#[tokio::test]
async fn identity_less_embedded_report_without_prior_clear_stays_unknown_identity() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-embedded-home", "node-cr-embedded-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-embedded", Some("node-cr-embedded-vm")).await;
    review1081_seed_volume_row(&pool, "vol-cr-embedded", "node-cr-embedded-home").await;
    review1081_seed_vds(
        &pool,
        "vol-cr-embedded",
        2,
        "Detached",
        None,
        Some("op-cr-embedded-detach"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-embedded-detach",
        "DetachVolume",
        "vol-cr-embedded",
        "Accepted",
        2,
        Some("node-cr-embedded-vm"),
        "vm=vm-cr-embedded:force=false",
        0,
    )
    .await;

    review1081_report_volume(
        &pool,
        "vol-cr-embedded",
        "node-cr-embedded-vm",
        2,
        "Attached",
        None,
    )
    .await;

    assert_eq!(
        review1081_scalar(&pool, "vol-cr-embedded").await,
        (2, "Attached".into(), None),
        "an embedded old-agent attachment must not project as detached"
    );
    assert_eq!(
        review1081_observation(
            &pool,
            "vol-cr-embedded",
            "vm-cr-embedded",
            Some("op-cr-embedded-detach"),
        )
        .await,
        Some((
            2,
            crate::operations::AttachmentObservationKind::UnknownIdentity
        )),
        "the operation-scoped observation must retain unknown VM identity"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        crate::operations::volume_attachment_established_in(
            &mut conn,
            "vol-cr-embedded",
            "vm-cr-embedded",
            "op-cr-embedded-detach",
            3,
        )
        .await
        .unwrap(),
        "UnknownIdentity is positive evidence for the detach revert"
    );
}

/// The same old-agent report cannot survive a genuine authoritative clear.
/// Source cleanup does not weaken the durable fence: a stale row re-created
/// below it remains cleared for projection, observation, and establishment.
#[tokio::test]
async fn identity_less_embedded_report_after_authoritative_clear_stays_cleared() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-embedded-clear-home", "node-cr-embedded-clear-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(
        &pool,
        "vm-cr-embedded-clear",
        Some("node-cr-embedded-clear-vm"),
    )
    .await;
    review1081_seed_volume_row(
        &pool,
        "vol-cr-embedded-clear",
        "node-cr-embedded-clear-home",
    )
    .await;
    review1081_seed_vds(
        &pool,
        "vol-cr-embedded-clear",
        2,
        "Detached",
        None,
        Some("op-cr-embedded-clear-detach"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-embedded-clear-detach",
        "DetachVolume",
        "vol-cr-embedded-clear",
        "Accepted",
        2,
        Some("node-cr-embedded-clear-vm"),
        "vm=vm-cr-embedded-clear:force=false",
        0,
    )
    .await;

    review1081_report_volume(
        &pool,
        "vol-cr-embedded-clear",
        "node-cr-embedded-clear-vm",
        5,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_authoritative_clear(
            &pool,
            "vol-cr-embedded-clear",
            "vm-cr-embedded-clear",
        )
        .await,
        Some((5, Some("node-cr-embedded-clear-vm".into()))),
        "the VM-node Available report must establish a durable clear"
    );

    sqlx::query(
        "DELETE FROM volume_attachment_observed_state
         WHERE volume_id = 'vol-cr-embedded-clear'",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-cr-embedded-clear",
        "node-cr-embedded-clear-vm",
        4,
        "Attached",
        None,
    )
    .await;

    let scalar = review1081_scalar(&pool, "vol-cr-embedded-clear").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "an identity-less report at/below the durable clear must stay cleared"
    );
    let observation = review1081_observation(
        &pool,
        "vol-cr-embedded-clear",
        "vm-cr-embedded-clear",
        Some("op-cr-embedded-clear-detach"),
    )
    .await
    .expect("the cleared source must produce a cleared observation");
    assert_eq!(
        observation.1,
        crate::operations::AttachmentObservationKind::Cleared,
        "observation must apply the same durable clear fence"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-embedded-clear",
            "vm-cr-embedded-clear",
            "op-cr-embedded-clear-check",
            6,
        )
        .await,
        "stale identity-less evidence must not establish below the clear"
    );
}

/// The volume home is not authoritative for a VM placed on another node.
/// Even an in-flight detach target cannot turn that home report into an
/// identity-less attachment claim.
#[tokio::test]
async fn identity_less_embedded_home_report_cannot_claim_placed_vm() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-embedded-home-claim", "node-cr-embedded-vm-claim"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(
        &pool,
        "vm-cr-embedded-home-claim",
        Some("node-cr-embedded-vm-claim"),
    )
    .await;
    review1081_seed_volume_row(
        &pool,
        "vol-cr-embedded-home-claim",
        "node-cr-embedded-home-claim",
    )
    .await;
    review1081_seed_vds(
        &pool,
        "vol-cr-embedded-home-claim",
        2,
        "Detached",
        None,
        Some("op-cr-embedded-home-detach"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-embedded-home-detach",
        "DetachVolume",
        "vol-cr-embedded-home-claim",
        "Accepted",
        2,
        Some("node-cr-embedded-vm-claim"),
        "vm=vm-cr-embedded-home-claim:force=false",
        0,
    )
    .await;

    review1081_report_volume(
        &pool,
        "vol-cr-embedded-home-claim",
        "node-cr-embedded-home-claim",
        2,
        "Attached",
        None,
    )
    .await;

    let scalar = review1081_scalar(&pool, "vol-cr-embedded-home-claim").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "a non-authoritative home report must not claim the embedded VM"
    );
    assert_eq!(
        review1081_observation(
            &pool,
            "vol-cr-embedded-home-claim",
            "vm-cr-embedded-home-claim",
            Some("op-cr-embedded-home-detach"),
        )
        .await,
        Some((
            2,
            crate::operations::AttachmentObservationKind::Cleared
        )),
        "the authoritative placement node has not reported an attachment"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-embedded-home-claim",
            "vm-cr-embedded-home-claim",
            "op-cr-embedded-home-check",
            3,
        )
        .await,
        "a home-node identity-less report must not establish the VM"
    );
}

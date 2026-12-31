use crate::*;
use chv_controlplane_types::domain::{Generation, NodeId, NodeState, OperationId, ResourceId};
use chv_controlplane_types::transport::NodeTransport;

// NOTE: These tests run against the in-memory SQLite pool created by
// `TestDb`; no external database or manual setup is required.

use crate::test_util::{test_credential_encryption, TestDb};

#[tokio::test]
async fn test_bootstrap_token_validation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BootstrapTokenRepository::new(pool.clone());

    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3"; // sha256("123")
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES ($1, true)")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(
        repo.validate_and_consume("123", "node-a").await.unwrap(),
        BootstrapTokenValidation::Valid
    );
    // A different identity presenting the consumed token is attributed to the
    // original consumer, which enrollment maps to ENROLLMENT_TOKEN_REUSED.
    assert_eq!(
        repo.validate_and_consume("123", "node-b").await.unwrap(),
        BootstrapTokenValidation::AlreadyUsed {
            consumed_by_node_id: Some("node-a".into()),
        }
    );
    // The same identity is an ordinary consumed token, not a reuse attempt.
    assert_eq!(
        repo.validate_and_consume("123", "node-a").await.unwrap(),
        BootstrapTokenValidation::AlreadyUsed {
            consumed_by_node_id: Some("node-a".into()),
        }
    );
    assert_eq!(
        repo.validate_and_consume("999", "node-a").await.unwrap(),
        BootstrapTokenValidation::Invalid
    );
}

#[tokio::test]
async fn test_bootstrap_token_validate_is_read_only_and_reports_state() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BootstrapTokenRepository::new(pool.clone());
    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3"; // sha256("123")

    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES ($1, true)")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(
        repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::Valid
    );
    // Preflight must not consume a one-time token.
    assert_eq!(
        repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::Valid
    );
    let used_at: Option<String> =
        sqlx::query_scalar("SELECT used_at FROM bootstrap_tokens WHERE token_hash = $1")
            .bind(hash)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(used_at, None, "validate is advisory and read-only");

    assert_eq!(
        repo.validate_and_consume("123", "node-a").await.unwrap(),
        BootstrapTokenValidation::Valid
    );
    assert_eq!(
        repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::AlreadyUsed {
            consumed_by_node_id: Some("node-a".into())
        }
    );
    assert_eq!(
        repo.validate("missing").await.unwrap(),
        BootstrapTokenValidation::Invalid
    );
}

#[tokio::test]
async fn test_bootstrap_token_validate_reports_expired() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BootstrapTokenRepository::new(pool.clone());
    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";
    sqlx::query(
        "INSERT INTO bootstrap_tokens (token_hash, one_time_use, expires_at) \
         VALUES ($1, true, strftime('%Y-%m-%dT%H:%M:%SZ', strftime('%s','now') - 3600, 'unixepoch'))",
    )
    .bind(hash)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::Expired
    );
}

/// A one-time token consumed before migration 0090 has no recorded consumer
/// (the additive column is NULL). The store must report that absence rather
/// than inventing an attribution; enrollment maps it to
/// ENROLLMENT_TOKEN_INVALID because a NULL consumer cannot prove a different
/// presenter.
#[tokio::test]
async fn test_pre_migration_consumed_token_has_no_consumer() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BootstrapTokenRepository::new(pool.clone());

    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3"; // sha256("123")
                                                                                   // Shape of a row consumed under 0089 and carried through 0090's
                                                                                   // `ADD COLUMN` (used_at set, consumed_by_node_id NULL).
    sqlx::query(
        "INSERT INTO bootstrap_tokens (token_hash, one_time_use, used_at) \
         VALUES ($1, true, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(hash)
    .execute(&pool)
    .await
    .unwrap();

    assert_eq!(
        repo.validate_and_consume("123", "node-b").await.unwrap(),
        BootstrapTokenValidation::AlreadyUsed {
            consumed_by_node_id: None,
        }
    );
}

#[tokio::test]
async fn test_expired_bootstrap_token() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BootstrapTokenRepository::new(pool.clone());

    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3"; // sha256("123")
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use, expires_at) VALUES ($1, true, strftime('%Y-%m-%dT%H:%M:%SZ', strftime('%s','now') - 3600, 'unixepoch'))")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(
        repo.validate_and_consume("123", "node-a").await.unwrap(),
        BootstrapTokenValidation::Expired
    );
}

#[tokio::test]
async fn test_reusable_bootstrap_token() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BootstrapTokenRepository::new(pool.clone());

    let hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3"; // sha256("123")
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES ($1, false)")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(
        repo.validate_and_consume("123", "node-a").await.unwrap(),
        BootstrapTokenValidation::Valid
    );
    assert_eq!(
        repo.validate_and_consume("123", "node-b").await.unwrap(),
        BootstrapTokenValidation::Valid
    );
}

#[tokio::test]
async fn test_bootstrap_result_repeatable_upsert() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool);
    let node_id = NodeId::new("test-node-bootstrap").unwrap();

    // Ensure node exists
    repo.upsert_node(&NodeUpsertInput {
        node_id: node_id.clone(),
        hostname: "test-host".into(),
        display_name: "test-host".into(),
        certificate_serial: None,
        server_certificate_serial: None,
        agent_version: None,
        control_plane_version: None,
        agent_transport: None,
        agent_grpc_address: None,
        agent_grpc_port: None,
        agent_advertise_addr: None,
        enrolled_unix_ms: 0,
        last_seen_unix_ms: 0,
    })
    .await
    .unwrap();

    let input = NodeBootstrapResultInput {
        node_id: node_id.clone(),
        operation_id: Some("op-1".into()),
        success: true,
        error_message: None,
        details: None,
        started_unix_ms: Some(1000),
        completed_unix_ms: 2000,
    };

    // First write
    repo.upsert_bootstrap_result(&input, None)
        .await
        .expect("First write failed");

    // Second write (updates existing row via ON CONFLICT)
    repo.upsert_bootstrap_result(&input, None).await.expect(
        "Second write failed - should have succeeded with ON CONFLICT and updated_at now()",
    );
}

#[tokio::test]
async fn test_telemetry_no_fabrication() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool);
    let vm_id = ResourceId::new("non-existent-vm").unwrap();

    let input = VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(1),
        runtime_status: "running".into(),
        health_status: None,
        observed_power_state: None,
        memory_actual_bytes: None,
        node_id: None,
        cloud_hypervisor_pid: None,
        api_socket_path: None,
        last_error: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 1000,
    };

    let result = repo.upsert_vm(&input).await;

    // Should fail with NotFound, not create a skeleton row
    match result {
        Err(StoreError::NotFound { entity, id }) => {
            assert_eq!(entity, "vm");
            assert_eq!(id, vm_id.to_string());
        }
        other => panic!("Expected NotFound error, got {:?}", other),
    }
}

#[tokio::test]
async fn test_update_certificate_serial_missing_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool);
    let node_id = NodeId::new("non-existent-node").unwrap();

    let result = repo
        .update_certificate_serial(&node_id, "serial-123", None)
        .await;

    match result {
        Err(StoreError::NotFound { entity, id }) => {
            assert_eq!(entity, "node");
            assert_eq!(id, node_id.to_string());
        }
        other => panic!("Expected NotFound error for missing node, got {:?}", other),
    }
}

async fn seed_node_for_serial_test(repo: &NodeRepository, node_id: &NodeId, serial: Option<&str>) {
    repo.upsert_node(&NodeUpsertInput {
        node_id: node_id.clone(),
        hostname: "host".into(),
        display_name: node_id.to_string(),
        certificate_serial: serial.map(str::to_string),
        server_certificate_serial: None,
        agent_version: None,
        control_plane_version: None,
        agent_transport: None,
        agent_grpc_address: None,
        agent_grpc_port: None,
        agent_advertise_addr: None,
        enrolled_unix_ms: 1000,
        last_seen_unix_ms: 1000,
    })
    .await
    .expect("seed node");
}

#[tokio::test]
async fn test_get_certificate_serial_distinguishes_missing_node_from_null_serial() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-serial-null").unwrap();

    let missing = repo.get_certificate_serial(&node_id).await;
    assert!(
        matches!(missing, Err(StoreError::NotFound { .. })),
        "missing node must be NotFound, got {missing:?}"
    );

    seed_node_for_serial_test(&repo, &node_id, None).await;
    assert_eq!(
        repo.get_certificate_serial(&node_id).await.unwrap(),
        None,
        "an existing legacy row with NULL serial is Ok(None)"
    );

    seed_node_for_serial_test(&repo, &node_id, Some("serial-a")).await;
    assert_eq!(
        repo.get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("serial-a")
    );
}

#[tokio::test]
async fn test_rotate_certificate_serial_is_compare_and_swap() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-serial-cas").unwrap();
    seed_node_for_serial_test(&repo, &node_id, Some("serial-a")).await;

    assert!(
        !repo
            .rotate_certificate_serials(&node_id, "stale", "serial-b", None, None)
            .await
            .unwrap(),
        "stale expected serial must not update"
    );
    assert_eq!(
        repo.get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("serial-a")
    );

    assert!(
        repo.rotate_certificate_serials(&node_id, "serial-a", "serial-b", None, None)
            .await
            .unwrap(),
        "matching expected serial must update"
    );
    assert_eq!(
        repo.get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("serial-b")
    );
}

/// #706: an adopted rotation whose compare-and-swap loses the race must
/// commit neither the new serial nor the outbox row — the adapter then
/// records the failed request on the direct path. A later successful swap
/// commits both in one transaction.
#[tokio::test]
async fn test_rotate_certificate_serial_audit_is_atomic_with_the_compare_and_swap() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-serial-cas-audit").unwrap();
    seed_node_for_serial_test(&repo, &node_id, Some("serial-a")).await;

    let audit = AuditOutboxInsert {
        outbox_id: "ob-cas-audit".into(),
        audit_id: "audit-cas-audit".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-serial-cas-audit".into(),
            actor_username: "node-serial-cas-audit".into(),
            actor_role: "node".into(),
            action: "RotateNodeCertificate".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-serial-cas-audit".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };

    assert!(
        !repo
            .rotate_certificate_serials(&node_id, "stale", "serial-b", None, Some(&audit))
            .await
            .unwrap(),
        "a lost compare-and-swap reports false"
    );
    assert_eq!(
        repo.get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("serial-a"),
        "the rotation must be rolled back"
    );
    let outbox_count = |pool: StorePool| async move {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        count
    };
    assert_eq!(
        outbox_count(test_db.pool.clone()).await,
        0,
        "a lost compare-and-swap must not enqueue evidence"
    );

    assert!(
        repo.rotate_certificate_serials(&node_id, "serial-a", "serial-b", None, Some(&audit))
            .await
            .unwrap(),
        "a matching compare-and-swap commits"
    );
    assert_eq!(
        repo.get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("serial-b")
    );
    assert_eq!(
        outbox_count(test_db.pool.clone()).await,
        1,
        "the successful rotation commits its evidence"
    );
}

#[tokio::test]
async fn test_revoke_certificate_is_idempotent_and_preserves_first_record() {
    let test_db = TestDb::new().await;
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());

    let first = repo
        .revoke(&RevokeCertificateInput {
            certificate_serial: "serial-revoked",
            node_id: "node-a",
            reason: "host compromise",
            revoked_by: Some("admin"),
            revoked_at: Some("2026-01-01T00:00:00Z"),
            expires_at: Some("2027-01-01T00:00:00Z"),
        })
        .await
        .expect("first revocation");
    assert!(!first.already_revoked);
    assert_eq!(first.revocation.certificate_serial, "serial-revoked");
    assert_eq!(first.revocation.node_id, "node-a");
    assert_eq!(first.revocation.reason, "host compromise");
    assert_eq!(first.revocation.revoked_at, "2026-01-01T00:00:00Z");

    let second = repo
        .revoke(&RevokeCertificateInput {
            certificate_serial: "serial-revoked",
            node_id: "node-a",
            reason: "a later, different reason",
            revoked_by: Some("another-admin"),
            revoked_at: Some("2026-02-02T00:00:00Z"),
            expires_at: None,
        })
        .await
        .expect("repeat revocation is idempotent");
    assert!(second.already_revoked);
    assert_eq!(
        second.revocation.reason, "host compromise",
        "first revocation stays authoritative"
    );
    assert_eq!(second.revocation.revoked_by.as_deref(), Some("admin"));
    assert_eq!(second.revocation.revoked_at, "2026-01-01T00:00:00Z");

    assert_eq!(repo.list_all().await.unwrap().len(), 1);
    assert!(repo.is_revoked("serial-revoked").await.unwrap());
    assert!(!repo.is_revoked("serial-other").await.unwrap());
    assert_eq!(repo.list_for_node("node-a").await.unwrap().len(), 1);
}

#[tokio::test]
async fn test_revoke_certificate_rejects_serial_attributed_to_another_node() {
    let test_db = TestDb::new().await;
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());

    repo.revoke(&RevokeCertificateInput {
        certificate_serial: "serial-shared",
        node_id: "node-a",
        reason: "compromise",
        revoked_by: None,
        revoked_at: None,
        expires_at: None,
    })
    .await
    .unwrap();

    let result = repo
        .revoke(&RevokeCertificateInput {
            certificate_serial: "serial-shared",
            node_id: "node-b",
            reason: "typo",
            revoked_by: None,
            revoked_at: None,
            expires_at: None,
        })
        .await;
    assert!(
        matches!(result, Err(StoreError::Conflict { entity, .. }) if entity == "node_certificate_revocation"),
        "a serial cannot be silently re-attributed to another node: {result:?}"
    );
}

#[tokio::test]
async fn test_rotate_certificate_serial_refuses_revoked_serial() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let revocation_repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-serial-revoked").unwrap();
    seed_node_for_serial_test(&node_repo, &node_id, Some("serial-a")).await;

    revocation_repo
        .revoke(&RevokeCertificateInput {
            certificate_serial: "serial-a",
            node_id: node_id.as_str(),
            reason: "stolen",
            revoked_by: Some("admin"),
            revoked_at: None,
            expires_at: None,
        })
        .await
        .unwrap();

    assert!(
        !node_repo
            .rotate_certificate_serials(&node_id, "serial-a", "serial-b", None, None)
            .await
            .unwrap(),
        "a revoked serial must never be exchangeable for fresh key material"
    );
    assert_eq!(
        node_repo
            .get_certificate_serial(&node_id)
            .await
            .unwrap()
            .as_deref(),
        Some("serial-a"),
        "the revoked serial remains recorded so operators can see what was burned"
    );
}

// ---------------------------------------------------------------------------
// cluster-1.0 E01.3a: dual node certificate identities (ADR-029 §3)
// ---------------------------------------------------------------------------

fn dual_serial_upsert_input(
    node_id: &NodeId,
    client: Option<&str>,
    server: Option<&str>,
) -> NodeUpsertInput {
    NodeUpsertInput {
        node_id: node_id.clone(),
        hostname: "host".into(),
        display_name: node_id.to_string(),
        certificate_serial: client.map(str::to_string),
        server_certificate_serial: server.map(str::to_string),
        agent_version: None,
        control_plane_version: None,
        agent_transport: None,
        agent_grpc_address: None,
        agent_grpc_port: None,
        agent_advertise_addr: None,
        enrolled_unix_ms: 1_000,
        last_seen_unix_ms: 1_000,
    }
}

#[tokio::test]
async fn test_pre_existing_node_has_null_server_certificate_serial() {
    let test_db = TestDb::new().await;
    // A row written without the additive column keeps the legacy shape.
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name, certificate_serial) \
         VALUES ('node-legacy', 'host', 'host', '0a3f7b2c')",
    )
    .execute(&test_db.pool)
    .await
    .unwrap();

    let repo = NodeRepository::new(test_db.pool.clone());
    let serials = repo
        .get_certificate_serials(&NodeId::new("node-legacy").unwrap())
        .await
        .unwrap();
    assert_eq!(serials.node_id, "node-legacy");
    assert_eq!(serials.certificate_serial.as_deref(), Some("0a3f7b2c"));
    assert_eq!(
        serials.server_certificate_serial, None,
        "no node-server identity is invented for a pre-existing row"
    );
}

#[tokio::test]
async fn test_upsert_persists_both_serials_and_none_preserves_server() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-dual-upsert").unwrap();

    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-a"));
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("server-a")
    );

    // An inventory/re-enrollment upsert carries no server serial; it must not
    // wipe the identity the issuer already recorded.
    repo.upsert_node(&dual_serial_upsert_input(&node_id, Some("client-b"), None))
        .await
        .unwrap();
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-b"));
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("server-a"),
        "None preserves the previously issued node-server serial"
    );
}

#[tokio::test]
async fn test_rotate_certificate_serials_updates_both_identities() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-dual-rotate").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();

    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-b"));
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("server-b")
    );
    assert_eq!(
        serials.previous_certificate_serial.as_deref(),
        Some("client-a"),
        "a successful rotation records exactly one predecessor"
    );
    assert_eq!(
        serials.previous_server_certificate_serial.as_deref(),
        Some("server-a")
    );
    assert!(
        serials
            .previous_certificate_proof_expires_at
            .is_some_and(|expires| expires > time::OffsetDateTime::now_utc()),
        "the predecessor must carry an open recovery window"
    );
}

#[tokio::test]
async fn test_rotation_by_the_previous_serial_consumes_it_and_promotes_the_current() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-previous-proof").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();

    // First rotation: the response is "lost", so the agent keeps client-a.
    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-mid", Some("server-mid"), None)
        .await
        .unwrap());
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(
        serials.previous_certificate_serial.as_deref(),
        Some("client-a")
    );

    // Retry proves possession with the predecessor; the CAS still runs
    // against the current one. The predecessor is consumed and the displaced
    // current serial becomes the single predecessor.
    assert!(repo
        .rotate_certificate_serials_with_proof(
            &node_id,
            "client-mid",
            "client-a",
            "client-new",
            Some("server-new"),
            None,
        )
        .await
        .unwrap());
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-new"));
    assert_eq!(
        serials.previous_certificate_serial.as_deref(),
        Some("client-mid"),
        "the predecessor is consumed; the displaced current is promoted"
    );
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("server-new")
    );
    assert_eq!(
        serials.previous_server_certificate_serial.as_deref(),
        Some("server-mid"),
        "server history is also exactly one predecessor"
    );
    assert!(
        serials
            .previous_certificate_proof_expires_at
            .is_some_and(|expires| expires > time::OffsetDateTime::now_utc()),
        "the promoted predecessor gets its own open recovery window"
    );

    // Replaying the consumed superseded serial cannot mint again.
    assert!(
        !repo
            .rotate_certificate_serials_with_proof(
                &node_id,
                "client-new",
                "client-a",
                "client-replayed",
                Some("server-replayed"),
                None,
            )
            .await
            .unwrap(),
        "a consumed predecessor must not be reusable authority"
    );
    assert_eq!(
        repo.get_certificate_serials(&node_id)
            .await
            .unwrap()
            .certificate_serial
            .as_deref(),
        Some("client-new")
    );
}

#[tokio::test]
async fn test_rotation_refuses_a_previous_serial_after_the_recovery_window() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-previous-expired").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-mid", Some("server-mid"), None)
        .await
        .unwrap());
    // Simulate a predecessor recorded long ago (or before this migration).
    sqlx::query("UPDATE nodes SET previous_certificate_proof_expires_at = ? WHERE node_id = ?")
        .bind("2020-01-01T00:00:00Z")
        .bind(node_id.as_str())
        .execute(&test_db.pool)
        .await
        .unwrap();

    assert!(
        !repo
            .rotate_certificate_serials_with_proof(
                &node_id,
                "client-mid",
                "client-a",
                "client-new",
                Some("server-new"),
                None,
            )
            .await
            .unwrap(),
        "an expired predecessor must not be exchangeable for a fresh certificate"
    );
    assert_eq!(
        repo.get_certificate_serials(&node_id)
            .await
            .unwrap()
            .certificate_serial
            .as_deref(),
        Some("client-mid")
    );
}

#[tokio::test]
async fn test_rotation_refuses_a_previous_serial_without_a_window() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-previous-nowindow").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-mid", Some("server-mid"), None)
        .await
        .unwrap());
    // A predecessor row written before 0079 has no recorded window.
    sqlx::query("UPDATE nodes SET previous_certificate_proof_expires_at = NULL WHERE node_id = ?")
        .bind(node_id.as_str())
        .execute(&test_db.pool)
        .await
        .unwrap();

    assert!(
        !repo
            .rotate_certificate_serials_with_proof(
                &node_id,
                "client-mid",
                "client-a",
                "client-new",
                Some("server-new"),
                None,
            )
            .await
            .unwrap(),
        "a predecessor without a recorded window fails closed"
    );
}

#[tokio::test]
async fn test_rotation_rejects_a_previous_serial_that_is_not_the_predecessor() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-previous-stale").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    assert!(!repo
        .rotate_certificate_serials_with_proof(
            &node_id,
            "client-a",
            "client-unrelated",
            "client-b",
            Some("server-b"),
            None,
        )
        .await
        .unwrap());
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-a"));
}

#[tokio::test]
async fn test_rotation_refuses_a_revoked_previous_serial() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-revoked-previous").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());
    sqlx::query(
        "INSERT INTO node_certificate_revocations \
         (certificate_serial, node_id, reason, revoked_at) \
         VALUES ('client-a', 'node-revoked-previous', 'compromised', '2026-01-01T00:00:00Z')",
    )
    .execute(&test_db.pool)
    .await
    .unwrap();

    assert!(
        !repo
            .rotate_certificate_serials_with_proof(
                &node_id,
                "client-b",
                "client-a",
                "client-c",
                Some("server-c"),
                None,
            )
            .await
            .unwrap(),
        "a revoked previous serial must never be exchanged for a fresh certificate"
    );
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-b"));
}

#[tokio::test]
async fn test_re_enrollment_clears_the_previous_serial_fallback() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-reenroll-previous").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());
    assert_eq!(
        repo.get_certificate_serials(&node_id)
            .await
            .unwrap()
            .previous_certificate_serial
            .as_deref(),
        Some("client-a")
    );

    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-reenrolled"),
        Some("server-reenrolled"),
    ))
    .await
    .unwrap();
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(
        serials.certificate_serial.as_deref(),
        Some("client-reenrolled")
    );
    assert_eq!(
        serials.previous_certificate_serial, None,
        "an identity from an older enrollment must never satisfy rotation proof"
    );
    assert_eq!(serials.previous_server_certificate_serial, None);
    assert_eq!(
        serials.previous_certificate_proof_expires_at, None,
        "re-enrollment also clears the predecessor recovery window"
    );
}

#[tokio::test]
async fn test_stale_rotation_leaves_both_serials_unchanged() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-dual-stale").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();

    assert!(
        !repo
            .rotate_certificate_serials(
                &node_id,
                "client-stale",
                "client-b",
                Some("server-b"),
                None
            )
            .await
            .unwrap(),
        "a stale expected client serial must lose the compare-and-swap"
    );
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-a"));
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("server-a")
    );
}

#[tokio::test]
async fn test_rotation_bumps_agent_endpoint_generation_for_pool_fencing() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-rotate-generation").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    let before = repo
        .get_node_transport(&node_id)
        .await
        .unwrap()
        .agent_endpoint_generation;

    assert!(repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    let after = repo.get_node_transport(&node_id).await.unwrap();
    let serials = repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(
        after.agent_endpoint_generation,
        before + 1,
        "an applied rotation must advance the endpoint generation by exactly one"
    );
    assert_eq!(serials.certificate_serial.as_deref(), Some("client-b"));
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("server-b")
    );
    // `resolve_node_endpoint` reads this row's `agent_endpoint_generation` as
    // the client-pool key, so the next dispatch necessarily resolves the
    // post-rotation key rather than reusing the old channel.
    assert_ne!(after.agent_endpoint_generation, before);
}

#[tokio::test]
async fn test_stale_rotation_does_not_bump_agent_endpoint_generation() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-stale-generation").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    let before = repo
        .get_node_transport(&node_id)
        .await
        .unwrap()
        .agent_endpoint_generation;

    assert!(!repo
        .rotate_certificate_serials(&node_id, "client-stale", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    let after = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(
        after.agent_endpoint_generation, before,
        "a failed compare-and-swap must not consume a generation"
    );
}

#[tokio::test]
async fn test_tombstoned_node_cannot_rotate_serials() {
    let test_db = TestDb::new().await;
    let repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-dual-tombstoned").unwrap();
    repo.upsert_node(&dual_serial_upsert_input(
        &node_id,
        Some("client-a"),
        Some("server-a"),
    ))
    .await
    .unwrap();
    sqlx::query(
        "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'node-dual-tombstoned'",
    )
    .execute(&test_db.pool)
    .await
    .unwrap();

    assert!(!repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());
    let row: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT certificate_serial, server_certificate_serial FROM nodes \
         WHERE node_id = 'node-dual-tombstoned'",
    )
    .fetch_one(&test_db.pool)
    .await
    .unwrap();
    assert_eq!(row.0.as_deref(), Some("client-a"));
    assert_eq!(row.1.as_deref(), Some("server-a"));
    assert!(
        matches!(
            repo.get_certificate_serials(&node_id).await,
            Err(StoreError::NotFound { entity: "node", .. })
        ),
        "a tombstoned node has no live certificate identities"
    );
}

#[tokio::test]
async fn test_revoke_node_identities_revokes_both_and_is_idempotent() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-dual-revoke").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();

    let first = repo
        .revoke_node_identities(
            node_id.as_str(),
            "host compromise",
            Some("admin"),
            Some("2026-01-01T00:00:00Z"),
            None,
        )
        .await
        .expect("dual revocation");
    assert_eq!(first.node_id, "node-dual-revoke");
    assert_eq!(first.newly_revoked, vec!["client-a", "server-a"]);
    assert!(first.already_revoked.is_empty());
    assert!(repo.is_revoked("client-a").await.unwrap());
    assert!(repo.is_revoked("server-a").await.unwrap());
    assert_eq!(repo.list_for_node(node_id.as_str()).await.unwrap().len(), 2);

    let second = repo
        .revoke_node_identities(node_id.as_str(), "again", None, None, None)
        .await
        .unwrap();
    assert!(second.newly_revoked.is_empty());
    assert_eq!(second.already_revoked, vec!["client-a", "server-a"]);
    let rows = repo.list_for_node(node_id.as_str()).await.unwrap();
    assert_eq!(rows.len(), 2, "idempotent revoke inserts no duplicates");
    assert!(rows.iter().all(|row| row.reason == "host compromise"));
}

#[tokio::test]
async fn test_revoke_node_identities_includes_the_bounded_previous_serials() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-previous-revoke").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    // A previous serial is accepted as rotation proof, so containment must
    // denylist it too: a stolen predecessor could otherwise rotate to a fresh,
    // unrevoked identity.
    let revoked = repo
        .revoke_node_identities(node_id.as_str(), "host compromise", None, None, None)
        .await
        .expect("dual plus predecessor revocation");
    assert_eq!(
        revoked.newly_revoked,
        vec!["client-b", "server-b", "client-a", "server-a"]
    );
    assert!(repo.is_revoked("client-a").await.unwrap());
    assert!(repo.is_revoked("server-a").await.unwrap());
}

#[tokio::test]
async fn test_revoke_node_identities_skips_null_server_serial() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-client-only-revoke").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(&node_id, Some("client-a"), None))
        .await
        .unwrap();

    let outcome = repo
        .revoke_node_identities(node_id.as_str(), "stolen", None, None, None)
        .await
        .unwrap();
    assert_eq!(outcome.newly_revoked, vec!["client-a"]);
    assert!(outcome.already_revoked.is_empty());
    assert_eq!(repo.list_for_node(node_id.as_str()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn test_revoke_node_identities_not_found_for_missing_node_and_remediates_a_tombstone() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());

    assert!(matches!(
        repo.revoke_node_identities("node-never-existed", "stolen", None, None, None)
            .await,
        Err(StoreError::NotFound { entity: "node", .. })
    ));

    let node_id = NodeId::new("node-tombstoned-revoke").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' \
         WHERE node_id = 'node-tombstoned-revoke'",
    )
    .execute(&test_db.pool)
    .await
    .unwrap();

    // A removal recorded before whole-lineage revocation existed must still be
    // repairable: the tombstone keeps the serials and issuance history, so
    // comprehensive revocation applies to it too.
    let outcome = repo
        .revoke_node_identities(node_id.as_str(), "stolen", None, None, None)
        .await
        .expect("tombstoned nodes must be remediable");
    assert_eq!(outcome.targeted_serials, vec!["client-a", "server-a"]);
    assert!(repo.is_revoked("client-a").await.unwrap());
    assert!(repo.is_revoked("server-a").await.unwrap());
}

#[tokio::test]
async fn test_enrollment_and_rotations_record_every_issued_serial() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-issued-history").unwrap();

    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-b", "client-c", Some("server-c"), None)
        .await
        .unwrap());

    let history = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap();
    let serials: Vec<&str> = history.iter().map(|row| row.serial.as_str()).collect();
    assert_eq!(
        serials,
        vec!["client-a", "server-a", "client-b", "server-b", "client-c", "server-c"],
        "enrollment plus each successful rotation must add one row per issued serial"
    );
    assert!(history[..2]
        .iter()
        .all(|row| row.kind == "client" || row.kind == "server"));
    assert_eq!(
        history
            .iter()
            .filter(|row| row.kind == "client")
            .map(|row| row.serial.as_str())
            .collect::<Vec<_>>(),
        vec!["client-a", "client-b", "client-c"]
    );
    assert_eq!(
        history
            .iter()
            .filter(|row| row.kind == "server")
            .map(|row| row.serial.as_str())
            .collect::<Vec<_>>(),
        vec!["server-a", "server-b", "server-c"]
    );
}

#[tokio::test]
async fn test_default_revocation_denies_every_historical_generation_once() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-history-revoke").unwrap();

    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();
    for (expected, new_client, new_server) in [
        ("client-a", "client-b", "server-b"),
        ("client-b", "client-c", "server-c"),
    ] {
        assert!(node_repo
            .rotate_certificate_serials(&node_id, expected, new_client, Some(new_server), None)
            .await
            .unwrap());
    }

    let first = repo
        .revoke_node_identities(node_id.as_str(), "host compromise", None, None, None)
        .await
        .expect("contain every generation");
    let expected = vec![
        "client-c", "server-c", "client-b", "server-b", "client-a", "server-a",
    ];
    assert_eq!(
        first.targeted_serials, expected,
        "current, predecessor, then issuance history, deduplicated"
    );
    assert_eq!(first.newly_revoked, expected);
    assert!(first.already_revoked.is_empty());
    for serial in &expected {
        assert!(
            repo.is_revoked(serial).await.unwrap(),
            "{serial} must be denied"
        );
    }
    assert_eq!(
        repo.list_for_node(node_id.as_str()).await.unwrap().len(),
        expected.len(),
        "one denylist row per distinct issued serial"
    );
    assert_eq!(
        node_repo
            .list_issued_certificate_serials(&node_id)
            .await
            .unwrap()
            .len(),
        expected.len(),
        "revocation must not mutate the issuance history"
    );

    let second = repo
        .revoke_node_identities(node_id.as_str(), "again", None, None, None)
        .await
        .unwrap();
    assert!(second.newly_revoked.is_empty());
    assert_eq!(second.already_revoked, expected);
    assert_eq!(second.targeted_serials, expected);
    assert_eq!(
        repo.list_for_node(node_id.as_str()).await.unwrap().len(),
        expected.len(),
        "a retry must not duplicate denylist rows"
    );
}

#[tokio::test]
async fn test_explicit_revocation_denies_only_the_named_serial() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-explicit-history").unwrap();

    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    repo.revoke(&RevokeCertificateInput {
        certificate_serial: "client-a",
        node_id: node_id.as_str(),
        reason: "retire stale leaf",
        revoked_by: Some("admin"),
        revoked_at: None,
        expires_at: None,
    })
    .await
    .expect("explicit revocation");

    assert!(repo.is_revoked("client-a").await.unwrap());
    for other in ["client-b", "server-a", "server-b"] {
        assert!(
            !repo.is_revoked(other).await.unwrap(),
            "explicit serial revocation must not deny {other}"
        );
    }
}

#[tokio::test]
async fn test_re_enrollment_preserves_the_previous_identity_history() {
    let test_db = TestDb::new().await;
    let node_repo = NodeRepository::new(test_db.pool.clone());
    let repo = CertificateRevocationRepository::new(test_db.pool.clone());
    let node_id = NodeId::new("node-reenroll-history").unwrap();

    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();
    assert!(node_repo
        .rotate_certificate_serials(&node_id, "client-a", "client-b", Some("server-b"), None)
        .await
        .unwrap());

    // Re-enrollment starts a new lineage and clears the predecessor columns,
    // but the serials issued to the old lineage remain containment targets.
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-c"),
            Some("server-c"),
        ))
        .await
        .unwrap();
    let current = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(current.certificate_serial.as_deref(), Some("client-c"));
    assert_eq!(
        current.server_certificate_serial.as_deref(),
        Some("server-c")
    );
    assert_eq!(current.previous_certificate_serial, None);
    assert_eq!(current.previous_server_certificate_serial, None);

    let history = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap();
    assert_eq!(
        history
            .iter()
            .map(|row| row.serial.as_str())
            .collect::<Vec<_>>(),
        vec!["client-a", "server-a", "client-b", "server-b", "client-c", "server-c"],
        "re-enrollment must not delete the old lineage's history"
    );

    let revoked = repo
        .revoke_node_identities(node_id.as_str(), "host compromise", None, None, None)
        .await
        .unwrap();
    assert_eq!(
        revoked.newly_revoked,
        vec!["client-c", "server-c", "client-a", "server-a", "client-b", "server-b"]
    );
    assert!(repo.is_revoked("client-a").await.unwrap());
    assert!(repo.is_revoked("server-a").await.unwrap());
    assert!(repo.is_revoked("client-b").await.unwrap());
    assert!(repo.is_revoked("server-b").await.unwrap());
}

#[tokio::test]
async fn test_migration_backfills_current_and_previous_serials_for_containment() {
    use sqlx::sqlite::SqlitePoolOptions;

    // Build the pre-0078 schema, insert a node that predates the history
    // table, then apply the real migration so its backfill runs.
    let dir = tempfile::tempdir().expect("tempdir");
    let source = crate::migrations_path(None);
    for entry in std::fs::read_dir(source.as_ref()).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".sql") && name.as_ref() < "0078" {
            std::fs::copy(entry.path(), dir.path().join(name.as_ref()))
                .expect("copy pre-0078 migration");
        }
    }

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory pool");
    sqlx::migrate::Migrator::new(dir.path())
        .await
        .expect("pre-0078 migrator")
        .run(&pool)
        .await
        .expect("apply pre-0078 migrations");

    sqlx::query(
        "INSERT INTO nodes (
             node_id, hostname, display_name,
             certificate_serial, server_certificate_serial,
             previous_certificate_serial, previous_server_certificate_serial
         ) VALUES ('node-prefix', 'host', 'node-prefix',
                   'client-new', 'server-new', 'client-old', 'server-old')",
    )
    .execute(&pool)
    .await
    .expect("insert pre-migration node");

    crate::migrator(None)
        .await
        .expect("full migrator")
        .run(&pool)
        .await
        .expect("apply 0078");
    // Re-running migrations is a no-op and the backfill must stay idempotent.
    crate::migrator(None)
        .await
        .expect("full migrator")
        .run(&pool)
        .await
        .expect("repeat migration run");

    let node_repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-prefix").unwrap();
    let history = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap();
    assert_eq!(
        history
            .iter()
            .map(|row| (row.serial.as_str(), row.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("client-new", "client"),
            ("server-new", "server"),
            ("client-old", "client"),
            ("server-old", "server"),
        ],
        "current and previous identities must be backfilled exactly once"
    );

    let repo = CertificateRevocationRepository::new(pool);
    let revoked = repo
        .revoke_node_identities("node-prefix", "upgraded host compromised", None, None, None)
        .await
        .expect("default revocation after upgrade");
    assert_eq!(
        revoked.newly_revoked,
        vec!["client-new", "server-new", "client-old", "server-old"]
    );
    for serial in ["client-new", "server-new", "client-old", "server-old"] {
        assert!(repo.is_revoked(serial).await.unwrap());
    }
}

#[tokio::test]
async fn test_telemetry_missing_parent_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-missing-node").unwrap();
    let node_id = NodeId::new("non-existent-parent-node").unwrap();

    // Ensure VM exists (or try to create it, but wait, if VM has a node_id FK we can test that)
    // Actually, vms(node_id) REFERENCES nodes(node_id).
    // But vm_observed_state(node_id) ALSO REFERENCES nodes(node_id).

    // First, create the VM record properly (without a node)
    let _node_repo = NodeRepository::new(pool.clone());
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(vm_id.as_str())
        .bind("test-vm")
        .execute(&pool)
        .await
        .unwrap();

    let input = VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(1),
        runtime_status: "running".into(),
        health_status: None,
        observed_power_state: None,
        memory_actual_bytes: None,
        node_id: Some(node_id.clone()), // NON-EXISTENT
        cloud_hypervisor_pid: None,
        api_socket_path: None,
        last_error: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 1000,
    };

    let result = repo.upsert_vm(&input).await;

    match result {
        Err(StoreError::NotFound { entity, id }) => {
            assert_eq!(entity, "node");
            assert_eq!(id, node_id.to_string());
        }
        other => panic!("Expected NotFound(node) error, got {:?}", other),
    }
}

/// Lab regression: a VM state report can still carry a `node_id` after the
/// control plane's `vms` row was removed (e.g. a restored/rolled-back CP DB).
/// The FK violation is the missing *vm*, not the present node — the old
/// `node_id.is_some()` heuristic mislabeled it as `node not found`.
#[tokio::test]
async fn missing_vm_row_is_reported_as_vm_not_found() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let node_id = NodeId::new("node-present").unwrap();
    let vm_id = ResourceId::new("vm-removed").unwrap();

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name, certificate_serial) \
         VALUES ($1, 'host', 'host', NULL)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let input = VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(1),
        runtime_status: "running".into(),
        health_status: None,
        observed_power_state: None,
        memory_actual_bytes: None,
        node_id: Some(node_id.clone()), // PRESENT node, MISSING vm
        cloud_hypervisor_pid: None,
        api_socket_path: None,
        last_error: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 1000,
    };

    match repo.upsert_vm(&input).await {
        Err(StoreError::NotFound { entity, id }) => {
            assert_eq!(entity, "vm");
            assert_eq!(id, vm_id.to_string());
        }
        other => panic!("Expected NotFound(vm) error, got {:?}", other),
    }
}

#[tokio::test]
async fn test_telemetry_missing_attached_vm() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let volume_id = ResourceId::new("vol-missing-vm").unwrap();
    let vm_id = ResourceId::new("vm-not-attached").unwrap();

    // Ensure Volume exists
    sqlx::query("INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
        .bind(volume_id.as_str())
        .bind("test-vol")
        .bind(1024 * 1024 * 1024i64)
        .execute(&pool)
        .await
        .unwrap();

    let input = VolumeObservedStateInput {
        volume_id: volume_id.clone(),
        observed_generation: Generation::new(1),
        runtime_status: "available".into(),
        health_status: None,
        attached_vm_id: Some(vm_id.clone()), // NON-EXISTENT
        device_path: None,
        export_path: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 1000,
        reporting_node_id: None,
    };

    let result = repo.upsert_volume(&input).await;

    match result {
        Err(StoreError::NotFound { entity, id }) => {
            assert_eq!(entity, "vm");
            assert_eq!(id, vm_id.to_string());
        }
        other => panic!(
            "Expected NotFound(vm) error for attached-vm, got {:?}",
            other
        ),
    }
}

#[tokio::test]
async fn test_upsert_volume_rejects_stale_lower_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let volume_id = ResourceId::new("vol-gen-stale").unwrap();

    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
         VALUES ($1, 'vol', 1024)",
    )
    .bind(volume_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    repo.upsert_volume(&VolumeObservedStateInput {
        volume_id: volume_id.clone(),
        observed_generation: Generation::new(5),
        runtime_status: "Attached".into(),
        health_status: Some("healthy".into()),
        attached_vm_id: None,
        device_path: None,
        export_path: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 1_000,
        reporting_node_id: None,
    })
    .await
    .unwrap();

    // #876: a report already in flight when a delete converges the volume
    // must not rewind the observed generation. The agent forgets the volume
    // after cleanup, so a rewind would be permanent drift.
    repo.upsert_volume(&VolumeObservedStateInput {
        volume_id: volume_id.clone(),
        observed_generation: Generation::new(3),
        runtime_status: "Attached".into(),
        health_status: Some("degraded".into()),
        attached_vm_id: None,
        device_path: None,
        export_path: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 2_000,
        reporting_node_id: None,
    })
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status, health_status \
         FROM volume_observed_state WHERE volume_id = $1",
    )
    .bind(volume_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    let generation: i64 = sqlx::Row::get(&row, "observed_generation");
    let runtime: String = sqlx::Row::get(&row, "runtime_status");
    let health: Option<String> = sqlx::Row::get(&row, "health_status");
    assert_eq!(generation, 5, "a stale lower generation must be ignored");
    assert_eq!(runtime, "Attached");
    assert_eq!(health.as_deref(), Some("healthy"));
}

/// Seed a volume plus the `Succeeded` `DeleteVolume` operation that makes
/// `live_volumes` hide it (#887).
async fn seed_succeeded_volume_delete(pool: &sqlx::SqlitePool, volume_id: &str) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
         VALUES ($1, 'vol', 1024)",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, desired_generation,
            requested_at, created_at, updated_at)
           VALUES ($1, $1, 'volume', $2,
                   'DeleteVolume', 'Succeeded', 'tester', 9,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .bind(format!("op-delete-{volume_id}"))
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn test_upsert_volume_does_not_resurrect_a_succeeded_delete_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let volume_id = ResourceId::new("vol-delete-tombstone").unwrap();
    seed_succeeded_volume_delete(&pool, volume_id.as_str()).await;

    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, health_status) \
         VALUES ($1, 9, 'Deleted', NULL)",
    )
    .bind(volume_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    // A report captured before the delete (a newer generation, even) must
    // not resurrect a `Running`/`Available` row for the tombstone.
    repo.upsert_volume(&VolumeObservedStateInput {
        volume_id: volume_id.clone(),
        observed_generation: Generation::new(10),
        runtime_status: "Available".into(),
        health_status: Some("unknown".into()),
        attached_vm_id: None,
        device_path: None,
        export_path: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 2_000,
        reporting_node_id: None,
    })
    .await
    .unwrap();

    let (runtime, generation): (String, i64) = sqlx::query_as(
        "SELECT runtime_status, observed_generation \
         FROM volume_observed_state WHERE volume_id = $1",
    )
    .bind(volume_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 9);
    assert_eq!(runtime, "Deleted");
}

#[tokio::test]
async fn test_upsert_volume_does_not_create_a_row_for_a_succeeded_delete_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let volume_id = ResourceId::new("vol-delete-no-row").unwrap();
    seed_succeeded_volume_delete(&pool, volume_id.as_str()).await;

    repo.upsert_volume(&VolumeObservedStateInput {
        volume_id: volume_id.clone(),
        observed_generation: Generation::new(9),
        runtime_status: "Available".into(),
        health_status: Some("unknown".into()),
        attached_vm_id: None,
        device_path: None,
        export_path: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 2_000,
        reporting_node_id: None,
    })
    .await
    .unwrap();

    let row: Option<(String, i64)> = sqlx::query_as(
        "SELECT runtime_status, observed_generation \
         FROM volume_observed_state WHERE volume_id = $1",
    )
    .bind(volume_id.as_str())
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(
        row.is_none(),
        "a late report must not recreate observed state for a deleted volume"
    );
}

#[tokio::test]
async fn test_upsert_volume_equal_generation_refreshes_status() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let volume_id = ResourceId::new("vol-gen-equal").unwrap();

    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
         VALUES ($1, 'vol', 1024)",
    )
    .bind(volume_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    for (runtime, health) in [("Attached", "unknown"), ("Available", "unknown")] {
        repo.upsert_volume(&VolumeObservedStateInput {
            volume_id: volume_id.clone(),
            observed_generation: Generation::new(5),
            runtime_status: runtime.into(),
            health_status: Some(health.into()),
            attached_vm_id: None,
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: 1_000,
            reporting_node_id: None,
        })
        .await
        .unwrap();
    }

    let runtime: String =
        sqlx::query_scalar("SELECT runtime_status FROM volume_observed_state WHERE volume_id = $1")
            .bind(volume_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        runtime, "Available",
        "an equal-generation report still refreshes the runtime status"
    );
}

#[tokio::test]
async fn test_upsert_vm_rejects_stale_lower_generation() {
    // #876 review: VM observed generations are monotonic, mirroring volumes.
    // Operations on one VM dispatch concurrently, so a newer intent can
    // report generation 9 before an older one reports 8. The stale report
    // must not rewind the row (the agent would keep echoing it forever).
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-observed-monotonic").unwrap();

    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, 'vm')")
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status) VALUES ($1, 9, 'Running')",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    repo.upsert_vm(&VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(8),
        runtime_status: "Stopped".into(),
        health_status: None,
        observed_power_state: None,
        memory_actual_bytes: None,
        node_id: None,
        cloud_hypervisor_pid: None,
        api_socket_path: None,
        last_error: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 2_000,
    })
    .await
    .unwrap();

    let (runtime, generation): (String, i64) = sqlx::query_as(
        "SELECT runtime_status, observed_generation \
         FROM vm_observed_state WHERE vm_id = $1",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 9, "a lower generation must not rewind the row");
    assert_eq!(runtime, "Running", "the stale status must not be applied");
}

#[tokio::test]
async fn test_upsert_vm_equal_generation_still_refreshes_status() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-observed-equal").unwrap();

    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, 'vm')")
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status) VALUES ($1, 9, 'Starting')",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    repo.upsert_vm(&VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(9),
        runtime_status: "Running".into(),
        health_status: Some("unknown".into()),
        observed_power_state: None,
        memory_actual_bytes: None,
        node_id: None,
        cloud_hypervisor_pid: None,
        api_socket_path: None,
        last_error: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 2_000,
    })
    .await
    .unwrap();

    let runtime: String =
        sqlx::query_scalar("SELECT runtime_status FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        runtime, "Running",
        "an equal-generation report still refreshes the runtime status"
    );
}

#[tokio::test]
async fn test_upsert_vm_observed_power_state_roundtrips_and_clears_absent_observation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-observed-power").unwrap();

    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, 'vm')")
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    let input = |generation: u64, runtime: &str, observed: Option<&str>| VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(generation),
        runtime_status: runtime.into(),
        health_status: Some("Unknown".into()),
        observed_power_state: observed.map(str::to_string),
        memory_actual_bytes: None,
        node_id: None,
        cloud_hypervisor_pid: None,
        api_socket_path: None,
        last_error: None,
        last_transition_unix_ms: None,
        observed_unix_ms: 2_000,
    };

    repo.upsert_vm(&input(2, "Running", Some("Running")))
        .await
        .unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT observed_power_state FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored.as_deref(),
        Some("Running"),
        "an explicit observation is stored separately from desired runtime_status/health"
    );

    repo.upsert_vm(&input(1, "Stopped", Some("Stopped")))
        .await
        .unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT observed_power_state FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored.as_deref(),
        Some("Running"),
        "a stale generation must not rewind explicit observed power"
    );

    repo.upsert_vm(&input(3, "Running", None)).await.unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT observed_power_state FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored.as_deref(),
        None,
        "a newer report without an observation clears stale observed power (fail closed)"
    );

    repo.upsert_vm(&input(4, "Stopped", Some("Stopped")))
        .await
        .unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT observed_power_state FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored.as_deref(),
        Some("Stopped"),
        "an explicit stopped observation still updates the value"
    );

    repo.upsert_vm(&input(5, "Running", None)).await.unwrap();
    let stored: Option<String> =
        sqlx::query_scalar("SELECT observed_power_state FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored.as_deref(),
        None,
        "a later absent observation clears the explicit stopped value"
    );
}

#[tokio::test]
async fn test_converge_migrated_vm_observed_state_moves_node_and_fences_stale_source() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-migrate-converge").unwrap();
    let source_node = NodeId::new("node-a").unwrap();
    let destination_node = NodeId::new("node-b").unwrap();

    for node in [&source_node, &destination_node] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')",
        )
        .bind(node.as_str())
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name, placement_generation) \
         VALUES ($1, 'node-a', 'vm', 7)",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id) \
         VALUES ($1, 7, 'Active', 'Running', 'node-b')",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, health_status, node_id, \
          cloud_hypervisor_pid, api_socket_path, last_transition_at, last_error, \
          observed_power_state, memory_actual_bytes) \
         VALUES ($1, 7, 'Running', 'Unknown', 'node-a', 4242, '/run/source.sock', \
                 '2026-01-01T00:00:00Z', 'stale source error', 'Running', 4096)",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    assert!(
        ObservedStateRepository::converge_migrated_vm_observed_state_on(
            &mut conn,
            vm_id.as_str(),
            destination_node.as_str(),
            Generation::new(8),
            Generation::new(7),
        )
        .await
        .unwrap(),
        "completion convergence must write the destination observation"
    );
    drop(conn);

    type ConvergedObservedRow = (
        i64,
        String,
        Option<String>,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    let converged: ConvergedObservedRow = sqlx::query_as(
        "SELECT observed_generation, runtime_status, health_status, node_id, \
                cloud_hypervisor_pid, api_socket_path, last_transition_at, last_error, \
                observed_power_state, memory_actual_bytes \
         FROM vm_observed_state WHERE vm_id = $1",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        converged,
        (
            8,
            "Running".into(),
            None,
            "node-b".into(),
            None,
            None,
            None,
            None,
            Some("Running".into()),
            None,
        ),
        "the converged row must name the destination at the new placement generation \
         and drop source-node runtime details"
    );

    // A stale source telemetry report at the old placement generation arriving
    // after completion must be fenced by the monotonic observed-generation guard.
    repo.upsert_vm(&VmObservedStateInput {
        vm_id: vm_id.clone(),
        observed_generation: Generation::new(7),
        runtime_status: "Running".into(),
        health_status: Some("healthy".into()),
        observed_power_state: Some("Running".into()),
        memory_actual_bytes: Some(2048),
        node_id: Some(source_node),
        cloud_hypervisor_pid: Some(9999),
        api_socket_path: Some("/run/source.sock".into()),
        last_error: Some("stale source error".into()),
        last_transition_unix_ms: Some(1_000),
        observed_unix_ms: 2_000,
    })
    .await
    .unwrap();
    let (generation, node_id): (i64, String) = sqlx::query_as(
        "SELECT observed_generation, node_id FROM vm_observed_state WHERE vm_id = $1",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((generation, node_id), (8, "node-b".into()));

    // A newer observation already present is never rewound by convergence.
    sqlx::query("UPDATE vm_observed_state SET observed_generation = 9 WHERE vm_id = $1")
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !ObservedStateRepository::converge_migrated_vm_observed_state_on(
            &mut conn,
            vm_id.as_str(),
            destination_node.as_str(),
            Generation::new(8),
            Generation::new(7),
        )
        .await
        .unwrap(),
        "a newer observed generation must not be rewound"
    );
    drop(conn);
    let generation: i64 =
        sqlx::query_scalar("SELECT observed_generation FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(generation, 9);
}

#[tokio::test]
async fn test_converge_migrated_vm_observed_state_respects_desired_lifecycle_and_tombstone() {
    for (case, desired_power, desired_status, newer_op) in [
        ("desired-stopped", "Stopped", None, None),
        ("desired-deleting", "Running", Some("Deleting"), None),
        (
            "newer-stop",
            "Running",
            None,
            Some(("StopVm", "Accepted", 8_i64)),
        ),
    ] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let vm_id = ResourceId::new(format!("vm-mig-guard-{case}")).unwrap();
        let destination_node = NodeId::new("node-b").unwrap();
        for node in ["node-a", "node-b"] {
            sqlx::query(
                "INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')",
            )
            .bind(node)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name, placement_generation) \
             VALUES ($1, 'node-a', 'vm', 7)",
        )
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_status, desired_power_state, target_node_id) \
             VALUES ($1, 7, ?, ?, 'node-b')",
        )
        .bind(vm_id.as_str())
        .bind(desired_status)
        .bind(desired_power)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state \
             (vm_id, observed_generation, runtime_status, node_id) \
             VALUES ($1, 7, 'Running', 'node-a')",
        )
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
        if let Some((operation_type, status, generation)) = newer_op {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, \
                  operation_type, status, desired_generation) \
                 VALUES (?, ?, 'vm', ?, ?, ?, ?)",
            )
            .bind(format!("op-{case}"))
            .bind(format!("idem-{case}"))
            .bind(vm_id.as_str())
            .bind(operation_type)
            .bind(status)
            .bind(generation)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut conn = pool.acquire().await.unwrap();
        assert!(
            !ObservedStateRepository::converge_migrated_vm_observed_state_on(
                &mut conn,
                vm_id.as_str(),
                destination_node.as_str(),
                Generation::new(8),
                Generation::new(7),
            )
            .await
            .unwrap(),
            "{case}: convergence must be a guarded no-op"
        );
        drop(conn);
        let (generation, node_id): (i64, String) = sqlx::query_as(
            "SELECT observed_generation, node_id FROM vm_observed_state WHERE vm_id = $1",
        )
        .bind(vm_id.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((generation, node_id), (7, "node-a".into()), "{case}");
    }

    // A succeeded DeleteVm tombstone must never be overwritten.
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let vm_id = ResourceId::new("vm-migrate-tombstone").unwrap();
    let destination_node = NodeId::new("node-b").unwrap();
    for node in ["node-a", "node-b"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ($1, 'node-a', 'vm')")
        .bind(vm_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id) \
         VALUES ($1, 7, 'Active', 'Running', 'node-b')",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id) \
         VALUES ($1, 7, 'Deleted', 'node-a')",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, \
          operation_type, status, desired_generation) \
         VALUES ('op-tombstone', 'idem-tombstone', 'vm', ?, 'DeleteVm', 'Succeeded', 1)",
    )
    .bind(vm_id.as_str())
    .execute(&pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !ObservedStateRepository::converge_migrated_vm_observed_state_on(
            &mut conn,
            vm_id.as_str(),
            destination_node.as_str(),
            Generation::new(8),
            Generation::new(7),
        )
        .await
        .unwrap(),
        "a succeeded DeleteVm tombstone must stay Tombstoned"
    );
    drop(conn);
    let runtime: String =
        sqlx::query_scalar("SELECT runtime_status FROM vm_observed_state WHERE vm_id = $1")
            .bind(vm_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(runtime, "Deleted");
}

/// #1246: after migration places the VM on node-b, the stale node-a
/// attachment row is non-authoritative and cannot override a fresh
/// destination clear/attachment projection.
#[tokio::test]
async fn volume_attachment_projection_follows_migrated_vm_placement_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-mig-home", "node-mig-a", "node-mig-b"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-mig-volume", Some("node-mig-a")).await;
    sqlx::query("UPDATE vms SET placement_generation = 7 WHERE vm_id = 'vm-mig-volume'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id) \
         VALUES ('vm-mig-volume', 7, 'Active', 'Running', 'node-mig-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_volume_row(&pool, "vol-mig-attach", "node-mig-home").await;
    review1081_seed_vds(
        &pool,
        "vol-mig-attach",
        7,
        "Attached",
        Some("vm-mig-volume"),
        None,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-mig-attach",
        "node-mig-a",
        7,
        "Attached",
        Some("vm-mig-volume"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-attach").await,
        (7, "Attached".into(), Some("vm-mig-volume".into()))
    );

    // Mirror migration completion moving placement and advancing generation.
    sqlx::query(
        "UPDATE vms SET node_id = 'node-mig-b', placement_generation = 8 \
         WHERE vm_id = 'vm-mig-volume'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE vm_desired_state SET target_node_id = 'node-mig-b' \
         WHERE vm_id = 'vm-mig-volume'",
    )
    .execute(&pool)
    .await
    .unwrap();

    // The destination's authoritative Available report clears the scalar and
    // supersedes the stale source row during projection.
    review1081_report_volume(&pool, "vol-mig-attach", "node-mig-b", 7, "Available", None).await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-attach").await,
        (7, "Available".into(), None),
        "the destination node must be authoritative after placement moves"
    );

    // A stale source Attached report at the same generation refreshes its
    // source row but must stay non-authoritative in the scalar projection.
    review1081_report_volume(
        &pool,
        "vol-mig-attach",
        "node-mig-a",
        7,
        "Attached",
        Some("vm-mig-volume"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-attach").await,
        (7, "Available".into(), None),
        "stale source attachment evidence must not resurrect the old node"
    );

    // A strictly newer destination Attached report is a genuine re-attach
    // above the destination's authoritative clear and projects again.
    review1081_report_volume(
        &pool,
        "vol-mig-attach",
        "node-mig-b",
        8,
        "Attached",
        Some("vm-mig-volume"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-attach").await,
        (8, "Attached".into(), Some("vm-mig-volume".into())),
        "destination attachment evidence must project after migration"
    );
}

#[tokio::test]
async fn volume_attachment_projection_uses_global_migration_generation_domain() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in [
        "node-mig-global-home",
        "node-mig-global-a",
        "node-mig-global-b",
    ] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-mig-global", Some("node-mig-global-a")).await;
    // Placement stays in its own domain (7 -> 8) while the migration
    // lifecycle generation is the global 9000.
    sqlx::query("UPDATE vms SET placement_generation = 7 WHERE vm_id = 'vm-mig-global'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state \
         (vm_id, desired_generation, desired_status, desired_power_state, target_node_id) \
         VALUES ('vm-mig-global', 9000, 'Active', 'Running', 'node-mig-global-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id, observed_power_state) \
         VALUES ('vm-mig-global', 8000, 'Running', 'node-mig-global-a', 'Running')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_volume_row(&pool, "vol-mig-global", "node-mig-global-home").await;
    review1081_seed_vds(
        &pool,
        "vol-mig-global",
        9000,
        "Attached",
        Some("vm-mig-global"),
        None,
    )
    .await;
    // Pre-convergence source telemetry still reports the old source node at
    // the prior global generation 8000.
    review1081_report_volume(
        &pool,
        "vol-mig-global",
        "node-mig-global-a",
        8000,
        "Attached",
        Some("vm-mig-global"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-global").await,
        (8000, "Attached".into(), Some("vm-mig-global".into()))
    );

    // Migration completion converges the VM observed row at 9000 and moves
    // placement to node-b while the placement generation advances 7 -> 8.
    sqlx::query(
        "UPDATE vms SET node_id = 'node-mig-global-b', placement_generation = 8 \
         WHERE vm_id = 'vm-mig-global'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE vm_desired_state SET target_node_id = 'node-mig-global-b' \
         WHERE vm_id = 'vm-mig-global'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        ObservedStateRepository::converge_migrated_vm_observed_state_on(
            &mut conn,
            "vm-mig-global",
            "node-mig-global-b",
            Generation::new(9000),
            Generation::new(9000),
        )
        .await
        .unwrap()
    );
    drop(conn);

    // Destination telemetry reports the attachment at the same global
    // generation 9000 and projects with matching generation domain.
    review1081_report_volume(
        &pool,
        "vol-mig-global",
        "node-mig-global-b",
        9000,
        "Attached",
        Some("vm-mig-global"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-global").await,
        (9000, "Attached".into(), Some("vm-mig-global".into())),
        "destination attachment telemetry must project at the global migration generation"
    );

    // A delayed source report at the old global generation 8000 cannot
    // override the converged destination attachment evidence.
    review1081_report_volume(
        &pool,
        "vol-mig-global",
        "node-mig-global-a",
        8000,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-global").await,
        (9000, "Attached".into(), Some("vm-mig-global".into())),
        "stale source volume telemetry below the global migration generation is fenced"
    );

    // Equal-generation destination telemetry refreshes the projected scalar
    // (authoritative clear at 9000).
    review1081_report_volume(
        &pool,
        "vol-mig-global",
        "node-mig-global-b",
        9000,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-mig-global").await,
        (9000, "Available".into(), None),
        "destination clear at equal global generation refreshes the projection"
    );
}

#[tokio::test]
async fn test_upsert_network_generation_zero_preserves_acked_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let network_id = ResourceId::new("net-gen-preserve").unwrap();

    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ($1, 'net')")
        .bind(network_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    repo.upsert_network(&NetworkObservedStateInput {
        network_id: network_id.clone(),
        observed_generation: Generation::new(5),
        runtime_status: "Ready".into(),
        health_status: Some("healthy".into()),
        exposure_status: None,
        applied_unix_ms: None,
        observed_unix_ms: 1_000,
    })
    .await
    .unwrap();

    // Generation 0 is the "no fragment/ack" marker from core-managed topology
    // reports: it must not erase the acked 5, but runtime/health still update.
    repo.upsert_network(&NetworkObservedStateInput {
        network_id: network_id.clone(),
        observed_generation: Generation::new(0),
        runtime_status: "Pending".into(),
        health_status: Some("degraded".into()),
        exposure_status: None,
        applied_unix_ms: None,
        observed_unix_ms: 2_000,
    })
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status, health_status \
         FROM network_observed_state WHERE network_id = $1",
    )
    .bind(network_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    let generation: i64 = sqlx::Row::get(&row, "observed_generation");
    let runtime: String = sqlx::Row::get(&row, "runtime_status");
    let health: Option<String> = sqlx::Row::get(&row, "health_status");
    assert_eq!(generation, 5);
    assert_eq!(runtime, "Pending");
    assert_eq!(health.as_deref(), Some("degraded"));
}

#[tokio::test]
async fn test_upsert_network_rejects_stale_lower_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let network_id = ResourceId::new("net-gen-stale").unwrap();

    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ($1, 'net')")
        .bind(network_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    repo.upsert_network(&NetworkObservedStateInput {
        network_id: network_id.clone(),
        observed_generation: Generation::new(5),
        runtime_status: "Ready".into(),
        health_status: Some("healthy".into()),
        exposure_status: None,
        applied_unix_ms: None,
        observed_unix_ms: 1_000,
    })
    .await
    .unwrap();

    repo.upsert_network(&NetworkObservedStateInput {
        network_id: network_id.clone(),
        observed_generation: Generation::new(3),
        runtime_status: "Pending".into(),
        health_status: Some("degraded".into()),
        exposure_status: None,
        applied_unix_ms: None,
        observed_unix_ms: 2_000,
    })
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status FROM network_observed_state \
         WHERE network_id = $1",
    )
    .bind(network_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    let generation: i64 = sqlx::Row::get(&row, "observed_generation");
    let runtime: String = sqlx::Row::get(&row, "runtime_status");
    assert_eq!(generation, 5);
    assert_eq!(runtime, "Ready");
}

#[tokio::test]
async fn test_upsert_network_fresh_generation_zero_is_recorded() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let network_id = ResourceId::new("net-gen-fresh-zero").unwrap();

    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ($1, 'net')")
        .bind(network_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    // No prior ack: a fresh core-managed topology report records generation 0.
    repo.upsert_network(&NetworkObservedStateInput {
        network_id: network_id.clone(),
        observed_generation: Generation::new(0),
        runtime_status: "Ready".into(),
        health_status: Some("healthy".into()),
        exposure_status: None,
        applied_unix_ms: None,
        observed_unix_ms: 1_000,
    })
    .await
    .unwrap();

    let generation: i64 = sqlx::query_scalar(
        "SELECT observed_generation FROM network_observed_state WHERE network_id = $1",
    )
    .bind(network_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 0);
}

#[tokio::test]
async fn test_upsert_network_generation_zero_refreshes_null_health() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let network_id = ResourceId::new("net-gen-zero-null-health").unwrap();

    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ($1, 'net')")
        .bind(network_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO network_observed_state \
         (network_id, observed_generation, runtime_status, health_status) \
         VALUES ($1, 5, 'Pending', NULL)",
    )
    .bind(network_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    repo.upsert_network(&NetworkObservedStateInput {
        network_id: network_id.clone(),
        observed_generation: Generation::new(0),
        runtime_status: "Ready".into(),
        health_status: Some("healthy".into()),
        exposure_status: None,
        applied_unix_ms: None,
        observed_unix_ms: 2_000,
    })
    .await
    .unwrap();

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status, health_status \
         FROM network_observed_state WHERE network_id = $1",
    )
    .bind(network_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sqlx::Row::get::<i64, _>(&row, "observed_generation"), 5);
    assert_eq!(sqlx::Row::get::<String, _>(&row, "runtime_status"), "Ready");
    assert_eq!(
        sqlx::Row::get::<Option<String>, _>(&row, "health_status").as_deref(),
        Some("healthy")
    );
}

#[tokio::test]
async fn test_upsert_network_equal_generation_refreshes_runtime_and_health() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let network_id = ResourceId::new("net-gen-equal").unwrap();

    sqlx::query("INSERT INTO networks (network_id, display_name) VALUES ($1, 'net')")
        .bind(network_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    for (runtime, health, observed_unix_ms) in
        [("Pending", "degraded", 1_000), ("Ready", "healthy", 2_000)]
    {
        repo.upsert_network(&NetworkObservedStateInput {
            network_id: network_id.clone(),
            observed_generation: Generation::new(5),
            runtime_status: runtime.into(),
            health_status: Some(health.into()),
            exposure_status: None,
            applied_unix_ms: None,
            observed_unix_ms,
        })
        .await
        .unwrap();
    }

    let row = sqlx::query(
        "SELECT observed_generation, runtime_status, health_status \
         FROM network_observed_state WHERE network_id = $1",
    )
    .bind(network_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(sqlx::Row::get::<i64, _>(&row, "observed_generation"), 5);
    assert_eq!(sqlx::Row::get::<String, _>(&row, "runtime_status"), "Ready");
    assert_eq!(
        sqlx::Row::get::<Option<String>, _>(&row, "health_status").as_deref(),
        Some("healthy")
    );
}

#[tokio::test]
async fn test_ack_node_generation_preserves_observed_state() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let node_id = NodeId::new("test-node-ack-preserve").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO node_observed_state (node_id, observed_generation, observed_state, observed_at, updated_at) VALUES ($1, 1, 'Discovered', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    repo.acknowledge_node_generation(&node_id, Generation::new(5), 2000, None)
        .await
        .expect("ack should succeed when observed row exists");

    let row = sqlx::query(
        "SELECT observed_generation, observed_state FROM node_observed_state WHERE node_id = $1",
    )
    .bind(node_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();

    let generation: i64 = sqlx::Row::get(&row, "observed_generation");
    let state: String = sqlx::Row::get(&row, "observed_state");
    assert_eq!(generation, 5);
    assert_eq!(state, "Discovered");
}

#[tokio::test]
async fn test_ack_node_generation_rejects_missing_observed_row() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = ObservedStateRepository::new(pool.clone());
    let node_id = NodeId::new("test-node-ack-missing").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();

    // Seed desired state but no observed state
    sqlx::query(
        "INSERT INTO node_desired_state (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) VALUES ($1, 1, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let result = repo
        .acknowledge_node_generation(&node_id, Generation::new(5), 2000, None)
        .await;

    match result {
        Err(StoreError::NotFound { entity, id }) => {
            assert_eq!(entity, "node_observed_state");
            assert_eq!(id, node_id.to_string());
        }
        other => panic!(
            "Expected NotFound for missing observed row, got {:?}",
            other
        ),
    }

    // Verify no observed row was fabricated from desired state
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM node_observed_state WHERE node_id = $1")
            .bind(node_id.as_str())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_upsert_vm_rejects_stale_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    let input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-gen-test").unwrap(),
        node_id: None,
        display_name: "gen-test".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(5),
        desired_status: Some("Running".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("on".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };

    repo.upsert_vm(&input, None).await.unwrap();

    let mut stale_input = input.clone();
    stale_input.desired_generation = Generation::new(3);
    stale_input.requested_unix_ms = 2000;

    match repo.upsert_vm(&stale_input, None).await {
        Err(StoreError::StaleGeneration {
            entity,
            id,
            incoming,
        }) => {
            assert_eq!(entity, "vm");
            assert_eq!(id, "vm-gen-test");
            assert_eq!(incoming, 3);
        }
        other => panic!("Expected StaleGeneration, got {:?}", other),
    }
}

#[tokio::test]
async fn test_upsert_vm_accepts_newer_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    let input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-gen-newer").unwrap(),
        node_id: None,
        display_name: "gen-newer".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(3),
        desired_status: Some("Running".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("on".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };

    repo.upsert_vm(&input, None).await.unwrap();

    let mut newer_input = input.clone();
    newer_input.desired_generation = Generation::new(5);
    newer_input.requested_unix_ms = 2000;

    repo.upsert_vm(&newer_input, None).await.unwrap();

    let gen: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-gen-newer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(gen, 5);
}

#[tokio::test]
async fn test_upsert_vm_accepts_same_generation_idempotent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    let input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-gen-idem").unwrap(),
        node_id: None,
        display_name: "gen-idem".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(5),
        desired_status: Some("Running".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("on".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };

    repo.upsert_vm(&input, None).await.unwrap();
    repo.upsert_vm(&input, None).await.unwrap();
}

/// #706 PR 3b: the reconcile desired-state upsert and its audit-outbox row
/// are one commit. A stale-generation refusal (the store's only in-tx
/// rejection on this path) commits neither; a successful upsert commits
/// both with the pre-minted ids.
#[tokio::test]
async fn test_upsert_vm_audit_is_atomic_with_the_desired_state_write() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    let input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-audit-atomic").unwrap(),
        node_id: None,
        display_name: "audit-atomic".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(5),
        desired_status: Some("Running".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("on".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };
    repo.upsert_vm(&input, None).await.unwrap();

    let audit_insert = |outbox_id: &str| AuditOutboxInsert {
        outbox_id: outbox_id.into(),
        audit_id: format!("audit-{outbox_id}"),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "ApplyVmDesiredState".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.ReconcileService/ApplyVmDesiredState".into(),
            resource_kind: Some("vm".into()),
            resource_id: Some("vm-audit-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };

    // A stale write rolls the fragment back *and* enqueues nothing.
    let stale = audit_insert("ob-reconcile-stale");
    let mut stale_input = input.clone();
    stale_input.desired_generation = Generation::new(3);
    stale_input.requested_unix_ms = 2000;
    assert!(matches!(
        repo.upsert_vm(&stale_input, Some(&stale)).await,
        Err(StoreError::StaleGeneration { .. })
    ));
    let (generation,): (i64,) = sqlx::query_as(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-audit-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 5, "the stale fragment must not commit");
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "a rolled-back write enqueues nothing");

    // A successful write commits both, reusing the pre-minted ids.
    let accepted = audit_insert("ob-reconcile-accepted");
    let mut accepted_input = input.clone();
    accepted_input.desired_generation = Generation::new(6);
    accepted_input.requested_unix_ms = 3000;
    repo.upsert_vm(&accepted_input, Some(&accepted))
        .await
        .unwrap();

    let (generation,): (i64,) = sqlx::query_as(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-audit-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 6);
    let (outbox_id, audit_id): (String, String) =
        sqlx::query_as("SELECT outbox_id, audit_id FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-reconcile-accepted");
    assert_eq!(audit_id, "audit-ob-reconcile-accepted");
}

/// #706 PR 3b: an enqueue that succeeds but whose **commit** fails must
/// roll the desired-state mutation back too.
///
/// The trigger below writes a child row with a deferred foreign key that
/// has no parent, so SQLite accepts the outbox INSERT and rejects the
/// COMMIT. The generation assertion is the discriminator: if the enqueue
/// were decoupled (a pool/autocommit statement after `tx.commit()`), the
/// desired-state write would already be durable and the outbox rollback
/// would not touch it. The outbox-count assertion guards the coupled
/// path's own cleanliness (it also holds under a decoupled enqueue, whose
/// autocommit statement rolls the trigger's child back on its own).
#[tokio::test]
async fn test_upsert_vm_audit_commit_failure_rolls_back_the_desired_state_write() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    let input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-audit-commit-fail").unwrap(),
        node_id: None,
        display_name: "audit-commit-fail".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(5),
        desired_status: Some("Running".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("on".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };
    repo.upsert_vm(&input, None).await.unwrap();

    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (foreign_keys,): (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "deferred FK needs foreign_keys=ON");

    let insert = AuditOutboxInsert {
        outbox_id: "ob-reconcile-commit-fail".into(),
        audit_id: "audit-ob-reconcile-commit-fail".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "ApplyVmDesiredState".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.ReconcileService/ApplyVmDesiredState".into(),
            resource_kind: Some("vm".into()),
            resource_id: Some("vm-audit-commit-fail".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };
    let mut newer = input.clone();
    newer.desired_generation = Generation::new(6);
    newer.requested_unix_ms = 2000;

    let error = repo
        .upsert_vm(&newer, Some(&insert))
        .await
        .expect_err("a failed evidence commit must fail the mutation");
    let message = format!("{error:?}");
    assert!(
        message.contains("FOREIGN KEY") || message.contains("commit"),
        "expected a commit-time constraint failure, got: {message}"
    );

    let (generation,): (i64,) = sqlx::query_as(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-audit-commit-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        generation, 5,
        "the desired-state write must roll back with the evidence"
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "the enqueue must not survive the rollback");
}

/// #706 PR 3c: a node scheduling transition and its audit-outbox row are
/// one commit. The `None` branch keeps the original autocommit statement;
/// the `Some` branch enqueues the pre-minted row last, inside the same
/// transaction as the intent update.
#[tokio::test]
async fn test_set_scheduling_paused_audit_is_atomic_with_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-sched-atomic").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 1, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let input = NodeSchedulingPatchInput {
        node_id: node_id.clone(),
        desired_generation: Generation::new(2),
        scheduling_paused: true,
        requested_by: Some("test".into()),
        updated_by: None,
        requested_unix_ms: 1_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-sched-atomic".into(),
        audit_id: "audit-ob-sched-atomic".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-sched-atomic".into(),
            actor_username: "node-sched-atomic".into(),
            actor_role: "node".into(),
            action: "PauseNodeScheduling".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/PauseNodeScheduling".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-sched-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };

    repo.set_scheduling_paused(&input, Some(&insert))
        .await
        .expect("the adopted scheduling write commits");

    let (paused,): (i64,) = sqlx::query_as(
        "SELECT scheduling_paused FROM node_desired_state WHERE node_id = 'node-sched-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(paused, 1, "the intent committed");
    let (outbox_id, audit_id): (String, String) =
        sqlx::query_as("SELECT outbox_id, audit_id FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-sched-atomic");
    assert_eq!(audit_id, "audit-ob-sched-atomic");

    // A missing desired-state row is the store's in-tx rejection: neither
    // the (never applied) patch nor an outbox row may commit.
    let missing = NodeSchedulingPatchInput {
        node_id: NodeId::new("node-sched-missing").unwrap(),
        ..input.clone()
    };
    let rejected = repo
        .set_scheduling_paused(
            &missing,
            Some(&AuditOutboxInsert {
                outbox_id: "ob-sched-missing".into(),
                audit_id: "audit-ob-sched-missing".into(),
                ..insert
            }),
        )
        .await;
    assert!(matches!(rejected, Err(StoreError::NotFound { .. })));
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox_rows, 1,
        "a rejected intent enqueues nothing (only the accepted row remains)"
    );
}

/// #706 PR 3c: an enqueue that succeeds but whose **commit** fails must
/// roll the intent write back too (the same deferred-FK construction as
/// the reconcile and BFF atomicity tests).
#[tokio::test]
async fn test_set_scheduling_paused_audit_commit_failure_rolls_back_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-sched-commit-fail").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 5, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (foreign_keys,): (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "deferred FK needs foreign_keys=ON");

    let input = NodeSchedulingPatchInput {
        node_id: node_id.clone(),
        desired_generation: Generation::new(6),
        scheduling_paused: true,
        requested_by: Some("test".into()),
        updated_by: None,
        requested_unix_ms: 2_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-sched-commit-fail".into(),
        audit_id: "audit-ob-sched-commit-fail".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 2_000,
            actor_id: "node-sched-commit-fail".into(),
            actor_username: "node-sched-commit-fail".into(),
            actor_role: "node".into(),
            action: "PauseNodeScheduling".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/PauseNodeScheduling".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-sched-commit-fail".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 2_000,
    };

    let error = repo
        .set_scheduling_paused(&input, Some(&insert))
        .await
        .expect_err("a failed evidence commit must fail the mutation");
    let message = format!("{error:?}");
    assert!(
        message.contains("FOREIGN KEY") || message.contains("commit"),
        "expected a commit-time constraint failure, got: {message}"
    );

    let (paused, generation): (i64, i64) = sqlx::query_as(
        "SELECT scheduling_paused, desired_generation FROM node_desired_state \
         WHERE node_id = 'node-sched-commit-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(paused, 0, "the intent must roll back with the evidence");
    assert_eq!(generation, 5, "the intent must roll back with the evidence");
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "the enqueue must not survive the rollback");
}

/// #706 PR 7: the volume attach/detach intent and its audit-outbox row are
/// one commit. An in-tx rejection (missing volume) rolls the enqueue back;
/// the `None` branch keeps the original autocommit statement.
#[tokio::test]
async fn test_set_volume_attachment_audit_is_atomic_with_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-attach-atomic", 1, Some("Active")).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-attach-atomic', 'vm')")
        .execute(&pool)
        .await
        .unwrap();

    let input = VolumeAttachmentPatchInput {
        volume_id: ResourceId::new("vol-attach-atomic").unwrap(),
        desired_generation: Generation::new(2),
        desired_status: Some("Active".into()),
        requested_by: Some("test".into()),
        updated_by: None,
        attached_vm_id: Some(ResourceId::new("vm-attach-atomic").unwrap()),
        attachment_operation_id: None,
        requested_unix_ms: 2_000,
    };
    let insert = test_audit_insert(
        "ob-attach-atomic",
        "AttachVolume",
        "volume",
        "vol-attach-atomic",
    );
    repo.set_volume_attachment(&input, Some(&insert))
        .await
        .expect("the adopted attachment write commits");

    assert_eq!(
        vds_shape(&pool, "vol-attach-atomic").await,
        (2, Some("Active".into()), Some("vm-attach-atomic".into())),
        "the attachment intent committed"
    );
    let (outbox_id,): (String,) =
        sqlx::query_as("SELECT outbox_id FROM audit_outbox WHERE outbox_id = 'ob-attach-atomic'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-attach-atomic");

    // A missing volume is the in-tx rejection: neither the (never applied)
    // patch nor its outbox row may commit.
    let missing = VolumeAttachmentPatchInput {
        volume_id: ResourceId::new("vol-attach-missing").unwrap(),
        ..input.clone()
    };
    let rejected = repo
        .set_volume_attachment(
            &missing,
            Some(&test_audit_insert(
                "ob-attach-missing",
                "AttachVolume",
                "volume",
                "vol-attach-missing",
            )),
        )
        .await;
    assert!(matches!(rejected, Err(StoreError::NotFound { .. })));

    // The `None` branch is unchanged: it writes the intent with no evidence.
    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            volume_id: ResourceId::new("vol-attach-atomic").unwrap(),
            desired_generation: Generation::new(3),
            ..input
        },
        None,
    )
    .await
    .expect("the unadopted patch still applies");
    assert_eq!(vds_shape(&pool, "vol-attach-atomic").await.0, 3);
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox_rows, 1,
        "rejections and the None branch enqueue nothing"
    );
}

/// #706 PR 7: the volume resize intent and its audit-outbox row are one
/// commit, same shape as the attachment patch.
#[tokio::test]
async fn test_set_volume_resize_audit_is_atomic_with_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-resize-atomic", 1, Some("Active")).await;

    let input = VolumeResizePatchInput {
        volume_id: ResourceId::new("vol-resize-atomic").unwrap(),
        desired_generation: Generation::new(2),
        desired_status: Some("Active".into()),
        requested_by: Some("test".into()),
        updated_by: None,
        resize_to_bytes: Some(4096),
        resize_operation_id: None,
        requested_unix_ms: 2_000,
    };
    repo.set_volume_resize(
        &input,
        Some(&test_audit_insert(
            "ob-resize-atomic",
            "ResizeVolume",
            "volume",
            "vol-resize-atomic",
        )),
    )
    .await
    .expect("the adopted resize write commits");

    let (generation, resize): (i64, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, resize_to_bytes FROM volume_desired_state \
         WHERE volume_id = 'vol-resize-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 2, "the resize intent committed");
    assert_eq!(resize, Some(4096));

    let missing = VolumeResizePatchInput {
        volume_id: ResourceId::new("vol-resize-missing").unwrap(),
        ..input.clone()
    };
    let rejected = repo
        .set_volume_resize(
            &missing,
            Some(&test_audit_insert(
                "ob-resize-missing",
                "ResizeVolume",
                "volume",
                "vol-resize-missing",
            )),
        )
        .await;
    assert!(matches!(rejected, Err(StoreError::NotFound { .. })));
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "a rejected resize enqueues nothing");
}

/// #706 PR 7: a fresh clone target and its audit-outbox row are one commit.
/// An idempotent replay writes no state and must enqueue nothing, so the
/// direct path records that request instead.
#[tokio::test]
async fn test_materialize_clone_target_audit_commits_with_a_fresh_target_only() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-clone-audit-src", 2048).await;

    let outcome = repo
        .materialize_clone_target(
            &ResourceId::new("vol-clone-audit-src").unwrap(),
            &clone_target_spec("vol-clone-audit-dst", "op-clone-audit"),
            false,
            Some(&test_audit_insert(
                "ob-clone-audit",
                "CloneVolume",
                "volume",
                "vol-clone-audit-src",
            )),
        )
        .await
        .expect("the adopted clone commits");
    assert!(outcome.created);
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "the fresh target's evidence committed");

    let replay = repo
        .materialize_clone_target(
            &ResourceId::new("vol-clone-audit-src").unwrap(),
            &clone_target_spec("vol-clone-audit-dst", "op-clone-audit"),
            true,
            Some(&test_audit_insert(
                "ob-clone-replay",
                "CloneVolume",
                "volume",
                "vol-clone-audit-src",
            )),
        )
        .await
        .expect("the replay is an idempotent success");
    assert!(!replay.created);
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox_rows, 1,
        "a no-op replay writes no state and enqueues nothing"
    );
}

/// #706 PR 7: operation acceptance and its audit-outbox row are one commit.
/// An already-accepted replay performs no guarded UPDATE, so it enqueues
/// nothing and the direct path records that request.
#[tokio::test]
async fn test_accept_if_pending_adopted_commits_state_and_evidence_once() {
    use chv_controlplane_types::domain::OperationId;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    let operation_id = OperationId::new("op-accept-atomic").unwrap();
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, desired_generation,
            requested_at, created_at, updated_at)
           VALUES ('op-accept-atomic', 'op-accept-atomic', 'vm', 'vm-accept-atomic',
                   'SnapshotVm', 'Pending', 'tester', 1,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let acceptance = repo
        .accept_if_pending_adopted(
            &operation_id,
            3_000,
            Some(&test_audit_insert(
                "ob-accept-atomic",
                "SnapshotVm",
                "vm",
                "vm-accept-atomic",
            )),
        )
        .await
        .expect("the adopted acceptance commits");
    assert!(acceptance.accepted);
    assert!(
        acceptance.enqueued,
        "a real transition must enqueue its evidence"
    );

    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-accept-atomic'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Accepted");
    let updated_at_before: String = sqlx::query_scalar(
        "SELECT updated_at FROM operations WHERE operation_id = 'op-accept-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "the acceptance and its evidence committed");

    let replay = repo
        .accept_if_pending_adopted(
            &operation_id,
            4_000,
            Some(&test_audit_insert(
                "ob-accept-replay",
                "SnapshotVm",
                "vm",
                "vm-accept-atomic",
            )),
        )
        .await
        .expect("the replay is not an error");
    assert!(
        replay.accepted,
        "an accepted replay still reports accepted so cleanup completion runs"
    );
    assert!(
        !replay.enqueued,
        "an accepted replay must not claim a fresh evidence row"
    );
    let updated_at_after: String = sqlx::query_scalar(
        "SELECT updated_at FROM operations WHERE operation_id = 'op-accept-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        updated_at_before, updated_at_after,
        "the accepted replay must not rewrite updated_at"
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "a no-op acceptance replay enqueues nothing");
}

/// #706 review: an enqueue failure during operation acceptance rolls the
/// status transition back and leaves the operation claimable; the evidence
/// row must not survive either.
#[tokio::test]
async fn test_accept_if_pending_adopted_rolls_back_on_enqueue_failure() {
    use chv_controlplane_types::domain::OperationId;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    let operation_id = OperationId::new("op-accept-rollback").unwrap();
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, desired_generation,
            requested_at, created_at, updated_at)
           VALUES ('op-accept-rollback', 'op-accept-rollback', 'vm', 'vm-accept-rollback',
                   'SnapshotVm', 'Pending', 'tester', 1,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let error = repo
        .accept_if_pending_adopted(
            &operation_id,
            3_000,
            Some(&test_audit_insert(
                "ob-accept-rollback",
                "SnapshotVm",
                "vm",
                "vm-accept-rollback",
            )),
        )
        .await
        .expect_err("the deferred FK must abort the commit");
    let message = error.to_string();
    assert!(
        message.contains("FOREIGN KEY") || message.contains("commit"),
        "expected a commit-time constraint failure, got: {message}"
    );

    let status: String = sqlx::query_scalar(
        "SELECT status FROM operations WHERE operation_id = 'op-accept-rollback'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Pending", "the acceptance must roll back");
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "the enqueue must not survive the rollback");
}

fn test_audit_insert(
    outbox_id: &str,
    action: &str,
    resource_kind: &str,
    resource_id: &str,
) -> AuditOutboxInsert {
    AuditOutboxInsert {
        outbox_id: outbox_id.into(),
        audit_id: format!("audit-{outbox_id}"),
        payload: AuditLogInsert {
            occurred_at_ms: 2_000,
            actor_id: "tester".into(),
            actor_username: "tester".into(),
            actor_role: "admin".into(),
            action: action.into(),
            method: "gRPC".into(),
            path: format!("chv.controlplane.node.v1.LifecycleService/{action}"),
            resource_kind: Some(resource_kind.into()),
            resource_id: Some(resource_id.into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 2_000,
    }
}

/// #706 PR 3c: the drain-intent upsert and its audit-outbox row are one
/// commit. The upsert has no in-tx rejection path (it inserts or patches
/// unconditionally), so only the committed pair is asserted here; the
/// commit-failure case below proves the rollback half.
#[tokio::test]
async fn test_set_drain_intent_audit_is_atomic_with_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-drain-atomic").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 1, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let input = NodeDrainIntentInput {
        node_id: node_id.clone(),
        desired_generation: Generation::new(2),
        allow_workload_stop: Some(true),
        requested_by: Some("test".into()),
        updated_by: None,
        requested_unix_ms: 1_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-drain-atomic".into(),
        audit_id: "audit-ob-drain-atomic".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-drain-atomic".into(),
            actor_username: "node-drain-atomic".into(),
            actor_role: "node".into(),
            action: "DrainNode".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/DrainNode".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-drain-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };

    repo.set_drain_intent(&input, Some(&insert))
        .await
        .expect("the adopted drain write commits");

    let (state, allow_stop, generation): (String, Option<i64>, i64) = sqlx::query_as(
        "SELECT desired_state, allow_workload_stop, desired_generation \
         FROM node_desired_state WHERE node_id = 'node-drain-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "Draining", "the drain intent committed");
    assert_eq!(allow_stop, Some(1), "the drain policy committed");
    assert_eq!(generation, 2, "the generation committed");

    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "exactly one outbox row");
    let (outbox_id, audit_id): (String, String) =
        sqlx::query_as("SELECT outbox_id, audit_id FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-drain-atomic");
    assert_eq!(audit_id, "audit-ob-drain-atomic");
}

/// #706 PR 3c: the drain-intent upsert must roll back when its evidence
/// commit fails (same deferred-FK construction as the scheduling test).
#[tokio::test]
async fn test_set_drain_intent_audit_commit_failure_rolls_back_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-drain-commit-fail").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 5, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (foreign_keys,): (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "deferred FK needs foreign_keys=ON");

    let input = NodeDrainIntentInput {
        node_id: node_id.clone(),
        desired_generation: Generation::new(6),
        allow_workload_stop: Some(true),
        requested_by: Some("test".into()),
        updated_by: None,
        requested_unix_ms: 2_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-drain-commit-fail".into(),
        audit_id: "audit-ob-drain-commit-fail".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 2_000,
            actor_id: "node-drain-commit-fail".into(),
            actor_username: "node-drain-commit-fail".into(),
            actor_role: "node".into(),
            action: "DrainNode".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/DrainNode".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-drain-commit-fail".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 2_000,
    };

    let error = repo
        .set_drain_intent(&input, Some(&insert))
        .await
        .expect_err("a failed evidence commit must fail the mutation");
    let message = format!("{error:?}");
    assert!(
        message.contains("FOREIGN KEY") || message.contains("commit"),
        "expected a commit-time constraint failure, got: {message}"
    );

    let (state, allow_stop, generation): (String, Option<i64>, i64) = sqlx::query_as(
        "SELECT desired_state, allow_workload_stop, desired_generation \
         FROM node_desired_state WHERE node_id = 'node-drain-commit-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "TenantReady", "the prior state must survive");
    assert_eq!(allow_stop, None, "no drain policy may survive");
    assert_eq!(generation, 5, "the intent must roll back with the evidence");
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "the enqueue must not survive the rollback");
}

/// #706 PR 3c: the state-preserving-policy patch (enter/exit maintenance)
/// and its audit-outbox row are one commit.
#[tokio::test]
async fn test_set_state_preserving_policy_audit_is_atomic_with_the_state() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-state-atomic").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 1, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let input = NodeStatePatchInput {
        node_id: node_id.clone(),
        desired_state: NodeState::Maintenance,
        desired_generation: Generation::new(2),
        requested_by: Some("test".into()),
        updated_by: None,
        state_reason: Some("upgrade".into()),
        requested_unix_ms: 1_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-state-atomic".into(),
        audit_id: "audit-ob-state-atomic".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-state-atomic".into(),
            actor_username: "node-state-atomic".into(),
            actor_role: "node".into(),
            action: "EnterMaintenance".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/EnterMaintenance".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-state-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };

    repo.set_state_preserving_policy(&input, Some(&insert))
        .await
        .expect("the adopted state write commits");

    let (state, reason, generation): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT desired_state, state_reason, desired_generation \
         FROM node_desired_state WHERE node_id = 'node-state-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "Maintenance", "the state patch committed");
    assert_eq!(reason.as_deref(), Some("upgrade"), "the reason committed");
    assert_eq!(generation, 2, "the generation committed");

    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "exactly one outbox row");
    let (outbox_id, audit_id): (String, String) =
        sqlx::query_as("SELECT outbox_id, audit_id FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-state-atomic");
    assert_eq!(audit_id, "audit-ob-state-atomic");

    // Exit direction: without this phase the test would still pass if the
    // exit patch were a no-op, because the node is already `Maintenance`
    // from the phase above and the exit assertion would read the seed back.
    // The phase above leaves the row in the pre-state this phase exits
    // from; assert it so a regression there cannot silently weaken the
    // exit assertions below.
    let (pre_state, pre_reason): (String, Option<String>) = sqlx::query_as(
        "SELECT desired_state, state_reason \
         FROM node_desired_state WHERE node_id = 'node-state-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pre_state, "Maintenance", "exit phase starts in maintenance");
    assert_eq!(
        pre_reason.as_deref(),
        Some("upgrade"),
        "exit phase starts with the maintenance reason"
    );

    let exit_input = NodeStatePatchInput {
        node_id: node_id.clone(),
        desired_state: NodeState::TenantReady,
        desired_generation: Generation::new(3),
        requested_by: Some("test".into()),
        updated_by: None,
        state_reason: None,
        requested_unix_ms: 2_000,
    };
    let exit_insert = AuditOutboxInsert {
        outbox_id: "ob-state-exit".into(),
        audit_id: "audit-ob-state-exit".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 2_000,
            actor_id: "node-state-atomic".into(),
            actor_username: "node-state-atomic".into(),
            actor_role: "node".into(),
            action: "ExitMaintenance".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/ExitMaintenance".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-state-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 2_000,
    };

    repo.set_state_preserving_policy(&exit_input, Some(&exit_insert))
        .await
        .expect("the adopted exit write commits");

    let (state, reason, generation): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT desired_state, state_reason, desired_generation \
         FROM node_desired_state WHERE node_id = 'node-state-atomic'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "TenantReady", "the exit patch committed");
    assert_eq!(reason, None, "the exit patch cleared the reason");
    assert_eq!(generation, 3, "the exit generation committed");

    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 2, "the exit enqueued its own outbox row");
    let (outbox_id, audit_id): (String, String) =
        sqlx::query_as("SELECT outbox_id, audit_id FROM audit_outbox WHERE outbox_id = $1")
            .bind("ob-state-exit")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-state-exit");
    assert_eq!(audit_id, "audit-ob-state-exit");
}

/// #706 PR 3c: the state-preserving-policy patch must roll back when its
/// evidence commit fails (same deferred-FK construction as the
/// scheduling test).
#[tokio::test]
async fn test_set_state_preserving_policy_audit_commit_failure_rolls_back_the_state() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-state-commit-fail").unwrap();

    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 5, 'TenantReady', strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (foreign_keys,): (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "deferred FK needs foreign_keys=ON");

    let input = NodeStatePatchInput {
        node_id: node_id.clone(),
        desired_state: NodeState::Maintenance,
        desired_generation: Generation::new(6),
        requested_by: Some("test".into()),
        updated_by: None,
        state_reason: Some("upgrade".into()),
        requested_unix_ms: 2_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-state-commit-fail".into(),
        audit_id: "audit-ob-state-commit-fail".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 2_000,
            actor_id: "node-state-commit-fail".into(),
            actor_username: "node-state-commit-fail".into(),
            actor_role: "node".into(),
            action: "EnterMaintenance".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/EnterMaintenance".into(),
            resource_kind: Some("node".into()),
            resource_id: Some("node-state-commit-fail".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 2_000,
    };

    let error = repo
        .set_state_preserving_policy(&input, Some(&insert))
        .await
        .expect_err("a failed evidence commit must fail the mutation");
    let message = format!("{error:?}");
    assert!(
        message.contains("FOREIGN KEY") || message.contains("commit"),
        "expected a commit-time constraint failure, got: {message}"
    );

    let (state, reason, generation): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT desired_state, state_reason, desired_generation \
         FROM node_desired_state WHERE node_id = 'node-state-commit-fail'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "TenantReady", "the prior state must survive");
    assert_eq!(reason, None, "no reason may survive");
    assert_eq!(generation, 5, "the state must roll back with the evidence");
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "the enqueue must not survive the rollback");
}

// ── #384: transactional clone target materialization ──────────────────────//
// `materialize_clone_target` is the clone path's store core: ONE
// `BEGIN IMMEDIATE` transaction that reads the source row (under the
// write lock, so a racing resize cannot split the read from the target
// write), strictly inserts the target's physical row (ON CONFLICT DO
// NOTHING — a concurrent same-target materialization fails closed with
// StoreError::Conflict instead of last-writer-wins), and writes the
// generation-guarded VDS intent row in the same transaction.

/// Seed a source `volumes` row the way the fragment reconcile would.
async fn seed_clone_source_volume(pool: &StorePool, volume_id: &str, capacity_bytes: i64) {
    sqlx::query(
        "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-clone-a', 'host', 'host')",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, volume_kind, storage_class, owner_id, updated_at) \
         VALUES ($1, 'node-clone-a', $2, $3, 'disk', 'local', 'user-a', '2026-01-01T00:00:00Z')",
    )
    .bind(volume_id)
    .bind(format!("{volume_id}-name"))
    .bind(capacity_bytes)
    .execute(pool)
    .await
    .unwrap();
}

fn clone_target_spec(target: &str, operation_id: &str) -> CloneTargetSpec {
    CloneTargetSpec {
        target_volume_id: ResourceId::new(target).unwrap(),
        operation_id: chv_controlplane_types::domain::OperationId::new(operation_id).unwrap(),
        placement_node_id: Some(NodeId::new("node-clone-a").unwrap()),
        display_name: target.to_string(),
        desired_generation: Generation::new(7),
        requested_by: Some("test-user".to_string()),
        requested_unix_ms: 1000,
    }
}

#[tokio::test]
async fn test_materialize_clone_target_inserts_rows_in_one_tx() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 10_737_418_240).await;

    let outcome = repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-ct-create"),
            false,
            None,
        )
        .await
        .unwrap();

    assert!(outcome.created, "fresh target must be created");
    assert_eq!(outcome.source.capacity_bytes, 10_737_418_240);

    // Physical row carries the source's shape, including the inherited
    // owner (#381: an ownerless volumes row is admin-only in the BFF).
    let row = sqlx::query(
        "SELECT node_id, capacity_bytes, owner_id FROM volumes WHERE volume_id = 'vol-ct-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let node: String = sqlx::Row::get(&row, "node_id");
    let capacity: i64 = sqlx::Row::get(&row, "capacity_bytes");
    let owner: Option<String> = sqlx::Row::get(&row, "owner_id");
    assert_eq!(node, "node-clone-a");
    assert_eq!(capacity, 10_737_418_240);
    assert_eq!(owner.as_deref(), Some("user-a"));

    // The VDS intent row landed in the same transaction, recording the
    // clone source and the generation.
    let (gen, clone_source): (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, clone_source_volume_id FROM volume_desired_state WHERE volume_id = 'vol-ct-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(gen, 7);
    assert_eq!(clone_source.as_deref(), Some("vol-ct-src"));
}

/// #1258: migration 0111's per-volume disk QoS columns round-trip, survive a
/// generic upsert that omits them, are copied verbatim by clone, and reject
/// non-positive values at the schema boundary.
#[tokio::test]
async fn volume_disk_qos_round_trips_preserves_and_clones() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-qos-src", 4096).await;
    let input =
        |qos: (Option<i64>, Option<i64>, Option<i64>, Option<i64>)| VolumeDesiredStateInput {
            max_bytes_per_sec: qos.0,
            max_iops: qos.1,
            max_bytes_burst: qos.2,
            max_iops_burst: qos.3,
            volume_id: ResourceId::new("vol-qos-src").unwrap(),
            node_id: Some(NodeId::new("node-clone-a").unwrap()),
            display_name: "vol-qos-src-name".into(),
            capacity_bytes: 4096,
            volume_kind: Some("disk".into()),
            storage_class: Some("local".into()),
            owner_id: Some("user-a".into()),
            image_type: Some("raw".into()),
            migratable: Some(true),
            export_ref: None,
            desired_generation: Generation::new(1),
            desired_status: None,
            requested_by: Some("test-user".into()),
            updated_by: None,
            attached_vm_id: None,
            attachment_mode: None,
            device_name: None,
            read_only: false,
            resize_to_bytes: None,
            snapshot_op: None,
            snapshot_name: None,
            clone_source_volume_id: None,
            requested_unix_ms: 1000,
        };

    repo.upsert_volume(
        &input((Some(1_048_576), Some(500), Some(2_097_152), Some(100))),
        None,
    )
    .await
    .unwrap();
    let row = repo
        .get_volume_summary(&ResourceId::new("vol-qos-src").unwrap())
        .await
        .unwrap()
        .expect("volume summary");
    assert_eq!(row.max_bytes_per_sec, Some(1_048_576));
    assert_eq!(row.max_iops, Some(500));
    assert_eq!(row.max_bytes_burst, Some(2_097_152));
    assert_eq!(row.max_iops_burst, Some(100));

    // A generic fragment upsert that omits QoS preserves every column.
    repo.upsert_volume(&input((None, None, None, None)), None)
        .await
        .unwrap();
    let row = repo
        .get_volume_summary(&ResourceId::new("vol-qos-src").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.max_bytes_per_sec, Some(1_048_576));
    assert_eq!(row.max_iops, Some(500));
    assert_eq!(row.max_bytes_burst, Some(2_097_152));
    assert_eq!(row.max_iops_burst, Some(100));

    // The live_volumes view was recreated by migration 0111 and exposes QoS.
    let view_qos: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT max_bytes_per_sec, max_iops, max_bytes_burst, max_iops_burst          FROM live_volumes WHERE volume_id = 'vol-qos-src'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        view_qos,
        (Some(1_048_576), Some(500), Some(2_097_152), Some(100))
    );

    // Clone copies the source QoS verbatim.
    repo.materialize_clone_target(
        &ResourceId::new("vol-qos-src").unwrap(),
        &clone_target_spec("vol-qos-dst", "op-qos-create"),
        false,
        None,
    )
    .await
    .unwrap();
    let cloned = repo
        .get_volume_summary(&ResourceId::new("vol-qos-dst").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cloned.max_bytes_per_sec, Some(1_048_576));
    assert_eq!(cloned.max_iops, Some(500));
    assert_eq!(cloned.max_bytes_burst, Some(2_097_152));
    assert_eq!(cloned.max_iops_burst, Some(100));

    // Schema CHECK constraints refuse zero at the database boundary.
    assert!(sqlx::query(
        "UPDATE volumes SET max_bytes_per_sec = 0 WHERE volume_id = 'vol-qos-src'",
    )
    .execute(&pool)
    .await
    .is_err());
}

/// E07: a generic fragment upsert must preserve portable-export linkage
/// when the caller does not carry it, and clone must copy the source's
/// linkage to its materialized target.
#[tokio::test]
async fn volume_export_ref_is_preserved_by_upsert_and_copied_by_clone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-exp-src", 4096).await;
    sqlx::query(
        "UPDATE volumes SET storage_class = 'nfs', export_ref = 'exp-portable' \
         WHERE volume_id = 'vol-exp-src'",
    )
    .execute(&pool)
    .await
    .unwrap();

    // A generic metadata/fragment upsert does not know the linkage and
    // must not clear it.
    repo.upsert_volume(
        &VolumeDesiredStateInput {
            max_bytes_per_sec: None,
            max_iops: None,
            max_bytes_burst: None,
            max_iops_burst: None,
            volume_id: ResourceId::new("vol-exp-src").unwrap(),
            node_id: Some(NodeId::new("node-clone-a").unwrap()),
            display_name: "vol-exp-src-name".into(),
            capacity_bytes: 4096,
            volume_kind: Some("disk".into()),
            storage_class: Some("nfs".into()),
            owner_id: Some("user-a".into()),
            image_type: Some("raw".into()),
            migratable: Some(true),
            export_ref: None,
            desired_generation: Generation::new(2),
            desired_status: Some("Pending".into()),
            requested_by: Some("test-user".into()),
            updated_by: None,
            attached_vm_id: None,
            attachment_mode: None,
            device_name: None,
            read_only: false,
            resize_to_bytes: None,
            snapshot_op: None,
            snapshot_name: None,
            clone_source_volume_id: None,
            requested_unix_ms: 2000,
        },
        None,
    )
    .await
    .unwrap();
    let preserved: Option<String> =
        sqlx::query_scalar("SELECT export_ref FROM volumes WHERE volume_id = 'vol-exp-src'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(preserved.as_deref(), Some("exp-portable"));

    let outcome = repo
        .materialize_clone_target(
            &ResourceId::new("vol-exp-src").unwrap(),
            &clone_target_spec("vol-exp-dst", "op-exp-clone"),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(outcome.created);
    assert_eq!(outcome.source.export_ref.as_deref(), Some("exp-portable"));
    let cloned: Option<String> =
        sqlx::query_scalar("SELECT export_ref FROM volumes WHERE volume_id = 'vol-exp-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        cloned.as_deref(),
        Some("exp-portable"),
        "the clone target must carry the source's portable identity"
    );
}

#[tokio::test]
async fn test_materialize_clone_target_fails_closed_on_existing_target() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 1024).await;
    // A foreign row already sits on the target id.
    seed_clone_source_volume(&pool, "vol-ct-dst", 4096).await;

    match repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-ct-existing"),
            false,
            None,
        )
        .await
    {
        Err(StoreError::Conflict { entity, id, .. }) => {
            assert_eq!(entity, "volume");
            assert_eq!(id, "vol-ct-dst");
        }
        other => panic!("expected Conflict, got {:?}", other.map(|_| ())),
    }

    // Fail closed: the existing row keeps its own shape.
    let capacity: i64 =
        sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = 'vol-ct-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(capacity, 4096, "conflict must not overwrite the target");
}

#[tokio::test]
async fn test_materialize_clone_target_replay_is_idempotent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 2048).await;

    let first = repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-ct-replay"),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(first.created);

    let (updated_at, vds_requested_at): (String, String) = sqlx::query_as(
        "SELECT v.updated_at, vds.requested_at FROM volumes v \
         JOIN volume_desired_state vds ON v.volume_id = vds.volume_id \
         WHERE v.volume_id = 'vol-ct-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    // The same operation re-running its intent persist (a replayed
    // meta.operation_id) must be an idempotent success, not a Conflict
    // against its own earlier materialization.
    let replay = repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-ct-replay"),
            true,
            None,
        )
        .await
        .unwrap();
    assert!(!replay.created, "replay must not report a fresh creation");

    // Nothing was written the second time.
    let (updated_at_2, vds_requested_at_2): (String, String) = sqlx::query_as(
        "SELECT v.updated_at, vds.requested_at FROM volumes v \
         JOIN volume_desired_state vds ON v.volume_id = vds.volume_id \
         WHERE v.volume_id = 'vol-ct-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(updated_at, updated_at_2, "replay must not rewrite volumes");
    assert_eq!(
        vds_requested_at, vds_requested_at_2,
        "replay must not rewrite the VDS intent row"
    );
}

#[tokio::test]
async fn test_materialize_clone_target_replay_with_reshaped_target_fails_closed() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 2048).await;

    repo.materialize_clone_target(
        &ResourceId::new("vol-ct-src").unwrap(),
        &clone_target_spec("vol-ct-dst", "op-ct-reshaped"),
        false,
        None,
    )
    .await
    .unwrap();

    // The target row no longer matches this operation's shape (e.g. it
    // was resized, or a foreign request owns the id): the replay must
    // fail closed rather than silently claim idempotent success.
    sqlx::query("UPDATE volumes SET capacity_bytes = 999 WHERE volume_id = 'vol-ct-dst'")
        .execute(&pool)
        .await
        .unwrap();

    match repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-ct-reshaped"),
            true,
            None,
        )
        .await
    {
        Err(StoreError::Conflict { .. }) => {}
        other => panic!("expected Conflict, got {:?}", other.map(|_| ())),
    }
}

/// #979 finding 2: a shape-identical target is only this operation's own
/// earlier materialization when its VDS row names this operation. Another
/// operation that materialized the same source -> target (for example after
/// the first operation's target was refused and discarded) must never be
/// adopted by a replay, or that replay could later delete the other
/// operation's target.
#[tokio::test]
async fn test_materialize_clone_target_replay_requires_operation_ownership() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 2048).await;

    let first = repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-owner-a"),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(first.created);

    // A different operation with the same shape must fail closed.
    match repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-owner-b"),
            true,
            None,
        )
        .await
    {
        Err(StoreError::Conflict { reason, .. }) => {
            assert!(
                reason.contains("not owned by this operation"),
                "the refusal must name ownership: {reason}"
            );
        }
        other => panic!("expected ownership Conflict, got {:?}", other.map(|_| ())),
    }
    let owner: Option<String> = sqlx::query_scalar(
        "SELECT clone_operation_id FROM volume_desired_state WHERE volume_id = 'vol-ct-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(owner.as_deref(), Some("op-owner-a"));

    // The same operation's replay is still an idempotent success.
    let replay = repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-owner-a"),
            true,
            None,
        )
        .await
        .unwrap();
    assert!(!replay.created);

    // A pre-0091 row with no recorded owner is deliberately not adoptable.
    sqlx::query(
        "UPDATE volume_desired_state SET clone_operation_id = NULL \
         WHERE volume_id = 'vol-ct-dst'",
    )
    .execute(&pool)
    .await
    .unwrap();
    match repo
        .materialize_clone_target(
            &ResourceId::new("vol-ct-src").unwrap(),
            &clone_target_spec("vol-ct-dst", "op-owner-a"),
            true,
            None,
        )
        .await
    {
        Err(StoreError::Conflict { reason, .. }) => {
            assert!(reason.contains("not owned by this operation"), "{reason}");
        }
        other => panic!(
            "expected legacy ownership Conflict, got {:?}",
            other.map(|_| ())
        ),
    }
}

/// #979: 0091 and 0093 are additive. Stage the real migrations through 0090,
/// seed a clone target and an operation the way the pre-change code did, then
/// let the full migrator apply 0091/0093 on top. Both columns must appear and
/// every existing row must take the fail-closed defaults (NULL owner, 0
/// dispatch attempts).
#[tokio::test]
async fn migrations_0091_and_0093_apply_to_an_existing_database() {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    const PRE_0091_CEILING: u64 = 90;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > PRE_0091_CEILING {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!(
        "sqlite://{}",
        dir.path().join("clone-identity.db").display()
    );
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");

    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("build pre-0091 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0090");

    let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("max applied version");
    assert_eq!(
        applied, PRE_0091_CEILING as i64,
        "the fixture must stop at the pre-0091 ceiling (0090)"
    );

    seed_clone_source_volume(&pool, "vol-legacy-src", 2048).await;
    seed_clone_source_volume(&pool, "vol-legacy-dst", 2048).await;
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, clone_source_volume_id) \
         VALUES ('vol-legacy-dst', 7, 'vol-legacy-src')",
    )
    .execute(&pool)
    .await
    .expect("seed a pre-0091 clone target");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-legacy-clone', 'idem-op-legacy-clone', 'volume', 'vol-legacy-dst', \
                 'CloneVolume', 'Failed')",
    )
    .execute(&pool)
    .await
    .expect("seed a pre-0093 operation");

    crate::migrator(None)
        .await
        .expect("build full migrator")
        .run(&pool)
        .await
        .expect("apply 0091/0093 to a populated 0090 database");

    let owner: Option<String> = sqlx::query_scalar(
        "SELECT clone_operation_id FROM volume_desired_state WHERE volume_id = 'vol-legacy-dst'",
    )
    .fetch_one(&pool)
    .await
    .expect("the cloned column must exist and existing rows read NULL");
    assert_eq!(owner, None, "existing rows keep a NULL owner");

    let attempts: i64 = sqlx::query_scalar(
        "SELECT dispatch_attempts FROM operations WHERE operation_id = 'op-legacy-clone'",
    )
    .fetch_one(&pool)
    .await
    .expect("0093 must add dispatch_attempts with a fail-closed default");
    assert_eq!(attempts, 0, "pre-0093 operations keep 0 attempts");
}

/// Build a temp-file SQLite pool with the same pragma profile as prod
/// (WAL, busy_timeout) — the same shape as the BFF quota-race suite.
/// The in-memory `TestDb` pool cannot express the cross-connection write
/// locking these tests pin (an in-memory database has no WAL mode, and a
/// second connection's access during an open write transaction blocks
/// without a busy handler). The returned `TempDir` owns the database
/// files — bind it for the test's duration (`_dir`); it is returned
/// FIRST so it drops LAST, after the pool's connections close, and
/// cleans up on scope exit — no pid-suffixed temp dirs accumulate
/// under /tmp.
async fn clone_race_test_pool() -> (tempfile::TempDir, StorePool) {
    use std::str::FromStr as _;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("test.db").display());
    let opts = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(opts)
        .await
        .unwrap();
    run_migrations(&pool, None).await.unwrap();
    (dir, pool)
}

/// The #384 race, pinned at the store tier: two concurrent
/// materializations of the SAME target id — exactly one wins, the loser
/// fails closed with Conflict (red/green: with the old DO UPDATE upsert
/// both would succeed and the last writer would silently reshape the
/// row).
#[tokio::test]
async fn test_concurrent_materialize_clone_target_exactly_one_wins() {
    let (_dir, pool) = clone_race_test_pool().await;
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 1024).await;

    let a = {
        let repo = repo.clone();
        let source = ResourceId::new("vol-ct-src").unwrap();
        let spec = clone_target_spec("vol-ct-dst", "op-ct-race-a");
        tokio::spawn(async move {
            repo.materialize_clone_target(&source, &spec, false, None)
                .await
        })
    };
    let b = {
        let repo = repo.clone();
        let source = ResourceId::new("vol-ct-src").unwrap();
        let spec = clone_target_spec("vol-ct-dst", "op-ct-race-b");
        tokio::spawn(async move {
            repo.materialize_clone_target(&source, &spec, false, None)
                .await
        })
    };

    let results = vec![a.await.unwrap(), b.await.unwrap()];
    let winners = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(winners, 1, "exactly one materialization must win");
    for result in &results {
        match result {
            Ok(outcome) => assert!(outcome.created),
            Err(StoreError::Conflict { id, .. }) => assert_eq!(id, "vol-ct-dst"),
            other => panic!(
                "race loser must be a Conflict, got {:?}",
                other.as_ref().map(|_| ())
            ),
        }
    }

    // Exactly one target row exists, carrying the winner's (only) shape.
    let (count, capacity): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), MAX(capacity_bytes) FROM volumes WHERE volume_id = 'vol-ct-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    assert_eq!(capacity, 1024);
}

/// Source-read freshness (#384 premise (c)): the source row is read
/// INSIDE the `BEGIN IMMEDIATE` transaction, under the same RESERVED
/// lock that guards the target insert. A resize (the resize executor's
/// direct `UPDATE volumes SET capacity_bytes`) that commits while the
/// clone's transaction is starting must be visible to the in-tx read —
/// the target can no longer be shaped from a stale capacity.
#[tokio::test]
async fn test_materialize_clone_target_reads_source_under_write_lock() {
    let (_dir, pool) = clone_race_test_pool().await;
    let repo = DesiredStateRepository::new(pool.clone());
    seed_clone_source_volume(&pool, "vol-ct-src", 1024).await;

    // Hold a write transaction that resizes the source, uncommitted.
    let mut resize_tx = pool.begin_with("BEGIN IMMEDIATE;").await.unwrap();
    sqlx::query("UPDATE volumes SET capacity_bytes = 8192 WHERE volume_id = 'vol-ct-src'")
        .execute(&mut *resize_tx)
        .await
        .unwrap();

    // The clone's BEGIN IMMEDIATE cannot start while the resize holds
    // the RESERVED lock; it must wait and then read the committed
    // (post-resize) source. With the old read-outside-the-transaction
    // shape, this read would return the pre-resize snapshot (1024) and
    // the target would silently carry the stale size. The capacity
    // assert below is the actual discriminator — the clone's
    // not-finished outcome holds either way (the old shape's write
    // still blocked on the RESERVED lock); only the capacity value
    // distinguishes stale-snapshot from locked-fresh read.
    let clone = {
        let repo = repo.clone();
        let source = ResourceId::new("vol-ct-src").unwrap();
        let spec = clone_target_spec("vol-ct-dst", "op-ct-lock");
        tokio::spawn(async move {
            repo.materialize_clone_target(&source, &spec, false, None)
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !clone.is_finished(),
        "the clone must block on the write lock, not read a stale snapshot"
    );

    resize_tx.commit().await.unwrap();
    clone.await.unwrap().unwrap();

    let capacity: i64 =
        sqlx::query_scalar("SELECT capacity_bytes FROM volumes WHERE volume_id = 'vol-ct-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        capacity, 8192,
        "the target must be shaped from the post-resize source capacity"
    );
}

// ── #979: discard an unmaterialized clone target on a deterministic refusal ─

/// Materialize the clone target and journal the `CloneVolume` operation the
/// orchestrator would terminalize.
async fn seed_clone_refusal(
    pool: &StorePool,
    operation_id: &str,
    source: &str,
    target: &str,
) -> OperationRepository {
    seed_clone_source_volume(pool, source, 10_737_418_240).await;
    DesiredStateRepository::new(pool.clone())
        .materialize_clone_target(
            &ResourceId::new(source).unwrap(),
            &clone_target_spec(target, operation_id),
            false,
            None,
        )
        .await
        .unwrap();

    let operation_repo = OperationRepository::new(pool.clone());
    operation_repo
        .create_or_get(&OperationCreateInput {
            operation_id: chv_controlplane_types::domain::OperationId::new(operation_id).unwrap(),
            idempotency_key: format!("CloneVolume:node-clone-a:{target}:7:source={source}"),
            resource_kind: chv_controlplane_types::domain::ResourceKind::Volume,
            resource_id: Some(ResourceId::new(target).unwrap()),
            operation_type: "CloneVolume".into(),
            status: chv_controlplane_types::domain::OperationStatus::Pending,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(7)),
            observed_generation: None,
            correlation_id: Some(format!("source={source}")),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    // The orchestrator increments this before every agent RPC; a
    // first-dispatch refusal is the case the discard is allowed to act on.
    sqlx::query("UPDATE operations SET dispatch_attempts = 1 WHERE operation_id = ?")
        .bind(operation_id)
        .execute(pool)
        .await
        .unwrap();
    operation_repo
}

fn clone_refusal_update(operation_id: &str, code: &str) -> OperationStatusUpdateInput {
    OperationStatusUpdateInput {
        operation_id: chv_controlplane_types::domain::OperationId::new(operation_id).unwrap(),
        status: chv_controlplane_types::domain::OperationStatus::Failed,
        error_code: Some(code.into()),
        error_message: Some("clone refused before publish".into()),
        observed_generation: None,
        updated_by: Some("orchestrator".into()),
        updated_unix_ms: 2000,
    }
}

#[tokio::test]
async fn test_complete_clone_refusal_discards_unmaterialized_target() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let operation_repo = seed_clone_refusal(&pool, "op-979", "vol-979-src", "vol-979-dst").await;
    let discard = CloneTargetDiscard {
        volume_id: "vol-979-dst",
        source_volume_id: "vol-979-src",
        desired_generation: 7,
    };
    let update = clone_refusal_update("op-979", "RESOURCE_EXHAUSTED");

    let owner: Option<String> = sqlx::query_scalar(
        "SELECT clone_operation_id FROM volume_desired_state WHERE volume_id = 'vol-979-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        owner.as_deref(),
        Some("op-979"),
        "the target must record its creating operation"
    );

    let completion = operation_repo
        .complete_clone_refusal_and_discard_target(&update, &discard)
        .await
        .unwrap();
    assert!(completion.status_applied, "the terminal write must land");
    assert!(completion.target_discarded, "the target row must be gone");
    assert_eq!(
        completion.retention, None,
        "a discarded target has no retention reason"
    );

    let target: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-979-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let vds: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_desired_state WHERE volume_id = 'vol-979-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        target, 0,
        "the unmaterialized target volumes row must be gone"
    );
    assert_eq!(vds, 0, "its desired-state intent must cascade away");

    let source: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-979-src'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(source, 1, "the source volume must be untouched");

    let (status, code, completed_at): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, error_code, completed_at FROM operations WHERE operation_id = 'op-979'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("RESOURCE_EXHAUSTED"));
    assert!(completed_at.is_some(), "the operation must be terminal");

    // Idempotent replay: nothing applies and nothing errors.
    let replay = operation_repo
        .complete_clone_refusal_and_discard_target(&update, &discard)
        .await
        .unwrap();
    assert!(!replay.status_applied);
    assert!(!replay.target_discarded);

    // The discarded id is reusable by the same target materialization.
    let retry = DesiredStateRepository::new(pool.clone())
        .materialize_clone_target(
            &ResourceId::new("vol-979-src").unwrap(),
            &clone_target_spec("vol-979-dst", "op-979-retry"),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(retry.created, "a same-id retry must materialize the target");
}

#[tokio::test]
async fn test_complete_clone_refusal_keeps_a_guarded_target() {
    let cases = [
        "vds-points-at-another-source",
        "vds-owned-by-another-operation",
        "child-clone-intent-exists",
        "live-dependent-clone-operation",
        "other-volume-operation-running",
        "other-volume-operation-succeeded",
        "operation-redispatched",
        "operation-dispatch-history-unknown",
        "target-has-observed-state",
        "vds-generation-differs",
        "operation-code-mismatch",
        "operation-already-succeeded",
    ];

    for case in cases {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let operation_id = format!("op-979-{case}");
        let operation_repo =
            seed_clone_refusal(&pool, &operation_id, "vol-ct-src", "vol-ct-dst").await;
        let discard = CloneTargetDiscard {
            volume_id: "vol-ct-dst",
            source_volume_id: "vol-ct-src",
            desired_generation: 7,
        };

        match case {
            "vds-points-at-another-source" => {
                sqlx::query(
                    "UPDATE volume_desired_state SET clone_source_volume_id = 'vol-ct-other' \
                     WHERE volume_id = 'vol-ct-dst'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "vds-owned-by-another-operation" => {
                sqlx::query(
                    "UPDATE volume_desired_state SET clone_operation_id = 'op-ct-other' \
                     WHERE volume_id = 'vol-ct-dst'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "child-clone-intent-exists" => {
                seed_clone_source_volume(&pool, "vol-ct-child", 1024).await;
                sqlx::query(
                    "INSERT INTO volume_desired_state \
                     (volume_id, desired_generation, clone_source_volume_id) \
                     VALUES ('vol-ct-child', 1, 'vol-ct-dst')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "live-dependent-clone-operation" => {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status, correlation_id) \
                     VALUES ('op-ct-dependent', 'idem-op-ct-dependent', 'volume', 'vol-ct-grandchild', \
                             'CloneVolume', 'Accepted', 'source=vol-ct-dst')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "other-volume-operation-running" => {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status) \
                     VALUES ('op-ct-other-running', 'idem-op-ct-other-running', 'volume', 'vol-ct-dst', \
                             'SnapshotVolume', 'Running')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "other-volume-operation-succeeded" => {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status) \
                     VALUES ('op-ct-other-succeeded', 'idem-op-ct-other-succeeded', 'volume', 'vol-ct-dst', \
                             'ResizeVolume', 'Succeeded')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "operation-redispatched" => {
                sqlx::query("UPDATE operations SET dispatch_attempts = 2 WHERE operation_id = ?")
                    .bind(&operation_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "operation-dispatch-history-unknown" => {
                sqlx::query("UPDATE operations SET dispatch_attempts = 0 WHERE operation_id = ?")
                    .bind(&operation_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "target-has-observed-state" => {
                sqlx::query(
                    "INSERT INTO volume_observed_state \
                     (volume_id, observed_generation, runtime_status) \
                     VALUES ('vol-ct-dst', 7, 'Available')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "vds-generation-differs" => {
                sqlx::query(
                    "UPDATE volume_desired_state SET desired_generation = 8 \
                     WHERE volume_id = 'vol-ct-dst'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "operation-code-mismatch" => {
                sqlx::query(
                    "UPDATE operations SET status = 'Failed', error_code = 'INTERNAL' \
                     WHERE operation_id = ?",
                )
                .bind(&operation_id)
                .execute(&pool)
                .await
                .unwrap();
            }
            "operation-already-succeeded" => {
                sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = ?")
                    .bind(&operation_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            other => panic!("unhandled case {other}"),
        }

        let update = clone_refusal_update(&operation_id, "RESOURCE_EXHAUSTED");
        let completion = operation_repo
            .complete_clone_refusal_and_discard_target(&update, &discard)
            .await
            .unwrap();

        assert!(
            !completion.target_discarded,
            "{case}: every guard must keep the target row"
        );
        let expected_retention = match case {
            "operation-redispatched" => CloneRetentionReason::Redispatched,
            "operation-dispatch-history-unknown" => CloneRetentionReason::UnknownDispatchHistory,
            "child-clone-intent-exists"
            | "live-dependent-clone-operation"
            | "other-volume-operation-running"
            | "other-volume-operation-succeeded" => CloneRetentionReason::Dependent,
            _ => CloneRetentionReason::Guarded,
        };
        assert_eq!(
            completion.retention,
            Some(expected_retention),
            "{case}: the retention reason must name the blocking guard"
        );
        if !matches!(
            case,
            "operation-code-mismatch" | "operation-already-succeeded"
        ) {
            assert!(
                completion.status_applied,
                "{case}: the operation must still become terminal"
            );
        }
        let (operation_status,): (String,) =
            sqlx::query_as("SELECT status FROM operations WHERE operation_id = ?")
                .bind(&operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            matches!(operation_status.as_str(), "Failed" | "Succeeded"),
            "{case}: the operation must be terminal, got {operation_status}"
        );
        let target: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-ct-dst'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let vds: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_desired_state WHERE volume_id = 'vol-ct-dst'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(target, 1, "{case}: the target row must be retained");
        assert_eq!(vds, 1, "{case}: the VDS row must be retained");
    }
}

/// #979 round 2: only the operation's FIRST dispatch can prove the refusal
/// preceded any publish. `CLONE_CAPACITY` on a single dispatch discards; the
/// same code after a re-dispatch retains (a prior attempt may have published
/// the artifact, which is exactly what consumed the capacity — #959). A
/// terminal unsuccessful sibling operation on the target does not fence the
/// discard.
#[tokio::test]
async fn test_complete_clone_refusal_requires_a_single_dispatch() {
    // First dispatch: discard is safe even for the legacy capacity code,
    // and an older Failed operation on the target does not block it.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let operation_repo =
            seed_clone_refusal(&pool, "op-979-once", "vol-979-src", "vol-979-dst").await;
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES ('op-979-old-failure', 'idem-op-979-old-failure', 'volume', 'vol-979-dst', \
                     'SnapshotVolume', 'Failed')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let discard = CloneTargetDiscard {
            volume_id: "vol-979-dst",
            source_volume_id: "vol-979-src",
            desired_generation: 7,
        };

        let completion = operation_repo
            .complete_clone_refusal_and_discard_target(
                &clone_refusal_update("op-979-once", "CLONE_CAPACITY"),
                &discard,
            )
            .await
            .unwrap();
        assert!(completion.status_applied);
        assert!(
            completion.target_discarded,
            "a first-dispatch capacity refusal is provably pre-publish"
        );
        assert_eq!(completion.retention, None);
        let target: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-979-dst'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(target, 0);
    }

    // Re-dispatch: the same refusal code is ambiguous and must retain.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let operation_repo =
            seed_clone_refusal(&pool, "op-979-twice", "vol-979-src", "vol-979-dst").await;
        sqlx::query(
            "UPDATE operations SET dispatch_attempts = 2 WHERE operation_id = 'op-979-twice'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let discard = CloneTargetDiscard {
            volume_id: "vol-979-dst",
            source_volume_id: "vol-979-src",
            desired_generation: 7,
        };

        let completion = operation_repo
            .complete_clone_refusal_and_discard_target(
                &clone_refusal_update("op-979-twice", "CLONE_CAPACITY"),
                &discard,
            )
            .await
            .unwrap();
        assert!(
            completion.status_applied,
            "the operation must still terminalise"
        );
        assert!(
            !completion.target_discarded,
            "a re-dispatched refusal may follow a publish"
        );
        assert_eq!(
            completion.retention,
            Some(CloneRetentionReason::Redispatched)
        );
        let (status, attempts): (String, i64) = sqlx::query_as(
            "SELECT status, dispatch_attempts FROM operations WHERE operation_id = 'op-979-twice'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Failed");
        assert_eq!(attempts, 2);
        let target: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-979-dst'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(target, 1, "the ambiguous target must be retained");
    }
}

/// #990: mark a seeded clone target's operation terminal-Failed and
/// re-dispatched so the operator reclaim is eligible.
async fn mark_reclaimable(pool: &StorePool, operation_id: &str) {
    sqlx::query(
        "UPDATE operations SET status = 'Failed', error_code = 'CLONE_CAPACITY', \
         error_message = 'clone refused after re-dispatch', dispatch_attempts = 2 \
         WHERE operation_id = ?",
    )
    .bind(operation_id)
    .execute(pool)
    .await
    .unwrap();
}

fn reclaim_input<'a>(operation_id: &'a str) -> ReclaimCloneTarget<'a> {
    ReclaimCloneTarget {
        volume_id: "vol-990-dst",
        source_volume_id: "vol-990-src",
        clone_operation_id: operation_id,
        desired_generation: 7,
        actor: "admin-990",
        now_unix_ms: 3000,
        audit_operation_id: None,
    }
}

#[tokio::test]
async fn test_complete_reclaimed_clone_target_deletes_and_audits_in_one_tx() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = seed_clone_refusal(&pool, "op-990", "vol-990-src", "vol-990-dst").await;
    mark_reclaimable(&pool, "op-990").await;

    let outcome = repo
        .complete_reclaimed_clone_target(&reclaim_input("op-990"))
        .await
        .unwrap();
    let audit_id = match outcome {
        ReclaimCloneTargetOutcome::Reclaimed { audit_operation_id } => audit_operation_id,
        other => panic!("expected Reclaimed, got {other:?}"),
    };

    let volume_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-dst'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let vds_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_desired_state WHERE volume_id = 'vol-990-dst'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(volume_rows, 0, "the target must be gone from volumes");
    assert_eq!(
        vds_rows, 0,
        "the target must be gone from volume_desired_state"
    );
    let source: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-src'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(source, 1, "the source must be untouched");

    let audit: (String, String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT operation_type, status, requested_by, resource_id, correlation_id \
         FROM operations WHERE operation_id = ?",
    )
    .bind(&audit_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit.0, "ReclaimCloneTarget");
    assert_eq!(audit.1, "Succeeded");
    assert_eq!(audit.2, "admin-990");
    assert_eq!(audit.3.as_deref(), Some("vol-990-dst"));
    assert_eq!(audit.4.as_deref(), Some("reclaim_of=op-990"));

    // Replay finds the target gone and writes no second audit row.
    let replay = repo
        .complete_reclaimed_clone_target(&reclaim_input("op-990"))
        .await
        .unwrap();
    assert!(matches!(replay, ReclaimCloneTargetOutcome::Retained(_)));
    let audit_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'ReclaimCloneTarget'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        audit_rows, 1,
        "a replay must not journal a second audit row"
    );

    // The reclaimed id is reusable by a fresh clone operation.
    let retry = DesiredStateRepository::new(pool.clone())
        .materialize_clone_target(
            &ResourceId::new("vol-990-src").unwrap(),
            &clone_target_spec("vol-990-dst", "op-990-fresh"),
            false,
            None,
        )
        .await
        .unwrap();
    assert!(
        retry.created,
        "a fresh clone operation must be able to reuse the reclaimed id"
    );
}

#[tokio::test]
async fn test_complete_reclaimed_clone_target_guard_matrix_retains_everything() {
    let cases = [
        "operation-still-running",
        "single-dispatch",
        "source-mismatch",
        "vds-generation-differs",
        "target-has-observed-state",
        "child-clone-intent-exists",
        "live-dependent-clone-operation",
        "other-volume-operation-running",
    ];

    for case in cases {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        let operation_id = format!("op-990-{case}");
        let repo = seed_clone_refusal(&pool, &operation_id, "vol-990-src", "vol-990-dst").await;
        mark_reclaimable(&pool, &operation_id).await;
        let mut input = reclaim_input(&operation_id);

        match case {
            "operation-still-running" => {
                sqlx::query("UPDATE operations SET status = 'Running' WHERE operation_id = ?")
                    .bind(&operation_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "single-dispatch" => {
                sqlx::query("UPDATE operations SET dispatch_attempts = 1 WHERE operation_id = ?")
                    .bind(&operation_id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "source-mismatch" => input.source_volume_id = "vol-990-other",
            // #990 review: the retaining clone wrote VDS generation 7; a row
            // advanced to 8 is a later incarnation and must not be deleted as
            // the old one (#979's generation guard).
            "vds-generation-differs" => {
                sqlx::query(
                    "UPDATE volume_desired_state SET desired_generation = 8 \
                     WHERE volume_id = 'vol-990-dst'",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "target-has-observed-state" => {
                sqlx::query(
                    "INSERT INTO volume_observed_state \
                     (volume_id, observed_generation, runtime_status) \
                     VALUES ('vol-990-dst', 7, 'Available')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "child-clone-intent-exists" => {
                seed_clone_source_volume(&pool, "vol-990-child", 1024).await;
                sqlx::query(
                    "INSERT INTO volume_desired_state \
                     (volume_id, desired_generation, clone_source_volume_id) \
                     VALUES ('vol-990-child', 8, 'vol-990-dst')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "live-dependent-clone-operation" => {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status, correlation_id) \
                     VALUES ('op-990-dependent', 'idem-op-990-dependent', 'volume', \
                             'vol-990-child', 'CloneVolume', 'Running', 'source=vol-990-dst')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            "other-volume-operation-running" => {
                sqlx::query(
                    "INSERT INTO operations \
                     (operation_id, idempotency_key, resource_kind, resource_id, \
                      operation_type, status) \
                     VALUES ('op-990-other', 'idem-op-990-other', 'volume', \
                             'vol-990-dst', 'ResizeVolume', 'Pending')",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            _ => unreachable!(),
        }

        let outcome = repo.complete_reclaimed_clone_target(&input).await.unwrap();
        assert!(
            matches!(outcome, ReclaimCloneTargetOutcome::Retained(_)),
            "{case}: expected retention, got {outcome:?}"
        );
        let target: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM volumes WHERE volume_id = 'vol-990-dst'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(target, 1, "{case}: the target must be retained");
        let audits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM operations WHERE operation_type = 'ReclaimCloneTarget'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(audits, 0, "{case}: no audit row may be written");
    }
}

#[tokio::test]
async fn test_complete_reclaimed_clone_target_lost_race_audits_once() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = seed_clone_refusal(&pool, "op-990-race", "vol-990-src", "vol-990-dst").await;
    mark_reclaimable(&pool, "op-990-race").await;

    let input = reclaim_input("op-990-race");
    let a = repo.complete_reclaimed_clone_target(&input);
    let b = repo.complete_reclaimed_clone_target(&input);
    let (a, b) = tokio::join!(a, b);
    let a = a.unwrap();
    let b = b.unwrap();
    let reclaimed = usize::from(matches!(a, ReclaimCloneTargetOutcome::Reclaimed { .. }))
        + usize::from(matches!(b, ReclaimCloneTargetOutcome::Reclaimed { .. }));
    assert_eq!(reclaimed, 1, "exactly one racer may reclaim: {a:?} {b:?}");
    let audits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_type = 'ReclaimCloneTarget'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audits, 1, "the lost race must not journal a second audit");
}

/// #979 round 2: the dispatch counter increments per attempt and retry
/// scheduling never resets it.
#[tokio::test]
async fn test_record_dispatch_attempt_increments_and_retry_preserves_it() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    let operation_id = OperationId::new("op-979-attempts").unwrap();
    repo.create_or_get(&OperationCreateInput {
        operation_id: operation_id.clone(),
        idempotency_key: "idem-op-979-attempts".into(),
        resource_kind: chv_controlplane_types::domain::ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-979-attempts").unwrap()),
        operation_type: "CloneVolume".into(),
        status: chv_controlplane_types::domain::OperationStatus::Accepted,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(1)),
        observed_generation: None,
        correlation_id: Some("source=vol-979-src".into()),
        requested_unix_ms: 1000,
    })
    .await
    .unwrap();

    async fn attempts(pool: &StorePool) -> i64 {
        sqlx::query_scalar("SELECT dispatch_attempts FROM operations WHERE operation_id = $1")
            .bind("op-979-attempts")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    assert_eq!(attempts(&pool).await, 0);
    repo.record_dispatch_attempt(&operation_id).await.unwrap();
    assert_eq!(attempts(&pool).await, 1);

    repo.mark_for_retry(
        &operation_id,
        0,
        "2026-01-01T00:00:01Z",
        "core-managed operation is still executing on the node",
        2000,
    )
    .await
    .unwrap();
    assert_eq!(
        attempts(&pool).await,
        1,
        "retry scheduling must not reset the dispatch counter"
    );

    repo.record_dispatch_attempt(&operation_id).await.unwrap();
    let (status, attempts): (String, i64) =
        sqlx::query_as("SELECT status, dispatch_attempts FROM operations WHERE operation_id = $1")
            .bind("op-979-attempts")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "RetryPending");
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn test_set_vm_resources_stale_vs_not_found() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    // First, create a VM with generation 5
    let vm_input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-res-test").unwrap(),
        node_id: None,
        display_name: "res-test".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(5),
        desired_status: Some("Running".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("on".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };
    repo.upsert_vm(&vm_input, None).await.unwrap();

    // Stale generation → StaleGeneration error
    let stale_patch = VmResourcesPatchInput {
        vm_id: ResourceId::new("vm-res-test").unwrap(),
        cpu_count: Some(4),
        memory_bytes: None,
        desired_generation: Generation::new(3),
        requested_by: Some("test".to_string()),
        target_node_id: None,
        requested_unix_ms: 2000,
    };
    match repo.set_vm_resources(&stale_patch, None).await {
        Err(StoreError::StaleGeneration { entity, .. }) => {
            assert_eq!(entity, "vm");
        }
        other => panic!("Expected StaleGeneration, got {:?}", other),
    }

    // Non-existent VM → NotFound error
    let missing_patch = VmResourcesPatchInput {
        vm_id: ResourceId::new("vm-nonexistent").unwrap(),
        cpu_count: Some(4),
        memory_bytes: None,
        desired_generation: Generation::new(10),
        requested_by: Some("test".to_string()),
        target_node_id: None,
        requested_unix_ms: 2000,
    };
    match repo.set_vm_resources(&missing_patch, None).await {
        Err(StoreError::NotFound { entity, .. }) => {
            assert_eq!(entity, "vm");
        }
        other => panic!("Expected NotFound, got {:?}", other),
    }
}

/// #1202: VM metadata patches commit the `vms` projection, the desired-state
/// generation and the audit outbox atomically, preserve untouched fields,
/// refuse stale generations without partial writes, and treat delete
/// tombstones as not found.
#[tokio::test]
async fn test_set_vm_metadata_atomic_cas_clear_and_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-meta-cas").unwrap();
    repo.upsert_vm(
        &VmDesiredStateInput {
            vm_id: vm_id.clone(),
            node_id: None,
            display_name: "vm-meta-cas".into(),
            tenant_id: None,
            placement_policy: None,
            desired_generation: Generation::new(5),
            desired_status: Some("Running".into()),
            requested_by: Some("tester".into()),
            updated_by: Some("tester".into()),
            target_node_id: None,
            cpu_count: Some(2),
            memory_bytes: Some(1024),
            image_ref: Some("img".into()),
            boot_mode: None,
            desired_power_state: Some("Running".into()),
            vsock_enabled: None,
            balloon: None,
            platform_uuid: None,
            boot_order: None,
            requested_unix_ms: 1_000,
            boot: None,
        },
        None,
    )
    .await
    .unwrap();

    let audit = test_audit_insert("ob-vm-meta", "UpdateVmMetadata", "vm", "vm-meta-cas");
    let mut labels = std::collections::BTreeMap::new();
    labels.insert("tier".into(), "web".into());
    labels.insert("env".into(), "prod".into());
    repo.set_vm_metadata(
        &VmMetadataPatchInput {
            vm_id: vm_id.clone(),
            display_name: Some("Web Frontend".into()),
            description: Some(Some("primary node".into())),
            labels: Some(labels),
            desired_generation: Generation::new(6),
            requested_by: Some("u-operator".into()),
            target_node_id: None,
            requested_unix_ms: 2_000,
        },
        Some(&audit),
    )
    .await
    .unwrap();

    let (name, description, stored_labels): (String, Option<String>, String) = sqlx::query_as(
        "SELECT display_name, description, labels FROM vms WHERE vm_id = 'vm-meta-cas'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(name, "Web Frontend");
    assert_eq!(description.as_deref(), Some("primary node"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stored_labels).unwrap(),
        serde_json::json!({"env": "prod", "tier": "web"})
    );
    let (generation, updated_by): (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, updated_by FROM vm_desired_state WHERE vm_id = 'vm-meta-cas'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 6);
    assert_eq!(updated_by.as_deref(), Some("u-operator"));
    let (outbox_id,): (String,) = sqlx::query_as("SELECT outbox_id FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_id, "ob-vm-meta");

    // Description-only clear leaves display_name/labels intact.
    repo.set_vm_metadata(
        &VmMetadataPatchInput {
            vm_id: vm_id.clone(),
            display_name: None,
            description: Some(None),
            labels: None,
            desired_generation: Generation::new(7),
            requested_by: Some("u-operator".into()),
            target_node_id: None,
            requested_unix_ms: 3_000,
        },
        None,
    )
    .await
    .unwrap();
    let (name, description, stored_labels): (String, Option<String>, String) = sqlx::query_as(
        "SELECT display_name, description, labels FROM vms WHERE vm_id = 'vm-meta-cas'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(name, "Web Frontend");
    assert_eq!(description, None);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stored_labels).unwrap(),
        serde_json::json!({"env": "prod", "tier": "web"})
    );

    // A stale generation must not partially write the projection.
    let error = repo
        .set_vm_metadata(
            &VmMetadataPatchInput {
                vm_id: vm_id.clone(),
                display_name: Some("Stale Write".into()),
                description: Some(Some("must not land".into())),
                labels: Some(Default::default()),
                desired_generation: Generation::new(6),
                requested_by: Some("u-operator".into()),
                target_node_id: None,
                requested_unix_ms: 4_000,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        StoreError::StaleGeneration { entity: "vm", .. }
    ));
    let (name, description, stored_labels): (String, Option<String>, String) = sqlx::query_as(
        "SELECT display_name, description, labels FROM vms WHERE vm_id = 'vm-meta-cas'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        name, "Web Frontend",
        "stale refusal rolls back display_name"
    );
    assert_eq!(description, None, "stale refusal rolls back description");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stored_labels).unwrap(),
        serde_json::json!({"env": "prod", "tier": "web"}),
        "stale refusal rolls back labels"
    );
    let generation: i64 = sqlx::query_scalar(
        "SELECT desired_generation FROM vm_desired_state WHERE vm_id = 'vm-meta-cas'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(generation, 7);

    // Missing VM -> NotFound.
    let missing = repo
        .set_vm_metadata(
            &VmMetadataPatchInput {
                vm_id: ResourceId::new("vm-meta-missing").unwrap(),
                display_name: Some("Nope".into()),
                description: None,
                labels: None,
                desired_generation: Generation::new(1),
                requested_by: None,
                target_node_id: None,
                requested_unix_ms: 5_000,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(missing, StoreError::NotFound { entity: "vm", .. }));

    // A succeeded DeleteVm tombstone is not live -> NotFound, no mutation.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, \
          requested_by, desired_generation, requested_at, created_at, updated_at) \
         VALUES ('op-meta-del', 'idem-op-meta-del', 'vm', 'vm-meta-cas', 'DeleteVm', 'Succeeded', \
                 'tester', 8, strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'), strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    let tombstoned = repo
        .set_vm_metadata(
            &VmMetadataPatchInput {
                vm_id: vm_id.clone(),
                display_name: Some("After Delete".into()),
                description: None,
                labels: None,
                desired_generation: Generation::new(9),
                requested_by: None,
                target_node_id: None,
                requested_unix_ms: 6_000,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        tombstoned,
        StoreError::NotFound { entity: "vm", .. }
    ));
    let name: String =
        sqlx::query_scalar("SELECT display_name FROM vms WHERE vm_id = 'vm-meta-cas'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(name, "Web Frontend");
}

/// #1202: an agent desired-state fragment re-applied after a rename must not
/// reset operator display_name/description/labels to the fragment VM ID or
/// clobber the metadata; the stale-generation refusal also leaves metadata
/// untouched while a newer fragment still preserves it.
#[tokio::test]
async fn test_vm_fragment_reconcile_preserves_operator_metadata() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-meta', 'h', 'h')")
        .execute(&pool)
        .await
        .unwrap();
    let node_id = NodeId::new("n-meta").unwrap();
    let fragment = |generation: u64| VmDesiredStateInput {
        vm_id: ResourceId::new("vm-reconcile-meta").unwrap(),
        node_id: Some(node_id.clone()),
        display_name: "vm-reconcile-meta".into(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(generation),
        desired_status: None,
        requested_by: Some("agent".into()),
        updated_by: None,
        target_node_id: Some(node_id.clone()),
        cpu_count: Some(2),
        memory_bytes: Some(2048),
        image_ref: Some("img".into()),
        boot_mode: None,
        desired_power_state: Some("Running".into()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: generation as i64 * 1_000,
        boot: None,
    };
    repo.upsert_vm(&fragment(1), None).await.unwrap();
    repo.set_vm_metadata(
        &VmMetadataPatchInput {
            vm_id: ResourceId::new("vm-reconcile-meta").unwrap(),
            display_name: Some("Operator Name".into()),
            description: Some(Some("operator description".into())),
            labels: Some(std::collections::BTreeMap::from([(
                "tier".to_string(),
                "web".to_string(),
            )])),
            desired_generation: Generation::new(2),
            requested_by: Some("u-operator".into()),
            target_node_id: None,
            requested_unix_ms: 2_000,
        },
        None,
    )
    .await
    .unwrap();

    // A newer agent fragment re-applies with the fragment id as display_name.
    repo.upsert_vm(&fragment(3), None).await.unwrap();
    let row: (String, Option<String>, String, i64) = sqlx::query_as(
        "SELECT v.display_name, v.description, v.labels, vds.desired_generation \
         FROM vms v JOIN vm_desired_state vds ON vds.vm_id = v.vm_id \
         WHERE v.vm_id = 'vm-reconcile-meta'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row.0, "Operator Name",
        "fragment must not reset display_name"
    );
    assert_eq!(row.1.as_deref(), Some("operator description"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&row.2).unwrap(),
        serde_json::json!({"tier": "web"})
    );
    assert_eq!(row.3, 3);

    // A stale fragment rolls back and preserves both metadata and generation.
    let stale = repo.upsert_vm(&fragment(2), None).await;
    assert!(matches!(stale, Err(StoreError::StaleGeneration { .. })));
    let row: (String, Option<String>, String, i64) = sqlx::query_as(
        "SELECT v.display_name, v.description, v.labels, vds.desired_generation \
         FROM vms v JOIN vm_desired_state vds ON vds.vm_id = v.vm_id \
         WHERE v.vm_id = 'vm-reconcile-meta'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "Operator Name");
    assert_eq!(row.1.as_deref(), Some("operator description"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&row.2).unwrap(),
        serde_json::json!({"tier": "web"})
    );
    assert_eq!(row.3, 3);
}

/// Fail-closed regression for C4: a row with an undecryptable `enc:`-prefixed
/// credential MUST surface as `None` (with an error log), not as the ciphertext
/// literal. The previous fail-soft behavior wrote `enc:hex...` back into
/// `s3_access_key`/`s3_secret_key`, which the worker passed to the S3 client
/// as a credential — manifesting as opaque AWS auth errors.
#[tokio::test]
async fn decrypt_schedule_row_nulls_undecryptable_credential() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();

    // Insert a schedule row with deliberately-bad ciphertext directly. Bypass
    // the repository's encrypt path so we can simulate a row written by a
    // process running under a different (now-lost) key.
    let bad_ciphertext = "enc:deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    sqlx::query(
        "INSERT INTO backup_schedules ( \
             schedule_id, vm_id, name, cron_expression, retention_count, \
             enabled, s3_access_key, s3_secret_key \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind("sched-c4-regression")
    .bind("vm-x")
    .bind("c4-test")
    .bind("0 0 * * *")
    .bind(1_i64)
    .bind(true)
    .bind(bad_ciphertext)
    .bind(bad_ciphertext)
    .execute(&pool)
    .await
    .expect("insert schedule row");

    // BackupRepository::new picks up the *current* CHV_ENCRYPTION_KEY env.
    // Whatever the test process has, the bad ciphertext will not authenticate
    // under it (or KeyUnavailable / Malformed), so decrypt MUST fail.
    let repo = BackupRepository::new(pool);
    let row = repo
        .get_schedule("sched-c4-regression")
        .await
        .expect("query succeeds")
        .expect("row exists");

    assert!(
        row.s3_access_key.is_none(),
        "fail-closed: undecryptable s3_access_key MUST be None, got {:?}",
        row.s3_access_key
    );
    assert!(
        row.s3_secret_key.is_none(),
        "fail-closed: undecryptable s3_secret_key MUST be None, got {:?}",
        row.s3_secret_key
    );
    // Critically, neither field may equal the ciphertext literal.
    assert_ne!(row.s3_access_key.as_deref(), Some(bad_ciphertext));
    assert_ne!(row.s3_secret_key.as_deref(), Some(bad_ciphertext));
}

/// #655: with no encryption key, creating a schedule that carries S3
/// credentials must fail closed — no plaintext row may be written.
#[tokio::test]
async fn backups_create_schedule_without_key_fails_closed_and_writes_no_row() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = BackupRepository::with_crypto(pool.clone(), CredentialEncryption::without_key());

    let input = BackupScheduleCreateInput {
        vm_id: "vm-fail-closed".to_string(),
        volume_id: None,
        name: "no-key-schedule".to_string(),
        cron_expression: "0 0 * * *".to_string(),
        retention_count: 1,
        retention_days: 7,
        destination: None,
        enabled: true,
        s3_access_key: Some("AKIA-plaintext-access".to_string()),
        s3_secret_key: Some("plaintext-secret".to_string()),
    };

    let err = repo.create_schedule(&input).await.unwrap_err();
    match err {
        StoreError::InvalidConfiguration { reason } => assert!(
            reason.contains("fail-closed"),
            "expected fail-closed reason, got {reason}"
        ),
        other => panic!("expected InvalidConfiguration, got {other:?}"),
    }

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM backup_schedules")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "no schedule row may be written");
}

/// #655: an update carrying new credentials under a no-key cipher must return
/// an error and leave the existing row (including credentials) untouched.
#[tokio::test]
async fn backups_update_schedule_without_key_leaves_row_unchanged() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let keyed = BackupRepository::with_crypto(pool.clone(), test_credential_encryption());
    let create = BackupScheduleCreateInput {
        vm_id: "vm-fail-closed".to_string(),
        volume_id: None,
        name: "original-name".to_string(),
        cron_expression: "0 0 * * *".to_string(),
        retention_count: 1,
        retention_days: 7,
        destination: None,
        enabled: true,
        s3_access_key: Some("original-access".to_string()),
        s3_secret_key: Some("original-secret".to_string()),
    };
    let schedule_id = keyed.create_schedule(&create).await.unwrap();

    let no_key = BackupRepository::with_crypto(pool.clone(), CredentialEncryption::without_key());
    let update = BackupScheduleUpdateInput {
        schedule_id: schedule_id.clone(),
        vm_id: "vm-fail-closed".to_string(),
        volume_id: None,
        name: "should-not-persist".to_string(),
        cron_expression: "0 1 * * *".to_string(),
        retention_count: 1,
        retention_days: 7,
        destination: None,
        enabled: true,
        s3_access_key: Some("replacement-access".to_string()),
        s3_secret_key: Some("replacement-secret".to_string()),
    };
    let err = no_key.update_schedule(&update).await.unwrap_err();
    match err {
        StoreError::InvalidConfiguration { reason } => assert!(
            reason.contains("fail-closed"),
            "expected fail-closed reason, got {reason}"
        ),
        other => panic!("expected InvalidConfiguration, got {other:?}"),
    }

    let row = keyed
        .get_schedule(&schedule_id)
        .await
        .unwrap()
        .expect("schedule row still exists");
    assert_eq!(row.name, "original-name");
    assert_eq!(row.cron_expression, "0 0 * * *");
    assert_eq!(row.s3_access_key.as_deref(), Some("original-access"));
    assert_eq!(row.s3_secret_key.as_deref(), Some("original-secret"));
}

// --- ADR-021 fabric transport IP allocation (review finding M2) ---

/// Helper: register a node row (vtep_registry has a foreign key on
/// nodes.node_id) and return its id.
async fn seed_fabric_node_row(pool: &StorePool, node_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(format!("host-{node_id}"))
        .bind(format!("host-{node_id}"))
        .execute(pool)
        .await
        .expect("insert node row");
}

/// Concurrent fabric identity registrations must not hand out the same
/// 100.100.0.0/16 transport IP twice. The unique index from migration
/// 0054 is the hard guarantee; the bounded retry in
/// `register_fabric_identity` turns a lost race into a successful
/// re-allocation instead of a spurious failure (review finding M2).
#[tokio::test]
async fn concurrent_fabric_identity_registrations_get_distinct_fabric_ips() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = VtepRepository::new(pool.clone());

    const CONCURRENT_REGISTRATIONS: usize = 8;
    for i in 0..CONCURRENT_REGISTRATIONS {
        seed_fabric_node_row(&pool, &format!("node-m2-{i}")).await;
    }

    let mut handles = Vec::new();
    for i in 0..CONCURRENT_REGISTRATIONS {
        let repo = repo.clone();
        let node_id = format!("node-m2-{i}");
        handles.push(tokio::spawn(async move {
            repo.register_fabric_identity(&node_id, &format!("pub-m2-{i}"), 1500, None, None)
                .await
        }));
    }

    for (i, handle) in handles.into_iter().enumerate() {
        handle
            .await
            .expect("registration task must not panic")
            .unwrap_or_else(|e| panic!("registration {i} must succeed: {e}"));
    }

    let mut ips = Vec::new();
    for i in 0..CONCURRENT_REGISTRATIONS {
        let entry = repo
            .get_vtep(&format!("node-m2-{i}"))
            .await
            .expect("get_vtep must succeed");
        ips.push(entry.fabric_ip.expect("fabric IP must be allocated"));
    }

    // Distinctness is the invariant under test.
    let mut sorted = ips.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        CONCURRENT_REGISTRATIONS,
        "concurrent registrations must receive distinct fabric IPs, got {ips:?}"
    );

    // Every address must live in the 100.100.0.0/16 host range
    // (100.100.0.1 ..= 100.100.255.254, ADR-021 §6).
    let network_base: u32 = (100 << 24) | (100 << 16);
    for ip in &ips {
        let addr: std::net::Ipv4Addr = ip.parse().expect("fabric IP must parse as IPv4");
        assert!(
            (network_base + 1..=network_base + 65_534).contains(&u32::from(addr)),
            "fabric IP {ip} outside 100.100.0.0/16 host range"
        );
    }
}

/// The migration 0054 unique index itself must reject a duplicate
/// fabric_ip, independent of the allocation logic (review finding M2).
#[tokio::test]
async fn fabric_ip_unique_index_rejects_duplicate_rows() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_fabric_node_row(&pool, "node-m2-idx-a").await;
    seed_fabric_node_row(&pool, "node-m2-idx-b").await;

    sqlx::query(
        r#"INSERT INTO vtep_registry (node_id, vtep_ip, vtep_port, fabric_ip, updated_at)
           VALUES ('node-m2-idx-a', '', 4789, '100.100.0.1',
                   strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
    )
    .execute(&pool)
    .await
    .expect("first row with fabric_ip must insert");

    let err = sqlx::query(
        r#"INSERT INTO vtep_registry (node_id, vtep_ip, vtep_port, fabric_ip, updated_at)
           VALUES ('node-m2-idx-b', '', 4789, '100.100.0.1',
                   strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))"#,
    )
    .execute(&pool)
    .await
    .expect_err("duplicate fabric_ip must violate the unique index");

    assert!(
        err.to_string().contains("UNIQUE constraint failed"),
        "expected a UNIQUE constraint violation, got: {err}"
    );
}

// --- ADR-021 underlay endpoint policy (round-2 review finding) ---

/// The peer-derived `underlay_endpoint` follows first-registration-wins:
/// a second registration carrying a different endpoint must NOT
/// overwrite the stored one (a transient LB/proxy/VPN reconnection must
/// not silently replace a previously-good endpoint), while the public
/// key and underlay MTU keep their normal upsert semantics. A NULL
/// endpoint is still populated by the first registration that carries
/// one.
#[tokio::test]
async fn second_registration_does_not_overwrite_stored_underlay_endpoint() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = VtepRepository::new(pool.clone());
    seed_fabric_node_row(&pool, "node-ep-pin").await;

    // First registration pins the endpoint.
    repo.register_fabric_identity(
        "node-ep-pin",
        "pub-ep-1",
        1500,
        Some("198.51.100.10:65001"),
        None,
    )
    .await
    .expect("first registration must succeed");

    // A re-report through a different observed peer address (e.g. an
    // LB/proxy reconnection) must not rotate the pinned endpoint.
    repo.register_fabric_identity(
        "node-ep-pin",
        "pub-ep-2",
        1400,
        Some("203.0.113.99:65001"),
        None,
    )
    .await
    .expect("re-registration must succeed");

    let entry = repo.get_vtep("node-ep-pin").await.expect("row must exist");
    assert_eq!(
        entry.underlay_endpoint.as_deref(),
        Some("198.51.100.10:65001"),
        "first registration wins: the endpoint must not be overwritten"
    );
    assert_eq!(
        entry.public_key.as_deref(),
        Some("pub-ep-2"),
        "the public key keeps its normal upsert semantics"
    );
    assert_eq!(
        entry.underlay_mtu,
        Some(1400),
        "the underlay MTU keeps its normal upsert semantics"
    );

    // A re-report WITHOUT an endpoint must not erase the pinned value.
    repo.register_fabric_identity("node-ep-pin", "pub-ep-3", 0, None, None)
        .await
        .expect("re-registration without an endpoint must succeed");
    let entry = repo.get_vtep("node-ep-pin").await.expect("row must exist");
    assert_eq!(
        entry.underlay_endpoint.as_deref(),
        Some("198.51.100.10:65001")
    );

    // A node with no endpoint yet still gets one on its first
    // endpoint-carrying registration.
    seed_fabric_node_row(&pool, "node-ep-late").await;
    repo.register_fabric_identity("node-ep-late", "pub-ep-late", 1500, None, None)
        .await
        .expect("registration without an endpoint must succeed");
    repo.register_fabric_identity(
        "node-ep-late",
        "pub-ep-late",
        1500,
        Some("[2001:db8::1]:65001"),
        None,
    )
    .await
    .expect("registration with an endpoint must succeed");
    let entry = repo.get_vtep("node-ep-late").await.expect("row must exist");
    assert_eq!(
        entry.underlay_endpoint.as_deref(),
        Some("[2001:db8::1]:65001"),
        "a NULL endpoint is populated by the first registration carrying one"
    );
}

// --- ADR-021 fabric peer ordering (second-pass review of #500) ---

/// `get_fabric_peers_for_network` must return the flood list ordered by
/// `node_id`: the fabric-plan compile order — and therefore the per-node
/// roll-up order of the all-refusals `Unimplemented` error from the
/// overlay fan-out — is deterministic only if this query is. Seed four
/// peers in non-sorted registration order and assert the result comes
/// back sorted (without an ORDER BY, SQLite returns the rows in
/// insertion order and the roll-up would follow registration order
/// instead).
#[tokio::test]
async fn get_fabric_peers_for_network_returns_peers_in_node_id_order() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = VtepRepository::new(pool.clone());

    // Registration order deliberately differs from node_id order.
    let nodes = ["node-ord-m", "node-ord-z", "node-ord-a", "node-ord-b"];
    for node_id in nodes {
        seed_fabric_node_row(&pool, node_id).await;
        repo.register_fabric_identity(node_id, &format!("pub-{node_id}"), 1500, None, None)
            .await
            .expect("fabric identity registration must succeed");
    }

    // One network, one VM placement per node: every node joins the flood
    // list through the vm_nic_desired_state join.
    sqlx::query(
        "INSERT INTO networks (network_id, node_id, display_name, overlay_type) \
         VALUES ('net-ord', 'node-ord-m', 'net-ord', 'vxlan')",
    )
    .execute(&pool)
    .await
    .expect("insert network");
    for (idx, node_id) in nodes.iter().enumerate() {
        let vm_id = format!("vm-ord-{idx}");
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(&vm_id)
            .bind(format!("VM {vm_id}"))
            .execute(&pool)
            .await
            .expect("insert vm");
        sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) VALUES (?, 1, ?)")
            .bind(&vm_id)
            .bind(node_id)
            .execute(&pool)
            .await
            .expect("insert vm desired state");
        sqlx::query(
            "INSERT INTO vm_nic_desired_state (nic_id, vm_id, network_id) VALUES (?, ?, 'net-ord')",
        )
        .bind(format!("nic-{vm_id}"))
        .bind(&vm_id)
        .execute(&pool)
        .await
        .expect("insert vm nic desired state");
    }

    let peers = repo
        .get_fabric_peers_for_network("net-ord")
        .await
        .expect("peer query must succeed");

    let ids: Vec<&str> = peers.iter().map(|p| p.node_id.as_str()).collect();
    assert_eq!(
        ids,
        ["node-ord-a", "node-ord-b", "node-ord-m", "node-ord-z"],
        "the flood list must come back in node_id order regardless of \
         registration order, got {ids:?}"
    );
    // Sanity: the join picked up every participant exactly once.
    assert_eq!(peers.len(), nodes.len());
}

// ─────────────────────────────────────────────────────────────────────
// #522 (review S1) — the delete tombstone vs. the mutation-verb patches
// ─────────────────────────────────────────────────────────────────────

/// Seed a volume with a `volume_desired_state` row in the given shape.
/// The tombstone case is `('Deleting'`, a small integer generation) —
/// exactly what the BFF delete route's one-tx journal writes.
async fn seed_vds_volume(pool: &StorePool, volume_id: &str, generation: i64, status: Option<&str>) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES ($1, $1, 1024)",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status) \
         VALUES ($1, $2, $3)",
    )
    .bind(volume_id)
    .bind(generation)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

async fn vds_shape(pool: &StorePool, volume_id: &str) -> (i64, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT desired_generation, desired_status, attached_vm_id \
         FROM volume_desired_state WHERE volume_id = $1",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The wall-clock-milliseconds generation the control plane mints —
/// the shape that always beat the tombstone's small integer before the
/// SQL guard landed (the S1 race).
const CP_WALL_CLOCK_GENERATION: i64 = 1_769_000_000_000;

#[tokio::test]
async fn volume_attachment_patch_refuses_to_journal_over_a_deleting_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-s1-attach", 2, Some("Deleting")).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
        .bind("vm-s1")
        .execute(&pool)
        .await
        .unwrap();

    for attached_vm_id in [Some("vm-s1"), None] {
        let err = repo
            .set_volume_attachment(
                &VolumeAttachmentPatchInput {
                    volume_id: ResourceId::new("vol-s1-attach").unwrap(),
                    desired_generation: Generation::new(CP_WALL_CLOCK_GENERATION as u64),
                    desired_status: None,
                    requested_by: Some("test".into()),
                    updated_by: None,
                    attached_vm_id: attached_vm_id.map(|id| ResourceId::new(id).unwrap()),
                    attachment_operation_id: None,
                    requested_unix_ms: CP_WALL_CLOCK_GENERATION,
                },
                None,
            )
            .await
            .expect_err("an attach/detach patch over a tombstone must fail");
        assert!(
            matches!(err, StoreError::Conflict { .. }),
            "the refusal must be the loud Conflict, got: {err:?}"
        );
        assert_eq!(
            vds_shape(&pool, "vol-s1-attach").await,
            (2, Some("Deleting".into()), None),
            "the tombstone must survive the refused patch byte-for-byte"
        );
    }
}

#[tokio::test]
async fn volume_resize_patch_refuses_to_journal_over_a_deleting_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-s1-resize", 2, Some("Deleting")).await;

    let err = repo
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: ResourceId::new("vol-s1-resize").unwrap(),
                desired_generation: Generation::new(CP_WALL_CLOCK_GENERATION as u64),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                resize_to_bytes: Some(2_048),
                resize_operation_id: None,
                requested_unix_ms: CP_WALL_CLOCK_GENERATION,
            },
            None,
        )
        .await
        .expect_err("a resize patch over a tombstone must fail");
    assert!(
        matches!(err, StoreError::Conflict { .. }),
        "the refusal must be the loud Conflict, got: {err:?}"
    );
    assert_eq!(
        vds_shape(&pool, "vol-s1-resize").await,
        (2, Some("Deleting".into()), None),
        "the tombstone must survive the refused patch byte-for-byte"
    );
}

#[tokio::test]
async fn volume_snapshot_patch_refuses_to_journal_over_a_deleting_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-s1-snap", 2, Some("Deleting")).await;

    let err = repo
        .set_volume_snapshot(
            &VolumeSnapshotPatchInput {
                volume_id: ResourceId::new("vol-s1-snap").unwrap(),
                desired_generation: Generation::new(CP_WALL_CLOCK_GENERATION as u64),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                snapshot_op: Some("create".into()),
                snapshot_name: Some("snap".into()),
                snapshot_operation_id: Some("op-patch-test".into()),
                requested_unix_ms: CP_WALL_CLOCK_GENERATION,
            },
            None,
        )
        .await
        .expect_err("a snapshot patch over a tombstone must fail");
    assert!(
        matches!(err, StoreError::Conflict { .. }),
        "the refusal must be the loud Conflict, got: {err:?}"
    );
    assert_eq!(
        vds_shape(&pool, "vol-s1-snap").await,
        (2, Some("Deleting".into()), None),
        "the tombstone must survive the refused patch byte-for-byte"
    );
}

/// Seed a volume plus its desired-state row with a snapshot-family intent,
/// so the tests can prove a *transition* rather than read back the seed.
async fn seed_snapshot_vds(
    pool: &StorePool,
    volume_id: &str,
    generation: i64,
    status: Option<&str>,
    snapshot_op: Option<&str>,
    snapshot_name: Option<&str>,
    snapshot_operation_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES ($1, $1, 1024)",
    )
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(volume_id)
    .bind(generation)
    .bind(status)
    .bind(snapshot_op)
    .bind(snapshot_name)
    .bind(snapshot_operation_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn snapshot_vds_shape(
    pool: &StorePool,
    volume_id: &str,
) -> (Option<String>, Option<String>, Option<String>, i64) {
    sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, desired_status, desired_generation \
         FROM volume_desired_state WHERE volume_id = $1",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// #706 PR 4: a volume snapshot-family intent and its audit-outbox row are
/// one commit. Every branch runs under `BEGIN IMMEDIATE` (the owner/status
/// checks and marker read share it); the `Some` branch additionally enqueues
/// the pre-minted row last in that transaction — including the `'Deleting'`
/// tombstone refusal, which must run on that same connection.
#[tokio::test]
async fn test_set_volume_snapshot_audit_is_atomic_with_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    seed_snapshot_vds(
        &pool,
        "vol-snap-atomic",
        2,
        None,
        Some("seed"),
        Some("seed-name"),
        Some("op-patch-test"),
    )
    .await;

    let input = VolumeSnapshotPatchInput {
        volume_id: ResourceId::new("vol-snap-atomic").unwrap(),
        desired_generation: Generation::new(3),
        desired_status: None,
        requested_by: Some("test".into()),
        updated_by: None,
        snapshot_op: Some("create".into()),
        snapshot_name: Some("snap-new".into()),
        snapshot_operation_id: Some("op-patch-test".into()),
        requested_unix_ms: 1_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-snap-atomic".into(),
        audit_id: "audit-ob-snap-atomic".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "SnapshotVolume".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/SnapshotVolume".into(),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-snap-atomic".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };

    repo.set_volume_snapshot(&input, Some(&insert))
        .await
        .expect("the adopted snapshot write commits");

    assert_eq!(
        snapshot_vds_shape(&pool, "vol-snap-atomic").await,
        (Some("create".into()), Some("snap-new".into()), None, 3),
        "the intent committed with the evidence"
    );
    let (outbox_id, audit_id): (String, String) =
        sqlx::query_as("SELECT outbox_id, audit_id FROM audit_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outbox_id, "ob-snap-atomic");
    assert_eq!(audit_id, "audit-ob-snap-atomic");

    // The `None` branch uses the same `BEGIN IMMEDIATE` transaction but
    // writes no outbox row.
    let mut plain = input.clone();
    plain.desired_generation = Generation::new(4);
    plain.snapshot_op = Some("restore".into());
    plain.snapshot_name = Some("snap-plain".into());
    repo.set_volume_snapshot(&plain, None)
        .await
        .expect("the unadopted snapshot write still commits");
    assert_eq!(
        snapshot_vds_shape(&pool, "vol-snap-atomic").await,
        (Some("restore".into()), Some("snap-plain".into()), None, 4)
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1, "the None branch enqueues nothing");

    // A `Deleting` tombstone refuses the adopted patch from inside the
    // write transaction (the same-connection check), and enqueues nothing.
    seed_snapshot_vds(
        &pool,
        "vol-snap-tombstone",
        1,
        Some("Deleting"),
        Some("seed"),
        Some("seed-name"),
        Some("op-patch-test"),
    )
    .await;
    let refused = repo
        .set_volume_snapshot(
            &VolumeSnapshotPatchInput {
                volume_id: ResourceId::new("vol-snap-tombstone").unwrap(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                snapshot_op: Some("delete".into()),
                snapshot_name: Some("snap-x".into()),
                snapshot_operation_id: Some("op-patch-test".into()),
                requested_unix_ms: 2_000,
            },
            Some(&AuditOutboxInsert {
                outbox_id: "ob-snap-tombstone".into(),
                audit_id: "audit-ob-snap-tombstone".into(),
                payload: AuditLogInsert {
                    occurred_at_ms: 2_000,
                    actor_id: "node-a".into(),
                    actor_username: "node-a".into(),
                    actor_role: "node".into(),
                    action: "DeleteVolumeSnapshot".into(),
                    method: "gRPC".into(),
                    path: "chv.controlplane.node.v1.LifecycleService/DeleteVolumeSnapshot".into(),
                    resource_kind: Some("volume".into()),
                    resource_id: Some("vol-snap-tombstone".into()),
                    outcome: "success".into(),
                    status_code: 200,
                    correlation_id: None,
                    operation_id: None,
                    source_ip: None,
                    metadata: "{}".into(),
                },
                created_at_ms: 2_000,
            }),
        )
        .await
        .expect_err("a snapshot patch over a tombstone must fail");
    assert!(
        matches!(refused, StoreError::Conflict { .. }),
        "the refusal must be the loud Conflict, got: {refused:?}"
    );
    assert_eq!(
        snapshot_vds_shape(&pool, "vol-snap-tombstone").await,
        (
            Some("seed".into()),
            Some("seed-name".into()),
            Some("Deleting".into()),
            1
        ),
        "the tombstone must survive the refused patch byte-for-byte"
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox_rows, 1,
        "a refused intent enqueues nothing (only the accepted row remains)"
    );

    // Stale generation on a **live** volume (no 'Deleting' tombstone): the
    // row's generation 100 outranks the request's desired_state_version
    // "1", so the conflict arm must still report `StaleGeneration` — not
    // the delete Conflict — leave the row byte-for-byte unchanged, and
    // enqueue nothing.
    seed_snapshot_vds(
        &pool,
        "vol-snap-stale",
        100,
        None,
        Some("seed"),
        Some("seed-name"),
        Some("op-patch-test"),
    )
    .await;
    let stale = repo
        .set_volume_snapshot(
            &VolumeSnapshotPatchInput {
                volume_id: ResourceId::new("vol-snap-stale").unwrap(),
                desired_generation: Generation::new(1),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                snapshot_op: Some("create".into()),
                snapshot_name: Some("snap-stale".into()),
                snapshot_operation_id: Some("op-patch-test".into()),
                requested_unix_ms: 3_000,
            },
            Some(&AuditOutboxInsert {
                outbox_id: "ob-snap-stale".into(),
                audit_id: "audit-ob-snap-stale".into(),
                payload: AuditLogInsert {
                    occurred_at_ms: 3_000,
                    actor_id: "node-a".into(),
                    actor_username: "node-a".into(),
                    actor_role: "node".into(),
                    action: "SnapshotVolume".into(),
                    method: "gRPC".into(),
                    path: "chv.controlplane.node.v1.LifecycleService/SnapshotVolume".into(),
                    resource_kind: Some("volume".into()),
                    resource_id: Some("vol-snap-stale".into()),
                    outcome: "success".into(),
                    status_code: 200,
                    correlation_id: None,
                    operation_id: None,
                    source_ip: None,
                    metadata: "{}".into(),
                },
                created_at_ms: 3_000,
            }),
        )
        .await
        .expect_err("a stale-generation snapshot patch must still fail");
    assert!(
        matches!(stale, StoreError::StaleGeneration { .. }),
        "a live volume must keep the pre-existing StaleGeneration refusal, got: {stale:?}"
    );
    assert_eq!(
        snapshot_vds_shape(&pool, "vol-snap-stale").await,
        (Some("seed".into()), Some("seed-name".into()), None, 100),
        "the refused stale patch must not touch the row"
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        outbox_rows, 1,
        "a stale-generation refusal enqueues nothing"
    );
}

/// #706 PR 4: an enqueue that succeeds but whose **commit** fails must roll
/// the snapshot intent back too (the same deferred-FK construction as the
/// PR 3c intent tests).
#[tokio::test]
async fn test_set_volume_snapshot_audit_commit_failure_rolls_back_the_intent() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    seed_snapshot_vds(
        &pool,
        "vol-snap-commit-fail",
        5,
        None,
        Some("seed"),
        Some("seed-name"),
        Some("op-patch-test"),
    )
    .await;

    sqlx::query("CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE guard_child (id INTEGER PRIMARY KEY \
         REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER guard_audit_outbox AFTER INSERT ON audit_outbox \
         BEGIN INSERT INTO guard_child (id) VALUES (1); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (foreign_keys,): (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "deferred FK needs foreign_keys=ON");

    let input = VolumeSnapshotPatchInput {
        volume_id: ResourceId::new("vol-snap-commit-fail").unwrap(),
        desired_generation: Generation::new(6),
        desired_status: None,
        requested_by: Some("test".into()),
        updated_by: None,
        snapshot_op: Some("delete".into()),
        snapshot_name: Some("snap-fail".into()),
        snapshot_operation_id: Some("op-patch-test".into()),
        requested_unix_ms: 2_000,
    };
    let insert = AuditOutboxInsert {
        outbox_id: "ob-snap-commit-fail".into(),
        audit_id: "audit-ob-snap-commit-fail".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 2_000,
            actor_id: "node-a".into(),
            actor_username: "node-a".into(),
            actor_role: "node".into(),
            action: "DeleteVolumeSnapshot".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.LifecycleService/DeleteVolumeSnapshot".into(),
            resource_kind: Some("volume".into()),
            resource_id: Some("vol-snap-commit-fail".into()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 2_000,
    };

    let error = repo
        .set_volume_snapshot(&input, Some(&insert))
        .await
        .expect_err("a failed evidence commit must fail the mutation");
    let message = format!("{error:?}");
    assert!(
        message.contains("FOREIGN KEY") || message.contains("commit"),
        "expected a commit-time constraint failure, got: {message}"
    );

    assert_eq!(
        snapshot_vds_shape(&pool, "vol-snap-commit-fail").await,
        (Some("seed".into()), Some("seed-name".into()), None, 5),
        "the intent must roll back with the evidence"
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0, "the enqueue must not survive the rollback");
}

#[tokio::test]
async fn volume_upsert_round_trips_and_preserves_image_type_and_migratability() {
    // E07.2b: explicit values round-trip; an insert that omits them gets
    // the conservative row defaults (raw / false); a later owner-unaware
    // upsert with None preserves the stored values; Some updates them.
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ('n-img', 'h', 'h')")
        .execute(&pool)
        .await
        .unwrap();

    let input = |volume_id: &str,
                 generation: u64,
                 image_type: Option<&str>,
                 migratable: Option<bool>| VolumeDesiredStateInput {
        max_bytes_per_sec: None,
        max_iops: None,
        max_bytes_burst: None,
        max_iops_burst: None,
        volume_id: ResourceId::new(volume_id).unwrap(),
        node_id: Some(NodeId::new("n-img").unwrap()),
        display_name: volume_id.into(),
        capacity_bytes: 1024,
        volume_kind: Some("data".into()),
        storage_class: Some("nfs".into()),
        owner_id: None,
        image_type: image_type.map(str::to_string),
        migratable,
        export_ref: None,
        desired_generation: Generation::new(generation),
        desired_status: None,
        requested_by: Some("test".into()),
        updated_by: None,
        attached_vm_id: None,
        attachment_mode: None,
        device_name: None,
        read_only: false,
        resize_to_bytes: None,
        snapshot_op: None,
        snapshot_name: None,
        clone_source_volume_id: None,
        requested_unix_ms: (generation * 1000) as i64,
    };

    // Explicit insert round-trips through get_volume_summary.
    repo.upsert_volume(&input("vol-img", 1, Some("qcow2"), Some(false)), None)
        .await
        .unwrap();
    let row = repo
        .get_volume_summary(&ResourceId::new("vol-img").unwrap())
        .await
        .unwrap()
        .expect("vol-img summary");
    assert_eq!(row.image_type, "qcow2");
    assert!(!row.migratable);

    // An upsert that does not carry the fields must not reset them.
    repo.upsert_volume(&input("vol-img", 2, None, None), None)
        .await
        .unwrap();
    let row = repo
        .get_volume_summary(&ResourceId::new("vol-img").unwrap())
        .await
        .unwrap()
        .expect("vol-img summary");
    assert_eq!(
        row.image_type, "qcow2",
        "a None image_type must preserve the stored format"
    );
    assert!(
        !row.migratable,
        "a None migratable must preserve the stored value"
    );

    // An upsert that does carry them updates them.
    repo.upsert_volume(&input("vol-img", 3, Some("raw"), Some(true)), None)
        .await
        .unwrap();
    let row = repo
        .get_volume_summary(&ResourceId::new("vol-img").unwrap())
        .await
        .unwrap()
        .expect("vol-img summary");
    assert_eq!(row.image_type, "raw");
    assert!(row.migratable);

    // A fresh row without them takes the row defaults (NOT the API
    // default of true): legacy-shaped inserts stay conservative.
    repo.upsert_volume(&input("vol-img-default", 1, None, None), None)
        .await
        .unwrap();
    let row = repo
        .get_volume_summary(&ResourceId::new("vol-img-default").unwrap())
        .await
        .unwrap()
        .expect("vol-img-default summary");
    assert_eq!(row.image_type, "raw");
    assert!(!row.migratable);
}

/// #993/#996: the generic volume-fragment upsert must never own marker
/// state. A reconcile fragment that still carries `snapshot_op` /
/// `snapshot_name` must not create an ownerless marker on insert nor
/// overwrite the live owner's marker on conflict; only lifecycle-owned
/// snapshot patches mutate those columns.
#[tokio::test]
async fn volume_fragment_upsert_never_writes_snapshot_markers() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_snapshot_vds(
        &pool,
        "vol-frag",
        1,
        None,
        Some("create"),
        Some("snap-a"),
        Some("op-frag-owner"),
    )
    .await;

    let input = |volume_id: &str, snapshot_op: &str, snapshot_name: &str| VolumeDesiredStateInput {
        max_bytes_per_sec: None,
        max_iops: None,
        max_bytes_burst: None,
        max_iops_burst: None,
        volume_id: ResourceId::new(volume_id).unwrap(),
        node_id: None,
        display_name: volume_id.into(),
        capacity_bytes: 1024,
        volume_kind: Some("data".into()),
        storage_class: Some("nfs".into()),
        owner_id: None,
        image_type: None,
        migratable: None,
        export_ref: None,
        desired_generation: Generation::new(2),
        desired_status: None,
        requested_by: Some("agent".into()),
        updated_by: None,
        attached_vm_id: None,
        attachment_mode: None,
        device_name: None,
        read_only: false,
        resize_to_bytes: None,
        snapshot_op: Some(snapshot_op.into()),
        snapshot_name: Some(snapshot_name.into()),
        clone_source_volume_id: None,
        requested_unix_ms: 2000,
    };

    repo.upsert_volume(&input("vol-frag", "delete", "snap-b"), None)
        .await
        .unwrap();
    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-frag'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (
            Some("create".into()),
            Some("snap-a".into()),
            Some("op-frag-owner".into())
        ),
        "an agent fragment must not overwrite the live owner's marker"
    );

    repo.upsert_volume(&input("vol-frag-new", "restore", "snap-c"), None)
        .await
        .unwrap();
    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-frag-new'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (None, None, None),
        "an agent fragment must not create an ownerless marker"
    );
}

/// #1081: metadata/fragment upserts must preserve the operation-specific
/// attachment evidence while they leave the attachment unchanged, and clear
/// it when they change the attachment.
#[tokio::test]
async fn volume_fragment_upsert_preserves_attachment_evidence_only_while_pointer_unchanged() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-attach-marker", 1, Some("Attached")).await;
    for vm in ["vm-marker-a", "vm-marker-b"] {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, 'vm')")
            .bind(vm)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "UPDATE volume_desired_state \
         SET attached_vm_id = 'vm-marker-a', attachment_operation_id = 'op-marker-a', \
             attachment_id = 'disk-marker-a' \
         WHERE volume_id = 'vol-attach-marker'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let input = |generation: u64, vm: &str| VolumeDesiredStateInput {
        max_bytes_per_sec: None,
        max_iops: None,
        max_bytes_burst: None,
        max_iops_burst: None,
        volume_id: ResourceId::new("vol-attach-marker").unwrap(),
        node_id: None,
        display_name: "vol-attach-marker".into(),
        capacity_bytes: 1024,
        volume_kind: Some("data".into()),
        storage_class: Some("nfs".into()),
        owner_id: None,
        image_type: None,
        migratable: None,
        export_ref: None,
        desired_generation: Generation::new(generation),
        desired_status: Some("Attached".into()),
        requested_by: Some("agent".into()),
        updated_by: None,
        attached_vm_id: Some(ResourceId::new(vm).unwrap()),
        attachment_mode: None,
        device_name: None,
        read_only: false,
        resize_to_bytes: None,
        snapshot_op: None,
        snapshot_name: None,
        clone_source_volume_id: None,
        requested_unix_ms: 2_000,
    };

    repo.upsert_volume(&input(2, "vm-marker-a"), None)
        .await
        .unwrap();
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT attachment_operation_id, attachment_id FROM volume_desired_state \
         WHERE volume_id = 'vol-attach-marker'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (
            Some("op-marker-a".to_string()),
            Some("disk-marker-a".to_string())
        ),
        "a metadata upsert preserving the pointer must preserve the evidence and identity"
    );

    repo.upsert_volume(&input(3, "vm-marker-b"), None)
        .await
        .unwrap();
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT attachment_operation_id, attachment_id FROM volume_desired_state \
         WHERE volume_id = 'vol-attach-marker'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (None, None),
        "changing the attachment must clear the previous operation's evidence and identity"
    );
}

/// #792 review: the service's accept-time `live_vms` check is not
/// transactional with the write. The SQL guard re-checks liveness inside
/// the same statement, so a write that races a delete (the VM is live at
/// accept time, a succeeded-delete tombstone by write time) is refused and
/// leaves the volume detached.
#[tokio::test]
async fn volume_attachment_patch_refuses_to_attach_to_a_succeeded_delete_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-792-attach", 1, Some("Active")).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
        .bind("vm-792-tomb")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, desired_generation,
            requested_at, created_at, updated_at)
           VALUES ('op-792-del', 'op-792-del', 'vm', 'vm-792-tomb', 'DeleteVm',
                   'Succeeded', 'test', 1,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let err = repo
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: ResourceId::new("vol-792-attach").unwrap(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                attached_vm_id: Some(ResourceId::new("vm-792-tomb").unwrap()),
                attachment_operation_id: None,
                requested_unix_ms: 2_000,
            },
            None,
        )
        .await
        .expect_err("attaching to a succeeded-delete tombstone must be refused");
    assert!(
        matches!(err, StoreError::NotFound { entity: "vm", .. }),
        "the refusal must be the NotFound class, got: {err:?}"
    );
    assert_eq!(
        vds_shape(&pool, "vol-792-attach").await,
        (1, Some("Active".into()), None),
        "the refused write must leave the volume detached"
    );
}

/// The same guard must not block a detach: releasing a tombstoned VM's
/// volume has to stay idempotent.
#[tokio::test]
async fn volume_attachment_patch_still_detaches_from_a_succeeded_delete_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-792-detach", 1, Some("Active")).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
        .bind("vm-792-tomb")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO operations
           (operation_id, idempotency_key, resource_kind, resource_id,
            operation_type, status, requested_by, desired_generation,
            requested_at, created_at, updated_at)
           VALUES ('op-792-del', 'op-792-del', 'vm', 'vm-792-tomb', 'DeleteVm',
                   'Succeeded', 'test', 1,
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE volume_desired_state SET attached_vm_id = $1 WHERE volume_id = $2")
        .bind("vm-792-tomb")
        .bind("vol-792-detach")
        .execute(&pool)
        .await
        .unwrap();

    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            volume_id: ResourceId::new("vol-792-detach").unwrap(),
            desired_generation: Generation::new(2),
            desired_status: None,
            requested_by: Some("test".into()),
            updated_by: None,
            attached_vm_id: None,
            attachment_operation_id: None,
            requested_unix_ms: 2_000,
        },
        None,
    )
    .await
    .expect("detaching from a tombstone must still succeed");
    assert_eq!(
        vds_shape(&pool, "vol-792-detach").await,
        (2, None, None),
        "the detach clears the attachment"
    );
}

#[tokio::test]
async fn volume_patches_still_apply_to_a_live_volume() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-s1-live", 1, None).await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ($1, $1)")
        .bind("vm-live")
        .execute(&pool)
        .await
        .unwrap();

    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            volume_id: ResourceId::new("vol-s1-live").unwrap(),
            desired_generation: Generation::new(2),
            desired_status: None,
            requested_by: Some("test".into()),
            updated_by: None,
            attached_vm_id: Some(ResourceId::new("vm-live").unwrap()),
            attachment_operation_id: None,
            requested_unix_ms: 2_000,
        },
        None,
    )
    .await
    .expect("a patch on a live (non-tombstoned) volume must still apply");

    assert_eq!(
        vds_shape(&pool, "vol-s1-live").await,
        (2, None, Some("vm-live".into())),
        "the control case must journal exactly as before the guard"
    );
}

#[tokio::test]
async fn volume_patch_stale_generation_is_still_the_stale_generation_error() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    // NOT tombstoned — a live volume whose row generation outranks the
    // incoming patch. The disambiguation must keep this the pre-existing
    // StaleGeneration refusal, not misreport it as a delete conflict.
    seed_vds_volume(&pool, "vol-s1-stale", 100, Some("Active")).await;

    let err = repo
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: ResourceId::new("vol-s1-stale").unwrap(),
                desired_generation: Generation::new(50),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                attached_vm_id: None,
                attachment_operation_id: None,
                requested_unix_ms: 50_000,
            },
            None,
        )
        .await
        .expect_err("a stale-generation patch must still fail");
    assert!(
        matches!(err, StoreError::StaleGeneration { .. }),
        "the stale-generation semantic must be unchanged, got: {err:?}"
    );
    assert_eq!(
        vds_shape(&pool, "vol-s1-stale").await,
        (100, Some("Active".into()), None),
        "the refused stale patch must not touch the row"
    );
}

// ─────────────────────────────────────────────────────────────────────
// #499 — the network delete tombstone vs. the fragment upsert
// ─────────────────────────────────────────────────────────────────────

/// Seed a network with a `network_desired_state` row in the given shape.
/// The tombstone case is `('Deleting'`, a small integer generation) —
/// exactly what the BFF delete route's one-tx tombstone writes (a
/// network created by the route carries generation 1; the tombstone
/// bumps it to 2).
async fn seed_nds_network(
    pool: &StorePool,
    network_id: &str,
    generation: i64,
    status: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, network_class) VALUES ($1, $1, 'bridge')",
    )
    .bind(network_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO network_desired_state (network_id, desired_generation, desired_status) \
         VALUES ($1, $2, $3)",
    )
    .bind(network_id)
    .bind(generation)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

async fn nds_shape(pool: &StorePool, network_id: &str) -> (i64, Option<String>) {
    sqlx::query_as(
        "SELECT desired_generation, desired_status \
         FROM network_desired_state WHERE network_id = $1",
    )
    .bind(network_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn networks_row_shape(pool: &StorePool, network_id: &str) -> (Option<String>, String) {
    sqlx::query_as("SELECT node_id, display_name FROM networks WHERE network_id = $1")
        .bind(network_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn fragment_input(network_id: &str, generation: i64) -> NetworkDesiredStateInput {
    NetworkDesiredStateInput {
        network_id: ResourceId::new(network_id).unwrap(),
        node_id: None,
        display_name: format!("resurrected-{network_id}"),
        network_class: Some("bridge".into()),
        l2: Default::default(),
        desired_generation: Generation::new(generation as u64),
        desired_status: None,
        requested_by: Some("agent".into()),
        updated_by: Some("agent".into()),
        firewall_rules_json: None,
        nat_rules_json: None,
        dhcp_scope_json: None,
        dns_enabled: None,
        dns_scope_json: None,
        requested_unix_ms: generation,
    }
}

fn fragment_exposures(network_id: &str) -> Vec<NetworkExposureInput> {
    vec![NetworkExposureInput {
        network_id: ResourceId::new(network_id).unwrap(),
        service_name: "web".into(),
        protocol: "tcp".into(),
        listen_address: None,
        listen_port: Some(80),
        target_address: None,
        target_port: Some(8080),
        exposure_policy: None,
        updated_unix_ms: 1_000,
    }]
}

/// The #499 resurrection pin, store tier: a fragment upsert against a
/// tombstoned network is refused (the loud Conflict), the tombstone
/// survives byte-for-byte, the physical `networks` row is NOT
/// re-asserted, and no exposure row lands. The wall-clock generation is
/// the shape that would beat the tombstone's small integer if the
/// `IS NOT 'Deleting'` term were absent.
#[tokio::test]
async fn network_fragment_upsert_refuses_to_journal_over_a_deleting_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_nds_network(&pool, "net-499-dead", 2, Some("Deleting")).await;

    let err = repo
        .upsert_network_with_exposures(
            &fragment_input("net-499-dead", CP_WALL_CLOCK_GENERATION),
            &fragment_exposures("net-499-dead"),
            None,
        )
        .await
        .expect_err("a fragment upsert over a tombstone must fail");
    assert!(
        matches!(err, StoreError::Conflict { .. }),
        "the refusal must be the loud Conflict, got: {err:?}"
    );
    assert_eq!(
        nds_shape(&pool, "net-499-dead").await,
        (2, Some("Deleting".into())),
        "the tombstone must survive the refused fragment byte-for-byte"
    );
    assert_eq!(
        networks_row_shape(&pool, "net-499-dead").await,
        (None, "net-499-dead".into()),
        "the physical row must not be re-asserted by the refused \
         fragment (the tx coupling rolls it back with the intent)"
    );
    let exposures: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM network_exposures WHERE network_id = $1")
            .bind("net-499-dead")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(exposures, 0, "no exposure row may land for a tombstone");
}

/// The regression pin: the same fragment upsert on a LIVE network
/// journals exactly as before the guard (row updated, exposures land).
#[tokio::test]
async fn network_fragment_upsert_still_applies_to_a_live_network() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_nds_network(&pool, "net-499-live", 1, Some("Pending")).await;

    repo.upsert_network_with_exposures(
        &fragment_input("net-499-live", CP_WALL_CLOCK_GENERATION),
        &fragment_exposures("net-499-live"),
        None,
    )
    .await
    .expect("a fragment upsert on a live network must still apply");

    assert_eq!(
        nds_shape(&pool, "net-499-live").await,
        (CP_WALL_CLOCK_GENERATION, None),
        "the live control case must journal exactly as before the guard"
    );
    assert_eq!(
        networks_row_shape(&pool, "net-499-live").await,
        (None, "resurrected-net-499-live".into()),
        "the physical row follows the fragment on the live path"
    );
    let exposures: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM network_exposures WHERE network_id = $1")
            .bind("net-499-live")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(exposures, 1, "the live fragment's exposure must land");
}

/// The disambiguation pin: a stale generation on a LIVE network stays
/// the StaleGeneration refusal, not a misreported delete conflict.
#[tokio::test]
async fn network_fragment_stale_generation_is_still_the_stale_generation_error() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_nds_network(&pool, "net-499-stale", 100, Some("Active")).await;

    let err = repo
        .upsert_network_with_exposures(
            &fragment_input("net-499-stale", 50),
            &fragment_exposures("net-499-stale"),
            None,
        )
        .await
        .expect_err("a stale-generation fragment must still fail");
    assert!(
        matches!(err, StoreError::StaleGeneration { .. }),
        "the stale-generation semantic must be unchanged, got: {err:?}"
    );
    assert_eq!(
        nds_shape(&pool, "net-499-stale").await,
        (100, Some("Active".into())),
        "the refused stale fragment must not touch the row"
    );
}

/// The sibling-verb pin (#499, the #522 review-S1 guard network-shaped):
/// a start/stop/restart status patch over a tombstone is refused with
/// the loud Conflict and the tombstone survives — the mutation verbs
/// carry wall-clock generations that would otherwise always beat the
/// tombstone's small integer.
#[tokio::test]
async fn network_status_patch_refuses_to_journal_over_a_deleting_tombstone() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_nds_network(&pool, "net-499-verb", 2, Some("Deleting")).await;

    let err = repo
        .set_network_status(
            &NetworkStatusPatchInput {
                network_id: ResourceId::new("net-499-verb").unwrap(),
                desired_generation: Generation::new(CP_WALL_CLOCK_GENERATION as u64),
                desired_status: Some("Active".into()),
                requested_by: Some("test".into()),
                updated_by: None,
                requested_unix_ms: CP_WALL_CLOCK_GENERATION,
            },
            None,
        )
        .await
        .expect_err("a status patch over a tombstone must fail");
    assert!(
        matches!(err, StoreError::Conflict { .. }),
        "the refusal must be the loud Conflict, got: {err:?}"
    );
    assert_eq!(
        nds_shape(&pool, "net-499-verb").await,
        (2, Some("Deleting".into())),
        "the tombstone must survive the refused status patch byte-for-byte"
    );
}

#[tokio::test]
async fn test_upsert_vm_vsock_opt_in_defaults_off_and_is_preserved_by_unspecified_updates() {
    // G5 (0062): the vsock opt-in is additive — a fresh upsert without
    // the field stores 0 (off, the pre-G5 meaning), Some(true) stores
    // 1, and — the load-bearing rule — a LATER upsert that does not
    // carry the field (the legacy gRPC fragment path, reconciliation
    // rewrites) preserves the stored opt-in instead of silently
    // stripping a VM's device intent.
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());

    let base = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-vsock-carry").unwrap(),
        node_id: None,
        display_name: "vsock-carry".to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(1),
        desired_status: Some("Pending".to_string()),
        requested_by: Some("test".to_string()),
        updated_by: Some("test".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("img".to_string()),
        boot_mode: None,
        desired_power_state: Some("Running".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1000,
        boot: None,
    };

    // Fresh insert, unspecified: off.
    repo.upsert_vm(&base, None).await.unwrap();
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT vsock_enabled FROM vm_desired_state WHERE vm_id = 'vm-vsock-carry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, Some(0));

    // Opt-in at a newer generation.
    let mut opted_in = base.clone();
    opted_in.desired_generation = Generation::new(2);
    opted_in.vsock_enabled = Some(true);
    opted_in.requested_unix_ms = 2000;
    repo.upsert_vm(&opted_in, None).await.unwrap();
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT vsock_enabled FROM vm_desired_state WHERE vm_id = 'vm-vsock-carry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, Some(1));

    // An unrelated newer upsert that does not carry the field preserves
    // the opt-in (COALESCE rule), never strips it.
    let mut unrelated = base.clone();
    unrelated.desired_generation = Generation::new(3);
    unrelated.requested_unix_ms = 3000;
    repo.upsert_vm(&unrelated, None).await.unwrap();
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT vsock_enabled FROM vm_desired_state WHERE vm_id = 'vm-vsock-carry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        Some(1),
        "unspecified update must preserve the opt-in"
    );

    // An explicit false at a newer generation is honored (the opt-out
    // is deliberate when a caller says so).
    let mut opted_out = base.clone();
    opted_out.desired_generation = Generation::new(4);
    opted_out.vsock_enabled = Some(false);
    opted_out.requested_unix_ms = 4000;
    repo.upsert_vm(&opted_out, None).await.unwrap();
    let stored: Option<i64> = sqlx::query_scalar(
        "SELECT vsock_enabled FROM vm_desired_state WHERE vm_id = 'vm-vsock-carry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, Some(0));
}

#[tokio::test]
async fn tombstone_node_is_durable_idempotent_and_refuses_resurrection() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name, certificate_serial, agent_ws_address) \
         VALUES ('node-remove', 'host', 'host', '0a3f7b2c', 'ws://node-remove:8080')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-on-node', 'node-remove', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-on-node', 1, 'node-remove')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-remove").unwrap(),
            idempotency_key: "remove:node-remove".into(),
            resource_kind: ResourceKind::Node,
            resource_id: Some(ResourceId::new("node-remove").unwrap()),
            operation_type: "RemoveNode".into(),
            status: OperationStatus::Pending,
            requested_by: Some("admin".into()),
            updated_by: Some("admin".into()),
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-vm-start").unwrap(),
            idempotency_key: "start:vm-on-node".into(),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new("vm-on-node").unwrap()),
            operation_type: "StartVm".into(),
            // Queued (not yet on the wire): the tombstone transaction is
            // allowed to terminalize it.
            status: OperationStatus::Accepted,
            requested_by: Some("admin".into()),
            updated_by: Some("admin".into()),
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();

    // A concurrent second removal that was admitted before this transaction
    // is terminalized with NODE_REMOVED by the winner, and the replay returns
    // the winner's operation id.
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-remove-loser").unwrap(),
            idempotency_key: "remove:node-remove:loser".into(),
            resource_kind: ResourceKind::Node,
            resource_id: Some(ResourceId::new("node-remove").unwrap()),
            operation_type: "RemoveNode".into(),
            status: OperationStatus::Pending,
            requested_by: Some("admin".into()),
            updated_by: Some("admin".into()),
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1500,
        })
        .await
        .unwrap();

    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-remove").unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove".into(),
                reason: "decommission".into(),
                removed_by: Some("admin".into()),
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert_eq!(outcome.revoked_serial.as_deref(), Some("0a3f7b2c"));
    assert!(!outcome.removed_at.is_empty());
    assert_eq!(outcome.removal_operation_id.as_deref(), Some("op-remove"));
    assert!(outcome.in_flight_operations.is_empty());

    let row = repo.get_node_lifecycle(&node_id).await.unwrap();
    assert!(row.is_removed());
    assert_eq!(row.membership_state, "removed");
    assert!(
        !repo.node_exists(&node_id).await.unwrap(),
        "a tombstone is not a live node for monitoring ingest"
    );
    assert!(matches!(
        repo.get_certificate_serial(&node_id).await,
        Err(StoreError::NotFound { .. })
    ));

    let endpoint: Option<String> =
        sqlx::query_scalar("SELECT agent_ws_address FROM nodes WHERE node_id = 'node-remove'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        endpoint.is_none(),
        "removal must clear the console endpoint"
    );

    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM node_certificate_revocations WHERE certificate_serial = '0a3f7b2c'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(reason, "node removed: decommission");

    let inflight_status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-vm-start'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(inflight_status, "Failed");
    let inflight_code: Option<String> =
        sqlx::query_scalar("SELECT error_code FROM operations WHERE operation_id = 'op-vm-start'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(inflight_code.as_deref(), Some("NODE_REMOVED"));

    let removal_status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-remove'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(removal_status, "Succeeded");

    // A repeated removal is a no-op that preserves the authoritative row.
    let second = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove-2".into(),
                reason: "decommission again".into(),
                removed_by: Some("operator".into()),
                removed_unix_ms: 3000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(second.already_removed);
    assert!(second.revoked_serial.is_none());
    assert_eq!(second.removed_at, outcome.removed_at);
    assert_eq!(
        second.removal_operation_id.as_deref(),
        Some("op-remove"),
        "a replay must return the original removal operation id"
    );
    let loser_status: (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-remove-loser'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(loser_status.0, "Failed");
    assert_eq!(loser_status.1.as_deref(), Some("NODE_REMOVED"));

    // Neither enrollment write path may resurrect the tombstone.
    let upsert_err = repo
        .upsert_node(&NodeUpsertInput {
            node_id: node_id.clone(),
            hostname: "host".into(),
            display_name: "host".into(),
            certificate_serial: Some("ffffffff".into()),
            server_certificate_serial: None,
            agent_version: None,
            control_plane_version: None,
            agent_transport: None,
            agent_grpc_address: None,
            agent_grpc_port: None,
            agent_advertise_addr: None,
            enrolled_unix_ms: 4000,
            last_seen_unix_ms: 4000,
        })
        .await
        .expect_err("an explicit re-enrollment must refuse a tombstone");
    assert!(matches!(
        upsert_err,
        StoreError::Conflict { entity: "node", .. }
    ));
    let ensure_err = repo
        .ensure_node_record(&node_id, Some("host"), Some("host"), 5000)
        .await
        .expect_err("a late report must refuse a tombstone");
    assert!(matches!(
        ensure_err,
        StoreError::NotFound { entity: "node", .. }
    ));

    let row = repo.get_node_lifecycle(&node_id).await.unwrap();
    assert!(row.is_removed());
    assert_eq!(row.membership_state, "removed");
    let serial: Option<String> =
        sqlx::query_scalar("SELECT certificate_serial FROM nodes WHERE node_id = 'node-remove'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        serial.as_deref(),
        Some("0a3f7b2c"),
        "a tombstoned row must not be rewritten by enrollment"
    );
}

#[tokio::test]
async fn tombstone_node_refuses_while_a_non_stop_operation_is_in_flight() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-run', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-run', 'node-run', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    for (operation_id, operation_type, status) in [
        ("op-remove-r", "RemoveNode", OperationStatus::Pending),
        ("op-start-r", "StartVm", OperationStatus::Running),
    ] {
        let resource_kind = if operation_type == "RemoveNode" {
            ResourceKind::Node
        } else {
            ResourceKind::Vm
        };
        let resource_id = if operation_type == "RemoveNode" {
            "node-run"
        } else {
            "vm-run"
        };
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(operation_id).unwrap(),
                idempotency_key: format!("{operation_type}:{resource_id}"),
                resource_kind,
                resource_id: Some(ResourceId::new(resource_id).unwrap()),
                operation_type: operation_type.into(),
                status,
                requested_by: None,
                updated_by: None,
                desired_generation: None,
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
    }

    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-run").unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove-r".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();

    assert!(!outcome.already_removed);
    assert!(outcome.removed_at.is_empty());
    assert_eq!(outcome.in_flight_operations, vec!["op-start-r".to_string()]);

    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-run'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        removed_at.is_none(),
        "an in-flight operation must prevent the tombstone"
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-start-r'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Running", "in-flight work is left to the caller");

    // A stop intent is part of the removal workflow and does not block it.
    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = 'op-start-r'")
        .execute(&pool)
        .await
        .unwrap();
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-stop-r").unwrap(),
            idempotency_key: "StopVm:vm-run".into(),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new("vm-run").unwrap()),
            operation_type: "StopVm".into(),
            status: OperationStatus::Running,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 3000,
        })
        .await
        .unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id,
                operation_id: "op-remove-r".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 4000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(outcome.in_flight_operations.is_empty());
    assert!(!outcome.removed_at.is_empty());
}

#[tokio::test]
async fn tombstone_core_managed_node_refuses_while_a_stop_operation_is_in_flight() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-core-stop', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES ('node-core-stop', 'x86_64', 1, 1024, 'core-managed')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-core-stop', 'node-core-stop', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-stop-core").unwrap(),
            idempotency_key: "StopVm:vm-core-stop".into(),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new("vm-core-stop").unwrap()),
            operation_type: "StopVm".into(),
            status: OperationStatus::Running,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();

    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-core-stop").unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove-core".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();

    assert!(!outcome.already_removed);
    assert!(outcome.removed_at.is_empty());
    assert_eq!(
        outcome.in_flight_operations,
        vec!["op-stop-core".to_string()],
        "Core authority must not tombstone while a StopVm can still reach the host"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-core-stop'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());

    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = 'op-stop-core'")
        .execute(&pool)
        .await
        .unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id,
                operation_id: "op-remove-core".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 3000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(outcome.in_flight_operations.is_empty());
    assert!(
        !outcome.removed_at.is_empty(),
        "a terminal StopVm satisfies the Core teardown barrier"
    );
}

#[tokio::test]
async fn tombstone_core_managed_node_fences_start_power_intent_after_last_stop() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-core-start-fence', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES ('node-core-start-fence', 'x86_64', 1, 1024, 'core-managed')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-core-start-fence', 'node-core-start-fence', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Start -> Stop is valid teardown proof when the stop is strictly
    // newer in generation. The later StartVm models the submit-level
    // Accepted/Running ack that reaches CP terminal Succeeded before the
    // Core executor has created the VMM.
    for (operation_id, operation_type, generation) in [
        ("op-core-fence-start-1", "StartVm", 1_i64),
        ("op-core-fence-stop-1", "StopVm", 2_i64),
        ("op-core-fence-start-2", "StartVm", 3_i64),
    ] {
        sqlx::query(
            "INSERT INTO operations (\
                operation_id, idempotency_key, resource_kind, resource_id, \
                operation_type, status, desired_generation, requested_at\
             ) VALUES (?, ?, 'vm', 'vm-core-start-fence', ?, 'Succeeded', ?, \
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(operation_id)
        .bind(format!("test:{operation_id}"))
        .bind(operation_type)
        .bind(generation)
        .execute(&pool)
        .await
        .unwrap();
    }

    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-core-start-fence").unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove-core-start-fence".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();

    assert!(!outcome.already_removed);
    assert!(outcome.removed_at.is_empty());
    assert_eq!(
        outcome.in_flight_operations,
        vec!["op-core-fence-start-2".to_string()],
        "a terminal submit-acked StartVm after the last successful StopVm \
         must fence the tombstone even though the service already saw proof"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-core-start-fence'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());

    // A fresh explicit StopVm after that StartVm is the proof required to
    // make the same tombstone safe.
    sqlx::query(
        "INSERT INTO operations (\
            operation_id, idempotency_key, resource_kind, resource_id, \
            operation_type, status, desired_generation, requested_at\
         ) VALUES ('op-core-fence-stop-2', 'test:op-core-fence-stop-2', 'vm', \
                   'vm-core-start-fence', 'StopVm', 'Succeeded', 4, \
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id,
                operation_id: "op-remove-core-start-fence".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 3000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(outcome.in_flight_operations.is_empty());
    assert!(
        !outcome.removed_at.is_empty(),
        "a StopVm after the newest StartVm must release the fence"
    );
}

#[tokio::test]
async fn tombstone_core_managed_equal_generation_stop_does_not_fence_delayed_start() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-core-equal-gen', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES ('node-core-equal-gen', 'x86_64', 1, 1024, 'core-managed')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-core-equal-gen', 'node-core-equal-gen', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // A direct-API caller journals a normal StopVm with the same explicit
    // generation as the delayed StartVm. Core accepts equal generations, so
    // the StartVm can still reach the executor after this stop.
    for (operation_id, operation_type) in [
        ("op-core-equal-start", "StartVm"),
        ("op-core-equal-stop", "StopVm"),
    ] {
        sqlx::query(
            "INSERT INTO operations (\
                operation_id, idempotency_key, resource_kind, resource_id, \
                operation_type, status, desired_generation, requested_at\
             ) VALUES (?, ?, 'vm', 'vm-core-equal-gen', ?, 'Succeeded', 2, \
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(operation_id)
        .bind(format!("test:{operation_id}"))
        .bind(operation_type)
        .execute(&pool)
        .await
        .unwrap();
    }

    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-core-equal-gen").unwrap();
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: node_id.clone(),
                operation_id: "op-remove-core-equal-gen".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();

    assert!(!outcome.already_removed);
    assert!(outcome.removed_at.is_empty());
    assert_eq!(
        outcome.in_flight_operations,
        vec!["op-core-equal-start".to_string()],
        "an equal-generation StopVm must not fence the delayed StartVm"
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-core-equal-gen'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());

    // A strictly newer successful StopVm is valid proof and releases the
    // fence for both start/power rows.
    sqlx::query(
        "INSERT INTO operations (\
            operation_id, idempotency_key, resource_kind, resource_id, \
            operation_type, status, desired_generation, requested_at\
         ) VALUES ('op-core-equal-stop-newer', 'test:op-core-equal-stop-newer', 'vm', \
                   'vm-core-equal-gen', 'StopVm', 'Succeeded', 3, \
                   strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id,
                operation_id: "op-remove-core-equal-gen".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 3000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(outcome.in_flight_operations.is_empty());
    assert!(
        !outcome.removed_at.is_empty(),
        "a strictly newer successful StopVm must release the fence"
    );
}

#[tokio::test]
async fn tombstone_node_reconciles_volume_and_network_operations() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-ops', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES ('vol-ops', 'node-ops', 'vol', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO networks (network_id, node_id, display_name) \
         VALUES ('net-ops', 'node-ops', 'net')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    let make = |operation_id: &str,
                operation_type: &str,
                resource_kind: ResourceKind,
                resource_id: &str,
                status: OperationStatus| {
        OperationCreateInput {
            operation_id: OperationId::new(operation_id).unwrap(),
            idempotency_key: format!("{operation_type}:{resource_id}:{operation_id}"),
            resource_kind,
            resource_id: Some(ResourceId::new(resource_id).unwrap()),
            operation_type: operation_type.into(),
            status,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        }
    };
    for input in [
        make(
            "op-remove-ops",
            "RemoveNode",
            ResourceKind::Node,
            "node-ops",
            OperationStatus::Pending,
        ),
        make(
            "op-vol-pending",
            "CreateVolume",
            ResourceKind::Volume,
            "vol-ops",
            OperationStatus::Pending,
        ),
        make(
            "op-net-pending",
            "UpdateNetworkPolicy",
            ResourceKind::Network,
            "net-ops",
            OperationStatus::Pending,
        ),
        make(
            "op-vol-running",
            "CreateVolume",
            ResourceKind::Volume,
            "vol-ops",
            OperationStatus::Running,
        ),
    ] {
        op_repo.create_or_get(&input).await.unwrap();
    }

    let repo = NodeRepository::new(pool.clone());
    let remove = |operation_id: &str, removed_unix_ms: i64| NodeRemovalInput {
        node_id: NodeId::new("node-ops").unwrap(),
        operation_id: operation_id.into(),
        reason: "retire".into(),
        removed_by: None,
        removed_unix_ms,
    };

    // A Running volume operation is in flight even though it is not a VM op.
    let refused = repo
        .tombstone_node(&remove("op-remove-ops", 2000), None)
        .await
        .unwrap();
    assert!(!refused.already_removed);
    assert_eq!(
        refused.in_flight_operations,
        vec!["op-vol-running".to_string()]
    );

    sqlx::query("UPDATE operations SET status = 'Succeeded' WHERE operation_id = 'op-vol-running'")
        .execute(&pool)
        .await
        .unwrap();
    let outcome = repo
        .tombstone_node(&remove("op-remove-ops", 3000), None)
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(!outcome.removed_at.is_empty());

    for operation_id in ["op-vol-pending", "op-net-pending"] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(operation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Failed");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    }
}

/// #988: the snapshot-marker/operation-type mapping is exact. Only the three
/// snapshot-family volume operations own a `volume_desired_state.snapshot_op`
/// literal; every other type is a no-op.
#[test]
fn snapshot_marker_mapping_is_exact_for_the_snapshot_family_only() {
    assert_eq!(
        snapshot_op_for_operation_type("SnapshotVolume"),
        Some("create")
    );
    assert_eq!(
        snapshot_op_for_operation_type("RestoreVolume"),
        Some("restore")
    );
    assert_eq!(
        snapshot_op_for_operation_type("DeleteVolumeSnapshot"),
        Some("delete")
    );
    for other in [
        "CloneVolume",
        "AttachVolume",
        "DetachVolume",
        "ResizeVolume",
        "DeleteVolume",
        "CreateVolume",
        "MigrateVm",
        "",
    ] {
        assert_eq!(
            snapshot_op_for_operation_type(other),
            None,
            "{other} must not own a volume snapshot marker"
        );
    }
}

/// #988/#993: node removal terminalises every queued volume operation inside
/// the tombstone transaction, never through the orchestrator's completion
/// arms. The removal transaction must clear each snapshot-family operation's
/// own marker (fenced on the owning operation id), and must not clear a
/// marker another operation (or a different literal) owns.
#[tokio::test]
async fn tombstone_node_clears_snapshot_family_markers_at_their_own_operation() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-snap', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // (volume, marker literal, volume generation, operation type, op generation,
    //  marker owner operation id)
    let cases = [
        (
            "vol-snap-restore",
            "restore",
            5,
            "RestoreVolume",
            5,
            "op-vol-snap-restore",
        ),
        (
            "vol-snap-delete",
            "delete",
            5,
            "DeleteVolumeSnapshot",
            5,
            "op-vol-snap-delete",
        ),
        // The marker now belongs to a newer operation; the generation-5
        // operation's terminal clear must not erase it.
        (
            "vol-snap-newer",
            "create",
            6,
            "SnapshotVolume",
            5,
            "op-snap-newer-owner",
        ),
        // A different literal is owned by another operation, not this one.
        (
            "vol-snap-other-literal",
            "delete",
            5,
            "RestoreVolume",
            5,
            "op-vol-snap-other-literal",
        ),
        // A terminal operation is excluded from the mass-fail; a legacy
        // marker it left must survive untouched here.
        (
            "vol-snap-done",
            "create",
            5,
            "SnapshotVolume",
            5,
            "op-vol-snap-done",
        ),
    ];
    for (volume_id, marker, generation, _, _, owner) in cases {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES (?, 'node-snap', ?, 1024)",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
              snapshot_operation_id) \
             VALUES (?, ?, 'Available', ?, 'snap-name', ?)",
        )
        .bind(volume_id)
        .bind(generation)
        .bind(marker)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    }

    let op_repo = OperationRepository::new(pool.clone());
    let make = |operation_id: &str,
                operation_type: &str,
                resource_id: &str,
                status: OperationStatus,
                generation: u64| {
        OperationCreateInput {
            operation_id: OperationId::new(operation_id).unwrap(),
            idempotency_key: format!("{operation_type}:{resource_id}:{operation_id}"),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new(resource_id).unwrap()),
            operation_type: operation_type.into(),
            status,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(generation)),
            observed_generation: None,
            // The removal clear is fenced by the operation's snapshot name,
            // which the accept writes into `correlation_id`.
            correlation_id: Some("snap-name".into()),
            requested_unix_ms: 1000,
        }
    };
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-remove-snap").unwrap(),
            idempotency_key: "RemoveNode:node-snap".into(),
            resource_kind: ResourceKind::Node,
            resource_id: Some(ResourceId::new("node-snap").unwrap()),
            operation_type: "RemoveNode".into(),
            status: OperationStatus::Pending,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    for (volume_id, _, _, operation_type, generation, _) in cases {
        let status = if volume_id == "vol-snap-done" {
            OperationStatus::Succeeded
        } else {
            OperationStatus::Accepted
        };
        op_repo
            .create_or_get(&make(
                &format!("op-{volume_id}"),
                operation_type,
                volume_id,
                status,
                generation as u64,
            ))
            .await
            .unwrap();
    }

    NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-snap").unwrap(),
                operation_id: "op-remove-snap".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();

    let marker = |volume_id: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
                "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
                 FROM volume_desired_state WHERE volume_id = ?",
            )
            .bind(volume_id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    for volume_id in ["vol-snap-restore", "vol-snap-delete"] {
        let (op, name, owner) = marker(volume_id).await;
        assert_eq!(op, None, "{volume_id}: removal must clear its own marker");
        assert_eq!(name, None, "{volume_id}: removal must clear the name");
        assert_eq!(
            owner, None,
            "{volume_id}: removal must clear the marker owner"
        );
    }
    assert_eq!(
        marker("vol-snap-newer").await,
        (
            Some("create".to_string()),
            Some("snap-name".to_string()),
            Some("op-snap-newer-owner".to_string())
        ),
        "an earlier operation must not erase the newer owner's marker"
    );
    assert_eq!(
        marker("vol-snap-other-literal").await,
        (
            Some("delete".to_string()),
            Some("snap-name".to_string()),
            Some("op-vol-snap-other-literal".to_string())
        ),
        "a restore operation must not clear a delete marker"
    );
    assert_eq!(
        marker("vol-snap-done").await,
        (
            Some("create".to_string()),
            Some("snap-name".to_string()),
            Some("op-vol-snap-done".to_string())
        ),
        "a terminal operation is excluded from the removal mass-fail"
    );

    // Every nonterminal volume operation was still failed by removal.
    for volume_id in [
        "vol-snap-restore",
        "vol-snap-delete",
        "vol-snap-newer",
        "vol-snap-other-literal",
    ] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(format!("op-{volume_id}"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Failed", "{volume_id}");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"), "{volume_id}");
    }
}

/// #947 review: node removal clears a volume snapshot marker only for the
/// operation whose `correlation_id` names it. A legacy/replayed row with a
/// different name is indistinguishable by literal + owner alone, so the
/// name is an additional ownership discriminator. A row without a usable
/// name fails closed.
#[tokio::test]
async fn tombstone_node_clears_snapshot_marker_only_for_the_owning_name() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-snap-name', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // (volume, marker name, operation correlation name)
    let cases = [
        // The active operation carries a different name than the marker
        // owner, which is already terminal and therefore not failed by this
        // removal. The non-owning active operation must not clear it.
        ("vol-snap-shared-name", "snap-b", Some("snap-a")),
        // The active operation owns the marker: removal clears it.
        ("vol-snap-active-match", "snap-c", Some("snap-c")),
        // No usable name: fail closed, the marker is retained.
        ("vol-snap-no-name", "snap-d", None),
    ];
    for (volume_id, marker_name, _) in cases {
        sqlx::query(
            "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
             VALUES (?, 'node-snap-name', ?, 1024)",
        )
        .bind(volume_id)
        .bind(volume_id)
        .execute(&pool)
        .await
        .unwrap();
        // The owner is the operation that actually wrote this marker; for
        // the shared-name case that is the already-terminal `op-snap-b-terminal`.
        let owner = if volume_id == "vol-snap-shared-name" {
            "op-snap-b-terminal".to_string()
        } else {
            format!("op-{volume_id}")
        };
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
              snapshot_operation_id) \
             VALUES (?, 5, 'Available', 'create', ?, ?)",
        )
        .bind(volume_id)
        .bind(marker_name)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    }

    let op_repo = OperationRepository::new(pool.clone());
    let make = |operation_id: &str,
                resource_id: &str,
                status: OperationStatus,
                correlation_id: Option<&str>| {
        OperationCreateInput {
            operation_id: OperationId::new(operation_id).unwrap(),
            idempotency_key: format!("SnapshotVolume:{resource_id}:{operation_id}"),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new(resource_id).unwrap()),
            operation_type: "SnapshotVolume".into(),
            status,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(5)),
            observed_generation: None,
            correlation_id: correlation_id.map(str::to_string),
            requested_unix_ms: 1000,
        }
    };
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-remove-snap-name").unwrap(),
            idempotency_key: "RemoveNode:node-snap-name".into(),
            resource_kind: ResourceKind::Node,
            resource_id: Some(ResourceId::new("node-snap-name").unwrap()),
            operation_type: "RemoveNode".into(),
            status: OperationStatus::Pending,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    for (volume_id, _, correlation_name) in cases {
        op_repo
            .create_or_get(&make(
                &format!("op-{volume_id}"),
                volume_id,
                OperationStatus::Accepted,
                correlation_name,
            ))
            .await
            .unwrap();
    }
    // The marker owner for the shared-name case already terminalised outside
    // this removal, so removal will not fail (or clear for) it.
    op_repo
        .create_or_get(&make(
            "op-snap-b-terminal",
            "vol-snap-shared-name",
            OperationStatus::Succeeded,
            Some("snap-b"),
        ))
        .await
        .unwrap();

    NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-snap-name").unwrap(),
                operation_id: "op-remove-snap-name".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();

    let marker = |volume_id: &str| {
        let pool = pool.clone();
        let volume_id = volume_id.to_string();
        async move {
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
                "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
                 FROM volume_desired_state WHERE volume_id = ?",
            )
            .bind(volume_id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        marker("vol-snap-shared-name").await,
        (
            Some("create".to_string()),
            Some("snap-b".to_string()),
            Some("op-snap-b-terminal".to_string())
        ),
        "a non-owning operation must not clear the marker"
    );
    assert_eq!(
        marker("vol-snap-active-match").await,
        (None, None, None),
        "the owning operation clears its marker"
    );
    assert_eq!(
        marker("vol-snap-no-name").await,
        (
            Some("create".to_string()),
            Some("snap-d".to_string()),
            Some("op-vol-snap-no-name".to_string())
        ),
        "a row without a usable snapshot name fails closed"
    );

    // Every nonterminal volume operation was still failed by removal.
    for op_id in [
        "op-vol-snap-shared-name",
        "op-vol-snap-active-match",
        "op-vol-snap-no-name",
    ] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Failed", "{op_id}");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"), "{op_id}");
    }
}

/// Seed the `nodes`/`volumes` parents the volume desired-state FK requires.
async fn seed_atomic_snapshot_fixture(pool: &StorePool, volume_id: &str) {
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-atomic', 'host', 'host') ON CONFLICT(node_id) DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES (?, 'node-atomic', ?, 1024)",
    )
    .bind(volume_id)
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
}

/// #988 round 2: the terminal status write and the snapshot-marker clear must
/// commit together. Both become visible after one successful call.
#[tokio::test]
async fn complete_terminal_and_clear_snapshot_intent_commits_status_and_clear() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-atomic-ok").await;
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-atomic-ok").unwrap(),
            idempotency_key: "restore:vol-atomic-ok".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-atomic-ok").unwrap()),
            operation_type: "RestoreVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ('vol-atomic-ok', 1, 'Available', 'restore', 'snap', 'op-atomic-ok')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-atomic-ok").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("SNAPSHOT_NOT_FOUND".into()),
                error_message: Some("missing".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "RestoreVolume",
            "vol-atomic-ok",
            Some("snap"),
            TerminalStatusGuard::Unconditional,
            None,
        )
        .await
        .unwrap();

    assert!(completion.status_applied);
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::Cleared);
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-atomic-ok'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("SNAPSHOT_NOT_FOUND"));
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state WHERE volume_id = 'vol-atomic-ok'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, (None, None));
}

/// #993: a sibling attach/resize accept bumps `desired_generation` while a
/// snapshot-family operation is still live. The marker must survive those
/// patches and the terminal clear must still match on the owning operation
/// id, leaving the sibling intent in place.
#[tokio::test]
async fn sibling_volume_verbs_do_not_strand_or_clear_a_live_snapshot_marker() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-sibling").await;
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-sibling-snap").unwrap(),
            idempotency_key: "snapshot:vol-sibling".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-sibling").unwrap()),
            operation_type: "SnapshotVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    desired_repo
        .set_volume_snapshot(
            &VolumeSnapshotPatchInput {
                volume_id: ResourceId::new("vol-sibling").unwrap(),
                desired_generation: Generation::new(1),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                snapshot_op: Some("create".into()),
                snapshot_name: Some("snap".into()),
                snapshot_operation_id: Some("op-sibling-snap".into()),
                requested_unix_ms: 1000,
            },
            None,
        )
        .await
        .expect("snapshot accept");

    // Sibling attach and resize, both accepted mid-snapshot (generations
    // 2 and 3), must not touch any marker column.
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-sibling', 'vm-sibling')")
        .execute(&pool)
        .await
        .expect("seed the attach target vm");
    desired_repo
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: ResourceId::new("vol-sibling").unwrap(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                attached_vm_id: Some(ResourceId::new("vm-sibling").unwrap()),
                attachment_operation_id: None,
                requested_unix_ms: 2000,
            },
            None,
        )
        .await
        .expect("sibling attach accepted mid-snapshot");
    desired_repo
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: ResourceId::new("vol-sibling").unwrap(),
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                resize_to_bytes: Some(4096),
                resize_operation_id: None,
                requested_unix_ms: 3000,
            },
            None,
        )
        .await
        .expect("sibling resize accepted mid-snapshot");

    let marker = |pool: StorePool| async move {
        sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>, i64)>(
            "SELECT snapshot_op, snapshot_name, snapshot_operation_id, desired_generation \
             FROM volume_desired_state WHERE volume_id = 'vol-sibling'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(
        marker(pool.clone()).await,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-sibling-snap".into()),
            3
        ),
        "sibling verbs bump the generation but never touch the snapshot marker"
    );

    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-sibling-snap").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 4000,
            },
            "SnapshotVolume",
            "vol-sibling",
            Some("snap"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        completion.snapshot_intent,
        SnapshotIntentClear::Cleared,
        "a sibling generation bump must not strand the marker"
    );
    assert_eq!(
        marker(pool.clone()).await,
        (None, None, None, 3),
        "the clear removes all three marker columns and keeps the sibling generation"
    );
    let (attached, resized): (Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT attached_vm_id, resize_to_bytes FROM volume_desired_state \
         WHERE volume_id = 'vol-sibling'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached.as_deref(), Some("vm-sibling"));
    assert_eq!(resized, Some(4096), "the sibling intents are untouched");
}

/// Accept one live snapshot-family intent for a test volume.
async fn accept_snapshot_for_test(
    repo: &DesiredStateRepository,
    volume_id: &str,
    op_id: &str,
    snapshot_name: &str,
) -> Result<bool, StoreError> {
    repo.set_volume_snapshot(
        &VolumeSnapshotPatchInput {
            volume_id: ResourceId::new(volume_id).unwrap(),
            desired_generation: Generation::new(1),
            desired_status: None,
            requested_by: Some("test".into()),
            updated_by: None,
            snapshot_op: Some("create".into()),
            snapshot_name: Some(snapshot_name.into()),
            snapshot_operation_id: Some(op_id.into()),
            requested_unix_ms: 1000,
        },
        None,
    )
    .await
}

/// #996: snapshot-family accepts are serialised per volume. While A's marker
/// is live, a different operation B is refused and A's marker is untouched;
/// a replay of A's live intent is an idempotent rewrite. After A terminalises,
/// a replay of the terminal operation writes nothing and a new accept
/// succeeds.
#[tokio::test]
async fn snapshot_accepts_are_serialised_per_volume_owner() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-direct").await;
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    for op_id in ["op-direct-a", "op-direct-b", "op-direct-c"] {
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                idempotency_key: format!("request:{op_id}"),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new("vol-direct").unwrap()),
                operation_type: "SnapshotVolume".into(),
                status: OperationStatus::Accepted,
                requested_by: None,
                updated_by: None,
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: Some("snap".into()),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
    }

    assert!(
        accept_snapshot_for_test(&desired_repo, "vol-direct", "op-direct-a", "snap")
            .await
            .expect("A accepts"),
        "A writes the marker"
    );
    let marker = |pool: StorePool| async move {
        sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
            "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
             FROM volume_desired_state WHERE volume_id = 'vol-direct'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(
        marker(pool.clone()).await,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-direct-a".into())
        )
    );

    // B is a different owner while A is live: refused, A's marker intact.
    let conflict = accept_snapshot_for_test(&desired_repo, "vol-direct", "op-direct-b", "snap")
        .await
        .expect_err("a second owner must be refused");
    assert!(
        matches!(
            conflict,
            StoreError::Conflict { entity, ref id, .. }
                if entity == "volume" && id == "vol-direct"
        ),
        "the refusal is the loud per-volume Conflict, got: {conflict:?}"
    );
    assert_eq!(
        marker(pool.clone()).await,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-direct-a".into())
        ),
        "the refused accept leaves A's marker untouched"
    );

    // A's own live replay is an idempotent rewrite.
    assert!(
        accept_snapshot_for_test(&desired_repo, "vol-direct", "op-direct-a", "snap")
            .await
            .expect("A replays"),
        "the same live owner may rewrite its marker"
    );

    let update = |op_id: &str| OperationStatusUpdateInput {
        operation_id: OperationId::new(op_id).unwrap(),
        status: OperationStatus::Succeeded,
        error_code: None,
        error_message: None,
        observed_generation: None,
        updated_by: Some("orchestrator".into()),
        updated_unix_ms: 2000,
    };
    let a = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &update("op-direct-a"),
            "SnapshotVolume",
            "vol-direct",
            Some("snap"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .unwrap();
    assert_eq!(a.snapshot_intent, SnapshotIntentClear::Cleared);
    assert_eq!(marker(pool.clone()).await, (None, None, None));

    // A is terminal now: replaying it writes no marker state.
    assert!(
        !accept_snapshot_for_test(&desired_repo, "vol-direct", "op-direct-a", "snap")
            .await
            .expect("a terminal replay is a no-op"),
        "the terminal replay must not report a write"
    );
    assert_eq!(marker(pool.clone()).await, (None, None, None));

    // A new operation accepts after A cleared.
    assert!(
        accept_snapshot_for_test(&desired_repo, "vol-direct", "op-direct-c", "snap")
            .await
            .expect("C accepts after A terminalises"),
        "C writes the marker"
    );
    assert_eq!(
        marker(pool.clone()).await,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-direct-c".into())
        )
    );

    // And a late replay of A still cannot disturb C.
    assert!(
        !accept_snapshot_for_test(&desired_repo, "vol-direct", "op-direct-a", "snap")
            .await
            .expect("the terminal replay stays a no-op"),
    );
    assert_eq!(
        marker(pool.clone()).await,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-direct-c".into())
        ),
        "the terminal replay leaves the newer owner untouched"
    );
}

/// #993 follow-up (review 5 BLOCKER): `set_volume_snapshot_on` binds the marker
/// name to the owning operation's `correlation_id` in its one
/// `BEGIN IMMEDIATE` transaction. Concurrent NULL-correlation replays can both
/// pass the service guard, but only one wins the NULL-only backfill; the loser
/// must then be refused here instead of committing a marker name the
/// correlation-derived terminal clear can never match. A matching name and a
/// NULL correlation (legacy backfill) keep working.
#[tokio::test]
async fn snapshot_marker_name_is_bound_to_the_operation_correlation_name() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());

    for (volume_id, op_id, correlation, requested, expect_conflict) in [
        (
            "vol-name-bind-mismatch",
            "op-name-bind-mismatch",
            Some("snap-a"),
            "snap-b",
            true,
        ),
        (
            "vol-name-bind-match",
            "op-name-bind-match",
            Some("snap-a"),
            "snap-a",
            false,
        ),
        (
            "vol-name-bind-null",
            "op-name-bind-null",
            None,
            "snap-any",
            false,
        ),
    ] {
        seed_snapshot_vds(&pool, volume_id, 1, None, None, None, None).await;
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                idempotency_key: format!("request:{op_id}"),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new(volume_id).unwrap()),
                operation_type: "SnapshotVolume".into(),
                status: OperationStatus::Accepted,
                requested_by: None,
                updated_by: None,
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: correlation.map(str::to_string),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();

        let result = desired_repo
            .set_volume_snapshot(
                &VolumeSnapshotPatchInput {
                    volume_id: ResourceId::new(volume_id).unwrap(),
                    desired_generation: Generation::new(1),
                    desired_status: None,
                    requested_by: Some("test".into()),
                    updated_by: None,
                    snapshot_op: Some("create".into()),
                    snapshot_name: Some(requested.into()),
                    snapshot_operation_id: Some(op_id.into()),
                    requested_unix_ms: 1000,
                },
                None,
            )
            .await;

        let correlation_after: Option<String> =
            sqlx::query_scalar("SELECT correlation_id FROM operations WHERE operation_id = $1")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        if expect_conflict {
            let err = result.expect_err("a name that diverges from correlation_id is refused");
            match err {
                StoreError::SnapshotNameMismatch {
                    volume_id: refused_volume,
                    operation_id,
                    recorded,
                    requested,
                } => {
                    assert_eq!(refused_volume, volume_id);
                    assert_eq!(operation_id, op_id);
                    assert_eq!(recorded, "snap-a");
                    assert_eq!(requested, "snap-b");
                }
                other => panic!("expected StoreError::SnapshotNameMismatch, got: {other:?}"),
            }
            assert_eq!(
                snapshot_vds_shape(&pool, volume_id).await,
                (None, None, None, 1),
                "the refused patch must write no marker"
            );
            assert_eq!(
                correlation_after.as_deref(),
                Some("snap-a"),
                "the refused patch must not touch the operation row"
            );
        } else {
            assert!(
                result.expect("a matching or NULL-correlation name is accepted"),
                "the patch writes the marker"
            );
            assert_eq!(
                snapshot_vds_shape(&pool, volume_id).await,
                (Some("create".into()), Some(requested.into()), None, 1),
                "the accepted patch writes the marker it owns"
            );
            assert_eq!(
                correlation_after.as_deref(),
                correlation,
                "the store never rewrites correlation_id"
            );
        }
    }
}

/// #993 follow-up: the snapshot-accept no-op guard must mirror the accept
/// SQL's retry rule. `Failed/INTENT_PERSISTENCE_FAILED` is retryable, so it
/// reaches the per-volume conflict instead of silently writing nothing;
/// `Failed/NODE_REMOVED` is not re-acceptable and stays a pure no-op.
#[tokio::test]
async fn snapshot_accept_guard_matches_the_retryable_operation_set() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-guard").await;
    let desired_repo = DesiredStateRepository::new(pool.clone());
    let op_repo = OperationRepository::new(pool.clone());
    for op_id in ["op-guard-a", "op-guard-b", "op-guard-removed"] {
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                idempotency_key: format!("request:{op_id}"),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new("vol-guard").unwrap()),
                operation_type: "SnapshotVolume".into(),
                status: OperationStatus::Accepted,
                requested_by: None,
                updated_by: None,
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: Some("snap".into()),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
    }
    for (op_id, code) in [
        ("op-guard-b", "INTENT_PERSISTENCE_FAILED"),
        ("op-guard-removed", "NODE_REMOVED"),
    ] {
        op_repo
            .update_status(&OperationStatusUpdateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                status: OperationStatus::Failed,
                error_code: Some(code.into()),
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 2000,
            })
            .await
            .unwrap();
    }

    assert!(
        accept_snapshot_for_test(&desired_repo, "vol-guard", "op-guard-a", "snap")
            .await
            .expect("A accepts"),
        "A writes the marker"
    );
    let conflict = accept_snapshot_for_test(&desired_repo, "vol-guard", "op-guard-b", "snap")
        .await
        .expect_err("the retryable failure must still hit the live-owner conflict");
    assert!(
        matches!(conflict, StoreError::Conflict { entity, .. } if entity == "volume"),
        "the retryable failure is not a silent no-op, got: {conflict:?}"
    );
    assert!(
        !accept_snapshot_for_test(&desired_repo, "vol-guard", "op-guard-removed", "snap")
            .await
            .expect("NODE_REMOVED stays a no-op"),
        "a removed node's operation writes no marker"
    );
    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-guard'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-guard-a".into())
        ),
        "neither failure clears or replaces A's marker"
    );
}

/// #993/#996: a terminal clear replayed on behalf of an already-terminal
/// operation (an accept retry) matches no active row and must leave the newer
/// owner's marker exactly as it was.
#[tokio::test]
async fn retrying_an_already_terminal_accept_cannot_clear_a_newer_marker() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-retry").await;
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-retry-old").unwrap(),
            idempotency_key: "request:op-retry-old".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-retry").unwrap()),
            operation_type: "SnapshotVolume".into(),
            status: OperationStatus::Succeeded,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    // A newer operation owns the marker (same literal and canonical name).
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ('vol-retry', 1, 'Available', 'create', 'snap', 'op-retry-new')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-retry-old").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("INTENT_PERSISTENCE_FAILED".into()),
                error_message: Some("persist boom".into()),
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 2000,
            },
            "SnapshotVolume",
            "vol-retry",
            Some("snap"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .unwrap();
    assert!(!completion.status_applied);
    assert_eq!(
        completion.snapshot_intent,
        SnapshotIntentClear::StatusNotApplied
    );

    assert!(
        !op_repo
            .clear_volume_snapshot_intent(
                "SnapshotVolume",
                "vol-retry",
                "op-retry-old",
                Some("snap")
            )
            .await
            .unwrap(),
        "the retried operation does not own the marker"
    );
    let marker: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = 'vol-retry'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (
            Some("create".into()),
            Some("snap".into()),
            Some("op-retry-new".into())
        ),
        "the newer owner's marker survives the retry"
    );

    assert!(op_repo
        .clear_volume_snapshot_intent("SnapshotVolume", "vol-retry", "op-retry-new", Some("snap"))
        .await
        .unwrap());
}

/// #988 round 2: a clear that matches no row (the marker moved to a newer
/// generation) must NOT roll back the terminal status. It reports the miss and
/// commits the status alone.
#[tokio::test]
async fn complete_terminal_and_clear_snapshot_intent_keeps_status_when_clear_misses() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-atomic-newer").await;
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-atomic-newer").unwrap(),
            idempotency_key: "restore:vol-atomic-newer".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-atomic-newer").unwrap()),
            operation_type: "RestoreVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    // A newer intent owns the marker at generation 2.
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ('vol-atomic-newer', 2, 'Available', 'restore', 'snap-newer', 'op-atomic-newer-b')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-atomic-newer").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("DISPATCH_FAILED".into()),
                error_message: Some("terminal".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "RestoreVolume",
            "vol-atomic-newer",
            Some("snap"),
            TerminalStatusGuard::Unconditional,
            None,
        )
        .await
        .unwrap();

    assert!(completion.status_applied, "the status write must commit");
    assert_eq!(completion.snapshot_intent, SnapshotIntentClear::NotMatched);
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-atomic-newer'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Failed");
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state WHERE volume_id = 'vol-atomic-newer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (Some("restore".to_string()), Some("snap-newer".to_string())),
        "the generation-1 clear must not erase the generation-2 marker"
    );
}

/// #947 review: accepts are serialised per volume, but a legacy or replayed
/// row may still carry a different snapshot name. Operation A terminalising
/// must not clear the marker operation B owns: the clear is fenced by the
/// operation's snapshot name as well as its literal and owner, and A still
/// terminalises normally.
#[tokio::test]
async fn complete_terminal_clear_is_fenced_by_snapshot_name() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-name-fence").await;
    let op_repo = OperationRepository::new(pool.clone());
    for (op_id, name) in [("op-name-a", "snap-a"), ("op-name-b", "snap-b")] {
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                idempotency_key: format!("snapshot:vol-name-fence:{op_id}"),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new("vol-name-fence").unwrap()),
                operation_type: "SnapshotVolume".into(),
                status: OperationStatus::Accepted,
                requested_by: None,
                updated_by: None,
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: Some(name.into()),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
    }
    // B installed the in-flight marker at the shared generation.
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ('vol-name-fence', 1, 'Available', 'create', 'snap-b', 'op-name-b')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let update = |op_id: &str| OperationStatusUpdateInput {
        operation_id: OperationId::new(op_id).unwrap(),
        status: OperationStatus::Failed,
        error_code: Some("SNAPSHOT_IN_USE".into()),
        error_message: Some("source attached".into()),
        observed_generation: None,
        updated_by: Some("orchestrator".into()),
        updated_unix_ms: 2000,
    };
    let a = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &update("op-name-a"),
            "SnapshotVolume",
            "vol-name-fence",
            Some("snap-a"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .unwrap();
    assert!(a.status_applied, "A still terminalises normally");
    assert_eq!(
        a.snapshot_intent,
        SnapshotIntentClear::NotMatched,
        "A does not own B's marker"
    );
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state \
         WHERE volume_id = 'vol-name-fence'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (Some("create".into()), Some("snap-b".into())),
        "B's in-flight marker must survive A's terminal write"
    );

    // B's own (matching) terminal write clears it.
    let b = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &update("op-name-b"),
            "SnapshotVolume",
            "vol-name-fence",
            Some("snap-b"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .unwrap();
    assert!(b.status_applied);
    assert_eq!(b.snapshot_intent, SnapshotIntentClear::Cleared);
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state \
         WHERE volume_id = 'vol-name-fence'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, (None, None));
}

/// #947 review: only a winning terminal writer may touch the marker. A losing
/// `ActiveOnly` transition reports `StatusNotApplied` and leaves the marker
/// exactly as the winner left it.
#[tokio::test]
async fn complete_terminal_clear_skips_when_status_not_applied() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-lost-writer").await;
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-lost-writer").unwrap(),
            idempotency_key: "snapshot:vol-lost-writer".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-lost-writer").unwrap()),
            operation_type: "SnapshotVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap-lost".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    // Another writer already terminalised the row.
    sqlx::query(
        "UPDATE operations SET status = 'Failed', error_code = 'NODE_REMOVED', \
         error_message = 'node removed' WHERE operation_id = 'op-lost-writer'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ('vol-lost-writer', 1, 'Available', 'create', 'snap-lost', 'op-lost-writer')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let completion = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-lost-writer").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "SnapshotVolume",
            "vol-lost-writer",
            Some("snap-lost"),
            TerminalStatusGuard::ActiveOnly,
            None,
        )
        .await
        .unwrap();
    assert!(!completion.status_applied);
    assert_eq!(
        completion.snapshot_intent,
        SnapshotIntentClear::StatusNotApplied,
        "the losing writer must not touch the marker"
    );
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state \
         WHERE volume_id = 'vol-lost-writer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker, (Some("create".into()), Some("snap-lost".into())));
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-lost-writer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
}

/// #947 review: a matching name still clears on terminal success and failure;
/// a missing or empty name is fail-closed (`MissingSnapshotName`) and retains
/// the marker, because ownership cannot be proven.
#[tokio::test]
async fn complete_terminal_clear_requires_the_operation_name() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let op_repo = OperationRepository::new(pool.clone());
    let cases = [
        (
            "vol-name-success",
            "op-name-success",
            OperationStatus::Succeeded,
            Some("snap"),
        ),
        (
            "vol-name-failure",
            "op-name-failure",
            OperationStatus::Failed,
            Some("snap"),
        ),
        (
            "vol-name-missing",
            "op-name-missing",
            OperationStatus::Failed,
            None,
        ),
        (
            "vol-name-empty",
            "op-name-empty",
            OperationStatus::Failed,
            Some(""),
        ),
    ];
    for (volume_id, op_id, _status, _) in cases {
        seed_atomic_snapshot_fixture(&pool, volume_id).await;
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                idempotency_key: format!("snapshot:{volume_id}"),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new(volume_id).unwrap()),
                operation_type: "SnapshotVolume".into(),
                status: OperationStatus::Accepted,
                requested_by: None,
                updated_by: None,
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: Some("snap".into()),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
              snapshot_operation_id) \
             VALUES (?, 1, 'Available', 'create', 'snap', ?)",
        )
        .bind(volume_id)
        .bind(op_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    for (volume_id, op_id, status, snapshot_name) in cases {
        let completion = op_repo
            .complete_terminal_and_clear_snapshot_intent(
                &OperationStatusUpdateInput {
                    operation_id: OperationId::new(op_id).unwrap(),
                    status,
                    error_code: (status == OperationStatus::Failed)
                        .then(|| "SNAPSHOT_IN_USE".into()),
                    error_message: (status == OperationStatus::Failed)
                        .then(|| "source attached".into()),
                    observed_generation: None,
                    updated_by: Some("orchestrator".into()),
                    updated_unix_ms: 2000,
                },
                "SnapshotVolume",
                volume_id,
                snapshot_name,
                TerminalStatusGuard::ActiveOnly,
                None,
            )
            .await
            .unwrap();
        assert!(completion.status_applied, "{op_id}");
        let marker: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT snapshot_op, snapshot_name FROM volume_desired_state WHERE volume_id = ?",
        )
        .bind(volume_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        if snapshot_name.filter(|name| !name.is_empty()).is_some() {
            assert_eq!(
                completion.snapshot_intent,
                SnapshotIntentClear::Cleared,
                "{op_id}: a matching name clears on {status:?}"
            );
            assert_eq!(marker, (None, None), "{op_id}");
        } else {
            assert_eq!(
                completion.snapshot_intent,
                SnapshotIntentClear::MissingSnapshotName,
                "{op_id}: a missing/empty name is fail-closed"
            );
            assert_eq!(
                marker,
                (Some("create".into()), Some("snap".into())),
                "{op_id}: the unowned marker is retained"
            );
        }
    }
}

/// #988 round 2: a failure inside the atomic method rolls back BOTH writes, so
/// the crash-not-between-statements property is real and not just ordering.
#[tokio::test]
async fn complete_terminal_and_clear_snapshot_intent_rolls_back_both_on_error() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-atomic-forced").await;
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-atomic-forced").unwrap(),
            idempotency_key: "restore:vol-atomic-forced".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-atomic-forced").unwrap()),
            operation_type: "RestoreVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES ('vol-atomic-forced', 1, 'Available', 'restore', 'snap', 'op-atomic-forced')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Deterministically fail the marker clear AFTER the status write ran.
    sqlx::query(
        "CREATE TRIGGER force_snapshot_clear_failure \
         BEFORE UPDATE ON volume_desired_state \
         WHEN OLD.snapshot_op = 'restore' AND NEW.snapshot_op IS NULL \
         BEGIN SELECT RAISE(ABORT, 'forced clear failure'); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let result = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-atomic-forced").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("DISPATCH_FAILED".into()),
                error_message: Some("terminal".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "RestoreVolume",
            "vol-atomic-forced",
            Some("snap"),
            TerminalStatusGuard::Unconditional,
            None,
        )
        .await;
    assert!(result.is_err(), "the forced clear failure must surface");

    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-atomic-forced'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        status, "Accepted",
        "the failed transaction must roll the status write back"
    );
    let marker: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT snapshot_op, snapshot_name FROM volume_desired_state WHERE volume_id = 'vol-atomic-forced'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        marker,
        (Some("restore".to_string()), Some("snap".to_string())),
        "the rolled-back transaction must leave the marker set"
    );
}

/// #988 round 3 (blocking 1): the optimistic-topology revert is failure-only.
/// A successful Attach/Detach already persisted the intended `attached_vm_id`
/// at accept time, so a revert paired with `Succeeded` must be ignored by the
/// store even if a caller passes one (defence in depth). A failure status
/// still applies it.
#[tokio::test]
async fn complete_terminal_and_clear_snapshot_intent_applies_the_topology_revert_only_on_failure() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_atomic_snapshot_fixture(&pool, "vol-topology-guard").await;
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-live', 'node-atomic', 'vm-live'), ('vm-prev', 'node-atomic', 'vm-prev')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let op_repo = OperationRepository::new(pool.clone());
    for op_id in ["op-topology-success", "op-topology-failed"] {
        op_repo
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new(op_id).unwrap(),
                idempotency_key: format!("attach:vol-topology-guard:{op_id}"),
                resource_kind: ResourceKind::Volume,
                resource_id: Some(ResourceId::new("vol-topology-guard").unwrap()),
                operation_type: "AttachVolume".into(),
                status: OperationStatus::Accepted,
                requested_by: None,
                updated_by: None,
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: Some("vm=vm-live".into()),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-topology-guard', 1, 'Attached', 'vm-live')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
         VALUES ('vol-topology-guard', 1, 'Attached', 'healthy', 'vm-prev')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let revert_to = |attached_vm_id: Option<&'static str>| VolumeTopologyRevert {
        volume_id: "vol-topology-guard",
        desired_generation: 1,
        attached_vm_id,
    };

    // Success: the store ignores the supplied revert.
    let success = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-topology-success").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            "AttachVolume",
            "vol-topology-guard",
            None,
            TerminalStatusGuard::Unconditional,
            Some(&revert_to(None)),
        )
        .await
        .unwrap();
    assert!(success.status_applied);
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-topology-guard'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-live"),
        "a successful attach/detach must keep the intended topology"
    );

    // Failure: the same revert applies.
    let failed = op_repo
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-topology-failed").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("DISPATCH_FAILED".into()),
                error_message: Some("terminal".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 3000,
            },
            "AttachVolume",
            "vol-topology-guard",
            None,
            TerminalStatusGuard::Unconditional,
            Some(&revert_to(Some("vm-prev"))),
        )
        .await
        .unwrap();
    assert!(failed.status_applied);
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-topology-guard'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-prev"),
        "a terminal failure must still apply the topology revert"
    );
}

/// #988 round 2 (blocker 2): a retryable dispatch failure is ONE durable
/// transition to `RetryPending`. There is no intermediate terminal row, and
/// the retry row is not marked completed.
#[tokio::test]
async fn mark_dispatch_failure_for_retry_is_a_single_nonterminal_transition() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-retry-single").unwrap(),
            idempotency_key: "restore:vol-retry-single".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-retry-single").unwrap()),
            operation_type: "RestoreVolume".into(),
            status: OperationStatus::Running,
            requested_by: None,
            updated_by: Some("orchestrator".into()),
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();

    let updated = op_repo
        .mark_dispatch_failure_for_retry(
            &OperationId::new("op-retry-single").unwrap(),
            1,
            "2026-01-01T00:00:10Z",
            "AGENT_REJECTED",
            "agent restarting",
            2000,
        )
        .await
        .unwrap();
    assert!(updated);

    let (status, code, retry_count, next_retry_at, completed_at): (
        String,
        Option<String>,
        i32,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT status, error_code, retry_count, next_retry_at, completed_at \
         FROM operations WHERE operation_id = 'op-retry-single'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "RetryPending");
    assert_eq!(code.as_deref(), Some("AGENT_REJECTED"));
    assert_eq!(retry_count, 1);
    assert_eq!(next_retry_at.as_deref(), Some("2026-01-01T00:00:10Z"));
    assert!(
        completed_at.is_none(),
        "the retry row must never have been stamped terminal"
    );

    // A `Failed/NODE_REMOVED` row stays terminal: removal never resurrects.
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-retry-removed").unwrap(),
            idempotency_key: "restore:vol-retry-removed".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-retry-removed").unwrap()),
            operation_type: "RestoreVolume".into(),
            status: OperationStatus::Failed,
            requested_by: None,
            updated_by: None,
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some("snap".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
    sqlx::query(
        "UPDATE operations SET error_code = 'NODE_REMOVED' \
         WHERE operation_id = 'op-retry-removed'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let resurrected = op_repo
        .mark_dispatch_failure_for_retry(
            &OperationId::new("op-retry-removed").unwrap(),
            1,
            "2026-01-01T00:00:10Z",
            "AGENT_REJECTED",
            "agent restarting",
            2000,
        )
        .await
        .unwrap();
    assert!(!resurrected, "a NODE_REMOVED row must stay terminal");
}

/// Review major 4: node removal fails every queued operation in the tombstone
/// transaction. A queued AttachVolume must also revert its accept-time
/// optimistic attachment (to the prior A encoded as `prev=`) in that same
/// transaction.
#[tokio::test]
async fn tombstone_node_reverts_a_queued_attach_topology() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-m4-rm', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for vm_id in ["vm-a", "vm-b"] {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?1, ?1)")
            .bind(vm_id)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES ('vol-m4-rm', 'node-m4-rm', 'vol', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-m4-rm', 5, 'Attached', 'vm-b')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
         VALUES ('vol-m4-rm', 4, 'Attached', 'healthy', 'vm-a')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-m4-rm").unwrap(),
            idempotency_key: "AttachVolume:vol-m4-rm".into(),
            resource_kind: ResourceKind::Volume,
            resource_id: Some(ResourceId::new("vol-m4-rm").unwrap()),
            operation_type: "AttachVolume".into(),
            status: OperationStatus::Accepted,
            requested_by: Some("admin".into()),
            updated_by: Some("admin".into()),
            desired_generation: Some(Generation::new(5)),
            observed_generation: None,
            // The accept-time correlation: attaching B over prior A.
            correlation_id: Some("vm=vm-b:prev=vm-a".into()),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();

    let repo = NodeRepository::new(pool.clone());
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-m4-rm").unwrap(),
                operation_id: "op-remove-m4".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);

    let (status, code): (String, Option<String>) =
        sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = 'op-m4-rm'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-m4-rm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-a"),
        "removal must restore the prior attachment in the same transaction"
    );
}

#[tokio::test]
async fn operation_admission_and_acceptance_are_tombstone_safe() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-admit', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE nodes SET removed_at = '2026-01-01T00:00:00Z' WHERE node_id = 'node-admit'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    let input = OperationCreateInput {
        operation_id: OperationId::new("op-admit").unwrap(),
        idempotency_key: "StartVm:vm-admit".into(),
        resource_kind: ResourceKind::Vm,
        resource_id: Some(ResourceId::new("vm-admit").unwrap()),
        operation_type: "StartVm".into(),
        status: OperationStatus::Pending,
        requested_by: None,
        updated_by: None,
        desired_generation: None,
        observed_generation: None,
        correlation_id: None,
        requested_unix_ms: 1000,
    };
    match op_repo.create_or_get_for_node(&input, "node-admit").await {
        Err(StoreError::NotFound { entity: "node", .. }) => {}
        Err(other) => panic!("unexpected refusal: {other}"),
        Ok(_) => panic!("a tombstoned node must not admit a new operation"),
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_id = 'op-admit'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 0, "a refused admission must not journal a row");

    // Cleanup types remain admissible so a retained VM can be removed.
    let cleanup = OperationCreateInput {
        operation_id: OperationId::new("op-cleanup").unwrap(),
        idempotency_key: "DeleteVm:vm-admit".into(),
        operation_type: "DeleteVm".into(),
        ..input
    };
    let receipt = op_repo
        .create_or_get(&cleanup)
        .await
        .expect("cleanup operations may reference a tombstone");
    assert!(receipt.created);

    // A terminal failure must never be flipped back to Accepted.
    let failed = OperationStatusUpdateInput {
        operation_id: OperationId::new("op-cleanup").unwrap(),
        status: OperationStatus::Failed,
        error_code: Some("NODE_REMOVED".into()),
        error_message: Some("node removed".into()),
        observed_generation: None,
        updated_by: None,
        updated_unix_ms: 2000,
    };
    assert!(op_repo.complete_if_active(&failed).await.unwrap());
    assert!(!op_repo
        .accept_if_pending(&failed.operation_id, 3000)
        .await
        .unwrap());
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-cleanup'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Failed");
    assert!(!op_repo.complete_if_active(&failed).await.unwrap());

    // A control-plane cleanup supersedes exactly the NODE_REMOVED outcome:
    // removal already confirmed the guest stopped, so a retained stop/delete
    // must still be able to reach a truthful terminal state.
    assert!(op_repo
        .complete_cleanup_succeeded(&failed.operation_id, None, 4000)
        .await
        .unwrap());
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-cleanup'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Succeeded");
    assert_eq!(code, None);
    // Every other terminal state stays immutable: the same supersede must not
    // resurrect a failed operation after it already succeeded.
    assert!(!op_repo
        .complete_cleanup_succeeded(&failed.operation_id, None, 5000)
        .await
        .unwrap());

    // A cleanup whose intent write failed is retryable: a later successful
    // attempt may supersede exactly that recorded cause.
    sqlx::query(
        "UPDATE operations SET status = 'Failed', error_code = 'INTENT_PERSISTENCE_FAILED' \
         WHERE operation_id = 'op-cleanup'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(op_repo
        .complete_cleanup_succeeded(&failed.operation_id, None, 6000)
        .await
        .unwrap());
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-cleanup'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Succeeded");
}

#[tokio::test]
async fn complete_node_control_succeeded_is_truthful_and_retry_safe() {
    use chv_controlplane_types::domain::OperationId;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());

    // Active rows and legacy retryable failures reach Succeeded; every other
    // terminal outcome (in particular Failed/NODE_REMOVED) stays immutable.
    let cases: [(&str, &str, Option<&str>, bool); 13] = [
        ("op-node-pending", "Pending", None, true),
        ("op-node-accepted", "Accepted", None, true),
        ("op-node-running", "Running", None, true),
        ("op-node-retry", "RetryPending", None, true),
        (
            "op-node-dispatch-failed",
            "Failed",
            Some("DISPATCH_FAILED"),
            true,
        ),
        (
            "op-node-intent-failed",
            "Failed",
            Some("INTENT_PERSISTENCE_FAILED"),
            true,
        ),
        (
            "op-node-drain-blocked",
            "Failed",
            Some("DRAIN_BLOCKED"),
            true,
        ),
        ("op-node-failed-no-code", "Failed", None, true),
        ("op-node-removed", "Failed", Some("NODE_REMOVED"), false),
        (
            "op-node-rejected",
            "Rejected",
            Some("AGENT_REJECTED"),
            false,
        ),
        ("op-node-cancelled", "Cancelled", None, false),
        ("op-node-stale", "Stale", None, false),
        ("op-node-conflict", "Conflict", Some("CONFLICT"), false),
    ];

    for (index, (id, status, code, _)) in cases.iter().enumerate() {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, error_code, error_message, completed_at) \
             VALUES (?, ?, 'node', 'node-complete', 'PauseNodeScheduling', ?, ?, ?, \
                     CASE WHEN ? IN ('Pending', 'Accepted', 'Running', 'RetryPending') \
                          THEN NULL ELSE '2026-01-01T00:00:00Z' END)",
        )
        .bind(id)
        .bind(format!("node-control-complete-{index}"))
        .bind(status)
        .bind(code)
        .bind(code.map(|_| "legacy failure detail"))
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    for (id, status, code, completes) in cases {
        let operation_id = OperationId::new(id).unwrap();
        let completed = repo
            .complete_node_control_succeeded(&operation_id, Some("cp-complete"), 10_000)
            .await
            .unwrap();
        assert_eq!(completed, completes, "{id}: completion predicate");

        let (new_status, new_code, new_message, completed_at, updated_by): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, error_code, error_message, completed_at, updated_by \
             FROM operations WHERE operation_id = ?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();

        if completes {
            assert_eq!(new_status, "Succeeded", "{id}: status");
            assert_eq!(new_code, None, "{id}: error_code cleared");
            assert_eq!(new_message, None, "{id}: error_message cleared");
            assert_eq!(
                completed_at.as_deref(),
                Some("1970-01-01T00:00:10Z"),
                "{id}: completed_at stamped"
            );
            assert_eq!(updated_by.as_deref(), Some("cp-complete"), "{id}: updater");
        } else {
            assert_eq!(new_status, *status, "{id}: terminal status unchanged");
            assert_eq!(new_code.as_deref(), code, "{id}: error_code unchanged");
            assert_eq!(
                new_message.as_deref(),
                code.map(|_| "legacy failure detail"),
                "{id}: error_message unchanged"
            );
            assert_eq!(
                completed_at.as_deref(),
                Some("2026-01-01T00:00:00Z"),
                "{id}: completed_at unchanged"
            );
        }

        // Re-running completion is always a no-op: Succeeded is immutable and
        // ineligible terminal states remain untouched.
        assert!(
            !repo
                .complete_node_control_succeeded(&operation_id, Some("cp-complete"), 20_000)
                .await
                .unwrap(),
            "{id}: second completion must not rewrite the row"
        );
    }
}

#[tokio::test]
async fn latest_completable_node_control_operation_skips_strict_terminal_states() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());

    let rows: [(&str, &str, &str, &str, Option<&str>); 9] = [
        (
            "op-drain-succeeded",
            "2026-01-01T00:00:01Z",
            "DrainNode",
            "Succeeded",
            None,
        ),
        (
            "op-drain-dispatch-failed",
            "2026-01-01T00:00:02Z",
            "DrainNode",
            "Failed",
            Some("DISPATCH_FAILED"),
        ),
        (
            "op-drain-removed-latest",
            "2026-01-01T00:00:09Z",
            "DrainNode",
            "Failed",
            Some("NODE_REMOVED"),
        ),
        (
            "op-drain-rejected",
            "2026-01-01T00:00:08Z",
            "DrainNode",
            "Rejected",
            Some("AGENT_REJECTED"),
        ),
        (
            "op-maint-succeeded",
            "2026-01-01T00:00:10Z",
            "EnterMaintenance",
            "Succeeded",
            None,
        ),
        (
            "op-other-node",
            "2026-01-01T00:00:11Z",
            "DrainNode",
            "Succeeded",
            None,
        ),
        (
            "op-node-y-removed",
            "2026-01-01T00:00:12Z",
            "DrainNode",
            "Failed",
            Some("NODE_REMOVED"),
        ),
        (
            "op-node-z-pending",
            "2026-01-01T00:00:13Z",
            "DrainNode",
            "Pending",
            None,
        ),
        (
            "op-node-z-removed-newer",
            "2026-01-01T00:00:14Z",
            "DrainNode",
            "Failed",
            Some("NODE_REMOVED"),
        ),
    ];
    for (id, ts, operation_type, status, code) in rows {
        let resource_id = if id == "op-other-node" {
            "node-other"
        } else if id.starts_with("op-node-y") {
            "node-y"
        } else if id.starts_with("op-node-z") {
            "node-z"
        } else {
            "node-x"
        };
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, error_code, requested_at, created_at, updated_at) \
             VALUES (?, ?, 'node', ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(format!("latest-{id}"))
        .bind(resource_id)
        .bind(operation_type)
        .bind(status)
        .bind(code)
        .bind(ts)
        .bind(ts)
        .bind(ts)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Newest eligible row wins; newer Failed/NODE_REMOVED and Rejected rows
    // are not completable and must be skipped.
    assert_eq!(
        repo.latest_completable_control_plane_operation_id("DrainNode", "node", "node-x")
            .await
            .unwrap()
            .as_deref(),
        Some("op-drain-dispatch-failed")
    );
    // Operation type and resource scope are respected.
    assert_eq!(
        repo.latest_completable_control_plane_operation_id("EnterMaintenance", "node", "node-x")
            .await
            .unwrap()
            .as_deref(),
        Some("op-maint-succeeded")
    );
    assert_eq!(
        repo.latest_completable_control_plane_operation_id("DrainNode", "node", "node-other")
            .await
            .unwrap()
            .as_deref(),
        Some("op-other-node")
    );
    // Only a strict terminal outcome exists -> no completable row.
    assert_eq!(
        repo.latest_completable_control_plane_operation_id("DrainNode", "node", "node-y")
            .await
            .unwrap(),
        None
    );
    // Active beats an older strict terminal; a newer NODE_REMOVED is skipped.
    assert_eq!(
        repo.latest_completable_control_plane_operation_id("DrainNode", "node", "node-z")
            .await
            .unwrap()
            .as_deref(),
        Some("op-node-z-pending")
    );
}

#[tokio::test]
async fn fail_node_control_retryable_is_guarded_and_retry_safe() {
    use chv_controlplane_types::domain::OperationId;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());

    let cases: [(&str, &str, Option<&str>, bool); 7] = [
        ("op-fail-pending", "Pending", None, true),
        ("op-fail-accepted", "Accepted", None, true),
        ("op-fail-dispatch", "Failed", Some("DISPATCH_FAILED"), true),
        (
            "op-fail-persistence",
            "Failed",
            Some("INTENT_PERSISTENCE_FAILED"),
            true,
        ),
        ("op-fail-succeeded", "Succeeded", None, false),
        (
            "op-fail-rejected",
            "Rejected",
            Some("AGENT_REJECTED"),
            false,
        ),
        ("op-fail-removed", "Failed", Some("NODE_REMOVED"), false),
    ];
    for (id, status, code, _) in cases {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, error_code, error_message, requested_by, completed_at, \
              requested_at, created_at, updated_at) \
             VALUES (?, ?, 'node', 'node-fail', 'DrainNode', ?, ?, \
                     CASE WHEN ? IS NULL THEN NULL ELSE 'original failure' END, \
                     'legacy', \
                     CASE WHEN ? IN ('Pending', 'Accepted') THEN NULL \
                          ELSE '2026-01-01T00:00:00Z' END, \
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                     '2026-01-01T00:00:00Z')",
        )
        .bind(id)
        .bind(id)
        .bind(status)
        .bind(code)
        .bind(code)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    for (id, _, _, expected_changed) in cases {
        let changed = repo
            .fail_node_control_retryable(
                &OperationId::new(id).unwrap(),
                "DRAIN_BLOCKED",
                "stop journal failed",
                Some("operator"),
                2_000,
            )
            .await
            .unwrap();
        assert_eq!(changed, expected_changed, "{id}: transition guard");
        let (status, error_code, error_message, completed_at, updated_by): (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT status, error_code, error_message, completed_at, updated_by \
             FROM operations WHERE operation_id = ?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        if expected_changed {
            assert_eq!(status, "Failed", "{id}: failed status");
            assert_eq!(
                error_code.as_deref(),
                Some("DRAIN_BLOCKED"),
                "{id}: requested failure code"
            );
            assert_eq!(
                error_message.as_deref(),
                Some("stop journal failed"),
                "{id}: requested failure message"
            );
            assert!(completed_at.is_some(), "{id}: completed_at stamped");
            assert_eq!(updated_by.as_deref(), Some("operator"));
        } else {
            assert_ne!(
                error_code.as_deref(),
                Some("DRAIN_BLOCKED"),
                "{id}: strict terminal outcome must stay immutable"
            );
            assert_ne!(
                error_message.as_deref(),
                Some("stop journal failed"),
                "{id}: strict terminal message must stay immutable"
            );
        }
    }
}

#[tokio::test]
async fn fail_node_control_operations_fenced_prefers_node_removed_over_drain_blocked() {
    use chv_controlplane_types::domain::OperationId;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name, removed_at, membership_state) \
         VALUES ('node-fenced', 'host', 'host', '2026-03-01T00:00:00Z', 'removed')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let insert = |id: &str, status: &str, code: Option<&str>| {
        let pool = pool.clone();
        let id = id.to_string();
        let status = status.to_string();
        let code = code.map(str::to_string);
        async move {
            sqlx::query(
                "INSERT INTO operations \
                 (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
                  status, error_code, error_message, completed_at) \
                 VALUES (?, ?, 'node', 'node-fenced', 'DrainNode', ?, ?, \
                         CASE WHEN ? IS NULL THEN NULL ELSE 'legacy failure' END, \
                         CASE WHEN ? IN ('Pending', 'Accepted') THEN NULL \
                              ELSE '2026-01-01T00:00:00Z' END)",
            )
            .bind(&id)
            .bind(&id)
            .bind(&status)
            .bind(&code)
            .bind(&code)
            .bind(&status)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    insert("op-fenced-pending", "Pending", None).await;
    insert("op-fenced-legacy", "Failed", Some("DISPATCH_FAILED")).await;
    insert("op-fenced-direct", "Failed", Some("DISPATCH_FAILED")).await;
    insert("op-fenced-succeeded", "Succeeded", None).await;
    insert("op-fenced-removed", "Failed", Some("NODE_REMOVED")).await;

    // A direct legacy-row failure write is refused once the node is
    // tombstoned; the fenced reconciliation then terminalizes it NODE_REMOVED.
    assert!(
        !repo
            .fail_node_control_retryable(
                &OperationId::new("op-fenced-direct").unwrap(),
                "DRAIN_BLOCKED",
                "stop journal failed",
                None,
                2_000,
            )
            .await
            .unwrap(),
        "tombstoned legacy Failed row must not be rewritten to DRAIN_BLOCKED"
    );

    let outcome = repo
        .fail_node_control_operations_fenced(
            "DrainNode",
            "node-fenced",
            "DRAIN_BLOCKED",
            "stop journal failed",
            None,
            2_000,
        )
        .await
        .unwrap();
    assert!(outcome.node_removed);
    assert!(
        outcome.failed_operation_ids.is_empty(),
        "removal wins without listing any DRAIN_BLOCKED transition"
    );

    for id in ["op-fenced-pending", "op-fenced-legacy", "op-fenced-direct"] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Failed", "{id}");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"), "{id}");
    }
    for (id, expected_status, expected_code) in [
        ("op-fenced-succeeded", "Succeeded", None),
        ("op-fenced-removed", "Failed", Some("NODE_REMOVED")),
    ] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, expected_status, "{id}: strict terminal immutable");
        assert_eq!(
            code.as_deref(),
            expected_code,
            "{id}: strict terminal immutable"
        );
    }
}

#[tokio::test]
async fn tombstone_node_terminalizes_legacy_node_control_failed_row_node_removed() {
    use chv_controlplane_types::domain::{OperationId, OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-legacy-rm', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new("op-rm-legacy").unwrap(),
            idempotency_key: "remove:node-legacy-rm".into(),
            resource_kind: ResourceKind::Node,
            resource_id: Some(ResourceId::new("node-legacy-rm").unwrap()),
            operation_type: "RemoveNode".into(),
            status: OperationStatus::Pending,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1_000,
        })
        .await
        .unwrap();
    for (id, status, code) in [
        ("op-legacy-drain-failed", "Failed", Some("DISPATCH_FAILED")),
        ("op-legacy-drain-pending", "Pending", None),
        ("op-legacy-drain-succeeded", "Succeeded", None),
    ] {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, error_code, error_message, completed_at) \
             VALUES (?, ?, 'node', 'node-legacy-rm', 'DrainNode', ?, ?, 'legacy', \
                     CASE WHEN ? IN ('Pending', 'Accepted') THEN NULL \
                          ELSE '2026-01-01T00:00:00Z' END)",
        )
        .bind(id)
        .bind(id)
        .bind(status)
        .bind(code)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-legacy-rm").unwrap(),
                operation_id: "op-rm-legacy".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2_000,
            },
            None,
        )
        .await
        .unwrap();

    for id in ["op-legacy-drain-failed", "op-legacy-drain-pending"] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Failed", "{id}");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"), "{id}");
    }
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-legacy-drain-succeeded'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Succeeded");
    assert_eq!(code, None);
}

#[tokio::test]
async fn create_or_reuse_auto_node_control_reuses_retryable_and_skips_strict_terminal() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-reuse', 'node-reuse', 'node-reuse')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_by, requested_at, created_at, updated_at) \
         VALUES ('op-reuse-pending', 'legacy:pending', 'node', 'node-reuse', 'DrainNode', \
                 'Pending', NULL, 'legacy', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let input = |operation_id: &str| AutoOperationCreateInput {
        operation_id: OperationId::new(operation_id).unwrap(),
        resource_kind: ResourceKind::Node,
        resource_id: Some(ResourceId::new("node-reuse").unwrap()),
        operation_type: "DrainNode".into(),
        status: OperationStatus::Pending,
        requested_by: Some("bff".into()),
        updated_by: None,
        observed_generation: None,
        correlation_id: None,
        requested_unix_ms: 1_000,
    };
    let key = || {
        AutoOperationKey::PerGeneration(Box::new(|generation| {
            format!("drain-reuse:{}", generation)
        }))
    };

    let (reused, generation) = repo
        .create_or_reuse_auto_node_control_operation(&input("op-reuse-new-1"), key(), "node-reuse")
        .await
        .unwrap();
    assert!(!reused.created);
    assert_eq!(reused.operation_id.as_str(), "op-reuse-pending");
    assert_eq!(reused.status, OperationStatus::Pending);
    let recorded: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM operations WHERE operation_id = 'op-reuse-pending'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded,
        Some(i64::try_from(generation.get()).unwrap()),
        "reusing a legacy row reserves and records one generation"
    );
    let recorded_key: String = sqlx::query_scalar(
        "SELECT idempotency_key FROM operations WHERE operation_id = 'op-reuse-pending'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded_key, "legacy:pending",
        "reuse keeps the legacy key resolvable"
    );
    let sequence_after_first = sequence_value(&pool).await;

    // The next fresh auto retry reuses the same row and recorded generation
    // without burning another sequence number while that recorded generation
    // is still newer than the node's durable desired-state generation.
    let (again, again_generation) = repo
        .create_or_reuse_auto_node_control_operation(&input("op-reuse-new-2"), key(), "node-reuse")
        .await
        .unwrap();
    assert!(!again.created);
    assert_eq!(again.operation_id.as_str(), "op-reuse-pending");
    assert_eq!(again_generation.get(), generation.get());
    assert_eq!(sequence_value(&pool).await, sequence_after_first);

    // Once the node's durable desired-state generation has advanced to (or
    // past) the recorded operation generation, reuse must allocate a strictly
    // newer generation and update the reused row atomically instead of
    // regressing `node_desired_state.desired_generation`.
    let current_node_generation = i64::try_from(generation.get()).unwrap() + 10;
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ('node-reuse', ?, 'TenantReady', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', false)",
    )
    .bind(current_node_generation)
    .execute(&pool)
    .await
    .unwrap();
    let (monotonic, monotonic_generation) = repo
        .create_or_reuse_auto_node_control_operation(&input("op-reuse-new-3"), key(), "node-reuse")
        .await
        .unwrap();
    assert!(!monotonic.created);
    assert_eq!(monotonic.operation_id.as_str(), "op-reuse-pending");
    assert!(
        monotonic_generation.get() > u64::try_from(current_node_generation).unwrap(),
        "reusing a stale or non-newer recorded generation must mint above the node's current generation"
    );
    assert!(monotonic_generation.get() > generation.get());
    let recorded_after_monotonic: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM operations WHERE operation_id = 'op-reuse-pending'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded_after_monotonic,
        Some(i64::try_from(monotonic_generation.get()).unwrap()),
        "the reused row must record the fresh monotonic generation atomically"
    );
    assert_eq!(
        sequence_value(&pool).await,
        i64::try_from(monotonic_generation.get()).unwrap(),
        "the fresh generation must advance the durable sequence"
    );
    let last_generation = monotonic_generation;

    // A completed row is strict terminal: the next request mints a fresh row.
    assert!(repo
        .complete_node_control_succeeded(&reused.operation_id, None, 2_000)
        .await
        .unwrap());
    let (fresh, fresh_generation) = repo
        .create_or_reuse_auto_node_control_operation(&input("op-reuse-fresh"), key(), "node-reuse")
        .await
        .unwrap();
    assert!(fresh.created);
    assert_eq!(fresh.operation_id.as_str(), "op-reuse-fresh");
    assert!(fresh_generation.get() > last_generation.get());

    // Failed/NODE_REMOVED is strict terminal too, even when it is the newest
    // row; a fresh request still creates a new operation instead of reusing it.
    sqlx::query(
        "UPDATE operations \
         SET status = 'Failed', error_code = 'NODE_REMOVED', error_message = 'removed' \
         WHERE operation_id = 'op-reuse-fresh'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (after_removed, after_removed_generation) = repo
        .create_or_reuse_auto_node_control_operation(
            &input("op-reuse-after-removed"),
            key(),
            "node-reuse",
        )
        .await
        .unwrap();
    assert!(after_removed.created);
    assert_eq!(
        after_removed.operation_id.as_str(),
        "op-reuse-after-removed"
    );
    assert!(after_removed_generation.get() > fresh_generation.get());
}

#[tokio::test]
async fn create_or_reuse_auto_node_control_reactivates_failed_row_and_refuses_removed_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    let insert_node = || {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) \
             VALUES ('node-reuse-failed', 'node-reuse-failed', 'node-reuse-failed')",
        )
        .execute(&pool)
    };

    insert_node().await.unwrap();
    // The node's durable desired generation is ahead of the legacy row's
    // recorded generation, so reuse must both reactivate the row and refresh
    // its generation to avoid regressing the node's fencing value.
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ('node-reuse-failed', 5, 'TenantReady', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', false)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, error_code, error_message, desired_generation, requested_by, \
          completed_at, requested_at, created_at, updated_at) \
         VALUES ('op-reuse-failed', 'legacy:failed', 'node', 'node-reuse-failed', 'DrainNode', \
                 'Failed', 'DISPATCH_FAILED', 'legacy failure', 1, 'legacy', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let input = |operation_id: &str| AutoOperationCreateInput {
        operation_id: OperationId::new(operation_id).unwrap(),
        resource_kind: ResourceKind::Node,
        resource_id: Some(ResourceId::new("node-reuse-failed").unwrap()),
        operation_type: "DrainNode".into(),
        status: OperationStatus::Pending,
        requested_by: Some("bff".into()),
        updated_by: None,
        observed_generation: None,
        correlation_id: None,
        requested_unix_ms: 1_000,
    };
    let key = || {
        AutoOperationKey::PerGeneration(Box::new(|generation| {
            format!("drain-reuse-failed:{}", generation)
        }))
    };

    let (reused, generation) = repo
        .create_or_reuse_auto_node_control_operation(
            &input("op-reuse-failed-new-1"),
            key(),
            "node-reuse-failed",
        )
        .await
        .unwrap();
    assert!(!reused.created);
    assert_eq!(reused.operation_id.as_str(), "op-reuse-failed");
    assert_eq!(
        reused.status,
        OperationStatus::Pending,
        "the reused legacy Failed row must become active Pending"
    );
    let (status, error_code, error_message, completed_at, desired_generation): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT status, error_code, error_message, completed_at, desired_generation \
         FROM operations WHERE operation_id = 'op-reuse-failed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Pending");
    assert_eq!(error_code, None);
    assert_eq!(error_message, None);
    assert_eq!(completed_at, None);
    assert!(
        generation.get() > 5,
        "reactivating a legacy Failed row must allocate above the node's durable generation"
    );
    assert_eq!(
        desired_generation,
        Some(i64::try_from(generation.get()).unwrap()),
        "a recorded generation older than the durable node generation is refreshed"
    );

    // Once the node is tombstoned, the reuse transaction must refuse before
    // touching the legacy row (it stays Failed/Pending as-is, never
    // reactivated or rewritten after removal).
    sqlx::query(
        "UPDATE operations SET status = 'Failed', error_code = 'DISPATCH_FAILED', \
                error_message = 'legacy failure', completed_at = '2026-01-01T00:00:00Z' \
         WHERE operation_id = 'op-reuse-failed'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE nodes SET removed_at = '2026-03-01T00:00:00Z' \
         WHERE node_id = 'node-reuse-failed'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let error = repo
        .create_or_reuse_auto_node_control_operation(
            &input("op-reuse-failed-new-2"),
            key(),
            "node-reuse-failed",
        )
        .await
        .expect_err("a removed node must not reuse or reactivate a legacy row");
    assert!(matches!(error, StoreError::NotFound { entity: "node", .. }));
    let (status, error_code, completed_at): (String, Option<String>, Option<String>) =
        sqlx::query_as(
            "SELECT status, error_code, completed_at FROM operations \
             WHERE operation_id = 'op-reuse-failed'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(error_code.as_deref(), Some("DISPATCH_FAILED"));
    assert_eq!(completed_at.as_deref(), Some("2026-01-01T00:00:00Z"));
}

#[tokio::test]
async fn fixed_key_replay_of_stale_succeeded_row_refreshes_generation_without_rewriting_status() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = OperationRepository::new(pool.clone());
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-stale-replay', 'node-stale-replay', 'node-stale-replay')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ('node-stale-replay', 5, 'TenantReady', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', false)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_by, completed_at, requested_at, created_at, updated_at) \
         VALUES ('op-stale-succeeded', 'request:stale-replay', 'node', 'node-stale-replay', \
                 'DrainNode', 'Succeeded', 1, 'legacy', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let input = AutoOperationCreateInput {
        operation_id: OperationId::new("op-stale-replay-new").unwrap(),
        resource_kind: ResourceKind::Node,
        resource_id: Some(ResourceId::new("node-stale-replay").unwrap()),
        operation_type: "DrainNode".into(),
        status: OperationStatus::Pending,
        requested_by: Some("bff".into()),
        updated_by: None,
        observed_generation: None,
        correlation_id: None,
        requested_unix_ms: 1_000,
    };
    let key = || AutoOperationKey::Fixed("request:stale-replay".into());

    let (replayed, generation) = repo
        .create_or_reuse_auto_node_control_operation(&input, key(), "node-stale-replay")
        .await
        .unwrap();
    assert!(!replayed.created);
    assert_eq!(replayed.operation_id.as_str(), "op-stale-succeeded");
    assert_eq!(replayed.status, OperationStatus::Succeeded);
    assert!(
        generation.get() > 5,
        "a strict terminal fixed-key replay must refresh a generation behind the node"
    );
    let (status, recorded_generation, recorded_key, completed_at): (
        String,
        Option<i64>,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT status, desired_generation, idempotency_key, completed_at \
         FROM operations WHERE operation_id = 'op-stale-succeeded'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Succeeded");
    assert_eq!(
        recorded_generation,
        Some(i64::try_from(generation.get()).unwrap())
    );
    assert_eq!(recorded_key, "request:stale-replay");
    assert_eq!(completed_at.as_deref(), Some("2026-01-01T00:00:00Z"));
    let sequence_after_refresh = sequence_value(&pool).await;
    let (node_generation,): (i64,) =
        sqlx::query_as("SELECT desired_generation FROM node_desired_state WHERE node_id = ?")
            .bind("node-stale-replay")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(node_generation, 5);

    // An idempotent replay now sees a recorded generation ahead of the node
    // and must neither allocate again nor rewrite the strict terminal row.
    let (again, again_generation) = repo
        .create_or_reuse_auto_node_control_operation(&input, key(), "node-stale-replay")
        .await
        .unwrap();
    assert_eq!(again.operation_id.as_str(), "op-stale-succeeded");
    assert_eq!(again_generation.get(), generation.get());
    assert_eq!(sequence_value(&pool).await, sequence_after_refresh);
}

#[tokio::test]
async fn node_desired_state_patches_refuse_lowering_generation_and_removed_nodes() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = NodeRepository::new(pool.clone());
    let node_id = NodeId::new("node-patch-guard").unwrap();
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES ($1, 'host', 'host')")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state \
         (node_id, desired_generation, desired_state, requested_at, updated_at, scheduling_paused) \
         VALUES ($1, 5, 'TenantReady', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', false)",
    )
    .bind(node_id.as_str())
    .execute(&pool)
    .await
    .unwrap();

    let state_patch = |generation| NodeStatePatchInput {
        node_id: node_id.clone(),
        desired_state: NodeState::Maintenance,
        desired_generation: Generation::new(generation),
        requested_by: Some("test".into()),
        updated_by: None,
        state_reason: Some("upgrade".into()),
        requested_unix_ms: 2_000,
    };
    let scheduling_patch = |generation| NodeSchedulingPatchInput {
        node_id: node_id.clone(),
        desired_generation: Generation::new(generation),
        scheduling_paused: true,
        requested_by: Some("test".into()),
        updated_by: None,
        requested_unix_ms: 2_000,
    };
    let drain_patch = |generation| NodeDrainIntentInput {
        node_id: node_id.clone(),
        desired_generation: Generation::new(generation),
        allow_workload_stop: Some(true),
        requested_by: Some("test".into()),
        updated_by: None,
        requested_unix_ms: 2_000,
    };

    for result in [
        repo.set_state_preserving_policy(&state_patch(4), None)
            .await,
        repo.set_scheduling_paused(&scheduling_patch(4), None).await,
        repo.set_drain_intent(&drain_patch(4), None).await,
    ] {
        assert!(
            matches!(
                result,
                Err(StoreError::StaleGeneration { entity: "node", .. })
            ),
            "a lower desired_generation patch must be refused as StaleGeneration, got {result:?}"
        );
    }
    let (state, paused, allow_stop, generation): (String, i64, Option<i64>, i64) = sqlx::query_as(
        "SELECT desired_state, scheduling_paused, allow_workload_stop, desired_generation \
             FROM node_desired_state WHERE node_id = ?",
    )
    .bind(node_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "TenantReady");
    assert_eq!(paused, 0);
    assert_eq!(allow_stop, None);
    assert_eq!(generation, 5);

    // Even a newer generation cannot patch a tombstoned node.
    sqlx::query("UPDATE nodes SET removed_at = '2026-03-01T00:00:00Z' WHERE node_id = ?")
        .bind(node_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    for result in [
        repo.set_state_preserving_policy(&state_patch(9), None)
            .await,
        repo.set_scheduling_paused(&scheduling_patch(9), None).await,
        repo.set_drain_intent(&drain_patch(9), None).await,
    ] {
        assert!(
            matches!(result, Err(StoreError::NotFound { entity: "node", .. })),
            "a tombstoned node must refuse a desired-state patch as NotFound, got {result:?}"
        );
    }
    let (state, paused, allow_stop, generation): (String, i64, Option<i64>, i64) = sqlx::query_as(
        "SELECT desired_state, scheduling_paused, allow_workload_stop, desired_generation \
             FROM node_desired_state WHERE node_id = ?",
    )
    .bind(node_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "TenantReady");
    assert_eq!(paused, 0);
    assert_eq!(allow_stop, None);
    assert_eq!(generation, 5);

    // Upsert-shaped patches must also not create a desired-state row for a
    // tombstoned node without an existing row.
    let removed_without_desired = NodeId::new("node-patch-removed-no-row").unwrap();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name, removed_at) \
         VALUES ($1, 'host', 'host', '2026-03-01T00:00:00Z')",
    )
    .bind(removed_without_desired.as_str())
    .execute(&pool)
    .await
    .unwrap();
    let state_without_row = NodeStatePatchInput {
        node_id: removed_without_desired.clone(),
        ..state_patch(9)
    };
    let drain_without_row = NodeDrainIntentInput {
        node_id: removed_without_desired.clone(),
        ..drain_patch(9)
    };
    assert!(repo
        .set_state_preserving_policy(&state_without_row, None)
        .await
        .is_err());
    assert!(repo
        .set_drain_intent(&drain_without_row, None)
        .await
        .is_err());
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_desired_state WHERE node_id = ?")
        .bind(removed_without_desired.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn tombstone_node_without_certificate_serial_skips_revocation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-no-serial', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    op_repo
        .create_or_get(&OperationCreateInput {
            operation_id: chv_controlplane_types::domain::OperationId::new("op-remove-ns").unwrap(),
            idempotency_key: "remove:node-no-serial".into(),
            resource_kind: chv_controlplane_types::domain::ResourceKind::Node,
            resource_id: Some(ResourceId::new("node-no-serial").unwrap()),
            operation_type: "RemoveNode".into(),
            status: chv_controlplane_types::domain::OperationStatus::Pending,
            requested_by: None,
            updated_by: None,
            desired_generation: None,
            observed_generation: None,
            correlation_id: None,
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();

    let repo = NodeRepository::new(pool.clone());
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-no-serial").unwrap(),
                operation_id: "op-remove-ns".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(outcome.revoked_serial.is_none());

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM node_certificate_revocations WHERE node_id = 'node-no-serial'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 0, "a NULL serial has nothing to revoke");
}

#[tokio::test]
async fn tombstone_node_revokes_current_previous_and_issued_history_serials() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes ( \
             node_id, hostname, display_name, certificate_serial, server_certificate_serial, \
             previous_certificate_serial, previous_server_certificate_serial \
         ) VALUES ( \
             'node-lineage', 'host', 'host', 'client-current', 'server-current', \
             'client-previous', 'server-previous' \
         )",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (serial, kind) in [
        ("client-current", "client"),
        ("server-current", "server"),
        ("client-previous", "client"),
        ("server-previous", "server"),
        ("older-client", "client"),
        ("older-server", "server"),
    ] {
        sqlx::query(
            "INSERT INTO node_certificate_issued_serials (node_id, serial, kind, issued_at) \
             VALUES ('node-lineage', ?, ?, '2026-01-01T00:00:00Z')",
        )
        .bind(serial)
        .bind(kind)
        .execute(&pool)
        .await
        .unwrap();
    }

    let repo = NodeRepository::new(pool.clone());
    let outcome = repo
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-lineage").unwrap(),
                operation_id: "op-remove-lineage".into(),
                reason: "decommission".into(),
                removed_by: Some("admin".into()),
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(outcome.revoked_serial.as_deref(), Some("client-current"));

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT certificate_serial, reason FROM node_certificate_revocations \
         WHERE node_id = 'node-lineage'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut revoked: Vec<String> = rows.iter().map(|(serial, _)| serial.clone()).collect();
    revoked.sort();
    assert_eq!(
        revoked,
        vec![
            "client-current",
            "client-previous",
            "older-client",
            "older-server",
            "server-current",
            "server-previous",
        ],
        "removal must deny the whole recorded lineage, not only the active client serial"
    );
    assert!(
        rows.iter()
            .all(|(_, reason)| reason == "node removed: decommission"),
        "every removal revocation must carry the removal reason"
    );
}

#[tokio::test]
async fn node_lifecycle_ages_use_ceiling_for_strict_d_cl3_boundaries() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-age', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_desired_state (node_id, desired_generation, desired_state) \
         VALUES ('node-age', 1, 'TenantReady')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // 15.4 s and 45.4 s are strictly past the 15 s / 45 s bounds. Rounding
    // would report 15/45 and wrongly call the evidence fresh; ceiling must
    // report 16/46.
    sqlx::query(
        "INSERT INTO node_observed_state \
         (node_id, observed_generation, observed_state, last_seen_at) \
         VALUES ('node-age', 1, 'TenantReady', \
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-15.4 seconds'))",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
         VALUES ('node-age', 'x86_64', 4, 8589934592, \
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-45.4 seconds'))",
    )
    .execute(&pool)
    .await
    .unwrap();

    let repo = NodeRepository::new(pool);
    let row = repo
        .get_node_lifecycle(&NodeId::new("node-age").unwrap())
        .await
        .unwrap();
    assert_eq!(
        row.heartbeat_age_seconds,
        Some(16),
        "15.4 s must not round down onto the strict 15 s boundary"
    );
    assert_eq!(
        row.inventory_age_seconds,
        Some(46),
        "45.4 s must not round down onto the strict 45 s boundary"
    );
    assert!(!row.scheduling_paused);
}

#[tokio::test]
async fn list_node_workloads_reports_desired_and_observed_placements() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-w', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) VALUES ('node-elsewhere', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-desired', 'node-w', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id, desired_power_state) \
         VALUES ('vm-desired', 1, 'node-w', 'Running')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Observed on node-w but last desired elsewhere.
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-observed', 'node-w', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-observed', 1, 'node-elsewhere')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status, node_id) \
         VALUES ('vm-observed', 1, 'Running', 'node-w')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Neither desired nor observed here.
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-other', 'node-elsewhere', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Desired target moved elsewhere, but `vms.node_id` still records this
    // host and no observation exists yet: removal must fail closed and treat
    // the VM as a workload of this node.
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-historical', 'node-w', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-historical', 1, 'node-elsewhere')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let repo = NodeRepository::new(pool);
    let workloads = repo
        .list_node_workloads(&NodeId::new("node-w").unwrap())
        .await
        .unwrap();
    let ids: Vec<&str> = workloads.iter().map(|w| w.vm_id.as_str()).collect();
    assert_eq!(ids, vec!["vm-desired", "vm-historical", "vm-observed"]);
    let desired = &workloads[0];
    assert_eq!(desired.node_id, "node-w");
    assert_eq!(desired.desired_power_state.as_deref(), Some("Running"));
}

// ---------------------------------------------------------------------------
// cluster-1.0 E01.1: learned node transport endpoints and the generation fence
// ---------------------------------------------------------------------------

fn node_transport_upsert_input(
    node_id: &NodeId,
    transport: Option<NodeTransport>,
    address: Option<&str>,
    port: Option<u16>,
    advertise_addr: Option<&str>,
) -> NodeUpsertInput {
    NodeUpsertInput {
        node_id: node_id.clone(),
        hostname: "node-host".into(),
        display_name: node_id.to_string(),
        certificate_serial: None,
        server_certificate_serial: None,
        agent_version: None,
        control_plane_version: None,
        agent_transport: transport,
        agent_grpc_address: address.map(str::to_string),
        agent_grpc_port: port,
        agent_advertise_addr: advertise_addr.map(str::to_string),
        enrolled_unix_ms: 1_000,
        last_seen_unix_ms: 1_000,
    }
}

fn node_transport_inventory_input(
    node_id: &NodeId,
    cpu_count: i32,
    transport: Option<NodeTransport>,
    address: Option<&str>,
    port: Option<u16>,
    advertise_addr: Option<&str>,
) -> NodeInventoryInput {
    NodeInventoryInput {
        node_id: node_id.clone(),
        architecture: "x86_64".into(),
        kernel_version: None,
        os_release: None,
        cpu_count,
        memory_bytes: 8 * 1024 * 1024 * 1024,
        disk_bytes: None,
        cloud_hypervisor_version: None,
        chv_agent_version: None,
        chv_stord_version: None,
        chv_nwd_version: None,
        host_bundle_version: None,
        inventory_status: Some("test".into()),
        storage_classes: None,
        network_capabilities: None,
        labels: None,
        hypervisor_capabilities: None,
        authority_mode: None,
        legacy_copy_replay_v1: false,
        agent_transport: transport,
        agent_grpc_address: address.map(str::to_string),
        agent_grpc_port: port,
        agent_advertise_addr: advertise_addr.map(str::to_string),
        reported_unix_ms: 2_000,
    }
}

#[tokio::test]
async fn node_transport_defaults_to_unix_and_generation_one() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-default").unwrap();

    repo.upsert_node(&node_transport_upsert_input(
        &node_id, None, None, None, None,
    ))
    .await
    .unwrap();

    let record = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "unix");
    assert_eq!(record.agent_grpc_address, None);
    assert_eq!(record.agent_grpc_port, None);
    assert_eq!(record.agent_advertise_addr, None);
    assert_eq!(record.agent_endpoint_generation, 1);
    assert_eq!(record.resolved_transport().unwrap(), NodeTransport::Unix);
}

#[tokio::test]
async fn first_tcp_advertisement_persists_endpoint_without_bumping_generation() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-first-tcp").unwrap();

    repo.upsert_node(&node_transport_upsert_input(
        &node_id,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
        Some("192.168.10.20"),
    ))
    .await
    .unwrap();

    let record = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "tcp");
    assert_eq!(record.agent_grpc_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(record.agent_grpc_port, Some(9443));
    assert_eq!(
        record.agent_advertise_addr.as_deref(),
        Some("192.168.10.20")
    );
    assert_eq!(record.agent_endpoint_generation, 1);
    assert_eq!(record.resolved_transport().unwrap(), NodeTransport::Tcp);
}

#[tokio::test]
async fn changing_only_the_port_bumps_generation_by_exactly_one() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-port-change").unwrap();

    repo.upsert_node(&node_transport_upsert_input(
        &node_id,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
        Some("192.168.10.20"),
    ))
    .await
    .unwrap();

    repo.upsert_inventory(&node_transport_inventory_input(
        &node_id,
        8,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9444),
        Some("192.168.10.20"),
    ))
    .await
    .unwrap();

    let record = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_grpc_port, Some(9444));
    assert_eq!(record.agent_endpoint_generation, 2);

    // A further unrelated field change must not advance it again.
    repo.upsert_inventory(&node_transport_inventory_input(
        &node_id, 16, None, None, None, None,
    ))
    .await
    .unwrap();
    assert_eq!(
        repo.get_node_transport(&node_id)
            .await
            .unwrap()
            .agent_endpoint_generation,
        2
    );
}

#[tokio::test]
async fn inventory_persists_legacy_copy_replay_capability() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-legacy-replay").unwrap();
    repo.upsert_node(&node_transport_upsert_input(
        &node_id, None, None, None, None,
    ))
    .await
    .unwrap();

    // No inventory row yet: the capability is off (absent field == false).
    assert!(
        !repo.get_legacy_copy_replay_v1(&node_id).await.unwrap(),
        "a node that never reported must not be trusted to replay"
    );

    // A post-#959 agent advertises true; the upsert persists it.
    let mut reported = node_transport_inventory_input(&node_id, 8, None, None, None, None);
    reported.legacy_copy_replay_v1 = true;
    repo.upsert_inventory(&reported).await.unwrap();
    assert!(repo.get_legacy_copy_replay_v1(&node_id).await.unwrap());

    // An old agent (wire field absent -> false) must withdraw the claim so a
    // downgrade cannot inherit a stale capability.
    let withdrawn = node_transport_inventory_input(&node_id, 8, None, None, None, None);
    assert!(!withdrawn.legacy_copy_replay_v1);
    repo.upsert_inventory(&withdrawn).await.unwrap();
    assert!(
        !repo.get_legacy_copy_replay_v1(&node_id).await.unwrap(),
        "an absent capability report must overwrite a previous true"
    );
}

#[tokio::test]
async fn re_reporting_the_same_endpoint_does_not_bump_generation() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-idempotent").unwrap();

    let input = node_transport_inventory_input(
        &node_id,
        8,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
        Some("192.168.10.20"),
    );
    repo.upsert_node(&node_transport_upsert_input(
        &node_id, None, None, None, None,
    ))
    .await
    .unwrap();
    repo.upsert_inventory(&input).await.unwrap();
    let after_first = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(after_first.agent_endpoint_generation, 2);

    repo.upsert_inventory(&input).await.unwrap();
    let after_re_report = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(
        after_re_report.agent_endpoint_generation, after_first.agent_endpoint_generation,
        "re-reporting the identical dial triple must not advance the generation"
    );
    assert_eq!(after_re_report.agent_grpc_port, Some(9443));
}

#[tokio::test]
async fn re_enrollment_bumps_endpoint_generation() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-reenroll").unwrap();

    let input = node_transport_upsert_input(
        &node_id,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
        Some("192.168.10.20"),
    );
    repo.upsert_node(&input).await.unwrap();
    assert_eq!(
        repo.get_node_transport(&node_id)
            .await
            .unwrap()
            .agent_endpoint_generation,
        1
    );

    repo.upsert_node(&input).await.unwrap();
    assert_eq!(
        repo.get_node_transport(&node_id)
            .await
            .unwrap()
            .agent_endpoint_generation,
        2,
        "re-enrollment must fence pooled clients even with an unchanged endpoint"
    );
}

#[tokio::test]
async fn unix_node_generation_unchanged_by_unrelated_inventory_updates() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-unix").unwrap();

    repo.upsert_node(&node_transport_upsert_input(
        &node_id, None, None, None, None,
    ))
    .await
    .unwrap();

    repo.upsert_inventory(&node_transport_inventory_input(
        &node_id, 32, None, None, None, None,
    ))
    .await
    .unwrap();

    let record = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(record.agent_transport, "unix");
    assert_eq!(record.agent_endpoint_generation, 1);
    assert_eq!(record.resolved_transport().unwrap(), NodeTransport::Unix);
    assert_eq!(record.agent_grpc_address, None);
    assert_eq!(record.agent_grpc_port, None);
}

#[tokio::test]
async fn changing_only_the_advertise_addr_bumps_generation_by_exactly_one() {
    let repo = NodeRepository::new(TestDb::new().await.pool.clone());
    let node_id = NodeId::new("node-transport-advertise-change").unwrap();

    repo.upsert_node(&node_transport_upsert_input(
        &node_id,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
        Some("192.168.10.20"),
    ))
    .await
    .unwrap();

    repo.upsert_inventory(&node_transport_inventory_input(
        &node_id,
        8,
        Some(NodeTransport::Tcp),
        Some("192.168.10.20"),
        Some(9443),
        Some("192.168.10.21"),
    ))
    .await
    .unwrap();

    let record = repo.get_node_transport(&node_id).await.unwrap();
    assert_eq!(
        record.agent_advertise_addr.as_deref(),
        Some("192.168.10.21")
    );
    assert_eq!(
        record.agent_endpoint_generation, 2,
        "a changed advertise address must fence the pooled client (ADR-029 §4)"
    );
}

#[test]
fn tcp_row_is_never_reported_as_unix() {
    let record = NodeTransportRecord {
        node_id: "node-partial-tcp".into(),
        agent_transport: NodeTransport::Tcp.as_str().into(),
        agent_grpc_address: None,
        agent_grpc_port: None,
        agent_advertise_addr: None,
        agent_endpoint_generation: 1,
    };

    assert_eq!(
        record.resolved_transport().unwrap(),
        NodeTransport::Tcp,
        "a persisted tcp row must never be relabelled as the local Unix transport"
    );
    assert_eq!(
        record.tcp_endpoint(),
        None,
        "an incomplete TCP endpoint must be explicit, not a Unix fallback"
    );
}

#[test]
fn unknown_transport_fails_closed() {
    let record = NodeTransportRecord {
        node_id: "node-unknown-transport".into(),
        agent_transport: "quic".into(),
        agent_grpc_address: Some("192.168.10.20".into()),
        agent_grpc_port: Some(9443),
        agent_advertise_addr: Some("192.168.10.20".into()),
        agent_endpoint_generation: 1,
    };

    assert!(matches!(
        record.resolved_transport(),
        Err(StoreError::InvalidConfiguration { .. })
    ));
}

#[test]
fn tcp_endpoint_requires_both_parts_and_a_valid_port() {
    let complete = NodeTransportRecord {
        node_id: "node-complete-tcp".into(),
        agent_transport: NodeTransport::Tcp.as_str().into(),
        agent_grpc_address: Some("192.168.10.20".into()),
        agent_grpc_port: Some(9443),
        agent_advertise_addr: Some("192.168.10.20".into()),
        agent_endpoint_generation: 1,
    };
    assert_eq!(complete.tcp_endpoint(), Some(("192.168.10.20", 9443)));

    for (address, port) in [
        (None, Some(9443)),
        (Some("192.168.10.20".to_string()), None),
        (Some("192.168.10.20".to_string()), Some(0)),
        (Some("   ".to_string()), Some(9443)),
        (Some("192.168.10.20".to_string()), Some(70_000)),
    ] {
        let incomplete = NodeTransportRecord {
            agent_grpc_address: address,
            agent_grpc_port: port,
            ..complete.clone()
        };
        assert_eq!(incomplete.tcp_endpoint(), None);
    }
}

// ---------------------------------------------------------------------------
// E03 (ADR-032) store-boundary pins: identity reuse after delete, identity
// immutability, additive-fragment preservation, and normalization.
// ---------------------------------------------------------------------------

async fn insert_access_network(
    pool: &StorePool,
    network_id: &str,
    uplink: &str,
    vlan: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, network_class, uplink_iface, vlan_id) \
         VALUES ($1, $1, 'vlan-access', $2, $3)",
    )
    .bind(network_id)
    .bind(uplink)
    .bind(vlan)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO network_desired_state (network_id, desired_generation, desired_status) \
         VALUES ($1, 1, 'Pending')",
    )
    .bind(network_id)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_deleting_network_frees_its_l2_identity_for_recreate() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();

    insert_access_network(&pool, "net-tag-a", "eno1", Some(100)).await;
    let duplicate = sqlx::query(
        "INSERT INTO networks (network_id, display_name, uplink_iface, vlan_id) \
         VALUES ('net-tag-b', 'net-tag-b', 'eno1', 100)",
    )
    .execute(&pool)
    .await;
    assert!(
        duplicate.is_err(),
        "two live networks must not share (uplink, vlan)"
    );

    // Deleting net-tag-a must free the identity: the tombstone keeps every
    // audit field but stops reserving a live datapath identity.
    sqlx::query(
        "UPDATE network_desired_state SET desired_status = 'Deleting' \
         WHERE network_id = 'net-tag-a'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let active: i64 = sqlx::query_scalar(
        "SELECT l2_identity_active FROM networks WHERE network_id = 'net-tag-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(active, 0, "a tombstone must not reserve its L2 identity");
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, uplink_iface, vlan_id) \
         VALUES ('net-tag-b', 'net-tag-b', 'eno1', 100)",
    )
    .execute(&pool)
    .await
    .expect("delete -> recreate with the same (uplink, vlan) must succeed");
}

#[tokio::test]
async fn a_deleting_network_frees_the_untagged_uplink_slot() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();

    insert_access_network(&pool, "net-native-a", "eno1", None).await;
    let duplicate = sqlx::query(
        "INSERT INTO networks (network_id, display_name, uplink_iface, vlan_id) \
         VALUES ('net-native-b', 'net-native-b', 'eno1', NULL)",
    )
    .execute(&pool)
    .await;
    assert!(
        duplicate.is_err(),
        "two live untagged access networks must not share an uplink"
    );

    sqlx::query(
        "UPDATE network_desired_state SET desired_status = 'Deleting' \
         WHERE network_id = 'net-native-a'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, uplink_iface, vlan_id) \
         VALUES ('net-native-b', 'net-native-b', 'eno1', NULL)",
    )
    .execute(&pool)
    .await
    .expect("delete -> recreate the untagged uplink slot must succeed");
}

#[tokio::test]
async fn l2_identity_columns_are_immutable_at_the_database_boundary() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    insert_access_network(&pool, "net-immutable", "eno1", Some(100)).await;

    for (sql, needle) in [
        (
            "UPDATE networks SET vlan_id = 200 WHERE network_id = 'net-immutable'",
            "immutable",
        ),
        (
            "UPDATE networks SET uplink_iface = 'eno2' WHERE network_id = 'net-immutable'",
            "immutable",
        ),
        (
            "UPDATE networks SET role = 'storage' WHERE network_id = 'net-immutable'",
            "immutable",
        ),
    ] {
        let err = sqlx::query(sql).execute(&pool).await.unwrap_err();
        assert!(err.to_string().contains(needle), "{sql}: {err}");
    }

    // A NULL identity may be filled exactly once (legacy-row upgrade path).
    sqlx::query(
        "INSERT INTO networks (network_id, display_name, vlan_id, uplink_iface) \
         VALUES ('net-fill', 'net-fill', NULL, NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE networks SET uplink_iface = 'eno1' WHERE network_id = 'net-fill'")
        .execute(&pool)
        .await
        .expect("filling a NULL uplink once is allowed");
}

#[tokio::test]
async fn additive_network_fragments_preserve_class_and_normalize_identity() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_nds_network(&pool, "net-additive", 1, Some("Pending")).await;

    let mut first = fragment_input("net-additive", 2);
    first.network_class = Some("vlan-access".into());
    first.l2 = NetworkL2Input {
        vlan_id: Some(100),
        uplink_iface: Some("  eno1  ".into()),
        l2_segment_id: Some("  rack-a/leaf1 ".into()),
        mtu: Some(9000),
        dhcp_mode: Some("external".into()),
        migratable: Some(true),
        untagged: Some(false),
        role: Some("tenant".into()),
    };
    repo.upsert_network_with_exposures(&first, &[], None)
        .await
        .expect("first fragment applies");

    // An older/policy-only writer omits network_class and every L2 field; it
    // must not clobber the recorded identity or class.
    let mut second = fragment_input("net-additive", 3);
    second.network_class = None;
    second.l2 = NetworkL2Input::default();
    repo.upsert_network_with_exposures(&second, &[], None)
        .await
        .expect("additive fragment applies");

    let row: (Option<String>, Option<String>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT network_class, uplink_iface, vlan_id, l2_segment_id \
         FROM networks WHERE network_id = 'net-additive'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0.as_deref(), Some("vlan-access"), "class must survive");
    assert_eq!(
        row.1.as_deref(),
        Some("eno1"),
        "store boundary trims/skips blank uplink"
    );
    assert_eq!(row.2, Some(100));
    assert_eq!(row.3.as_deref(), Some("rack-a/leaf1"));
}

// ---------------------------------------------------------------------------
// #972: durable generation reservation
// ---------------------------------------------------------------------------

use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

fn auto_operation_input(operation_id: &str, vm_id: &str) -> AutoOperationCreateInput {
    AutoOperationCreateInput {
        operation_id: OperationId::new(operation_id).unwrap(),
        resource_kind: ResourceKind::Vm,
        resource_id: Some(ResourceId::new(vm_id).unwrap()),
        operation_type: "StartVm".into(),
        status: OperationStatus::Pending,
        requested_by: Some("test-operator".into()),
        updated_by: None,
        observed_generation: None,
        correlation_id: None,
        requested_unix_ms: 1000,
    }
}

async fn sequence_value(pool: &StorePool) -> i64 {
    sqlx::query_scalar("SELECT last_generation FROM generation_sequence WHERE singleton = 1")
        .fetch_one(pool)
        .await
        .expect("read generation sequence")
}

async fn seed_vm_at_generation(pool: &StorePool, vm_id: &str, node_id: &str, generation: i64) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, display_name, node_id) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES (?, ?)")
        .bind(vm_id)
        .bind(generation)
        .execute(pool)
        .await
        .unwrap();
}

/// Concurrent reservations from real (temp-file, WAL) connections are unique
/// and strictly ordered. Every task holds `BEGIN IMMEDIATE` across the
/// reservation, the same contract the handler and control-plane inserts use.
#[tokio::test]
async fn test_allocate_generation_is_unique_and_ordered_under_concurrency() {
    let (_dir, pool) = clone_race_test_pool().await;

    let attempts = 64usize;
    let mut handles = Vec::with_capacity(attempts);
    for _ in 0..attempts {
        let pool = pool.clone();
        handles.push(tokio::spawn(async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE;").await.unwrap();
            let generation = allocate_generation(&mut tx).await.unwrap();
            tx.commit().await.unwrap();
            generation.get()
        }));
    }

    let mut generations = Vec::with_capacity(attempts);
    for handle in handles {
        generations.push(handle.await.unwrap());
    }
    generations.sort_unstable();
    let unique = generations.len();
    generations.dedup();
    assert_eq!(
        generations.len(),
        unique,
        "every reserved generation must be unique: {generations:?}"
    );
    assert!(
        generations.len() == attempts,
        "all reservations must succeed"
    );

    // The sequence keeps marching above the highest concurrent reservation.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE;").await.unwrap();
    let next = allocate_generation(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(
        next.get() > *generations.last().unwrap(),
        "the next reservation {} must exceed the concurrent maximum {}",
        next.get(),
        generations.last().unwrap()
    );
}

/// The `auto` sentinel reserves exactly once in the INSERT transaction and a
/// replay under a fixed key neither burns nor changes the generation.
#[tokio::test]
async fn test_auto_generation_reserves_once_and_replay_does_not_burn() {
    let (_dir, pool) = clone_race_test_pool().await;
    let repo = OperationRepository::new(pool.clone());

    let (receipt, generation) = repo
        .create_or_get_auto_generation(
            &auto_operation_input("op-auto-1", "vm-auto"),
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!("auto-test:{}", generation)
            })),
        )
        .await
        .expect("auto insert");
    assert!(receipt.created);
    assert_eq!(receipt.operation_id.as_str(), "op-auto-1");

    let recorded: Option<i64> = sqlx::query_scalar(
        "SELECT desired_generation FROM operations WHERE operation_id = 'op-auto-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded,
        Some(i64::try_from(generation.get()).unwrap()),
        "the operation row must carry the reserved generation"
    );
    let recorded_key: String = sqlx::query_scalar(
        "SELECT idempotency_key FROM operations WHERE operation_id = 'op-auto-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded_key,
        format!("auto-test:{}", generation.get()),
        "the PerGeneration key and the row must carry the same single reservation"
    );
    assert_eq!(
        sequence_value(&pool).await,
        i64::try_from(generation.get()).unwrap(),
        "the auto insert must reserve exactly one number"
    );

    // A duplicate under the same fixed key returns the recorded row and
    // generation; it must not reserve (and burn) a second number.
    let (first, first_generation) = repo
        .create_or_get_auto_generation(
            &auto_operation_input("op-auto-fixed-1", "vm-auto"),
            AutoOperationKey::Fixed("auto-fixed".into()),
        )
        .await
        .expect("first fixed-key insert");
    assert!(first.created);
    let sequence_after_first = sequence_value(&pool).await;

    let (second, second_generation) = repo
        .create_or_get_auto_generation(
            &auto_operation_input("op-auto-fixed-2", "vm-auto"),
            AutoOperationKey::Fixed("auto-fixed".into()),
        )
        .await
        .expect("replayed fixed-key insert");
    assert!(!second.created);
    assert_eq!(second.operation_id, first.operation_id);
    assert_eq!(second_generation.get(), first_generation.get());
    assert_eq!(
        sequence_value(&pool).await,
        sequence_after_first,
        "an idempotent replay must not burn or change a generation"
    );
}

/// A legacy fixed-key (`request:<id>`) row with no recorded generation is
/// backfilled atomically in the same BEGIN IMMEDIATE transaction that reserves
/// the generation, preserving the key so later replays resolve instead of
/// failing InvalidConfiguration.
#[tokio::test]
async fn test_auto_generation_fixed_key_backfills_legacy_null_generation() {
    let (_dir, pool) = clone_race_test_pool().await;
    let repo = OperationRepository::new(pool.clone());
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_by, requested_at, created_at, updated_at) \
         VALUES ('op-legacy-fixed', 'request:caller-fixed', 'vm', 'vm-auto', 'StartVm', \
                 'Pending', NULL, 'legacy', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before = sequence_value(&pool).await;

    let (receipt, generation) = repo
        .create_or_get_auto_generation(
            &auto_operation_input("op-fixed-replay-1", "vm-auto"),
            AutoOperationKey::Fixed("request:caller-fixed".into()),
        )
        .await
        .expect("legacy fixed-key replay must backfill a generation");
    assert!(!receipt.created);
    assert_eq!(receipt.operation_id.as_str(), "op-legacy-fixed");
    assert!(generation.get() > u64::try_from(before).unwrap());
    let (recorded_generation, recorded_key): (Option<i64>, String) = sqlx::query_as(
        "SELECT desired_generation, idempotency_key FROM operations \
         WHERE operation_id = 'op-legacy-fixed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded_generation,
        Some(i64::try_from(generation.get()).unwrap()),
        "the reserved generation must be recorded on the legacy row"
    );
    assert_eq!(
        recorded_key, "request:caller-fixed",
        "the fixed key must stay resolvable after backfill"
    );
    let sequence_after_backfill = sequence_value(&pool).await;

    let (replayed, replayed_generation) = repo
        .create_or_get_auto_generation(
            &auto_operation_input("op-fixed-replay-2", "vm-auto"),
            AutoOperationKey::Fixed("request:caller-fixed".into()),
        )
        .await
        .expect("subsequent fixed-key replay must resolve the recorded generation");
    assert!(!replayed.created);
    assert_eq!(replayed.operation_id.as_str(), "op-legacy-fixed");
    assert_eq!(replayed_generation.get(), generation.get());
    assert_eq!(sequence_value(&pool).await, sequence_after_backfill);
}

/// A refused node admission rolls the reservation back with the INSERT: the
/// failed operation neither exists nor burns a number.
#[tokio::test]
async fn test_auto_generation_refusal_rolls_back_the_reservation() {
    let (_dir, pool) = clone_race_test_pool().await;
    let repo = OperationRepository::new(pool.clone());
    let before = sequence_value(&pool).await;

    let error = match repo
        .create_or_get_auto_generation_for_node(
            &auto_operation_input("op-auto-gone", "vm-auto"),
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!("auto-gone:{}", generation)
            })),
            "node-does-not-exist",
        )
        .await
    {
        Ok(_) => panic!("a tombstoned/missing node must not admit the operation"),
        Err(error) => error,
    };
    assert!(matches!(error, StoreError::NotFound { entity: "node", .. }));
    assert_eq!(
        sequence_value(&pool).await,
        before,
        "the rolled-back transaction must not burn a generation"
    );
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM operations WHERE operation_id = 'op-auto-gone'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 0);
}

/// Even after a direct (out-of-band) write at a future-dated generation — a
/// pre-#972 process or an older restored row — the next reservation is
/// strictly above the durable floor.
#[tokio::test]
async fn test_allocate_generation_never_falls_below_the_durable_floor() {
    let (_dir, pool) = clone_race_test_pool().await;
    const FLOOR: i64 = 4_000_000_000_000_000;
    seed_vm_at_generation(&pool, "vm-floor", "node-floor", FLOOR).await;

    let mut tx = pool.begin_with("BEGIN IMMEDIATE;").await.unwrap();
    let generation = allocate_generation(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(
        i64::try_from(generation.get()).unwrap() > FLOOR,
        "reservation {} must exceed the durable floor {FLOOR}",
        generation.get()
    );
}

/// An upgraded database (pre-0092 schema with existing desired-state and
/// operation rows) seeds the sequence from the floor, so the first post-
/// upgrade reservation does not reuse a generation.
#[tokio::test]
async fn test_generation_sequence_migration_seeds_from_an_upgraded_database() {
    use sqlx::sqlite::SqlitePoolOptions;

    const VM_FLOOR: i64 = 4_000_000_000_000_001;
    const OP_FLOOR: i64 = 4_000_000_000_000_007;

    let dir = tempfile::tempdir().expect("tempdir");
    let source = crate::migrations_path(None);
    for entry in std::fs::read_dir(source.as_ref()).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".sql") && name.as_ref() < "0092" {
            std::fs::copy(entry.path(), dir.path().join(name.as_ref()))
                .expect("copy pre-0092 migration");
        }
    }

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory pool");
    sqlx::migrate::Migrator::new(dir.path())
        .await
        .expect("pre-0092 migrator")
        .run(&pool)
        .await
        .expect("apply pre-0092 migrations");

    seed_vm_at_generation(&pool, "vm-upgrade", "node-upgrade", VM_FLOOR).await;
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status, desired_generation) \
         VALUES ('op-upgrade', 'op-upgrade', 'vm', 'vm-upgrade', 'StartVm', 'Succeeded', ?)",
    )
    .bind(OP_FLOOR)
    .execute(&pool)
    .await
    .expect("seed a pre-upgrade operation");

    crate::migrator(None)
        .await
        .expect("full migrator")
        .run(&pool)
        .await
        .expect("apply 0092");

    assert_eq!(
        sequence_value(&pool).await,
        OP_FLOOR,
        "0092 must seed from the durable floor, not from zero"
    );

    let mut tx = pool.begin_with("BEGIN IMMEDIATE;").await.unwrap();
    let generation = allocate_generation(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert!(
        i64::try_from(generation.get()).unwrap() > OP_FLOOR,
        "the first post-upgrade reservation {} must exceed the seeded floor {OP_FLOOR}",
        generation.get()
    );
}

/// #1081: a shareable cross-node attach persists its resolved dispatch node
/// in the operation journal. An idempotency replay returns the recorded
/// operation and must not rewrite that durable target.
#[tokio::test]
async fn operation_dispatch_node_is_persisted_and_preserved_on_replay() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-dispatch-a", "node-dispatch-b"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    let repo = OperationRepository::new(pool.clone());
    let input = OperationCreateInput {
        operation_id: OperationId::new("op-dispatch-node").unwrap(),
        idempotency_key: "AttachVolume:vol-dispatch-node".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-dispatch-node").unwrap()),
        operation_type: "AttachVolume".into(),
        status: OperationStatus::Pending,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(1)),
        observed_generation: None,
        correlation_id: Some("vm=vm-dispatch-node:prev=".into()),
        requested_unix_ms: 1000,
    };

    let created = repo
        .create_or_get_for_node_and_dispatch(&input, "node-dispatch-a", "node-dispatch-b")
        .await
        .unwrap();
    assert!(created.created);
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_id = 'op-dispatch-node'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored.as_deref(), Some("node-dispatch-b"));

    // Replay with a different request-side target must return the original
    // operation and leave its durable dispatch target untouched.
    let mut replay_input = input;
    replay_input.operation_id = OperationId::new("op-dispatch-node-replay").unwrap();
    let replayed = repo
        .create_or_get_for_node_and_dispatch(&replay_input, "node-dispatch-a", "node-dispatch-a")
        .await
        .unwrap();
    assert!(!replayed.created);
    assert_eq!(replayed.operation_id.as_str(), "op-dispatch-node");
    let stored_after: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_id = 'op-dispatch-node'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored_after.as_deref(),
        Some("node-dispatch-b"),
        "an idempotent replay must not rewrite the dispatch target"
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

/// #1081: the accept-time placement guard is evaluated under the same
/// `BEGIN IMMEDIATE` transaction as the operation INSERT. A VM move after
/// the lifecycle snapshot therefore cannot leave an accepted stale attach.
/// Both generation modes (explicit and durable allocator) are covered.
#[tokio::test]
async fn attach_placement_guard_aborts_operation_insert_on_stale_snapshot() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-guard-a", "node-guard-b"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-guard', 'node-guard-a', 'vol-guard', 1024, 'local')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, display_name, node_id) VALUES ('vm-guard', 'vm', 'node-guard-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-guard', 1, 'node-guard-a')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let guard = AttachPlacementGuard {
        volume_id: "vol-guard".into(),
        vm_id: "vm-guard".into(),
        volume_node_id: Some("node-guard-a".into()),
        vm_node_id: Some("node-guard-a".into()),
        storage_class: Some("local".into()),
    };
    // The acceptance race: placement moves after the lifecycle read but
    // before the operation INSERT.
    sqlx::query(
        "UPDATE vm_desired_state SET target_node_id = 'node-guard-b' WHERE vm_id = 'vm-guard'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let repo = OperationRepository::new(pool.clone());
    let explicit = OperationCreateInput {
        operation_id: OperationId::new("op-guard-explicit").unwrap(),
        idempotency_key: "AttachVolume:vol-guard:explicit".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-guard").unwrap()),
        operation_type: "AttachVolume".into(),
        status: OperationStatus::Pending,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(2)),
        observed_generation: None,
        correlation_id: Some("vm=vm-guard:prev=".into()),
        requested_unix_ms: 1000,
    };
    let err = repo
        .create_or_get_for_attach(&explicit, "node-guard-a", None, &guard)
        .await
        .expect_err("a stale placement snapshot must abort the journal write");
    match err {
        StoreError::Conflict { entity, reason, .. } => {
            assert_eq!(entity, "volume_attach");
            assert!(
                reason.contains("node-guard-a") && reason.contains("node-guard-b"),
                "the conflict must name both nodes: {reason}"
            );
        }
        other => panic!("expected placement conflict, got {other:?}"),
    }

    let auto = AutoOperationCreateInput {
        operation_id: OperationId::new("op-guard-auto").unwrap(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-guard").unwrap()),
        operation_type: "AttachVolume".into(),
        status: OperationStatus::Pending,
        requested_by: None,
        updated_by: None,
        observed_generation: None,
        correlation_id: Some("vm=vm-guard:prev=".into()),
        requested_unix_ms: 1000,
    };
    let err = repo
        .create_or_get_auto_generation_for_attach(
            &auto,
            AutoOperationKey::PerGeneration(Box::new(|generation| {
                format!("AttachVolume:vol-guard:{generation}")
            })),
            "node-guard-a",
            None,
            &guard,
        )
        .await
        .expect_err("the auto-generation path must enforce the same guard");
    assert!(matches!(err, StoreError::Conflict { .. }), "{err:?}");

    let ops: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM operations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ops, 0, "the aborted admission must write no operation");
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-guard'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap()
    .flatten();
    assert_eq!(attached, None, "the aborted admission must write no intent");
}

/// #1081: node removal terminalizes an attach against its durable dispatch
/// node, not the volume's home node, and restores the optimistic topology in
/// the same transaction. Removing the volume's home node must not touch an
/// attach that will run on the VM's node.
#[tokio::test]
async fn tombstone_node_uses_attach_dispatch_node_and_reverts_topology() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-rm-home", "node-rm-vm"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES \
         ('vm-rm-prior', 'node-rm-vm', 'vm'), ('vm-rm-target', 'node-rm-vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-rm-nfs', 'node-rm-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-rm-nfs', 12, 'Attached', 'vm-rm-target')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
         VALUES ('vol-rm-nfs', 11, 'Attached', 'healthy', 'vm-rm-prior')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    let attach = OperationCreateInput {
        operation_id: OperationId::new("op-rm-attach").unwrap(),
        idempotency_key: "AttachVolume:vol-rm-nfs:12:vm=vm-rm-target".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-rm-nfs").unwrap()),
        operation_type: "AttachVolume".into(),
        status: OperationStatus::Accepted,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(12)),
        observed_generation: None,
        correlation_id: Some("vm=vm-rm-target:prev=vm-rm-prior".into()),
        requested_unix_ms: 1000,
    };
    op_repo
        .create_or_get_for_node_and_dispatch(&attach, "node-rm-vm", "node-rm-vm")
        .await
        .unwrap();
    async fn seed_removal(pool: &StorePool, node: &str, op: &str, ms: i64) -> NodeRemovalInput {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES (?, ?, 'Node', ?, 'RemoveNode', 'Pending')",
        )
        .bind(op)
        .bind(format!("RemoveNode:{node}:{op}"))
        .bind(node)
        .execute(pool)
        .await
        .unwrap();
        NodeRemovalInput {
            node_id: NodeId::new(node).unwrap(),
            operation_id: op.into(),
            reason: "retire".into(),
            removed_by: None,
            removed_unix_ms: ms,
        }
    }

    // Removing the volume's home node is irrelevant to this cross-node NFS
    // attach: its accepted operation belongs to the dispatch node.
    let home_removal = seed_removal(&pool, "node-rm-home", "op-rm-home", 2000).await;
    let home = NodeRepository::new(pool.clone())
        .tombstone_node(&home_removal, None)
        .await
        .unwrap();
    assert!(!home.already_removed);
    assert!(home.in_flight_operations.is_empty());
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-rm-attach'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Accepted");
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-rm-nfs'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attached.as_deref(), Some("vm-rm-target"));

    // Removing the VM/dispatch node terminalizes the queued attach and
    // restores the attachment it displaced at accept.
    let vm_removal = seed_removal(&pool, "node-rm-vm", "op-rm-vm", 3000).await;
    let vm = NodeRepository::new(pool.clone())
        .tombstone_node(&vm_removal, None)
        .await
        .unwrap();
    assert!(!vm.already_removed);
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-attach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-rm-nfs'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-rm-prior"),
        "removal must restore the pre-attach topology"
    );
}

/// #1081: the detach placement guard reads the physical `vms` row, so a
/// retained volume can be released after a successful VM-delete tombstone.
/// A placement move after the accept snapshot still aborts the journal write.
#[tokio::test]
async fn detach_placement_guard_uses_physical_vm_and_aborts_stale_snapshot() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in [
        "node-detach-guard-home",
        "node-detach-guard-vm",
        "node-detach-guard-new",
    ] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-detach-guard', 'node-detach-guard-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-detach-guard', 'node-detach-guard-vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-detach-guard', 1, 'node-detach-guard-vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Hide the VM from live_vms, exactly as a successful DeleteVm does.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-detach-guard-delete', 'op-detach-guard-delete', 'vm', \
                 'vm-detach-guard', 'DeleteVm', 'Succeeded')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let guard = VolumePlacementGuard {
        volume_id: "vol-detach-guard".into(),
        vm_id: "vm-detach-guard".into(),
        volume_node_id: Some("node-detach-guard-home".into()),
        vm_node_id: Some("node-detach-guard-vm".into()),
        storage_class: Some("nfs".into()),
    };
    let repo = OperationRepository::new(pool.clone());
    let detach = OperationCreateInput {
        operation_id: OperationId::new("op-detach-guard").unwrap(),
        idempotency_key: "DetachVolume:vol-detach-guard:2".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-detach-guard").unwrap()),
        operation_type: "DetachVolume".into(),
        status: OperationStatus::Accepted,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(2)),
        observed_generation: None,
        correlation_id: Some("vm=vm-detach-guard:force=false".into()),
        requested_unix_ms: 1000,
    };
    let created = repo
        .create_or_get_for_volume_attachment(
            &detach,
            "node-detach-guard-vm",
            Some("node-detach-guard-vm"),
            &guard,
        )
        .await
        .expect("a succeeded-delete tombstone must not block detach admission");
    assert!(created.created);

    sqlx::query(
        "UPDATE vm_desired_state SET target_node_id = 'node-detach-guard-new' \
         WHERE vm_id = 'vm-detach-guard'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut stale = detach;
    stale.operation_id = OperationId::new("op-detach-guard-stale").unwrap();
    stale.idempotency_key = "DetachVolume:vol-detach-guard:3".into();
    let err = repo
        .create_or_get_for_volume_attachment(
            &stale,
            "node-detach-guard-vm",
            Some("node-detach-guard-vm"),
            &guard,
        )
        .await
        .expect_err("a stale VM node must abort the detach journal write");
    match err {
        StoreError::Conflict { entity, reason, .. } => {
            assert_eq!(entity, "volume_detach");
            assert!(
                reason.contains("node-detach-guard-home")
                    && reason.contains("node-detach-guard-new"),
                "the conflict must name the volume and current VM nodes: {reason}"
            );
        }
        other => panic!("expected placement conflict, got {other:?}"),
    }
    let stale_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM operations WHERE operation_id = 'op-detach-guard-stale'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stale_rows, 0, "a refused detach must journal nothing");
}

/// #1081: node removal terminalizes a queued cross-node detach against its
/// durable VM-node dispatch target, not the volume's home node. Removing the
/// home node neither terminalizes nor blocks the detach; removing the
/// dispatch node terminalizes it and restores the attachment the runtime
/// still holds.
#[tokio::test]
async fn tombstone_node_uses_detach_dispatch_node_and_reverts_topology() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-rm-detach-home", "node-rm-detach-vm"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-rm-detach', 'node-rm-detach-vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-rm-detach', 'node-rm-detach-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-rm-detach', 12, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    let detach = OperationCreateInput {
        operation_id: OperationId::new("op-rm-detach").unwrap(),
        idempotency_key: "DetachVolume:vol-rm-detach:12:vm=vm-rm-detach".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-rm-detach").unwrap()),
        operation_type: "DetachVolume".into(),
        status: OperationStatus::Running,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(12)),
        observed_generation: None,
        correlation_id: Some("vm=vm-rm-detach:force=false".into()),
        requested_unix_ms: 1000,
    };
    op_repo
        .create_or_get_for_node_and_dispatch(&detach, "node-rm-detach-vm", "node-rm-detach-vm")
        .await
        .unwrap();
    // #1081: the attachment being detached was established by a successful
    // attach, so terminalizing the detach must restore it. A never-dispatched
    // attach is covered by the negative regression below.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          requested_at, updated_at) \
         VALUES ('op-rm-detach-attach', 'idem-op-rm-detach-attach', 'Volume', \
                 'vol-rm-detach', 'AttachVolume', 'Succeeded', 11, \
                 'vm=vm-rm-detach:prev=', 'node-rm-detach-vm', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    async fn seed_removal(pool: &StorePool, node: &str, op: &str, ms: i64) -> NodeRemovalInput {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
             VALUES (?, ?, 'Node', ?, 'RemoveNode', 'Pending')",
        )
        .bind(op)
        .bind(format!("RemoveNode:{node}:{op}"))
        .bind(node)
        .execute(pool)
        .await
        .unwrap();
        NodeRemovalInput {
            node_id: NodeId::new(node).unwrap(),
            operation_id: op.into(),
            reason: "retire".into(),
            removed_by: None,
            removed_unix_ms: ms,
        }
    }

    // A running detach is on the wire to the VM's node, so removing the
    // volume's home node must neither block nor terminalize it.
    let home_removal = seed_removal(&pool, "node-rm-detach-home", "op-rm-detach-home", 2000).await;
    let home = NodeRepository::new(pool.clone())
        .tombstone_node(&home_removal, None)
        .await
        .unwrap();
    assert!(!home.already_removed);
    assert!(
        home.in_flight_operations.is_empty(),
        "the volume home must not block a detach owned by the VM node: {:?}",
        home.in_flight_operations
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-rm-detach'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Running", "home removal must not terminalize it");

    // Model the queued state the orchestrator would claim. Removal of the
    // dispatch node now owns the terminal outcome and topology revert.
    sqlx::query("UPDATE operations SET status = 'Accepted' WHERE operation_id = 'op-rm-detach'")
        .execute(&pool)
        .await
        .unwrap();
    let vm_removal = seed_removal(&pool, "node-rm-detach-vm", "op-rm-detach-vm", 3000).await;
    let vm = NodeRepository::new(pool.clone())
        .tombstone_node(&vm_removal, None)
        .await
        .unwrap();
    assert!(!vm.already_removed);
    assert!(vm.in_flight_operations.is_empty());
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-rm-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-rm-detach"),
        "a failed detach must restore the runtime's live attachment"
    );
}

async fn seed_removal_node(pool: &StorePool, node_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_removal_core_managed_node(pool: &StorePool, node_id: &str) {
    seed_removal_node(pool, node_id).await;
    sqlx::query(
        "INSERT INTO node_inventory \
         (node_id, architecture, cpu_count, memory_bytes, authority_mode) \
         VALUES (?, 'x86_64', 1, 1024, 'core-managed')",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_removal_vm(pool: &StorePool, vm_id: &str, node_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, 'vm')")
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES (?, 1, ?)",
    )
    .bind(vm_id)
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn move_removal_vm_placement(pool: &StorePool, vm_id: &str, node_id: &str) {
    sqlx::query("UPDATE vms SET node_id = ? WHERE vm_id = ?")
        .bind(node_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE vm_desired_state SET target_node_id = ? WHERE vm_id = ?")
        .bind(node_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
}

#[allow(clippy::too_many_arguments)] // explicit seed row fields keep call sites readable
async fn seed_removal_op(
    pool: &StorePool,
    operation_id: &str,
    resource_kind: &str,
    resource_id: &str,
    operation_type: &str,
    status: &str,
    dispatch_node_id: Option<&str>,
    correlation_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          requested_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(resource_kind)
    .bind(resource_id)
    .bind(operation_type)
    .bind(status)
    .bind(correlation_id)
    .bind(dispatch_node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_removal_volume(pool: &StorePool, volume_id: &str, node_id: &str) {
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES (?, ?, ?, 1024)",
    )
    .bind(volume_id)
    .bind(node_id)
    .bind(volume_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_removal_volume_snapshot_marker(
    pool: &StorePool,
    volume_id: &str,
    marker: &str,
    snapshot_name: &str,
    owner_operation_id: &str,
) {
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, snapshot_op, snapshot_name, \
          snapshot_operation_id) \
         VALUES (?, 1, 'Available', ?, ?, ?)",
    )
    .bind(volume_id)
    .bind(marker)
    .bind(snapshot_name)
    .bind(owner_operation_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn seed_removal_command(
    pool: &StorePool,
    node_id: &str,
    operation_id: &str,
    removed_unix_ms: i64,
) -> NodeRemovalInput {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES (?, ?, 'Node', ?, 'RemoveNode', 'Pending')",
    )
    .bind(operation_id)
    .bind(format!("RemoveNode:{node_id}:{operation_id}"))
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
    NodeRemovalInput {
        node_id: NodeId::new(node_id).unwrap(),
        operation_id: operation_id.into(),
        reason: "retire".into(),
        removed_by: None,
        removed_unix_ms,
    }
}

/// #1249: a queued (Accepted/RetryPending) NMI pinned to node A is
/// terminalized `NODE_REMOVED` when A is removed even after the VM's
/// placement moved to node B. Without the pinned-node predicate both removal
/// queries see only placement B and the row stays permanently unclaimable.
#[tokio::test]
async fn tombstone_node_terminalizes_queued_pinned_nmi_after_vm_placement_moves() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-nmi-rm-pinned", "node-nmi-rm-placement"] {
        seed_removal_node(&pool, node).await;
    }
    let vm_id = "vm-nmi-rm-queued";
    seed_removal_vm(&pool, vm_id, "node-nmi-rm-pinned").await;
    for (op_id, status) in [
        ("op-nmi-rm-accepted", "Accepted"),
        ("op-nmi-rm-retry", "RetryPending"),
    ] {
        seed_removal_op(
            &pool,
            op_id,
            "vm",
            vm_id,
            "InjectNmiVm",
            status,
            Some("node-nmi-rm-pinned"),
            None,
        )
        .await;
    }
    move_removal_vm_placement(&pool, vm_id, "node-nmi-rm-placement").await;

    let removal = seed_removal_command(&pool, "node-nmi-rm-pinned", "op-nmi-rm-remove", 2000).await;
    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&removal, None)
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(outcome.in_flight_operations.is_empty());

    for op_id in ["op-nmi-rm-accepted", "op-nmi-rm-retry"] {
        let (status, code, completed_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
            )
            .bind(op_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "Failed", "{op_id}");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"), "{op_id}");
        assert!(completed_at.is_some(), "{op_id}");
    }
}

/// #1249: removing the VM placement node must not terminalize or block an NMI
/// pinned to another live node, nor treat it as in flight on the placement
/// node. Both the queued terminal write and the Running guard must resolve the
/// effective node from `dispatch_node_id`.
#[tokio::test]
async fn tombstone_node_ignores_pinned_nmi_when_only_vm_placement_node_is_removed() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-nmi-rm-old-placement", "node-nmi-rm-other-pinned"] {
        seed_removal_node(&pool, node).await;
    }
    let vm_id = "vm-nmi-rm-other";
    seed_removal_vm(&pool, vm_id, "node-nmi-rm-old-placement").await;
    for (op_id, status) in [
        ("op-nmi-rm-other-accepted", "Accepted"),
        ("op-nmi-rm-other-retry", "RetryPending"),
        ("op-nmi-rm-other-running", "Running"),
    ] {
        seed_removal_op(
            &pool,
            op_id,
            "vm",
            vm_id,
            "InjectNmiVm",
            status,
            Some("node-nmi-rm-other-pinned"),
            None,
        )
        .await;
    }

    let removal = seed_removal_command(
        &pool,
        "node-nmi-rm-old-placement",
        "op-nmi-rm-remove-old",
        2000,
    )
    .await;
    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&removal, None)
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(
        outcome.in_flight_operations.is_empty(),
        "pinned NMI belongs to another node: {:?}",
        outcome.in_flight_operations
    );

    for (op_id, expected_status) in [
        ("op-nmi-rm-other-accepted", "Accepted"),
        ("op-nmi-rm-other-retry", "RetryPending"),
        ("op-nmi-rm-other-running", "Running"),
    ] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, expected_status, "{op_id}");
        assert_eq!(code, None, "{op_id}");
    }
}

/// #1249: a Running NMI pinned to a removed node is in flight on that node
/// even after the VM's placement moved away, so node removal must refuse via
/// the in-flight guard instead of bypassing it.
#[tokio::test]
async fn tombstone_node_refuses_running_pinned_nmi_after_vm_placement_moves() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-nmi-rm-run-pinned", "node-nmi-rm-run-placement"] {
        seed_removal_node(&pool, node).await;
    }
    let vm_id = "vm-nmi-rm-running";
    seed_removal_vm(&pool, vm_id, "node-nmi-rm-run-pinned").await;
    let op_id = "op-nmi-rm-running";
    seed_removal_op(
        &pool,
        op_id,
        "vm",
        vm_id,
        "InjectNmiVm",
        "Running",
        Some("node-nmi-rm-run-pinned"),
        None,
    )
    .await;
    move_removal_vm_placement(&pool, vm_id, "node-nmi-rm-run-placement").await;

    let removal = seed_removal_command(
        &pool,
        "node-nmi-rm-run-pinned",
        "op-nmi-rm-run-remove",
        2000,
    )
    .await;
    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&removal, None)
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert_eq!(outcome.in_flight_operations, vec![op_id.to_string()]);
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-nmi-rm-run-pinned'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());
    let status: String = sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
        .bind(op_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Running");
}

async fn run_pinned_network_removal_case(
    operation_type: &str,
    status: &str,
    prior: Option<crate::desired_state::VmNicDesiredStateRow>,
    expected: Option<crate::desired_state::VmNicDesiredStateRow>,
) {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-net-pin-a";
    let placement = "node-net-pin-b";
    let vm_id = "vm-net-pin";
    let nic_id = "nic-net-pin";
    let network_id = "net-rm";
    for node in [pinned, placement] {
        seed_removal_node(&pool, node).await;
    }
    seed_removal_vm(&pool, vm_id, pinned).await;
    sqlx::query("INSERT INTO networks (network_id, node_id, display_name) VALUES (?, ?, 'net')")
        .bind(network_id)
        .bind(placement)
        .execute(&pool)
        .await
        .unwrap();
    move_removal_vm_placement(&pool, vm_id, placement).await;
    if let Some(row) = &expected {
        write_nic_row_for_node_removal_test(&pool, row).await;
    }
    let revert = NetworkAttachmentRevert {
        vm_id: vm_id.into(),
        nic_id: nic_id.into(),
        prior: prior.clone(),
        expected: expected.clone(),
    };
    let correlation = serde_json::json!({ "revert": revert }).to_string();
    seed_removal_op(
        &pool,
        "op-net-pin",
        "vm",
        vm_id,
        operation_type,
        status,
        Some(pinned),
        Some(&correlation),
    )
    .await;

    // Removing the VM's new placement node must leave the pinned operation
    // and its optimistic NIC state untouched.
    let placement_removal =
        seed_removal_command(&pool, placement, "op-rm-net-pin-placement", 1000).await;
    let placement_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&placement_removal, None)
        .await
        .unwrap();
    assert!(!placement_outcome.already_removed, "{operation_type}");
    assert!(
        placement_outcome.in_flight_operations.is_empty(),
        "{operation_type}: removing placement must not see pinned op as in flight: {:?}",
        placement_outcome.in_flight_operations
    );
    let (queued_status, queued_code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-net-pin'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(queued_status, status, "{operation_type}");
    assert_eq!(queued_code, None, "{operation_type}");
    assert_eq!(
        read_nic_row_for_node_removal_test(&pool, nic_id).await,
        expected,
        "{operation_type}: placement removal must not revert the optimistic row"
    );

    // Removing the pinned dispatch node terminalizes the queued operation and
    // reverts its optimistic NIC state exactly as the failure arm would.
    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-net-pin-pinned", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed, "{operation_type}");
    assert!(
        pinned_outcome.in_flight_operations.is_empty(),
        "{operation_type}: queued op must not block removal: {:?}",
        pinned_outcome.in_flight_operations
    );
    assert_operation_failed_node_removed(&pool, "op-net-pin").await;
    assert_eq!(
        read_nic_row_for_node_removal_test(&pool, nic_id).await,
        prior,
        "{operation_type}: pinned-node removal must restore the pre-operation NIC state"
    );
}

/// #1249 review: queued VM network attachment operations pinned to node A
/// must follow A, not the VM's moved placement B: removing B leaves the
/// operation and optimistic NIC row untouched; removing A terminalizes the
/// operation and reverts the optimistic NIC row.
#[tokio::test]
async fn tombstone_node_pins_network_attachment_family_to_dispatch_node() {
    let prior = nic_row_for_test(
        "nic-net-pin",
        "vm-net-pin",
        "02:00:00:05:00:01",
        "10.75.0.1",
    );
    let expected = nic_row_for_test(
        "nic-net-pin",
        "vm-net-pin",
        "02:00:00:05:00:02",
        "10.75.0.2",
    );
    run_pinned_network_removal_case("AttachNetwork", "Accepted", None, Some(expected.clone()))
        .await;
    run_pinned_network_removal_case("DetachNetwork", "RetryPending", Some(prior.clone()), None)
        .await;
    run_pinned_network_removal_case(
        "ReplaceNetworkAttachment",
        "Accepted",
        Some(prior),
        Some(expected),
    )
    .await;
}

/// #1249 review: a Running VM network attachment operation pinned to node A
/// is in flight on A even after VM placement moves to B. Removing B succeeds
/// and leaves all of them Running; removing A refuses with every pinned
/// operation id in flight.
#[tokio::test]
async fn tombstone_node_refuses_running_pinned_network_attachment_family() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-net-run-pin-a";
    let placement = "node-net-run-pin-b";
    for node in [pinned, placement] {
        seed_removal_node(&pool, node).await;
    }
    let vm_id = "vm-net-run-pin";
    seed_removal_vm(&pool, vm_id, pinned).await;
    move_removal_vm_placement(&pool, vm_id, placement).await;
    let ops = [
        ("op-net-run-attach", "AttachNetwork"),
        ("op-net-run-detach", "DetachNetwork"),
        ("op-net-run-replace", "ReplaceNetworkAttachment"),
    ];
    for (op_id, operation_type) in ops {
        seed_removal_op(
            &pool,
            op_id,
            "vm",
            vm_id,
            operation_type,
            "Running",
            Some(pinned),
            None,
        )
        .await;
    }

    let placement_removal =
        seed_removal_command(&pool, placement, "op-rm-net-run-placement", 1000).await;
    let placement_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&placement_removal, None)
        .await
        .unwrap();
    assert!(!placement_outcome.already_removed);
    assert!(
        placement_outcome.in_flight_operations.is_empty(),
        "removing placement must not treat pinned ops as in flight: {:?}",
        placement_outcome.in_flight_operations
    );
    for (op_id, _) in ops {
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Running", "{op_id}");
    }

    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-net-run-pinned", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed);
    assert_eq!(
        pinned_outcome.in_flight_operations,
        vec![
            "op-net-run-attach".to_string(),
            "op-net-run-detach".to_string(),
            "op-net-run-replace".to_string(),
        ]
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
            .bind(pinned)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());
    for (op_id, _) in ops {
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Running", "{op_id}");
    }
}

/// #1249 review: queued RestoreSnapshot rows pinned to A follow A after the
/// VM's placement moves to B. Removing B terminalizes only a legacy
/// NULL-dispatch row falling back to B; removing A terminalizes the pinned
/// rows.
#[tokio::test]
async fn tombstone_node_pins_restore_snapshot_to_dispatch_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-rs-pin-a";
    let placement = "node-rs-pin-b";
    for node in [pinned, placement] {
        seed_removal_node(&pool, node).await;
    }
    let vm_id = "vm-rs-pin";
    seed_removal_vm(&pool, vm_id, pinned).await;
    move_removal_vm_placement(&pool, vm_id, placement).await;
    for (op_id, status, dispatch) in [
        ("op-rs-pin-accepted", "Accepted", Some(pinned)),
        ("op-rs-pin-retry", "RetryPending", Some(pinned)),
        ("op-rs-pin-fallback", "Accepted", None),
    ] {
        seed_removal_op(
            &pool,
            op_id,
            "vm",
            vm_id,
            "RestoreSnapshot",
            status,
            dispatch,
            None,
        )
        .await;
    }

    let placement_removal = seed_removal_command(&pool, placement, "op-rm-rs-pin-b", 1000).await;
    let placement_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&placement_removal, None)
        .await
        .unwrap();
    assert!(!placement_outcome.already_removed);
    assert!(placement_outcome.in_flight_operations.is_empty());
    assert_operation_failed_node_removed(&pool, "op-rs-pin-fallback").await;
    for (op_id, expected_status) in [
        ("op-rs-pin-accepted", "Accepted"),
        ("op-rs-pin-retry", "RetryPending"),
    ] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, expected_status, "{op_id}");
        assert_eq!(code, None, "{op_id}");
    }

    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-rs-pin-a", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed);
    assert!(pinned_outcome.in_flight_operations.is_empty());
    for (op_id, _, _) in [
        ("op-rs-pin-accepted", "Accepted", Some(pinned)),
        ("op-rs-pin-retry", "RetryPending", Some(pinned)),
    ] {
        let (status, code, completed_at): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, error_code, completed_at FROM operations WHERE operation_id = ?",
            )
            .bind(op_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "Failed", "{op_id}");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"), "{op_id}");
        assert!(completed_at.is_some(), "{op_id}");
    }
}

/// #1249 review: a Running RestoreSnapshot pinned to A refuses removal of A
/// after VM placement moves to B, while removing B succeeds and ignores it.
#[tokio::test]
async fn tombstone_node_refuses_running_pinned_restore_snapshot() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-rs-run-a";
    let placement = "node-rs-run-b";
    for node in [pinned, placement] {
        seed_removal_node(&pool, node).await;
    }
    let vm_id = "vm-rs-run";
    seed_removal_vm(&pool, vm_id, pinned).await;
    move_removal_vm_placement(&pool, vm_id, placement).await;
    let op_id = "op-rs-run";
    seed_removal_op(
        &pool,
        op_id,
        "vm",
        vm_id,
        "RestoreSnapshot",
        "Running",
        Some(pinned),
        None,
    )
    .await;

    let placement_removal = seed_removal_command(&pool, placement, "op-rm-rs-run-b", 1000).await;
    let placement_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&placement_removal, None)
        .await
        .unwrap();
    assert!(!placement_outcome.already_removed);
    assert!(placement_outcome.in_flight_operations.is_empty());
    let status: String = sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
        .bind(op_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Running");

    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-rs-run-a", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed);
    assert_eq!(pinned_outcome.in_flight_operations, vec![op_id.to_string()]);
    let status: String = sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
        .bind(op_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Running");
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
            .bind(pinned)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());
}

/// #1249 re-review High 1: an unfenced Core-managed `RestoreSnapshot` pinned
/// to node A follows its immutable dispatch pin even when the live VM,
/// desired placement, and physical VM row all moved to node B. Removing B
/// succeeds and ignores the A-pinned intent; removing pinned A must hit the
/// unfenced start/power guard instead of bypassing it through placement.
#[tokio::test]
async fn tombstone_node_unfenced_restore_snapshot_honors_pinned_dispatch_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-rs-unfenced-a";
    let placement = "node-rs-unfenced-b";
    for node in [pinned, placement] {
        seed_removal_core_managed_node(&pool, node).await;
    }
    let vm_id = "vm-rs-unfenced";
    seed_removal_vm(&pool, vm_id, pinned).await;
    move_removal_vm_placement(&pool, vm_id, placement).await;
    sqlx::query(
        "INSERT INTO vm_observed_state \
         (vm_id, observed_generation, runtime_status, node_id) \
         VALUES (?, 1, 'Running', ?)",
    )
    .bind(vm_id)
    .bind(placement)
    .execute(&pool)
    .await
    .unwrap();
    let live_node: Option<String> =
        sqlx::query_scalar("SELECT node_id FROM live_vms WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(live_node.as_deref(), Some(placement));

    let op_id = "op-rs-unfenced";
    seed_removal_op(
        &pool,
        op_id,
        "vm",
        vm_id,
        "RestoreSnapshot",
        "Succeeded",
        Some(pinned),
        None,
    )
    .await;

    let placement_removal =
        seed_removal_command(&pool, placement, "op-rm-rs-unfenced-b", 1000).await;
    let placement_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&placement_removal, None)
        .await
        .unwrap();
    assert!(!placement_outcome.already_removed);
    assert!(
        placement_outcome.in_flight_operations.is_empty(),
        "removing placement B must ignore the A-pinned RestoreSnapshot: {:?}",
        placement_outcome.in_flight_operations
    );
    assert!(
        !placement_outcome.removed_at.is_empty(),
        "placement B removal must succeed"
    );
    let (status, removed_at): (String, Option<String>) = sqlx::query_as(
        "SELECT o.status, n.removed_at FROM operations o, nodes n \
         WHERE o.operation_id = ? AND n.node_id = ?",
    )
    .bind(op_id)
    .bind(pinned)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Succeeded");
    assert!(removed_at.is_none());

    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-rs-unfenced-a", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed);
    assert_eq!(
        pinned_outcome.in_flight_operations,
        vec![op_id.to_string()],
        "removing pinned A must enforce the unfenced start/power guard"
    );
    assert!(pinned_outcome.removed_at.is_empty());
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
            .bind(pinned)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());
    let status: String = sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
        .bind(op_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "Succeeded");
}

async fn read_volume_snapshot_marker_for_test(
    pool: &StorePool,
    volume_id: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT snapshot_op, snapshot_name, snapshot_operation_id \
         FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// #1249 review: queued bounded snapshot-family volume operations pinned to A
/// follow A after the volume's home node moves to B, and their snapshot
/// markers are cleared only when the pinned node is removed. The unpinned
/// SnapshotVolume still follows the volume home.
#[tokio::test]
async fn tombstone_node_pins_volume_snapshot_family_to_dispatch_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-vol-snap-pin-a";
    let home = "node-vol-snap-pin-b";
    for node in [pinned, home] {
        seed_removal_node(&pool, node).await;
    }
    let cases = [
        (
            "vol-snap-pin-delete",
            "DeleteVolumeSnapshot",
            "delete",
            "snap-delete",
            "snap-delete",
            "Accepted",
            Some(pinned),
        ),
        (
            "vol-snap-pin-restore",
            "RestoreVolume",
            "restore",
            "snap-restore",
            "snapshot_name=snap-restore",
            "RetryPending",
            Some(pinned),
        ),
        (
            "vol-snap-unpinned",
            "SnapshotVolume",
            "create",
            "snap-create",
            "snap-create",
            "Accepted",
            None,
        ),
    ];
    for (volume_id, operation_type, marker, snapshot_name, correlation, status, dispatch) in cases {
        seed_removal_volume(&pool, volume_id, home).await;
        seed_removal_volume_snapshot_marker(
            &pool,
            volume_id,
            marker,
            snapshot_name,
            &format!("op-{volume_id}"),
        )
        .await;
        seed_removal_op(
            &pool,
            &format!("op-{volume_id}"),
            "volume",
            volume_id,
            operation_type,
            status,
            dispatch,
            Some(correlation),
        )
        .await;
    }

    let home_removal = seed_removal_command(&pool, home, "op-rm-vol-snap-home", 1000).await;
    let home_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&home_removal, None)
        .await
        .unwrap();
    assert!(!home_outcome.already_removed);
    assert!(home_outcome.in_flight_operations.is_empty());
    assert_operation_failed_node_removed(&pool, "op-vol-snap-unpinned").await;
    assert_eq!(
        read_volume_snapshot_marker_for_test(&pool, "vol-snap-unpinned").await,
        (None, None, None),
        "removing the volume home must clear the unpinned SnapshotVolume marker"
    );
    for (volume_id, operation_type, expected_status) in [
        ("vol-snap-pin-delete", "DeleteVolumeSnapshot", "Accepted"),
        ("vol-snap-pin-restore", "RestoreVolume", "RetryPending"),
    ] {
        let (actual_status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(format!("op-{volume_id}"))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual_status, expected_status, "{operation_type}");
        assert_eq!(code, None, "{operation_type}");
        let marker = operation_type == "DeleteVolumeSnapshot";
        let expected_marker = if marker { "delete" } else { "restore" };
        let expected_name = if marker {
            "snap-delete"
        } else {
            "snap-restore"
        };
        assert_eq!(
            read_volume_snapshot_marker_for_test(&pool, volume_id).await,
            (
                Some(expected_marker.to_string()),
                Some(expected_name.to_string()),
                Some(format!("op-{volume_id}"))
            ),
            "{operation_type}: home removal must leave pinned operation marker intact"
        );
    }

    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-vol-snap-pinned", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed);
    assert!(pinned_outcome.in_flight_operations.is_empty());
    for volume_id in ["vol-snap-pin-delete", "vol-snap-pin-restore"] {
        assert_operation_failed_node_removed(&pool, &format!("op-{volume_id}")).await;
        assert_eq!(
            read_volume_snapshot_marker_for_test(&pool, volume_id).await,
            (None, None, None),
            "{volume_id}: removing the pinned node must clear its marker"
        );
    }
}

/// #1249 review: Running DeleteVolumeSnapshot/RestoreVolume operations pinned
/// to A refuse removal of A after the volume's home moves to B; removing B
/// succeeds and leaves them Running.
#[tokio::test]
async fn tombstone_node_refuses_running_pinned_volume_snapshot_family() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let pinned = "node-vol-snap-run-a";
    let home = "node-vol-snap-run-b";
    for node in [pinned, home] {
        seed_removal_node(&pool, node).await;
    }
    let ops = [
        (
            "op-vol-run-delete",
            "vol-run-delete",
            "DeleteVolumeSnapshot",
        ),
        ("op-vol-run-restore", "vol-run-restore", "RestoreVolume"),
    ];
    for (op_id, volume_id, operation_type) in ops {
        seed_removal_volume(&pool, volume_id, home).await;
        seed_removal_op(
            &pool,
            op_id,
            "volume",
            volume_id,
            operation_type,
            "Running",
            Some(pinned),
            None,
        )
        .await;
    }

    let home_removal = seed_removal_command(&pool, home, "op-rm-vol-run-home", 1000).await;
    let home_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&home_removal, None)
        .await
        .unwrap();
    assert!(!home_outcome.already_removed);
    assert!(home_outcome.in_flight_operations.is_empty());
    for (op_id, _, _) in ops {
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Running", "{op_id}");
    }

    let pinned_removal = seed_removal_command(&pool, pinned, "op-rm-vol-run-pinned", 2000).await;
    let pinned_outcome = NodeRepository::new(pool.clone())
        .tombstone_node(&pinned_removal, None)
        .await
        .unwrap();
    assert!(!pinned_outcome.already_removed);
    assert_eq!(
        pinned_outcome.in_flight_operations,
        vec![
            "op-vol-run-delete".to_string(),
            "op-vol-run-restore".to_string(),
        ]
    );
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = ?")
            .bind(pinned)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(removed_at.is_none());
    for (op_id, _, _) in ops {
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = ?")
                .bind(op_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Running", "{op_id}");
    }
}

/// #1081 (HIGH): ambiguous non-successful attach/detach attempts are
/// resolved only by a generation-fresh observation. A stale observation
/// must leave the successful-operation baseline intact, for both an
/// attempted detach (baseline attached) and an attempted attach (baseline
/// detached).
#[tokio::test]
async fn ambiguous_attachment_attempts_require_a_fresh_observation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();

    async fn seed_op(
        pool: &StorePool,
        volume_id: &str,
        operation_id: &str,
        operation_type: &str,
        status: &str,
        generation: i64,
        correlation_id: &str,
    ) {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, desired_generation, correlation_id, dispatch_attempts, \
              requested_at, updated_at) \
             VALUES (?, ?, 'Volume', ?, ?, ?, ?, ?, ?, \
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(volume_id)
        .bind(operation_type)
        .bind(status)
        .bind(generation)
        .bind(correlation_id)
        // Every non-successful row here was dispatched (ambiguous);
        // successful rows are the baseline regardless of this counter.
        .bind(i64::from(status != "Succeeded"))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_volume_and_vm(pool: &StorePool, volume_id: &str, vm_id: &str) {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, 'vm')")
            .bind(vm_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
             VALUES (?, 'vol', 1024)",
        )
        .bind(volume_id)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed_observed(
        pool: &StorePool,
        volume_id: &str,
        generation: i64,
        attached_vm_id: Option<&str>,
    ) {
        // Keep the fixture's runtime status consistent with the identity it
        // models: an attached volume names its VM, while a detached volume
        // is authoritatively Available. `Attached` + NULL is now deliberately
        // reserved for the old-agent unknown-identity case (exercised
        // separately through production telemetry).
        sqlx::query(
            "INSERT INTO volume_observed_state \
             (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
             VALUES (?, ?, CASE WHEN ?3 IS NULL THEN 'Available' ELSE 'Attached' END, \
                     'healthy', ?3)",
        )
        .bind(volume_id)
        .bind(generation)
        .bind(attached_vm_id)
        .execute(pool)
        .await
        .unwrap();
    }

    // Case 1: successful attach is the baseline; an attempted detach at
    // gen11 is ambiguous. The gen10 observation is stale relative to it
    // and (wrongly) says detached, so the baseline must win.
    seed_volume_and_vm(&pool, "vol-amb-sym-1", "vm-amb-sym-1").await;
    seed_op(
        &pool,
        "vol-amb-sym-1",
        "op-sym-1-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-1:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-1",
        "op-sym-1-detach",
        "DetachVolume",
        "Failed",
        11,
        "vm=vm-amb-sym-1:force=false",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-1", 10, None).await;

    // Case 2: same history, but the observation is fresh for the ambiguous
    // detach and proves it took effect.
    seed_volume_and_vm(&pool, "vol-amb-sym-2", "vm-amb-sym-2").await;
    seed_op(
        &pool,
        "vol-amb-sym-2",
        "op-sym-2-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-2:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-2",
        "op-sym-2-detach",
        "DetachVolume",
        "Failed",
        11,
        "vm=vm-amb-sym-2:force=false",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-2", 11, None).await;

    // Case 3: successful detach is the baseline; an attempted attach at
    // gen11 is ambiguous. The stale gen10 observation says attached, so
    // the detached baseline must win.
    seed_volume_and_vm(&pool, "vol-amb-sym-3", "vm-amb-sym-3").await;
    seed_op(
        &pool,
        "vol-amb-sym-3",
        "op-sym-3-attach",
        "AttachVolume",
        "Succeeded",
        9,
        "vm=vm-amb-sym-3:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-3",
        "op-sym-3-detach",
        "DetachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-3:force=false",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-3",
        "op-sym-3-reattach",
        "AttachVolume",
        "Stale",
        11,
        "vm=vm-amb-sym-3:prev=",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-3", 10, Some("vm-amb-sym-3")).await;

    // Case 4: same history, but the fresh observation proves the ambiguous
    // attach took effect.
    seed_volume_and_vm(&pool, "vol-amb-sym-4", "vm-amb-sym-4").await;
    seed_op(
        &pool,
        "vol-amb-sym-4",
        "op-sym-4-attach",
        "AttachVolume",
        "Succeeded",
        9,
        "vm=vm-amb-sym-4:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-4",
        "op-sym-4-detach",
        "DetachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-4:force=false",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-4",
        "op-sym-4-reattach",
        "AttachVolume",
        "Stale",
        11,
        "vm=vm-amb-sym-4:prev=",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-4", 11, Some("vm-amb-sym-4")).await;

    // Case 5: two attempted detaches form one same-effect run for the
    // queried VM. The gen11 observation proves the runtime is detached; the
    // later gen12 detach cannot reattach it.
    seed_volume_and_vm(&pool, "vol-amb-sym-5", "vm-amb-sym-5").await;
    seed_op(
        &pool,
        "vol-amb-sym-5",
        "op-sym-5-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-5:prev=",
    )
    .await;
    for (op, generation) in [("op-sym-5-detach-1", 11), ("op-sym-5-detach-2", 12)] {
        seed_op(
            &pool,
            "vol-amb-sym-5",
            op,
            "DetachVolume",
            "Stale",
            generation,
            "vm=vm-amb-sym-5:force=false",
        )
        .await;
    }
    seed_observed(&pool, "vol-amb-sym-5", 11, None).await;

    // Case 6: symmetric same-effect attach run. The gen11 observation proves
    // the runtime is attached; a later same-VM attach cannot detach it.
    seed_volume_and_vm(&pool, "vol-amb-sym-6", "vm-amb-sym-6").await;
    seed_op(
        &pool,
        "vol-amb-sym-6",
        "op-sym-6-detach",
        "DetachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-6:force=false",
    )
    .await;
    for (op, generation) in [("op-sym-6-attach-1", 11), ("op-sym-6-attach-2", 12)] {
        seed_op(
            &pool,
            "vol-amb-sym-6",
            op,
            "AttachVolume",
            "Stale",
            generation,
            "vm=vm-amb-sym-6:prev=",
        )
        .await;
    }
    seed_observed(&pool, "vol-amb-sym-6", 11, Some("vm-amb-sym-6")).await;

    // Case 7: on a shareable volume an attach to another VM is irrelevant to
    // the queried VM. It is skipped; the gen11 detach of the queried VM is
    // the ambiguous run, and the fresh gen11 observation proves detachment.
    seed_volume_and_vm(&pool, "vol-amb-sym-7", "vm-amb-sym-7").await;
    seed_op(
        &pool,
        "vol-amb-sym-7",
        "op-sym-7-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-7:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-7",
        "op-sym-7-detach",
        "DetachVolume",
        "Stale",
        11,
        "vm=vm-amb-sym-7:force=false",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-7",
        "op-sym-7-attach-other",
        "AttachVolume",
        "Stale",
        12,
        "vm=vm-other:prev=",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-7", 11, None).await;

    // Case 8: an observation older than the same-effect run must not
    // override the successful baseline, even if its state matches the run.
    seed_volume_and_vm(&pool, "vol-amb-sym-8", "vm-amb-sym-8").await;
    seed_op(
        &pool,
        "vol-amb-sym-8",
        "op-sym-8-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-8:prev=",
    )
    .await;
    for (op, generation) in [("op-sym-8-detach-1", 11), ("op-sym-8-detach-2", 12)] {
        seed_op(
            &pool,
            "vol-amb-sym-8",
            op,
            "DetachVolume",
            "Stale",
            generation,
            "vm=vm-amb-sym-8:force=false",
        )
        .await;
    }
    seed_observed(&pool, "vol-amb-sym-8", 10, Some("vm-amb-sym-8")).await;

    // Case 9: the newest run has the opposite effect from the older
    // ambiguous attempt. Only the newest same-effect run is covered by the
    // observation; a gen11 observation cannot resolve the gen12 detach, so
    // the successful attached baseline wins.
    seed_volume_and_vm(&pool, "vol-amb-sym-9", "vm-amb-sym-9").await;
    seed_op(
        &pool,
        "vol-amb-sym-9",
        "op-sym-9-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-9:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-9",
        "op-sym-9-attach-ambiguous",
        "AttachVolume",
        "Stale",
        11,
        "vm=vm-amb-sym-9:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-9",
        "op-sym-9-detach",
        "DetachVolume",
        "Stale",
        12,
        "vm=vm-amb-sym-9:force=false",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-9", 11, None).await;

    // Case 10: an attach without a parseable vm= correlation has unknown
    // effect. It must not be treated as an attach to another VM (which would
    // join the detach run); fail closed to the successful attached baseline.
    seed_volume_and_vm(&pool, "vol-amb-sym-10", "vm-amb-sym-10").await;
    seed_op(
        &pool,
        "vol-amb-sym-10",
        "op-sym-10-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-10:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-10",
        "op-sym-10-detach",
        "DetachVolume",
        "Stale",
        11,
        "vm=vm-amb-sym-10:force=false",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-10",
        "op-sym-10-unknown-attach",
        "AttachVolume",
        "Stale",
        12,
        "prev=",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-10", 11, None).await;

    // Case 11: the unknown correlation is older than a known same-effect
    // run. It breaks that run instead of extending it; the gen11 observation
    // does not cover the known gen12 detach, so the baseline wins.
    seed_volume_and_vm(&pool, "vol-amb-sym-11", "vm-amb-sym-11").await;
    seed_op(
        &pool,
        "vol-amb-sym-11",
        "op-sym-11-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-11:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-11",
        "op-sym-11-unknown-attach",
        "AttachVolume",
        "Stale",
        11,
        "prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-11",
        "op-sym-11-detach",
        "DetachVolume",
        "Stale",
        12,
        "vm=vm-amb-sym-11:force=false",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-11", 11, None).await;

    // Case 12: a fresh scalar observation naming a different VM is
    // inconclusive for the queried VM, not proof of detachment. The
    // successful attach baseline must stand.
    seed_volume_and_vm(&pool, "vol-amb-sym-12", "vm-amb-sym-12").await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-amb-sym-12-other', 'vm')")
        .execute(&pool)
        .await
        .unwrap();
    seed_op(
        &pool,
        "vol-amb-sym-12",
        "op-sym-12-attach",
        "AttachVolume",
        "Succeeded",
        10,
        "vm=vm-amb-sym-12:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-12",
        "op-sym-12-ambiguous",
        "AttachVolume",
        "Failed",
        11,
        "vm=vm-amb-sym-12:prev=",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-12", 11, Some("vm-amb-sym-12-other")).await;

    // Case 13: an older attach to another VM must not extend the newer
    // same-VM detach run. The observation at gen10 is stale for the gen11
    // detach, so the successful attach baseline stands.
    seed_volume_and_vm(&pool, "vol-amb-sym-13", "vm-amb-sym-13").await;
    seed_op(
        &pool,
        "vol-amb-sym-13",
        "op-sym-13-attach",
        "AttachVolume",
        "Succeeded",
        9,
        "vm=vm-amb-sym-13:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-13",
        "op-sym-13-attach-other",
        "AttachVolume",
        "Failed",
        10,
        "vm=vm-other:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-13",
        "op-sym-13-detach",
        "DetachVolume",
        "Failed",
        11,
        "vm=vm-amb-sym-13:force=false",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-13", 10, None).await;

    // Case 14: a detach of another VM is likewise irrelevant. It must not
    // extend the same-VM detach run and make the gen10 observation fresh.
    seed_volume_and_vm(&pool, "vol-amb-sym-14", "vm-amb-sym-14").await;
    seed_op(
        &pool,
        "vol-amb-sym-14",
        "op-sym-14-attach",
        "AttachVolume",
        "Succeeded",
        9,
        "vm=vm-amb-sym-14:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-14",
        "op-sym-14-detach-other",
        "DetachVolume",
        "Failed",
        10,
        "vm=vm-other:force=false",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-14",
        "op-sym-14-detach",
        "DetachVolume",
        "Failed",
        11,
        "vm=vm-amb-sym-14:force=false",
    )
    .await;
    seed_observed(&pool, "vol-amb-sym-14", 10, None).await;

    // Case 15: the observation covers the older member of a same-effect
    // detach run but not the newest one. It shows the attachment the older
    // detach left behind; the newer detach may have removed it afterwards,
    // so the successful detached baseline wins.
    seed_volume_and_vm(&pool, "vol-amb-sym-15", "vm-amb-sym-15").await;
    seed_op(
        &pool,
        "vol-amb-sym-15",
        "op-sym-15-attach",
        "AttachVolume",
        "Succeeded",
        8,
        "vm=vm-amb-sym-15:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-15",
        "op-sym-15-detach",
        "DetachVolume",
        "Succeeded",
        9,
        "vm=vm-amb-sym-15:force=false",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-15",
        "op-sym-15-reattach-ambiguous",
        "AttachVolume",
        "Failed",
        10,
        "vm=vm-amb-sym-15:prev=",
    )
    .await;
    for (op, generation) in [
        ("op-sym-15-detach-ambiguous-1", 11),
        ("op-sym-15-detach-ambiguous-2", 12),
    ] {
        seed_op(
            &pool,
            "vol-amb-sym-15",
            op,
            "DetachVolume",
            "Failed",
            generation,
            "vm=vm-amb-sym-15:force=false",
        )
        .await;
    }
    seed_observed(&pool, "vol-amb-sym-15", 11, Some("vm-amb-sym-15")).await;

    // Case 16: symmetric attach-run case. The gen11 observation predates the
    // newest same-VM attach and does not show its effect, so it cannot prove
    // the queried VM remained detached; the successful attach baseline wins.
    seed_volume_and_vm(&pool, "vol-amb-sym-16", "vm-amb-sym-16").await;
    seed_op(
        &pool,
        "vol-amb-sym-16",
        "op-sym-16-attach",
        "AttachVolume",
        "Succeeded",
        9,
        "vm=vm-amb-sym-16:prev=",
    )
    .await;
    seed_op(
        &pool,
        "vol-amb-sym-16",
        "op-sym-16-detach-ambiguous",
        "DetachVolume",
        "Failed",
        10,
        "vm=vm-amb-sym-16:force=false",
    )
    .await;
    for (op, generation) in [
        ("op-sym-16-attach-ambiguous-1", 11),
        ("op-sym-16-attach-ambiguous-2", 12),
    ] {
        seed_op(
            &pool,
            "vol-amb-sym-16",
            op,
            "AttachVolume",
            "Failed",
            generation,
            "vm=vm-amb-sym-16:prev=",
        )
        .await;
    }
    seed_observed(&pool, "vol-amb-sym-16", 11, None).await;

    let mut conn = pool.acquire().await.unwrap();
    for (volume_id, vm_id, expected, label) in [
        ("vol-amb-sym-1", "vm-amb-sym-1", true, "stale detach"),
        ("vol-amb-sym-2", "vm-amb-sym-2", false, "fresh detach"),
        ("vol-amb-sym-3", "vm-amb-sym-3", false, "stale attach"),
        ("vol-amb-sym-4", "vm-amb-sym-4", true, "fresh attach"),
        (
            "vol-amb-sym-5",
            "vm-amb-sym-5",
            false,
            "same-effect detach run",
        ),
        (
            "vol-amb-sym-6",
            "vm-amb-sym-6",
            true,
            "same-effect attach run",
        ),
        (
            "vol-amb-sym-7",
            "vm-amb-sym-7",
            false,
            "attach-other joins detach effect run",
        ),
        (
            "vol-amb-sym-8",
            "vm-amb-sym-8",
            true,
            "run older than observation falls back to baseline",
        ),
        (
            "vol-amb-sym-9",
            "vm-amb-sym-9",
            true,
            "opposite-effect attempt breaks the run",
        ),
        (
            "vol-amb-sym-10",
            "vm-amb-sym-10",
            true,
            "unknown newest attach correlation fails closed",
        ),
        (
            "vol-amb-sym-11",
            "vm-amb-sym-11",
            true,
            "unknown older correlation breaks the run",
        ),
        (
            "vol-amb-sym-12",
            "vm-amb-sym-12",
            true,
            "scalar observation of another VM is inconclusive",
        ),
        (
            "vol-amb-sym-13",
            "vm-amb-sym-13",
            true,
            "older attach-other does not extend the detach run",
        ),
        (
            "vol-amb-sym-14",
            "vm-amb-sym-14",
            true,
            "older detach-other does not extend the detach run",
        ),
        (
            "vol-amb-sym-15",
            "vm-amb-sym-15",
            false,
            "partial-run observation of the opposite effect falls back to baseline",
        ),
        (
            "vol-amb-sym-16",
            "vm-amb-sym-16",
            true,
            "partial-run observation of the opposite attach effect falls back to baseline",
        ),
    ] {
        let established = volume_attachment_established_in(
            &mut conn,
            volume_id,
            vm_id,
            "op-sym-current-detach",
            13,
        )
        .await
        .unwrap();
        assert_eq!(established, expected, "{label} case");
    }
}

/// #1081: on a shareable volume, successful attach/detach operations for
/// another VM must not disestablish the queried VM. Two successful attaches
/// are both live, and a later successful detach of vm-b leaves vm-a alone, so
/// a failed detach of vm-a must restore vm-a.
#[tokio::test]
async fn failed_detach_restores_vm_a_when_volume_is_also_attached_to_vm_b() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for vm in ["vm-multi-base-a", "vm-multi-base-b"] {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, 'vm')")
            .bind(vm)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-multi-base', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-multi-base', 4, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (operation_id, generation, vm) in [
        ("op-multi-base-a", 1, "vm-multi-base-a"),
        ("op-multi-base-b", 2, "vm-multi-base-b"),
    ] {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, desired_generation, correlation_id, dispatch_attempts, \
              requested_at, updated_at) \
             VALUES (?, ?, 'Volume', 'vol-multi-base', 'AttachVolume', 'Succeeded', \
                     ?, ?, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(generation)
        .bind(format!("vm={vm}:prev="))
        .execute(&pool)
        .await
        .unwrap();
    }
    // Detaching B is irrelevant to A's still-live attachment.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_attempts, \
          requested_at, updated_at) \
         VALUES ('op-multi-base-detach-b', 'idem-op-multi-base-detach-b', 'Volume', \
                 'vol-multi-base', 'DetachVolume', 'Succeeded', 3, \
                 'vm=vm-multi-base-b:force=false', 1, \
                 '2026-01-01T00:00:01Z', '2026-01-01T00:00:01Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, requested_at, updated_at) \
         VALUES ('op-multi-base-detach-a', 'idem-op-multi-base-detach-a', 'Volume', \
                 'vol-multi-base', 'DetachVolume', 'Accepted', 4, \
                 'vm=vm-multi-base-a:force=false', \
                 '2026-01-01T00:00:01Z', '2026-01-01T00:00:01Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let target =
        volume_topology_revert_target("DetachVolume", Some("vm=vm-multi-base-a:force=false"))
            .unwrap();
    let revert = VolumeTopologyRevert {
        volume_id: "vol-multi-base",
        desired_generation: 4,
        attached_vm_id: target,
    };
    let done = OperationRepository::new(pool.clone())
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-multi-base-detach-a").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("REVIEW_FAILURE".into()),
                error_message: Some("failed before RPC".into()),
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 5_000,
            },
            "DetachVolume",
            "vol-multi-base",
            None,
            TerminalStatusGuard::ActiveOnly,
            Some(&revert),
        )
        .await
        .unwrap();
    assert!(done.status_applied);
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-multi-base'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-multi-base-a"),
        "successful attach/detach for vm-b must not disestablish the still-live vm-a"
    );
}

/// #1081: the same multi-VM baseline rule must hold on the node-removal
/// terminalization path.
#[tokio::test]
async fn tombstone_node_restores_vm_a_when_volume_is_also_attached_to_vm_b() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-multi-base', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for vm in ["vm-rm-multi-base-a", "vm-rm-multi-base-b"] {
        sqlx::query(
            "INSERT INTO vms (vm_id, node_id, display_name) \
             VALUES (?, 'node-multi-base', 'vm')",
        )
        .bind(vm)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-rm-multi-base', 'node-multi-base', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-rm-multi-base', 3, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (operation_id, generation, vm) in [
        ("op-rm-multi-base-a", 1, "vm-rm-multi-base-a"),
        ("op-rm-multi-base-b", 2, "vm-rm-multi-base-b"),
    ] {
        sqlx::query(
            "INSERT INTO operations \
             (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
              status, desired_generation, correlation_id, dispatch_attempts, \
              requested_at, updated_at) \
             VALUES (?, ?, 'Volume', 'vol-rm-multi-base', 'AttachVolume', 'Succeeded', \
                     ?, ?, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(operation_id)
        .bind(format!("idem-{operation_id}"))
        .bind(generation)
        .bind(format!("vm={vm}:prev="))
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          requested_at, updated_at) \
         VALUES ('op-rm-multi-base-detach-a', 'idem-op-rm-multi-base-detach-a', 'Volume', \
                 'vol-rm-multi-base', 'DetachVolume', 'Accepted', 3, \
                 'vm=vm-rm-multi-base-a:force=false', 'node-multi-base', \
                 '2026-01-01T00:00:01Z', '2026-01-01T00:00:01Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-rm-multi-base-remove', 'RemoveNode:node-multi-base:op-rm-multi-base-remove', \
                 'Node', 'node-multi-base', 'RemoveNode', 'Pending')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-multi-base").unwrap(),
                operation_id: "op-rm-multi-base-remove".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2_000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(outcome.in_flight_operations.is_empty());

    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations \
         WHERE operation_id = 'op-rm-multi-base-detach-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state \
         WHERE volume_id = 'vol-rm-multi-base'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-rm-multi-base-a"),
        "node removal must not disestablish vm-a because vm-b is also attached"
    );
}

/// #1081 (HIGH): node removal must not let an ambiguous attempted detach
/// suppress restoration of the attachment established by a successful
/// attach. The stale observation (generation older than the ambiguous
/// attempt, and claiming the volume is detached) must not override the
/// successful baseline either.
#[tokio::test]
async fn tombstone_node_ignores_ambiguous_detach_and_stale_observation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-rm-amb-home", "node-rm-amb-vm"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-rm-amb', 'node-rm-amb-vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-rm-amb', 'node-rm-amb-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-rm-amb', 12, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    // The successful attach establishes vm-rm-amb at generation 10.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          requested_at, updated_at) \
         VALUES ('op-rm-amb-attach', 'idem-op-rm-amb-attach', 'Volume', \
                 'vol-rm-amb', 'AttachVolume', 'Succeeded', 10, \
                 'vm=vm-rm-amb:prev=', 'node-rm-amb-vm', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // A later detach was attempted (dispatch_attempts = 1) but ended Stale.
    // It may or may not have reached the runtime; it is not a successful
    // detach and cannot disestablish the successful attach.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          dispatch_attempts, requested_at, updated_at) \
         VALUES ('op-rm-amb-stale-detach', 'idem-op-rm-amb-stale-detach', 'Volume', \
                 'vol-rm-amb', 'DetachVolume', 'Stale', 11, \
                 'vm=vm-rm-amb:force=false', 'node-rm-amb-vm', 1, \
                 '2026-01-01T00:00:01Z', '2026-01-01T00:00:01Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // The observation predates the ambiguous attempt and says detached.
    // It is stale relative to generation 11 and must not override the
    // successful gen10 attach baseline.
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, health_status, attached_vm_id) \
         VALUES ('vol-rm-amb', 10, 'Detached', 'healthy', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    // The queued detach that node removal is about to terminalize.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          requested_at, updated_at) \
         VALUES ('op-rm-amb-detach', 'idem-op-rm-amb-detach', 'Volume', \
                 'vol-rm-amb', 'DetachVolume', 'Accepted', 12, \
                 'vm=vm-rm-amb:force=false', 'node-rm-amb-vm', \
                 '2026-01-01T00:00:02Z', '2026-01-01T00:00:02Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-rm-amb-remove', 'RemoveNode:node-rm-amb-vm:op-rm-amb-remove', \
                 'Node', 'node-rm-amb-vm', 'RemoveNode', 'Pending')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-rm-amb-vm").unwrap(),
                operation_id: "op-rm-amb-remove".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(outcome.in_flight_operations.is_empty());

    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-amb-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state WHERE volume_id = 'vol-rm-amb'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached.as_deref(),
        Some("vm-rm-amb"),
        "an ambiguous attempted detach and a stale observation must not \
         suppress restoration of the live attachment"
    );
}

/// #1081 (HIGH): node removal terminalizes a queued detach whose attachment
/// was never established. The attach was queued but never dispatched
/// (`dispatch_attempts = 0`) when the detach superseded it; the removal must
/// not recreate the phantom attachment.
#[tokio::test]
async fn tombstone_node_does_not_restore_an_unestablished_detach_attachment() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-rm-unestablished-home", "node-rm-unestablished-vm"] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')",
        )
        .bind(node)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-rm-unestablished', 'node-rm-unestablished-vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-rm-unestablished', 'node-rm-unestablished-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-rm-unestablished', 12, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let op_repo = OperationRepository::new(pool.clone());
    let attach = OperationCreateInput {
        operation_id: OperationId::new("op-rm-unestablished-attach").unwrap(),
        idempotency_key: "AttachVolume:vol-rm-unestablished:11:vm=vm-rm-unestablished".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-rm-unestablished").unwrap()),
        operation_type: "AttachVolume".into(),
        status: OperationStatus::Accepted,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(11)),
        observed_generation: None,
        correlation_id: Some("vm=vm-rm-unestablished:prev=".into()),
        requested_unix_ms: 1000,
    };
    op_repo
        .create_or_get_for_node_and_dispatch(
            &attach,
            "node-rm-unestablished-vm",
            "node-rm-unestablished-vm",
        )
        .await
        .unwrap();
    let detach = OperationCreateInput {
        operation_id: OperationId::new("op-rm-unestablished-detach").unwrap(),
        idempotency_key: "DetachVolume:vol-rm-unestablished:12:vm=vm-rm-unestablished".into(),
        resource_kind: ResourceKind::Volume,
        resource_id: Some(ResourceId::new("vol-rm-unestablished").unwrap()),
        operation_type: "DetachVolume".into(),
        status: OperationStatus::Accepted,
        requested_by: None,
        updated_by: None,
        desired_generation: Some(Generation::new(12)),
        observed_generation: None,
        correlation_id: Some("vm=vm-rm-unestablished:force=false".into()),
        requested_unix_ms: 1000,
    };
    op_repo
        .create_or_get_for_node_and_dispatch(
            &detach,
            "node-rm-unestablished-vm",
            "node-rm-unestablished-vm",
        )
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-rm-unestablished', 'RemoveNode:node-rm-unestablished-vm:op-rm-unestablished', \
                 'Node', 'node-rm-unestablished-vm', 'RemoveNode', 'Pending')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-rm-unestablished-vm").unwrap(),
                operation_id: "op-rm-unestablished".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    assert!(outcome.in_flight_operations.is_empty());

    for op in ["op-rm-unestablished-attach", "op-rm-unestablished-detach"] {
        let (status, code): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
                .bind(op)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Failed");
        assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
    }
    let attached: Option<String> = sqlx::query_scalar(
        "SELECT attached_vm_id FROM volume_desired_state \
         WHERE volume_id = 'vol-rm-unestablished'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        attached, None,
        "node removal must not recreate the never-established attachment"
    );
}

/// #1081: 0096 is additive. A database populated through 0095 keeps its
/// operation rows and gains a nullable `dispatch_node_id` whose legacy value
/// is NULL (legacy claim-time node resolution).
#[tokio::test]
async fn migration_0096_adds_nullable_dispatch_node_to_existing_operations() {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    const PRE_0096_CEILING: u64 = 95;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > PRE_0096_CEILING {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join("dispatch-node.db").display());
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0096 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0095");
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, status) \
         VALUES ('op-pre-0096', 'idem-pre-0096', 'Volume', 'vol-pre-0096', \
                 'AttachVolume', 'Accepted')",
    )
    .execute(&pool)
    .await
    .expect("seed pre-0096 operation");

    crate::migrator(None)
        .await
        .expect("full migrator")
        .run(&pool)
        .await
        .expect("apply 0096 to a populated database");

    let dispatch: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_id = 'op-pre-0096'",
    )
    .fetch_one(&pool)
    .await
    .expect("0096 must add dispatch_node_id");
    assert_eq!(dispatch, None, "legacy rows keep NULL dispatch targets");

    sqlx::query(
        "UPDATE operations SET dispatch_node_id = 'node-new' \
         WHERE operation_id = 'op-pre-0096'",
    )
    .execute(&pool)
    .await
    .expect("the new column must be writable and nullable");
    let dispatch: Option<String> = sqlx::query_scalar(
        "SELECT dispatch_node_id FROM operations WHERE operation_id = 'op-pre-0096'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(dispatch.as_deref(), Some("node-new"));
}

/// #1081: 0097 is additive. A database populated through 0096 keeps its
/// desired-state rows and gains a nullable `attachment_operation_id` whose
/// legacy value is NULL (no operation-specific evidence).
#[tokio::test]
async fn migration_0097_adds_nullable_attachment_operation_to_existing_desired_state() {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    const PRE_0097_CEILING: u64 = 96;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > PRE_0097_CEILING {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!(
        "sqlite://{}",
        dir.path().join("attachment-operation.db").display()
    );
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0097 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0096");
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-a', 'vm')")
        .execute(&pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
         VALUES ('vol-pre-0097', 'vol', 1024)",
    )
    .execute(&pool)
    .await
    .expect("seed volume");
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-pre-0097', 7, 'Attached', 'vm-a')",
    )
    .execute(&pool)
    .await
    .expect("seed pre-0097 desired state");

    crate::migrator(None)
        .await
        .expect("full migrator")
        .run(&pool)
        .await
        .expect("apply 0097 to a populated database");

    let marker: Option<String> = sqlx::query_scalar(
        "SELECT attachment_operation_id FROM volume_desired_state \
         WHERE volume_id = 'vol-pre-0097'",
    )
    .fetch_one(&pool)
    .await
    .expect("0097 must add attachment_operation_id");
    assert_eq!(marker, None, "legacy rows carry no operation evidence");

    sqlx::query(
        "UPDATE volume_desired_state SET attachment_operation_id = 'op-attach' \
         WHERE volume_id = 'vol-pre-0097'",
    )
    .execute(&pool)
    .await
    .expect("the new column must be writable and nullable");
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT attachment_operation_id FROM volume_desired_state \
         WHERE volume_id = 'vol-pre-0097'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(marker.as_deref(), Some("op-attach"));
}

// ── #1081 independent-review regressions: operation-owned topology revert ──

async fn review1081_seed_volume(pool: &StorePool, volume_id: &str, node_id: &str, vm_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, 'host', 'host')")
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, 'vm')")
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES (?, ?, 'vol', 1024, 'nfs')",
    )
    .bind(volume_id)
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
async fn review1081_seed_attachment_op(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    volume_id: &str,
    status: &str,
    generation: i64,
    dispatch_node_id: Option<&str>,
    correlation_id: &str,
    dispatch_attempts: i64,
) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, dispatch_attempts, \
          requested_at, updated_at) \
         VALUES (?, ?, 'Volume', ?, ?, ?, ?, ?, ?, ?, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(volume_id)
    .bind(operation_type)
    .bind(status)
    .bind(generation)
    .bind(correlation_id)
    .bind(dispatch_node_id)
    .bind(dispatch_attempts)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_terminal(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    volume_id: &str,
    desired_generation: i64,
) {
    let correlation: String =
        sqlx::query_scalar("SELECT correlation_id FROM operations WHERE operation_id = ?")
            .bind(operation_id)
            .fetch_one(pool)
            .await
            .unwrap();
    let target = volume_topology_revert_target(operation_type, Some(&correlation)).unwrap();
    let revert = VolumeTopologyRevert {
        volume_id,
        desired_generation,
        attached_vm_id: target,
    };
    let done = OperationRepository::new(pool.clone())
        .complete_terminal_and_clear_snapshot_intent(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(operation_id).unwrap(),
                status: chv_controlplane_types::domain::OperationStatus::Failed,
                error_code: Some("TEST_FAILURE".into()),
                error_message: Some("terminal failure".into()),
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 2_000,
            },
            operation_type,
            volume_id,
            None,
            TerminalStatusGuard::ActiveOnly,
            Some(&revert),
        )
        .await
        .unwrap();
    assert!(done.status_applied);
}

async fn review1081_desired(
    pool: &StorePool,
    volume_id: &str,
) -> (i64, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT desired_generation, attached_vm_id, attachment_operation_id \
         FROM volume_desired_state WHERE volume_id = ?",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A sibling resize advances the shared desired generation while preserving
/// the attachment operation marker. The failed attach must still revert its
/// optimistic pointer through that marker.
#[tokio::test]
async fn failed_attach_revert_uses_operation_marker_after_sibling_resize() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_volume(
        &pool,
        "vol-marker-attach",
        "node-marker-attach",
        "vm-marker-a",
    )
    .await;
    let desired = DesiredStateRepository::new(pool.clone());
    let volume = ResourceId::new("vol-marker-attach").unwrap();
    let vm = ResourceId::new("vm-marker-a").unwrap();

    desired
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: volume.clone(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                attached_vm_id: Some(vm),
                attachment_operation_id: Some("op-marker-attach".into()),
                requested_unix_ms: 1,
            },
            None,
        )
        .await
        .unwrap();
    desired
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: volume,
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                resize_to_bytes: Some(2_048),
                resize_operation_id: None,
                requested_unix_ms: 2,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        review1081_desired(&pool, "vol-marker-attach").await,
        (
            3,
            Some("vm-marker-a".into()),
            Some("op-marker-attach".into())
        )
    );
    review1081_seed_attachment_op(
        &pool,
        "op-marker-attach",
        "AttachVolume",
        "vol-marker-attach",
        "RetryPending",
        2,
        Some("node-marker-attach"),
        "vm=vm-marker-a:prev=",
        0,
    )
    .await;

    review1081_terminal(
        &pool,
        "op-marker-attach",
        "AttachVolume",
        "vol-marker-attach",
        2,
    )
    .await;

    assert_eq!(
        review1081_desired(&pool, "vol-marker-attach").await,
        (3, None, Some("op-marker-attach".into())),
        "the marker must let the failed attach revert through the resize generation"
    );
}

/// A failed detach must restore its established attachment through a sibling
/// resize using the detach operation's marker.
#[tokio::test]
async fn failed_detach_revert_uses_operation_marker_after_sibling_resize() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_volume(
        &pool,
        "vol-marker-detach",
        "node-marker-detach",
        "vm-marker-d",
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-marker-detach-baseline",
        "AttachVolume",
        "vol-marker-detach",
        "Succeeded",
        1,
        Some("node-marker-detach"),
        "vm=vm-marker-d:prev=",
        1,
    )
    .await;
    let desired = DesiredStateRepository::new(pool.clone());
    let volume = ResourceId::new("vol-marker-detach").unwrap();

    desired
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: volume.clone(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                attached_vm_id: None,
                attachment_operation_id: Some("op-marker-detach".into()),
                requested_unix_ms: 1,
            },
            None,
        )
        .await
        .unwrap();
    desired
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: volume,
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                resize_to_bytes: Some(2_048),
                resize_operation_id: None,
                requested_unix_ms: 2,
            },
            None,
        )
        .await
        .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-marker-detach",
        "DetachVolume",
        "vol-marker-detach",
        "RetryPending",
        2,
        Some("node-marker-detach"),
        "vm=vm-marker-d:force=false",
        0,
    )
    .await;

    review1081_terminal(
        &pool,
        "op-marker-detach",
        "DetachVolume",
        "vol-marker-detach",
        2,
    )
    .await;

    assert_eq!(
        review1081_desired(&pool, "vol-marker-detach").await,
        (
            3,
            Some("vm-marker-d".into()),
            Some("op-marker-detach".into())
        ),
        "the marker must let the failed detach restore through the resize generation"
    );
}

/// The marker is also the ownership fence: an older terminal failure must not
/// overwrite a later attachment accept, even at the same generation.
#[tokio::test]
async fn failed_attach_revert_does_not_clobber_later_attachment_marker() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_volume(
        &pool,
        "vol-marker-later",
        "node-marker-later",
        "vm-marker-old",
    )
    .await;
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-marker-new', 'node-marker-later', 'vm')")
        .execute(&pool)
        .await
        .unwrap();
    let desired = DesiredStateRepository::new(pool.clone());
    let volume = ResourceId::new("vol-marker-later").unwrap();
    for (vm, marker) in [
        ("vm-marker-old", "op-marker-old"),
        ("vm-marker-new", "op-marker-new"),
    ] {
        desired
            .set_volume_attachment(
                &VolumeAttachmentPatchInput {
                    volume_id: volume.clone(),
                    desired_generation: Generation::new(2),
                    desired_status: None,
                    requested_by: None,
                    updated_by: None,
                    attached_vm_id: Some(ResourceId::new(vm).unwrap()),
                    attachment_operation_id: Some(marker.into()),
                    requested_unix_ms: 1,
                },
                None,
            )
            .await
            .unwrap();
    }
    review1081_seed_attachment_op(
        &pool,
        "op-marker-old",
        "AttachVolume",
        "vol-marker-later",
        "RetryPending",
        2,
        Some("node-marker-later"),
        "vm=vm-marker-old:prev=",
        0,
    )
    .await;

    review1081_terminal(
        &pool,
        "op-marker-old",
        "AttachVolume",
        "vol-marker-later",
        2,
    )
    .await;

    assert_eq!(
        review1081_desired(&pool, "vol-marker-later").await,
        (
            2,
            Some("vm-marker-new".into()),
            Some("op-marker-new".into())
        ),
        "the old operation must not steal the later attachment's pointer or marker"
    );
}

/// Node removal uses the same operation-owned CAS for a failed attach after a
/// sibling resize.
#[tokio::test]
async fn tombstone_node_failed_attach_uses_operation_marker_after_sibling_resize() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_volume(
        &pool,
        "vol-rm-marker-a",
        "node-rm-marker-a",
        "vm-rm-marker-a",
    )
    .await;
    let desired = DesiredStateRepository::new(pool.clone());
    let volume = ResourceId::new("vol-rm-marker-a").unwrap();
    desired
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: volume.clone(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                attached_vm_id: Some(ResourceId::new("vm-rm-marker-a").unwrap()),
                attachment_operation_id: Some("op-rm-marker-a".into()),
                requested_unix_ms: 1,
            },
            None,
        )
        .await
        .unwrap();
    desired
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: volume,
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                resize_to_bytes: Some(2_048),
                resize_operation_id: None,
                requested_unix_ms: 2,
            },
            None,
        )
        .await
        .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-rm-marker-a",
        "AttachVolume",
        "vol-rm-marker-a",
        "Accepted",
        2,
        Some("node-rm-marker-a"),
        "vm=vm-rm-marker-a:prev=",
        0,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-rm-marker-a-remove",
        "RemoveNode",
        "node-rm-marker-a",
        "Pending",
        0,
        None,
        "",
        0,
    )
    .await;
    sqlx::query(
        "UPDATE operations SET resource_kind = 'Node' WHERE operation_id = 'op-rm-marker-a-remove'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-rm-marker-a").unwrap(),
                operation_id: "op-rm-marker-a-remove".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2_000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-rm-marker-a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(
        review1081_desired(&pool, "vol-rm-marker-a").await,
        (3, None, Some("op-rm-marker-a".into())),
        "node removal must apply the same marker-owned revert as terminal completion"
    );
}

/// Node removal uses the same operation-owned CAS for a failed detach after a
/// sibling resize.
#[tokio::test]
async fn tombstone_node_failed_detach_uses_operation_marker_after_sibling_resize() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_volume(
        &pool,
        "vol-rm-marker-d",
        "node-rm-marker-d",
        "vm-rm-marker-d",
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-rm-marker-d-baseline",
        "AttachVolume",
        "vol-rm-marker-d",
        "Succeeded",
        1,
        Some("node-rm-marker-d"),
        "vm=vm-rm-marker-d:prev=",
        1,
    )
    .await;
    let desired = DesiredStateRepository::new(pool.clone());
    let volume = ResourceId::new("vol-rm-marker-d").unwrap();
    desired
        .set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: volume.clone(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                attached_vm_id: None,
                attachment_operation_id: Some("op-rm-marker-d".into()),
                requested_unix_ms: 1,
            },
            None,
        )
        .await
        .unwrap();
    desired
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: volume,
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: None,
                updated_by: None,
                resize_to_bytes: Some(2_048),
                resize_operation_id: None,
                requested_unix_ms: 2,
            },
            None,
        )
        .await
        .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-rm-marker-d",
        "DetachVolume",
        "vol-rm-marker-d",
        "Accepted",
        2,
        Some("node-rm-marker-d"),
        "vm=vm-rm-marker-d:force=false",
        0,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-rm-marker-d-remove",
        "RemoveNode",
        "node-rm-marker-d",
        "Pending",
        0,
        None,
        "",
        0,
    )
    .await;
    sqlx::query(
        "UPDATE operations SET resource_kind = 'Node' WHERE operation_id = 'op-rm-marker-d-remove'",
    )
    .execute(&pool)
    .await
    .unwrap();

    let outcome = NodeRepository::new(pool.clone())
        .tombstone_node(
            &NodeRemovalInput {
                node_id: NodeId::new("node-rm-marker-d").unwrap(),
                operation_id: "op-rm-marker-d-remove".into(),
                reason: "retire".into(),
                removed_by: None,
                removed_unix_ms: 2_000,
            },
            None,
        )
        .await
        .unwrap();
    assert!(!outcome.already_removed);
    let status: String =
        sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-rm-marker-d'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(
        review1081_desired(&pool, "vol-rm-marker-d").await,
        (
            3,
            Some("vm-rm-marker-d".into()),
            Some("op-rm-marker-d".into())
        ),
        "node removal must restore the detach target through the resize generation"
    );
}

// ── #1081 independent review: legacy scalar/source-row fallback ─────────────

async fn review1081_seed_upgrade_fixture(
    pool: &StorePool,
    volume_id: &str,
    home_node_id: &str,
    vm_node_id: &str,
    vm_ids: &[&str],
) {
    for node_id in [home_node_id, vm_node_id] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    }
    for vm_id in vm_ids {
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
            .bind(vm_id)
            .bind(vm_node_id)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES (?1, ?2, 'vol', 1024, 'nfs')",
    )
    .bind(volume_id)
    .bind(home_node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_seed_legacy_scalar(
    pool: &StorePool,
    volume_id: &str,
    generation: i64,
    runtime_status: &str,
    attached_vm_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          observed_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(volume_id)
    .bind(generation)
    .bind(runtime_status)
    .bind(attached_vm_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_scalar(pool: &StorePool, volume_id: &str) -> (i64, String, Option<String>) {
    sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id \
         FROM volume_observed_state WHERE volume_id = ?1",
    )
    .bind(volume_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn review1081_report_volume(
    pool: &StorePool,
    volume_id: &str,
    node_id: &str,
    generation: u64,
    runtime_status: &str,
    attached_vm_id: Option<&str>,
) {
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new(volume_id).unwrap(),
            observed_generation: Generation::new(generation),
            runtime_status: runtime_status.into(),
            health_status: Some("healthy".into()),
            attached_vm_id: attached_vm_id.map(|vm_id| ResourceId::new(vm_id).unwrap()),
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: generation as i64 * 1_000,
            reporting_node_id: Some(NodeId::new(node_id).unwrap()),
        })
        .await
        .unwrap();
}

async fn review1081_report_volume_high_generation(
    pool: &StorePool,
    volume_id: &str,
    node_id: &str,
    generation: i64,
    runtime_status: &str,
    attached_vm_id: Option<&str>,
) {
    assert!(generation >= 0);
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new(volume_id).unwrap(),
            observed_generation: Generation::new(generation as u64),
            runtime_status: runtime_status.into(),
            health_status: Some("healthy".into()),
            attached_vm_id: attached_vm_id.map(|vm_id| ResourceId::new(vm_id).unwrap()),
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            // Keep the SQLite timestamp representable even when the test
            // simulates a report above a wall-clock-derived retirement fence.
            observed_unix_ms: 1_000_000,
            reporting_node_id: Some(NodeId::new(node_id).unwrap()),
        })
        .await
        .unwrap();
}

async fn review1081_retirements(pool: &StorePool, volume_id: &str) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT vm_id, retired_through_generation \
         FROM volume_attachment_retirement WHERE volume_id = ?1 ORDER BY vm_id",
    )
    .bind(volume_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn review1081_retirement_fence(pool: &StorePool, volume_id: &str, vm_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT retired_through_generation FROM volume_attachment_retirement
         WHERE volume_id = ?1 AND vm_id = ?2",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn review1081_complete_detach(
    pool: &StorePool,
    operation_id: &str,
    volume_id: &str,
    generation: u64,
) {
    let applied = OperationRepository::new(pool.clone())
        .complete_volume_mutation_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(operation_id).unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: Some(Generation::new(generation)),
                updated_by: Some("test".into()),
                updated_unix_ms: generation as i64 * 1_000,
            },
            "DetachVolume",
            volume_id,
            Some(Generation::new(generation)),
            "Available",
        )
        .await
        .unwrap();
    assert!(applied);
}

/// #1081 review blocker: a home-node source row must not disable the
/// pre-0098 scalar fallback for a VM whose own node has not reported yet.
/// The legacy evidence survives until an authoritative VM-node report
/// supersedes it, and a failed detach must restore it.
#[tokio::test]
async fn legacy_scalar_attachment_survives_unrelated_source_until_vm_node_reports() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-legacy-upgrade",
        "node-legacy-home",
        "node-legacy-vm",
        &["vm-legacy-upgrade"],
    )
    .await;
    review1081_seed_legacy_scalar(
        &pool,
        "vol-legacy-upgrade",
        5,
        "Attached",
        Some("vm-legacy-upgrade"),
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id, \
          attachment_operation_id) \
         VALUES ('vol-legacy-upgrade', 6, 'Detached', NULL, 'op-legacy-upgrade-detach')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-legacy-upgrade-detach",
        "DetachVolume",
        "vol-legacy-upgrade",
        "Accepted",
        6,
        Some("node-legacy-vm"),
        "vm=vm-legacy-upgrade:force=false",
        0,
    )
    .await;

    let mut conn = pool.acquire().await.unwrap();
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-legacy-upgrade",
            "vm-legacy-upgrade",
            "op-legacy-upgrade-detach",
            6,
        )
        .await
        .unwrap(),
        "the pre-source scalar attachment is the legacy baseline"
    );
    drop(conn);

    // The home node's first post-0098 report is a local Available view.
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new("vol-legacy-upgrade").unwrap(),
            observed_generation: Generation::new(6),
            runtime_status: "Available".into(),
            health_status: Some("unknown".into()),
            attached_vm_id: None,
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: 6_000,
            reporting_node_id: Some(NodeId::new("node-legacy-home").unwrap()),
        })
        .await
        .unwrap();

    assert_eq!(
        review1081_scalar(&pool, "vol-legacy-upgrade").await,
        (6, "Attached".into(), Some("vm-legacy-upgrade".into())),
        "an unrelated home negative must not erase the legacy attachment"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-legacy-upgrade",
            "vm-legacy-upgrade",
            "op-legacy-upgrade-detach",
            6,
        )
        .await
        .unwrap(),
        "the legacy scalar remains authoritative until the VM node reports"
    );
    drop(conn);

    review1081_terminal(
        &pool,
        "op-legacy-upgrade-detach",
        "DetachVolume",
        "vol-legacy-upgrade",
        6,
    )
    .await;
    assert_eq!(
        review1081_desired(&pool, "vol-legacy-upgrade").await,
        (
            6,
            Some("vm-legacy-upgrade".into()),
            Some("op-legacy-upgrade-detach".into())
        ),
        "the failed detach must restore the live legacy attachment"
    );

    // The VM's own node is authoritative and supersedes the legacy baseline.
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new("vol-legacy-upgrade").unwrap(),
            observed_generation: Generation::new(7),
            runtime_status: "Available".into(),
            health_status: Some("healthy".into()),
            attached_vm_id: None,
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: 7_000,
            reporting_node_id: Some(NodeId::new("node-legacy-vm").unwrap()),
        })
        .await
        .unwrap();
    assert_eq!(
        review1081_scalar(&pool, "vol-legacy-upgrade").await,
        (7, "Available".into(), None),
        "the authoritative VM-node clear must supersede the legacy scalar"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-legacy-upgrade",
            "vm-legacy-upgrade",
            "op-legacy-upgrade-detach",
            6,
        )
        .await
        .unwrap(),
        "the VM-node clear is authoritative for the legacy VM"
    );
    drop(conn);

    // If the authoritative source row is later cleaned up (for example with
    // its node), the retired legacy baseline must not resurrect the old
    // attachment.
    sqlx::query(
        "DELETE FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-legacy-upgrade' AND source_node_id = 'node-legacy-vm'",
    )
    .execute(&pool)
    .await
    .unwrap();
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new("vol-legacy-upgrade").unwrap(),
            observed_generation: Generation::new(8),
            runtime_status: "Available".into(),
            health_status: None,
            attached_vm_id: None,
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: 8_000,
            reporting_node_id: Some(NodeId::new("node-legacy-home").unwrap()),
        })
        .await
        .unwrap();
    assert_eq!(
        review1081_scalar(&pool, "vol-legacy-upgrade").await,
        (8, "Available".into(), None),
        "source cleanup must not resurrect the superseded legacy identity"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-legacy-upgrade",
            "vm-legacy-upgrade",
            "op-legacy-upgrade-detach",
            6,
        )
        .await
        .unwrap(),
        "the retired legacy baseline stays retired"
    );
}

/// A VM-node report naming a different VM is authoritative for the legacy
/// scalar's VM: the old identity must not be resurrected from the baseline.
#[tokio::test]
async fn vm_node_attached_report_supersedes_legacy_other_identity() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-legacy-other",
        "node-legacy-other-home",
        "node-legacy-other-vm",
        &["vm-legacy-old", "vm-legacy-new"],
    )
    .await;
    review1081_seed_legacy_scalar(
        &pool,
        "vol-legacy-other",
        5,
        "Attached",
        Some("vm-legacy-old"),
    )
    .await;

    // A home-only negative first preserves the legacy identity.
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new("vol-legacy-other").unwrap(),
            observed_generation: Generation::new(6),
            runtime_status: "Available".into(),
            health_status: None,
            attached_vm_id: None,
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: 6_000,
            reporting_node_id: Some(NodeId::new("node-legacy-other-home").unwrap()),
        })
        .await
        .unwrap();
    assert_eq!(
        review1081_scalar(&pool, "vol-legacy-other").await,
        (6, "Attached".into(), Some("vm-legacy-old".into()))
    );

    // The VM node reports a newer attachment naming vm-legacy-new. That
    // report is authoritative for both VMs placed on the node.
    ObservedStateRepository::new(pool.clone())
        .upsert_volume(&VolumeObservedStateInput {
            volume_id: ResourceId::new("vol-legacy-other").unwrap(),
            observed_generation: Generation::new(7),
            runtime_status: "Attached".into(),
            health_status: None,
            attached_vm_id: Some(ResourceId::new("vm-legacy-new").unwrap()),
            device_path: None,
            export_path: None,
            last_transition_unix_ms: None,
            observed_unix_ms: 7_000,
            reporting_node_id: Some(NodeId::new("node-legacy-other-vm").unwrap()),
        })
        .await
        .unwrap();

    assert_eq!(
        review1081_scalar(&pool, "vol-legacy-other").await,
        (7, "Attached".into(), Some("vm-legacy-new".into())),
        "the VM-node identity must replace the legacy scalar identity"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-legacy-other",
            "vm-legacy-old",
            "op-legacy-other",
            8,
        )
        .await
        .unwrap(),
        "the superseded legacy identity must not be resurrected"
    );
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-legacy-other",
            "vm-legacy-new",
            "op-legacy-other",
            8,
        )
        .await
        .unwrap(),
        "the authoritative VM-node identity establishes the new VM"
    );
}

/// #1081 review blocker: 0098 must preserve the scalar row that existed
/// before source-aware telemetry as the legacy fallback baseline.
#[tokio::test]
async fn migration_0098_backfills_legacy_scalar_attachment_baseline() {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    const PRE_0098_CEILING: u64 = 97;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > PRE_0098_CEILING {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!(
        "sqlite://{}",
        dir.path().join("attachment-source.db").display()
    );
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0098 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0097");

    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-home', 'home', 'home'), ('node-vm', 'vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-legacy', 'node-vm', 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes (volume_id, node_id, display_name, capacity_bytes) \
         VALUES ('vol-legacy', 'node-home', 'vol', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_legacy_scalar(&pool, "vol-legacy", 5, "Attached", Some("vm-legacy")).await;

    crate::migrator(None)
        .await
        .expect("full migrator")
        .run(&pool)
        .await
        .expect("apply 0098 to a populated database");

    let legacy: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
         FROM volume_observed_state WHERE volume_id = 'vol-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        legacy,
        (Some(5), Some("Attached".into()), Some("vm-legacy".into())),
        "0098 must backfill the pre-source scalar attachment"
    );
    let source_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM volume_attachment_observed_state")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(source_rows, 0, "the source table starts empty");

    // The retirement fence is keyed independently of the VM row so it
    // survives tombstones and hard cleanup.
    let retirement_fks: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT \"table\", \"from\", on_delete \
         FROM pragma_foreign_key_list('volume_attachment_retirement')",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement_fks,
        vec![("volumes".into(), "volume_id".into(), "CASCADE".into())],
        "only the volume FK may cascade; vm_id must not reference vms"
    );
    let retirement_indexes: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_index_list('volume_attachment_retirement') \
         WHERE name = 'volume_attachment_retirement_vm_idx'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement_indexes,
        vec!["volume_attachment_retirement_vm_idx"]
    );
    let retirement_index_columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_index_info('volume_attachment_retirement_vm_idx') \
         ORDER BY seqno",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(retirement_index_columns, vec!["vm_id", "volume_id"]);

    let legacy_fk: (String, String, String) = sqlx::query_as(
        "SELECT \"table\", \"from\", on_delete \
         FROM pragma_foreign_key_list('volume_observed_state') \
         WHERE \"from\" = 'legacy_attached_vm_id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        legacy_fk,
        (
            "vms".into(),
            "legacy_attached_vm_id".into(),
            "SET NULL".into()
        )
    );

    let (foreign_keys,): (i64,) = sqlx::query_as("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1);

    sqlx::query(
        "INSERT INTO volume_attachment_retirement \
         (volume_id, vm_id, retired_through_generation, operation_id) \
         VALUES ('vol-legacy', 'vm-legacy', 6, 'op-legacy-retire')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-legacy'")
        .execute(&pool)
        .await
        .unwrap();
    let legacy_identity: Option<String> = sqlx::query_scalar(
        "SELECT legacy_attached_vm_id FROM volume_observed_state \
         WHERE volume_id = 'vol-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        legacy_identity, None,
        "hard VM cleanup must only clear the optional legacy identity"
    );
    let retirement: (String, i64) = sqlx::query_as(
        "SELECT vm_id, retired_through_generation \
         FROM volume_attachment_retirement WHERE volume_id = 'vol-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement,
        ("vm-legacy".into(), 6),
        "the per-VM retirement must outlive the VM row"
    );
}

// ── #1081 final review: durable per-VM attachment retirement ───────────────

/// Probe regression: a successful source-aware detach must retire the
/// target VM's source evidence, not just converge the scalar row.
#[tokio::test]
async fn successful_detach_retires_source_evidence() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-retire-detach",
        "node-retire-detach-home",
        "node-retire-detach-vm",
        &["vm-retire-detach"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-retire-detach', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-retire-detach",
        "DetachVolume",
        "vol-retire-detach",
        "Running",
        6,
        Some("node-retire-detach-vm"),
        "vm=vm-retire-detach:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-retire-detach",
        "node-retire-detach-vm",
        5,
        "Attached",
        Some("vm-retire-detach"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-retire-detach").await,
        (5, "Attached".into(), Some("vm-retire-detach".into()))
    );

    review1081_complete_detach(&pool, "op-retire-detach", "vol-retire-detach", 6).await;

    assert_eq!(
        review1081_scalar(&pool, "vol-retire-detach").await,
        (6, "Available".into(), None),
        "the successful detach must converge immediately"
    );
    assert_eq!(
        review1081_retirements(&pool, "vol-retire-detach").await,
        vec![("vm-retire-detach".into(), 6)],
        "the per-VM fence must be durable and generation-bound"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-retire-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_rows, 1, "source evidence is retained for audit");

    // A stale home report rebuilds the projection from the old source row.
    review1081_report_volume(
        &pool,
        "vol-retire-detach",
        "node-retire-detach-home",
        4,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-retire-detach").await,
        (6, "Available".into(), None),
        "the retained source row must stay retired"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-retire-detach",
            "vm-retire-detach",
            "op-retire-check",
            7,
        )
        .await
        .unwrap(),
        "retired source evidence must not re-establish the detached VM"
    );
}

/// Probe regression: successful DeleteVm must retire the deleted VM's source
/// evidence even though the volume itself is retained.
#[tokio::test]
async fn successful_delete_vm_retires_source_evidence() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-retire-delete",
        "node-retire-delete-home",
        "node-retire-delete-vm",
        &["vm-retire-delete"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-retire-delete', 5, 'Attached', 'vm-retire-delete')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status) \
         VALUES ('vm-retire-delete', 1, 'Running')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, requested_by, desired_generation, requested_at, created_at, updated_at) \
         VALUES ('op-retire-delete-vm', 'idem-retire-delete-vm', 'vm', \
                 'vm-retire-delete', 'DeleteVm', 'Running', 'test', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-retire-delete",
        "node-retire-delete-vm",
        5,
        "Attached",
        Some("vm-retire-delete"),
    )
    .await;

    let cleared = OperationRepository::new(pool.clone())
        .complete_delete_vm_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-retire-delete-vm").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 6_000,
            },
            "vm-retire-delete",
        )
        .await
        .unwrap();
    assert_eq!(cleared, 1);

    let scalar = review1081_scalar(&pool, "vol-retire-delete").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "the deleted VM must not remain attached"
    );
    let retirements = review1081_retirements(&pool, "vol-retire-delete").await;
    assert_eq!(retirements.len(), 1);
    assert_eq!(retirements[0].0, "vm-retire-delete");
    assert_eq!(
        retirements[0].1, scalar.0,
        "DeleteVm retires at the generation allocated for the detach"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-retire-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_rows, 1, "the old source row is retained but fenced");

    review1081_report_volume(
        &pool,
        "vol-retire-delete",
        "node-retire-delete-home",
        7,
        "Available",
        None,
    )
    .await;
    let after = review1081_scalar(&pool, "vol-retire-delete").await;
    assert_eq!(
        (after.1.as_str(), after.2.as_deref()),
        ("Available", None),
        "a later report must not resurrect the deleted VM"
    );
}

/// Probe regression: a successful legacy detach must retire the pre-source
/// scalar baseline, including operation rows that predate correlation ids.
#[tokio::test]
async fn successful_legacy_detach_retires_legacy_baseline() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-retire-legacy",
        "node-retire-legacy-home",
        "node-retire-legacy-vm",
        &["vm-retire-legacy"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-retire-legacy', 5, 'Attached', 'vm-retire-legacy', \
                 5, 'Attached', 'vm-retire-legacy', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-retire-legacy', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    // Deliberately no correlation_id: legacy terminal rows must still infer
    // the target when the source/legacy evidence names exactly one VM.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_at, updated_at) \
         VALUES ('op-retire-legacy', 'idem-retire-legacy', 'Volume', \
                 'vol-retire-legacy', 'DetachVolume', 'Running', 6, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    review1081_complete_detach(&pool, "op-retire-legacy", "vol-retire-legacy", 6).await;

    let legacy: (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
         FROM volume_observed_state WHERE volume_id = 'vol-retire-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy, (Some(6), Some("Available".into()), None));

    review1081_report_volume(
        &pool,
        "vol-retire-legacy",
        "node-retire-legacy-home",
        7,
        "Available",
        None,
    )
    .await;
    let scalar: (
        i64,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id, \
                    legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
             FROM volume_observed_state WHERE volume_id = 'vol-retire-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "the retired legacy identity must not be resurrected"
    );
    assert_eq!(scalar.4.as_deref(), Some("Available"));
    assert_eq!(scalar.5, None);
}

/// Probe regression: identity-less legacy evidence remains fail-closed when
/// the only live VM has no placement authority.
#[tokio::test]
async fn identity_less_legacy_with_unplaced_vm_is_not_retired() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    sqlx::query(
        "INSERT INTO nodes (node_id, hostname, display_name) \
         VALUES ('node-unplaced-home', 'host', 'host')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vms (vm_id, node_id, display_name) \
         VALUES ('vm-unplaced', NULL, 'vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-unplaced', 'node-unplaced-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-unplaced', 5, 'Attached', NULL, \
                 5, 'Attached', NULL, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();

    review1081_report_volume(
        &pool,
        "vol-unplaced",
        "node-unplaced-home",
        6,
        "Available",
        None,
    )
    .await;

    let scalar: (
        i64,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id, \
                    legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
             FROM volume_observed_state WHERE volume_id = 'vol-unplaced'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", None),
        "an unplaced VM cannot prove the identity-less attachment was cleared"
    );
    assert_eq!(scalar.3, Some(5));
    assert_eq!(scalar.4.as_deref(), Some("Attached"));

    let mut conn = pool.acquire().await.unwrap();
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-unplaced",
            "vm-unplaced",
            "op-unplaced-new",
            7,
        )
        .await
        .unwrap(),
        "unknown placement must keep the legacy attachment inconclusive"
    );
}

/// #1081 P1: old agents report `Attached` without a VM identity. A successful
/// detach must retire that identity-less source row for the target's node,
/// otherwise the compatibility projection stays falsely attached after the
/// terminal operation has converged the volume.
#[tokio::test]
async fn successful_detach_retires_identity_less_source_evidence() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-unknown-detach",
        "node-unknown-detach-home",
        "node-unknown-detach-vm",
        &["vm-unknown-detach"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-unknown-detach', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-unknown-detach",
        "DetachVolume",
        "vol-unknown-detach",
        "Running",
        6,
        Some("node-unknown-detach-vm"),
        "vm=vm-unknown-detach:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-unknown-detach",
        "node-unknown-detach-vm",
        5,
        "Attached",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-unknown-detach").await,
        (5, "Attached".into(), None)
    );

    review1081_complete_detach(&pool, "op-unknown-detach", "vol-unknown-detach", 6).await;

    assert_eq!(
        review1081_scalar(&pool, "vol-unknown-detach").await,
        (6, "Available".into(), None),
        "identity-less source evidence must not survive its VM's detach"
    );
    let retirement: (String, i64, Option<String>) = sqlx::query_as(
        "SELECT vm_id, retired_through_generation, source_node_id \
         FROM volume_attachment_retirement WHERE volume_id = 'vol-unknown-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement,
        (
            "vm-unknown-detach".into(),
            6,
            Some("node-unknown-detach-vm".into())
        ),
        "the retirement must retain the node attribution for old-agent reports"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-unknown-detach",
            "vm-unknown-detach",
            "op-unknown-detach-check",
            7,
        )
        .await
        .unwrap(),
        "establishment and scalar projection must apply the same retirement"
    );
    drop(conn);

    // A later report from another node and a repeat of the stale old-agent
    // report must both leave the volume Available.
    review1081_report_volume(
        &pool,
        "vol-unknown-detach",
        "node-unknown-detach-home",
        7,
        "Available",
        None,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-unknown-detach",
        "node-unknown-detach-vm",
        5,
        "Attached",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-unknown-detach").await,
        (7, "Available".into(), None),
        "the retired identity-less source row must stay fenced"
    );
}

/// #1081 P1: DeleteVm must converge an old-agent identity-less source row even
/// after the VM row is hard-deleted. The retirement's node attribution is what
/// keeps that evidence owned by the deleted VM.
#[tokio::test]
async fn successful_delete_vm_retires_identity_less_source_after_hard_cleanup() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-unknown-delete",
        "node-unknown-delete-home",
        "node-unknown-delete-vm",
        &["vm-unknown-delete"],
    )
    .await;
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-unknown-delete', 1, 'node-unknown-delete-vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status) \
         VALUES ('vm-unknown-delete', 1, 'Running')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-unknown-delete', 5, 'Attached', 'vm-unknown-delete')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, requested_by, desired_generation, requested_at, created_at, updated_at) \
         VALUES ('op-unknown-delete-vm', 'idem-unknown-delete-vm', 'vm', \
                 'vm-unknown-delete', 'DeleteVm', 'Running', 'test', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-unknown-delete",
        "node-unknown-delete-vm",
        5,
        "Attached",
        None,
    )
    .await;

    let cleared = OperationRepository::new(pool.clone())
        .complete_delete_vm_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-unknown-delete-vm").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 6_000,
            },
            "vm-unknown-delete",
        )
        .await
        .unwrap();
    assert_eq!(cleared, 1);
    let scalar = review1081_scalar(&pool, "vol-unknown-delete").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "DeleteVm must converge the identity-less source row"
    );
    let source_node: Option<String> = sqlx::query_scalar(
        "SELECT source_node_id FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-unknown-delete' AND vm_id = 'vm-unknown-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_node.as_deref(), Some("node-unknown-delete-vm"));

    // Simulate later hard cleanup. The source row has no VM FK value to
    // cascade, and the retirement row deliberately has no VM FK.
    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-unknown-delete'")
        .execute(&pool)
        .await
        .unwrap();
    review1081_report_volume(
        &pool,
        "vol-unknown-delete",
        "node-unknown-delete-home",
        7,
        "Available",
        None,
    )
    .await;
    let after = review1081_scalar(&pool, "vol-unknown-delete").await;
    assert_eq!(
        (after.1.as_str(), after.2.as_deref()),
        ("Available", None),
        "hard VM cleanup must not orphan the old-agent attachment back into the scalar"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-unknown-delete' \
           AND source_node_id = 'node-unknown-delete-vm'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source_rows, 1,
        "the deleted VM's old source row remains as fenced evidence"
    );
}

/// #1081 P1 shareable isolation: identity-less rows are node-scoped. Detaching
/// VM A on node A must not retire VM B's identity-less row on node B, and a
/// newer identity-less report from A is a valid re-attach.
#[tokio::test]
async fn identity_less_detach_preserves_other_node_and_allows_newer_report() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for (node_id, vm_id) in [
        ("node-unknown-shared-home", None),
        ("node-unknown-shared-a", Some("vm-unknown-shared-a")),
        ("node-unknown-shared-b", Some("vm-unknown-shared-b")),
    ] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
        if let Some(vm_id) = vm_id {
            sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
                .bind(vm_id)
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-unknown-shared-detach', 'node-unknown-shared-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-unknown-shared-detach', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (vm_id, node_id) in [
        ("vm-unknown-shared-a", "node-unknown-shared-a"),
        ("vm-unknown-shared-b", "node-unknown-shared-b"),
    ] {
        review1081_seed_attachment_op(
            &pool,
            &format!("op-unknown-shared-attach-{vm_id}"),
            "AttachVolume",
            "vol-unknown-shared-detach",
            "Succeeded",
            5,
            Some(node_id),
            &format!("vm={vm_id}:prev="),
            1,
        )
        .await;
    }
    review1081_seed_attachment_op(
        &pool,
        "op-unknown-shared-detach-a",
        "DetachVolume",
        "vol-unknown-shared-detach",
        "Running",
        6,
        Some("node-unknown-shared-a"),
        "vm=vm-unknown-shared-a:force=false",
        1,
    )
    .await;
    for node_id in ["node-unknown-shared-a", "node-unknown-shared-b"] {
        review1081_report_volume(
            &pool,
            "vol-unknown-shared-detach",
            node_id,
            5,
            "Attached",
            None,
        )
        .await;
    }

    review1081_complete_detach(
        &pool,
        "op-unknown-shared-detach-a",
        "vol-unknown-shared-detach",
        6,
    )
    .await;

    assert_eq!(
        review1081_scalar(&pool, "vol-unknown-shared-detach").await,
        (6, "Attached".into(), None),
        "VM B's identity-less node evidence must keep the volume attached"
    );
    let retirement: (String, i64, Option<String>) = sqlx::query_as(
        "SELECT vm_id, retired_through_generation, source_node_id \
         FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-unknown-shared-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement,
        (
            "vm-unknown-shared-a".into(),
            6,
            Some("node-unknown-shared-a".into())
        )
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-unknown-shared-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_rows, 2, "VM B's source evidence must be preserved");

    // A stale identity-less report can carry a volume-wide generation above
    // the retirement fence. Without a post-retirement AttachVolume for VM A,
    // it must not resurrect VM A even though VM B keeps the volume attached.
    review1081_report_volume(
        &pool,
        "vol-unknown-shared-detach",
        "node-unknown-shared-a",
        9,
        "Attached",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-unknown-shared-detach").await,
        (9, "Attached".into(), None),
        "the stale row stays fenced while VM B's evidence keeps the volume attached"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-unknown-shared-detach",
            "vm-unknown-shared-a",
            "op-unknown-shared-check-stale-a",
            10,
        )
        .await
        .unwrap(),
        "a bare higher-generation identity-less report must not re-establish VM A"
    );
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-unknown-shared-detach",
            "vm-unknown-shared-b",
            "op-unknown-shared-check-b",
            10,
        )
        .await
        .unwrap(),
        "VM B's evidence must remain independently establishable"
    );
    drop(conn);

    // A post-retirement attach is the ownership evidence that reactivates an
    // identity-less claimant. Only after it exists may a newer old-agent
    // report re-establish VM A.
    review1081_seed_attachment_op(
        &pool,
        "op-unknown-shared-reattach-a",
        "AttachVolume",
        "vol-unknown-shared-detach",
        "Succeeded",
        10,
        Some("node-unknown-shared-a"),
        "vm=vm-unknown-shared-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-unknown-shared-detach",
        "node-unknown-shared-a",
        10,
        "Attached",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-unknown-shared-detach").await,
        (10, "Attached".into(), None),
        "post-retirement attach evidence must make the newer report valid"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-unknown-shared-detach",
            "vm-unknown-shared-a",
            "op-unknown-shared-check-a",
            11,
        )
        .await
        .unwrap(),
        "the post-retirement attach evidence must re-establish VM A"
    );
}

/// #1081 P1 shareable isolation for DeleteVm: deleting VM A must retire only
/// A's node-scoped identity-less evidence and leave VM B's node evidence.
#[tokio::test]
async fn identity_less_delete_preserves_other_node_source() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for (node_id, vm_id) in [
        ("node-unknown-del-home", None),
        ("node-unknown-del-a", Some("vm-unknown-del-a")),
        ("node-unknown-del-b", Some("vm-unknown-del-b")),
    ] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
        if let Some(vm_id) = vm_id {
            sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
                .bind(vm_id)
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-unknown-del', 'node-unknown-del-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-unknown-del', 5, 'Attached', 'vm-unknown-del-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // VM B's old-agent row is genuine identity-less attachment evidence only
    // because B has its own active journal claim. Co-location alone is not
    // ownership under the claimant model.
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, dispatch_node_id, \
          dispatch_attempts, requested_at, created_at, updated_at) \
         VALUES ('op-unknown-del-attach-b', 'idem-unknown-del-attach-b', 'Volume', \
                 'vol-unknown-del', 'AttachVolume', 'Succeeded', 5, \
                 'vm=vm-unknown-del-b:prev=', 'node-unknown-del-b', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', \
                 '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_at, updated_at) \
         VALUES ('op-unknown-del-a', 'idem-unknown-del-a', 'vm', \
                 'vm-unknown-del-a', 'DeleteVm', 'Running', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for node_id in ["node-unknown-del-a", "node-unknown-del-b"] {
        review1081_report_volume(&pool, "vol-unknown-del", node_id, 5, "Attached", None).await;
    }

    let cleared = OperationRepository::new(pool.clone())
        .complete_delete_vm_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-unknown-del-a").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 6_000,
            },
            "vm-unknown-del-a",
        )
        .await
        .unwrap();
    assert_eq!(cleared, 1);

    let scalar = review1081_scalar(&pool, "vol-unknown-del").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", None),
        "VM B's identity-less node evidence must survive VM A's delete"
    );
    let retirements = review1081_retirements(&pool, "vol-unknown-del").await;
    assert_eq!(retirements, vec![("vm-unknown-del-a".into(), scalar.0)]);
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-unknown-del'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_rows, 2, "VM B's source row must not be wiped");
}

/// #1081 P1 legacy baseline: identity-less pre-source evidence can be retired
/// once every live VM has a covering per-VM retirement. A single unretired live
/// VM keeps it fail-closed, including one that was never placed.
#[tokio::test]
async fn identity_less_legacy_baseline_requires_every_live_vm_retired() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-unknown-legacy",
        "node-unknown-legacy-home",
        "node-unknown-legacy-vm",
        &["vm-unknown-legacy-a", "vm-unknown-legacy-b"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-unknown-legacy', 5, 'Attached', NULL, \
                 5, 'Attached', NULL, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-unknown-legacy', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-unknown-legacy-detach-a",
        "DetachVolume",
        "vol-unknown-legacy",
        "Running",
        6,
        Some("node-unknown-legacy-vm"),
        "vm=vm-unknown-legacy-a:force=false",
        1,
    )
    .await;
    // VM B is a live placed VM, but placement alone is not an attachment
    // claim under the active-claimant model. Give it the successful attach
    // evidence that keeps the frozen identity-less baseline fail-closed.
    review1081_seed_attachment_op(
        &pool,
        "op-unknown-legacy-attach-b",
        "AttachVolume",
        "vol-unknown-legacy",
        "Succeeded",
        5,
        Some("node-unknown-legacy-vm"),
        "vm=vm-unknown-legacy-b:prev=",
        1,
    )
    .await;

    review1081_complete_detach(&pool, "op-unknown-legacy-detach-a", "vol-unknown-legacy", 6).await;

    let scalar = review1081_scalar(&pool, "vol-unknown-legacy").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", None),
        "VM B is live and unretired, so the identity-less legacy baseline stays"
    );

    // Retire the other live VM too. The next projection can now consume the
    // frozen legacy baseline and persist that supersession.
    sqlx::query(
        "INSERT INTO volume_attachment_retirement \
         (volume_id, vm_id, retired_through_generation, source_node_id) \
         VALUES ('vol-unknown-legacy', 'vm-unknown-legacy-b', 5, \
                 'node-unknown-legacy-vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-unknown-legacy",
        "node-unknown-legacy-home",
        7,
        "Available",
        None,
    )
    .await;
    let after: (String, Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT runtime_status, attached_vm_id, legacy_runtime_status, legacy_attached_vm_id \
         FROM volume_observed_state WHERE volume_id = 'vol-unknown-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        after,
        ("Available".into(), None, Some("Available".into()), None),
        "the retired identity-less baseline must be persisted as superseded"
    );
}

/// With no live VMs left, one covering retirement is enough to retire the
/// identity-less legacy baseline, even after hard VM cleanup.
#[tokio::test]
async fn identity_less_legacy_baseline_retires_with_no_live_vms() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-unknown-legacy-empty",
        "node-unknown-legacy-empty-home",
        "node-unknown-legacy-empty-vm",
        &["vm-unknown-legacy-empty"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-unknown-legacy-empty', 5, 'Attached', NULL, \
                 5, 'Attached', NULL, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_attachment_retirement \
         (volume_id, vm_id, retired_through_generation, source_node_id) \
         VALUES ('vol-unknown-legacy-empty', 'vm-unknown-legacy-empty', 5, \
                 'node-unknown-legacy-empty-vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-unknown-legacy-empty'")
        .execute(&pool)
        .await
        .unwrap();

    review1081_report_volume(
        &pool,
        "vol-unknown-legacy-empty",
        "node-unknown-legacy-empty-home",
        6,
        "Available",
        None,
    )
    .await;

    let scalar = review1081_scalar(&pool, "vol-unknown-legacy-empty").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "a covering retirement must retire the baseline after the last VM is gone"
    );
}

/// Additional requirement: on a shareable volume, detaching vm-a must
/// immediately project vm-b, fence vm-a's stale reports, and still permit a
/// later higher-generation re-attach.
#[tokio::test]
async fn successful_detach_preserves_other_vm_and_fences_reattach_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for (node_id, vm_id) in [
        ("node-shared-home", None),
        ("node-shared-a", Some("vm-shared-a")),
        ("node-shared-b", Some("vm-shared-b")),
    ] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
        if let Some(vm_id) = vm_id {
            sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
                .bind(vm_id)
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-shared-detach', 'node-shared-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-shared-detach', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-shared-detach-a",
        "DetachVolume",
        "vol-shared-detach",
        "Running",
        6,
        Some("node-shared-a"),
        "vm=vm-shared-a:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-shared-detach",
        "node-shared-a",
        5,
        "Attached",
        Some("vm-shared-a"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-shared-detach",
        "node-shared-b",
        5,
        "Attached",
        Some("vm-shared-b"),
    )
    .await;

    review1081_complete_detach(&pool, "op-shared-detach-a", "vol-shared-detach", 6).await;

    assert_eq!(
        review1081_scalar(&pool, "vol-shared-detach").await,
        (6, "Attached".into(), Some("vm-shared-b".into())),
        "terminal completion must preserve the other VM in the same transaction"
    );
    assert_eq!(
        review1081_retirements(&pool, "vol-shared-detach").await,
        vec![("vm-shared-a".into(), 6)],
        "only the detached VM is retired"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-shared-detach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source_rows, 2,
        "vm-b evidence must not be volume-wide wiped"
    );

    // A stale vm-a report at the retirement fence stays fenced.
    review1081_report_volume(
        &pool,
        "vol-shared-detach",
        "node-shared-a",
        6,
        "Attached",
        Some("vm-shared-a"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-shared-detach").await,
        (6, "Attached".into(), Some("vm-shared-b".into()))
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(!volume_attachment_established_in(
        &mut conn,
        "vol-shared-detach",
        "vm-shared-a",
        "op-shared-check-a",
        7,
    )
    .await
    .unwrap());
    assert!(volume_attachment_established_in(
        &mut conn,
        "vol-shared-detach",
        "vm-shared-b",
        "op-shared-check-b",
        7,
    )
    .await
    .unwrap());
    drop(conn);

    // A genuinely newer report is a re-attach and remains visible.
    review1081_report_volume(
        &pool,
        "vol-shared-detach",
        "node-shared-a",
        7,
        "Attached",
        Some("vm-shared-a"),
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-shared-detach").await;
    assert_eq!(scalar.1, "Attached");
    assert_eq!(scalar.2.as_deref(), Some("vm-shared-a"));
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        volume_attachment_established_in(
            &mut conn,
            "vol-shared-detach",
            "vm-shared-a",
            "op-shared-check-a2",
            8,
        )
        .await
        .unwrap(),
        "a report above the retirement fence must re-establish the VM"
    );
}

/// Additional requirement: deleting vm-a from a shareable volume must leave
/// vm-b attached in the scalar projection immediately, not after telemetry.
#[tokio::test]
async fn successful_delete_vm_preserves_other_vm_projection() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for (node_id, vm_id) in [
        ("node-shared-del-home", None),
        ("node-shared-del-a", Some("vm-shared-del-a")),
        ("node-shared-del-b", Some("vm-shared-del-b")),
    ] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
        if let Some(vm_id) = vm_id {
            sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
                .bind(vm_id)
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-shared-delete', 'node-shared-del-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-shared-delete', 5, 'Attached', 'vm-shared-del-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_at, updated_at) \
         VALUES ('op-shared-delete-a', 'idem-shared-delete-a', 'vm', \
                 'vm-shared-del-a', 'DeleteVm', 'Running', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-shared-delete",
        "node-shared-del-a",
        5,
        "Attached",
        Some("vm-shared-del-a"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-shared-delete",
        "node-shared-del-b",
        5,
        "Attached",
        Some("vm-shared-del-b"),
    )
    .await;

    let cleared = OperationRepository::new(pool.clone())
        .complete_delete_vm_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-shared-delete-a").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 6_000,
            },
            "vm-shared-del-a",
        )
        .await
        .unwrap();
    assert_eq!(cleared, 1);

    let scalar = review1081_scalar(&pool, "vol-shared-delete").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-shared-del-b")),
        "DeleteVm must rebuild the scalar around the surviving VM immediately"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-shared-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(source_rows, 2, "the surviving VM's source row is preserved");
    let retirements = review1081_retirements(&pool, "vol-shared-delete").await;
    assert_eq!(retirements.len(), 1);
    assert_eq!(retirements[0].0, "vm-shared-del-a");

    review1081_report_volume(
        &pool,
        "vol-shared-delete",
        "node-shared-del-home",
        7,
        "Available",
        None,
    )
    .await;
    let after = review1081_scalar(&pool, "vol-shared-delete").await;
    assert_eq!(
        (after.1.as_str(), after.2.as_deref()),
        ("Attached", Some("vm-shared-del-b")),
        "stale reports must not displace the surviving VM"
    );
}

/// A frozen legacy baseline can carry a generation above the detach
/// operation (for example a pre-0098 high-water mark). It still cannot
/// represent a post-migration re-attach, so the successful detach must
/// retire it; only a newer source-row report may re-establish the VM.
#[tokio::test]
async fn successful_detach_retires_higher_generation_legacy_baseline() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_upgrade_fixture(
        &pool,
        "vol-retire-legacy-newer",
        "node-retire-legacy-newer-home",
        "node-retire-legacy-newer-vm",
        &["vm-retire-legacy-newer"],
    )
    .await;
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-retire-legacy-newer', 9, 'Attached', 'vm-retire-legacy-newer', \
                 9, 'Attached', 'vm-retire-legacy-newer', \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-retire-legacy-newer', 6, 'Detached', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_attachment_op(
        &pool,
        "op-retire-legacy-newer",
        "DetachVolume",
        "vol-retire-legacy-newer",
        "Running",
        6,
        Some("node-retire-legacy-newer-vm"),
        "vm=vm-retire-legacy-newer:force=false",
        1,
    )
    .await;

    review1081_complete_detach(
        &pool,
        "op-retire-legacy-newer",
        "vol-retire-legacy-newer",
        6,
    )
    .await;

    let scalar: (
        i64,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id, \
                    legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
             FROM volume_observed_state WHERE volume_id = 'vol-retire-legacy-newer'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "a higher legacy generation must not block terminal detach convergence"
    );
    assert_eq!(
        scalar.3,
        Some(9),
        "the baseline generation must not move backwards"
    );
    assert_eq!(scalar.4.as_deref(), Some("Available"));
    assert_eq!(scalar.5, None);

    // The next home-node report must not resurrect the retired baseline.
    review1081_report_volume(
        &pool,
        "vol-retire-legacy-newer",
        "node-retire-legacy-newer-home",
        10,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-retire-legacy-newer").await.1,
        "Available"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        !volume_attachment_established_in(
            &mut conn,
            "vol-retire-legacy-newer",
            "vm-retire-legacy-newer",
            "op-retire-legacy-newer-check",
            11,
        )
        .await
        .unwrap(),
        "the retired legacy identity must stay retired"
    );
    drop(conn);

    // A genuinely newer source report is a re-attach and remains valid.
    review1081_report_volume(
        &pool,
        "vol-retire-legacy-newer",
        "node-retire-legacy-newer-vm",
        11,
        "Attached",
        Some("vm-retire-legacy-newer"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-retire-legacy-newer").await,
        (11, "Attached".into(), Some("vm-retire-legacy-newer".into())),
        "source evidence above the retirement fence must allow re-attach"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(volume_attachment_established_in(
        &mut conn,
        "vol-retire-legacy-newer",
        "vm-retire-legacy-newer",
        "op-retire-legacy-newer-check2",
        12,
    )
    .await
    .unwrap());
}

/// DeleteVm must discover a shareable volume from the deleted VM's source
/// evidence even when VDS names another VM. It must not clear that surviving
/// VM's desired attachment or volume-wide detach the volume.
#[tokio::test]
async fn delete_vm_retires_source_only_evidence_without_touching_other_desired() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for (node_id, vm_id) in [
        ("node-source-only-home", None),
        ("node-source-only-a", Some("vm-source-only-a")),
        ("node-source-only-b", Some("vm-source-only-b")),
    ] {
        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name) VALUES (?1, 'host', 'host')",
        )
        .bind(node_id)
        .execute(&pool)
        .await
        .unwrap();
        if let Some(vm_id) = vm_id {
            sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
                .bind(vm_id)
                .bind(node_id)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES ('vol-source-only-delete', 'node-source-only-home', 'vol', 1024, 'nfs')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id) \
         VALUES ('vol-source-only-delete', 8, 'Attached', 'vm-source-only-b')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_at, updated_at) \
         VALUES ('op-source-only-delete-a', 'idem-source-only-delete-a', 'vm', \
                 'vm-source-only-a', 'DeleteVm', 'Running', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-source-only-delete",
        "node-source-only-a",
        8,
        "Attached",
        Some("vm-source-only-a"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-source-only-delete",
        "node-source-only-b",
        8,
        "Attached",
        Some("vm-source-only-b"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-source-only-delete").await,
        (8, "Attached".into(), Some("vm-source-only-a".into()))
    );

    let cleared = OperationRepository::new(pool.clone())
        .complete_delete_vm_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-source-only-delete-a").unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 9_000,
            },
            "vm-source-only-a",
        )
        .await
        .unwrap();
    assert_eq!(
        cleared, 0,
        "the surviving VM's VDS attachment is not a volume detach"
    );

    assert_eq!(
        review1081_scalar(&pool, "vol-source-only-delete").await,
        (8, "Attached".into(), Some("vm-source-only-b".into())),
        "DeleteVm must immediately preserve vm-b"
    );
    let desired: (i64, String, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, desired_status, attached_vm_id \
         FROM volume_desired_state WHERE volume_id = 'vol-source-only-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        desired,
        (8, "Attached".into(), Some("vm-source-only-b".into())),
        "vm-b's desired attachment and generation must be untouched"
    );
    assert_eq!(
        review1081_retirements(&pool, "vol-source-only-delete").await,
        vec![("vm-source-only-a".into(), 8)],
        "source-only retirement uses the durable floor without minting a generation"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-source-only-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source_rows, 2,
        "vm-b evidence must not be volume-wide wiped"
    );

    review1081_report_volume(
        &pool,
        "vol-source-only-delete",
        "node-source-only-a",
        8,
        "Attached",
        Some("vm-source-only-a"),
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-source-only-delete").await,
        (8, "Attached".into(), Some("vm-source-only-b".into())),
        "a stale vm-a report at the retirement floor must stay fenced"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert!(!volume_attachment_established_in(
        &mut conn,
        "vol-source-only-delete",
        "vm-source-only-a",
        "op-source-only-check-a",
        9,
    )
    .await
    .unwrap());
    assert!(volume_attachment_established_in(
        &mut conn,
        "vol-source-only-delete",
        "vm-source-only-b",
        "op-source-only-check-b",
        9,
    )
    .await
    .unwrap());
}

// ── #1081 P1 follow-up: identity-less attachment claimants ─────────────────

async fn review1081_seed_node(pool: &StorePool, node_id: &str) {
    sqlx::query(
        "INSERT OR IGNORE INTO nodes (node_id, hostname, display_name) \
         VALUES (?1, 'host', 'host')",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_seed_vm(pool: &StorePool, vm_id: &str, node_id: Option<&str>) {
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?1, ?2, 'vm')")
        .bind(vm_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn review1081_seed_volume_row(pool: &StorePool, volume_id: &str, home_node_id: &str) {
    sqlx::query(
        "INSERT INTO volumes \
         (volume_id, node_id, display_name, capacity_bytes, storage_class) \
         VALUES (?1, ?2, 'vol', 1024, 'nfs')",
    )
    .bind(volume_id)
    .bind(home_node_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_seed_vds(
    pool: &StorePool,
    volume_id: &str,
    generation: i64,
    status: &str,
    attached_vm_id: Option<&str>,
    attachment_operation_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO volume_desired_state \
         (volume_id, desired_generation, desired_status, attached_vm_id, \
          attachment_operation_id) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (volume_id) DO UPDATE SET \
             desired_generation = excluded.desired_generation, \
             desired_status = excluded.desired_status, \
             attached_vm_id = excluded.attached_vm_id, \
             attachment_operation_id = excluded.attachment_operation_id",
    )
    .bind(volume_id)
    .bind(generation)
    .bind(status)
    .bind(attached_vm_id)
    .bind(attachment_operation_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_seed_delete_vm(pool: &StorePool, operation_id: &str, vm_id: &str) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, requested_at, updated_at) \
         VALUES (?1, ?2, 'vm', ?3, 'DeleteVm', 'Running', 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(vm_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn review1081_complete_delete_vm(pool: &StorePool, operation_id: &str, vm_id: &str) -> u64 {
    OperationRepository::new(pool.clone())
        .complete_delete_vm_succeeded(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new(operation_id).unwrap(),
                status: OperationStatus::Succeeded,
                error_code: None,
                error_message: None,
                observed_generation: None,
                updated_by: Some("test".into()),
                updated_unix_ms: 20_000,
            },
            vm_id,
        )
        .await
        .unwrap()
}

async fn review1081_established(
    pool: &StorePool,
    volume_id: &str,
    vm_id: &str,
    operation_id: &str,
    generation: i64,
) -> bool {
    let mut conn = pool.acquire().await.unwrap();
    volume_attachment_established_in(&mut conn, volume_id, vm_id, operation_id, generation)
        .await
        .unwrap()
}

/// Same-node old-agent reports have one identity-less row for two VMs. The
/// row must survive while either VM has an active attachment claim, and a
/// source-only DeleteVm must retire exactly the deleted VM.
#[tokio::test]
async fn identity_less_same_node_survivor_tracks_each_claimant() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-same-home", "node-same-a"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-same-a", "vm-same-b"] {
        review1081_seed_vm(&pool, vm, Some("node-same-a")).await;
    }
    review1081_seed_volume_row(&pool, "vol-same-identity", "node-same-home").await;
    review1081_seed_vds(
        &pool,
        "vol-same-identity",
        5,
        "Attached",
        Some("vm-same-a"),
        None,
    )
    .await;
    for vm in ["vm-same-a", "vm-same-b"] {
        review1081_seed_attachment_op(
            &pool,
            &format!("op-same-attach-{vm}"),
            "AttachVolume",
            "vol-same-identity",
            "Succeeded",
            5,
            Some("node-same-a"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_report_volume(
        &pool,
        "vol-same-identity",
        "node-same-a",
        5,
        "Attached",
        None,
    )
    .await;

    review1081_seed_attachment_op(
        &pool,
        "op-same-detach-a",
        "DetachVolume",
        "vol-same-identity",
        "Running",
        6,
        Some("node-same-a"),
        "vm=vm-same-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-same-detach-a", "vol-same-identity", 6).await;

    assert_eq!(
        review1081_scalar(&pool, "vol-same-identity").await,
        (6, "Attached".into(), None),
        "VM B's active claim must keep the shared identity-less row alive"
    );
    assert_eq!(
        review1081_retirements(&pool, "vol-same-identity").await,
        vec![("vm-same-a".into(), 6)],
        "only the detach target is retired"
    );
    assert!(
        !review1081_established(&pool, "vol-same-identity", "vm-same-a", "op-check-a", 7).await,
        "the retired VM must not borrow VM B's identity-less evidence"
    );
    assert!(
        review1081_established(&pool, "vol-same-identity", "vm-same-b", "op-check-b", 7).await,
        "the surviving VM remains independently established"
    );

    // The source row has no VM identity, so discovery must use VM B's
    // attachment journal plus dispatch-node attribution. VDS names VM A, so
    // this is an evidence-only delete and must not touch VM A's pointer.
    review1081_seed_delete_vm(&pool, "op-same-delete-b", "vm-same-b").await;
    assert_eq!(
        review1081_complete_delete_vm(&pool, "op-same-delete-b", "vm-same-b").await,
        0
    );
    assert_eq!(
        review1081_scalar(&pool, "vol-same-identity").await.1,
        "Available",
        "retiring the last active claimant must converge the scalar"
    );
    assert_eq!(
        review1081_desired(&pool, "vol-same-identity").await,
        (5, Some("vm-same-a".into()), None),
        "source-only DeleteVm must not rewrite the surviving VDS pointer"
    );
    assert!(
        !review1081_established(&pool, "vol-same-identity", "vm-same-b", "op-check-b2", 8).await,
        "DeleteVm retirement must override the old successful attach baseline"
    );
    let source_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-same-identity'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source_rows, 1,
        "the fenced source row is retained as evidence"
    );
}

/// An unplaced VM cannot prove that an identity-less report belongs to a
/// different node, so it fails closed until its own retirement covers the
/// report generation. This must hold for both detach and DeleteVm survivors.
#[tokio::test]
async fn identity_less_unplaced_survivor_fails_closed_for_detach_and_delete() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-unplaced-p1-home", "node-unplaced-p1-a"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-unplaced-p1-a", Some("node-unplaced-p1-a")).await;
    review1081_seed_vm(&pool, "vm-unplaced-p1-b", None).await;

    // Detach leg: VM A is placed, VM B is the unplaced survivor.
    review1081_seed_volume_row(&pool, "vol-unplaced-detach", "node-unplaced-p1-home").await;
    review1081_seed_vds(&pool, "vol-unplaced-detach", 6, "Detached", None, None).await;
    for vm in ["vm-unplaced-p1-a", "vm-unplaced-p1-b"] {
        review1081_seed_attachment_op(
            &pool,
            &format!("op-unplaced-detach-attach-{vm}"),
            "AttachVolume",
            "vol-unplaced-detach",
            "Succeeded",
            5,
            Some("node-unplaced-p1-a"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_report_volume(
        &pool,
        "vol-unplaced-detach",
        "node-unplaced-p1-a",
        5,
        "Attached",
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-unplaced-detach-a",
        "DetachVolume",
        "vol-unplaced-detach",
        "Running",
        6,
        Some("node-unplaced-p1-a"),
        "vm=vm-unplaced-p1-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-unplaced-detach-a", "vol-unplaced-detach", 6).await;
    assert_eq!(
        review1081_scalar(&pool, "vol-unplaced-detach").await,
        (6, "Attached".into(), None),
        "an unplaced live VM must keep identity-less evidence fail-closed"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-unplaced-detach",
            "vm-unplaced-p1-a",
            "op-unplaced-check-a",
            7
        )
        .await
    );
    assert!(
        review1081_established(
            &pool,
            "vol-unplaced-detach",
            "vm-unplaced-p1-b",
            "op-unplaced-check-b",
            7
        )
        .await,
        "the unplaced survivor remains established"
    );

    // DeleteVm leg: deleting the placed VM must leave the unplaced VM's
    // identity-less attachment in place.
    review1081_seed_volume_row(&pool, "vol-unplaced-delete", "node-unplaced-p1-home").await;
    review1081_seed_vds(
        &pool,
        "vol-unplaced-delete",
        5,
        "Attached",
        Some("vm-unplaced-p1-a"),
        None,
    )
    .await;
    for vm in ["vm-unplaced-p1-a", "vm-unplaced-p1-b"] {
        review1081_seed_attachment_op(
            &pool,
            &format!("op-unplaced-delete-attach-{vm}"),
            "AttachVolume",
            "vol-unplaced-delete",
            "Succeeded",
            5,
            Some("node-unplaced-p1-a"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_report_volume(
        &pool,
        "vol-unplaced-delete",
        "node-unplaced-p1-a",
        5,
        "Attached",
        None,
    )
    .await;
    review1081_seed_delete_vm(&pool, "op-unplaced-delete-a", "vm-unplaced-p1-a").await;
    assert_eq!(
        review1081_complete_delete_vm(&pool, "op-unplaced-delete-a", "vm-unplaced-p1-a").await,
        1
    );
    assert_eq!(
        review1081_scalar(&pool, "vol-unplaced-delete").await.1,
        "Attached",
        "DeleteVm of the placed VM must not retire the unplaced survivor"
    );
    let retirement_b: Option<i64> = sqlx::query_scalar(
        "SELECT retired_through_generation FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-unplaced-delete' AND vm_id = 'vm-unplaced-p1-b'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(retirement_b, None);
    assert!(
        review1081_established(
            &pool,
            "vol-unplaced-delete",
            "vm-unplaced-p1-b",
            "op-unplaced-check-delete-b",
            9
        )
        .await
    );
}

/// A co-located VM with no attachment evidence is not a claimant. It must not
/// block another VM's detach, and its own DeleteVm must not pull an unrelated
/// co-located volume into the delete.
#[tokio::test]
async fn identity_less_unrelated_colocated_vm_neither_blocks_nor_discovers_volume() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-colocated-home", "node-colocated-a"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-colocated-a", Some("node-colocated-a")).await;
    review1081_seed_vm(&pool, "vm-colocated-other", Some("node-colocated-a")).await;

    // Detach leg: the unrelated co-located VM has no evidence for this
    // volume, so it cannot keep the identity-less row alive.
    review1081_seed_volume_row(&pool, "vol-colocated-detach", "node-colocated-home").await;
    review1081_seed_vds(&pool, "vol-colocated-detach", 6, "Detached", None, None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-colocated-attach-a",
        "AttachVolume",
        "vol-colocated-detach",
        "Succeeded",
        5,
        Some("node-colocated-a"),
        "vm=vm-colocated-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-colocated-detach",
        "node-colocated-a",
        5,
        "Attached",
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-colocated-detach-a",
        "DetachVolume",
        "vol-colocated-detach",
        "Running",
        6,
        Some("node-colocated-a"),
        "vm=vm-colocated-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-colocated-detach-a", "vol-colocated-detach", 6).await;
    assert_eq!(
        review1081_scalar(&pool, "vol-colocated-detach").await,
        (6, "Available".into(), None),
        "an unrelated co-located VM must not block the real claimant's detach"
    );

    // DeleteVm leg: the unrelated VM's delete must not discover VM A's
    // identity-less source row merely because both VMs share a node.
    review1081_seed_volume_row(&pool, "vol-colocated-delete", "node-colocated-home").await;
    review1081_seed_vds(
        &pool,
        "vol-colocated-delete",
        5,
        "Attached",
        Some("vm-colocated-a"),
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-colocated-delete-attach-a",
        "AttachVolume",
        "vol-colocated-delete",
        "Succeeded",
        5,
        Some("node-colocated-a"),
        "vm=vm-colocated-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-colocated-delete",
        "node-colocated-a",
        5,
        "Attached",
        None,
    )
    .await;
    review1081_seed_delete_vm(&pool, "op-colocated-delete-other", "vm-colocated-other").await;
    assert_eq!(
        review1081_complete_delete_vm(&pool, "op-colocated-delete-other", "vm-colocated-other")
            .await,
        0,
        "an unrelated co-located VM must not pull the volume into DeleteVm"
    );
    assert_eq!(
        review1081_scalar(&pool, "vol-colocated-delete").await,
        (5, "Attached".into(), None)
    );
    let retirements: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-colocated-delete'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retirements, 0);

    // The actual claimant's delete is still discovered and converges it.
    review1081_seed_delete_vm(&pool, "op-colocated-delete-a", "vm-colocated-a").await;
    assert_eq!(
        review1081_complete_delete_vm(&pool, "op-colocated-delete-a", "vm-colocated-a").await,
        1
    );
    assert_eq!(
        review1081_scalar(&pool, "vol-colocated-delete").await.1,
        "Available"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-colocated-delete",
            "vm-colocated-a",
            "op-colocated-check-a",
            9
        )
        .await,
        "DeleteVm retirement must be visible to establishment"
    );
}

/// A VM retired on the same node must not block a later identity-less report
/// when it has no post-retirement attach evidence. A newer report alone is
/// not a re-attach; a new AttachVolume is.
#[tokio::test]
async fn identity_less_previously_retired_colocated_vm_does_not_block_newer_report() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-prior-home", "node-prior-a"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-prior-a", "vm-prior-b"] {
        review1081_seed_vm(&pool, vm, Some("node-prior-a")).await;
    }
    review1081_seed_volume_row(&pool, "vol-prior", "node-prior-home").await;
    review1081_seed_vds(&pool, "vol-prior", 5, "Attached", Some("vm-prior-a"), None).await;
    for vm in ["vm-prior-a", "vm-prior-b"] {
        review1081_seed_attachment_op(
            &pool,
            &format!("op-prior-attach-{vm}"),
            "AttachVolume",
            "vol-prior",
            "Succeeded",
            5,
            Some("node-prior-a"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_report_volume(&pool, "vol-prior", "node-prior-a", 5, "Attached", None).await;

    // Retire VM B first, then let the stale old-agent row advance above B's
    // fence while VM A is still active.
    review1081_seed_attachment_op(
        &pool,
        "op-prior-detach-b",
        "DetachVolume",
        "vol-prior",
        "Running",
        6,
        Some("node-prior-a"),
        "vm=vm-prior-b:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-prior-detach-b", "vol-prior", 6).await;
    review1081_report_volume(&pool, "vol-prior", "node-prior-a", 9, "Attached", None).await;
    assert_eq!(
        review1081_scalar(&pool, "vol-prior").await,
        (9, "Attached".into(), None),
        "VM A remains an active claimant"
    );

    review1081_seed_attachment_op(
        &pool,
        "op-prior-detach-a",
        "DetachVolume",
        "vol-prior",
        "Running",
        10,
        Some("node-prior-a"),
        "vm=vm-prior-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-prior-detach-a", "vol-prior", 10).await;
    assert_eq!(
        review1081_retirements(&pool, "vol-prior").await,
        vec![("vm-prior-a".into(), 10), ("vm-prior-b".into(), 6)]
    );
    assert_eq!(
        review1081_scalar(&pool, "vol-prior").await.1,
        "Available",
        "VM B's retirement below the report generation must not block retirement"
    );
    assert!(
        !review1081_established(&pool, "vol-prior", "vm-prior-a", "op-prior-check-a", 11).await
    );
    assert!(
        !review1081_established(&pool, "vol-prior", "vm-prior-b", "op-prior-check-b", 11).await
    );

    // A bare higher-generation report still does not reactivate VM B.
    review1081_report_volume(&pool, "vol-prior", "node-prior-a", 11, "Attached", None).await;
    assert_eq!(review1081_scalar(&pool, "vol-prior").await.1, "Available");

    // A post-retirement AttachVolume is the ownership evidence that makes a
    // newer identity-less report valid again.
    review1081_seed_attachment_op(
        &pool,
        "op-prior-reattach-b",
        "AttachVolume",
        "vol-prior",
        "Succeeded",
        12,
        Some("node-prior-a"),
        "vm=vm-prior-b:prev=",
        1,
    )
    .await;
    review1081_report_volume(&pool, "vol-prior", "node-prior-a", 12, "Attached", None).await;
    assert_eq!(
        review1081_scalar(&pool, "vol-prior").await,
        (12, "Attached".into(), None)
    );
    assert!(
        review1081_established(&pool, "vol-prior", "vm-prior-b", "op-prior-check-b2", 13).await
    );
    assert!(
        !review1081_established(&pool, "vol-prior", "vm-prior-a", "op-prior-check-a2", 13).await
    );
}

/// Durable retirement must survive hard VM cleanup. A higher identity-less
/// report from the old source is still fenced, and repeated projection must
/// not orphan the row back into the scalar attachment.
#[tokio::test]
async fn identity_less_hard_delete_re_report_re_project_stays_retired() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-hard-home", "node-hard-a"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-hard-a", Some("node-hard-a")).await;
    review1081_seed_volume_row(&pool, "vol-hard", "node-hard-home").await;
    review1081_seed_vds(&pool, "vol-hard", 5, "Attached", Some("vm-hard-a"), None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-hard-attach-a",
        "AttachVolume",
        "vol-hard",
        "Succeeded",
        5,
        Some("node-hard-a"),
        "vm=vm-hard-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(&pool, "vol-hard", "node-hard-a", 5, "Attached", None).await;
    review1081_seed_delete_vm(&pool, "op-hard-delete-a", "vm-hard-a").await;
    assert_eq!(
        review1081_complete_delete_vm(&pool, "op-hard-delete-a", "vm-hard-a").await,
        1
    );
    assert_eq!(review1081_scalar(&pool, "vol-hard").await.1, "Available");
    let retired: (i64, Option<String>) = sqlx::query_as(
        "SELECT retired_through_generation, source_node_id \
         FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-hard' AND vm_id = 'vm-hard-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retired.1.as_deref(), Some("node-hard-a"));

    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-hard-a'")
        .execute(&pool)
        .await
        .unwrap();
    review1081_report_volume(&pool, "vol-hard", "node-hard-a", 9, "Attached", None).await;
    review1081_report_volume(&pool, "vol-hard", "node-hard-home", 10, "Available", None).await;

    assert_eq!(
        review1081_scalar(&pool, "vol-hard").await.1,
        "Available",
        "hard cleanup must not make the old source row claimable again"
    );
    let source: (i64, String, Option<String>) = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id \
         FROM volume_attachment_observed_state \
         WHERE volume_id = 'vol-hard' AND source_node_id = 'node-hard-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source,
        (9, "Attached".into(), None),
        "the stale source row remains durable, fenced evidence"
    );
    let durable: (i64, Option<String>) = sqlx::query_as(
        "SELECT retired_through_generation, source_node_id \
         FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-hard' AND vm_id = 'vm-hard-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        durable, retired,
        "hard cleanup must not alter the retirement"
    );
}

/// The identity-less frozen legacy baseline is retired by any durable
/// retirement once no live claimant remains, even when its generation is
/// above the retirement generation.
#[tokio::test]
async fn identity_less_legacy_generation_9_retires_with_retirement_6_and_no_live_vms() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    review1081_seed_node(&pool, "node-legacy9-home").await;
    review1081_seed_node(&pool, "node-legacy9-vm").await;
    review1081_seed_vm(&pool, "vm-legacy9", Some("node-legacy9-vm")).await;
    review1081_seed_volume_row(&pool, "vol-legacy9", "node-legacy9-home").await;
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-legacy9', 9, 'Attached', NULL, \
                 9, 'Attached', NULL, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_attachment_retirement \
         (volume_id, vm_id, retired_through_generation, source_node_id) \
         VALUES ('vol-legacy9', 'vm-legacy9', 6, 'node-legacy9-vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-legacy9'")
        .execute(&pool)
        .await
        .unwrap();

    review1081_report_volume(
        &pool,
        "vol-legacy9",
        "node-legacy9-home",
        10,
        "Available",
        None,
    )
    .await;

    let scalar: (
        i64,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT observed_generation, runtime_status, attached_vm_id, \
                legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id \
         FROM volume_observed_state WHERE volume_id = 'vol-legacy9'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None)
    );
    assert!(
        scalar.3.is_some_and(|generation| generation >= 9),
        "superseding the frozen baseline must not move its generation back"
    );
    assert_eq!(scalar.4.as_deref(), Some("Available"));
    assert_eq!(scalar.5, None);
    assert!(
        !review1081_established(&pool, "vol-legacy9", "vm-legacy9", "op-legacy9-check", 11).await,
        "establishment must apply the same legacy retirement decision"
    );
}

/// Establishment and failed-operation reverts must use the queried VM's
/// claim on a shared identity-less source row, not whichever VM keeps the
/// scalar projection alive.
#[tokio::test]
async fn identity_less_establishment_and_revert_follow_active_claimants() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-revert-home", "node-revert-a"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-revert-a", "vm-revert-b"] {
        review1081_seed_vm(&pool, vm, Some("node-revert-a")).await;
    }
    review1081_seed_volume_row(&pool, "vol-revert", "node-revert-home").await;
    review1081_seed_vds(
        &pool,
        "vol-revert",
        5,
        "Attached",
        Some("vm-revert-a"),
        None,
    )
    .await;
    for vm in ["vm-revert-a", "vm-revert-b"] {
        review1081_seed_attachment_op(
            &pool,
            &format!("op-revert-attach-{vm}"),
            "AttachVolume",
            "vol-revert",
            "Succeeded",
            5,
            Some("node-revert-a"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_report_volume(&pool, "vol-revert", "node-revert-a", 5, "Attached", None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-revert-detach-a",
        "DetachVolume",
        "vol-revert",
        "Running",
        6,
        Some("node-revert-a"),
        "vm=vm-revert-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-revert-detach-a", "vol-revert", 6).await;
    assert_eq!(
        review1081_scalar(&pool, "vol-revert").await,
        (6, "Attached".into(), None)
    );

    // Failed detach of retired VM A: the identity-less row is alive for VM B,
    // but it must not resurrect A through the revert path.
    review1081_seed_vds(
        &pool,
        "vol-revert",
        7,
        "Detached",
        None,
        Some("op-revert-failed-detach-a"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-revert-failed-detach-a",
        "DetachVolume",
        "vol-revert",
        "Accepted",
        7,
        Some("node-revert-a"),
        "vm=vm-revert-a:force=false",
        0,
    )
    .await;
    review1081_terminal(
        &pool,
        "op-revert-failed-detach-a",
        "DetachVolume",
        "vol-revert",
        7,
    )
    .await;
    assert_eq!(
        review1081_desired(&pool, "vol-revert").await,
        (7, None, Some("op-revert-failed-detach-a".into())),
        "a failed detach must not restore a VM retired before the attempt"
    );

    // Failed detach of surviving VM B: the same identity-less row is valid
    // evidence for B, so the revert must restore B.
    review1081_seed_vds(
        &pool,
        "vol-revert",
        8,
        "Detached",
        None,
        Some("op-revert-failed-detach-b"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-revert-failed-detach-b",
        "DetachVolume",
        "vol-revert",
        "Accepted",
        8,
        Some("node-revert-a"),
        "vm=vm-revert-b:force=false",
        0,
    )
    .await;
    review1081_terminal(
        &pool,
        "op-revert-failed-detach-b",
        "DetachVolume",
        "vol-revert",
        8,
    )
    .await;
    assert_eq!(
        review1081_desired(&pool, "vol-revert").await,
        (
            8,
            Some("vm-revert-b".into()),
            Some("op-revert-failed-detach-b".into())
        ),
        "the surviving VM's failed detach must restore its live attachment"
    );

    // Attach prev= uses the same authority. A failed attach of A whose
    // optimistic prev= names B restores B, while a later failed attach of B
    // whose prev= names retired A restores detached instead.
    review1081_seed_vds(
        &pool,
        "vol-revert",
        9,
        "Attached",
        Some("vm-revert-a"),
        Some("op-revert-failed-attach-a"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-revert-failed-attach-a",
        "AttachVolume",
        "vol-revert",
        "Accepted",
        9,
        Some("node-revert-a"),
        "vm=vm-revert-a:prev=vm-revert-b",
        0,
    )
    .await;
    review1081_terminal(
        &pool,
        "op-revert-failed-attach-a",
        "AttachVolume",
        "vol-revert",
        9,
    )
    .await;
    assert_eq!(
        review1081_desired(&pool, "vol-revert").await,
        (
            9,
            Some("vm-revert-b".into()),
            Some("op-revert-failed-attach-a".into())
        ),
        "attach prev= must restore a surviving VM"
    );

    review1081_seed_vds(
        &pool,
        "vol-revert",
        10,
        "Attached",
        Some("vm-revert-b"),
        Some("op-revert-failed-attach-b"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-revert-failed-attach-b",
        "AttachVolume",
        "vol-revert",
        "Accepted",
        10,
        Some("node-revert-a"),
        "vm=vm-revert-b:prev=vm-revert-a",
        0,
    )
    .await;
    review1081_terminal(
        &pool,
        "op-revert-failed-attach-b",
        "AttachVolume",
        "vol-revert",
        10,
    )
    .await;
    assert_eq!(
        review1081_desired(&pool, "vol-revert").await,
        (10, None, Some("op-revert-failed-attach-b".into())),
        "attach prev= must not restore a retired VM"
    );
}

/// A placed VM with no active attachment evidence must not own an
/// identity-less source row merely because it runs on the reporting node.
/// Projection and establishment use the same claimant model, and a
/// source-attributable retirement must not make the row positive again.
#[tokio::test]
async fn identity_less_source_requires_active_claimant_for_placed_vm() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-preretire-home", "node-preretire-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-preretire", Some("node-preretire-vm")).await;
    review1081_seed_volume_row(&pool, "vol-preretire", "node-preretire-home").await;
    // No attachment claim in VDS and no successful attach journal entry.
    review1081_seed_vds(&pool, "vol-preretire", 4, "Detached", None, None).await;
    review1081_report_volume(
        &pool,
        "vol-preretire",
        "node-preretire-vm",
        5,
        "Attached",
        None,
    )
    .await;

    assert_eq!(
        review1081_scalar(&pool, "vol-preretire").await,
        (5, "Available".into(), None),
        "placement without active attachment evidence is not identity-less authority"
    );
    assert!(
        !review1081_established(&pool, "vol-preretire", "vm-preretire", "op-preretire-a", 6).await,
        "establishment must use the same claimant model as the scalar projection"
    );

    // A different VM's durable retirement is attributable to the same source
    // but is not this VM's retirement. It still cannot make the row positive
    // for a placed VM with no attachment evidence.
    review1081_seed_vm(&pool, "vm-preretire-other", Some("node-preretire-vm")).await;
    sqlx::query(
        "INSERT INTO volume_attachment_retirement \
         (volume_id, vm_id, retired_through_generation, source_node_id) \
         VALUES ('vol-preretire', 'vm-preretire-other', 5, 'node-preretire-vm')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-preretire",
        "node-preretire-home",
        7,
        "Available",
        None,
    )
    .await;
    assert_eq!(
        review1081_scalar(&pool, "vol-preretire").await.1,
        "Available",
        "a source-attributable retirement cannot create a claimant"
    );
    assert!(
        !review1081_established(&pool, "vol-preretire", "vm-preretire", "op-preretire-b", 8).await,
        "after source retirement, placement without attachment evidence is not a claim"
    );

    // Authoritative source telemetry still clears it even before retirement.
    review1081_report_volume(
        &pool,
        "vol-preretire",
        "node-preretire-vm",
        9,
        "Available",
        None,
    )
    .await;
    assert!(
        !review1081_established(&pool, "vol-preretire", "vm-preretire", "op-preretire-c", 10).await,
        "authoritative Available must remain proof of detachment"
    );
}

// ── #1081 final cross-issue review regressions ──────────────────────────────

/// HIGH 1: a home-node report is not authoritative for a VM placed on another
/// node, whether it names that VM or omits the identity. The authoritative
/// VM-node clear must survive the stale positive row.
#[tokio::test]
async fn cross_review_non_authoritative_home_rows_cannot_override_vm_clear() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-home", "node-cr-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-home", Some("node-cr-vm")).await;

    for (volume_id, attached_vm_id) in [
        ("vol-cr-home-named", Some("vm-cr-home")),
        ("vol-cr-home-unknown", None),
    ] {
        review1081_seed_volume_row(&pool, volume_id, "node-cr-home").await;
        review1081_report_volume(&pool, volume_id, "node-cr-vm", 5, "Available", None).await;
        review1081_report_volume(
            &pool,
            volume_id,
            "node-cr-home",
            10,
            "Attached",
            attached_vm_id,
        )
        .await;
        let scalar = review1081_scalar(&pool, volume_id).await;
        assert_eq!(
            (scalar.1.as_str(), scalar.2.as_deref()),
            ("Available", None),
            "non-authoritative home report {attached_vm_id:?} must not override the VM-node clear"
        );
    }
}

/// HIGH 1: an old-agent home report without VM identity must not mask the
/// successful detach of the only VM on its authoritative node.
#[tokio::test]
async fn cross_review_identity_less_home_report_does_not_mask_detach() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-detach-home", "node-cr-detach-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-detach", Some("node-cr-detach-vm")).await;
    review1081_seed_volume_row(&pool, "vol-cr-detach-home", "node-cr-detach-home").await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-home-attach",
        "AttachVolume",
        "vol-cr-detach-home",
        "Succeeded",
        5,
        Some("node-cr-detach-vm"),
        "vm=vm-cr-detach:prev=",
        1,
    )
    .await;
    review1081_seed_vds(&pool, "vol-cr-detach-home", 6, "Detached", None, None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-home-detach",
        "DetachVolume",
        "vol-cr-detach-home",
        "Running",
        6,
        Some("node-cr-detach-vm"),
        "vm=vm-cr-detach:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-detach-home",
        "node-cr-detach-vm",
        5,
        "Attached",
        Some("vm-cr-detach"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-detach-home",
        "node-cr-detach-home",
        5,
        "Attached",
        None,
    )
    .await;

    review1081_complete_detach(&pool, "op-cr-home-detach", "vol-cr-detach-home", 6).await;

    let scalar = review1081_scalar(&pool, "vol-cr-detach-home").await;
    assert_eq!(
        (scalar.0, scalar.1.as_str(), scalar.2.as_deref()),
        (6, "Available", None),
        "home-node identity-less telemetry must not resurrect the detached VM"
    );
}

/// HIGH 2: the source row can name only one same-node VM. After that VM is
/// retired by DeleteVm, the survivor's folded successful attach must keep the
/// scalar projection attached.
#[tokio::test]
async fn cross_review_same_node_delete_projects_journal_survivor() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-del-home", "node-cr-del-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-cr-del-a", "vm-cr-del-b"] {
        review1081_seed_vm(&pool, vm, Some("node-cr-del-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-cr-del", "node-cr-del-home").await;
    for (op, generation, vm) in [
        ("op-cr-del-attach-a", 5, "vm-cr-del-a"),
        ("op-cr-del-attach-b", 6, "vm-cr-del-b"),
    ] {
        review1081_seed_attachment_op(
            &pool,
            op,
            "AttachVolume",
            "vol-cr-del",
            "Succeeded",
            generation,
            Some("node-cr-del-vm"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_seed_vds(
        &pool,
        "vol-cr-del",
        6,
        "Attached",
        Some("vm-cr-del-b"),
        None,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-del",
        "node-cr-del-vm",
        5,
        "Attached",
        Some("vm-cr-del-a"),
    )
    .await;
    review1081_seed_delete_vm(&pool, "op-cr-del-a", "vm-cr-del-a").await;

    review1081_complete_delete_vm(&pool, "op-cr-del-a", "vm-cr-del-a").await;

    let scalar = review1081_scalar(&pool, "vol-cr-del").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-cr-del-b")),
        "deleting the lexicographically first VM must not detach its same-node survivor"
    );
    assert!(
        review1081_established(&pool, "vol-cr-del", "vm-cr-del-b", "op-cr-del-check-b", 8).await
    );
}

/// HIGH 2: the same survivor rule applies to a successful DetachVolume, not
/// only DeleteVm.
#[tokio::test]
async fn cross_review_same_node_detach_projects_journal_survivor() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-share-home", "node-cr-share-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-cr-share-a", "vm-cr-share-b"] {
        review1081_seed_vm(&pool, vm, Some("node-cr-share-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-cr-share", "node-cr-share-home").await;
    for (op, generation, vm) in [
        ("op-cr-share-attach-a", 5, "vm-cr-share-a"),
        ("op-cr-share-attach-b", 6, "vm-cr-share-b"),
    ] {
        review1081_seed_attachment_op(
            &pool,
            op,
            "AttachVolume",
            "vol-cr-share",
            "Succeeded",
            generation,
            Some("node-cr-share-vm"),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_seed_vds(&pool, "vol-cr-share", 7, "Detached", None, None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-share-detach-a",
        "DetachVolume",
        "vol-cr-share",
        "Running",
        7,
        Some("node-cr-share-vm"),
        "vm=vm-cr-share-a:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-share",
        "node-cr-share-vm",
        5,
        "Attached",
        Some("vm-cr-share-a"),
    )
    .await;

    review1081_complete_detach(&pool, "op-cr-share-detach-a", "vol-cr-share", 7).await;

    let scalar = review1081_scalar(&pool, "vol-cr-share").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-cr-share-b")),
        "detaching one same-node VM must leave the other's attachment projected"
    );
    assert!(
        review1081_established(
            &pool,
            "vol-cr-share",
            "vm-cr-share-b",
            "op-cr-share-check-b",
            8
        )
        .await
    );
}

/// HIGH 3: pre-0098 journals have no retirement rows. A later successful
/// detach must cancel the earlier attach so a co-located VM that has already
/// detached cannot keep an identity-less row alive.
#[tokio::test]
async fn cross_review_legacy_successful_detach_cancels_attach_claim() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-fold-home", "node-cr-fold-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-cr-fold-a", "vm-cr-fold-b"] {
        review1081_seed_vm(&pool, vm, Some("node-cr-fold-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-cr-fold", "node-cr-fold-home").await;

    // Historical pre-0098 attach+detach of B. These rows have no dispatch
    // node and no retirement can exist for them.
    for (op, operation_type, generation, vm) in [
        ("op-cr-fold-b-old-attach", "AttachVolume", 3, "vm-cr-fold-b"),
        ("op-cr-fold-b-old-detach", "DetachVolume", 4, "vm-cr-fold-b"),
    ] {
        review1081_seed_attachment_op(
            &pool,
            op,
            operation_type,
            "vol-cr-fold",
            "Succeeded",
            generation,
            None,
            &format!(
                "vm={vm}:{}",
                if operation_type == "AttachVolume" {
                    "prev="
                } else {
                    "force=false"
                }
            ),
            1,
        )
        .await;
    }
    review1081_seed_attachment_op(
        &pool,
        "op-cr-fold-a-attach",
        "AttachVolume",
        "vol-cr-fold",
        "Succeeded",
        5,
        Some("node-cr-fold-vm"),
        "vm=vm-cr-fold-a:prev=",
        1,
    )
    .await;
    review1081_seed_vds(&pool, "vol-cr-fold", 6, "Detached", None, None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-fold-a-detach",
        "DetachVolume",
        "vol-cr-fold",
        "Running",
        6,
        Some("node-cr-fold-vm"),
        "vm=vm-cr-fold-a:force=false",
        1,
    )
    .await;
    review1081_report_volume(&pool, "vol-cr-fold", "node-cr-fold-vm", 5, "Attached", None).await;

    review1081_complete_detach(&pool, "op-cr-fold-a-detach", "vol-cr-fold", 6).await;

    let scalar = review1081_scalar(&pool, "vol-cr-fold").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "B's historical successful detach must leave no claimant behind"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-fold",
            "vm-cr-fold-b",
            "op-cr-fold-check-b",
            7
        )
        .await
    );
}

/// HIGH 3: the same folded journal must drive DeleteVm discovery. A VM whose
/// only attachment was consumed by a successful detach must not be selected as
/// an affected current attachment.
#[tokio::test]
async fn cross_review_delete_vm_ignores_historically_detached_vm() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-stale-home", "node-cr-stale-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-cr-stale-a", "vm-cr-stale-b"] {
        review1081_seed_vm(&pool, vm, Some("node-cr-stale-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-cr-stale", "node-cr-stale-home").await;
    for (op, operation_type, generation, vm) in [
        ("op-cr-stale-b-attach", "AttachVolume", 3, "vm-cr-stale-b"),
        ("op-cr-stale-b-detach", "DetachVolume", 4, "vm-cr-stale-b"),
        ("op-cr-stale-a-attach", "AttachVolume", 5, "vm-cr-stale-a"),
    ] {
        review1081_seed_attachment_op(
            &pool,
            op,
            operation_type,
            "vol-cr-stale",
            "Succeeded",
            generation,
            None,
            &format!(
                "vm={vm}:{}",
                if operation_type == "AttachVolume" {
                    "prev="
                } else {
                    "force=false"
                }
            ),
            1,
        )
        .await;
    }
    review1081_seed_vds(
        &pool,
        "vol-cr-stale",
        5,
        "Attached",
        Some("vm-cr-stale-a"),
        None,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-stale",
        "node-cr-stale-vm",
        5,
        "Attached",
        None,
    )
    .await;
    review1081_seed_delete_vm(&pool, "op-cr-stale-delete-b", "vm-cr-stale-b").await;

    review1081_complete_delete_vm(&pool, "op-cr-stale-delete-b", "vm-cr-stale-b").await;

    assert!(
        review1081_retirements(&pool, "vol-cr-stale")
            .await
            .iter()
            .all(|(vm_id, _)| vm_id != "vm-cr-stale-b"),
        "deleting an already-detached VM must not create retirement evidence"
    );
}

/// HIGH 4: a source-only DeleteVm must discover an identity-less frozen
/// legacy baseline when the attachment journal attributes it to the VM.
#[tokio::test]
async fn cross_review_delete_vm_discovers_identity_less_legacy_baseline() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-base-home", "node-cr-base-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-cr-base-a", "vm-cr-base-b"] {
        review1081_seed_vm(&pool, vm, Some("node-cr-base-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-cr-base", "node-cr-base-home").await;
    sqlx::query(
        "INSERT INTO volume_observed_state \
         (volume_id, observed_generation, runtime_status, attached_vm_id, \
          legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id, \
          observed_at, updated_at) \
         VALUES ('vol-cr-base', 4, 'Attached', NULL, 4, 'Attached', NULL, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (op, generation, vm) in [
        ("op-cr-base-attach-b", 3, "vm-cr-base-b"),
        ("op-cr-base-attach-a", 4, "vm-cr-base-a"),
    ] {
        review1081_seed_attachment_op(
            &pool,
            op,
            "AttachVolume",
            "vol-cr-base",
            "Succeeded",
            generation,
            None,
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_seed_vds(
        &pool,
        "vol-cr-base",
        4,
        "Attached",
        Some("vm-cr-base-a"),
        None,
    )
    .await;
    review1081_seed_delete_vm(&pool, "op-cr-base-delete-b", "vm-cr-base-b").await;

    review1081_complete_delete_vm(&pool, "op-cr-base-delete-b", "vm-cr-base-b").await;

    assert!(
        review1081_retirements(&pool, "vol-cr-base")
            .await
            .iter()
            .any(|(vm_id, _)| vm_id == "vm-cr-base-b"),
        "DeleteVm must retire the journal-attributed identity-less baseline"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-base",
            "vm-cr-base-b",
            "op-cr-base-check-b",
            8
        )
        .await
    );
    assert!(
        review1081_established(
            &pool,
            "vol-cr-base",
            "vm-cr-base-a",
            "op-cr-base-check-a",
            8
        )
        .await
    );
}

/// HIGH 5: DeleteVm must attribute retirement to the old source/journal node
/// that selected the identity-less row, not the VM's current placement.
#[tokio::test]
async fn cross_review_delete_vm_retires_journal_source_node() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-move-home", "node-cr-move-a", "node-cr-move-b"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-moved", Some("node-cr-move-b")).await;
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, target_node_id) \
         VALUES ('vm-cr-moved', 1, 'node-cr-move-b')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_seed_volume_row(&pool, "vol-cr-moved", "node-cr-move-home").await;
    review1081_seed_vds(
        &pool,
        "vol-cr-moved",
        5,
        "Attached",
        Some("vm-cr-moved"),
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-moved-attach",
        "AttachVolume",
        "vol-cr-moved",
        "Succeeded",
        5,
        Some("node-cr-move-a"),
        "vm=vm-cr-moved:prev=",
        1,
    )
    .await;
    review1081_report_volume(&pool, "vol-cr-moved", "node-cr-move-a", 5, "Attached", None).await;
    review1081_seed_delete_vm(&pool, "op-cr-moved-delete", "vm-cr-moved").await;

    review1081_complete_delete_vm(&pool, "op-cr-moved-delete", "vm-cr-moved").await;

    let source_node: Option<String> = sqlx::query_scalar(
        "SELECT source_node_id FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-cr-moved' AND vm_id = 'vm-cr-moved'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source_node.as_deref(),
        Some("node-cr-move-a"),
        "retirement must cover the old source row selected through the journal"
    );
    let scalar = review1081_scalar(&pool, "vol-cr-moved").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "the old-node identity-less source row must be retired"
    );
}

/// MEDIUM 6: a retired unplaced VM must not be resurrected by a later
/// volume-wide identity-less report generation without new attachment
/// evidence.
#[tokio::test]
async fn cross_review_retired_unplaced_vm_ignores_stale_higher_generation() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-cr-unplaced-home", "node-cr-unplaced-a"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-cr-unplaced", None).await;
    review1081_seed_volume_row(&pool, "vol-cr-unplaced", "node-cr-unplaced-home").await;
    review1081_seed_vds(&pool, "vol-cr-unplaced", 6, "Detached", None, None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-cr-unplaced-detach",
        "DetachVolume",
        "vol-cr-unplaced",
        "Running",
        6,
        Some("node-cr-unplaced-a"),
        "vm=vm-cr-unplaced:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-cr-unplaced",
        "node-cr-unplaced-a",
        5,
        "Attached",
        None,
    )
    .await;

    review1081_complete_detach(&pool, "op-cr-unplaced-detach", "vol-cr-unplaced", 6).await;

    let retirement: (i64, Option<String>) = sqlx::query_as(
        "SELECT retired_through_generation, source_node_id \
         FROM volume_attachment_retirement \
         WHERE volume_id = 'vol-cr-unplaced' AND vm_id = 'vm-cr-unplaced'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retirement, (6, Some("node-cr-unplaced-a".into())));
    assert_eq!(
        review1081_scalar(&pool, "vol-cr-unplaced").await.1,
        "Available"
    );

    review1081_report_volume(
        &pool,
        "vol-cr-unplaced",
        "node-cr-unplaced-a",
        9,
        "Attached",
        None,
    )
    .await;

    let scalar = review1081_scalar(&pool, "vol-cr-unplaced").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "a newer volume-wide report generation is not re-attach evidence"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-cr-unplaced",
            "vm-cr-unplaced",
            "op-cr-unplaced-check",
            10
        )
        .await
    );
}

// ── #1081 final independent-review regressions ───────────────────────────────

async fn review1081_retirement_source_nodes(
    pool: &StorePool,
    volume_id: &str,
    vm_id: &str,
) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT source_node_id FROM volume_attachment_retirement_source
         WHERE volume_id = ?1 AND vm_id = ?2 ORDER BY source_node_id",
    )
    .bind(volume_id)
    .bind(vm_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn review1081_assert_survivor(
    pool: &StorePool,
    volume_id: &str,
    survivor_vm_id: &str,
    retired_vm_id: &str,
    label: &str,
) {
    let scalar = review1081_scalar(pool, volume_id).await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some(survivor_vm_id)),
        "{label}: globally active journal survivor was lost: {scalar:?}"
    );
    assert!(
        review1081_established(pool, volume_id, survivor_vm_id, "op-survivor-check", 20).await,
        "{label}: survivor must remain established"
    );
    assert!(
        !review1081_established(pool, volume_id, retired_vm_id, "op-retired-check", 20).await,
        "{label}: retired VM must not remain established"
    );
}

/// A source row names at most one VM. Retirement of that VM must not erase a
/// different VM whose successful attachment is journal-proven on another node
/// or while unplaced.
#[tokio::test]
async fn review1081_global_journal_survivors_survive_source_retirement() {
    // Named source row on node A, survivor attached on node B.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["node-global-home", "node-global-a", "node-global-b"] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-global-a", Some("node-global-a")).await;
        review1081_seed_vm(&pool, "vm-global-b", Some("node-global-b")).await;
        review1081_seed_volume_row(&pool, "vol-global-named", "node-global-home").await;
        review1081_seed_vds(
            &pool,
            "vol-global-named",
            6,
            "Attached",
            Some("vm-global-b"),
            None,
        )
        .await;
        for (op, vm, node, generation) in [
            ("op-global-named-a", "vm-global-a", "node-global-a", 5),
            ("op-global-named-b", "vm-global-b", "node-global-b", 6),
        ] {
            review1081_seed_attachment_op(
                &pool,
                op,
                "AttachVolume",
                "vol-global-named",
                "Succeeded",
                generation,
                Some(node),
                &format!("vm={vm}:prev="),
                1,
            )
            .await;
        }
        review1081_report_volume(
            &pool,
            "vol-global-named",
            "node-global-a",
            5,
            "Attached",
            Some("vm-global-a"),
        )
        .await;
        review1081_seed_delete_vm(&pool, "op-global-named-delete-a", "vm-global-a").await;
        review1081_complete_delete_vm(&pool, "op-global-named-delete-a", "vm-global-a").await;

        review1081_assert_survivor(
            &pool,
            "vol-global-named",
            "vm-global-b",
            "vm-global-a",
            "cross-node named source",
        )
        .await;
    }

    // Identity-less source row on node A must not erase a journal-proven
    // survivor on node B when A's VM detaches.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["node-global-home", "node-global-a", "node-global-b"] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-global-a", Some("node-global-a")).await;
        review1081_seed_vm(&pool, "vm-global-b", Some("node-global-b")).await;
        review1081_seed_volume_row(&pool, "vol-global-unknown", "node-global-home").await;
        review1081_seed_vds(
            &pool,
            "vol-global-unknown",
            6,
            "Attached",
            Some("vm-global-b"),
            None,
        )
        .await;
        for (op, vm, node, generation) in [
            ("op-global-unknown-a", "vm-global-a", "node-global-a", 5),
            ("op-global-unknown-b", "vm-global-b", "node-global-b", 6),
        ] {
            review1081_seed_attachment_op(
                &pool,
                op,
                "AttachVolume",
                "vol-global-unknown",
                "Succeeded",
                generation,
                Some(node),
                &format!("vm={vm}:prev="),
                1,
            )
            .await;
        }
        review1081_report_volume(
            &pool,
            "vol-global-unknown",
            "node-global-a",
            5,
            "Attached",
            None,
        )
        .await;
        review1081_seed_vds(&pool, "vol-global-unknown", 7, "Detached", None, None).await;
        review1081_seed_attachment_op(
            &pool,
            "op-global-unknown-detach-a",
            "DetachVolume",
            "vol-global-unknown",
            "Running",
            7,
            Some("node-global-a"),
            "vm=vm-global-a:force=false",
            1,
        )
        .await;
        review1081_complete_detach(&pool, "op-global-unknown-detach-a", "vol-global-unknown", 7)
            .await;

        review1081_assert_survivor(
            &pool,
            "vol-global-unknown",
            "vm-global-b",
            "vm-global-a",
            "cross-node identity-less source",
        )
        .await;
    }

    // A named source row must not erase an unplaced survivor with explicit
    // attach evidence.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["node-global-home", "node-global-a"] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-global-a", Some("node-global-a")).await;
        review1081_seed_vm(&pool, "vm-global-unplaced", None).await;
        review1081_seed_volume_row(&pool, "vol-global-unplaced", "node-global-home").await;
        review1081_seed_vds(
            &pool,
            "vol-global-unplaced",
            6,
            "Attached",
            Some("vm-global-unplaced"),
            None,
        )
        .await;
        for (op, vm, generation) in [
            ("op-global-unplaced-a", "vm-global-a", 5),
            ("op-global-unplaced-b", "vm-global-unplaced", 6),
        ] {
            review1081_seed_attachment_op(
                &pool,
                op,
                "AttachVolume",
                "vol-global-unplaced",
                "Succeeded",
                generation,
                Some("node-global-a"),
                &format!("vm={vm}:prev="),
                1,
            )
            .await;
        }
        review1081_report_volume(
            &pool,
            "vol-global-unplaced",
            "node-global-a",
            5,
            "Attached",
            Some("vm-global-a"),
        )
        .await;
        review1081_seed_delete_vm(&pool, "op-global-unplaced-delete-a", "vm-global-a").await;
        review1081_complete_delete_vm(&pool, "op-global-unplaced-delete-a", "vm-global-a").await;

        review1081_assert_survivor(
            &pool,
            "vol-global-unplaced",
            "vm-global-unplaced",
            "vm-global-a",
            "unplaced journal survivor",
        )
        .await;
    }
}

/// Fresh review HIGH: global survivor reconstruction must not depend on a
/// source row that names the retired VM. The surviving VM's own journal and
/// desired evidence is sufficient with zero rows, a home Available row, or a
/// late identity-less home report.
#[tokio::test]
async fn review1081_survivors_without_retired_source_rows_remain_projected() {
    for scenario in ["zero-source", "home-available", "late-home-identity-less"] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in [
            "node-no-retired-home",
            "node-no-retired-a",
            "node-no-retired-b",
        ] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-no-retired-a", Some("node-no-retired-a")).await;
        review1081_seed_vm(&pool, "vm-no-retired-b", Some("node-no-retired-b")).await;
        review1081_seed_volume_row(&pool, "vol-no-retired", "node-no-retired-home").await;

        let generation = if scenario == "late-home-identity-less" {
            6
        } else {
            7
        };
        review1081_seed_vds(
            &pool,
            "vol-no-retired",
            generation,
            "Attached",
            Some("vm-no-retired-b"),
            None,
        )
        .await;
        for (operation_id, vm, node, attach_generation) in [
            (
                "op-no-retired-attach-a",
                "vm-no-retired-a",
                "node-no-retired-a",
                5,
            ),
            (
                "op-no-retired-attach-b",
                "vm-no-retired-b",
                "node-no-retired-b",
                6,
            ),
        ] {
            review1081_seed_attachment_op(
                &pool,
                operation_id,
                "AttachVolume",
                "vol-no-retired",
                "Succeeded",
                attach_generation,
                Some(node),
                &format!("vm={vm}:prev="),
                1,
            )
            .await;
        }
        review1081_seed_attachment_op(
            &pool,
            "op-no-retired-detach-a",
            "DetachVolume",
            "vol-no-retired",
            "Running",
            generation,
            Some("node-no-retired-a"),
            "vm=vm-no-retired-a:force=false",
            1,
        )
        .await;

        if scenario == "home-available" {
            review1081_report_volume(
                &pool,
                "vol-no-retired",
                "node-no-retired-home",
                8,
                "Available",
                None,
            )
            .await;
        }
        if scenario == "late-home-identity-less" {
            review1081_seed_vm(&pool, "vm-no-retired-home", Some("node-no-retired-home")).await;
        }

        review1081_complete_detach(
            &pool,
            "op-no-retired-detach-a",
            "vol-no-retired",
            generation as u64,
        )
        .await;

        if scenario == "late-home-identity-less" {
            review1081_report_volume(
                &pool,
                "vol-no-retired",
                "node-no-retired-home",
                7,
                "Attached",
                None,
            )
            .await;
        }

        review1081_assert_survivor(
            &pool,
            "vol-no-retired",
            "vm-no-retired-b",
            "vm-no-retired-a",
            scenario,
        )
        .await;
    }
}

/// Fresh review HIGH: a same-node source row names only one VM. After that VM
/// is retired, the row must not remain an OtherIdentity blocker for a survivor
/// whose only independent evidence is desired state.
#[tokio::test]
async fn review1081_desired_only_same_node_survivor_remains_established() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-desired-survivor-home", "node-desired-survivor-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-desired-survivor-a", "vm-desired-survivor-b"] {
        review1081_seed_vm(&pool, vm, Some("node-desired-survivor-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-desired-survivor", "node-desired-survivor-home").await;
    review1081_seed_vds(
        &pool,
        "vol-desired-survivor",
        7,
        "Attached",
        Some("vm-desired-survivor-b"),
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-desired-survivor-attach-a",
        "AttachVolume",
        "vol-desired-survivor",
        "Succeeded",
        5,
        Some("node-desired-survivor-vm"),
        "vm=vm-desired-survivor-a:prev=",
        1,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-desired-survivor-detach-a",
        "DetachVolume",
        "vol-desired-survivor",
        "Running",
        7,
        Some("node-desired-survivor-vm"),
        "vm=vm-desired-survivor-a:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-desired-survivor",
        "node-desired-survivor-vm",
        5,
        "Attached",
        Some("vm-desired-survivor-a"),
    )
    .await;
    review1081_complete_detach(
        &pool,
        "op-desired-survivor-detach-a",
        "vol-desired-survivor",
        7,
    )
    .await;

    review1081_assert_survivor(
        &pool,
        "vol-desired-survivor",
        "vm-desired-survivor-b",
        "vm-desired-survivor-a",
        "same-node desired-only survivor",
    )
    .await;
}

/// Fresh review HIGH: desired-only survivor evidence is global too. A's
/// detach can leave no source rows at all; B must still be projected and
/// established from its independent desired attachment.
#[tokio::test]
async fn review1081_desired_only_survivor_without_source_rows() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in [
        "node-desired-empty-home",
        "node-desired-empty-a",
        "node-desired-empty-b",
    ] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-desired-empty-a", Some("node-desired-empty-a")).await;
    review1081_seed_vm(&pool, "vm-desired-empty-b", Some("node-desired-empty-b")).await;
    review1081_seed_volume_row(&pool, "vol-desired-empty", "node-desired-empty-home").await;
    review1081_seed_vds(
        &pool,
        "vol-desired-empty",
        7,
        "Attached",
        Some("vm-desired-empty-b"),
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-desired-empty-attach-a",
        "AttachVolume",
        "vol-desired-empty",
        "Succeeded",
        5,
        Some("node-desired-empty-a"),
        "vm=vm-desired-empty-a:prev=",
        1,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-desired-empty-detach-a",
        "DetachVolume",
        "vol-desired-empty",
        "Running",
        7,
        Some("node-desired-empty-a"),
        "vm=vm-desired-empty-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-desired-empty-detach-a", "vol-desired-empty", 7).await;

    review1081_assert_survivor(
        &pool,
        "vol-desired-empty",
        "vm-desired-empty-b",
        "vm-desired-empty-a",
        "desired-only survivor with zero source rows",
    )
    .await;
}

/// Fresh review HIGH: a journal-proven survivor must not override its own
/// placement node's authoritative Available report. Scalar projection only:
/// the successful-journal establishment baseline intentionally remains
/// governed by its existing ambiguous-run/retirement rules.
#[tokio::test]
async fn review1081_journal_survivor_own_authoritative_clear_restores_available() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in [
        "node-journal-clear-home",
        "node-journal-clear-a",
        "node-journal-clear-b",
    ] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-journal-clear-a", Some("node-journal-clear-a")).await;
    review1081_seed_vm(&pool, "vm-journal-clear-b", Some("node-journal-clear-b")).await;
    review1081_seed_volume_row(&pool, "vol-journal-clear", "node-journal-clear-home").await;
    review1081_seed_vds(
        &pool,
        "vol-journal-clear",
        7,
        "Attached",
        Some("vm-journal-clear-b"),
        None,
    )
    .await;
    for (operation_id, vm, node, generation) in [
        (
            "op-journal-clear-attach-a",
            "vm-journal-clear-a",
            "node-journal-clear-a",
            5,
        ),
        (
            "op-journal-clear-attach-b",
            "vm-journal-clear-b",
            "node-journal-clear-b",
            6,
        ),
    ] {
        review1081_seed_attachment_op(
            &pool,
            operation_id,
            "AttachVolume",
            "vol-journal-clear",
            "Succeeded",
            generation,
            Some(node),
            &format!("vm={vm}:prev="),
            1,
        )
        .await;
    }
    review1081_seed_attachment_op(
        &pool,
        "op-journal-clear-detach-a",
        "DetachVolume",
        "vol-journal-clear",
        "Running",
        7,
        Some("node-journal-clear-a"),
        "vm=vm-journal-clear-a:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-journal-clear",
        "node-journal-clear-a",
        5,
        "Attached",
        Some("vm-journal-clear-a"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-journal-clear",
        "node-journal-clear-b",
        8,
        "Available",
        None,
    )
    .await;
    assert!(
        !review1081_established(
            &pool,
            "vol-journal-clear",
            "vm-journal-clear-b",
            "op-journal-clear-pre-complete-check-b",
            10,
        )
        .await,
        "the survivor's own clear must fence establishment before A's detach completes"
    );
    review1081_complete_detach(&pool, "op-journal-clear-detach-a", "vol-journal-clear", 7).await;

    let scalar = review1081_scalar(&pool, "vol-journal-clear").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "the survivor's own authoritative clear must beat stale journal evidence"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-journal-clear",
            "vm-journal-clear-b",
            "op-journal-clear-check-b",
            10,
        )
        .await,
        "the survivor's own clear must keep establishment fenced after A's detach"
    );
}

/// Fresh review HIGH: desired-only evidence must also yield to the survivor's
/// own authoritative Available report, including establishment.
#[tokio::test]
async fn review1081_desired_survivor_own_authoritative_clear_disestablishes() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-desired-clear-home", "node-desired-clear-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-desired-clear-a", "vm-desired-clear-b"] {
        review1081_seed_vm(&pool, vm, Some("node-desired-clear-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-desired-clear", "node-desired-clear-home").await;
    review1081_seed_vds(
        &pool,
        "vol-desired-clear",
        7,
        "Attached",
        Some("vm-desired-clear-b"),
        None,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-desired-clear-attach-a",
        "AttachVolume",
        "vol-desired-clear",
        "Succeeded",
        5,
        Some("node-desired-clear-vm"),
        "vm=vm-desired-clear-a:prev=",
        1,
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-desired-clear-detach-a",
        "DetachVolume",
        "vol-desired-clear",
        "Running",
        7,
        Some("node-desired-clear-vm"),
        "vm=vm-desired-clear-a:force=false",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-desired-clear",
        "node-desired-clear-vm",
        5,
        "Attached",
        Some("vm-desired-clear-a"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-desired-clear",
        "node-desired-clear-vm",
        8,
        "Available",
        None,
    )
    .await;
    review1081_complete_detach(&pool, "op-desired-clear-detach-a", "vol-desired-clear", 7).await;

    let scalar = review1081_scalar(&pool, "vol-desired-clear").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "the desired-only survivor's own authoritative clear must win"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-desired-clear",
            "vm-desired-clear-b",
            "op-desired-clear-check-b",
            10,
        )
        .await,
        "desired-only evidence must not remain established after its authoritative clear"
    );
}

/// Fresh review HIGH: the current failed operation's optimistic desired
/// pointer is not independent evidence for its own revert target. Projection
/// remains fail-closed, but establishment/revert exclude the operation marker.
#[tokio::test]
async fn review1081_current_operation_optimistic_desired_does_not_establish_revert() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-optimistic-home", "node-optimistic-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    for vm in ["vm-optimistic-a", "vm-optimistic-b"] {
        review1081_seed_vm(&pool, vm, Some("node-optimistic-vm")).await;
    }
    review1081_seed_volume_row(&pool, "vol-optimistic", "node-optimistic-home").await;
    review1081_seed_vds(
        &pool,
        "vol-optimistic",
        2,
        "Attached",
        Some("vm-optimistic-b"),
        Some("op-optimistic-current"),
    )
    .await;
    review1081_seed_attachment_op(
        &pool,
        "op-optimistic-current",
        "AttachVolume",
        "vol-optimistic",
        "Failed",
        2,
        Some("node-optimistic-vm"),
        "vm=vm-optimistic-b:prev=",
        0,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-optimistic",
        "node-optimistic-home",
        3,
        "Available",
        None,
    )
    .await;

    let scalar = review1081_scalar(&pool, "vol-optimistic").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-optimistic-b")),
        "the compatibility projection must remain fail-closed on desired evidence"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-optimistic",
            "vm-optimistic-b",
            "op-optimistic-current",
            2,
        )
        .await,
        "the current operation's own optimistic desired write must not establish its target"
    );
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        crate::operations::volume_topology_revert_attachment_in(
            &mut conn,
            "AttachVolume",
            "vol-optimistic",
            Some("vm-optimistic-b"),
            "op-optimistic-current",
            2,
        )
        .await
        .unwrap(),
        Some(None),
        "the failed attach must restore detached instead of its own unestablished pointer"
    );
    drop(conn);

    // The exclusion is ownership-specific, not a blanket rejection of desired
    // evidence written by a different operation.
    sqlx::query(
        "UPDATE volume_desired_state SET attachment_operation_id = 'op-other'
         WHERE volume_id = 'vol-optimistic'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        review1081_established(
            &pool,
            "vol-optimistic",
            "vm-optimistic-b",
            "op-optimistic-current",
            2,
        )
        .await,
        "another operation's desired evidence must remain valid"
    );

    // Source rows are not permanent storage. Once the home row is cleaned up,
    // the fail-closed scalar can still name the optimistic VM, but the
    // operation-scoped establishment read must not mistake that projection
    // for independent evidence of its own write.
    sqlx::query(
        "UPDATE volume_desired_state SET attachment_operation_id = 'op-optimistic-current'
         WHERE volume_id = 'vol-optimistic'",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "DELETE FROM volume_attachment_observed_state
         WHERE volume_id = 'vol-optimistic'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let scalar = review1081_scalar(&pool, "vol-optimistic").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-optimistic-b")),
        "scalar projection remains fail-closed after source cleanup"
    );
    assert!(
        !review1081_established(
            &pool,
            "vol-optimistic",
            "vm-optimistic-b",
            "op-optimistic-current",
            2,
        )
        .await,
        "the current operation's own desired projection must not establish a no-source revert"
    );
    sqlx::query(
        "UPDATE volume_desired_state SET attachment_operation_id = 'op-other'
         WHERE volume_id = 'vol-optimistic'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        review1081_established(
            &pool,
            "vol-optimistic",
            "vm-optimistic-b",
            "op-optimistic-current",
            2,
        )
        .await,
        "another operation's desired evidence survives even without source rows"
    );
}

/// A VM can retire on node A, re-attach on node B, and retire there again.
/// The second retirement must retain both source attributions; an unrelated
/// co-located VM must not keep A's old identity-less row alive.
#[tokio::test]
async fn review1081_retirement_source_history_survives_movement() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-history-home", "node-history-a", "node-history-b"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-history-a", Some("node-history-b")).await;
    review1081_seed_vm(&pool, "vm-history-colocated", Some("node-history-a")).await;
    review1081_seed_volume_row(&pool, "vol-history", "node-history-home").await;
    review1081_seed_vds(&pool, "vol-history", 8, "Detached", None, None).await;

    for (op, operation_type, status, generation, node) in [
        (
            "op-history-attach-a",
            "AttachVolume",
            "Succeeded",
            5,
            "node-history-a",
        ),
        (
            "op-history-detach-a",
            "DetachVolume",
            "Succeeded",
            6,
            "node-history-a",
        ),
        (
            "op-history-attach-b",
            "AttachVolume",
            "Succeeded",
            7,
            "node-history-b",
        ),
    ] {
        review1081_seed_attachment_op(
            &pool,
            op,
            operation_type,
            "vol-history",
            status,
            generation,
            Some(node),
            &format!(
                "vm=vm-history-a:{}",
                if operation_type == "AttachVolume" {
                    "prev="
                } else {
                    "force=false"
                }
            ),
            1,
        )
        .await;
    }
    review1081_report_volume(&pool, "vol-history", "node-history-a", 5, "Attached", None).await;
    review1081_report_volume(&pool, "vol-history", "node-history-b", 7, "Attached", None).await;
    review1081_seed_attachment_op(
        &pool,
        "op-history-detach-b",
        "DetachVolume",
        "vol-history",
        "Running",
        8,
        Some("node-history-b"),
        "vm=vm-history-a:force=false",
        1,
    )
    .await;
    review1081_complete_detach(&pool, "op-history-detach-b", "vol-history", 8).await;

    let retirement: (i64, Option<String>) = sqlx::query_as(
        "SELECT retired_through_generation, source_node_id
         FROM volume_attachment_retirement
         WHERE volume_id = 'vol-history' AND vm_id = 'vm-history-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement,
        (8, Some("node-history-b".into())),
        "parent retirement keeps the newest source and newest generation"
    );
    assert_eq!(
        review1081_retirement_source_nodes(&pool, "vol-history", "vm-history-a").await,
        vec!["node-history-a".to_string(), "node-history-b".to_string()],
        "both source attributions must be durable"
    );
    let scalar = review1081_scalar(&pool, "vol-history").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "an unrelated co-located VM must not keep the old row alive"
    );
    assert!(
        !review1081_established(&pool, "vol-history", "vm-history-a", "op-history-check", 10).await
    );

    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-history-a'")
        .execute(&pool)
        .await
        .unwrap();
    // Hard cleanup must not turn a late identity-less home report into
    // establishment evidence: the VM's own retirement still consumes it even
    // though no physical VM row (or home-node attribution) remains. Use a
    // report above the real fence, not merely a newer volume generation.
    let hard_cleanup_generation =
        review1081_retirement_fence(&pool, "vol-history", "vm-history-a").await + 1;
    review1081_report_volume_high_generation(
        &pool,
        "vol-history",
        "node-history-home",
        hard_cleanup_generation,
        "Attached",
        None,
    )
    .await;
    assert!(
        !review1081_established(
            &pool,
            "vol-history",
            "vm-history-a",
            "op-history-check-hard-cleanup",
            10,
        )
        .await,
        "hard cleanup must not resurrect an identity-less report above the fence"
    );
    review1081_report_volume_high_generation(
        &pool,
        "vol-history",
        "node-history-home",
        hard_cleanup_generation,
        "Available",
        None,
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-history").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "hard cleanup must not resurrect the old source row"
    );
    assert_eq!(
        review1081_retirement_source_nodes(&pool, "vol-history", "vm-history-a").await,
        vec!["node-history-a".to_string(), "node-history-b".to_string()],
        "hard cleanup must preserve source history"
    );
}

#[derive(Clone, Copy, Debug)]
enum Review1081HomeReplay {
    At(u64),
    AboveRetirementFence,
}

async fn review1081_late_home_replay_case(
    replay: Review1081HomeReplay,
    home_identity: Option<&str>,
    delete_vm: bool,
) {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-replay-home", "node-replay-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-replay-a", Some("node-replay-vm")).await;
    review1081_seed_volume_row(&pool, "vol-replay", "node-replay-home").await;

    if delete_vm {
        sqlx::query(
            "INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES ('vm-replay-a', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO vm_observed_state (vm_id, observed_generation, runtime_status)
             VALUES ('vm-replay-a', 1, 'Running')",
        )
        .execute(&pool)
        .await
        .unwrap();
        review1081_seed_vds(
            &pool,
            "vol-replay",
            5,
            "Attached",
            Some("vm-replay-a"),
            None,
        )
        .await;
        review1081_seed_delete_vm(&pool, "op-replay-delete-a", "vm-replay-a").await;
    } else {
        review1081_seed_vds(&pool, "vol-replay", 6, "Detached", None, None).await;
        review1081_seed_attachment_op(
            &pool,
            "op-replay-detach-a",
            "DetachVolume",
            "vol-replay",
            "Running",
            6,
            Some("node-replay-vm"),
            "vm=vm-replay-a:force=false",
            1,
        )
        .await;
    }
    review1081_seed_attachment_op(
        &pool,
        "op-replay-attach-a",
        "AttachVolume",
        "vol-replay",
        "Succeeded",
        5,
        Some("node-replay-vm"),
        "vm=vm-replay-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-replay",
        "node-replay-vm",
        5,
        "Attached",
        Some("vm-replay-a"),
    )
    .await;

    if delete_vm {
        review1081_complete_delete_vm(&pool, "op-replay-delete-a", "vm-replay-a").await;
    } else {
        review1081_complete_detach(&pool, "op-replay-detach-a", "vol-replay", 6).await;
    }
    let converged = review1081_scalar(&pool, "vol-replay").await;
    assert_eq!(
        (converged.1.as_str(), converged.2.as_deref()),
        ("Available", None),
        "terminal operation must converge before replay"
    );

    let home_generation = match replay {
        Review1081HomeReplay::At(generation) => {
            review1081_report_volume(
                &pool,
                "vol-replay",
                "node-replay-home",
                generation,
                "Attached",
                home_identity,
            )
            .await;
            generation as i64
        }
        Review1081HomeReplay::AboveRetirementFence => {
            let generation = review1081_retirement_fence(&pool, "vol-replay", "vm-replay-a")
                .await
                .saturating_add(1);
            review1081_report_volume_high_generation(
                &pool,
                "vol-replay",
                "node-replay-home",
                generation,
                "Attached",
                home_identity,
            )
            .await;
            generation
        }
    };
    let replayed = review1081_scalar(&pool, "vol-replay").await;
    assert_eq!(
        (replayed.1.as_str(), replayed.2.as_deref()),
        ("Available", None),
        "late non-authoritative home report must not resurrect attachment \
         (delete_vm={delete_vm}, replay={replay:?}, generation={home_generation}, identity={home_identity:?})"
    );
    assert!(
        !review1081_established(&pool, "vol-replay", "vm-replay-a", "op-replay-check-a", 10,).await,
        "late home evidence must not re-establish the terminal VM \
         (delete_vm={delete_vm}, replay={replay:?}, generation={home_generation}, identity={home_identity:?})"
    );
}

/// At-least-once home-node telemetry can repeat a pre-detach generation or
/// arrive above the retirement fence. Neither identity-less nor named reports
/// from the non-authoritative home may resurrect a detached/deleted VM.
#[tokio::test]
async fn review1081_late_home_replay_cannot_resurrect_terminal_attachment() {
    use Review1081HomeReplay::{AboveRetirementFence, At};

    for delete_vm in [false, true] {
        for (replay, identity) in [
            (At(5), None),
            (At(7), None),
            (AboveRetirementFence, None),
            (At(5), Some("vm-replay-a")),
            (At(7), Some("vm-replay-a")),
            (AboveRetirementFence, Some("vm-replay-a")),
        ] {
            review1081_late_home_replay_case(replay, identity, delete_vm).await;
        }
    }
}

/// The non-authoritative-replay fix must not disable legitimate authority for
/// unplaced VMs or a live authoritative attachment on another node.
#[tokio::test]
async fn review1081_home_report_authority_controls_remain_intact() {
    // Unplaced VM: the volume home is the only available authority.
    for identity in [None, Some("vm-control-unplaced")] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        review1081_seed_node(&pool, "node-control-home").await;
        review1081_seed_vm(&pool, "vm-control-unplaced", None).await;
        review1081_seed_volume_row(&pool, "vol-control-unplaced", "node-control-home").await;
        review1081_report_volume(
            &pool,
            "vol-control-unplaced",
            "node-control-home",
            5,
            "Attached",
            identity,
        )
        .await;
        let scalar = review1081_scalar(&pool, "vol-control-unplaced").await;
        assert_eq!(
            (scalar.1.as_str(), scalar.2.as_deref()),
            ("Attached", identity),
            "unplaced VM home evidence must remain authoritative"
        );
        assert!(
            review1081_established(
                &pool,
                "vol-control-unplaced",
                "vm-control-unplaced",
                "op-control-unplaced-check",
                6,
            )
            .await,
            "unplaced VM home evidence must remain establishable"
        );
    }

    // A live authoritative attachment on the VM node must survive a later
    // non-authoritative home report.
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-control-home", "node-control-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-control-a", Some("node-control-vm")).await;
    review1081_seed_volume_row(&pool, "vol-control-live", "node-control-home").await;
    review1081_seed_attachment_op(
        &pool,
        "op-control-attach-a",
        "AttachVolume",
        "vol-control-live",
        "Succeeded",
        5,
        Some("node-control-vm"),
        "vm=vm-control-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-control-live",
        "node-control-vm",
        5,
        "Attached",
        Some("vm-control-a"),
    )
    .await;
    review1081_report_volume(
        &pool,
        "vol-control-live",
        "node-control-home",
        6,
        "Attached",
        None,
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-control-live").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-control-a")),
        "non-authoritative home replay must not clobber a live authoritative attachment"
    );
    assert!(
        review1081_established(
            &pool,
            "vol-control-live",
            "vm-control-a",
            "op-control-live-check",
            7,
        )
        .await,
        "a live authoritative attachment must remain establishable"
    );
}

async fn review1081_pre0096_movement_case(desired_names_vm: bool) {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in [
        "node-pre0096-home",
        "node-pre0096-a",
        "node-pre0096-b",
        "node-pre0096-old2",
    ] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-pre0096-a", Some("node-pre0096-b")).await;
    review1081_seed_vm(&pool, "vm-pre0096-colocated", Some("node-pre0096-a")).await;
    review1081_seed_vm(&pool, "vm-pre0096-old2", Some("node-pre0096-old2")).await;
    review1081_seed_volume_row(&pool, "vol-pre0096", "node-pre0096-home").await;
    if desired_names_vm {
        review1081_seed_vds(
            &pool,
            "vol-pre0096",
            5,
            "Attached",
            Some("vm-pre0096-a"),
            None,
        )
        .await;
    } else {
        review1081_seed_vds(&pool, "vol-pre0096", 5, "Detached", None, None).await;
    }

    // Pre-0096 successful attach: dispatch_node_id is NULL.
    review1081_seed_attachment_op(
        &pool,
        "op-pre0096-attach-a",
        "AttachVolume",
        "vol-pre0096",
        "Succeeded",
        5,
        None,
        "vm=vm-pre0096-a:prev=",
        1,
    )
    .await;
    review1081_report_volume(&pool, "vol-pre0096", "node-pre0096-a", 5, "Attached", None).await;
    review1081_report_volume(
        &pool,
        "vol-pre0096",
        "node-pre0096-old2",
        4,
        "Attached",
        None,
    )
    .await;
    review1081_seed_delete_vm(&pool, "op-pre0096-delete-a", "vm-pre0096-a").await;
    review1081_complete_delete_vm(&pool, "op-pre0096-delete-a", "vm-pre0096-a").await;

    let retirement_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM volume_attachment_retirement
         WHERE volume_id = 'vol-pre0096' AND vm_id = 'vm-pre0096-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retirement_count, 1,
        "DeleteVm must discover the pre-0096 source-only volume"
    );
    assert_eq!(
        review1081_retirement_source_nodes(&pool, "vol-pre0096", "vm-pre0096-a").await,
        vec![
            "node-pre0096-a".to_string(),
            "node-pre0096-old2".to_string()
        ],
        "all former identity-less sources must be retired"
    );
    assert!(
        !review1081_established(&pool, "vol-pre0096", "vm-pre0096-a", "op-pre0096-check", 10).await,
        "the deleted VM must not remain established"
    );

    review1081_report_volume(
        &pool,
        "vol-pre0096",
        "node-pre0096-home",
        7,
        "Available",
        None,
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-pre0096").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Available", None),
        "stale pre-0096 identity-less evidence must stay retired"
    );

    // The wildcard is scoped to the VM with live journal evidence. An
    // unrelated co-located VM's DeleteVm must not discover this volume.
    review1081_seed_delete_vm(&pool, "op-pre0096-delete-colocated", "vm-pre0096-colocated").await;
    assert_eq!(
        review1081_complete_delete_vm(&pool, "op-pre0096-delete-colocated", "vm-pre0096-colocated")
            .await,
        0,
        "unrelated co-located VM must not inherit the pre-0096 wildcard"
    );
}

/// Pre-0096 successful attaches have no dispatch node. DeleteVm must still
/// discover the volume (including source-only discovery) and retire every
/// former identity-less source, not just the VM's current placement.
#[tokio::test]
async fn review1081_pre0096_null_dispatch_retires_all_old_sources() {
    review1081_pre0096_movement_case(true).await;
    review1081_pre0096_movement_case(false).await;
}

// ── #1081 independent review findings A/B/C ─────────────────────────────────

/// Insert a historical successful DeleteVm directly. The operation row is the
/// durable lifecycle evidence; this deliberately bypasses the current
/// completion path so the test also covers databases written before the
/// retirement-row logic existed.
async fn review1081_seed_succeeded_delete_history(
    pool: &StorePool,
    operation_id: &str,
    vm_id: &str,
) {
    sqlx::query(
        "INSERT INTO operations
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type,
          status, requested_by, desired_generation, requested_at, created_at, updated_at)
         VALUES (?1, ?2, 'vm', ?3, 'DeleteVm', 'Succeeded', 'tester', 1,
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(vm_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Finding A: a successful DeleteVm must stay authoritative without a
/// `volume_attachment_retirement` row, including for the frozen pre-0098
/// legacy baseline. Both a named late report and an identity-less one must
/// leave the scalar projection and establishment cleared.
#[tokio::test]
async fn review1081_durable_delete_without_retirement_clears_legacy_baseline() {
    for identity in [None, Some("vm-durable-legacy")] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["node-durable-home", "node-durable-vm"] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-durable-legacy", Some("node-durable-vm")).await;
        review1081_seed_volume_row(&pool, "vol-durable-legacy", "node-durable-home").await;
        sqlx::query(
            "INSERT INTO volume_observed_state
             (volume_id, observed_generation, runtime_status, attached_vm_id,
              legacy_observed_generation, legacy_runtime_status, legacy_attached_vm_id)
             VALUES ('vol-durable-legacy', 5, 'Attached', 'vm-durable-legacy',
                     5, 'Attached', 'vm-durable-legacy')",
        )
        .execute(&pool)
        .await
        .unwrap();
        review1081_seed_succeeded_delete_history(
            &pool,
            "op-durable-legacy-delete",
            "vm-durable-legacy",
        )
        .await;
        let retirements: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_attachment_retirement
             WHERE volume_id = 'vol-durable-legacy'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(retirements, 0, "fixture must not create a retirement row");

        review1081_report_volume(
            &pool,
            "vol-durable-legacy",
            "node-durable-home",
            7,
            "Attached",
            identity,
        )
        .await;

        let scalar = review1081_scalar(&pool, "vol-durable-legacy").await;
        assert_eq!(
            (scalar.1.as_str(), scalar.2.as_deref()),
            ("Available", None),
            "identity={identity:?}: durable DeleteVm must clear the legacy baseline"
        );
        assert!(
            !review1081_established(
                &pool,
                "vol-durable-legacy",
                "vm-durable-legacy",
                "op-durable-legacy-check",
                10,
            )
            .await,
            "identity={identity:?}: durable DeleteVm must fence establishment"
        );
        let legacy: (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT legacy_runtime_status, legacy_attached_vm_id
             FROM volume_observed_state WHERE volume_id = 'vol-durable-legacy'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            legacy,
            (Some("Available".into()), None),
            "identity={identity:?}: the consumed baseline must be persisted as superseded"
        );
    }
}

/// Finding A/S5: the durable DeleteVm survives hard cleanup of the physical
/// VM row. Late home reports at and above the old generation must not
/// resurrect the attachment, and the named report must not fail the `vms`
/// foreign key after the row is gone.
#[tokio::test]
async fn review1081_durable_delete_without_retirement_survives_hard_cleanup() {
    for generation in [5, 7] {
        for identity in [None, Some("vm-durable-hard")] {
            let test_db = TestDb::new().await;
            let pool = test_db.pool.clone();
            for node in ["node-durable-hard-home", "node-durable-hard-vm"] {
                review1081_seed_node(&pool, node).await;
            }
            review1081_seed_vm(&pool, "vm-durable-hard", Some("node-durable-hard-vm")).await;
            review1081_seed_volume_row(&pool, "vol-durable-hard", "node-durable-hard-home").await;
            sqlx::query(
                "INSERT INTO volume_observed_state
                 (volume_id, observed_generation, runtime_status)
                 VALUES ('vol-durable-hard', 1, 'Available')",
            )
            .execute(&pool)
            .await
            .unwrap();
            review1081_seed_succeeded_delete_history(
                &pool,
                "op-durable-hard-delete",
                "vm-durable-hard",
            )
            .await;
            sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-durable-hard'")
                .execute(&pool)
                .await
                .unwrap();
            let retirements: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM volume_attachment_retirement
                 WHERE volume_id = 'vol-durable-hard'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(retirements, 0, "fixture must not create a retirement row");

            review1081_report_volume(
                &pool,
                "vol-durable-hard",
                "node-durable-hard-home",
                generation,
                "Attached",
                identity,
            )
            .await;

            let scalar = review1081_scalar(&pool, "vol-durable-hard").await;
            assert_eq!(
                (scalar.1.as_str(), scalar.2.as_deref()),
                ("Available", None),
                "generation={generation} identity={identity:?}: hard-cleaned tombstone resurrected"
            );
            assert!(
                !review1081_established(
                    &pool,
                    "vol-durable-hard",
                    "vm-durable-hard",
                    "op-durable-hard-check",
                    10,
                )
                .await,
                "generation={generation} identity={identity:?}: hard-cleaned tombstone re-established"
            );
        }
    }
}

/// Finding A + pre-0096 compatibility: a successful DeleteVm with no
/// retirement row must still retire an identity-less source row after hard
/// cleanup. A pre-0096 attach has no dispatch node, so its source attribution
/// is the same fail-closed wildcard used by terminal retirement. A co-located
/// VM keeps the row only when its own journal proves an attachment.
#[tokio::test]
async fn review1081_pre0096_identityless_tombstone_survives_hard_cleanup() {
    for survivor_has_journal in [false, true] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["node-pre0096-hard-home", "node-pre0096-hard-a"] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-pre0096-hard-a", Some("node-pre0096-hard-a")).await;
        review1081_seed_vm(&pool, "vm-pre0096-hard-b", Some("node-pre0096-hard-a")).await;
        review1081_seed_volume_row(&pool, "vol-pre0096-hard", "node-pre0096-hard-home").await;
        review1081_seed_attachment_op(
            &pool,
            "op-pre0096-hard-attach-a",
            "AttachVolume",
            "vol-pre0096-hard",
            "Succeeded",
            5,
            None,
            "vm=vm-pre0096-hard-a:prev=",
            1,
        )
        .await;
        if survivor_has_journal {
            review1081_seed_attachment_op(
                &pool,
                "op-pre0096-hard-attach-b",
                "AttachVolume",
                "vol-pre0096-hard",
                "Succeeded",
                6,
                Some("node-pre0096-hard-a"),
                "vm=vm-pre0096-hard-b:prev=",
                1,
            )
            .await;
        }
        review1081_report_volume(
            &pool,
            "vol-pre0096-hard",
            "node-pre0096-hard-a",
            5,
            "Attached",
            None,
        )
        .await;
        review1081_seed_succeeded_delete_history(
            &pool,
            "op-pre0096-hard-delete-a",
            "vm-pre0096-hard-a",
        )
        .await;
        sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-pre0096-hard-a'")
            .execute(&pool)
            .await
            .unwrap();
        let retirements: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_attachment_retirement \
             WHERE volume_id = 'vol-pre0096-hard'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(retirements, 0, "fixture must not create a retirement row");

        review1081_report_volume(
            &pool,
            "vol-pre0096-hard",
            "node-pre0096-hard-a",
            7,
            "Attached",
            None,
        )
        .await;

        let scalar = review1081_scalar(&pool, "vol-pre0096-hard").await;
        if survivor_has_journal {
            assert_eq!(
                (scalar.1.as_str(), scalar.2.as_deref()),
                ("Attached", None),
                "a journal-proven co-located survivor must keep identity-less evidence"
            );
        } else {
            assert_eq!(
                (scalar.1.as_str(), scalar.2.as_deref()),
                ("Available", None),
                "hard cleanup must not let a co-located VM inherit the deleted VM's evidence"
            );
        }
        assert!(
            !review1081_established(
                &pool,
                "vol-pre0096-hard",
                "vm-pre0096-hard-a",
                "op-pre0096-hard-check-a",
                10,
            )
            .await,
            "the pre-0096 durable tombstone must fence establishment"
        );
        assert_eq!(
            review1081_established(
                &pool,
                "vol-pre0096-hard",
                "vm-pre0096-hard-b",
                "op-pre0096-hard-check-b",
                10,
            )
            .await,
            survivor_has_journal,
            "survivor establishment must follow its own journal evidence"
        );
    }
}

/// Finding B: a named home-node row is not claimant evidence for a VM placed
/// on another node. At and above the retirement fence it must not keep the
/// VM-node identity-less row alive or re-establish the retired attachment.
#[tokio::test]
async fn review1081_non_authoritative_named_home_row_cannot_poison_claimants() {
    for source_generation in [5, 9] {
        for home_generation in [6, 7] {
            let test_db = TestDb::new().await;
            let pool = test_db.pool.clone();
            for node in ["node-poison-home", "node-poison-vm"] {
                review1081_seed_node(&pool, node).await;
            }
            review1081_seed_vm(&pool, "vm-poison-a", Some("node-poison-vm")).await;
            review1081_seed_volume_row(&pool, "vol-poison", "node-poison-home").await;
            review1081_seed_vds(&pool, "vol-poison", 6, "Detached", None, None).await;
            review1081_seed_attachment_op(
                &pool,
                "op-poison-attach",
                "AttachVolume",
                "vol-poison",
                "Succeeded",
                5,
                Some("node-poison-vm"),
                "vm=vm-poison-a:prev=",
                1,
            )
            .await;
            review1081_seed_attachment_op(
                &pool,
                "op-poison-detach",
                "DetachVolume",
                "vol-poison",
                "Running",
                6,
                Some("node-poison-vm"),
                "vm=vm-poison-a:force=false",
                1,
            )
            .await;
            review1081_report_volume(
                &pool,
                "vol-poison",
                "node-poison-vm",
                source_generation,
                "Attached",
                None,
            )
            .await;
            review1081_complete_detach(&pool, "op-poison-detach", "vol-poison", 6).await;
            let converged = review1081_scalar(&pool, "vol-poison").await;
            assert_eq!(
                (converged.1.as_str(), converged.2.as_deref()),
                ("Available", None),
                "source_generation={source_generation}: fixture did not converge"
            );
            assert!(
                !review1081_established(
                    &pool,
                    "vol-poison",
                    "vm-poison-a",
                    "op-poison-check-before",
                    10,
                )
                .await,
                "source_generation={source_generation}: fixture established after detach"
            );

            review1081_report_volume(
                &pool,
                "vol-poison",
                "node-poison-home",
                home_generation,
                "Attached",
                Some("vm-poison-a"),
            )
            .await;

            let replayed = review1081_scalar(&pool, "vol-poison").await;
            assert_eq!(
                (replayed.1.as_str(), replayed.2.as_deref()),
                ("Available", None),
                "source_generation={source_generation} home_generation={home_generation}: \
                 named home report poisoned claimant evidence"
            );
            assert!(
                !review1081_established(
                    &pool,
                    "vol-poison",
                    "vm-poison-a",
                    "op-poison-check-after",
                    10,
                )
                .await,
                "source_generation={source_generation} home_generation={home_generation}: \
                 named home report re-established the retired attachment"
            );
        }
    }
}

/// Fresh review HIGH: a late home report must not become positive merely
/// because an unrelated VM lives on the volume home. Identity-less authority
/// is claimant-based, so the co-located VM needs active attachment evidence;
/// the detached/deleted VM's own evidence is retired. Named late reports are
/// covered too because hard-delete sanitization turns them identity-less.
#[tokio::test]
async fn review1081_unrelated_colocated_home_vm_cannot_revive_late_report() {
    for delete_vm in [false, true] {
        for identity in [None, Some("vm-home-colocated-a")] {
            let test_db = TestDb::new().await;
            let pool = test_db.pool.clone();
            for node in ["node-home-colocated-home", "node-home-colocated-vm"] {
                review1081_seed_node(&pool, node).await;
            }
            review1081_seed_vm(&pool, "vm-home-colocated-a", Some("node-home-colocated-vm")).await;
            review1081_seed_vm(
                &pool,
                "vm-home-colocated-other",
                Some("node-home-colocated-home"),
            )
            .await;
            review1081_seed_volume_row(&pool, "vol-home-colocated", "node-home-colocated-home")
                .await;
            review1081_seed_attachment_op(
                &pool,
                "op-home-colocated-attach-a",
                "AttachVolume",
                "vol-home-colocated",
                "Succeeded",
                5,
                Some("node-home-colocated-vm"),
                "vm=vm-home-colocated-a:prev=",
                1,
            )
            .await;
            if delete_vm {
                review1081_seed_vds(
                    &pool,
                    "vol-home-colocated",
                    5,
                    "Attached",
                    Some("vm-home-colocated-a"),
                    None,
                )
                .await;
            } else {
                review1081_seed_vds(&pool, "vol-home-colocated", 6, "Detached", None, None).await;
                review1081_seed_attachment_op(
                    &pool,
                    "op-home-colocated-detach-a",
                    "DetachVolume",
                    "vol-home-colocated",
                    "Running",
                    6,
                    Some("node-home-colocated-vm"),
                    "vm=vm-home-colocated-a:force=false",
                    1,
                )
                .await;
            }
            review1081_report_volume(
                &pool,
                "vol-home-colocated",
                "node-home-colocated-vm",
                5,
                "Attached",
                Some("vm-home-colocated-a"),
            )
            .await;
            if delete_vm {
                review1081_seed_delete_vm(
                    &pool,
                    "op-home-colocated-delete-a",
                    "vm-home-colocated-a",
                )
                .await;
                review1081_complete_delete_vm(
                    &pool,
                    "op-home-colocated-delete-a",
                    "vm-home-colocated-a",
                )
                .await;
            } else {
                review1081_complete_detach(
                    &pool,
                    "op-home-colocated-detach-a",
                    "vol-home-colocated",
                    6,
                )
                .await;
            }

            let converged = review1081_scalar(&pool, "vol-home-colocated").await;
            assert_eq!(
                (converged.1.as_str(), converged.2.as_deref()),
                ("Available", None),
                "delete_vm={delete_vm}: fixture did not converge"
            );
            assert!(
                !review1081_established(
                    &pool,
                    "vol-home-colocated",
                    "vm-home-colocated-a",
                    "op-home-colocated-check-before",
                    10,
                )
                .await,
                "delete_vm={delete_vm}: fixture established after terminal operation"
            );

            review1081_report_volume(
                &pool,
                "vol-home-colocated",
                "node-home-colocated-home",
                7,
                "Attached",
                identity,
            )
            .await;

            let replayed = review1081_scalar(&pool, "vol-home-colocated").await;
            assert_eq!(
                (replayed.1.as_str(), replayed.2.as_deref()),
                ("Available", None),
                "delete_vm={delete_vm} identity={identity:?}: unrelated co-located \
                 home VM revived the late report"
            );
            assert!(
                !review1081_established(
                    &pool,
                    "vol-home-colocated",
                    "vm-home-colocated-a",
                    "op-home-colocated-check-after",
                    10,
                )
                .await,
                "delete_vm={delete_vm} identity={identity:?}: unrelated co-located \
                 home VM re-established the terminal attachment"
            );
        }
    }
}

/// Finding C: a NULL volume home must not authorize an identity-less report
/// from an arbitrary node. The live VM placement and the durable detach
/// retirement still decide whether the report is evidence.
#[tokio::test]
async fn review1081_null_volume_home_does_not_authorize_identity_less_reports() {
    for home_generation in [5, 7] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        for node in ["node-null-home", "node-null-vm"] {
            review1081_seed_node(&pool, node).await;
        }
        review1081_seed_vm(&pool, "vm-null-a", Some("node-null-vm")).await;
        sqlx::query(
            "INSERT INTO volumes
             (volume_id, node_id, display_name, capacity_bytes, storage_class)
             VALUES ('vol-null-home', NULL, 'vol', 1024, 'nfs')",
        )
        .execute(&pool)
        .await
        .unwrap();
        review1081_seed_vds(&pool, "vol-null-home", 6, "Detached", None, None).await;
        review1081_seed_attachment_op(
            &pool,
            "op-null-attach",
            "AttachVolume",
            "vol-null-home",
            "Succeeded",
            5,
            Some("node-null-vm"),
            "vm=vm-null-a:prev=",
            1,
        )
        .await;
        review1081_seed_attachment_op(
            &pool,
            "op-null-detach",
            "DetachVolume",
            "vol-null-home",
            "Running",
            6,
            Some("node-null-vm"),
            "vm=vm-null-a:force=false",
            1,
        )
        .await;
        review1081_report_volume(
            &pool,
            "vol-null-home",
            "node-null-vm",
            5,
            "Attached",
            Some("vm-null-a"),
        )
        .await;
        review1081_complete_detach(&pool, "op-null-detach", "vol-null-home", 6).await;
        let converged = review1081_scalar(&pool, "vol-null-home").await;
        assert_eq!(
            (converged.1.as_str(), converged.2.as_deref()),
            ("Available", None),
            "fixture did not converge after detach"
        );

        review1081_report_volume(
            &pool,
            "vol-null-home",
            "node-null-home",
            home_generation,
            "Attached",
            None,
        )
        .await;

        let replayed = review1081_scalar(&pool, "vol-null-home").await;
        assert_eq!(
            (replayed.1.as_str(), replayed.2.as_deref()),
            ("Available", None),
            "home_generation={home_generation}: NULL volume home authorized an \
             identity-less report from a non-owner node"
        );
        assert!(
            !review1081_established(&pool, "vol-null-home", "vm-null-a", "op-null-check", 10,)
                .await,
            "home_generation={home_generation}: NULL volume home re-established the attachment"
        );
    }
}

/// Finding A control: only a successful DeleteVm with no live `live_vms`
/// incarnation is a tombstone. A failed delete leaves the VM live, and a
/// legitimately reused id becomes live again once the old operation history
/// is gone (the same condition `live_vms` uses).
#[tokio::test]
async fn review1081_delete_tombstone_requires_successful_delete_and_no_live_incarnation() {
    // A failed DeleteVm is not terminal lifecycle evidence.
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-reuse-home", "node-reuse-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-reuse-a", Some("node-reuse-vm")).await;
    review1081_seed_volume_row(&pool, "vol-reuse", "node-reuse-home").await;
    sqlx::query(
        "INSERT INTO operations
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type,
          status, desired_generation, requested_at, updated_at)
         VALUES ('op-reuse-failed-delete', 'idem-reuse-failed-delete', 'vm',
                 'vm-reuse-a', 'DeleteVm', 'Failed', 1,
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    review1081_report_volume(
        &pool,
        "vol-reuse",
        "node-reuse-vm",
        5,
        "Attached",
        Some("vm-reuse-a"),
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-reuse").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-reuse-a")),
        "a failed DeleteVm must not tombstone a live VM"
    );
    assert!(
        review1081_established(&pool, "vol-reuse", "vm-reuse-a", "op-reuse-check", 10).await,
        "a failed DeleteVm must not fence establishment"
    );

    // Once the old successful delete and its history are gone, the id can be
    // legitimately reused. The durable check must defer to `live_vms` rather
    // than treating the id as permanently cursed.
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for node in ["node-reuse2-home", "node-reuse2-vm"] {
        review1081_seed_node(&pool, node).await;
    }
    review1081_seed_vm(&pool, "vm-reuse2-a", Some("node-reuse2-vm")).await;
    review1081_seed_volume_row(&pool, "vol-reuse2", "node-reuse2-home").await;
    review1081_seed_succeeded_delete_history(&pool, "op-reuse2-delete", "vm-reuse2-a").await;
    sqlx::query("DELETE FROM vms WHERE vm_id = 'vm-reuse2-a'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM operations WHERE operation_id = 'op-reuse2-delete'")
        .execute(&pool)
        .await
        .unwrap();
    review1081_seed_vm(&pool, "vm-reuse2-a", Some("node-reuse2-vm")).await;
    review1081_report_volume(
        &pool,
        "vol-reuse2",
        "node-reuse2-vm",
        8,
        "Attached",
        Some("vm-reuse2-a"),
    )
    .await;
    let scalar = review1081_scalar(&pool, "vol-reuse2").await;
    assert_eq!(
        (scalar.1.as_str(), scalar.2.as_deref()),
        ("Attached", Some("vm-reuse2-a")),
        "a reused id with no surviving delete history must be live"
    );
    assert!(
        review1081_established(&pool, "vol-reuse2", "vm-reuse2-a", "op-reuse2-check", 10).await,
        "a reused id with no surviving delete history must be establishable"
    );
}

/// Review major 1: node removal fails queued network attachment operations in
/// the tombstone transaction and reverts their optimistic NIC desired state.
async fn seed_network_removal_fixture(pool: &StorePool, node_id: &str, vm_id: &str) {
    sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
        .bind(node_id)
        .bind(node_id)
        .bind(node_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES (?, ?, ?)")
        .bind(vm_id)
        .bind(node_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO networks (network_id, node_id, display_name) VALUES ('net-rm', ?, 'net-rm')",
    )
    .bind(node_id)
    .execute(pool)
    .await
    .unwrap();
}

fn nic_row_for_test(
    nic_id: &str,
    vm_id: &str,
    mac: &str,
    ip: &str,
) -> crate::desired_state::VmNicDesiredStateRow {
    crate::desired_state::VmNicDesiredStateRow {
        nic_id: nic_id.into(),
        vm_id: vm_id.into(),
        network_id: "net-rm".into(),
        mac_address: Some(mac.into()),
        ip_address: Some(ip.into()),
        nic_model: "virtio".into(),
    }
}

async fn write_nic_row_for_node_removal_test(
    pool: &StorePool,
    row: &crate::desired_state::VmNicDesiredStateRow,
) {
    sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address, nic_model) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&row.nic_id)
    .bind(&row.vm_id)
    .bind(&row.network_id)
    .bind(&row.mac_address)
    .bind(&row.ip_address)
    .bind(&row.nic_model)
    .execute(pool)
    .await
    .unwrap();
}

async fn read_nic_row_for_node_removal_test(
    pool: &StorePool,
    nic_id: &str,
) -> Option<crate::desired_state::VmNicDesiredStateRow> {
    sqlx::query_as::<_, crate::desired_state::VmNicDesiredStateRow>(
        "SELECT nic_id, vm_id, network_id, mac_address, ip_address, nic_model \
         FROM vm_nic_desired_state WHERE nic_id = ?",
    )
    .bind(nic_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn seed_queued_network_operation(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    vm_id: &str,
    revert: &NetworkAttachmentRevert,
) {
    use chv_controlplane_types::domain::{Generation, OperationStatus, ResourceKind};

    let correlation = serde_json::json!({ "revert": revert }).to_string();
    OperationRepository::new(pool.clone())
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new(operation_id).unwrap(),
            idempotency_key: format!("{operation_type}:{operation_id}"),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new(vm_id).unwrap()),
            operation_type: operation_type.into(),
            status: OperationStatus::Accepted,
            requested_by: Some("admin".into()),
            updated_by: Some("admin".into()),
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some(correlation),
            requested_unix_ms: 1000,
        })
        .await
        .unwrap();
}

async fn tombstone_network_removal_node(node_id: &str) -> NodeRemovalInput {
    NodeRemovalInput {
        node_id: NodeId::new(node_id).unwrap(),
        operation_id: format!("op-remove-{node_id}"),
        reason: "retire".into(),
        removed_by: None,
        removed_unix_ms: 2000,
    }
}

async fn assert_operation_failed_node_removed(pool: &StorePool, operation_id: &str) {
    let (status, code): (String, Option<String>) =
        sqlx::query_as("SELECT status, error_code FROM operations WHERE operation_id = ?")
            .bind(operation_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(status, "Failed");
    assert_eq!(code.as_deref(), Some("NODE_REMOVED"));
}

#[tokio::test]
async fn tombstone_node_reverts_queued_network_attach_detach_and_replace() {
    // Attach: prior None, expected Some(row) -> removal deletes the row.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-attach", "vm-rm-attach").await;
        let expected = nic_row_for_test(
            "nic-rm-attach",
            "vm-rm-attach",
            "02:00:00:00:01:01",
            "10.70.0.11",
        );
        write_nic_row_for_node_removal_test(&pool, &expected).await;
        let revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-attach".into(),
            nic_id: "nic-rm-attach".into(),
            prior: None,
            expected: Some(expected),
        };
        seed_queued_network_operation(
            &pool,
            "op-rm-attach",
            "AttachNetwork",
            "vm-rm-attach",
            &revert,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(
                &tombstone_network_removal_node("node-rm-attach").await,
                None,
            )
            .await
            .unwrap();
        assert_operation_failed_node_removed(&pool, "op-rm-attach").await;
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-attach").await,
            None
        );
    }

    // Detach: prior Some(row), expected None -> removal restores the row.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-detach", "vm-rm-detach").await;
        let prior = nic_row_for_test(
            "nic-rm-detach",
            "vm-rm-detach",
            "02:00:00:00:02:01",
            "10.70.0.21",
        );
        let revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-detach".into(),
            nic_id: "nic-rm-detach".into(),
            prior: Some(prior.clone()),
            expected: None,
        };
        seed_queued_network_operation(
            &pool,
            "op-rm-detach",
            "DetachNetwork",
            "vm-rm-detach",
            &revert,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(
                &tombstone_network_removal_node("node-rm-detach").await,
                None,
            )
            .await
            .unwrap();
        assert_operation_failed_node_removed(&pool, "op-rm-detach").await;
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-detach").await,
            Some(prior)
        );
    }

    // Replace: prior Some(old), expected Some(new) -> removal restores old.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-replace", "vm-rm-replace").await;
        let prior = nic_row_for_test(
            "nic-rm-replace",
            "vm-rm-replace",
            "02:00:00:00:03:01",
            "10.70.0.31",
        );
        let expected = nic_row_for_test(
            "nic-rm-replace",
            "vm-rm-replace",
            "02:00:00:00:03:02",
            "10.70.0.32",
        );
        write_nic_row_for_node_removal_test(&pool, &expected).await;
        let revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-replace".into(),
            nic_id: "nic-rm-replace".into(),
            prior: Some(prior.clone()),
            expected: Some(expected),
        };
        seed_queued_network_operation(
            &pool,
            "op-rm-replace",
            "ReplaceNetworkAttachment",
            "vm-rm-replace",
            &revert,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(
                &tombstone_network_removal_node("node-rm-replace").await,
                None,
            )
            .await
            .unwrap();
        assert_operation_failed_node_removed(&pool, "op-rm-replace").await;
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-replace").await,
            Some(prior)
        );
    }
}

#[tokio::test]
async fn tombstone_node_network_revert_is_failure_only_and_preserves_cas_and_owner_guards() {
    use chv_controlplane_types::domain::{Generation, OperationStatus, ResourceKind};

    // Succeeded operation is not captured or reverted: a later terminal
    // outcome owns the current NIC row.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-succ", "vm-rm-succ").await;
        let prior = nic_row_for_test(
            "nic-rm-succ",
            "vm-rm-succ",
            "02:00:00:00:04:01",
            "10.70.0.41",
        );
        let expected = nic_row_for_test(
            "nic-rm-succ",
            "vm-rm-succ",
            "02:00:00:00:04:02",
            "10.70.0.42",
        );
        write_nic_row_for_node_removal_test(&pool, &expected).await;
        let revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-succ".into(),
            nic_id: "nic-rm-succ".into(),
            prior: Some(prior),
            expected: Some(expected.clone()),
        };
        let correlation = serde_json::json!({ "revert": revert }).to_string();
        OperationRepository::new(pool.clone())
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new("op-rm-succ").unwrap(),
                idempotency_key: "ReplaceNetworkAttachment:op-rm-succ".into(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(ResourceId::new("vm-rm-succ").unwrap()),
                operation_type: "ReplaceNetworkAttachment".into(),
                status: OperationStatus::Succeeded,
                requested_by: Some("admin".into()),
                updated_by: Some("admin".into()),
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: Some(correlation),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
        NodeRepository::new(pool.clone())
            .tombstone_node(&tombstone_network_removal_node("node-rm-succ").await, None)
            .await
            .unwrap();
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-succ").await,
            Some(expected),
            "succeeded network operation must not be reverted by node removal"
        );
        let status: String =
            sqlx::query_scalar("SELECT status FROM operations WHERE operation_id = 'op-rm-succ'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "Succeeded");
    }

    // Expected-row CAS: a newer attachment mutation replaced the optimistic
    // row; removal must not clobber it with the old prior row.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-cas", "vm-rm-cas").await;
        let prior = nic_row_for_test("nic-rm-cas", "vm-rm-cas", "02:00:00:00:05:01", "10.70.0.51");
        let expected =
            nic_row_for_test("nic-rm-cas", "vm-rm-cas", "02:00:00:00:05:02", "10.70.0.52");
        let newer = nic_row_for_test("nic-rm-cas", "vm-rm-cas", "02:00:00:00:05:03", "10.70.0.53");
        write_nic_row_for_node_removal_test(&pool, &newer).await;
        let revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-cas".into(),
            nic_id: "nic-rm-cas".into(),
            prior: Some(prior),
            expected: Some(expected),
        };
        seed_queued_network_operation(
            &pool,
            "op-rm-cas",
            "ReplaceNetworkAttachment",
            "vm-rm-cas",
            &revert,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(&tombstone_network_removal_node("node-rm-cas").await, None)
            .await
            .unwrap();
        assert_operation_failed_node_removed(&pool, "op-rm-cas").await;
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-cas").await,
            Some(newer),
            "expected-row CAS must preserve a newer NIC row"
        );
    }

    // Cross-VM owner guard: detach revert must not steal a NIC id now owned
    // by another VM.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-owner", "vm-rm-owner").await;
        sqlx::query("INSERT INTO vms (vm_id, node_id, display_name) VALUES ('vm-rm-other', 'node-rm-owner', 'other')")
            .execute(&pool)
            .await
            .unwrap();
        let prior = nic_row_for_test(
            "nic-rm-owner",
            "vm-rm-owner",
            "02:00:00:00:06:01",
            "10.70.0.61",
        );
        let other = nic_row_for_test(
            "nic-rm-owner",
            "vm-rm-other",
            "02:00:00:00:06:02",
            "10.70.0.62",
        );
        write_nic_row_for_node_removal_test(&pool, &other).await;
        let revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-owner".into(),
            nic_id: "nic-rm-owner".into(),
            prior: Some(prior),
            expected: None,
        };
        seed_queued_network_operation(
            &pool,
            "op-rm-owner",
            "DetachNetwork",
            "vm-rm-owner",
            &revert,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(&tombstone_network_removal_node("node-rm-owner").await, None)
            .await
            .unwrap();
        assert_operation_failed_node_removed(&pool, "op-rm-owner").await;
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-owner").await,
            Some(other),
            "cross-VM owner guard must preserve another VM's NIC row"
        );
    }
}

#[tokio::test]
async fn concurrent_duplicate_vm_nic_upserts_are_rejected_atomically() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_network_removal_fixture(&pool, "node-uniq", "vm-uniq").await;
    sqlx::query(
        "INSERT INTO networks (network_id, node_id, display_name)          VALUES ('net-rm-2', 'node-uniq', 'net-rm-2')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let repo = DesiredStateRepository::new(pool.clone());

    let mut first = nic_row_for_test("nic-uniq-a", "vm-uniq", "02:00:00:01:00:01", "10.71.0.11");
    let mut second = nic_row_for_test("nic-uniq-b", "vm-uniq", "02:00:00:01:00:01", "10.71.0.12");
    // Exercise the serialized upsert transaction with two concurrent callers.
    let (a, b) = tokio::join!(
        repo.upsert_vm_nic(&first, None),
        repo.upsert_vm_nic(&second, None)
    );
    let a_ok = a.is_ok();
    let b_ok = b.is_ok();
    assert!(
        a_ok ^ b_ok,
        "exactly one conflicting concurrent MAC write must succeed: a={a:?}, b={b:?}"
    );
    let loser = if a_ok { &b } else { &a };
    match loser {
        Err(StoreError::Conflict { entity, reason, .. }) => {
            assert_eq!(*entity, "vm_nic");
            assert!(
                reason.contains("MAC address"),
                "unexpected reason: {reason}"
            );
        }
        other => panic!("loser must be a typed Conflict, got {other:?}"),
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state WHERE vm_id = 'vm-uniq'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        count, 1,
        "conflicting optimistic NIC row must not be stored"
    );

    // Normalize the post-race baseline to the `first` row so the remaining
    // assertions do not depend on which concurrent caller happened to win.
    sqlx::query("DELETE FROM vm_nic_desired_state WHERE vm_id = 'vm-uniq'")
        .execute(&pool)
        .await
        .unwrap();
    repo.upsert_vm_nic(&first, None)
        .await
        .expect("establish deterministic baseline NIC row");

    // Same-network duplicate IP is also rejected by the serialized guard.
    second.mac_address = Some("02:00:00:01:00:02".into());
    second.ip_address = Some("10.71.0.11".into());
    second.nic_id = "nic-uniq-c".into();
    let ip_loser = repo
        .upsert_vm_nic(&second, None)
        .await
        .expect_err("duplicate same-network IP must be refused");
    match ip_loser {
        StoreError::Conflict { reason, .. } => {
            assert!(reason.contains("IP address"), "unexpected reason: {reason}")
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // The same IP on a distinct network remains valid.
    let mut other_network = second.clone();
    other_network.nic_id = "nic-uniq-d".into();
    other_network.network_id = "net-rm-2".into();
    other_network.mac_address = Some("02:00:00:01:00:03".into());
    repo.upsert_vm_nic(&other_network, None)
        .await
        .expect("same IP on a distinct network must be allowed");

    // Re-updating the same attachment with its own MAC/IP remains valid.
    first.ip_address = Some("10.71.0.19".into());
    repo.upsert_vm_nic(&first, None)
        .await
        .expect("same-attachment update preserving its own MAC/IP must be allowed");

    // The database unique indexes independently reject a raw duplicate insert
    // that bypasses the repository guard.
    let raw_duplicate = sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address, nic_model) \
         VALUES ('nic-uniq-raw', 'vm-uniq', 'net-rm', '02:00:00:01:00:01', \
                 '10.71.0.99', 'virtio')",
    )
    .execute(&pool)
    .await;
    assert!(
        matches!(
            raw_duplicate,
            Err(sqlx::Error::Database(ref db_err)) if db_err.is_unique_violation()
        ),
        "raw duplicate MAC insert must hit the unique index, got {raw_duplicate:?}"
    );
    let raw_duplicate_ip = sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address, nic_model) \
         VALUES ('nic-uniq-raw-ip', 'vm-uniq', 'net-rm', '02:00:00:01:00:04', \
                 '10.71.0.19', 'virtio')",
    )
    .execute(&pool)
    .await;
    assert!(
        matches!(
            raw_duplicate_ip,
            Err(sqlx::Error::Database(ref db_err)) if db_err.is_unique_violation()
        ),
        "raw duplicate shared-network IP insert must hit the unique index, got {raw_duplicate_ip:?}"
    );
}

#[tokio::test]
async fn node_removal_network_revert_fails_closed_on_colliding_prior_addressing() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_network_removal_fixture(&pool, "node-rm-collide", "vm-rm-collide").await;
    let prior = nic_row_for_test(
        "nic-rm-collide",
        "vm-rm-collide",
        "02:00:00:02:00:01",
        "10.72.0.1",
    );
    let optimistic = nic_row_for_test(
        "nic-rm-collide",
        "vm-rm-collide",
        "02:00:00:02:00:02",
        "10.72.0.2",
    );
    write_nic_row_for_node_removal_test(&pool, &optimistic).await;
    // Another attachment took the prior MAC while the optimistic row existed.
    let sibling = nic_row_for_test(
        "nic-rm-sibling",
        "vm-rm-collide",
        "02:00:00:02:00:01",
        "10.72.0.3",
    );
    write_nic_row_for_node_removal_test(&pool, &sibling).await;
    let revert = NetworkAttachmentRevert {
        vm_id: "vm-rm-collide".into(),
        nic_id: "nic-rm-collide".into(),
        prior: Some(prior),
        expected: Some(optimistic.clone()),
    };
    seed_queued_network_operation(
        &pool,
        "op-rm-collide",
        "ReplaceNetworkAttachment",
        "vm-rm-collide",
        &revert,
    )
    .await;
    let err = NodeRepository::new(pool.clone())
        .tombstone_node(
            &tombstone_network_removal_node("node-rm-collide").await,
            None,
        )
        .await
        .expect_err("colliding revert must abort node removal instead of stranding state");
    match err {
        StoreError::Conflict { entity, id, reason } => {
            assert_eq!(entity, "vm_nic");
            assert_eq!(id, "nic-rm-collide");
            assert!(reason.contains("MAC address"), "{reason}");
            assert!(reason.contains("nic-rm-sibling"), "{reason}");
        }
        other => panic!("expected typed Conflict, got {other:?}"),
    }
    // The whole tombstone transaction rolled back: the node is still live,
    // the operation is still active, and both NIC rows are coherent.
    let removed_at: Option<String> =
        sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rm-collide'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(removed_at, None);
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-collide'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Accepted");
    assert_eq!(code, None);
    assert_eq!(
        read_nic_row_for_node_removal_test(&pool, "nic-rm-collide").await,
        Some(optimistic),
        "failed removal must preserve the pre-transaction optimistic row"
    );
    assert_eq!(
        read_nic_row_for_node_removal_test(&pool, "nic-rm-sibling").await,
        Some(sibling),
        "existing sibling addressing must stay intact"
    );
}

async fn seed_queued_network_operation_at(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    vm_id: &str,
    revert: &NetworkAttachmentRevert,
    requested_unix_ms: i64,
) {
    use chv_controlplane_types::domain::{Generation, OperationStatus, ResourceKind};

    let correlation = serde_json::json!({ "revert": revert }).to_string();
    OperationRepository::new(pool.clone())
        .create_or_get(&OperationCreateInput {
            operation_id: OperationId::new(operation_id).unwrap(),
            idempotency_key: format!("{operation_type}:{operation_id}"),
            resource_kind: ResourceKind::Vm,
            resource_id: Some(ResourceId::new(vm_id).unwrap()),
            operation_type: operation_type.into(),
            status: OperationStatus::Accepted,
            requested_by: Some("admin".into()),
            updated_by: Some("admin".into()),
            desired_generation: Some(Generation::new(1)),
            observed_generation: None,
            correlation_id: Some(correlation),
            requested_unix_ms,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn terminal_network_attachment_failure_propagates_revert_collision_and_rolls_back_status() {
    use chv_controlplane_types::domain::OperationStatus;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_network_removal_fixture(&pool, "node-rm-term", "vm-rm-term").await;
    let prior = nic_row_for_test(
        "nic-rm-term",
        "vm-rm-term",
        "02:00:00:04:10:01",
        "10.74.10.1",
    );
    let optimistic = nic_row_for_test(
        "nic-rm-term",
        "vm-rm-term",
        "02:00:00:04:10:02",
        "10.74.10.2",
    );
    write_nic_row_for_node_removal_test(&pool, &optimistic).await;
    let sibling = nic_row_for_test(
        "nic-rm-term-sibling",
        "vm-rm-term",
        "02:00:00:04:10:01",
        "10.74.10.3",
    );
    write_nic_row_for_node_removal_test(&pool, &sibling).await;
    let revert = NetworkAttachmentRevert {
        vm_id: "vm-rm-term".into(),
        nic_id: "nic-rm-term".into(),
        prior: Some(prior),
        expected: Some(optimistic.clone()),
    };
    seed_queued_network_operation(
        &pool,
        "op-rm-term",
        "ReplaceNetworkAttachment",
        "vm-rm-term",
        &revert,
    )
    .await;

    let err = OperationRepository::new(pool.clone())
        .complete_terminal_network_attachment_operation(
            &OperationStatusUpdateInput {
                operation_id: OperationId::new("op-rm-term").unwrap(),
                status: OperationStatus::Failed,
                error_code: Some("AGENT_FAILED".into()),
                error_message: Some("attach failed".into()),
                observed_generation: None,
                updated_by: Some("orchestrator".into()),
                updated_unix_ms: 2000,
            },
            Some(&revert),
            TerminalStatusGuard::ActiveOnly,
        )
        .await
        .expect_err("colliding terminal revert must propagate typed Conflict");
    assert!(matches!(err, StoreError::Conflict { .. }), "{err:?}");
    let (status, code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-term'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(status, "Accepted");
    assert_eq!(code, None);
    assert_eq!(
        read_nic_row_for_node_removal_test(&pool, "nic-rm-term").await,
        Some(optimistic),
        "failed terminal revert must roll back the optimistic delete/replace"
    );
    assert_eq!(
        read_nic_row_for_node_removal_test(&pool, "nic-rm-term-sibling").await,
        Some(sibling)
    );
}

#[tokio::test]
async fn terminal_network_attachment_failure_with_missing_or_malformed_correlation_fails_closed() {
    use chv_controlplane_types::domain::{OperationStatus, ResourceKind};

    for (case, correlation) in [
        ("missing", None),
        ("empty", Some("   ")),
        ("malformed-json", Some("{not-json")),
        ("missing-revert", Some("{}")),
    ] {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-term-bad", "vm-rm-term-bad").await;
        let optimistic = nic_row_for_test(
            "nic-rm-term-bad",
            "vm-rm-term-bad",
            "02:00:00:04:11:01",
            "10.74.11.1",
        );
        write_nic_row_for_node_removal_test(&pool, &optimistic).await;
        OperationRepository::new(pool.clone())
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new("op-rm-term-bad").unwrap(),
                idempotency_key: "AttachNetwork:op-rm-term-bad".into(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(ResourceId::new("vm-rm-term-bad").unwrap()),
                operation_type: "AttachNetwork".into(),
                status: OperationStatus::Accepted,
                requested_by: Some("admin".into()),
                updated_by: Some("admin".into()),
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: correlation.map(str::to_string),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
        let err = OperationRepository::new(pool.clone())
            .complete_terminal_and_clear_snapshot_intent_for_operation(
                &OperationStatusUpdateInput {
                    operation_id: OperationId::new("op-rm-term-bad").unwrap(),
                    status: OperationStatus::Failed,
                    error_code: Some("AGENT_FAILED".into()),
                    error_message: Some("attach failed".into()),
                    observed_generation: None,
                    updated_by: Some("orchestrator".into()),
                    updated_unix_ms: 2000,
                },
                TerminalStatusGuard::ActiveOnly,
            )
            .await
            .expect_err(&format!(
                "{case}: malformed/missing correlation must fail closed"
            ));
        assert!(
            matches!(err, StoreError::InvalidConfiguration { .. }),
            "{case}: expected InvalidConfiguration, got {err:?}"
        );
        let (status, code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-term-bad'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Accepted", "{case}");
        assert_eq!(code, None, "{case}");
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-term-bad").await,
            Some(optimistic),
            "{case}: optimistic NIC row must remain intact when status transaction aborts"
        );
    }
}

#[tokio::test]
async fn node_removal_network_revert_folds_overlapping_queued_ops_newest_first() {
    // Initial-existing NIC: queued DetachNetwork followed by AttachNetwork
    // leaves the newest row present; newest-first folding restores the
    // original pre-detach row instead of leaving the later attach row.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-fold-restore", "vm-rm-fold-restore").await;
        let original = nic_row_for_test(
            "nic-rm-fold-restore",
            "vm-rm-fold-restore",
            "02:00:00:03:00:01",
            "10.73.0.1",
        );
        let reattached = nic_row_for_test(
            "nic-rm-fold-restore",
            "vm-rm-fold-restore",
            "02:00:00:03:00:02",
            "10.73.0.2",
        );
        write_nic_row_for_node_removal_test(&pool, &reattached).await;
        let detach_revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-fold-restore".into(),
            nic_id: "nic-rm-fold-restore".into(),
            prior: Some(original.clone()),
            expected: None,
        };
        let attach_revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-fold-restore".into(),
            nic_id: "nic-rm-fold-restore".into(),
            prior: None,
            expected: Some(reattached.clone()),
        };
        seed_queued_network_operation_at(
            &pool,
            "op-rm-fold-detach",
            "DetachNetwork",
            "vm-rm-fold-restore",
            &detach_revert,
            1000,
        )
        .await;
        // Same requested_at second, operation_id DESC is the deterministic
        // tiebreak: "op-rm-fold-z-attach" sorts before "...-detach".
        seed_queued_network_operation_at(
            &pool,
            "op-rm-fold-z-attach",
            "AttachNetwork",
            "vm-rm-fold-restore",
            &attach_revert,
            1000,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(
                &tombstone_network_removal_node("node-rm-fold-restore").await,
                None,
            )
            .await
            .unwrap();
        assert_operation_failed_node_removed(&pool, "op-rm-fold-detach").await;
        assert_operation_failed_node_removed(&pool, "op-rm-fold-z-attach").await;
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-fold-restore").await,
            Some(original),
            "folding must restore the state before the oldest queued mutation"
        );
    }

    // Initial-absent NIC: queued AttachNetwork -> ReplaceNetworkAttachment ->
    // DetachNetwork leaves no row. Newest-first folding of all three must end
    // absent instead of stranding an intermediate attached row.
    {
        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-fold-absent", "vm-rm-fold-absent").await;
        let attached = nic_row_for_test(
            "nic-rm-fold-absent",
            "vm-rm-fold-absent",
            "02:00:00:03:01:01",
            "10.73.1.1",
        );
        let replaced = nic_row_for_test(
            "nic-rm-fold-absent",
            "vm-rm-fold-absent",
            "02:00:00:03:01:02",
            "10.73.1.2",
        );
        let attach_revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-fold-absent".into(),
            nic_id: "nic-rm-fold-absent".into(),
            prior: None,
            expected: Some(attached.clone()),
        };
        let replace_revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-fold-absent".into(),
            nic_id: "nic-rm-fold-absent".into(),
            prior: Some(attached),
            expected: Some(replaced.clone()),
        };
        let detach_revert = NetworkAttachmentRevert {
            vm_id: "vm-rm-fold-absent".into(),
            nic_id: "nic-rm-fold-absent".into(),
            prior: Some(replaced),
            expected: None,
        };
        seed_queued_network_operation_at(
            &pool,
            "op-rm-fold-a1",
            "AttachNetwork",
            "vm-rm-fold-absent",
            &attach_revert,
            1000,
        )
        .await;
        seed_queued_network_operation_at(
            &pool,
            "op-rm-fold-a2",
            "ReplaceNetworkAttachment",
            "vm-rm-fold-absent",
            &replace_revert,
            2000,
        )
        .await;
        seed_queued_network_operation_at(
            &pool,
            "op-rm-fold-a3",
            "DetachNetwork",
            "vm-rm-fold-absent",
            &detach_revert,
            3000,
        )
        .await;
        NodeRepository::new(pool.clone())
            .tombstone_node(
                &tombstone_network_removal_node("node-rm-fold-absent").await,
                None,
            )
            .await
            .unwrap();
        for op_id in ["op-rm-fold-a1", "op-rm-fold-a2", "op-rm-fold-a3"] {
            assert_operation_failed_node_removed(&pool, op_id).await;
        }
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-fold-absent").await,
            None,
            "folding all three queued mutations must return to the initial absent state"
        );
    }
}

#[tokio::test]
async fn node_removal_network_revert_fails_closed_on_missing_or_malformed_correlation() {
    for (case, correlation) in [
        ("missing", None),
        ("malformed-json", Some("not-json")),
        ("missing-revert", Some("{}")),
        (
            "malformed-revert",
            Some(r#"{"revert":{"vm_id":"vm-rm-bad"}}"#),
        ),
    ] {
        use chv_controlplane_types::domain::{Generation, OperationStatus, ResourceKind};

        let test_db = TestDb::new().await;
        let pool = test_db.pool.clone();
        seed_network_removal_fixture(&pool, "node-rm-bad", "vm-rm-bad").await;
        let row = nic_row_for_test("nic-rm-bad", "vm-rm-bad", "02:00:00:04:00:01", "10.74.0.1");
        write_nic_row_for_node_removal_test(&pool, &row).await;
        OperationRepository::new(pool.clone())
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new("op-rm-bad").unwrap(),
                idempotency_key: "AttachNetwork:op-rm-bad".into(),
                resource_kind: ResourceKind::Vm,
                resource_id: Some(ResourceId::new("vm-rm-bad").unwrap()),
                operation_type: "AttachNetwork".into(),
                status: OperationStatus::Accepted,
                requested_by: Some("admin".into()),
                updated_by: Some("admin".into()),
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: correlation.map(str::to_string),
                requested_unix_ms: 1000,
            })
            .await
            .unwrap();
        let err = NodeRepository::new(pool.clone())
            .tombstone_node(&tombstone_network_removal_node("node-rm-bad").await, None)
            .await
            .expect_err(&format!(
                "{case}: missing/malformed correlation must fail closed"
            ));
        match err {
            StoreError::InvalidConfiguration { reason } => {
                assert!(reason.contains("op-rm-bad"), "{case}: {reason}");
                assert!(
                    reason.contains("correlation") || reason.contains("revert"),
                    "{case}: {reason}"
                );
            }
            other => panic!("{case}: expected typed InvalidConfiguration, got {other:?}"),
        }
        let removed_at: Option<String> =
            sqlx::query_scalar("SELECT removed_at FROM nodes WHERE node_id = 'node-rm-bad'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(removed_at, None, "{case}");
        let (status, code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM operations WHERE operation_id = 'op-rm-bad'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "Accepted", "{case}");
        assert_eq!(code, None, "{case}");
        assert_eq!(
            read_nic_row_for_node_removal_test(&pool, "nic-rm-bad").await,
            Some(row),
            "{case}: NIC row must remain intact after failed removal"
        );
    }
}

include!("tests_1081_authoritative_clear.rs");

/// Stage a file-backed database through migration 0104 (the schema before
/// `0105_vm_nic_addressing_unique`) for migration-preflight regression tests.
async fn pre_0105_database(db_name: &str) -> (tempfile::TempDir, StorePool) {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > 104 {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join(db_name).display());
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .pragma("foreign_keys", "ON")
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0105 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0104");
    let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("max applied version");
    assert_eq!(applied, 104, "fixture must stop at pre-0105 schema");
    (dir, pool)
}

type Pre0105NicRow<'a> = (&'a str, &'a str, &'a str, Option<&'a str>, Option<&'a str>);

async fn seed_pre_0105_vm_nic_rows(pool: &StorePool, rows: &[Pre0105NicRow<'_>]) {
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-dup', 'dup')")
        .execute(pool)
        .await
        .expect("seed vm");
    for network_id in ["net-a", "net-b"] {
        sqlx::query("INSERT INTO networks (network_id, display_name) VALUES (?, ?)")
            .bind(network_id)
            .bind(network_id)
            .execute(pool)
            .await
            .expect("seed network");
    }
    for (nic_id, network_id, vm_id, mac_address, ip_address) in rows {
        sqlx::query(
            "INSERT INTO vm_nic_desired_state \
             (nic_id, vm_id, network_id, mac_address, ip_address) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(nic_id)
        .bind(vm_id)
        .bind(network_id)
        .bind(mac_address)
        .bind(ip_address)
        .execute(pool)
        .await
        .expect("seed nic row");
    }
}

#[tokio::test]
async fn migration_0105_preflight_rejects_duplicate_rows_without_touching_database() {
    let (_dir, pool) = pre_0105_database("dirty-0105.db").await;
    seed_pre_0105_vm_nic_rows(
        &pool,
        &[
            (
                "nic-a",
                "net-a",
                "vm-dup",
                Some("02:00:00:00:00:01"),
                Some("10.0.0.5"),
            ),
            (
                "nic-b",
                "net-a",
                "vm-dup",
                Some(" 02:00:00:00:00:01 "),
                Some("10.0.0.5 "),
            ),
            // Same IP on a distinct network remains valid and must not be
            // reported as a conflict.
            (
                "nic-c",
                "net-b",
                "vm-dup",
                Some("02:00:00:00:00:03"),
                Some("10.0.0.5"),
            ),
        ],
    )
    .await;

    let error = crate::run_migrations(&pool, None)
        .await
        .expect_err("duplicate addressing rows must fail startup migration preflight");
    let StoreError::InvalidConfiguration { reason } = &error else {
        panic!("expected typed InvalidConfiguration startup error, got {error:?}");
    };
    assert!(
        reason.contains("0105_vm_nic_addressing_unique"),
        "diagnostic must name the migration: {reason}"
    );
    assert!(
        reason.contains("vm-dup") && reason.contains("nic-a") && reason.contains("nic-b"),
        "diagnostic must name the conflicting VM and rows: {reason}"
    );
    assert!(
        reason.contains("mac_address")
            && reason.contains("02:00:00:00:00:01")
            && reason.contains("column ip_address")
            && reason.contains("10.0.0.5"),
        "diagnostic must name both conflicting columns and normalized values: {reason}"
    );
    assert!(
        !reason.contains("nic-c"),
        "same IP on a distinct network must not be flagged: {reason}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        104,
        "failed preflight must leave the database at its pre-0105 migration state"
    );
    let indexes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name IN \
         ('idx_vm_nic_desired_unique_mac', 'idx_vm_nic_desired_unique_network_ip')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(indexes, 0, "preflight refusal must not create 0105 indexes");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        rows, 3,
        "preflight refusal must not delete or rewrite existing rows"
    );
}

#[tokio::test]
async fn migration_0105_clean_populated_upgrade_preserves_rows_and_enforces_uniqueness() {
    let (_dir, pool) = pre_0105_database("clean-0105.db").await;
    seed_pre_0105_vm_nic_rows(
        &pool,
        &[
            (
                "nic-1",
                "net-a",
                "vm-dup",
                Some("02:00:00:00:00:11"),
                Some("10.0.0.11"),
            ),
            // Same IP on a distinct network is allowed by the partial index.
            (
                "nic-2",
                "net-b",
                "vm-dup",
                Some("02:00:00:00:00:12"),
                Some("10.0.0.11"),
            ),
            ("nic-3", "net-b", "vm-dup", None, Some("")),
        ],
    )
    .await;

    crate::run_migrations(&pool, None)
        .await
        .expect("clean populated pre-0105 database must upgrade through 0120");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        120
    );
    let indexes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name IN \
         ('idx_vm_nic_desired_unique_mac', 'idx_vm_nic_desired_unique_network_ip')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(indexes, 2, "0105 unique indexes must exist after upgrade");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 3, "clean upgrade must preserve every existing row");

    let duplicate = sqlx::query(
        "INSERT INTO vm_nic_desired_state \
         (nic_id, vm_id, network_id, mac_address, ip_address) \
         VALUES ('nic-dup-after', 'vm-dup', 'net-a', '02:00:00:00:00:11', '10.0.0.99')",
    )
    .execute(&pool)
    .await;
    assert!(
        duplicate.is_err(),
        "post-upgrade duplicate MAC must be rejected by the unique index"
    );
}

#[tokio::test]
async fn migration_0105_preflight_propagates_database_errors() {
    let (_dir, pool) = pre_0105_database("broken-schema-0105.db").await;
    sqlx::query("ALTER TABLE vm_nic_desired_state RENAME TO vm_nic_desired_state_old")
        .execute(&pool)
        .await
        .expect("rename table");
    sqlx::query("CREATE TABLE vm_nic_desired_state (nic_id TEXT PRIMARY KEY)")
        .execute(&pool)
        .await
        .expect("create malformed table");
    let error = crate::run_migrations(&pool, None)
        .await
        .expect_err("malformed table must surface the database error");
    assert!(
        matches!(error, StoreError::Database(_)),
        "expected typed Database error, got {error:?}"
    );
    let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        applied, 104,
        "database error must not advance the pre-0105 schema version"
    );
}

#[tokio::test]
async fn migration_0105_post_preflight_duplicate_insert_reports_conflict_and_stays_pre_0105() {
    let (_dir, pool) = pre_0105_database("race-0105.db").await;
    seed_pre_0105_vm_nic_rows(
        &pool,
        &[(
            "nic-race-base",
            "net-a",
            "vm-dup",
            Some("02:00:00:00:00:21"),
            Some("10.0.0.21"),
        )],
    )
    .await;
    crate::db::POST_PREFLIGHT_DUPLICATE_INJECTED.store(true, std::sync::atomic::Ordering::SeqCst);
    let result = crate::run_migrations(&pool, None).await;
    crate::db::POST_PREFLIGHT_DUPLICATE_INJECTED.store(false, std::sync::atomic::Ordering::SeqCst);
    let error = result.expect_err("post-preflight duplicate must fail with actionable conflict");
    let StoreError::InvalidConfiguration { reason } = &error else {
        panic!("expected InvalidConfiguration after migration race, got {error:?}");
    };
    assert!(
        reason.contains("0105_vm_nic_addressing_unique")
            && reason.contains("vm-dup")
            && reason.contains("nic-race-base")
            && reason.contains("nic-race"),
        "race diagnostic must name migration and conflicting rows: {reason}"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        104,
        "failed unique-index migration must leave the database at pre-0105"
    );
    let indexes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name IN \
         ('idx_vm_nic_desired_unique_mac', 'idx_vm_nic_desired_unique_network_ip')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(indexes, 0, "failed migration must not leave 0105 indexes");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_nic_desired_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        rows, 2,
        "conflicting rows must be preserved for operator resolution"
    );
}

/// Stage a file-backed database through migration 0114 (the schema before
/// `0115_vm_snapshot_lifecycle`) for additive-upgrade regression tests.
async fn pre_0115_database(db_name: &str) -> (tempfile::TempDir, StorePool) {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > 114 {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join(db_name).display());
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .pragma("foreign_keys", "ON")
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0115 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0114");
    let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("max applied version");
    assert_eq!(applied, 114, "fixture must stop at pre-0115 schema");
    (dir, pool)
}

/// `0115_vm_snapshot_lifecycle` is additive: an existing legacy snapshot row
/// survives untouched with NULL operation/correlation/error metadata, the
/// operation-link index exists, and the metadata CHECK bounds reject invalid
/// values.
#[tokio::test]
async fn migration_0115_is_additive_and_preserves_legacy_snapshot_rows() {
    let (_dir, pool) = pre_0115_database("snapshots-0115.db").await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-legacy', 'legacy')")
        .execute(&pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_snapshots \
             (snapshot_id, vm_id, name, description, size_bytes, includes_memory, \
              snapshot_path, status, created_at) \
         VALUES ('snap-legacy', 'vm-legacy', 'legacy', 'before 0115', 4096, 1, \
                 '/var/lib/chv/vms/vm-legacy/snapshots/snap-legacy', 'creating', \
                 '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .expect("seed legacy snapshot row");

    crate::run_migrations(&pool, None)
        .await
        .expect("pre-0115 database must upgrade through 0120");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        120
    );
    type LegacySnapshotRow = (
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: LegacySnapshotRow = sqlx::query_as(
        "SELECT name, description, size_bytes, status, operation_id, \
                dispatch_correlation_id, error_code, error_message \
             FROM vm_snapshots WHERE snapshot_id = 'snap-legacy'",
    )
    .fetch_one(&pool)
    .await
    .expect("legacy snapshot row must survive");
    assert_eq!(
        row,
        (
            "legacy".to_string(),
            "before 0115".to_string(),
            4096,
            "creating".to_string(),
            None,
            None,
            None,
            None,
        ),
        "0115 must not rewrite historical snapshot rows"
    );
    let index: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name = 'idx_vm_snapshots_operation'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(index, 1, "0115 operation-link index must exist");

    for invalid in [String::new(), "c".repeat(4097)] {
        let result = sqlx::query(
            "UPDATE vm_snapshots SET dispatch_correlation_id = ? \
             WHERE snapshot_id = 'snap-legacy'",
        )
        .bind(&invalid)
        .execute(&pool)
        .await;
        assert!(
            result.is_err(),
            "dispatch_correlation_id length {} must be rejected by the 0115 CHECK constraint",
            invalid.len()
        );
    }
    let valid_correlation = "p".repeat(4096);
    sqlx::query(
        "UPDATE vm_snapshots SET dispatch_correlation_id = ? \
         WHERE snapshot_id = 'snap-legacy'",
    )
    .bind(&valid_correlation)
    .execute(&pool)
    .await
    .expect("maximum correlation length must be accepted");
    for invalid in [String::new(), "x".repeat(129)] {
        let result =
            sqlx::query("UPDATE vm_snapshots SET error_code = ? WHERE snapshot_id = 'snap-legacy'")
                .bind(&invalid)
                .execute(&pool)
                .await;
        assert!(
            result.is_err(),
            "error_code length {} must be rejected by the 0115 CHECK constraint",
            invalid.len()
        );
    }
    for invalid in [String::new(), "y".repeat(1025)] {
        let result = sqlx::query(
            "UPDATE vm_snapshots SET error_message = ? WHERE snapshot_id = 'snap-legacy'",
        )
        .bind(&invalid)
        .execute(&pool)
        .await;
        assert!(
            result.is_err(),
            "error_message length {} must be rejected by the 0115 CHECK constraint",
            invalid.len()
        );
    }
    let valid_code = "C".repeat(128);
    let valid_message = "m".repeat(1024);
    sqlx::query(
        "UPDATE vm_snapshots SET operation_id = 'op-linked', error_code = ?, error_message = ? \
         WHERE snapshot_id = 'snap-legacy'",
    )
    .bind(&valid_code)
    .bind(&valid_message)
    .execute(&pool)
    .await
    .expect("maximum bounded metadata must be accepted");
}

/// Stage a file-backed database through migration 0115 (the schema before
/// `0116_vm_iso_media_boot_order`) for additive-upgrade regression tests.
async fn pre_0116_database(db_name: &str) -> (tempfile::TempDir, StorePool) {
    use crate::ControlPlaneStoreConfig;
    use std::str::FromStr;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > 115 {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join(db_name).display());
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .pragma("foreign_keys", "ON")
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(options)
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0116 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0115");
    let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("max applied version");
    assert_eq!(applied, 115, "fixture must stop at pre-0116 schema");
    (dir, pool)
}

/// `0116_vm_iso_media_boot_order` is additive: existing `vm_desired_state`
/// rows keep NULL `boot_order_json`, the media table starts empty, and the
/// new CHECK constraints reject malformed boot-order/media carriers.
#[tokio::test]
async fn migration_0116_is_additive_and_constrains_media_and_boot_order() {
    let (_dir, pool) = pre_0116_database("media-0116.db").await;
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES ('vm-legacy', 'legacy')")
        .execute(&pool)
        .await
        .expect("seed vm");
    sqlx::query(
        "INSERT INTO vm_desired_state \
             (vm_id, desired_generation, desired_power_state) \
         VALUES ('vm-legacy', 7, 'Stopped')",
    )
    .execute(&pool)
    .await
    .expect("seed legacy desired state");

    let pre_media_table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'table' AND name = 'vm_media_desired_state'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pre_media_table, 0, "pre-0116 schema has no media table");

    crate::run_migrations(&pool, None)
        .await
        .expect("pre-0116 database must upgrade through 0120");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        120
    );
    let presaved: (i64, Option<String>) = sqlx::query_as(
        "SELECT desired_generation, boot_order_json \
         FROM vm_desired_state WHERE vm_id = 'vm-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        presaved,
        (7, None),
        "0116 must leave existing desired rows semantically untouched"
    );
    let media_index: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'index' AND name = 'idx_vm_media_desired_vm_id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(media_index, 1);

    // Valid attached row and Detached transition are accepted without any
    // host-file interaction.
    sqlx::query(
        "INSERT INTO vm_media_desired_state \
             (vm_id, attachment_id, source_path, desired_status) \
         VALUES ('vm-legacy', 'media-a', '/var/lib/chv/media/a.iso', 'Attached')",
    )
    .execute(&pool)
    .await
    .expect("valid media desired row");
    assert!(
        sqlx::query(
            "INSERT INTO vm_media_desired_state \
                 (vm_id, attachment_id, source_path, desired_status) \
             VALUES ('vm-legacy', 'media-a', '/var/lib/chv/media/a.iso', 'Attached')",
        )
        .execute(&pool)
        .await
        .is_err(),
        "duplicate (vm_id, attachment_id) must be rejected"
    );
    sqlx::query(
        "UPDATE vm_media_desired_state SET desired_status = 'Detached' \
         WHERE vm_id = 'vm-legacy' AND attachment_id = 'media-a'",
    )
    .execute(&pool)
    .await
    .expect("detach desired status transition");
    let detached_status: String = sqlx::query_scalar(
        "SELECT desired_status FROM vm_media_desired_state \
         WHERE vm_id = 'vm-legacy' AND attachment_id = 'media-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(detached_status, "Detached");

    for (label, attachment_id, source_path, status) in [
        ("empty-id", "", "/var/lib/chv/media/a.iso", "Attached"),
        ("dotdot-id", "..", "/var/lib/chv/media/a.iso", "Attached"),
        ("slash-id", "a/b", "/var/lib/chv/media/a.iso", "Attached"),
        ("relative-path", "media-b", "var/lib/chv/a.iso", "Attached"),
        (
            "traversal-path",
            "media-b",
            "/var/lib/chv/../etc/a.iso",
            "Attached",
        ),
        (
            "trailing-traversal",
            "media-b",
            "/var/lib/chv/media/..",
            "Attached",
        ),
        (
            "bad-status",
            "media-b",
            "/var/lib/chv/media/b.iso",
            "Mounted",
        ),
    ] {
        let result = sqlx::query(
            "INSERT INTO vm_media_desired_state \
                 (vm_id, attachment_id, source_path, desired_status) \
             VALUES ('vm-legacy', ?, ?, ?)",
        )
        .bind(attachment_id)
        .bind(source_path)
        .bind(status)
        .execute(&pool)
        .await;
        assert!(result.is_err(), "{label} must be rejected by 0116 CHECK");
    }

    // Boot order JSON must be a bounded JSON array.
    sqlx::query("UPDATE vm_desired_state SET boot_order_json = '[\"disk-0\",\"media-a\"]' WHERE vm_id = 'vm-legacy'")
        .execute(&pool)
        .await
        .expect("valid boot order array");
    for (label, value) in [
        ("not-json", "not-json".to_string()),
        ("object", "{\"a\":1}".to_string()),
        ("string", "\"disk-0\"".to_string()),
        ("too-long", format!("[\"{}\"]", "a".repeat(65536))),
    ] {
        let result = sqlx::query(
            "UPDATE vm_desired_state SET boot_order_json = ? WHERE vm_id = 'vm-legacy'",
        )
        .bind(&value)
        .execute(&pool)
        .await;
        assert!(result.is_err(), "{label} boot order must be rejected");
    }
    let stored: String = sqlx::query_scalar(
        "SELECT boot_order_json FROM vm_desired_state WHERE vm_id = 'vm-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, "[\"disk-0\",\"media-a\"]");
}

fn platform_desired_state_input(vm_id: &str, platform_uuid: Option<&str>) -> VmDesiredStateInput {
    VmDesiredStateInput {
        vm_id: ResourceId::new(vm_id).unwrap(),
        node_id: None,
        display_name: format!("VM {vm_id}"),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(1),
        desired_status: Some("Running".to_string()),
        requested_by: Some("tester".to_string()),
        updated_by: Some("tester".to_string()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(1024),
        image_ref: Some("/kernel".to_string()),
        boot_mode: None,
        desired_power_state: Some("Running".to_string()),
        vsock_enabled: None,
        balloon: None,
        platform_uuid: platform_uuid.map(str::to_string),
        boot: None,
        boot_order: None,
        requested_unix_ms: 1000,
    }
}

#[tokio::test]
async fn test_vm_platform_uuid_upsert_validates_and_never_overwrites() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    let vm_id = "vm-platform-preserve";

    for invalid in [
        "550E8400-E29B-41D4-A716-446655440000",
        "550e8400e29b41d4a716446655440000",
        "not-a-uuid",
    ] {
        let error = repo
            .upsert_vm(&platform_desired_state_input(vm_id, Some(invalid)), None)
            .await
            .expect_err("invalid platform_uuid must be refused");
        assert!(
            matches!(error, StoreError::InvalidConfiguration { .. }),
            "unexpected error for {invalid:?}: {error:?}"
        );
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state WHERE vm_id = ?")
        .bind(vm_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "validation failure must not insert a row");

    let first = "550e8400-e29b-41d4-a716-446655440000";
    let other = "6ba7b810-9dad-41d1-80b4-00c04fd430c8";
    repo.upsert_vm(&platform_desired_state_input(vm_id, Some(first)), None)
        .await
        .unwrap();

    let mut without = platform_desired_state_input(vm_id, None);
    without.desired_generation = Generation::new(2);
    repo.upsert_vm(&without, None).await.unwrap();
    let persisted: Option<String> =
        sqlx::query_scalar("SELECT platform_uuid FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(persisted.as_deref(), Some(first));

    let mut changed = platform_desired_state_input(vm_id, Some(other));
    changed.desired_generation = Generation::new(3);
    repo.upsert_vm(&changed, None).await.unwrap();
    let persisted: Option<String> =
        sqlx::query_scalar("SELECT platform_uuid FROM vm_desired_state WHERE vm_id = ?")
            .bind(vm_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        persisted.as_deref(),
        Some(first),
        "a persisted platform UUID must never be regenerated or overwritten"
    );
    assert_eq!(
        repo.ensure_vm_platform_uuid(&ResourceId::new(vm_id).unwrap())
            .await
            .unwrap(),
        first
    );
}

#[tokio::test]
async fn test_ensure_vm_platform_uuid_assigns_once_and_rejects_bad_storage() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    let vm_id = "vm-platform-ensure";

    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, 'VM ensure')")
        .bind(vm_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO vm_desired_state (vm_id, desired_generation, platform_uuid) \
         VALUES (?, 1, NULL)",
    )
    .bind(vm_id)
    .execute(&pool)
    .await
    .unwrap();

    let resource_id = ResourceId::new(vm_id).unwrap();
    let assigned = repo.ensure_vm_platform_uuid(&resource_id).await.unwrap();
    chv_common::platform::validate_platform_uuid(&assigned).unwrap();
    assert_eq!(assigned.as_bytes()[14], b'4');
    assert!(matches!(assigned.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    assert_eq!(
        repo.ensure_vm_platform_uuid(&resource_id).await.unwrap(),
        assigned,
        "repeated ensure must return the same persisted UUID"
    );

    let missing = ResourceId::new("vm-platform-missing").unwrap();
    assert!(matches!(
        repo.ensure_vm_platform_uuid(&missing).await,
        Err(StoreError::NotFound {
            entity: "vm_desired_state",
            ..
        })
    ));

    // The migration CHECK only bounds length; a malformed 36-byte stored
    // value must still fail closed rather than reach dispatch.
    sqlx::query("UPDATE vm_desired_state SET platform_uuid = ? WHERE vm_id = ?")
        .bind("550E8400-E29B-41D4-A716-446655440000")
        .bind(vm_id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        repo.ensure_vm_platform_uuid(&resource_id).await,
        Err(StoreError::InvalidConfiguration { .. })
    ));
}

#[tokio::test]
async fn test_migration_0110_backfills_existing_vm_platform_uuids_once() {
    use std::str::FromStr as _;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().unwrap();
    for entry in std::fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap();
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version < 110 {
            std::fs::copy(entry.path(), staging.path().join(entry.file_name())).unwrap();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", dir.path().join("platform-0110.db").display());
    let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
        .unwrap()
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(5));
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate::Migrator::new(staging.path())
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let pre_row: Option<String> =
        sqlx::query_scalar("SELECT platform_uuid FROM vm_desired_state LIMIT 1")
            .fetch_optional(&pool)
            .await
            .unwrap_or(None);
    assert!(
        pre_row.is_none(),
        "pre-0110 schema must not have platform_uuid"
    );

    for vm_id in ["vm-pre-a", "vm-pre-b"] {
        sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
            .bind(vm_id)
            .bind(vm_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO vm_desired_state (vm_id, desired_generation) VALUES (?, 1)")
            .bind(vm_id)
            .execute(&pool)
            .await
            .unwrap();
    }

    crate::migrator(None)
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT vm_id, platform_uuid FROM vm_desired_state ORDER BY vm_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
    let mut uuids = Vec::new();
    for (vm_id, uuid) in &rows {
        let uuid = uuid
            .as_deref()
            .unwrap_or_else(|| panic!("missing backfill for {vm_id}"));
        chv_common::platform::validate_platform_uuid(uuid).unwrap();
        assert_eq!(uuid.as_bytes()[14], b'4', "{vm_id}: {uuid}");
        assert!(
            matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "{vm_id}: {uuid}"
        );
        uuids.push(uuid.to_string());
    }
    assert_ne!(uuids[0], uuids[1], "each row must receive a fresh UUID");

    crate::migrator(None)
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();
    let after: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT vm_id, platform_uuid FROM vm_desired_state ORDER BY vm_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        after, rows,
        "a repeat migration run must not regenerate UUIDs"
    );
}

fn test_issued_migration_metadata(node_id: &str, tag: &str) -> IssuedMigrationTlsMetadata {
    IssuedMigrationTlsMetadata {
        node_id: node_id.to_string(),
        ca_certificate_sha256: "c".repeat(64),
        ca_not_before_unix_ms: 1_700_000_000_000,
        ca_not_after_unix_ms: 4_102_444_800_000,
        client_certificate_serial: format!("{tag}-mig-client"),
        client_certificate_sha256: format!("{tag}-client-fp"),
        client_not_before_unix_ms: 1_700_000_000_000,
        client_not_after_unix_ms: 4_102_444_800_000,
        server_certificate_serial: format!("{tag}-mig-server"),
        server_certificate_sha256: format!("{tag}-server-fp"),
        server_not_before_unix_ms: 1_700_000_000_000,
        server_not_after_unix_ms: 4_102_444_800_000,
        server_ip_sans: vec!["10.44.0.12".to_string()],
    }
}

/// ADR-056 §2: enrollment records the issued migration client/server leaf
/// serials in the same transaction as token consumption, the node row, the
/// per-node credential, and audit evidence. A failed audit enqueue or invalid
/// serial pair rolls back every write, including migration issuance history.
#[tokio::test]
async fn enrollment_commit_records_migration_serials_atomically() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let token_repo = BootstrapTokenRepository::new(pool.clone());
    let vtep_repo = VtepRepository::new(pool.clone());
    let credential_repo =
        NodeAgentCredentialRepository::with_crypto(pool.clone(), test_credential_encryption());
    let node_id = NodeId::new("node-enroll-migration-serials").unwrap();

    let token_hash = "a665a45920422f9d417e4867efdc4fb8a04a1f3fff1fa07e998e86f7f7a27ae3";
    sqlx::query("INSERT INTO bootstrap_tokens (token_hash, one_time_use) VALUES (?, true)")
        .bind(token_hash)
        .execute(&pool)
        .await
        .unwrap();

    let node = dual_serial_upsert_input(&node_id, Some("enroll-client"), Some("enroll-server"));
    let inventory = node_transport_inventory_input(&node_id, 8, None, None, None, None);
    let version = NodeVersionInput {
        node_id: node_id.clone(),
        component_name: "chv-agent".into(),
        version: "0.4.0".into(),
        source: Some("enrollment".into()),
        reported_unix_ms: 2_000,
    };
    let oversized_audit = AuditOutboxInsert {
        outbox_id: "ob-enroll-migration-oversized".into(),
        audit_id: "audit-enroll-migration-oversized".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: node_id.to_string(),
            actor_username: node_id.to_string(),
            actor_role: "node".into(),
            action: "EnrollNode".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/EnrollNode".into(),
            resource_kind: Some("node".into()),
            resource_id: Some(node_id.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "x".repeat(16 * 1024 + 1),
        },
        created_at_ms: 1_000,
    };
    let prepared = credential_repo.prepare(node_id.as_str()).unwrap();
    let invalid_metadata = IssuedMigrationTlsMetadata {
        client_certificate_serial: "same-serial".into(),
        server_certificate_serial: "same-serial".into(),
        ..test_issued_migration_metadata(node_id.as_str(), "invalid")
    };
    let invalid_pair = EnrollmentCommit {
        token: "123",
        node_id: node_id.as_str(),
        node: &node,
        prepared_credential: Some(&prepared),
        inventory: &inventory,
        version: &version,
        feature_capabilities: &[],
        vtep_ip: None,
        fabric_identity: None,
        migration_tls: Some(&invalid_metadata),
        invitation_id: None,
        bootstrap_serial: None,
        join_token: None,
        enforce_new_node: false,
    };
    let error = commit_enrollment(
        &node_repo,
        &token_repo,
        &vtep_repo,
        &invalid_pair,
        Some(&oversized_audit),
    )
    .await
    .expect_err("identical migration serials must be refused before any write");
    assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
    assert_eq!(
        token_repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::Valid,
        "an invalid migration serial pair must not consume the bootstrap token"
    );

    let failing_metadata = test_issued_migration_metadata(node_id.as_str(), "fail");
    let failing = EnrollmentCommit {
        token: "123",
        node_id: node_id.as_str(),
        node: &node,
        prepared_credential: Some(&prepared),
        inventory: &inventory,
        version: &version,
        feature_capabilities: &[],
        vtep_ip: None,
        fabric_identity: None,
        migration_tls: Some(&failing_metadata),
        invitation_id: None,
        bootstrap_serial: None,
        join_token: None,
        enforce_new_node: false,
    };
    let error = commit_enrollment(
        &node_repo,
        &token_repo,
        &vtep_repo,
        &failing,
        Some(&oversized_audit),
    )
    .await
    .expect_err("oversized audit evidence must roll back enrollment");
    assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
    assert_eq!(
        token_repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::Valid,
        "rolled-back enrollment must leave the one-time token unconsumed"
    );
    assert!(matches!(
        node_repo.get_certificate_serials(&node_id).await,
        Err(StoreError::NotFound { .. })
    ));
    let history = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap();
    assert!(
        history.is_empty(),
        "no migration serial may survive rollback"
    );
    assert!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&node_id)
            .await
            .unwrap()
            .is_empty(),
        "no issued migration TLS metadata may survive rollback"
    );
    assert!(credential_repo
        .list_for_node(node_id.as_str())
        .await
        .unwrap()
        .is_empty());
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0);

    let audit = AuditOutboxInsert {
        outbox_id: "ob-enroll-migration".into(),
        audit_id: "audit-enroll-migration".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: node_id.to_string(),
            actor_username: node_id.to_string(),
            actor_role: "node".into(),
            action: "EnrollNode".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/EnrollNode".into(),
            resource_kind: Some("node".into()),
            resource_id: Some(node_id.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };
    let success_metadata = test_issued_migration_metadata(node_id.as_str(), "ok");
    let success = EnrollmentCommit {
        token: "123",
        node_id: node_id.as_str(),
        node: &node,
        prepared_credential: Some(&prepared),
        inventory: &inventory,
        version: &version,
        feature_capabilities: &[],
        vtep_ip: None,
        fabric_identity: None,
        migration_tls: Some(&success_metadata),
        invitation_id: None,
        bootstrap_serial: None,
        join_token: None,
        enforce_new_node: false,
    };
    let outcome = commit_enrollment(&node_repo, &token_repo, &vtep_repo, &success, Some(&audit))
        .await
        .expect("valid enrollment commits");
    assert!(matches!(
        outcome,
        EnrollmentCommitOutcome::Committed {
            node_credential: Some(_)
        }
    ));
    assert_eq!(
        token_repo.validate("123").await.unwrap(),
        BootstrapTokenValidation::AlreadyUsed {
            consumed_by_node_id: Some(node_id.to_string())
        }
    );
    let serials = node_repo.get_certificate_serials(&node_id).await.unwrap();
    assert_eq!(serials.certificate_serial.as_deref(), Some("enroll-client"));
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("enroll-server")
    );
    let history: Vec<(String, String)> = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.serial, row.kind))
        .collect();
    assert_eq!(
        history,
        vec![
            ("enroll-client".to_string(), "client".to_string()),
            ("enroll-server".to_string(), "server".to_string()),
            ("ok-mig-client".to_string(), "client".to_string()),
            ("ok-mig-server".to_string(), "server".to_string()),
        ],
        "node and migration leaf serials commit into the shared issuance history"
    );
    assert_eq!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&node_id)
            .await
            .unwrap(),
        vec![success_metadata],
        "issued migration TLS metadata commits with the serials"
    );
    assert!(credential_repo
        .get_active(node_id.as_str())
        .await
        .unwrap()
        .is_some());
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1);
}

/// ADR-056 §2: certificate rotation and the legacy update path record optional
/// migration client/server serial pairs atomically with node serials, the
/// credential, and audit outbox evidence. Lost CAS, invalid pairs, and audit
/// failures roll back every write.
#[tokio::test]
async fn rotation_and_update_record_migration_serials_atomically() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let credential_repo =
        NodeAgentCredentialRepository::with_crypto(pool.clone(), test_credential_encryption());
    let node_id = NodeId::new("node-rotate-migration-serials").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_id,
            Some("client-a"),
            Some("server-a"),
        ))
        .await
        .unwrap();

    let audit = AuditOutboxInsert {
        outbox_id: "ob-rotate-migration".into(),
        audit_id: "audit-rotate-migration".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: node_id.to_string(),
            actor_username: node_id.to_string(),
            actor_role: "node".into(),
            action: "RotateNodeCertificate".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate".into(),
            resource_kind: Some("node".into()),
            resource_id: Some(node_id.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };
    let prepared = credential_repo.prepare(node_id.as_str()).unwrap();

    let invalid_rotate_metadata = IssuedMigrationTlsMetadata {
        client_certificate_serial: "mig-same".into(),
        server_certificate_serial: "mig-same".into(),
        ..test_issued_migration_metadata(node_id.as_str(), "rotate-invalid")
    };
    let error = node_repo
        .rotate_certificate_serials_with_proof_credential_and_migration(
            &node_id,
            "client-a",
            "client-a",
            "client-b",
            Some("server-b"),
            Some(&prepared),
            Some(&audit),
            Some(&invalid_rotate_metadata),
        )
        .await
        .expect_err("identical migration serials are refused");
    assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
    let stale_rotate_metadata = test_issued_migration_metadata(node_id.as_str(), "rotate-stale");
    assert!(
        !node_repo
            .rotate_certificate_serials_with_proof_credential_and_migration(
                &node_id,
                "stale-client",
                "stale-client",
                "client-b",
                Some("server-b"),
                Some(&prepared),
                Some(&audit),
                Some(&stale_rotate_metadata),
            )
            .await
            .unwrap()
            .rotated,
        "a lost CAS must report false"
    );
    assert_eq!(
        node_repo
            .get_certificate_serials(&node_id)
            .await
            .unwrap()
            .certificate_serial
            .as_deref(),
        Some("client-a"),
        "lost CAS must leave the node serial untouched"
    );
    let history_after_lost_cas: Vec<String> = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.serial)
        .collect();
    assert!(
        !history_after_lost_cas
            .iter()
            .any(|serial| serial.starts_with("mig-")),
        "lost CAS must not record migration serials: {history_after_lost_cas:?}"
    );
    assert_eq!(
        history_after_lost_cas,
        vec!["client-a", "server-a"],
        "only the seeded identity serials exist after a lost CAS"
    );
    assert!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&node_id)
            .await
            .unwrap()
            .is_empty(),
        "a lost CAS must not record issued migration TLS metadata"
    );
    assert!(credential_repo
        .list_for_node(node_id.as_str())
        .await
        .unwrap()
        .is_empty());
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0);

    let rotate_metadata = test_issued_migration_metadata(node_id.as_str(), "rotate");
    let outcome = node_repo
        .rotate_certificate_serials_with_proof_credential_and_migration(
            &node_id,
            "client-a",
            "client-a",
            "client-b",
            Some("server-b"),
            Some(&prepared),
            Some(&audit),
            Some(&rotate_metadata),
        )
        .await
        .unwrap();
    assert!(outcome.rotated);
    assert!(outcome.node_credential.is_some());
    let history: Vec<(String, String)> = node_repo
        .list_issued_certificate_serials(&node_id)
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.serial, row.kind))
        .collect();
    assert_eq!(
        history,
        vec![
            ("client-a".to_string(), "client".to_string()),
            ("server-a".to_string(), "server".to_string()),
            ("client-b".to_string(), "client".to_string()),
            ("server-b".to_string(), "server".to_string()),
            ("rotate-mig-client".to_string(), "client".to_string()),
            ("rotate-mig-server".to_string(), "server".to_string()),
        ]
    );
    assert_eq!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&node_id)
            .await
            .unwrap(),
        vec![rotate_metadata.clone()]
    );
    let (outbox_rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 1);

    // Legacy/old-CP rotation without migration identity keeps prior issued
    // migration metadata intact rather than clearing the history.
    assert!(node_repo
        .rotate_certificate_serials(
            &node_id,
            "client-b",
            "client-legacy-next",
            Some("server-legacy-next"),
            None,
        )
        .await
        .unwrap());
    assert_eq!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&node_id)
            .await
            .unwrap(),
        vec![rotate_metadata],
        "old-CP rotation path must preserve issued migration metadata"
    );

    // Legacy update path: an audit failure after the serials are staged rolls
    // back the serial update, history, and migration issuance records.
    let legacy_id = NodeId::new("node-update-migration-serials").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(&legacy_id, None, None))
        .await
        .unwrap();
    let oversized = AuditOutboxInsert {
        outbox_id: "ob-update-migration-oversized".into(),
        audit_id: "audit-update-migration-oversized".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: legacy_id.to_string(),
            actor_username: legacy_id.to_string(),
            actor_role: "node".into(),
            action: "RotateNodeCertificate".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate".into(),
            resource_kind: Some("node".into()),
            resource_id: Some(legacy_id.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "x".repeat(16 * 1024 + 1),
        },
        created_at_ms: 1_000,
    };
    let update_fail_metadata = test_issued_migration_metadata(legacy_id.as_str(), "update-fail");
    let error = node_repo
        .update_certificate_serial_with_credential_and_migration(
            &legacy_id,
            "client-update",
            None,
            Some(&oversized),
            Some(&update_fail_metadata),
        )
        .await
        .expect_err("oversized audit must roll back the update");
    assert!(matches!(error, StoreError::InvalidConfiguration { .. }));
    assert_eq!(
        node_repo.get_certificate_serial(&legacy_id).await.unwrap(),
        None,
        "the serial update must roll back"
    );
    assert!(node_repo
        .list_issued_certificate_serials(&legacy_id)
        .await
        .unwrap()
        .is_empty());
    assert!(MigrationTlsMetadataRepository::new(pool.clone())
        .list_issued(&legacy_id)
        .await
        .unwrap()
        .is_empty());

    let update_audit = AuditOutboxInsert {
        outbox_id: "ob-update-migration".into(),
        audit_id: "audit-update-migration".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: legacy_id.to_string(),
            actor_username: legacy_id.to_string(),
            actor_role: "node".into(),
            action: "RotateNodeCertificate".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate".into(),
            resource_kind: Some("node".into()),
            resource_id: Some(legacy_id.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };
    let update_metadata = test_issued_migration_metadata(legacy_id.as_str(), "update");
    node_repo
        .update_certificate_serial_with_credential_and_migration(
            &legacy_id,
            "client-update",
            None,
            Some(&update_audit),
            Some(&update_metadata),
        )
        .await
        .unwrap();
    assert_eq!(
        node_repo
            .get_certificate_serial(&legacy_id)
            .await
            .unwrap()
            .as_deref(),
        Some("client-update")
    );
    let history: Vec<String> = node_repo
        .list_issued_certificate_serials(&legacy_id)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.serial)
        .collect();
    assert_eq!(
        history,
        vec!["client-update", "update-mig-client", "update-mig-server"]
    );
    assert_eq!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&legacy_id)
            .await
            .unwrap(),
        vec![update_metadata.clone()],
        "legacy insecure update records migration metadata atomically"
    );

    // Old-CP update without migration identity preserves prior issued metadata.
    node_repo
        .update_certificate_serial(&legacy_id, "client-update-legacy-next", None)
        .await
        .unwrap();
    assert_eq!(
        MigrationTlsMetadataRepository::new(pool.clone())
            .list_issued(&legacy_id)
            .await
            .unwrap(),
        vec![update_metadata],
        "old-CP legacy update path must preserve issued migration metadata"
    );
}

/// ADR-029 §3 / ADR-056 §2: the control plane's issuance checks reject
/// previously issued serials across nodes and kinds, and a duplicate serial
/// fails enrollment/rotation atomically without committing any write (no new
/// schema migration or DB-level unique index is relied on).
#[tokio::test]
async fn issued_certificate_serials_conflicts_roll_back_transactionally() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let node_repo = NodeRepository::new(pool.clone());
    let credential_repo =
        NodeAgentCredentialRepository::with_crypto(pool.clone(), test_credential_encryption());

    let node_a = NodeId::new("node-serial-unique-a").unwrap();
    let node_b = NodeId::new("node-serial-unique-b").unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_a,
            Some("unique-client-a"),
            Some("unique-server-a"),
        ))
        .await
        .unwrap();
    node_repo
        .upsert_node(&dual_serial_upsert_input(
            &node_b,
            Some("unique-client-b"),
            Some("unique-server-b"),
        ))
        .await
        .unwrap();

    // Exact retry of an existing row is idempotent.
    node_repo
        .record_issued_migration_serials(&node_a, "unique-mig-client", "unique-mig-server")
        .await
        .unwrap();
    node_repo
        .record_issued_migration_serials(&node_a, "unique-mig-client", "unique-mig-server")
        .await
        .unwrap();
    let node_a_serials: Vec<String> = node_repo
        .list_issued_certificate_serials(&node_a)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.serial)
        .collect();
    assert_eq!(
        node_a_serials
            .iter()
            .filter(|serial| serial.as_str() == "unique-mig-client")
            .count(),
        1,
        "idempotent retry must not duplicate history"
    );

    // Reusing a migration serial on another node is a conflict, and the
    // failed pair records neither leaf.
    let error = node_repo
        .record_issued_migration_serials(&node_b, "unique-mig-client", "unique-mig-server-b")
        .await
        .expect_err("cross-node serial reuse must be refused");
    assert!(
        matches!(
            &error,
            StoreError::Conflict {
                entity: "certificate_serial",
                ..
            }
        ),
        "unexpected error: {error:?}"
    );
    let node_b_serials: Vec<String> = node_repo
        .list_issued_certificate_serials(&node_b)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.serial)
        .collect();
    assert_eq!(
        node_b_serials,
        vec!["unique-client-b", "unique-server-b"],
        "failed migration serial pair must record nothing"
    );

    // Reusing a node serial for a migration identity fails too.
    let error = node_repo
        .record_issued_migration_serials(&node_b, "unique-client-a", "unique-server-new")
        .await
        .expect_err("node/migration serial reuse must be refused");
    assert!(matches!(
        &error,
        StoreError::Conflict {
            entity: "certificate_serial",
            ..
        }
    ));

    // Rotation with a colliding node serial rolls back serials, history,
    // credential, migration metadata, and audit outbox together.
    let prepared = credential_repo.prepare(node_b.as_str()).unwrap();
    let audit = AuditOutboxInsert {
        outbox_id: "ob-serial-conflict".into(),
        audit_id: "audit-serial-conflict".into(),
        payload: AuditLogInsert {
            occurred_at_ms: 1_000,
            actor_id: node_b.to_string(),
            actor_username: node_b.to_string(),
            actor_role: "node".into(),
            action: "RotateNodeCertificate".into(),
            method: "gRPC".into(),
            path: "chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate".into(),
            resource_kind: Some("node".into()),
            resource_id: Some(node_b.to_string()),
            outcome: "success".into(),
            status_code: 200,
            correlation_id: None,
            operation_id: None,
            source_ip: None,
            metadata: "{}".into(),
        },
        created_at_ms: 1_000,
    };
    let metadata = test_issued_migration_metadata(node_b.as_str(), "unique-conflict");
    let error = node_repo
        .rotate_certificate_serials_with_proof_credential_and_migration(
            &node_b,
            "unique-client-b",
            "unique-client-b",
            "unique-client-a",
            Some("unique-server-rotated"),
            Some(&prepared),
            Some(&audit),
            Some(&metadata),
        )
        .await
        .expect_err("rotation onto an already issued serial must fail");
    assert!(
        matches!(
            &error,
            StoreError::Conflict {
                entity: "certificate_serial",
                ..
            }
        ),
        "unexpected error: {error:?}"
    );
    let serials = node_repo.get_certificate_serials(&node_b).await.unwrap();
    assert_eq!(
        serials.certificate_serial.as_deref(),
        Some("unique-client-b"),
        "failed rotation must not change the active serial"
    );
    assert_eq!(
        serials.server_certificate_serial.as_deref(),
        Some("unique-server-b")
    );
    assert_eq!(
        node_repo
            .list_issued_certificate_serials(&node_b)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.serial)
            .collect::<Vec<_>>(),
        vec!["unique-client-b", "unique-server-b"],
        "failed rotation must not record the colliding node or migration serials"
    );
    assert!(credential_repo
        .list_for_node(node_b.as_str())
        .await
        .unwrap()
        .is_empty());
    assert!(MigrationTlsMetadataRepository::new(pool.clone())
        .list_issued(&node_b)
        .await
        .unwrap()
        .is_empty());
    let outbox_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outbox_rows, 0);
}

#[tokio::test]
async fn test_vm_balloon_upsert_refuses_missing_or_nonpositive_memory() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    let mut input = VmDesiredStateInput {
        vm_id: ResourceId::new("vm-balloon-no-memory").unwrap(),
        node_id: None,
        display_name: "vm-balloon-no-memory".into(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(1),
        desired_status: Some("Running".into()),
        requested_by: Some("tester".into()),
        updated_by: Some("tester".into()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: None,
        image_ref: Some("img".into()),
        boot_mode: None,
        desired_power_state: Some("Running".into()),
        vsock_enabled: None,
        balloon: Some(chv_common::balloon::BalloonConfig {
            enabled: true,
            size_bytes: 512,
            deflate_on_oom: false,
            free_page_reporting: true,
        }),
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1_000,
        boot: None,
    };
    assert!(matches!(
        repo.upsert_vm(&input, None).await,
        Err(StoreError::InvalidConfiguration { .. })
    ));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "refused balloon upsert must write nothing");

    input.memory_bytes = Some(0);
    assert!(matches!(
        repo.upsert_vm(&input, None).await,
        Err(StoreError::InvalidConfiguration { .. })
    ));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "nonpositive memory refusal must write nothing");

    // Balloon target at/above memory is refused before any write.
    input.memory_bytes = Some(512);
    assert!(matches!(
        repo.upsert_vm(&input, None).await,
        Err(StoreError::InvalidConfiguration { .. })
    ));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vm_desired_state")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "balloon at memory refusal must write nothing");

    // With positive memory in the same input the tuple is validated and written.
    input.memory_bytes = Some(4096);
    repo.upsert_vm(&input, None).await.unwrap();
    let stored: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT memory_bytes, balloon_size_bytes FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind("vm-balloon-no-memory")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (Some(4096), Some(512)));
}

#[tokio::test]
async fn test_vm_balloon_upsert_preserves_shape_and_target_patch_is_fenced() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    let vm_id = ResourceId::new("vm-balloon-store").unwrap();
    let balloon = chv_common::balloon::BalloonConfig {
        enabled: true,
        size_bytes: 512,
        deflate_on_oom: false,
        free_page_reporting: true,
    };
    let mut input = VmDesiredStateInput {
        vm_id: vm_id.clone(),
        node_id: None,
        display_name: "vm-balloon-store".into(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(5),
        desired_status: Some("Running".into()),
        requested_by: Some("tester".into()),
        updated_by: Some("tester".into()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(4096),
        image_ref: Some("img".into()),
        boot_mode: None,
        desired_power_state: Some("Running".into()),
        vsock_enabled: None,
        balloon: Some(balloon),
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1_000,
        boot: None,
    };
    repo.upsert_vm(&input, None).await.unwrap();
    let stored: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
                balloon_free_page_reporting FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (Some(1), Some(512), Some(0), Some(1)));

    // A later upsert omitting balloon must preserve the configured device.
    input.desired_generation = Generation::new(6);
    input.requested_unix_ms = 2_000;
    input.balloon = None;
    repo.upsert_vm(&input, None).await.unwrap();
    let preserved: (Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT balloon_enabled, balloon_size_bytes, balloon_deflate_on_oom, \
                balloon_free_page_reporting FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(preserved, (Some(1), Some(512), Some(0), Some(1)));

    let target = |generation: u64, size: u64| VmBalloonTargetPatchInput {
        vm_id: vm_id.clone(),
        balloon_size_bytes: size,
        desired_generation: Generation::new(generation),
        requested_by: Some("tester".into()),
        target_node_id: None,
        requested_unix_ms: 3_000 + generation as i64,
    };
    repo.set_vm_balloon_target(&target(7, 1024), None)
        .await
        .unwrap();
    let patched: (i64, Option<i64>, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, balloon_enabled, balloon_size_bytes, \
                balloon_deflate_on_oom, balloon_free_page_reporting \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(patched, (7, Some(1), Some(1024), Some(0), Some(1)));

    assert!(matches!(
        repo.set_vm_balloon_target(&target(6, 2048), None).await,
        Err(StoreError::StaleGeneration { .. })
    ));
    assert!(matches!(
        repo.set_vm_balloon_target(&target(8, i64::MAX as u64 + 1), None)
            .await,
        Err(StoreError::InvalidConfiguration { .. })
    ));

    // A VM without a configured balloon refuses the target patch.
    let plain_id = ResourceId::new("vm-balloon-absent").unwrap();
    let mut plain = input.clone();
    plain.vm_id = plain_id.clone();
    plain.balloon = None;
    repo.upsert_vm(&plain, None).await.unwrap();
    let plain_patch = VmBalloonTargetPatchInput {
        vm_id: plain_id,
        balloon_size_bytes: 0,
        desired_generation: Generation::new(9),
        requested_by: Some("tester".into()),
        target_node_id: None,
        requested_unix_ms: 9_000,
    };
    assert!(matches!(
        repo.set_vm_balloon_target(&plain_patch, None).await,
        Err(StoreError::InvalidConfiguration { .. })
    ));
}

/// #1254 / ADR-054: set_vm_resources is an atomic last-line store guard: a
/// memory patch cannot move below an enabled balloon target, while memory
/// omitted, disabled/NULL balloon, and growth strictly above the target keep
/// working.
#[tokio::test]
async fn test_set_vm_resources_enforces_balloon_below_memory_boundary() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    let balloon = chv_common::balloon::BalloonConfig {
        enabled: true,
        size_bytes: 1024,
        deflate_on_oom: true,
        free_page_reporting: true,
    };
    let base_input = |vm_id: &str, generation: u64, balloon| VmDesiredStateInput {
        vm_id: ResourceId::new(vm_id).unwrap(),
        node_id: None,
        display_name: vm_id.to_string(),
        tenant_id: None,
        placement_policy: None,
        desired_generation: Generation::new(generation),
        desired_status: Some("Active".into()),
        requested_by: Some("tester".into()),
        updated_by: Some("tester".into()),
        target_node_id: None,
        cpu_count: Some(2),
        memory_bytes: Some(4096),
        image_ref: Some("img".into()),
        boot_mode: None,
        desired_power_state: Some("Stopped".into()),
        vsock_enabled: None,
        balloon,
        platform_uuid: None,
        boot_order: None,
        requested_unix_ms: 1_000,
        boot: None,
    };
    let vm_id = ResourceId::new("vm-res-balloon").unwrap();
    repo.upsert_vm(&base_input("vm-res-balloon", 5, Some(balloon)), None)
        .await
        .unwrap();
    let patch = |vm_id: ResourceId, generation: u64, cpu: Option<i32>, memory: Option<i64>| {
        VmResourcesPatchInput {
            vm_id,
            cpu_count: cpu,
            memory_bytes: memory,
            desired_generation: Generation::new(generation),
            requested_by: Some("tester".into()),
            target_node_id: None,
            requested_unix_ms: 2_000 + generation as i64,
        }
    };

    // Equal and below target are refused with a typed invalid-configuration
    // error and leave the row untouched.
    for (label, target) in [("equal", 1024i64), ("below", 512i64)] {
        let err = repo
            .set_vm_resources(&patch(vm_id.clone(), 6, Some(2), Some(target)), None)
            .await
            .expect_err("memory at/below balloon must be refused");
        assert!(
            matches!(err, StoreError::InvalidConfiguration { ref reason } if reason.contains("balloon")),
            "{label}: expected InvalidConfiguration, got {err:?}"
        );
    }
    let stored: (i64, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, memory_bytes, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (5, Some(4096), Some(1024)));

    // Memory omitted (vCPU-only patch) preserves historical behavior.
    repo.set_vm_resources(&patch(vm_id.clone(), 6, Some(4), None), None)
        .await
        .unwrap();
    let stored: (i64, Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, cpu_count, memory_bytes, balloon_size_bytes \
         FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (6, Some(4), Some(4096), Some(1024)));

    // Growth strictly above the target and the minimal legal decrement
    // (target + 1) are allowed.
    repo.set_vm_resources(&patch(vm_id.clone(), 7, Some(4), Some(8192)), None)
        .await
        .unwrap();
    repo.set_vm_resources(&patch(vm_id.clone(), 8, Some(4), Some(1025)), None)
        .await
        .unwrap();
    let stored: (i64, Option<i64>) = sqlx::query_as(
        "SELECT desired_generation, memory_bytes FROM vm_desired_state WHERE vm_id = ?",
    )
    .bind(vm_id.as_str())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (8, Some(1025)));

    // NULL/absent balloon and disabled balloon rows may shrink freely.
    let plain_id = ResourceId::new("vm-res-plain").unwrap();
    repo.upsert_vm(&base_input("vm-res-plain", 1, None), None)
        .await
        .unwrap();
    repo.set_vm_resources(&patch(plain_id, 2, Some(2), Some(512)), None)
        .await
        .unwrap();
    let plain_memory: Option<i64> =
        sqlx::query_scalar("SELECT memory_bytes FROM vm_desired_state WHERE vm_id = ?")
            .bind("vm-res-plain")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(plain_memory, Some(512));

    let disabled_id = ResourceId::new("vm-res-disabled").unwrap();
    repo.upsert_vm(&base_input("vm-res-disabled", 1, Some(balloon)), None)
        .await
        .unwrap();
    sqlx::query("UPDATE vm_desired_state SET balloon_enabled = 0 WHERE vm_id = ?")
        .bind(disabled_id.as_str())
        .execute(&pool)
        .await
        .unwrap();
    repo.set_vm_resources(&patch(disabled_id, 2, Some(2), Some(512)), None)
        .await
        .unwrap();
    let disabled_memory: Option<i64> =
        sqlx::query_scalar("SELECT memory_bytes FROM vm_desired_state WHERE vm_id = ?")
            .bind("vm-res-disabled")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(disabled_memory, Some(512));
}

#[tokio::test]
async fn enrollment_invitation_pending_cap_is_enforced_inside_immediate_transaction() {
    let test_db = TestDb::new().await;
    let repo = NodeEnrollmentRepository::new(test_db.pool.clone());
    let expires_at = chv_common::datetime::format_rfc3339(
        time::OffsetDateTime::now_utc() + time::Duration::minutes(30),
    );
    let not_after = chv_common::datetime::format_rfc3339(
        time::OffsetDateTime::now_utc() + time::Duration::minutes(35),
    );
    for index in 0..(MAX_PENDING_INVITATIONS - 1) {
        let invitation_id = format!("inv-store-cap-{index}");
        let node_id = format!("hv-store-cap-{index}");
        let token_hash = format!("{:064x}", index + 1);
        let serial = format!("{:08x}", 0x2000 + index);
        let outcome = repo
            .create_invitation(
                &CreateInvitationInput {
                    invitation_id: &invitation_id,
                    node_id: &node_id,
                    display_name: None,
                    expected_advertise_addr: "192.0.2.90",
                    intent_kind: INTENT_KIND_NEW,
                    token_hash: &token_hash,
                    bootstrap_certificate_serial: &serial,
                    bootstrap_not_after: &not_after,
                    expires_at: &expires_at,
                    created_by: "seed",
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(outcome, CreateInvitationOutcome::Created(_)));
    }

    // One slot remains. Two concurrent creators both pass any preflight and
    // race for the final slot; the BEGIN IMMEDIATE transaction must admit
    // exactly one and return PendingLimit for the other.
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for index in 0..2u32 {
        let repo = repo.clone();
        let barrier = barrier.clone();
        let invitation_id = format!("inv-store-race-{index}");
        let node_id = format!("hv-store-race-{index}");
        let token_hash = format!("{:064x}", 0x9000 + index);
        let serial = format!("{:08x}", 0x3000 + index);
        let expires_at = expires_at.clone();
        let not_after = not_after.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let outcome = repo
                .create_invitation(
                    &CreateInvitationInput {
                        invitation_id: &invitation_id,
                        node_id: &node_id,
                        display_name: None,
                        expected_advertise_addr: "192.0.2.91",
                        intent_kind: INTENT_KIND_NEW,
                        token_hash: &token_hash,
                        bootstrap_certificate_serial: &serial,
                        bootstrap_not_after: &not_after,
                        expires_at: &expires_at,
                        created_by: "race",
                    },
                    None,
                )
                .await
                .unwrap();
            outcome
        }));
    }
    let mut created = 0usize;
    let mut limited = 0usize;
    for handle in handles {
        match handle.await.unwrap() {
            CreateInvitationOutcome::Created(_) => created += 1,
            CreateInvitationOutcome::PendingLimit => limited += 1,
            other => panic!("unexpected race outcome: {other:?}"),
        }
    }
    assert_eq!(created, 1, "exactly the final slot may be created");
    assert_eq!(limited, 1, "the losing concurrent creator must hit the cap");
    let pending_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM node_enrollment_invitations WHERE status = 'pending'",
    )
    .fetch_one(&test_db.pool)
    .await
    .unwrap();
    assert_eq!(pending_count, MAX_PENDING_INVITATIONS);
    let bootstrap_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bootstrap_tokens")
        .fetch_one(&test_db.pool)
        .await
        .unwrap();
    assert_eq!(
        bootstrap_count, MAX_PENDING_INVITATIONS,
        "the rejected insert must roll back its bootstrap token too"
    );
}

async fn seed_identity_vm(pool: &StorePool, vm_id: &str) {
    sqlx::query("INSERT INTO vms (vm_id, display_name) VALUES (?, ?)")
        .bind(vm_id)
        .bind(vm_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_identity_operation(
    pool: &StorePool,
    operation_id: &str,
    operation_type: &str,
    volume_id: &str,
    generation: i64,
    correlation_id: &str,
) {
    sqlx::query(
        "INSERT INTO operations \
         (operation_id, idempotency_key, resource_kind, resource_id, operation_type, \
          status, desired_generation, correlation_id, requested_at, updated_at) \
         VALUES (?, ?, 'volume', ?, ?, 'Accepted', ?, ?, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(operation_id)
    .bind(format!("idem-{operation_id}"))
    .bind(volume_id)
    .bind(operation_type)
    .bind(generation)
    .bind(correlation_id)
    .execute(pool)
    .await
    .unwrap();
}

fn file_store_options(url: &str) -> sqlx::sqlite::SqliteConnectOptions {
    use std::str::FromStr;
    sqlx::sqlite::SqliteConnectOptions::from_str(url)
        .expect("sqlite options")
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
        .pragma("foreign_keys", "ON")
        .busy_timeout(std::time::Duration::from_secs(5))
}

async fn open_file_store(db_name: &str) -> (tempfile::TempDir, String, StorePool) {
    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join(db_name).display());
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(file_store_options(&url))
        .await
        .expect("pool");
    crate::run_migrations(&pool, None)
        .await
        .expect("apply migrations");
    (dir, url, pool)
}

async fn connect_file_store(url: &str) -> StorePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(file_store_options(url))
        .await
        .expect("reopen pool")
}

/// Stage a file-backed database through migration 0119 (the schema before
/// `0120_volume_attachment_identity`) for additive-upgrade regression tests.
async fn pre_0120_database(db_name: &str) -> (tempfile::TempDir, StorePool) {
    use crate::ControlPlaneStoreConfig;

    fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
        entry
            .file_name()
            .to_string_lossy()
            .split('_')
            .next()
            .and_then(|prefix| prefix.parse().ok())
    }

    let source_dir = crate::migrations_path(None).into_owned();
    let staging = tempfile::tempdir().expect("staging dir");
    for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
        let entry = entry.expect("migration entry");
        let Some(version) = migration_version(&entry) else {
            continue;
        };
        if version > 119 {
            continue;
        }
        std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
            .expect("copy migration");
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let url = format!("sqlite://{}", dir.path().join(db_name).display());
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(8)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(file_store_options(&url))
        .await
        .expect("pool");
    let old_config = ControlPlaneStoreConfig {
        database_url: url,
        migrations_dir: staging.path().to_path_buf(),
        max_connections: 8,
        acquire_timeout_secs: 5,
    };
    crate::migrator(Some(&old_config))
        .await
        .expect("pre-0120 migrator")
        .run(&pool)
        .await
        .expect("apply migrations through 0119");
    let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("max applied version");
    assert_eq!(applied, 119, "fixture must stop at pre-0120 schema");
    (dir, pool)
}

/// `0120_volume_attachment_identity` is additive: existing volume desired
/// rows survive with NULL durable identity, and the new CHECK enforces the
/// canonical safe-id contract.
#[tokio::test]
async fn migration_0120_attachment_identity_is_additive_and_constrained() {
    assert!(
        crate::migrations_path(None)
            .join("0120_volume_attachment_identity.sql")
            .is_file(),
        "the pinned 0120 migration must ship"
    );
    let (_dir, pool) = pre_0120_database("attachment-identity-0120.db").await;
    let pre_column: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('volume_desired_state') \
         WHERE name = 'attachment_id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pre_column, 0, "pre-0120 schema has no attachment_id column");

    seed_identity_vm(&pool, "vm-0120-legacy").await;
    sqlx::query(
        "INSERT INTO volumes (volume_id, display_name, capacity_bytes) \
         VALUES ('vol-0120-legacy', 'vol', 1024)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO volume_desired_state \
             (volume_id, desired_generation, desired_status, attached_vm_id, \
              attachment_operation_id) \
         VALUES ('vol-0120-legacy', 3, 'Attached', 'vm-0120-legacy', 'op-0120-legacy')",
    )
    .execute(&pool)
    .await
    .unwrap();

    crate::run_migrations(&pool, None)
        .await
        .expect("pre-0120 database must upgrade through 0120");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        120
    );
    let legacy_row: (
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT desired_generation, desired_status, attached_vm_id, \
                    attachment_operation_id, attachment_id \
             FROM volume_desired_state WHERE volume_id = 'vol-0120-legacy'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        legacy_row,
        (
            3,
            Some("Attached".to_string()),
            Some("vm-0120-legacy".to_string()),
            Some("op-0120-legacy".to_string()),
            None,
        ),
        "legacy rows must keep NULL durable attachment identity"
    );

    sqlx::query(
        "UPDATE volume_desired_state SET attachment_id = 'disk.online-1_A' \
         WHERE volume_id = 'vol-0120-legacy'",
    )
    .execute(&pool)
    .await
    .expect("a canonical safe id must satisfy the 0120 CHECK");
    let long = "a".repeat(129);
    for invalid in [
        String::new(),
        ".".to_string(),
        "..".to_string(),
        "a..b".to_string(),
        "a/b".to_string(),
        "a b".to_string(),
        "disk\0bad".to_string(),
        "\0".to_string(),
        long,
    ] {
        let result = sqlx::query(
            "UPDATE volume_desired_state SET attachment_id = ? \
             WHERE volume_id = 'vol-0120-legacy'",
        )
        .bind(&invalid)
        .execute(&pool)
        .await;
        assert!(
            result.is_err(),
            "attachment_id {invalid:?} must be rejected by the 0120 CHECK"
        );
    }
}

/// #1203: an online attach stores the exact durable identity atomically with
/// the attachment pointer, operation marker, and audit row; it survives a
/// pool close/reopen and resolves directly from storage.
#[tokio::test]
async fn attachment_identity_commits_atomically_and_survives_reopen() {
    let (_dir, url, pool) = open_file_store("attachment-identity-reopen.db").await;
    seed_vds_volume(&pool, "vol-reopen", 1, Some("Available")).await;
    seed_identity_vm(&pool, "vm-reopen").await;
    seed_identity_operation(
        &pool,
        "op-reopen-attach",
        "AttachVolume",
        "vol-reopen",
        2,
        "vm=vm-reopen:attach-online=true;attachment_id=disk-reopen-a;attach-authority=core-managed:prev=",
    )
    .await;
    let repo = DesiredStateRepository::new(pool.clone());
    let input = VolumeAttachmentPatchInput {
        volume_id: ResourceId::new("vol-reopen").unwrap(),
        desired_generation: Generation::new(2),
        desired_status: Some("Attached".into()),
        requested_by: Some("test".into()),
        updated_by: None,
        attached_vm_id: Some(ResourceId::new("vm-reopen").unwrap()),
        attachment_operation_id: Some("op-reopen-attach".into()),
        requested_unix_ms: 2_000,
    };
    repo.set_volume_attachment(
        &input,
        Some(&test_audit_insert(
            "ob-reopen-attach",
            "AttachVolume",
            "volume",
            "vol-reopen",
        )),
    )
    .await
    .expect("online attach commits atomically");
    let expected = VolumeAttachmentStateRow {
        attached_vm_id: Some("vm-reopen".into()),
        attachment_operation_id: Some("op-reopen-attach".into()),
        attachment_id: Some("disk-reopen-a".into()),
    };
    assert_eq!(
        repo.get_volume_attachment_state(&ResourceId::new("vol-reopen").unwrap())
            .await
            .unwrap(),
        Some(expected.clone())
    );
    assert_eq!(
        crate::resolve_attached_storage_attachment_id(&pool, "vm-reopen", "vol-reopen")
            .await
            .unwrap()
            .as_deref(),
        Some("disk-reopen-a")
    );
    let outbox_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_outbox WHERE outbox_id = 'ob-reopen-attach'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(outbox_rows, 1, "the audit row commits with the identity");

    pool.close().await;
    let reopened = connect_file_store(&url).await;
    let reopened_repo = DesiredStateRepository::new(reopened.clone());
    assert_eq!(
        reopened_repo
            .get_volume_attachment_state(&ResourceId::new("vol-reopen").unwrap())
            .await
            .unwrap(),
        Some(expected),
        "durable identity must survive reopening the store"
    );
    assert_eq!(
        crate::resolve_attached_storage_attachment_id(&reopened, "vm-reopen", "vol-reopen")
            .await
            .unwrap()
            .as_deref(),
        Some("disk-reopen-a")
    );
    reopened.close().await;
}

/// #1203: legacy and offline attachments persist NULL durable identity and
/// keep resolving to the historical `volume_id`; detach clears the identity.
#[tokio::test]
async fn legacy_and_offline_attachment_patches_store_null_identity() {
    use std::collections::BTreeSet;

    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-legacy-null", 1, Some("Available")).await;
    seed_vds_volume(&pool, "vol-offline-null", 1, Some("Available")).await;
    seed_identity_vm(&pool, "vm-null").await;
    seed_identity_operation(
        &pool,
        "op-offline-null",
        "AttachVolume",
        "vol-offline-null",
        2,
        "vm=vm-null:prev=",
    )
    .await;

    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            volume_id: ResourceId::new("vol-legacy-null").unwrap(),
            desired_generation: Generation::new(2),
            desired_status: Some("Attached".into()),
            requested_by: Some("test".into()),
            updated_by: None,
            attached_vm_id: Some(ResourceId::new("vm-null").unwrap()),
            attachment_operation_id: None,
            requested_unix_ms: 2_000,
        },
        None,
    )
    .await
    .unwrap();
    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            volume_id: ResourceId::new("vol-offline-null").unwrap(),
            desired_generation: Generation::new(2),
            desired_status: Some("Attached".into()),
            requested_by: Some("test".into()),
            updated_by: None,
            attached_vm_id: Some(ResourceId::new("vm-null").unwrap()),
            attachment_operation_id: Some("op-offline-null".into()),
            requested_unix_ms: 2_000,
        },
        None,
    )
    .await
    .unwrap();

    for volume_id in ["vol-legacy-null", "vol-offline-null"] {
        let state = repo
            .get_volume_attachment_state(&ResourceId::new(volume_id).unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.attached_vm_id.as_deref(), Some("vm-null"));
        assert_eq!(
            state.attachment_id, None,
            "{volume_id} must keep NULL durable identity"
        );
        assert_eq!(
            crate::resolve_attached_storage_attachment_id(&pool, "vm-null", volume_id)
                .await
                .unwrap()
                .as_deref(),
            Some(volume_id)
        );
    }
    let expected: BTreeSet<String> = ["vol-legacy-null", "vol-offline-null"]
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(
        crate::resolve_attached_storage_attachment_ids(&pool, "vm-null")
            .await
            .unwrap(),
        expected
    );

    seed_identity_operation(
        &pool,
        "op-detach-null",
        "DetachVolume",
        "vol-offline-null",
        4,
        "vm=vm-null:force=false",
    )
    .await;
    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            volume_id: ResourceId::new("vol-offline-null").unwrap(),
            desired_generation: Generation::new(4),
            desired_status: Some("Detached".into()),
            requested_by: Some("test".into()),
            updated_by: None,
            attached_vm_id: None,
            attachment_operation_id: Some("op-detach-null".into()),
            requested_unix_ms: 4_000,
        },
        None,
    )
    .await
    .unwrap();
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-offline-null").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.attached_vm_id, None);
    assert_eq!(state.attachment_id, None);
    assert_eq!(
        crate::resolve_attached_storage_attachment_id(&pool, "vm-null", "vol-offline-null")
            .await
            .unwrap(),
        None
    );
}

/// #1203: explicit/write-time identity derivation requires the exact owning
/// online AttachVolume correlation; a same-operation replay may not overwrite
/// an already-persisted identity.
#[tokio::test]
async fn attachment_identity_write_validates_correlation_and_preserves_replay() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_vds_volume(&pool, "vol-id-a", 1, Some("Available")).await;
    seed_vds_volume(&pool, "vol-id-offline", 1, Some("Available")).await;
    seed_identity_vm(&pool, "vm-id").await;
    seed_identity_operation(
        &pool,
        "op-id-online",
        "AttachVolume",
        "vol-id-a",
        2,
        "vm=vm-id:attach-online=true;attachment_id=disk-id-a;attach-authority=core-managed:prev=",
    )
    .await;
    seed_identity_operation(
        &pool,
        "op-id-offline",
        "AttachVolume",
        "vol-id-offline",
        2,
        "vm=vm-id:prev=",
    )
    .await;
    let input = VolumeAttachmentPatchInput {
        volume_id: ResourceId::new("vol-id-a").unwrap(),
        desired_generation: Generation::new(2),
        desired_status: Some("Attached".into()),
        requested_by: Some("test".into()),
        updated_by: None,
        attached_vm_id: Some(ResourceId::new("vm-id").unwrap()),
        attachment_operation_id: Some("op-id-online".into()),
        requested_unix_ms: 2_000,
    };

    for invalid in ["../disk", "disk-id-wrong"] {
        assert!(
            repo.set_volume_attachment_with_identity(&input, invalid, None)
                .await
                .is_err(),
            "identity {invalid:?} must not match the online operation correlation"
        );
    }
    let offline_input = VolumeAttachmentPatchInput {
        volume_id: ResourceId::new("vol-id-offline").unwrap(),
        desired_generation: Generation::new(2),
        attachment_operation_id: Some("op-id-offline".into()),
        ..input.clone()
    };
    assert!(
        repo.set_volume_attachment_with_identity(&offline_input, "disk-id-offline", None)
            .await
            .is_err(),
        "an offline operation must not persist a durable online identity"
    );
    assert_eq!(
        repo.get_volume_attachment_state(&ResourceId::new("vol-id-offline").unwrap())
            .await
            .unwrap()
            .unwrap()
            .attachment_id,
        None
    );

    repo.set_volume_attachment_with_identity(&input, "disk-id-a", None)
        .await
        .expect("matching explicit identity persists");
    repo.set_volume_attachment(
        &VolumeAttachmentPatchInput {
            desired_generation: Generation::new(3),
            ..input.clone()
        },
        None,
    )
    .await
    .expect("same-operation replay with the same pointer/identity is idempotent");
    assert_eq!(
        repo.get_volume_attachment_state(&ResourceId::new("vol-id-a").unwrap())
            .await
            .unwrap()
            .unwrap()
            .attachment_id
            .as_deref(),
        Some("disk-id-a")
    );

    // Even if a conflicting correlation is observed later, the replay must
    // not overwrite the identity that this operation already persisted.
    sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = 'op-id-online'")
        .bind("vm=vm-id:attach-online=true;attachment_id=disk-id-b;attach-authority=core-managed:prev=")
        .execute(&pool)
        .await
        .unwrap();
    let replay_override = repo
        .set_volume_attachment_with_identity(
            &VolumeAttachmentPatchInput {
                desired_generation: Generation::new(4),
                ..input
            },
            "disk-id-b",
            None,
        )
        .await;
    assert!(
        replay_override.is_err(),
        "replay must not overwrite a persisted durable attachment identity"
    );
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-id-a").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.attachment_id.as_deref(), Some("disk-id-a"));
    assert_eq!(state.attached_vm_id.as_deref(), Some("vm-id"));
}

/// #1203: resolution fails closed on mismatched, dangling, offline, and
/// ambiguous durable identities instead of guessing.
#[tokio::test]
async fn attach_identity_resolution_rejects_bad_durable_rows() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    for vm in [
        "vm-id-mismatch",
        "vm-id-dangling",
        "vm-id-dangling-legacy",
        "vm-id-ambiguous",
        "vm-id-offline",
        "vm-id-malformed",
    ] {
        seed_identity_vm(&pool, vm).await;
    }
    seed_vds_volume(&pool, "vol-id-mismatch", 1, Some("Attached")).await;
    seed_vds_volume(&pool, "vol-id-dangling", 1, Some("Attached")).await;
    seed_vds_volume(&pool, "vol-id-dangling-legacy", 1, Some("Attached")).await;
    seed_vds_volume(&pool, "vol-id-ambiguous", 1, Some("Attached")).await;
    seed_vds_volume(&pool, "vol-id-offline-row", 1, Some("Attached")).await;
    seed_vds_volume(&pool, "vol-id-malformed-row", 1, Some("Attached")).await;
    seed_identity_operation(
        &pool,
        "op-id-mismatch",
        "AttachVolume",
        "vol-id-mismatch",
        2,
        "vm=vm-id-mismatch:attach-online=true;attachment_id=disk-corr;attach-authority=core-managed:prev=",
    )
    .await;
    seed_identity_operation(
        &pool,
        "op-id-offline-row",
        "AttachVolume",
        "vol-id-offline-row",
        2,
        "vm=vm-id-offline:prev=",
    )
    .await;
    seed_identity_operation(
        &pool,
        "op-id-malformed-row",
        "AttachVolume",
        "vol-id-malformed-row",
        2,
        "vm=vm-id-malformed:attach-online=true;attach-authority=core-managed:prev=",
    )
    .await;

    for (volume_id, vm_id, op_id, identity) in [
        (
            "vol-id-mismatch",
            "vm-id-mismatch",
            Some("op-id-mismatch"),
            Some("disk-stored"),
        ),
        (
            "vol-id-dangling",
            "vm-id-dangling",
            Some("op-id-missing"),
            Some("disk-dangling"),
        ),
        (
            "vol-id-dangling-legacy",
            "vm-id-dangling-legacy",
            Some("op-id-missing-legacy"),
            None,
        ),
        (
            "vol-id-ambiguous",
            "vm-id-ambiguous",
            None,
            Some("disk-no-owner"),
        ),
        (
            "vol-id-offline-row",
            "vm-id-offline",
            Some("op-id-offline-row"),
            Some("disk-online-on-offline"),
        ),
        (
            "vol-id-malformed-row",
            "vm-id-malformed",
            Some("op-id-malformed-row"),
            None,
        ),
    ] {
        sqlx::query(
            "UPDATE volume_desired_state \
             SET attached_vm_id = ?, attachment_operation_id = ?, attachment_id = ? \
             WHERE volume_id = ?",
        )
        .bind(vm_id)
        .bind(op_id)
        .bind(identity)
        .bind(volume_id)
        .execute(&pool)
        .await
        .unwrap();
        let single = crate::resolve_attached_storage_attachment_id(&pool, vm_id, volume_id).await;
        assert!(
            single.is_err(),
            "volume {volume_id} with identity {identity:?} must fail closed, got {single:?}"
        );
    }
}

/// #1203: duplicate resolved attachment identities on one VM fail closed.
#[tokio::test]
async fn attach_identity_resolution_rejects_duplicate_resolved_ids() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    seed_identity_vm(&pool, "vm-id-dup").await;
    for (volume_id, op_id) in [
        ("vol-id-dup-1", "op-id-dup-1"),
        ("vol-id-dup-2", "op-id-dup-2"),
    ] {
        seed_vds_volume(&pool, volume_id, 1, Some("Attached")).await;
        seed_identity_operation(
            &pool,
            op_id,
            "AttachVolume",
            volume_id,
            2,
            "vm=vm-id-dup:attach-online=true;attachment_id=disk-id-dup;attach-authority=core-managed:prev=",
        )
        .await;
        sqlx::query(
            "UPDATE volume_desired_state \
             SET attached_vm_id = 'vm-id-dup', attachment_operation_id = ?, \
                 attachment_id = 'disk-id-dup' \
             WHERE volume_id = ?",
        )
        .bind(op_id)
        .bind(volume_id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            crate::resolve_attached_storage_attachment_id(&pool, "vm-id-dup", volume_id)
                .await
                .unwrap()
                .as_deref(),
            Some("disk-id-dup")
        );
    }
    let result = crate::resolve_attached_storage_attachment_ids(&pool, "vm-id-dup").await;
    assert!(
        result.is_err(),
        "duplicate resolved attachment_id on one VM must fail closed, got {result:?}"
    );
}

/// #1203: resize preserves the durable attachment identity and refuses an
/// online resize correlation that does not match it.
#[tokio::test]
async fn volume_resize_preserves_durable_attachment_identity_and_rejects_mismatch() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    for (volume_id, op_id, attachment_id, vm_id) in [
        (
            "vol-resize-online",
            "op-resize-attach-online",
            "disk-resize-a",
            "vm-resize",
        ),
        (
            "vol-resize-offline",
            "op-resize-attach-offline",
            "disk-resize-off",
            "vm-resize-off",
        ),
    ] {
        seed_vds_volume(&pool, volume_id, 1, Some("Available")).await;
        seed_identity_vm(&pool, vm_id).await;
        seed_identity_operation(
            &pool,
            op_id,
            "AttachVolume",
            volume_id,
            2,
            &format!(
                "vm={vm_id}:attach-online=true;attachment_id={attachment_id};attach-authority=core-managed:prev="
            ),
        )
        .await;
        repo.set_volume_attachment(
            &VolumeAttachmentPatchInput {
                volume_id: ResourceId::new(volume_id).unwrap(),
                desired_generation: Generation::new(2),
                desired_status: Some("Attached".into()),
                requested_by: Some("test".into()),
                updated_by: None,
                attached_vm_id: Some(ResourceId::new(vm_id).unwrap()),
                attachment_operation_id: Some(op_id.into()),
                requested_unix_ms: 2_000,
            },
            None,
        )
        .await
        .unwrap();
    }

    seed_identity_operation(
        &pool,
        "op-resize-online-ok",
        "ResizeVolume",
        "vol-resize-online",
        3,
        "size=4096;volume-resize-authority=core-managed;attached_vm_id=vm-resize;online=true;attachment_id=disk-resize-a",
    )
    .await;
    assert!(repo
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: ResourceId::new("vol-resize-online").unwrap(),
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                resize_to_bytes: Some(4096),
                resize_operation_id: Some("op-resize-online-ok".into()),
                requested_unix_ms: 3_000,
            },
            None,
        )
        .await
        .unwrap());
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-resize-online").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.attachment_id.as_deref(), Some("disk-resize-a"));

    seed_identity_operation(
        &pool,
        "op-resize-online-bad",
        "ResizeVolume",
        "vol-resize-online",
        4,
        "size=8192;volume-resize-authority=core-managed;attached_vm_id=vm-resize;online=true;attachment_id=disk-resize-other",
    )
    .await;
    let mismatch = repo
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: ResourceId::new("vol-resize-online").unwrap(),
                desired_generation: Generation::new(4),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                resize_to_bytes: Some(8192),
                resize_operation_id: Some("op-resize-online-bad".into()),
                requested_unix_ms: 4_000,
            },
            None,
        )
        .await;
    assert!(
        mismatch.is_err(),
        "a mismatched online resize correlation must fail closed"
    );
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-resize-online").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        state.attachment_id.as_deref(),
        Some("disk-resize-a"),
        "a refused resize must not alter the durable identity"
    );

    seed_identity_operation(
        &pool,
        "op-resize-offline-ok",
        "ResizeVolume",
        "vol-resize-offline",
        3,
        "size=8192;volume-resize-authority=core-managed",
    )
    .await;
    assert!(repo
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: ResourceId::new("vol-resize-offline").unwrap(),
                desired_generation: Generation::new(3),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                resize_to_bytes: Some(8192),
                resize_operation_id: Some("op-resize-offline-ok".into()),
                requested_unix_ms: 3_000,
            },
            None,
        )
        .await
        .unwrap());
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-resize-offline").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        state.attachment_id.as_deref(),
        Some("disk-resize-off"),
        "offline resize must preserve the existing durable identity"
    );

    // A pre-0120/legacy attachment row (pointer only, NULL durable identity,
    // no attachment operation marker) remains resizable online while keeping
    // its NULL durable identity and historical volume_id fallback.
    seed_vds_volume(&pool, "vol-resize-legacy", 1, Some("Attached")).await;
    seed_identity_vm(&pool, "vm-resize-legacy").await;
    sqlx::query(
        "UPDATE volume_desired_state SET attached_vm_id = 'vm-resize-legacy' \
         WHERE volume_id = 'vol-resize-legacy'",
    )
    .execute(&pool)
    .await
    .unwrap();
    seed_identity_operation(
        &pool,
        "op-resize-legacy-ok",
        "ResizeVolume",
        "vol-resize-legacy",
        2,
        "size=4096;volume-resize-authority=core-managed;attached_vm_id=vm-resize-legacy;online=true;attachment_id=disk-resize-legacy",
    )
    .await;
    assert!(repo
        .set_volume_resize(
            &VolumeResizePatchInput {
                volume_id: ResourceId::new("vol-resize-legacy").unwrap(),
                desired_generation: Generation::new(2),
                desired_status: None,
                requested_by: Some("test".into()),
                updated_by: None,
                resize_to_bytes: Some(4096),
                resize_operation_id: Some("op-resize-legacy-ok".into()),
                requested_unix_ms: 2_000,
            },
            None,
        )
        .await
        .unwrap());
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-resize-legacy").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.attached_vm_id.as_deref(), Some("vm-resize-legacy"));
    assert_eq!(state.attachment_operation_id, None);
    assert_eq!(
        state.attachment_id, None,
        "legacy pointer-only online resize must not invent a durable identity"
    );
    assert_eq!(
        crate::resolve_attached_storage_attachment_id(
            &pool,
            "vm-resize-legacy",
            "vol-resize-legacy"
        )
        .await
        .unwrap()
        .as_deref(),
        Some("vol-resize-legacy"),
        "legacy pointer-only rows keep the volume_id fallback"
    );
}

/// #1203: resolver reads fail closed when the owning online AttachVolume
/// correlation does not carry the exact `core-managed` authority, even for
/// pre-0120 NULL durable rows or corrupted stored durable identities.
#[tokio::test]
async fn attach_identity_resolution_rejects_non_core_attach_authority() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let cases = [
        (
            "legacy",
            "vm=vm-auth-resolve-legacy:attach-online=true;attachment_id=disk-auth-resolve;attach-authority=legacy:prev=",
        ),
        (
            "core-native",
            "vm=vm-auth-resolve-core-native:attach-online=true;attachment_id=disk-auth-resolve;attach-authority=core-native:prev=",
        ),
        (
            "unknown",
            "vm=vm-auth-resolve-unknown:attach-online=true;attachment_id=disk-auth-resolve;attach-authority=unknown:prev=",
        ),
        (
            "missing",
            "vm=vm-auth-resolve-missing:attach-online=true;attachment_id=disk-auth-resolve:prev=",
        ),
        (
            "empty",
            "vm=vm-auth-resolve-empty:attach-online=true;attachment_id=disk-auth-resolve;attach-authority=:prev=",
        ),
    ];
    for (label, correlation) in cases {
        let vm_id = format!("vm-auth-resolve-{label}");
        let volume_id = format!("vol-auth-resolve-{label}");
        let op_id = format!("op-auth-resolve-{label}");
        seed_identity_vm(&pool, &vm_id).await;
        seed_vds_volume(&pool, &volume_id, 1, Some("Attached")).await;
        seed_identity_operation(&pool, &op_id, "AttachVolume", &volume_id, 2, correlation).await;
        for identity in [None, Some("disk-auth-resolve")] {
            sqlx::query(
                "UPDATE volume_desired_state \
                 SET attached_vm_id = ?, attachment_operation_id = ?, attachment_id = ? \
                 WHERE volume_id = ?",
            )
            .bind(&vm_id)
            .bind(&op_id)
            .bind(identity)
            .bind(&volume_id)
            .execute(&pool)
            .await
            .unwrap();
            let single =
                crate::resolve_attached_storage_attachment_id(&pool, &vm_id, &volume_id).await;
            assert!(
                single.is_err(),
                "{label} authority with durable={identity:?} must fail closed, got {single:?}"
            );
            let many = crate::resolve_attached_storage_attachment_ids(&pool, &vm_id).await;
            assert!(
                many.is_err(),
                "multi-volume resolution must also fail closed for {label} authority, got {many:?}"
            );
        }
    }
}

/// #1203: durable attach and resize identity writes reject any online attach
/// correlation whose authority is not exactly `core-managed`.
#[tokio::test]
async fn attachment_and_resize_identity_writes_require_core_managed_authority() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_identity_vm(&pool, "vm-auth-write").await;
    let cases = [
        (
            "legacy",
            "vm=vm-auth-write:attach-online=true;attachment_id=disk-auth-write;attach-authority=legacy:prev=",
        ),
        (
            "core-native",
            "vm=vm-auth-write:attach-online=true;attachment_id=disk-auth-write;attach-authority=core-native:prev=",
        ),
        (
            "unknown",
            "vm=vm-auth-write:attach-online=true;attachment_id=disk-auth-write;attach-authority=unknown:prev=",
        ),
        (
            "missing",
            "vm=vm-auth-write:attach-online=true;attachment_id=disk-auth-write:prev=",
        ),
        (
            "empty",
            "vm=vm-auth-write:attach-online=true;attachment_id=disk-auth-write;attach-authority=:prev=",
        ),
    ];
    for (label, correlation) in cases {
        let volume_id = format!("vol-auth-write-{label}");
        let op_id = format!("op-auth-write-{label}");
        seed_vds_volume(&pool, &volume_id, 1, Some("Available")).await;
        seed_identity_operation(&pool, &op_id, "AttachVolume", &volume_id, 2, correlation).await;
        let input = VolumeAttachmentPatchInput {
            volume_id: ResourceId::new(volume_id.clone()).unwrap(),
            desired_generation: Generation::new(2),
            desired_status: Some("Attached".into()),
            requested_by: Some("test".into()),
            updated_by: None,
            attached_vm_id: Some(ResourceId::new("vm-auth-write").unwrap()),
            attachment_operation_id: Some(op_id.clone()),
            requested_unix_ms: 2_000,
        };
        let auto = repo.set_volume_attachment(&input, None).await;
        assert!(
            auto.is_err(),
            "auto attach write must reject {label} authority, got {auto:?}"
        );
        let explicit = repo
            .set_volume_attachment_with_identity(&input, "disk-auth-write", None)
            .await;
        assert!(
            explicit.is_err(),
            "explicit attach write must reject {label} authority, got {explicit:?}"
        );
        let state = repo
            .get_volume_attachment_state(&ResourceId::new(volume_id.clone()).unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            state.attached_vm_id, None,
            "refused {label} attach write must not persist the pointer"
        );
        assert_eq!(state.attachment_id, None);
        assert_eq!(state.attachment_operation_id, None);

        // Online resize validation also has to reject an owning attachment
        // operation whose correlation authority is not exact core-managed.
        let resize_volume_id = format!("vol-auth-resize-{label}");
        let resize_op_id = format!("op-auth-resize-{label}");
        seed_vds_volume(&pool, &resize_volume_id, 1, Some("Attached")).await;
        seed_identity_operation(
            &pool,
            &resize_op_id,
            "AttachVolume",
            &resize_volume_id,
            2,
            correlation,
        )
        .await;
        let resize_correlation =
            "size=4096;volume-resize-authority=core-managed;attached_vm_id=vm-auth-write;online=true;attachment_id=disk-auth-write";
        let resize_operation_id = format!("op-resize-auth-{label}");
        seed_identity_operation(
            &pool,
            &resize_operation_id,
            "ResizeVolume",
            &resize_volume_id,
            3,
            resize_correlation,
        )
        .await;
        sqlx::query(
            "UPDATE volume_desired_state \
             SET attached_vm_id = 'vm-auth-write', attachment_operation_id = ?, \
                 attachment_id = 'disk-auth-write' \
             WHERE volume_id = ?",
        )
        .bind(&resize_op_id)
        .bind(&resize_volume_id)
        .execute(&pool)
        .await
        .unwrap();
        let resize = repo
            .set_volume_resize(
                &VolumeResizePatchInput {
                    volume_id: ResourceId::new(resize_volume_id.clone()).unwrap(),
                    desired_generation: Generation::new(3),
                    desired_status: None,
                    requested_by: Some("test".into()),
                    updated_by: None,
                    resize_to_bytes: Some(4096),
                    resize_operation_id: Some(resize_operation_id),
                    requested_unix_ms: 3_000,
                },
                None,
            )
            .await;
        assert!(
            resize.is_err(),
            "online resize must reject {label} attach authority, got {resize:?}"
        );
        let resize_state = repo
            .get_volume_attachment_state(&ResourceId::new(resize_volume_id).unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            resize_state.attachment_id.as_deref(),
            Some("disk-auth-write"),
            "refused resize must leave the existing durable identity intact"
        );
    }
}

/// #1203: attachment operation markers are canonicalized on write, and an
/// untrimmed historical marker cannot be used to bypass the same-operation
/// replay guard and overwrite a persisted durable attachment identity.
#[tokio::test]
async fn attachment_operation_replay_guard_handles_untrimmed_markers() {
    let test_db = TestDb::new().await;
    let pool = test_db.pool.clone();
    let repo = DesiredStateRepository::new(pool.clone());
    seed_identity_vm(&pool, "vm-id-replay").await;
    seed_vds_volume(&pool, "vol-id-replay", 1, Some("Available")).await;
    seed_identity_operation(
        &pool,
        "op-id-replay",
        "AttachVolume",
        "vol-id-replay",
        2,
        "vm=vm-id-replay:attach-online=true;attachment_id=disk-replay-a;attach-authority=core-managed:prev=",
    )
    .await;

    let make_input = |generation: u64, marker: &str| VolumeAttachmentPatchInput {
        volume_id: ResourceId::new("vol-id-replay").unwrap(),
        desired_generation: Generation::new(generation),
        desired_status: Some("Attached".into()),
        requested_by: Some("test".into()),
        updated_by: None,
        attached_vm_id: Some(ResourceId::new("vm-id-replay").unwrap()),
        attachment_operation_id: Some(marker.to_string()),
        requested_unix_ms: (generation * 1_000) as i64,
    };

    repo.set_volume_attachment(&make_input(2, " op-id-replay "), None)
        .await
        .expect("an untrimmed operation marker is canonicalized on write");
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-id-replay").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        state.attachment_operation_id.as_deref(),
        Some("op-id-replay"),
        "the stored marker must be the canonical trimmed operation id"
    );
    assert_eq!(state.attachment_id.as_deref(), Some("disk-replay-a"));

    // Whitespace-only markers are not valid operation ids.
    assert!(
        repo.set_volume_attachment(&make_input(3, "   "), None)
            .await
            .is_err(),
        "a whitespace-only operation marker must be rejected"
    );

    // If the operation correlation drifts, a replay with either untrimmed or
    // canonical marker must not overwrite the already-persisted identity.
    sqlx::query("UPDATE operations SET correlation_id = ? WHERE operation_id = 'op-id-replay'")
        .bind("vm=vm-id-replay:attach-online=true;attachment_id=disk-replay-b;attach-authority=core-managed:prev=")
        .execute(&pool)
        .await
        .unwrap();
    for marker in [" op-id-replay ", "op-id-replay"] {
        let replay = repo
            .set_volume_attachment(&make_input(4, marker), None)
            .await;
        assert!(
            replay.is_err(),
            "replay with marker {marker:?} must not overwrite the persisted identity, got {replay:?}"
        );
    }
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-id-replay").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.attachment_id.as_deref(), Some("disk-replay-a"));
    assert_eq!(
        state.attachment_operation_id.as_deref(),
        Some("op-id-replay")
    );

    // Even a historical row written before canonicalization with an
    // untrimmed stored marker must still compare equal for replay guarding.
    sqlx::query(
        "UPDATE volume_desired_state SET attachment_operation_id = ' op-id-replay ' \
         WHERE volume_id = 'vol-id-replay'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let replay = repo
        .set_volume_attachment(&make_input(5, "op-id-replay"), None)
        .await;
    assert!(
        replay.is_err(),
        "canonical replay against an untrimmed stored marker must fail closed, got {replay:?}"
    );
    let state = repo
        .get_volume_attachment_state(&ResourceId::new("vol-id-replay").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.attachment_id.as_deref(), Some("disk-replay-a"));
}

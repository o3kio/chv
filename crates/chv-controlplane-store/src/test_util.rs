#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "test-only database setup helpers"
)]

use crate::{run_migrations, CredentialEncryption, StorePool};
use sqlx::SqlitePool;

/// Deterministic credential cipher for repository tests that must exercise
/// the encrypt path. Injected explicitly so tests never race on the
/// process-global `CHV_ENCRYPTION_KEY` / `CHV_ENCRYPTION_KEY_FILE`
/// environment variables.
pub fn test_credential_encryption() -> CredentialEncryption {
    CredentialEncryption::with_key("chv-controlplane-store-test-encryption-key")
}

/// Synthetic users referenced by BFF/control-plane integration-test JWTs.
///
/// Session validation performs a user-existence lookup on every request
/// (#660), so a test token with a fabricated `sub` needs a matching row.
/// Roles here are irrelevant to validation; the claims carry the role.
pub async fn seed_test_users(pool: &StorePool) {
    for (user_id, role) in [
        ("test-admin-id", "admin"),
        ("u-tester", "admin"),
        ("u-ops", "operator"),
        ("u-op", "operator"),
        ("u-viewer", "viewer"),
        ("u-op-import", "operator"),
        ("u-alice", "operator"),
        ("u-bob", "operator"),
        ("u-admin", "admin"),
        ("u-operator", "operator"),
    ] {
        sqlx::query(
            "INSERT OR IGNORE INTO users (user_id, username, password_hash, role) \
             VALUES (?, ?, 'x', ?)",
        )
        .bind(user_id)
        .bind(user_id)
        .bind(role)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("failed to seed test user {user_id}: {e}"));
    }
}

/// Seed a deterministic firmware artifact identity for BFF create tests.
///
/// Production v1 firmware creates reference the identity persisted by
/// control-plane bootstrap from the node's managed boot-artifact store.
/// Integration tests do not materialize a firmware file, so they seed an
/// equivalent content-addressed row for the host architecture.
pub async fn seed_test_firmware_artifact(pool: &StorePool) {
    let architecture = std::env::consts::ARCH;
    let digest = format!("sha256:{}", "a".repeat(64));
    sqlx::query(
        "INSERT OR REPLACE INTO boot_firmware_artifacts \
         (digest, size_bytes, media_type, architecture, created_at) \
         VALUES (?, 4194304, 'application/vnd.chv.boot.firmware', ?, \
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
    )
    .bind(&digest)
    .bind(architecture)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("failed to seed test firmware artifact: {e}"));
}

pub struct TestDb {
    pub pool: StorePool,
}

impl TestDb {
    pub async fn new() -> Self {
        let pool = SqlitePool::connect("sqlite::memory:")
            .await
            .expect("failed to create in-memory SQLite pool");
        run_migrations(&pool, None)
            .await
            .expect("failed to run migrations on test pool");
        seed_test_users(&pool).await;
        Self { pool }
    }
}

pub async fn create_test_pool() -> StorePool {
    let pool = SqlitePool::connect("sqlite::memory:")
        .await
        .expect("failed to create in-memory SQLite pool");
    run_migrations(&pool, None)
        .await
        .expect("failed to run migrations on test pool");
    seed_test_users(&pool).await;
    pool
}

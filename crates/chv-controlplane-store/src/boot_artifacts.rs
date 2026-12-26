//! Durable registration of node-configured firmware boot artifact identities.
//!
//! Bootstrap verifies and materializes the configured firmware file into the
//! node-local managed boot-artifact store, then records its content identity
//! here. New v1 VM desired state references that identity by digest; the
//! configured host path is never persisted as VM boot identity.

use crate::{StoreError, StorePool};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootFirmwareArtifact {
    pub digest: String,
    pub size_bytes: u64,
    pub media_type: String,
    pub architecture: String,
}

#[derive(Clone)]
pub struct BootFirmwareArtifactRepository {
    pool: StorePool,
}

impl BootFirmwareArtifactRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub async fn register(&self, artifact: &BootFirmwareArtifact) -> Result<(), StoreError> {
        sqlx::query(
            r#"
            INSERT INTO boot_firmware_artifacts
                (digest, size_bytes, media_type, architecture, created_at)
            VALUES (?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%SZ','now'))
            ON CONFLICT(digest) DO UPDATE SET
                size_bytes = excluded.size_bytes,
                media_type = excluded.media_type,
                architecture = excluded.architecture,
                created_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
            "#,
        )
        .bind(&artifact.digest)
        .bind(artifact.size_bytes as i64)
        .bind(&artifact.media_type)
        .bind(&artifact.architecture)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn latest_for_architecture(
        &self,
        architecture: &str,
    ) -> Result<Option<BootFirmwareArtifact>, StoreError> {
        let row = sqlx::query_as::<_, (String, i64, String, String)>(
            r#"
            SELECT digest, size_bytes, media_type, architecture
            FROM boot_firmware_artifacts
            WHERE architecture = ?
            ORDER BY created_at DESC, rowid DESC
            LIMIT 1
            "#,
        )
        .bind(architecture)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(
            |(digest, size_bytes, media_type, architecture)| BootFirmwareArtifact {
                digest,
                size_bytes: size_bytes.max(0) as u64,
                media_type,
                architecture,
            },
        ))
    }
}

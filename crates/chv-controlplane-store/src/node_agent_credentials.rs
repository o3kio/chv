//! Per-node control-plane -> agent credentials (#1054, ADR-029 §6).
//!
//! A credential is an opaque high-entropy secret issued once at enrollment
//! (and rotated with the node certificate lineage). Only its encrypted
//! ciphertext is persisted. Every operation is scoped to one node id and the
//! audience `chv:agent:<node_id>`; rotation and revocation never touch another
//! node's rows.

use crate::{CredentialEncryption, StoreError, StorePool};
use chv_common::{
    gen_node_agent_credential_id, gen_node_agent_credential_secret, node_agent_audience,
    NodeAgentCredential,
};
use std::path::Path;

/// Public metadata for one per-node credential row. The secret is deliberately
/// absent: it is only available once from an issuing response or via the
/// fail-closed decrypt used by the control plane's dispatch client.
#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct NodeAgentCredentialRow {
    pub credential_id: String,
    pub node_id: String,
    pub audience: String,
    pub epoch: i64,
    pub issued_at: String,
    pub issued_by: Option<String>,
    pub revoked_at: Option<String>,
    pub revoked_reason: Option<String>,
    pub revoked_by: Option<String>,
}

/// A credential whose secret is known and safe to return from the issuing
/// enrollment/rotation response (or to hand to the dispatch client after
/// decryption).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssuedNodeAgentCredential {
    pub credential: NodeAgentCredential,
    pub issued_at: String,
}

/// A credential prepared before consuming bootstrap tokens or minting
/// certificates: the secret is generated and encrypted up front, so an
/// encryption failure cannot leave a consumed token or an unrecorded identity.
#[derive(Clone)]
pub struct PreparedNodeAgentCredential {
    pub credential_id: String,
    pub secret: String,
    pub node_id: String,
    pub audience: String,
    pub secret_ciphertext: String,
}

impl std::fmt::Debug for PreparedNodeAgentCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedNodeAgentCredential")
            .field("credential_id", &self.credential_id)
            .field("secret", &"<redacted>")
            .field("node_id", &self.node_id)
            .field("audience", &self.audience)
            .finish()
    }
}

const SELECT_ACTIVE_SQL: &str = r#"
SELECT credential_id, node_id, audience, epoch, issued_at, issued_by,
       revoked_at, revoked_reason, revoked_by, secret_ciphertext
FROM node_agent_credentials
WHERE node_id = ? AND revoked_at IS NULL
ORDER BY epoch DESC
LIMIT 1
"#;

const SELECT_ACTIVE_METADATA_SQL: &str = r#"
SELECT credential_id, node_id, audience, epoch, issued_at, issued_by,
       revoked_at, revoked_reason, revoked_by
FROM node_agent_credentials
WHERE node_id = ? AND revoked_at IS NULL
ORDER BY epoch DESC
LIMIT 1
"#;

const SELECT_FOR_NODE_SQL: &str = r#"
SELECT credential_id, node_id, audience, epoch, issued_at, issued_by,
       revoked_at, revoked_reason, revoked_by
FROM node_agent_credentials
WHERE node_id = ?
ORDER BY epoch ASC
"#;

const MAX_EPOCH_SQL: &str = r#"
SELECT COALESCE(MAX(epoch), 0) FROM node_agent_credentials WHERE node_id = ?
"#;

const REVOKE_ACTIVE_SQL: &str = r#"
UPDATE node_agent_credentials
SET revoked_at = COALESCE($2, strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    revoked_reason = $3,
    revoked_by = $4
WHERE node_id = $1 AND revoked_at IS NULL
"#;

const INSERT_CREDENTIAL_SQL: &str = r#"
INSERT INTO node_agent_credentials (
    credential_id,
    node_id,
    secret_ciphertext,
    audience,
    epoch,
    issued_at,
    issued_by
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    COALESCE($6, strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    $7
)
RETURNING issued_at
"#;

const SELECT_ACTIVE_CREDENTIAL_IDS_SQL: &str = r#"
SELECT credential_id FROM node_agent_credentials
WHERE node_id = ? AND revoked_at IS NULL
ORDER BY epoch ASC
"#;

/// Revoke every active credential row for one node inside an existing
/// transaction. Returns the credential ids that were revoked, in epoch order.
///
/// Other nodes are never touched. Already-revoked rows are idempotently left
/// alone so the original reason/actor/timestamp stay authoritative.
pub(crate) async fn revoke_node_agent_credentials_on(
    conn: &mut sqlx::SqliteConnection,
    node_id: &str,
    reason: &str,
    revoked_by: Option<&str>,
    revoked_at: Option<&str>,
) -> Result<Vec<String>, StoreError> {
    let ids: Vec<String> = sqlx::query_scalar(SELECT_ACTIVE_CREDENTIAL_IDS_SQL)
        .bind(node_id)
        .fetch_all(&mut *conn)
        .await?;
    if ids.is_empty() {
        return Ok(ids);
    }
    sqlx::query(REVOKE_ACTIVE_SQL)
        .bind(node_id)
        .bind(revoked_at)
        .bind(reason)
        .bind(revoked_by)
        .execute(&mut *conn)
        .await?;
    Ok(ids)
}

/// Insert a prepared credential for `prepared.node_id`, revoking any previous
/// active credential for that node in the same transaction. The epoch is
/// monotonic per node even across revocations.
pub(crate) async fn issue_or_rotate_node_agent_credential_on(
    conn: &mut sqlx::SqliteConnection,
    prepared: &PreparedNodeAgentCredential,
    issued_by: Option<&str>,
) -> Result<IssuedNodeAgentCredential, StoreError> {
    let node_exists: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL LIMIT 1")
            .bind(&prepared.node_id)
            .fetch_optional(&mut *conn)
            .await?;
    if node_exists.is_none() {
        return Err(StoreError::NotFound {
            entity: "node",
            id: prepared.node_id.clone(),
        });
    }

    // Retire the previous active row(s) before inserting the new epoch. The
    // UPDATE happens inside the caller's transaction so rotation is atomic.
    sqlx::query(REVOKE_ACTIVE_SQL)
        .bind(&prepared.node_id)
        .bind(None::<&str>)
        .bind("rotated")
        .bind(issued_by)
        .execute(&mut *conn)
        .await?;

    let max_epoch: i64 = sqlx::query_scalar(MAX_EPOCH_SQL)
        .bind(&prepared.node_id)
        .fetch_one(&mut *conn)
        .await?;
    let epoch = max_epoch
        .checked_add(1)
        .ok_or_else(|| StoreError::InvalidConfiguration {
            reason: format!("node {} credential epoch overflowed", prepared.node_id),
        })?;

    let issued_at: String = sqlx::query_scalar(INSERT_CREDENTIAL_SQL)
        .bind(&prepared.credential_id)
        .bind(&prepared.node_id)
        .bind(&prepared.secret_ciphertext)
        .bind(&prepared.audience)
        .bind(epoch)
        .bind(None::<&str>)
        .bind(issued_by)
        .fetch_one(&mut *conn)
        .await?;

    Ok(IssuedNodeAgentCredential {
        credential: NodeAgentCredential {
            credential_id: prepared.credential_id.clone(),
            secret: prepared.secret.clone(),
            node_id: prepared.node_id.clone(),
            audience: prepared.audience.clone(),
            epoch: epoch as u64,
        },
        issued_at,
    })
}

#[derive(Clone)]
pub struct NodeAgentCredentialRepository {
    pool: StorePool,
    crypto: CredentialEncryption,
}

impl NodeAgentCredentialRepository {
    pub fn new(pool: StorePool) -> Self {
        Self {
            pool,
            crypto: CredentialEncryption::new(),
        }
    }

    pub fn new_with_key(pool: StorePool, key: &str) -> Self {
        Self {
            pool,
            crypto: CredentialEncryption::from_key(key),
        }
    }

    pub fn new_with_key_file(pool: StorePool, path: &Path) -> Self {
        Self {
            pool,
            crypto: CredentialEncryption::from_key_file(path),
        }
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn with_crypto(pool: StorePool, crypto: CredentialEncryption) -> Self {
        Self { pool, crypto }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Whether a usable credential-encryption key is configured. Read-only
    /// capability probe; never logs or returns key material.
    pub fn encryption_available(&self) -> bool {
        self.crypto.key_source() != crate::CredentialKeySource::NotConfigured
    }

    /// Validate and encrypt a fresh credential without writing anything.
    /// Callers run this before consuming a bootstrap token or minting
    /// certificates so an unavailable key fails closed with no side effects.
    pub fn prepare(&self, node_id: &str) -> Result<PreparedNodeAgentCredential, StoreError> {
        let node_id = node_id.trim();
        if node_id.is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "node_id must not be empty".into(),
            });
        }
        let credential_id = gen_node_agent_credential_id();
        let secret = gen_node_agent_credential_secret();
        let audience = node_agent_audience(node_id);
        let secret_ciphertext =
            self.crypto
                .encrypt(&secret)
                .map_err(|err| StoreError::InvalidConfiguration {
                    reason: format!(
                        "cannot store per-node agent credential for node {node_id}: credential \
                     encryption is unavailable (fail-closed): {err}"
                    ),
                })?;
        Ok(PreparedNodeAgentCredential {
            credential_id,
            secret,
            node_id: node_id.to_string(),
            audience,
            secret_ciphertext,
        })
    }

    /// Issue a prepared credential, rotating out any active one for the node in
    /// the same transaction.
    pub async fn issue_prepared(
        &self,
        prepared: &PreparedNodeAgentCredential,
        issued_by: Option<&str>,
    ) -> Result<IssuedNodeAgentCredential, StoreError> {
        let mut tx = self.pool.begin().await?;
        let issued = issue_or_rotate_node_agent_credential_on(&mut tx, prepared, issued_by).await?;
        tx.commit().await?;
        Ok(issued)
    }

    /// Prepare and issue a fresh credential for one node.
    pub async fn issue_or_rotate(
        &self,
        node_id: &str,
        issued_by: Option<&str>,
    ) -> Result<IssuedNodeAgentCredential, StoreError> {
        let prepared = self.prepare(node_id)?;
        self.issue_prepared(&prepared, issued_by).await
    }

    /// Return the active credential for `node_id`, decrypting its secret.
    ///
    /// Fail-closed: a missing encryption key, wrong key, tampered ciphertext,
    /// or an audience that does not match the node id returns
    /// [`StoreError::InvalidConfiguration`] rather than silently falling back.
    /// `Ok(None)` means the node has no active per-node credential (for example
    /// a pre-#1054 single-host enrollment).
    pub async fn get_active(
        &self,
        node_id: &str,
    ) -> Result<Option<IssuedNodeAgentCredential>, StoreError> {
        let row = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                i64,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                String,
            ),
        >(SELECT_ACTIVE_SQL)
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((
            credential_id,
            row_node_id,
            audience,
            epoch,
            issued_at,
            _issued_by,
            _revoked_at,
            _revoked_reason,
            _revoked_by,
            secret_ciphertext,
        )) = row
        else {
            return Ok(None);
        };

        let expected_audience = node_agent_audience(&row_node_id);
        if row_node_id != node_id || audience != expected_audience {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "active node agent credential {credential_id} is bound to node \
                     {row_node_id:?} / audience {audience:?}, not node {node_id:?} / audience \
                     {expected_audience:?}; refusing to use it"
                ),
            });
        }
        if epoch <= 0 {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "active node agent credential {credential_id} has invalid epoch {epoch}"
                ),
            });
        }
        let secret = self.crypto.decrypt(&secret_ciphertext).map_err(|err| {
            StoreError::InvalidConfiguration {
                reason: format!(
                    "cannot decrypt node agent credential {credential_id} for node {node_id} \
                     (fail-closed): {err}"
                ),
            }
        })?;
        if secret.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "node agent credential {credential_id} for node {node_id} decrypted to an \
                     empty secret; refusing to use it"
                ),
            });
        }

        Ok(Some(IssuedNodeAgentCredential {
            credential: NodeAgentCredential {
                credential_id,
                secret,
                node_id: row_node_id,
                audience,
                epoch: epoch as u64,
            },
            issued_at,
        }))
    }

    /// Non-secret metadata for the active credential of `node_id`, if any.
    ///
    /// This never reads or decrypts `secret_ciphertext` and is safe for
    /// server-derived audit evidence. It returns `Ok(None)` for a node with no
    /// active credential (including one whose credential was revoked).
    pub async fn get_active_metadata(
        &self,
        node_id: &str,
    ) -> Result<Option<NodeAgentCredentialRow>, StoreError> {
        let row = sqlx::query_as::<_, NodeAgentCredentialRow>(SELECT_ACTIVE_METADATA_SQL)
            .bind(node_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Revoke every active credential for one node (rotation/compromise path).
    /// Returns the revoked ids in epoch order. Other nodes are unaffected.
    pub async fn revoke_node_credentials(
        &self,
        node_id: &str,
        reason: &str,
        revoked_by: Option<&str>,
    ) -> Result<Vec<String>, StoreError> {
        if node_id.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "node_id must not be empty".into(),
            });
        }
        if reason.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "revocation reason must not be empty".into(),
            });
        }
        let mut tx = self.pool.begin().await?;
        let revoked =
            revoke_node_agent_credentials_on(&mut tx, node_id, reason, revoked_by, None).await?;
        tx.commit().await?;
        Ok(revoked)
    }

    /// Whether any credential row (active or revoked) was ever issued to
    /// `node_id`. Used to distinguish a pre-#1054 node with no credential
    /// (single-host legacy compatibility) from a node whose credential was
    /// revoked (must fail closed, never fall back to the shared token).
    pub async fn has_any_for_node(&self, node_id: &str) -> Result<bool, StoreError> {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM node_agent_credentials WHERE node_id = ?")
                .bind(node_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(count > 0)
    }

    /// Every credential row ever issued to one node, oldest first (secrets
    /// omitted). Used for operator/audit evidence and tests.
    pub async fn list_for_node(
        &self,
        node_id: &str,
    ) -> Result<Vec<NodeAgentCredentialRow>, StoreError> {
        let rows = sqlx::query_as::<_, NodeAgentCredentialRow>(SELECT_FOR_NODE_SQL)
            .bind(node_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{test_credential_encryption, TestDb};
    use crate::{NodeRepository, NodeUpsertInput};
    use chv_controlplane_types::domain::NodeId;

    async fn upsert_node(
        pool: &StorePool,
        node_id: &str,
        client: Option<&str>,
        server: Option<&str>,
    ) {
        NodeRepository::new(pool.clone())
            .upsert_node(&NodeUpsertInput {
                node_id: NodeId::new(node_id.to_string()).unwrap(),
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
            })
            .await
            .unwrap();
    }

    fn keyed_repo(db: &TestDb) -> NodeAgentCredentialRepository {
        NodeAgentCredentialRepository::with_crypto(db.pool.clone(), test_credential_encryption())
    }

    #[tokio::test]
    async fn credential_is_issued_encrypted_and_retrieved_by_node() {
        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), Some("aaaa0002")).await;
        let repo = keyed_repo(&db);

        let issued = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .expect("issue credential");
        assert_eq!(issued.credential.node_id, "node-a");
        assert_eq!(issued.credential.audience, "chv:agent:node-a");
        assert_eq!(issued.credential.epoch, 1);
        assert!(issued.credential.credential_id.starts_with("chv-cred-"));
        assert_eq!(issued.credential.secret.len(), 64);
        assert!(issued
            .credential
            .secret
            .bytes()
            .all(|b| b.is_ascii_hexdigit()));

        let ciphertext: String = sqlx::query_scalar(
            "SELECT secret_ciphertext FROM node_agent_credentials WHERE node_id = 'node-a'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(
            ciphertext.starts_with("enc:"),
            "secret must be encrypted at rest"
        );
        assert!(
            !ciphertext.contains(&issued.credential.secret),
            "plaintext secret must never be persisted"
        );

        let active = repo
            .get_active("node-a")
            .await
            .unwrap()
            .expect("active credential");
        assert_eq!(active.credential, issued.credential);

        let rows = repo.list_for_node("node-a").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].credential_id, issued.credential.credential_id);
        assert!(rows[0].revoked_at.is_none());
        let debug = format!("{:?}", issued.credential);
        assert!(!debug.contains(&issued.credential.secret));
    }

    #[tokio::test]
    async fn rotation_revokes_previous_and_isolates_other_nodes() {
        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), None).await;
        upsert_node(&db.pool, "node-b", Some("bbbb0001"), None).await;
        let repo = keyed_repo(&db);
        let a1 = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();
        let b1 = repo
            .issue_or_rotate("node-b", Some("enrollment"))
            .await
            .unwrap();

        let a2 = repo
            .issue_or_rotate("node-a", Some("rotation"))
            .await
            .unwrap();
        assert_eq!(a2.credential.epoch, 2);
        assert_ne!(a2.credential.credential_id, a1.credential.credential_id);
        assert_ne!(a2.credential.secret, a1.credential.secret);

        let a_rows = repo.list_for_node("node-a").await.unwrap();
        assert_eq!(a_rows.len(), 2);
        assert_eq!(a_rows[0].credential_id, a1.credential.credential_id);
        assert!(a_rows[0].revoked_at.is_some());
        assert_eq!(a_rows[0].revoked_reason.as_deref(), Some("rotated"));
        assert!(a_rows[1].revoked_at.is_none());
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            a2.credential
        );

        // Node B's active credential is untouched by node A's rotation.
        let b_rows = repo.list_for_node("node-b").await.unwrap();
        assert_eq!(b_rows.len(), 1);
        assert!(b_rows[0].revoked_at.is_none());
        assert_eq!(
            repo.get_active("node-b").await.unwrap().unwrap().credential,
            b1.credential
        );
    }

    #[tokio::test]
    async fn revocation_is_isolated_and_fails_closed_without_active_credential() {
        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), None).await;
        upsert_node(&db.pool, "node-b", Some("bbbb0001"), None).await;
        let repo = keyed_repo(&db);
        let a = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();
        let b = repo
            .issue_or_rotate("node-b", Some("enrollment"))
            .await
            .unwrap();

        let revoked = repo
            .revoke_node_credentials("node-a", "compromise", Some("admin"))
            .await
            .unwrap();
        assert_eq!(revoked, vec![a.credential.credential_id.clone()]);
        assert!(repo.get_active("node-a").await.unwrap().is_none());
        assert!(
            repo.has_any_for_node("node-a").await.unwrap(),
            "revoked node must not be mistaken for a pre-credential legacy node"
        );
        let rows = repo.list_for_node("node-a").await.unwrap();
        assert_eq!(rows[0].revoked_reason.as_deref(), Some("compromise"));
        assert_eq!(rows[0].revoked_by.as_deref(), Some("admin"));

        assert!(repo.has_any_for_node("node-b").await.unwrap());
        assert_eq!(
            repo.get_active("node-b").await.unwrap().unwrap().credential,
            b.credential
        );

        // Idempotent: a second revocation touches nothing and returns no ids.
        assert!(repo
            .revoke_node_credentials("node-a", "again", None)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn encryption_and_record_validation_fail_closed() {
        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), None).await;

        // No key: prepare fails before writing anything.
        let no_key = NodeAgentCredentialRepository::with_crypto(
            db.pool.clone(),
            crate::CredentialEncryption::without_key(),
        );
        assert!(no_key.prepare("node-a").is_err());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM node_agent_credentials")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);

        let repo = keyed_repo(&db);
        let issued = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();

        // Wrong key fails closed.
        let wrong = NodeAgentCredentialRepository::with_crypto(
            db.pool.clone(),
            CredentialEncryption::from_key("another-wrong-key"),
        );
        assert!(wrong.get_active("node-a").await.is_err());
        assert!(no_key.get_active("node-a").await.is_err());

        // Wrong audience is refused even if the ciphertext would decrypt.
        sqlx::query("UPDATE node_agent_credentials SET audience = 'chv:agent:node-b' WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(repo.get_active("node-a").await.is_err());
        sqlx::query("UPDATE node_agent_credentials SET audience = 'chv:agent:node-a' WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();

        // Non-positive epoch is refused.
        sqlx::query("UPDATE node_agent_credentials SET epoch = 0 WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(repo.get_active("node-a").await.is_err());
        sqlx::query("UPDATE node_agent_credentials SET epoch = 1 WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();

        // Tampered ciphertext fails closed.
        sqlx::query("UPDATE node_agent_credentials SET secret_ciphertext = 'enc:garbage' WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(repo.get_active("node-a").await.is_err());
        let _ = issued;
    }

    #[tokio::test]
    async fn upsert_and_rotation_issue_credentials_atomically_and_lost_cas_rolls_back() {
        let db = TestDb::new().await;
        let repo = keyed_repo(&db);
        let node_repo = NodeRepository::new(db.pool.clone());
        let node_id = NodeId::new("node-a".to_string()).unwrap();

        let prepared = repo.prepare("node-a").unwrap();
        let issued = node_repo
            .upsert_node_with_credential(
                &NodeUpsertInput {
                    node_id: node_id.clone(),
                    hostname: "host".into(),
                    display_name: "node-a".into(),
                    certificate_serial: Some("aaaa0001".into()),
                    server_certificate_serial: Some("aaaa0002".into()),
                    agent_version: None,
                    control_plane_version: None,
                    agent_transport: None,
                    agent_grpc_address: None,
                    agent_grpc_port: None,
                    agent_advertise_addr: None,
                    enrolled_unix_ms: 1_000,
                    last_seen_unix_ms: 1_000,
                },
                Some(&prepared),
            )
            .await
            .unwrap()
            .expect("issued credential on enrollment");
        assert_eq!(issued.credential.epoch, 1);
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            issued.credential
        );

        // Lost compare-and-swap: neither serials nor credential change.
        let prepared_rotation = repo.prepare("node-a").unwrap();
        let lost = node_repo
            .rotate_certificate_serials_with_proof_and_credential(
                &node_id,
                "wrong-current",
                "wrong-current",
                "aaaa0003",
                Some("aaaa0004"),
                Some(&prepared_rotation),
                None,
            )
            .await
            .unwrap();
        assert!(!lost.rotated);
        assert!(lost.node_credential.is_none());
        assert_eq!(repo.list_for_node("node-a").await.unwrap().len(), 1);
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            issued.credential
        );

        // Successful rotation issues a fresh credential in the same commit.
        let rotated = node_repo
            .rotate_certificate_serials_with_proof_and_credential(
                &node_id,
                "aaaa0001",
                "aaaa0001",
                "aaaa0003",
                Some("aaaa0004"),
                Some(&prepared_rotation),
                None,
            )
            .await
            .unwrap();
        assert!(rotated.rotated);
        let rotated_credential = rotated.node_credential.expect("rotated credential");
        assert_eq!(rotated_credential.credential.epoch, 2);
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            rotated_credential.credential
        );
        let rows = repo.list_for_node("node-a").await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].revoked_at.is_some());
        assert!(rows[1].revoked_at.is_none());
    }

    #[tokio::test]
    async fn whole_node_revocation_and_tombstone_revoke_credentials_in_the_same_transaction() {
        use crate::{CertificateRevocationRepository, NodeRemovalInput, OperationCreateInput};
        use chv_controlplane_types::domain::{
            Generation, OperationId, OperationStatus, ResourceId, ResourceKind,
        };

        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), Some("aaaa0002")).await;
        upsert_node(&db.pool, "node-b", Some("bbbb0001"), Some("bbbb0002")).await;
        let repo = keyed_repo(&db);
        let a = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();
        let b = repo
            .issue_or_rotate("node-b", Some("enrollment"))
            .await
            .unwrap();

        let revocations = CertificateRevocationRepository::new(db.pool.clone());
        let outcome = revocations
            .revoke_node_identities("node-a", "host compromise", Some("admin"), None, None)
            .await
            .unwrap();
        assert_eq!(
            outcome.revoked_credential_ids,
            vec![a.credential.credential_id.clone()]
        );
        assert!(repo.get_active("node-a").await.unwrap().is_none());
        assert_eq!(
            repo.get_active("node-b").await.unwrap().unwrap().credential,
            b.credential
        );

        // Explicit per-node credential revocation.
        let revoked = repo
            .revoke_node_credentials("node-b", "retired leaf", Some("admin"))
            .await
            .unwrap();
        assert_eq!(revoked, vec![b.credential.credential_id.clone()]);
        assert!(repo.get_active("node-b").await.unwrap().is_none());
        let node_repo = NodeRepository::new(db.pool.clone());

        // Tombstone revokes the node's credential lineage in its transaction.
        upsert_node(&db.pool, "node-c", Some("cccc0001"), Some("cccc0002")).await;
        let c = repo
            .issue_or_rotate("node-c", Some("enrollment"))
            .await
            .unwrap();
        let operations = crate::OperationRepository::new(db.pool.clone());
        operations
            .create_or_get(&OperationCreateInput {
                operation_id: OperationId::new("op-remove-c".to_string()).unwrap(),
                idempotency_key: "remove:node-c".into(),
                resource_kind: ResourceKind::Node,
                resource_id: Some(ResourceId::new("node-c".to_string()).unwrap()),
                operation_type: "RemoveNode".into(),
                status: OperationStatus::Pending,
                requested_by: Some("admin".into()),
                updated_by: Some("admin".into()),
                desired_generation: Some(Generation::new(1)),
                observed_generation: None,
                correlation_id: None,
                requested_unix_ms: 1_000,
            })
            .await
            .unwrap();
        let node_c = NodeId::new("node-c".to_string()).unwrap();
        node_repo
            .tombstone_node(
                &NodeRemovalInput {
                    node_id: node_c,
                    operation_id: "op-remove-c".into(),
                    reason: "decommission".into(),
                    removed_by: Some("admin".into()),
                    removed_unix_ms: 2_000,
                },
                None,
            )
            .await
            .unwrap();
        assert!(repo.get_active("node-c").await.unwrap().is_none());
        let rows = repo.list_for_node("node-c").await.unwrap();
        assert_eq!(rows[0].credential_id, c.credential.credential_id);
        assert_eq!(
            rows[0].revoked_reason.as_deref(),
            Some("node removed: decommission")
        );
    }

    #[tokio::test]
    async fn explicit_serial_revocation_retires_credential_only_for_current_identity() {
        use crate::{CertificateRevocationRepository, RevokeCertificateInput};
        use chv_controlplane_types::domain::NodeId;

        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), Some("aaaa0002")).await;
        let repo = keyed_repo(&db);
        let active = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();
        let revocations = CertificateRevocationRepository::new(db.pool.clone());
        let node_repo = NodeRepository::new(db.pool.clone());

        // Rotate the identity without rotating the credential so the old
        // serials become previous/non-current while the credential stays live.
        let node_id = NodeId::new("node-a".to_string()).unwrap();
        assert!(node_repo
            .rotate_certificate_serials(&node_id, "aaaa0001", "aaaa0003", Some("aaaa0004"), None,)
            .await
            .unwrap());

        // Previous client serial: denylisted, healthy credential untouched.
        let prior = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "aaaa0001",
                node_id: "node-a",
                reason: "old leaf",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        assert!(!prior.already_revoked);
        assert!(prior.revoked_credential_ids.is_empty());
        assert!(revocations.is_revoked("aaaa0001").await.unwrap());
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            active.credential,
            "a previous client serial must not retire the active credential"
        );

        // Previous server serial: same.
        let prior_server = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "aaaa0002",
                node_id: "node-a",
                reason: "old server leaf",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        assert!(prior_server.revoked_credential_ids.is_empty());
        assert!(repo.get_active("node-a").await.unwrap().is_some());

        // Nonexistent serial: denylisted, healthy credential untouched.
        let nonexistent = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "ffff9999",
                node_id: "node-a",
                reason: "typo'd stale leaf",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        assert!(nonexistent.revoked_credential_ids.is_empty());
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            active.credential
        );

        // Current client serial: denylist row and credential retirement commit
        // together.
        let current = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "aaaa0003",
                node_id: "node-a",
                reason: "current leaf compromise",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        assert!(!current.already_revoked);
        assert_eq!(
            current.revoked_credential_ids,
            vec![active.credential.credential_id.clone()]
        );
        assert!(revocations.is_revoked("aaaa0003").await.unwrap());
        assert!(repo.get_active("node-a").await.unwrap().is_none());

        // Idempotent retry of the same current serial keeps the first row and
        // retires nothing new.
        let retry = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "aaaa0003",
                node_id: "node-a",
                reason: "retry",
                revoked_by: Some("other-admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        assert!(retry.already_revoked);
        assert!(retry.revoked_credential_ids.is_empty());
        assert_eq!(retry.revocation.reason, "current leaf compromise");
    }

    #[tokio::test]
    async fn explicit_serial_current_server_serial_revokes_credential() {
        use crate::{CertificateRevocationRepository, RevokeCertificateInput};

        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), Some("aaaa0002")).await;
        let repo = keyed_repo(&db);
        let active = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();
        let revocations = CertificateRevocationRepository::new(db.pool.clone());

        let outcome = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "aaaa0002",
                node_id: "node-a",
                reason: "server leaf compromise",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        assert_eq!(
            outcome.revoked_credential_ids,
            vec![active.credential.credential_id]
        );
        assert!(revocations.is_revoked("aaaa0002").await.unwrap());
        assert!(repo.get_active("node-a").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn explicit_serial_conflict_and_store_failure_roll_back_atomically() {
        use crate::{CertificateRevocationRepository, RevokeCertificateInput};

        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), Some("aaaa0002")).await;
        upsert_node(&db.pool, "node-b", Some("bbbb0001"), Some("bbbb0002")).await;
        let repo = keyed_repo(&db);
        let active = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();
        let revocations = CertificateRevocationRepository::new(db.pool.clone());

        // A serial already attributed to another node conflicts and rolls back
        // before touching node-a's active credential.
        revocations
            .revoke(&RevokeCertificateInput {
                certificate_serial: "cccc0001",
                node_id: "node-b",
                reason: "other node",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await
            .unwrap();
        sqlx::query("UPDATE nodes SET certificate_serial = 'cccc0001' WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();
        let conflict = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "cccc0001",
                node_id: "node-a",
                reason: "misattributed",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await;
        assert!(matches!(conflict, Err(StoreError::Conflict { .. })));
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            active.credential
        );

        // Unknown node is NotFound and writes nothing.
        let missing = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "dddd0001",
                node_id: "node-missing",
                reason: "typo",
                revoked_by: None,
                revoked_at: None,
                expires_at: None,
            })
            .await;
        assert!(matches!(missing, Err(StoreError::NotFound { .. })));
        assert!(!revocations.is_revoked("dddd0001").await.unwrap());

        // Injected credential-update failure aborts the transaction so the
        // denylist row does not commit either.
        sqlx::query("UPDATE nodes SET certificate_serial = 'aaaa0009' WHERE node_id = 'node-a'")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER fail_credential_revoke BEFORE UPDATE ON node_agent_credentials \
             BEGIN SELECT RAISE(ABORT, 'injected credential revocation failure'); END",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let failed = revocations
            .revoke_node_certificate_serial(&RevokeCertificateInput {
                certificate_serial: "aaaa0009",
                node_id: "node-a",
                reason: "current leaf",
                revoked_by: Some("admin"),
                revoked_at: None,
                expires_at: None,
            })
            .await;
        assert!(failed.is_err(), "trigger must abort the transaction");
        assert!(
            !revocations.is_revoked("aaaa0009").await.unwrap(),
            "denylist insert must roll back with the credential failure"
        );
        assert_eq!(
            repo.get_active("node-a").await.unwrap().unwrap().credential,
            active.credential,
            "credential update must roll back with the transaction"
        );
    }

    #[tokio::test]
    async fn migration_0100_unique_index_rejects_a_second_active_row_for_the_same_node() {
        let db = TestDb::new().await;
        upsert_node(&db.pool, "node-a", Some("aaaa0001"), Some("aaaa0002")).await;
        let repo = keyed_repo(&db);
        let first = repo
            .issue_or_rotate("node-a", Some("enrollment"))
            .await
            .unwrap();

        // A second active row for the same node must be rejected by the
        // partial unique index even when the epoch differs.
        let prepared = repo.prepare("node-a").unwrap();
        let duplicate = sqlx::query(
            "INSERT INTO node_agent_credentials \
             (credential_id, node_id, secret_ciphertext, audience, epoch, issued_by) \
             VALUES (?1, 'node-a', ?2, ?3, 99, 'test')",
        )
        .bind(&prepared.credential_id)
        .bind(&prepared.secret_ciphertext)
        .bind(&prepared.audience)
        .execute(&db.pool)
        .await;
        assert!(
            duplicate.is_err(),
            "unique active-node index must reject a second active credential row"
        );

        // Revoking the first active row allows a new active row to be inserted.
        sqlx::query(
            "UPDATE node_agent_credentials SET revoked_at = '2026-01-01T00:00:00Z' \
             WHERE credential_id = ?1",
        )
        .bind(&first.credential.credential_id)
        .execute(&db.pool)
        .await
        .unwrap();
        let replacement = repo
            .issue_or_rotate("node-a", Some("rotation"))
            .await
            .unwrap();
        assert_eq!(replacement.credential.epoch, 2);
        assert!(repo.get_active("node-a").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn migration_0100_applies_to_a_pre_credential_database_and_preserves_legacy_nodes() {
        use crate::ControlPlaneStoreConfig;
        use std::str::FromStr;

        const PRE_CREDENTIAL_CEILING: u64 = 99;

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
            if version > PRE_CREDENTIAL_CEILING {
                continue;
            }
            std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
                .expect("copy migration");
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}", dir.path().join("legacy.db").display());
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
            .expect("sqlite options")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_with(options)
            .await
            .expect("pool");
        let old_config = ControlPlaneStoreConfig {
            database_url: url,
            migrations_dir: staging.path().to_path_buf(),
            max_connections: 4,
            acquire_timeout_secs: 5,
        };
        crate::migrator(Some(&old_config))
            .await
            .expect("build pre-0100 migrator")
            .run(&pool)
            .await
            .expect("apply migrations through 0099");
        let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(applied, PRE_CREDENTIAL_CEILING as i64);

        sqlx::query(
            "INSERT INTO nodes (node_id, hostname, display_name, certificate_serial, agent_ws_address)              VALUES ('legacy-node', 'host', 'legacy-node', '0a3f7b2c', 'ws://legacy-node:8080')",
        )
        .execute(&pool)
        .await
        .expect("insert pre-credential legacy node");

        crate::run_migrations(&pool, None)
            .await
            .expect("apply migrations through 0100");
        let latest: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(latest >= 100);

        // The pre-existing node row survives and has no credential history,
        // which is the single-host legacy compatibility shape.
        let repo = NodeAgentCredentialRepository::with_crypto(
            pool.clone(),
            crate::test_util::test_credential_encryption(),
        );
        assert!(repo.get_active("legacy-node").await.unwrap().is_none());
        assert!(!repo.has_any_for_node("legacy-node").await.unwrap());

        let issued = repo
            .issue_or_rotate("legacy-node", Some("enrollment"))
            .await
            .expect("post-migration node can receive a credential");
        assert_eq!(issued.credential.node_id, "legacy-node");
        assert_eq!(issued.credential.epoch, 1);
    }
}

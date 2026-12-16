use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::node_agent_credentials::revoke_node_agent_credentials_on;
use crate::{StoreError, StorePool};
use std::collections::HashSet;

/// Canonical CHV node-certificate serial length: eight lowercase hex
/// characters, as produced by `chv_common::gen_short_id`.
pub const CHV_CERTIFICATE_SERIAL_HEX_LEN: usize = 8;

/// Normalize operator-supplied certificate serial input.
///
/// CHV node certificates store `chv_common::gen_short_id()` as the DER
/// INTEGER's ASCII bytes, so the canonical value is **exactly eight lowercase
/// hex characters** (for example `0a3f7b2c`). Uppercase input is normalized;
/// anything else (including the 16-hex `openssl x509 -serial` rendering or a
/// pasted node id) is rejected so an operator cannot silently create a
/// denylist row for a serial that does not exist.
pub fn normalize_chv_certificate_serial(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != CHV_CERTIFICATE_SERIAL_HEX_LEN
        || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// One revoked node certificate serial.
///
/// The row is a durable denylist entry: as long as it exists, the matching
/// mTLS leaf certificate must not authenticate any control-plane RPC. Rows
/// are first-writer-wins so a repeated revocation is idempotent.
#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct NodeCertificateRevocation {
    pub certificate_serial: String,
    pub node_id: String,
    pub reason: String,
    pub revoked_at: String,
    pub revoked_by: Option<String>,
    /// The revoked certificate's own not-after time, if known. Bookkeeping for
    /// pruning only: an expired row still denies the serial.
    pub expires_at: Option<String>,
}

/// Input for [`CertificateRevocationRepository::revoke`].
#[derive(Debug, Clone)]
pub struct RevokeCertificateInput<'a> {
    pub certificate_serial: &'a str,
    pub node_id: &'a str,
    pub reason: &'a str,
    pub revoked_by: Option<&'a str>,
    /// RFC 3339/ISO-8601 text; `None` lets the store stamp "now".
    pub revoked_at: Option<&'a str>,
    pub expires_at: Option<&'a str>,
}

/// Result of a revocation request: the authoritative row plus whether this
/// call inserted it (`false` means an identical revocation already existed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeCertificateOutcome {
    pub revocation: NodeCertificateRevocation,
    pub already_revoked: bool,
    /// Per-node agent credential ids retired in the same transaction (#1054).
    /// Empty for a stale/previous/nonexistent explicit serial, or when the
    /// node had no active credential.
    pub revoked_credential_ids: Vec<String>,
}

/// Current certificate serials read inside the explicit-revocation
/// transaction.
const SELECT_LIVE_NODE_SERIALS_SQL: &str = r#"
SELECT certificate_serial, server_certificate_serial
FROM nodes
WHERE node_id = ? AND removed_at IS NULL
"#;

/// Result of revoking both node identities in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedNodeIdentities {
    pub node_id: String,
    /// Every serial this request targeted, deduplicated, in current then
    /// predecessor then issuance-history order. This includes serials already
    /// denied, so a retry still reports the full containment set.
    pub targeted_serials: Vec<String>,
    /// Serials inserted by this call, in the same order as `targeted_serials`.
    pub newly_revoked: Vec<String>,
    /// Serials already present in the denylist before this call.
    pub already_revoked: Vec<String>,
    /// Per-node agent credential ids revoked in the same transaction (#1054).
    pub revoked_credential_ids: Vec<String>,
}

const INSERT_REVOCATION_SQL: &str = r#"
INSERT INTO node_certificate_revocations (
    certificate_serial,
    node_id,
    reason,
    revoked_at,
    revoked_by,
    expires_at
)
VALUES (
    $1,
    $2,
    $3,
    COALESCE($4, strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    $5,
    $6
)
ON CONFLICT (certificate_serial) DO NOTHING
"#;

const SELECT_REVOCATION_SQL: &str = r#"
SELECT
    certificate_serial,
    node_id,
    reason,
    revoked_at,
    revoked_by,
    expires_at
FROM node_certificate_revocations
"#;

/// Both current identities plus the bounded previous-serial fallback, in
/// node-client/node-server order. A previous serial is accepted as rotation
/// proof, so containment must denylist it too; otherwise a stolen predecessor
/// could still rotate to a fresh, unrevoked identity.
///
/// Tombstoned rows are included on purpose: remediation for a node removed
/// before every serial was revoked must still be able to deny the whole
/// lineage. An unknown node id still yields no row and maps to `NotFound`.
const SELECT_NODE_CERTIFICATE_SERIALS_SQL: &str = r#"
SELECT certificate_serial, server_certificate_serial,
       previous_certificate_serial, previous_server_certificate_serial
FROM nodes
WHERE node_id = ?
"#;

/// Every serial ever issued to the node, oldest first. The issuance history is
/// the authoritative containment set: a repeatedly rotated node holds older,
/// unexpired certificates whose serials are no longer current or predecessor.
const SELECT_ISSUED_CERTIFICATE_SERIALS_SQL: &str = r#"
SELECT serial
FROM node_certificate_issued_serials
WHERE node_id = ?
ORDER BY issued_at, rowid
"#;

#[derive(Clone)]
pub struct CertificateRevocationRepository {
    pool: StorePool,
}

impl CertificateRevocationRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Revoke `certificate_serial`, idempotently.
    ///
    /// The first successful insert is authoritative: a subsequent call with
    /// the same serial returns the existing row with `already_revoked = true`
    /// and never rewrites the reason, actor or timestamp. This lets operators
    /// and retrying automation re-run the command safely while preserving the
    /// audit trail of the original decision.
    ///
    /// Returns [`StoreError::Conflict`] when the serial is already revoked for
    /// a *different* node — almost always an operator typo, and recording it
    /// would attribute one node's compromise to another.
    pub async fn revoke(
        &self,
        input: &RevokeCertificateInput<'_>,
    ) -> Result<RevokeCertificateOutcome, StoreError> {
        self.revoke_with_audit(input, None).await
    }

    /// Revoke `certificate_serial` and enqueue the request's audit
    /// evidence in the same transaction. The idempotent already-revoked
    /// path still commits the request's own outbox row (each request has
    /// its own server-minted outbox id), while preserving the original
    /// revocation row's reason/actor/timestamp.
    pub async fn revoke_with_audit(
        &self,
        input: &RevokeCertificateInput<'_>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<RevokeCertificateOutcome, StoreError> {
        if input.certificate_serial.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "certificate serial must not be empty".into(),
            });
        }
        if input.node_id.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "node_id must not be empty".into(),
            });
        }
        if input.reason.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "revocation reason must not be empty".into(),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let result = sqlx::query(INSERT_REVOCATION_SQL)
            .bind(input.certificate_serial)
            .bind(input.node_id)
            .bind(input.reason)
            .bind(input.revoked_at)
            .bind(input.revoked_by)
            .bind(input.expires_at)
            .execute(&mut *tx)
            .await?;

        let already_revoked = result.rows_affected() == 0;
        let sql = format!("{SELECT_REVOCATION_SQL} WHERE certificate_serial = ?");
        let revocation = sqlx::query_as::<_, NodeCertificateRevocation>(sqlx::AssertSqlSafe(sql))
            .bind(input.certificate_serial)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| StoreError::Conflict {
                entity: "node_certificate_revocation",
                id: input.certificate_serial.to_string(),
                reason: "revocation row vanished between insert and read".into(),
            })?;

        if revocation.node_id != input.node_id {
            tx.rollback().await?;
            return Err(StoreError::Conflict {
                entity: "node_certificate_revocation",
                id: input.certificate_serial.to_string(),
                reason: "certificate serial is already revoked for a different node".into(),
            });
        }

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;

        Ok(RevokeCertificateOutcome {
            revocation,
            already_revoked,
            revoked_credential_ids: Vec::new(),
        })
    }

    /// Atomically revoke one explicit certificate serial for a live node
    /// (#1054).
    ///
    /// The denylist insert and any active per-node agent credential
    /// retirement happen in one store transaction:
    ///
    /// - A serial equal to the node's current client or current server serial
    ///   retires the active credential in the same transaction as the denylist
    ///   row, so a compromise cannot leave the old credential usable if either
    ///   write fails.
    /// - A stale/previous/nonexistent serial only inserts the denylist row;
    ///   it never kills the healthy active credential (which is bound to the
    ///   node's current identity, not to one retired leaf).
    /// - A serial already revoked for a different node is
    ///   [`StoreError::Conflict`] and rolls back everything.
    /// - An unknown or tombstoned node is [`StoreError::NotFound`] and
    ///   commits nothing.
    ///
    /// Idempotent: repeating the same revocation keeps the first
    /// authoritative row and, if the serial is still the current identity and
    /// an active credential somehow remains, retires it.
    pub async fn revoke_node_certificate_serial(
        &self,
        input: &RevokeCertificateInput<'_>,
    ) -> Result<RevokeCertificateOutcome, StoreError> {
        self.revoke_node_certificate_serial_with_audit(input, None)
            .await
    }

    /// Atomically revoke one explicit certificate serial for a live node and
    /// enqueue the request's audit evidence in the same transaction (#1054,
    /// #1056).
    ///
    /// The denylist insert, any active per-node agent credential retirement,
    /// and the outbox row commit together or not at all. The idempotent
    /// already-revoked path still commits this request's own outbox row, while
    /// preserving the original revocation row's reason/actor/timestamp.
    pub async fn revoke_node_certificate_serial_with_audit(
        &self,
        input: &RevokeCertificateInput<'_>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<RevokeCertificateOutcome, StoreError> {
        if input.certificate_serial.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "certificate serial must not be empty".into(),
            });
        }
        if input.node_id.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "node_id must not be empty".into(),
            });
        }
        if input.reason.trim().is_empty() {
            return Err(StoreError::InvalidConfiguration {
                reason: "revocation reason must not be empty".into(),
            });
        }

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let serials: Option<(Option<String>, Option<String>)> =
            sqlx::query_as(SELECT_LIVE_NODE_SERIALS_SQL)
                .bind(input.node_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((client_serial, server_serial)) = serials else {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: input.node_id.to_string(),
            });
        };

        let inserted = sqlx::query(INSERT_REVOCATION_SQL)
            .bind(input.certificate_serial)
            .bind(input.node_id)
            .bind(input.reason)
            .bind(input.revoked_at)
            .bind(input.revoked_by)
            .bind(input.expires_at)
            .execute(&mut *tx)
            .await?;
        let already_revoked = inserted.rows_affected() == 0;

        let revocation = sqlx::query_as::<_, NodeCertificateRevocation>(sqlx::AssertSqlSafe(
            format!("{SELECT_REVOCATION_SQL} WHERE certificate_serial = ?"),
        ))
        .bind(input.certificate_serial)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| StoreError::Conflict {
            entity: "node_certificate_revocation",
            id: input.certificate_serial.to_string(),
            reason: "revocation row vanished between insert and read".into(),
        })?;
        if revocation.node_id != input.node_id {
            tx.rollback().await?;
            return Err(StoreError::Conflict {
                entity: "node_certificate_revocation",
                id: input.certificate_serial.to_string(),
                reason: "certificate serial is already revoked for a different node".into(),
            });
        }

        let target = input.certificate_serial.trim();
        let is_current_identity = client_serial
            .as_deref()
            .map(str::trim)
            .filter(|serial| !serial.is_empty())
            .is_some_and(|serial| serial == target)
            || server_serial
                .as_deref()
                .map(str::trim)
                .filter(|serial| !serial.is_empty())
                .is_some_and(|serial| serial == target);
        let revoked_credential_ids = if is_current_identity {
            revoke_node_agent_credentials_on(
                &mut tx,
                input.node_id,
                input.reason,
                input.revoked_by,
                input.revoked_at,
            )
            .await?
        } else {
            Vec::new()
        };
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;

        Ok(RevokeCertificateOutcome {
            revocation,
            already_revoked,
            revoked_credential_ids,
        })
    }

    /// Revoke every certificate identity the node has ever been issued.
    ///
    /// Reads both current serials, both bounded predecessor serials, and the
    /// complete issuance history inside one transaction, deduplicates them, and
    /// inserts each into `node_certificate_revocations` with
    /// `ON CONFLICT DO NOTHING`. This is the default compromise containment: a
    /// node that rotated repeatedly has older, unexpired leaves that are
    /// neither current nor predecessor, and those must stop authenticating too.
    /// A NULL node-server serial (pre-E01.3a-2 row) is skipped, not an error.
    ///
    /// Tombstoned nodes are accepted so an operator can remediate a removal
    /// that predates whole-lineage revocation; the tombstone does not delete
    /// the recorded serials or issuance history. An unknown node id is
    /// [`StoreError::NotFound`] and commits nothing. Explicit-serial
    /// revocation uses [`Self::revoke_node_certificate_serial`] and keeps
    /// single-serial denylist semantics; only a current-identity serial also
    /// retires the active per-node credential in the same transaction.
    ///
    /// `expires_at` is optional pruning metadata copied onto each inserted row;
    /// it never weakens the denial.
    ///
    /// Idempotent: a second call inserts nothing and reports every serial as
    /// already revoked.
    pub async fn revoke_node_identities(
        &self,
        node_id: &str,
        reason: &str,
        revoked_by: Option<&str>,
        revoked_at: Option<&str>,
        expires_at: Option<&str>,
    ) -> Result<RevokedNodeIdentities, StoreError> {
        self.revoke_node_identities_with_audit(
            node_id, reason, revoked_by, revoked_at, expires_at, None,
        )
        .await
    }

    /// Revoke every certificate identity the node has ever been issued and
    /// enqueue the request's audit evidence in the same transaction.
    pub async fn revoke_node_identities_with_audit(
        &self,
        node_id: &str,
        reason: &str,
        revoked_by: Option<&str>,
        revoked_at: Option<&str>,
        expires_at: Option<&str>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<RevokedNodeIdentities, StoreError> {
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

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let serials = sqlx::query_as::<
            _,
            (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(SELECT_NODE_CERTIFICATE_SERIALS_SQL)
        .bind(node_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((client_serial, server_serial, previous_client, previous_server)) = serials else {
            tx.rollback().await?;
            return Err(StoreError::NotFound {
                entity: "node",
                id: node_id.to_string(),
            });
        };

        let history: Vec<String> = sqlx::query_scalar(SELECT_ISSUED_CERTIFICATE_SERIALS_SQL)
            .bind(node_id)
            .fetch_all(&mut *tx)
            .await?;

        // Current and predecessor serials first (operator-facing order), then
        // the issuance history. `seen` also deduplicates a serial that is both
        // current and historical, or appears in both identity kinds.
        let mut seen = HashSet::new();
        let mut targeted_serials = Vec::new();
        for serial in [
            client_serial,
            server_serial,
            previous_client,
            previous_server,
        ]
        .into_iter()
        .flatten()
        .chain(history)
        {
            let serial = serial.trim();
            if serial.is_empty() || !seen.insert(serial.to_string()) {
                continue;
            }
            targeted_serials.push(serial.to_string());
        }

        let mut newly_revoked = Vec::new();
        let mut already_revoked = Vec::new();
        for serial in &targeted_serials {
            let result = sqlx::query(INSERT_REVOCATION_SQL)
                .bind(serial)
                .bind(node_id)
                .bind(reason)
                .bind(revoked_at)
                .bind(revoked_by)
                .bind(expires_at)
                .execute(&mut *tx)
                .await?;
            if result.rows_affected() == 1 {
                newly_revoked.push(serial.clone());
            } else {
                already_revoked.push(serial.clone());
            }
        }
        // #1054: whole-node containment retires the per-node agent credential
        // lineage in the same transaction. Other nodes are unaffected.
        let revoked_credential_ids =
            revoke_node_agent_credentials_on(&mut tx, node_id, reason, revoked_by, revoked_at)
                .await?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;

        Ok(RevokedNodeIdentities {
            node_id: node_id.to_string(),
            targeted_serials,
            newly_revoked,
            already_revoked,
            revoked_credential_ids,
        })
    }

    /// Fetch one revoked serial, or `None` when it is not revoked.
    pub async fn get(
        &self,
        certificate_serial: &str,
    ) -> Result<Option<NodeCertificateRevocation>, StoreError> {
        let sql = format!("{SELECT_REVOCATION_SQL} WHERE certificate_serial = ?");
        let row = sqlx::query_as::<_, NodeCertificateRevocation>(sqlx::AssertSqlSafe(sql))
            .bind(certificate_serial)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row)
    }

    /// Every revoked serial, ordered deterministically.
    ///
    /// The peer-identity interceptor loads this into its in-memory snapshot.
    /// A caller that cannot read it MUST fail closed in production mode.
    pub async fn list_all(&self) -> Result<Vec<NodeCertificateRevocation>, StoreError> {
        let sql = format!("{SELECT_REVOCATION_SQL} ORDER BY revoked_at, certificate_serial");
        let rows = sqlx::query_as::<_, NodeCertificateRevocation>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Revocations recorded for one node, newest first. Operator/runbook aid.
    pub async fn list_for_node(
        &self,
        node_id: &str,
    ) -> Result<Vec<NodeCertificateRevocation>, StoreError> {
        let sql = format!("{SELECT_REVOCATION_SQL} WHERE node_id = ? ORDER BY revoked_at DESC");
        let rows = sqlx::query_as::<_, NodeCertificateRevocation>(sqlx::AssertSqlSafe(sql))
            .bind(node_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows)
    }

    /// Whether a non-empty serial is currently denied.
    ///
    /// This is the authoritative database check; the gRPC hot path uses the
    /// in-memory snapshot instead. Rotation uses this to reject stale/revoked
    /// proof-of-possession serials before minting key material.
    pub async fn is_revoked(&self, certificate_serial: &str) -> Result<bool, StoreError> {
        if certificate_serial.is_empty() {
            return Ok(false);
        }
        Ok(self.get(certificate_serial).await?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_chv_certificate_serial;

    #[test]
    fn canonical_serial_is_eight_lowercase_hex() {
        assert_eq!(
            normalize_chv_certificate_serial("0a3f7b2c").as_deref(),
            Some("0a3f7b2c")
        );
        assert_eq!(
            normalize_chv_certificate_serial(" 0A3F7B2C ").as_deref(),
            Some("0a3f7b2c"),
            "uppercase/whitespace is normalized, not rejected"
        );
    }

    #[test]
    fn openssl_hex_and_malformed_serials_are_rejected() {
        for invalid in [
            "0a3f7b2c2f9e1b4d6a", // openssl -serial HEX DER rendering
            "0a:3f:7b:2c",
            "0a3f7b2",   // too short
            "0a3f7b2cc", // too long
            "0a3f7b2g",  // non-hex
            "node-a",
            "",
        ] {
            assert_eq!(
                normalize_chv_certificate_serial(invalid),
                None,
                "{invalid:?} must not be accepted as a CHV serial"
            );
        }
    }
}

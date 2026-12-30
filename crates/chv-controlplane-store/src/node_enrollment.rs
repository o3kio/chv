//! Durable node-enrollment invitations and shared CLI join tokens (#1350).
//!
//! Both resources are enrollment-only. They store only SHA-256 token hashes
//! and public bootstrap metadata; plaintext tokens and private keys never
//! enter the store. One-time invitation consumption, bootstrap-serial
//! retirement, node writes, and audit evidence commit in one short
//! `BEGIN IMMEDIATE` transaction in [`crate::commit_enrollment`].

use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::bootstrap_tokens::{BootstrapTokenRepository, BootstrapTokenValidation};
use crate::{StoreError, StorePool};

pub const INVITATION_STATUS_PENDING: &str = "pending";
pub const INVITATION_STATUS_CONSUMED: &str = "consumed";
pub const INVITATION_STATUS_CANCELLED: &str = "cancelled";
pub const INVITATION_STATUS_EXPIRED: &str = "expired";

pub const INTENT_KIND_NEW: &str = "new";
pub const INTENT_KIND_REENROLL: &str = "reenroll";

/// Hard global cap on simultaneous pending enrollment invitations. Enforced
/// inside the same `BEGIN IMMEDIATE` transaction that inserts an invitation.
pub const MAX_PENDING_INVITATIONS: i64 = 100;

#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentInvitation {
    pub invitation_id: String,
    pub node_id: String,
    pub display_name: Option<String>,
    pub expected_advertise_addr: String,
    pub intent_kind: String,
    pub token_hash: String,
    pub bootstrap_certificate_serial: String,
    pub bootstrap_not_after: String,
    pub status: String,
    pub expires_at: String,
    pub created_at: String,
    pub created_by: String,
    pub consumed_at: Option<String>,
    pub consumed_by_node_id: Option<String>,
    pub cancelled_at: Option<String>,
    pub cancelled_by: Option<String>,
    pub cancel_reason: Option<String>,
}

/// Non-secret invitation projection (never exposes the token hash).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollmentInvitationView {
    pub invitation_id: String,
    pub node_id: String,
    pub display_name: Option<String>,
    pub expected_advertise_addr: String,
    pub intent_kind: String,
    pub bootstrap_certificate_serial: String,
    pub bootstrap_not_after: String,
    pub status: String,
    pub expires_at: String,
    pub created_at: String,
    pub created_by: String,
    pub consumed_at: Option<String>,
    pub consumed_by_node_id: Option<String>,
    pub cancelled_at: Option<String>,
    pub cancelled_by: Option<String>,
    pub cancel_reason: Option<String>,
}

impl From<EnrollmentInvitation> for EnrollmentInvitationView {
    fn from(row: EnrollmentInvitation) -> Self {
        Self {
            invitation_id: row.invitation_id,
            node_id: row.node_id,
            display_name: row.display_name,
            expected_advertise_addr: row.expected_advertise_addr,
            intent_kind: row.intent_kind,
            bootstrap_certificate_serial: row.bootstrap_certificate_serial,
            bootstrap_not_after: row.bootstrap_not_after,
            status: row.status,
            expires_at: row.expires_at,
            created_at: row.created_at,
            created_by: row.created_by,
            consumed_at: row.consumed_at,
            consumed_by_node_id: row.consumed_by_node_id,
            cancelled_at: row.cancelled_at,
            cancelled_by: row.cancelled_by,
            cancel_reason: row.cancel_reason,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateInvitationInput<'a> {
    pub invitation_id: &'a str,
    pub node_id: &'a str,
    pub display_name: Option<&'a str>,
    pub expected_advertise_addr: &'a str,
    pub intent_kind: &'a str,
    pub token_hash: &'a str,
    pub bootstrap_certificate_serial: &'a str,
    pub bootstrap_not_after: &'a str,
    pub expires_at: &'a str,
    pub created_by: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateInvitationOutcome {
    Created(Box<EnrollmentInvitationView>),
    NodeExists,
    Tombstoned,
    PendingExists(String),
    PendingLimit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelInvitationOutcome {
    Cancelled {
        invitation: Box<EnrollmentInvitationView>,
        changed: bool,
    },
    NotFound,
    AlreadyConsumed,
}

/// Read-only node-state classification for a new (`intent_kind = new`)
/// enrollment or invitation/token preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnrollmentNodeState {
    Absent,
    Active,
    Tombstoned,
}

#[derive(sqlx::FromRow, Debug, Clone, PartialEq, Eq)]
pub struct NodeJoinToken {
    pub token_id: String,
    pub token_hash: String,
    pub label: String,
    pub intended_node_id: Option<String>,
    pub max_uses: i64,
    pub use_count: i64,
    pub expires_at: String,
    pub created_at: String,
    pub created_by: String,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
    pub revoked_by: Option<String>,
    pub revoke_reason: Option<String>,
}

/// Non-secret join-token projection (never exposes the token hash).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeJoinTokenView {
    pub token_id: String,
    pub label: String,
    pub intended_node_id: Option<String>,
    pub max_uses: i64,
    pub use_count: i64,
    pub expires_at: String,
    pub created_at: String,
    pub created_by: String,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
    pub revoked_by: Option<String>,
    pub revoke_reason: Option<String>,
}

impl From<NodeJoinToken> for NodeJoinTokenView {
    fn from(row: NodeJoinToken) -> Self {
        Self {
            token_id: row.token_id,
            label: row.label,
            intended_node_id: row.intended_node_id,
            max_uses: row.max_uses,
            use_count: row.use_count,
            expires_at: row.expires_at,
            created_at: row.created_at,
            created_by: row.created_by,
            last_used_at: row.last_used_at,
            revoked_at: row.revoked_at,
            revoked_by: row.revoked_by,
            revoke_reason: row.revoke_reason,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateJoinTokenInput<'a> {
    pub token_id: &'a str,
    pub token_hash: &'a str,
    pub label: &'a str,
    pub intended_node_id: Option<&'a str>,
    pub max_uses: i64,
    pub expires_at: &'a str,
    pub created_by: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateJoinTokenOutcome {
    Created(Box<NodeJoinTokenView>),
    NodeExists,
    Tombstoned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinTokenValidation {
    Valid {
        token_id: String,
        max_uses: i64,
        use_count: i64,
    },
    Invalid,
    Expired,
    Revoked,
    Exhausted,
    NodeMismatch,
}

const SELECT_INVITATION_COLUMNS: &str = r#"
SELECT
    invitation_id,
    node_id,
    display_name,
    expected_advertise_addr,
    intent_kind,
    token_hash,
    bootstrap_certificate_serial,
    bootstrap_not_after,
    CASE
        WHEN status = 'pending' AND expires_at <= strftime('%Y-%m-%dT%H:%M:%SZ','now')
        THEN 'expired'
        ELSE status
    END AS status,
    expires_at,
    created_at,
    created_by,
    consumed_at,
    consumed_by_node_id,
    cancelled_at,
    cancelled_by,
    cancel_reason
FROM node_enrollment_invitations
"#;

/// Persist expiry for stale pending invitations and atomically retire their
/// bootstrap tokens and bootstrap certificate serials.
const EXPIRE_PENDING_SQL: &str = r#"
UPDATE node_enrollment_invitations
SET status = 'expired'
WHERE status = 'pending'
  AND expires_at <= strftime('%Y-%m-%dT%H:%M:%SZ','now')
"#;

const EXPIRE_INVITATION_TOKENS_SQL: &str = r#"
UPDATE bootstrap_tokens
SET revoked_at = COALESCE(revoked_at, strftime('%Y-%m-%dT%H:%M:%SZ','now')),
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE invitation_id IN (
    SELECT invitation_id FROM node_enrollment_invitations WHERE status = 'expired'
)
  AND revoked_at IS NULL
"#;

const RETIRE_EXPIRED_BOOTSTRAP_CERTS_SQL: &str = r#"
INSERT INTO node_certificate_revocations (
    certificate_serial, node_id, reason, revoked_at, revoked_by, expires_at
)
SELECT
    i.bootstrap_certificate_serial,
    i.node_id,
    'enrollment_invitation_expired',
    strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    NULL,
    i.bootstrap_not_after
FROM node_enrollment_invitations i
WHERE i.status = 'expired'
  AND NOT EXISTS (
      SELECT 1 FROM node_certificate_revocations r
      WHERE r.certificate_serial = i.bootstrap_certificate_serial
  )
"#;

const SELECT_JOIN_TOKEN_COLUMNS: &str = r#"
SELECT token_id, token_hash, label, intended_node_id, max_uses, use_count,
       expires_at, created_at, created_by, last_used_at, revoked_at,
       revoked_by, revoke_reason
FROM node_join_tokens
"#;

#[derive(Clone)]
pub struct NodeEnrollmentRepository {
    pool: StorePool,
}

impl NodeEnrollmentRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    async fn expire_stale_on(conn: &mut sqlx::SqliteConnection) -> Result<(), StoreError> {
        sqlx::query(EXPIRE_PENDING_SQL).execute(&mut *conn).await?;
        sqlx::query(EXPIRE_INVITATION_TOKENS_SQL)
            .execute(&mut *conn)
            .await?;
        sqlx::query(RETIRE_EXPIRED_BOOTSTRAP_CERTS_SQL)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    async fn node_state_on(
        conn: &mut sqlx::SqliteConnection,
        node_id: &str,
    ) -> Result<Option<&'static str>, StoreError> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT removed_at FROM nodes WHERE node_id = ?")
                .bind(node_id)
                .fetch_optional(&mut *conn)
                .await?;
        Ok(match row {
            None => None,
            Some((None,)) => Some("active"),
            Some((Some(_),)) => Some("tombstoned"),
        })
    }

    pub async fn create_invitation(
        &self,
        input: &CreateInvitationInput<'_>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<CreateInvitationOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        Self::expire_stale_on(&mut tx).await?;

        if input.intent_kind == INTENT_KIND_NEW {
            match Self::node_state_on(&mut tx, input.node_id).await? {
                Some("active") => {
                    tx.rollback().await?;
                    return Ok(CreateInvitationOutcome::NodeExists);
                }
                Some("tombstoned") => {
                    tx.rollback().await?;
                    return Ok(CreateInvitationOutcome::Tombstoned);
                }
                _ => {}
            }
        } else if Self::node_state_on(&mut tx, input.node_id).await? == Some("tombstoned") {
            tx.rollback().await?;
            return Ok(CreateInvitationOutcome::Tombstoned);
        }

        let existing: Option<String> = sqlx::query_scalar(
            "SELECT invitation_id FROM node_enrollment_invitations \
             WHERE node_id = ? AND status = 'pending' LIMIT 1",
        )
        .bind(input.node_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(invitation_id) = existing {
            tx.rollback().await?;
            return Ok(CreateInvitationOutcome::PendingExists(invitation_id));
        }

        // Authoritative global pending cap inside the same IMMEDIATE write
        // transaction as the insert, so concurrent creators cannot race past it.
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM node_enrollment_invitations WHERE status = 'pending'",
        )
        .fetch_one(&mut *tx)
        .await?;
        if pending >= MAX_PENDING_INVITATIONS {
            tx.rollback().await?;
            return Ok(CreateInvitationOutcome::PendingLimit);
        }

        sqlx::query(
            "INSERT INTO bootstrap_tokens \
             (token_hash, description, one_time_use, used_at, expires_at, \
              intended_node_id, invitation_id, revoked_at) \
             VALUES ($1, $2, 1, NULL, $3, $4, $5, NULL)",
        )
        .bind(input.token_hash)
        .bind(format!("node enrollment invitation for {}", input.node_id))
        .bind(input.expires_at)
        .bind(input.node_id)
        .bind(input.invitation_id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO node_enrollment_invitations \
             (invitation_id, node_id, display_name, expected_advertise_addr, \
              intent_kind, token_hash, bootstrap_certificate_serial, \
              bootstrap_not_after, status, expires_at, created_by) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'pending', $9, $10)",
        )
        .bind(input.invitation_id)
        .bind(input.node_id)
        .bind(input.display_name)
        .bind(input.expected_advertise_addr)
        .bind(input.intent_kind)
        .bind(input.token_hash)
        .bind(input.bootstrap_certificate_serial)
        .bind(input.bootstrap_not_after)
        .bind(input.expires_at)
        .bind(input.created_by)
        .execute(&mut *tx)
        .await?;

        let sql = format!("{SELECT_INVITATION_COLUMNS} WHERE invitation_id = ?");
        let row = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(input.invitation_id)
            .fetch_one(&mut *tx)
            .await?;

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(CreateInvitationOutcome::Created(Box::new(row.into())))
    }

    /// Persist expiry transitions and synchronously retire expired invitation
    /// tokens and bootstrap certificate serials in one short transaction.
    pub async fn sweep_expired(&self) -> Result<(), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        Self::expire_stale_on(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn count_pending_invitations(&self) -> Result<i64, StoreError> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM node_enrollment_invitations \
             WHERE status = 'pending' AND expires_at > strftime('%Y-%m-%dT%H:%M:%SZ','now')",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn list_invitations(
        &self,
        limit: i64,
    ) -> Result<Vec<EnrollmentInvitationView>, StoreError> {
        self.sweep_expired().await?;
        let sql = format!(
            "{SELECT_INVITATION_COLUMNS} ORDER BY created_at DESC, invitation_id DESC LIMIT ?"
        );
        let rows = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(limit.clamp(1, 500))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn get_invitation(
        &self,
        invitation_id: &str,
    ) -> Result<Option<EnrollmentInvitationView>, StoreError> {
        self.sweep_expired().await?;
        let sql = format!("{SELECT_INVITATION_COLUMNS} WHERE invitation_id = ?");
        let row = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(invitation_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Into::into))
    }

    pub async fn cancel_invitation(
        &self,
        invitation_id: &str,
        cancelled_by: &str,
        reason: Option<&str>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<CancelInvitationOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        Self::expire_stale_on(&mut tx).await?;

        let sql = format!("{SELECT_INVITATION_COLUMNS} WHERE invitation_id = ?");
        let row = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(invitation_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(CancelInvitationOutcome::NotFound);
        };

        if row.status == INVITATION_STATUS_CONSUMED {
            tx.rollback().await?;
            return Ok(CancelInvitationOutcome::AlreadyConsumed);
        }

        let changed = if row.status == INVITATION_STATUS_PENDING {
            sqlx::query(
                "UPDATE node_enrollment_invitations \
                 SET status = 'cancelled', cancelled_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     cancelled_by = $2, cancel_reason = $3 \
                 WHERE invitation_id = $1 AND status = 'pending'",
            )
            .bind(invitation_id)
            .bind(cancelled_by)
            .bind(reason)
            .execute(&mut *tx)
            .await?;

            BootstrapTokenRepository::revoke_on(&mut tx, &row.token_hash).await?;
            Self::retire_bootstrap_serial_on(
                &mut tx,
                &row.bootstrap_certificate_serial,
                &row.node_id,
                "enrollment_invitation_cancelled",
                Some(&row.bootstrap_not_after),
            )
            .await?;
            true
        } else {
            false
        };

        let sql = format!("{SELECT_INVITATION_COLUMNS} WHERE invitation_id = ?");
        let updated = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(invitation_id)
            .fetch_one(&mut *tx)
            .await?;

        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;

        Ok(CancelInvitationOutcome::Cancelled {
            invitation: Box::new(updated.into()),
            changed,
        })
    }

    /// Read-only lookup used by `EnrollNode` to synchronously reject a
    /// retired/cancelled/expired bootstrap certificate even when no node row
    /// exists.
    pub async fn invitation_for_bootstrap_serial(
        &self,
        node_id: &str,
        bootstrap_serial: &str,
    ) -> Result<Option<EnrollmentInvitationView>, StoreError> {
        let sql = format!(
            "{SELECT_INVITATION_COLUMNS} \
             WHERE node_id = ? AND bootstrap_certificate_serial = ?"
        );
        let row = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(node_id)
            .bind(bootstrap_serial)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Into::into))
    }

    pub async fn invitation_for_token(
        &self,
        token: &str,
    ) -> Result<Option<EnrollmentInvitationView>, StoreError> {
        let token_hash = sha256(token);
        self.invitation_by_token_hash(&token_hash).await
    }

    pub async fn invitation_by_token_hash(
        &self,
        token_hash: &str,
    ) -> Result<Option<EnrollmentInvitationView>, StoreError> {
        let sql = format!("{SELECT_INVITATION_COLUMNS} WHERE token_hash = ?");
        let row = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(token_hash)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(Into::into))
    }

    /// Pending bootstrap-certificate serials, used by issuance collision checks.
    pub async fn list_pending_bootstrap_serials(&self) -> Result<Vec<String>, StoreError> {
        sqlx::query_scalar(
            "SELECT bootstrap_certificate_serial FROM node_enrollment_invitations \
             WHERE status = 'pending' AND expires_at > strftime('%Y-%m-%dT%H:%M:%SZ','now')",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// Read-only pre-issuance check of whether a new node identity may be
    /// enrolled. The authoritative re-check still happens inside the
    /// enrollment transaction; this only lets callers refuse active or
    /// tombstoned nodes before minting certificates or consuming a token.
    pub async fn node_state_for_new_enrollment(
        &self,
        node_id: &str,
    ) -> Result<EnrollmentNodeState, StoreError> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT removed_at FROM nodes WHERE node_id = ?")
                .bind(node_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(match row {
            None => EnrollmentNodeState::Absent,
            Some((None,)) => EnrollmentNodeState::Active,
            Some((Some(_),)) => EnrollmentNodeState::Tombstoned,
        })
    }

    pub async fn create_join_token(
        &self,
        input: &CreateJoinTokenInput<'_>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<CreateJoinTokenOutcome, StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        if let Some(node_id) = input.intended_node_id {
            match Self::node_state_on(&mut tx, node_id).await? {
                Some("active") => {
                    tx.rollback().await?;
                    return Ok(CreateJoinTokenOutcome::NodeExists);
                }
                Some("tombstoned") => {
                    tx.rollback().await?;
                    return Ok(CreateJoinTokenOutcome::Tombstoned);
                }
                _ => {}
            }
        }

        sqlx::query(
            "INSERT INTO node_join_tokens \
             (token_id, token_hash, label, intended_node_id, max_uses, use_count, \
              expires_at, created_by) \
             VALUES ($1, $2, $3, $4, $5, 0, $6, $7)",
        )
        .bind(input.token_id)
        .bind(input.token_hash)
        .bind(input.label)
        .bind(input.intended_node_id)
        .bind(input.max_uses)
        .bind(input.expires_at)
        .bind(input.created_by)
        .execute(&mut *tx)
        .await?;

        let row = Self::select_join_token_on(&mut tx, Some(input.token_id), None)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node_join_token",
                id: input.token_id.to_string(),
            })?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(CreateJoinTokenOutcome::Created(Box::new(row.into())))
    }

    async fn select_join_token_on(
        conn: &mut sqlx::SqliteConnection,
        token_id: Option<&str>,
        token_hash: Option<&str>,
    ) -> Result<Option<NodeJoinToken>, StoreError> {
        let sql = format!(
            "{SELECT_JOIN_TOKEN_COLUMNS} \
             WHERE ($1 IS NOT NULL AND token_id = $1) \
                OR ($2 IS NOT NULL AND token_hash = $2) \
             LIMIT 1"
        );
        let row = sqlx::query_as::<_, NodeJoinToken>(sqlx::AssertSqlSafe(sql))
            .bind(token_id)
            .bind(token_hash)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row)
    }

    pub async fn list_join_tokens(&self) -> Result<Vec<NodeJoinTokenView>, StoreError> {
        let sql = format!("{SELECT_JOIN_TOKEN_COLUMNS} ORDER BY created_at DESC, token_id DESC");
        let rows = sqlx::query_as::<_, NodeJoinToken>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn revoke_join_token(
        &self,
        token_id: &str,
        revoked_by: &str,
        reason: Option<&str>,
        audit: Option<&AuditOutboxInsert>,
    ) -> Result<(NodeJoinTokenView, bool), StoreError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let existing = Self::select_join_token_on(&mut tx, Some(token_id), None)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node_join_token",
                id: token_id.to_string(),
            })?;
        let changed = if existing.revoked_at.is_none() {
            sqlx::query(
                "UPDATE node_join_tokens \
                 SET revoked_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                     revoked_by = $2, revoke_reason = $3 \
                 WHERE token_id = $1 AND revoked_at IS NULL",
            )
            .bind(token_id)
            .bind(revoked_by)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
            true
        } else {
            false
        };
        let row = Self::select_join_token_on(&mut tx, Some(token_id), None)
            .await?
            .ok_or_else(|| StoreError::NotFound {
                entity: "node_join_token",
                id: token_id.to_string(),
            })?;
        if let Some(audit) = audit {
            enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok((row.into(), changed))
    }

    pub async fn validate_join_token(
        &self,
        token: &str,
        node_id: &str,
    ) -> Result<JoinTokenValidation, StoreError> {
        let token_hash = sha256(token);
        let mut conn = self.pool.acquire().await?;
        let row = Self::select_join_token_on(&mut conn, None, Some(&token_hash)).await?;
        Ok(row
            .map(|row| join_token_preflight(&row, node_id))
            .unwrap_or(JoinTokenValidation::Invalid))
    }

    /// Transaction-participating join-token validation and use consumption.
    pub(crate) async fn consume_join_token_on(
        conn: &mut sqlx::SqliteConnection,
        token: &str,
        node_id: &str,
    ) -> Result<JoinTokenValidation, StoreError> {
        let token_hash = sha256(token);
        let row = Self::select_join_token_on(&mut *conn, None, Some(&token_hash)).await?;
        let Some(row) = row else {
            return Ok(JoinTokenValidation::Invalid);
        };
        match join_token_preflight(&row, node_id) {
            JoinTokenValidation::Valid { .. } => {}
            refusal => return Ok(refusal),
        }
        let updated = sqlx::query(
            "UPDATE node_join_tokens \
             SET use_count = use_count + 1, \
                 last_used_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE token_id = $1 \
               AND revoked_at IS NULL \
               AND expires_at > strftime('%Y-%m-%dT%H:%M:%SZ','now') \
               AND use_count < max_uses \
               AND (intended_node_id IS NULL OR intended_node_id = $2)",
        )
        .bind(&row.token_id)
        .bind(node_id)
        .execute(&mut *conn)
        .await?;
        if updated.rows_affected() != 1 {
            let current = Self::select_join_token_on(&mut *conn, Some(&row.token_id), None).await?;
            return Ok(current
                .map(|current| join_token_preflight(&current, node_id))
                .unwrap_or(JoinTokenValidation::Invalid));
        }
        Ok(JoinTokenValidation::Valid {
            token_id: row.token_id,
            max_uses: row.max_uses,
            use_count: row.use_count + 1,
        })
    }

    /// Validate an invitation token and mark its invitation consumed inside
    /// the enrollment transaction. The bootstrap token itself is consumed by
    /// the caller through `BootstrapTokenRepository::validate_and_consume_on`.
    pub(crate) async fn consume_invitation_on(
        conn: &mut sqlx::SqliteConnection,
        invitation_id: &str,
        token_hash: &str,
        node_id: &str,
        bootstrap_serial: Option<&str>,
    ) -> Result<BootstrapTokenValidation, StoreError> {
        let sql = format!("{SELECT_INVITATION_COLUMNS} WHERE invitation_id = ?");
        let row = sqlx::query_as::<_, EnrollmentInvitation>(sqlx::AssertSqlSafe(sql))
            .bind(invitation_id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(row) = row else {
            return Ok(BootstrapTokenValidation::Invalid);
        };
        if row.token_hash != token_hash {
            return Ok(BootstrapTokenValidation::Invalid);
        }
        if row.node_id != node_id {
            return Ok(BootstrapTokenValidation::NodeMismatch);
        }
        match row.status.as_str() {
            INVITATION_STATUS_CANCELLED | INVITATION_STATUS_EXPIRED => {
                return Ok(BootstrapTokenValidation::Revoked);
            }
            INVITATION_STATUS_CONSUMED => {
                return Ok(BootstrapTokenValidation::AlreadyUsed {
                    consumed_by_node_id: row.consumed_by_node_id,
                });
            }
            _ => {}
        }
        if let Some(serial) = bootstrap_serial {
            if serial != row.bootstrap_certificate_serial {
                return Ok(BootstrapTokenValidation::Invalid);
            }
        }
        let serial_revoked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM node_certificate_revocations \
             WHERE certificate_serial = ?)",
        )
        .bind(&row.bootstrap_certificate_serial)
        .fetch_one(&mut *conn)
        .await?;
        if serial_revoked {
            return Ok(BootstrapTokenValidation::Revoked);
        }

        let updated = sqlx::query(
            "UPDATE node_enrollment_invitations \
             SET status = 'consumed', consumed_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'), \
                 consumed_by_node_id = $2 \
             WHERE invitation_id = $1 AND status = 'pending' \
               AND expires_at > strftime('%Y-%m-%dT%H:%M:%SZ','now')",
        )
        .bind(invitation_id)
        .bind(node_id)
        .execute(&mut *conn)
        .await?;
        if updated.rows_affected() != 1 {
            return Ok(BootstrapTokenValidation::Expired);
        }
        Ok(BootstrapTokenValidation::Valid)
    }

    /// Retire a bootstrap certificate serial inside the enrollment
    /// transaction so it can never be presented again after consumption.
    pub(crate) async fn retire_bootstrap_serial_on(
        conn: &mut sqlx::SqliteConnection,
        serial: &str,
        node_id: &str,
        reason: &str,
        expires_at: Option<&str>,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO node_certificate_revocations \
             (certificate_serial, node_id, reason, revoked_at, revoked_by, expires_at) \
             VALUES ($1, $2, $3, strftime('%Y-%m-%dT%H:%M:%SZ','now'), 'enrollment', $4) \
             ON CONFLICT (certificate_serial) DO NOTHING",
        )
        .bind(serial)
        .bind(node_id)
        .bind(reason)
        .bind(expires_at)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}

fn join_token_preflight(row: &NodeJoinToken, node_id: &str) -> JoinTokenValidation {
    if row.revoked_at.is_some() {
        return JoinTokenValidation::Revoked;
    }
    if let Some(intended) = row.intended_node_id.as_deref() {
        if intended != node_id {
            return JoinTokenValidation::NodeMismatch;
        }
    }
    let now = time::OffsetDateTime::now_utc();
    let expired = time::OffsetDateTime::parse(
        &row.expires_at,
        &time::format_description::well_known::Rfc3339,
    )
    .map(|expires_at| expires_at <= now)
    .unwrap_or(true);
    if expired {
        return JoinTokenValidation::Expired;
    }
    if row.use_count >= row.max_uses {
        return JoinTokenValidation::Exhausted;
    }
    JoinTokenValidation::Valid {
        token_id: row.token_id.clone(),
        max_uses: row.max_uses,
        use_count: row.use_count,
    }
}

pub(crate) fn sha256(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

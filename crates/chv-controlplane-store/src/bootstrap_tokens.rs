use crate::{StoreError, StorePool};

/// Atomically validate and consume a one-time-use bootstrap token in a single UPDATE.
/// All checks (existence, expiry, already-used, revocation, intended-node
/// binding) are pushed into the WHERE clause to eliminate the TOCTOU race
/// between SELECT and UPDATE. The consuming node identity is recorded in the
/// same statement so a later reuse can be attributed (§8).
const ATOMIC_CONSUME_SQL: &str = r#"
UPDATE bootstrap_tokens
SET used_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    consumed_by_node_id = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE token_hash = $1
  AND one_time_use = 1
  AND used_at IS NULL
  AND revoked_at IS NULL
  AND (intended_node_id IS NULL OR intended_node_id = $2)
  AND (expires_at IS NULL OR expires_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now'))
RETURNING token_hash
"#;

/// Check token validity for multi-use tokens and preflight (no consumption).
const VALIDATE_TOKEN_SQL: &str = r#"
SELECT token_hash, one_time_use, used_at, expires_at, consumed_by_node_id,
       intended_node_id, revoked_at
FROM bootstrap_tokens
WHERE token_hash = $1
"#;

#[derive(Clone)]
pub struct BootstrapTokenRepository {
    pool: StorePool,
}

impl BootstrapTokenRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Validate `token` for `consuming_node_id`, consuming it when it is a
    /// one-time-use token.
    ///
    /// The identity is the node the control plane has already bound to the
    /// mTLS peer (or the wire-asserted id in insecure/dev mode). It is
    /// recorded with the consumption so a second presentation can be
    /// classified: same identity is an ordinary consumed token, a different
    /// identity is a token-reuse attempt (`BootstrapTokenValidation::AlreadyUsed`).
    pub async fn validate_and_consume(
        &self,
        token: &str,
        consuming_node_id: &str,
    ) -> Result<BootstrapTokenValidation, StoreError> {
        let mut conn = self.pool.acquire().await?;
        self.validate_and_consume_on(&mut conn, token, consuming_node_id)
            .await
    }

    /// Read-only preflight validation of `token` (legacy callers with no
    /// consuming node id). Advisory: enrollment still performs the
    /// authoritative check-and-consume inside its transaction.
    pub async fn validate(&self, token: &str) -> Result<BootstrapTokenValidation, StoreError> {
        let token_hash = sha256(token);
        let row = sqlx::query_as::<_, BootstrapTokenRow>(VALIDATE_TOKEN_SQL)
            .bind(&token_hash)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(BootstrapTokenValidation::Invalid);
        };
        Ok(row.preflight(None))
    }

    /// Read-only preflight validation of `token` bound to `consuming_node_id`.
    ///
    /// Unlike [`Self::validate`], this rejects a token whose intended node is
    /// a different node. The returned state is advisory; the authoritative
    /// check runs in `validate_and_consume_on`.
    pub async fn validate_for_node(
        &self,
        token: &str,
        consuming_node_id: &str,
    ) -> Result<BootstrapTokenValidation, StoreError> {
        let token_hash = sha256(token);
        let row = sqlx::query_as::<_, BootstrapTokenRow>(VALIDATE_TOKEN_SQL)
            .bind(&token_hash)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(BootstrapTokenValidation::Invalid);
        };
        Ok(row.preflight(Some(consuming_node_id)))
    }

    /// Transaction-participating form of [`Self::validate_and_consume`].
    /// The caller owns the enclosing transaction; a one-time consumption
    /// commits or rolls back with it.
    pub(crate) async fn validate_and_consume_on(
        &self,
        conn: &mut sqlx::SqliteConnection,
        token: &str,
        consuming_node_id: &str,
    ) -> Result<BootstrapTokenValidation, StoreError> {
        let token_hash = sha256(token);

        // First, look up the token to determine its type and state.
        let row = sqlx::query_as::<_, BootstrapTokenRow>(VALIDATE_TOKEN_SQL)
            .bind(&token_hash)
            .fetch_optional(&mut *conn)
            .await?;

        let Some(row) = row else {
            return Ok(BootstrapTokenValidation::Invalid);
        };

        // Binding and revocation apply to every token kind (one-time and
        // reusable), not only the atomic one-time UPDATE.
        match row.preflight(Some(consuming_node_id)) {
            BootstrapTokenValidation::Valid => {}
            refusal => return Ok(refusal),
        }

        // For multi-use tokens, preflight already checked all eligibility
        // conditions; no per-token consumption is needed.
        if !row.one_time_use {
            return Ok(BootstrapTokenValidation::Valid);
        }

        // For one-time-use tokens, atomically consume via a single UPDATE … RETURNING.
        let consumed: Option<(String,)> = sqlx::query_as(ATOMIC_CONSUME_SQL)
            .bind(&token_hash)
            .bind(consuming_node_id)
            .fetch_optional(&mut *conn)
            .await?;

        match consumed {
            Some(_) => Ok(BootstrapTokenValidation::Valid),
            None => {
                // The atomic UPDATE didn't match. Re-read the row to classify
                // the refusal without consuming anything.
                let current = sqlx::query_as::<_, BootstrapTokenRow>(VALIDATE_TOKEN_SQL)
                    .bind(&token_hash)
                    .fetch_optional(&mut *conn)
                    .await?;
                Ok(match current {
                    Some(current) => match current.preflight(Some(consuming_node_id)) {
                        BootstrapTokenValidation::Valid => {
                            // Consumed between our SELECT and UPDATE.
                            BootstrapTokenValidation::AlreadyUsed {
                                consumed_by_node_id: current.consumed_by_node_id,
                            }
                        }
                        refusal => refusal,
                    },
                    None => BootstrapTokenValidation::Invalid,
                })
            }
        }
    }

    /// Revoke a token inside an existing transaction (used by invitation
    /// cancellation and synchronous bootstrap-certificate retirement).
    pub(crate) async fn revoke_on(
        conn: &mut sqlx::SqliteConnection,
        token_hash: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE bootstrap_tokens \
             SET revoked_at = COALESCE(revoked_at, strftime('%Y-%m-%dT%H:%M:%SZ','now')), \
                 updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
             WHERE token_hash = $1",
        )
        .bind(token_hash)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}

fn sha256(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

#[derive(sqlx::FromRow)]
struct BootstrapTokenRow {
    #[allow(dead_code)]
    token_hash: String,
    one_time_use: bool,
    #[allow(dead_code)]
    used_at: Option<time::OffsetDateTime>,
    expires_at: Option<time::OffsetDateTime>,
    /// NULL for rows consumed before migration 0090 and for reusable tokens.
    consumed_by_node_id: Option<String>,
    intended_node_id: Option<String>,
    revoked_at: Option<time::OffsetDateTime>,
}

impl BootstrapTokenRow {
    fn preflight(&self, consuming_node_id: Option<&str>) -> BootstrapTokenValidation {
        if self.revoked_at.is_some() {
            return BootstrapTokenValidation::Revoked;
        }
        if let (Some(intended), Some(node_id)) =
            (self.intended_node_id.as_deref(), consuming_node_id)
        {
            if intended != node_id {
                return BootstrapTokenValidation::NodeMismatch;
            }
        }
        if self.one_time_use && self.used_at.is_some() {
            return BootstrapTokenValidation::AlreadyUsed {
                consumed_by_node_id: self.consumed_by_node_id.clone(),
            };
        }
        if let Some(expires_at) = self.expires_at {
            if expires_at < time::OffsetDateTime::now_utc() {
                return BootstrapTokenValidation::Expired;
            }
        }
        BootstrapTokenValidation::Valid
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootstrapTokenValidation {
    Valid,
    Invalid,
    Expired,
    /// The token was revoked (for example when its invitation was cancelled).
    Revoked,
    /// The token is bound to a different node id. The refusal deliberately
    /// does not carry the intended node id.
    NodeMismatch,
    /// The one-time token was already consumed; `consumed_by_node_id` is the
    /// identity that consumed it when the store recorded one.
    AlreadyUsed {
        consumed_by_node_id: Option<String>,
    },
}

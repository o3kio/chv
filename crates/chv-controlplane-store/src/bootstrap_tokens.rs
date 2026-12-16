use crate::{StoreError, StorePool};

/// Atomically validate and consume a one-time-use bootstrap token in a single UPDATE.
/// All checks (existence, expiry, already-used) are pushed into the WHERE clause to
/// eliminate the TOCTOU race between SELECT and UPDATE. The consuming node identity
/// is recorded in the same statement so a later reuse can be attributed (§8).
const ATOMIC_CONSUME_SQL: &str = r#"
UPDATE bootstrap_tokens
SET used_at = strftime('%Y-%m-%dT%H:%M:%SZ','now'),
    consumed_by_node_id = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE token_hash = $1
  AND one_time_use = 1
  AND used_at IS NULL
  AND (expires_at IS NULL OR expires_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now'))
RETURNING token_hash
"#;

/// Check token validity for multi-use tokens (no consumption needed).
const VALIDATE_TOKEN_SQL: &str = r#"
SELECT token_hash, one_time_use, used_at, expires_at, consumed_by_node_id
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

    /// Read-only preflight validation of `token`.
    ///
    /// This is advisory: it lets `EnrollNode` refuse an unknown, expired, or
    /// already-used token before asking the certificate issuer to mint key
    /// material and before opening the enrollment transaction. The
    /// authoritative check-and-consume still runs inside that transaction
    /// (`validate_and_consume_on`), so a token consumed by a concurrent
    /// enrollment between this read and the transaction is still refused.
    pub async fn validate(&self, token: &str) -> Result<BootstrapTokenValidation, StoreError> {
        let token_hash = sha256(token);
        let row = sqlx::query_as::<_, BootstrapTokenRow>(VALIDATE_TOKEN_SQL)
            .bind(&token_hash)
            .fetch_optional(&self.pool)
            .await?;
        let row = match row {
            None => return Ok(BootstrapTokenValidation::Invalid),
            Some(r) => r,
        };
        if row.one_time_use && row.used_at.is_some() {
            return Ok(BootstrapTokenValidation::AlreadyUsed {
                consumed_by_node_id: row.consumed_by_node_id,
            });
        }
        if let Some(expires_at) = row.expires_at {
            if expires_at < time::OffsetDateTime::now_utc() {
                return Ok(BootstrapTokenValidation::Expired);
            }
        }
        Ok(BootstrapTokenValidation::Valid)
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

        let row = match row {
            None => return Ok(BootstrapTokenValidation::Invalid),
            Some(r) => r,
        };

        // For multi-use tokens, just check expiry — no consumption needed.
        if !row.one_time_use {
            if let Some(expires_at) = row.expires_at {
                if expires_at < time::OffsetDateTime::now_utc() {
                    return Ok(BootstrapTokenValidation::Expired);
                }
            }
            return Ok(BootstrapTokenValidation::Valid);
        }

        // For one-time-use tokens, atomically consume via a single UPDATE … RETURNING.
        // The WHERE clause checks: exists, not yet used, and not expired.
        // This eliminates the TOCTOU race entirely.
        let consumed: Option<(String,)> = sqlx::query_as(ATOMIC_CONSUME_SQL)
            .bind(&token_hash)
            .bind(consuming_node_id)
            .fetch_optional(&mut *conn)
            .await?;

        match consumed {
            Some(_) => Ok(BootstrapTokenValidation::Valid),
            None => {
                // The atomic UPDATE didn't match. Determine why for a helpful response.
                if row.used_at.is_some() {
                    Ok(BootstrapTokenValidation::AlreadyUsed {
                        consumed_by_node_id: row.consumed_by_node_id,
                    })
                } else if row
                    .expires_at
                    .is_some_and(|e| e < time::OffsetDateTime::now_utc())
                {
                    Ok(BootstrapTokenValidation::Expired)
                } else {
                    // Raced with another consumer — token was used between our SELECT and UPDATE.
                    // Re-read the row so the refusal can still name the actual consumer.
                    let consumer: Option<(Option<String>,)> = sqlx::query_as(
                        "SELECT consumed_by_node_id FROM bootstrap_tokens WHERE token_hash = $1",
                    )
                    .bind(&token_hash)
                    .fetch_optional(&mut *conn)
                    .await?;
                    match consumer {
                        Some((consumed_by_node_id,)) => Ok(BootstrapTokenValidation::AlreadyUsed {
                            consumed_by_node_id,
                        }),
                        // The row disappeared between the UPDATE and the re-read
                        // (deleted token): report the generic outcome, never a
                        // false attribution.
                        None => Ok(BootstrapTokenValidation::Invalid),
                    }
                }
            }
        }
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
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootstrapTokenValidation {
    Valid,
    Invalid,
    Expired,
    /// The one-time token was already consumed; `consumed_by_node_id` is the
    /// identity that consumed it when the store recorded one.
    AlreadyUsed {
        consumed_by_node_id: Option<String>,
    },
}

//! Durable generation reservation (#972).
//!
//! Desired-state generations order lifecycle intents at the agent (#801): a
//! submission whose generation is below the VM's journaled high-water is
//! refused `STALE_GENERATION`. That fence only works if the control plane
//! never hands out the same number twice and never mints below a number it
//! has already journaled. Reading the highest committed generation is not
//! enough: two concurrent acceptances can both observe the same floor and
//! then write different generations, so the newer intent can be journaled
//! below the older one.
//!
//! [`allocate_generation`] reserves from a single-row `generation_sequence`
//! table. The `UPDATE ... RETURNING` both reads and advances the sequence in
//! one statement, so callers must run it inside the same `BEGIN IMMEDIATE`
//! write transaction as the operation/desired-state write that consumes the
//! number. SQLite serializes writers, so concurrent reservations are ordered
//! and unique. A crash between reservation and commit may burn a number;
//! that is acceptable, because ordering only requires numbers never repeat
//! or move backwards.
//!
//! The sequence is seeded by migration `0092` from the pre-#972 durable
//! floor, and every allocation also takes the current durable floor as a
//! lower bound. The second term is defensive: an out-of-band row written by
//! an older process (or restored from an older database) can never make a
//! later reservation fall below it.

use crate::StoreError;
use chv_controlplane_types::domain::Generation;
use sqlx::SqliteConnection;

/// The control-plane accept sentinel for "allocate the real generation in
/// the operation-insert transaction" (#972).
///
/// It is carried in `RequestMeta.desired_state_version` only between the BFF
/// adapter and the lifecycle accept path. The lifecycle service replaces it
/// with the reserved decimal generation before the operation is journaled,
/// so the agent never observes a non-numeric generation.
///
/// Enforcement point: the value is internal to the in-process BFF handoff and
/// is **not** part of the gRPC contract. The server-side lifecycle adapter
/// (`server.rs`) rejects it with `INVALID_ARGUMENT` for every RPC that carries
/// `RequestMeta`, before the service can divert it to the allocator.
pub const DESIRED_GENERATION_AUTO: &str = "auto";

/// Reserve the next generation from the durable sequence.
///
/// `conn` must be an open write transaction (`BEGIN IMMEDIATE`) owned by the
/// caller; the reservation and the caller's INSERT/UPDATE commit or roll
/// back together. The value returned is the highest generation reserved so
/// far, so successive calls (in this or any other process sharing the
/// database) are strictly increasing.
///
/// SQL shape: `last = max(max(last, durable floor) + 1, now_ms)`. The
/// durable floor term keeps the reservation strictly above rows written by
/// a pre-#972 process or restored from an older database; it is read in the
/// same statement as the reservation, so it cannot be observed stale.
pub async fn allocate_generation(conn: &mut SqliteConnection) -> Result<Generation, StoreError> {
    let now_ms = chv_common::now_unix_ms();
    let reserved: Option<i64> = sqlx::query_scalar(
        r#"
        UPDATE generation_sequence
        SET last_generation = MAX(
                MAX(
                    last_generation,
                    COALESCE(
                        (
                            SELECT MAX(generation) FROM (
                                SELECT MAX(desired_generation) AS generation FROM vm_desired_state
                                UNION ALL
                                SELECT MAX(desired_generation) FROM volume_desired_state
                                UNION ALL
                                SELECT MAX(desired_generation) FROM network_desired_state
                                UNION ALL
                                SELECT MAX(desired_generation) FROM node_desired_state
                                UNION ALL
                                SELECT MAX(desired_generation) FROM operations
                            )
                            WHERE generation IS NOT NULL
                        ),
                        0
                    )
                ) + 1,
                ?1
            )
        WHERE singleton = 1
        RETURNING last_generation
        "#,
    )
    .bind(now_ms)
    .fetch_optional(conn)
    .await?;

    let reserved = reserved.ok_or_else(|| StoreError::InvalidConfiguration {
        reason: "generation_sequence is not seeded; migration 0092 must run before allocation"
            .to_string(),
    })?;
    let reserved = u64::try_from(reserved).map_err(|_| StoreError::InvalidConfiguration {
        reason: format!("generation_sequence holds a negative value: {reserved}"),
    })?;
    Ok(Generation::new(reserved))
}

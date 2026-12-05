use crate::{StoreError, StorePool};
use chv_controlplane_types::domain::{
    Generation, OperationId, OperationStatus, ResourceId, ResourceKind,
};

const INSERT_OPERATION_SQL: &str = r#"
INSERT INTO operations (
    operation_id,
    idempotency_key,
    resource_kind,
    resource_id,
    operation_type,
    status,
    requested_by,
    updated_by,
    desired_generation,
    observed_generation,
    correlation_id,
    requested_at,
    updated_at
)
VALUES (
    $1,
    $2,
    $3,
    $4,
    $5,
    $6,
    $7,
    $8,
    $9,
    $10,
    $11,
    strftime('%Y-%m-%dT%H:%M:%SZ', $12 / 1000.0, 'unixepoch'),
    strftime('%Y-%m-%dT%H:%M:%SZ', $12 / 1000.0, 'unixepoch')
)
ON CONFLICT (idempotency_key) DO NOTHING
"#;

const SELECT_OPERATION_SQL: &str = r#"
SELECT
    operation_id,
    status
FROM operations
WHERE idempotency_key = $1
"#;

const UPDATE_OPERATION_STATUS_SQL: &str = r#"
UPDATE operations
SET
    status = $2,
    error_code = $3,
    error_message = $4,
    observed_generation = $5,
    updated_by = $6,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch'),
    completed_at = CASE
        WHEN $2 IN ('Succeeded', 'Failed', 'Rejected', 'Cancelled', 'Stale', 'Conflict')
        THEN strftime('%Y-%m-%dT%H:%M:%SZ', $7 / 1000.0, 'unixepoch')
        ELSE completed_at
    END
WHERE operation_id = $1
"#;

/// #792: a succeeded `DeleteVm` detaches (but never deletes) the volumes that
/// were attached to the VM. OpenStack/Cinder semantics: the instance
/// disappears, its attached volumes are detached and retained, and an
/// explicit `volume delete` remains the destructive action. The generation
/// bump is the ordinary repo convention for a desired-state mutation.
const CLEAR_VOLUME_ATTACHMENTS_FOR_DELETED_VM_SQL: &str = r#"
UPDATE volume_desired_state
SET
    attached_vm_id = NULL,
    desired_generation = desired_generation + 1,
    updated_by = $2,
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $3 / 1000.0, 'unixepoch')
WHERE attached_vm_id = $1
"#;

#[derive(Clone)]
pub struct OperationRepository {
    pool: StorePool,
}

impl OperationRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    pub async fn create_or_get(
        &self,
        input: &OperationCreateInput,
    ) -> Result<OperationReceipt, StoreError> {
        let insert = sqlx::query(INSERT_OPERATION_SQL)
            .bind(input.operation_id.as_str())
            .bind(&input.idempotency_key)
            .bind(input.resource_kind.as_str())
            .bind(input.resource_id.as_ref().map(ResourceId::as_str))
            .bind(&input.operation_type)
            .bind(input.status.as_str())
            .bind(&input.requested_by)
            .bind(&input.updated_by)
            .bind(
                input
                    .desired_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.correlation_id)
            .bind(input.requested_unix_ms)
            .execute(&self.pool)
            .await?;

        // ON CONFLICT DO NOTHING: rows_affected == 0 means the idempotency
        // key already existed — this call is a REPLAY of an earlier
        // request, not a fresh journal entry (#384: the clone target
        // materialization needs this distinction to tell its own earlier
        // target row apart from a racing different request's row).
        let created = insert.rows_affected() > 0;

        let row = sqlx::query_as::<_, (String, String)>(SELECT_OPERATION_SQL)
            .bind(&input.idempotency_key)
            .fetch_one(&self.pool)
            .await?;

        Ok(OperationReceipt {
            operation_id: OperationId::new(row.0).map_err(|e| {
                StoreError::InvalidConfiguration {
                    reason: e.to_string(),
                }
            })?,
            status: row
                .1
                .parse()
                .map_err(|e: _| StoreError::InvalidConfiguration {
                    reason: format!("invalid operation status in database: {e}"),
                })?,
            created,
        })
    }

    pub async fn update_status(
        &self,
        input: &OperationStatusUpdateInput,
    ) -> Result<(), StoreError> {
        sqlx::query(UPDATE_OPERATION_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// #792 completion hook: mark a `DeleteVm` operation terminal
    /// `Succeeded` and clear every `volume_desired_state` attachment to the
    /// deleted VM in ONE transaction.
    ///
    /// The volume data is deliberately retained: only the attachment
    /// pointer is cleared (plus the generation/updated_at bump every
    /// desired-state mutation carries). The backing files and volume rows
    /// stay until an explicit `volume delete`.
    ///
    /// Atomicity matters for truthfulness: a failed volume clear must not
    /// leave a Succeeded delete whose volumes still look attached, and a
    /// failed terminal write must not leave the operation claiming success.
    /// On error the transaction rolls back, the operation stays
    /// `Running`/retryable, and a later dispatch retries the idempotent
    /// delete.
    pub async fn complete_delete_vm_succeeded(
        &self,
        input: &OperationStatusUpdateInput,
        vm_id: &str,
    ) -> Result<u64, StoreError> {
        if input.status != OperationStatus::Succeeded {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "complete_delete_vm_succeeded requires Succeeded, got {}",
                    input.status.as_str()
                ),
            });
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query(UPDATE_OPERATION_STATUS_SQL)
            .bind(input.operation_id.as_str())
            .bind(input.status.as_str())
            .bind(&input.error_code)
            .bind(&input.error_message)
            .bind(
                input
                    .observed_generation
                    .map(generation_to_i64)
                    .transpose()?,
            )
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;

        let cleared = sqlx::query(CLEAR_VOLUME_ATTACHMENTS_FOR_DELETED_VM_SQL)
            .bind(vm_id)
            .bind(&input.updated_by)
            .bind(input.updated_unix_ms)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(cleared.rows_affected())
    }

    pub async fn mark_for_retry(
        &self,
        operation_id: &OperationId,
        retry_count: i32,
        next_retry_at: &str,
        error_message: &str,
        updated_unix_ms: i64,
    ) -> Result<(), StoreError> {
        sqlx::query(
            r#"UPDATE operations SET
                status = 'RetryPending',
                retry_count = $2,
                next_retry_at = $3,
                error_message = $4,
                updated_by = 'orchestrator',
                updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', $5 / 1000.0, 'unixepoch')
            WHERE operation_id = $1"#,
        )
        .bind(operation_id.as_str())
        .bind(retry_count)
        .bind(next_retry_at)
        .bind(error_message)
        .bind(updated_unix_ms)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct OperationCreateInput {
    pub operation_id: OperationId,
    pub idempotency_key: String,
    pub resource_kind: ResourceKind,
    pub resource_id: Option<ResourceId>,
    pub operation_type: String,
    pub status: OperationStatus,
    pub requested_by: Option<String>,
    pub updated_by: Option<String>,
    pub desired_generation: Option<Generation>,
    pub observed_generation: Option<Generation>,
    pub correlation_id: Option<String>,
    pub requested_unix_ms: i64,
}

#[derive(Clone)]
pub struct OperationStatusUpdateInput {
    pub operation_id: OperationId,
    pub status: OperationStatus,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub observed_generation: Option<Generation>,
    pub updated_by: Option<String>,
    pub updated_unix_ms: i64,
}

#[derive(Clone)]
pub struct OperationReceipt {
    pub operation_id: OperationId,
    pub status: OperationStatus,
    /// `true` when this call journaled a NEW operation; `false` when the
    /// idempotency key already existed and the receipt describes the
    /// earlier request's operation (an idempotent replay). Callers that
    /// re-run intent persistence on replay use this to distinguish their
    /// own earlier materialization from a racing different request
    /// (#384 clone target materialization).
    pub created: bool,
}

fn generation_to_i64(generation: Generation) -> Result<i64, StoreError> {
    i64::try_from(generation.get()).map_err(|e| StoreError::InvalidConfiguration {
        reason: format!("generation out of range for bigint column: {e}"),
    })
}

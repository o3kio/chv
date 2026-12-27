//! Atomic node-enrollment commit (#1056 / #706 follow-up).
//!
//! Enrollment mutates several tables (bootstrap-token consumption, node row,
//! inventory, version history, optional VTEP/fabric identity) and writes its
//! audit evidence. Committing those in separate transactions left a crash
//! window where the token was consumed or a partial node existed without any
//! outbox evidence. This module folds the whole sequence, including the audit
//! outbox row, into one `BEGIN IMMEDIATE` transaction.

use crate::audit_outbox::{enqueue_adopted_row, AuditOutboxInsert};
use crate::bootstrap_tokens::{BootstrapTokenRepository, BootstrapTokenValidation};
use crate::migration_tls_metadata::{
    record_issued_migration_tls_on, validate_issued_migration_tls_metadata,
    IssuedMigrationTlsMetadata,
};
use crate::node_agent_credentials::{
    issue_or_rotate_node_agent_credential_on, IssuedNodeAgentCredential,
    PreparedNodeAgentCredential,
};
use crate::nodes::{NodeInventoryInput, NodeRepository, NodeUpsertInput, NodeVersionInput};
use crate::vtep::VtepRepository;
use crate::StoreError;

/// Fabric identity data reported by an enrolling node.
#[derive(Debug, Clone, Copy)]
pub struct FabricIdentityCommit<'a> {
    pub public_key: &'a str,
    pub underlay_mtu: u32,
    pub underlay_endpoint: Option<&'a str>,
}

/// Every write an enrollment request commits atomically.
pub struct EnrollmentCommit<'a> {
    pub token: &'a str,
    pub node_id: &'a str,
    pub node: &'a NodeUpsertInput,
    /// Prepared per-node agent credential issued atomically with the node
    /// row (#1054). The secret was generated before token consumption/cert
    /// minting; persistence happens only inside this transaction.
    pub prepared_credential: Option<&'a PreparedNodeAgentCredential>,
    pub inventory: &'a NodeInventoryInput,
    pub version: &'a NodeVersionInput,
    /// ADR-053 O2a: compatibility feature capability tokens advertised in the
    /// enrollment `ServiceVersions`; empty withdraws any previous report.
    pub feature_capabilities: &'a [String],
    /// Legacy VTEP IP to register (best-effort in the old flow); committed in
    /// the same transaction when present.
    pub vtep_ip: Option<&'a str>,
    pub fabric_identity: Option<FabricIdentityCommit<'a>>,
    /// ADR-056 public migration client/server leaf identity issued during
    /// enrollment (serials + fingerprints + validity windows + server IP SAN).
    /// Recorded in the same transaction as the node row and token consumption.
    pub migration_tls: Option<&'a IssuedMigrationTlsMetadata>,
}

/// Result of [`commit_enrollment`]: either enrollment committed, or the
/// bootstrap token was refused (nothing written).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnrollmentCommitOutcome {
    Committed {
        node_credential: Option<IssuedNodeAgentCredential>,
    },
    TokenRejected(BootstrapTokenValidation),
}

const LEGACY_VTEP_PORT: i32 = 4789;

/// Commit an enrollment sequence and its optional audit-outbox row in one
/// transaction. The outbox enqueue is the last fallible statement before the
/// commit; a failed enqueue rolls back the token consumption and every state
/// write.
pub async fn commit_enrollment(
    node_repo: &NodeRepository,
    token_repo: &BootstrapTokenRepository,
    vtep_repo: &VtepRepository,
    input: &EnrollmentCommit<'_>,
    audit: Option<&AuditOutboxInsert>,
) -> Result<EnrollmentCommitOutcome, StoreError> {
    if let Some(metadata) = input.migration_tls {
        validate_issued_migration_tls_metadata(metadata)?;
        if metadata.node_id != input.node_id {
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "issued migration TLS metadata is bound to node {}, not {}",
                    metadata.node_id, input.node_id
                ),
            });
        }
    }
    let mut tx = node_repo.pool().begin_with("BEGIN IMMEDIATE;").await?;

    // Fail closed on a mis-bound prepared credential before touching the
    // one-time token or any state.
    if let Some(prepared) = input.prepared_credential {
        if prepared.node_id != input.node_id {
            tx.rollback().await?;
            return Err(StoreError::InvalidConfiguration {
                reason: format!(
                    "prepared node agent credential is bound to node {}, not {}",
                    prepared.node_id, input.node_id
                ),
            });
        }
    }

    let validation = token_repo
        .validate_and_consume_on(&mut tx, input.token, input.node_id)
        .await?;
    if validation != BootstrapTokenValidation::Valid {
        tx.rollback().await?;
        return Ok(EnrollmentCommitOutcome::TokenRejected(validation));
    }

    node_repo.upsert_node_on(&mut tx, input.node).await?;
    if let Some(metadata) = input.migration_tls {
        record_issued_migration_tls_on(&mut tx, metadata).await?;
    }
    let node_credential = match input.prepared_credential {
        Some(prepared) => Some(
            issue_or_rotate_node_agent_credential_on(&mut tx, prepared, Some("enrollment")).await?,
        ),
        None => None,
    };
    node_repo
        .upsert_inventory_with_endpoint_on(&mut tx, input.inventory)
        .await?;
    node_repo
        .set_feature_capabilities_on(
            &mut tx,
            &input.inventory.node_id,
            input.feature_capabilities,
            input.inventory.reported_unix_ms,
        )
        .await?;
    node_repo.append_version_on(&mut tx, input.version).await?;

    if let Some(vtep_ip) = input.vtep_ip {
        // Preserve the historical best-effort semantics of legacy VTEP
        // registration: a failure here is logged, not fatal to enrollment
        // (SQLite statement errors do not abort the enclosing transaction).
        if let Err(error) = vtep_repo
            .register_vtep_on(&mut tx, input.node_id, vtep_ip, LEGACY_VTEP_PORT)
            .await
        {
            tracing::warn!(
                node_id = input.node_id,
                error = %error,
                "failed to register VTEP during enrollment"
            );
        }
    }
    if let Some(fabric) = input.fabric_identity {
        vtep_repo
            .register_fabric_identity_on(
                &mut tx,
                input.node_id,
                fabric.public_key,
                fabric.underlay_mtu,
                fabric.underlay_endpoint,
            )
            .await?;
    }

    if let Some(audit) = audit {
        enqueue_adopted_row(&mut tx, audit).await?;
    }
    tx.commit().await?;
    Ok(EnrollmentCommitOutcome::Committed { node_credential })
}

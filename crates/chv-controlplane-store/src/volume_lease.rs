//! Durable single-writer volume lease authority (D-CL1, E07.3/E07.4).
//!
//! The control-plane database is the *only* arbiter for a volume write lease
//! ([`docs/plans/2026-12-08-cluster-canonical-decisions.md`] §D-CL1). This
//! module owns the durable `volume_lease` row: acquisition, renewal, release,
//! handoff preparation, and activation. The export-side `.chv/leases` record
//! is a fence witness written by the agent *after* a commit here; it is not
//! consulted by this repository and cannot grant authority.
//!
//! Safety rules encoded below:
//!
//! * At most one live claim per volume (database partial unique index). A
//!   `handoff_prepared` destination ticket rides on that same row and confers
//!   no write authority.
//! * Epochs are allocated from `max(epoch, handoff_epoch) + 1` over **all**
//!   rows for the volume, including released rows and aborted tickets, so an
//!   epoch is never reused.
//! * Expiry never frees a volume. `expires_unix_ms` is recorded for the
//!   agent's renewal enforcement ladder; a different node is still refused
//!   while the live row exists.
//! * A `Deleting` tombstone in `volume_desired_state` refuses acquisition in
//!   the same transaction as the grant. This is what makes the agent's
//!   "no cached claim -> release is a safe no-op" destroy check sound: a
//!   destroy that tombstoned after its dispatch read still cannot race a
//!   second node into a fresh lease.
//! * `fenced`/`suspect` rows refuse every acquire/renew/release/activate until
//!   an admin-only, evidence-recording force-release clears them. The
//!   force-release requires the observed holder + epoch, a second confirmation
//!   (re-typing the holder and, for `suspect`, echoing its
//!   `violation_reason`), and a non-empty reason; a healthy `held`/handoff row
//!   is refused. Refusing is the safe direction (no second writer), and the
//!   release is an operator attestation, not a liveness proof.
//!
//! The repository never reads the clock. Callers pass `now_unix_ms` (the
//! service boundary uses [`chv_common::now_unix_ms`]) so tests can drive
//! expiry deterministically.

use std::str::FromStr;

use chv_controlplane_types::domain::{NodeId, ResourceId};
use sqlx::SqliteConnection;

use crate::StorePool;

/// Lease TTL (D-CL1: 30 s, renewed every 10 s).
pub const VOLUME_LEASE_TTL_MS: i64 = 30_000;

/// Store-side purpose of an acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeasePurpose {
    /// Ordinary write authority for `(volume_id, node_id)`.
    Write,
    /// A migration destination asks for a non-writable ticket for the next
    /// epoch. The current holder remains the writer.
    HandoffPrepare,
}

impl LeasePurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::HandoffPrepare => "handoff_prepare",
        }
    }
}

/// Stored purpose text this build does not recognize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownLeasePurpose(pub String);

impl std::fmt::Display for UnknownLeasePurpose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown volume lease purpose {:?}", self.0)
    }
}

impl std::error::Error for UnknownLeasePurpose {}

impl FromStr for LeasePurpose {
    type Err = UnknownLeasePurpose;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "write" => Ok(Self::Write),
            "handoff_prepare" => Ok(Self::HandoffPrepare),
            other => Err(UnknownLeasePurpose(other.to_string())),
        }
    }
}

impl TryFrom<String> for LeasePurpose {
    type Error = UnknownLeasePurpose;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// Lease state actually persisted. `free` is represented by the absence of a
/// live row and is never written (D-CL1 states table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    Held,
    HandoffPrepared,
    HandoffActive,
    Fenced,
    Suspect,
}

impl LeaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::HandoffPrepared => "handoff_prepared",
            Self::HandoffActive => "handoff_active",
            Self::Fenced => "fenced",
            Self::Suspect => "suspect",
        }
    }
}

/// Stored state text this build does not recognize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownLeaseState(pub String);

impl std::fmt::Display for UnknownLeaseState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown volume lease state {:?}", self.0)
    }
}

impl std::error::Error for UnknownLeaseState {}

impl FromStr for LeaseState {
    type Err = UnknownLeaseState;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "held" => Ok(Self::Held),
            "handoff_prepared" => Ok(Self::HandoffPrepared),
            "handoff_active" => Ok(Self::HandoffActive),
            "fenced" => Ok(Self::Fenced),
            "suspect" => Ok(Self::Suspect),
            other => Err(UnknownLeaseState(other.to_string())),
        }
    }
}

impl TryFrom<String> for LeaseState {
    type Error = UnknownLeaseState;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// Typed store refusal. Every authority refusal carries a greppable
/// contract-family code so an operator can find it in logs and tests without
/// guessing from prose.
#[derive(Debug, thiserror::Error)]
pub enum VolumeLeaseError {
    /// Another node has the live write authority (or the destination ticket
    /// belongs to a different node).
    #[error("NFS_LEASE_HELD: volume {volume_id} is held by node {holder} at epoch {epoch}")]
    Held {
        volume_id: String,
        holder: String,
        epoch: u64,
    },

    /// The caller's epoch is not the current authority epoch.
    #[error(
        "NFS_LEASE_STALE: volume {volume_id} epoch {expected} does not match the current epoch {current}"
    )]
    Stale {
        volume_id: String,
        expected: u64,
        current: u64,
    },

    /// The claim was fenced by a confirmed stop/power-off. No v1 override.
    #[error(
        "NFS_LEASE_FENCED: volume {volume_id} held by node {holder} is fenced at epoch {epoch}; only operator reconciliation may clear it"
    )]
    Fenced {
        volume_id: String,
        holder: String,
        epoch: u64,
    },

    /// Authority was stolen by an operator override and data may be
    /// inconsistent. No v1 override clears it automatically.
    #[error(
        "NFS_LEASE_SUSPECT: volume {volume_id} authority held by node {holder} is suspect at epoch {epoch}; operator reconciliation is required"
    )]
    Suspect {
        volume_id: String,
        holder: String,
        epoch: u64,
    },

    /// The requested transition needs a live `handoff_prepared` ticket.
    #[error("NFS_LEASE_NOT_PREPARED: volume {volume_id} has no live handoff ticket")]
    NotPrepared { volume_id: String },

    /// Activate was called by a node that does not hold the ticket.
    #[error(
        "NFS_LEASE_NOT_DESTINATION: volume {volume_id} handoff ticket is not held by node {node}"
    )]
    NotDestination { volume_id: String, node: String },

    /// Activate requires positive evidence that the source stopped.
    #[error(
        "NFS_LEASE_SOURCE_RUNNING: volume {volume_id} activation requires source_confirmed_stopped=true"
    )]
    SourceNotStopped { volume_id: String },

    /// The volume is tombstoned for deletion (`volume_desired_state.
    /// desired_status = 'Deleting'`). A lease acquired after the tombstone
    /// would let a second writer reach a volume the destroy path is about to
    /// unlink; the check shares the acquisition transaction so the two cannot
    /// interleave.
    #[error(
        "NFS_VOLUME_DELETING: volume {volume_id} is tombstoned for deletion and cannot be leased"
    )]
    VolumeDeleting { volume_id: String },

    /// Malformed request (empty operation id, handoff to self, …).
    #[error("NFS_LEASE_INVALID: {reason}")]
    Invalid { reason: String },

    /// A parent volume or node does not exist (or the node is tombstoned).
    #[error("{entity} '{id}' not found")]
    NotFound { entity: &'static str, id: String },

    /// Stored data does not match the schema's vocabulary or epoch domain.
    #[error("volume lease store is corrupt: {reason}")]
    Corrupt { reason: String },

    #[error(transparent)]
    Database(#[from] sqlx::Error),

    /// Transactional audit-outbox enqueue failed; the mutation transaction
    /// was rolled back (fail-closed: no mutation without evidence).
    #[error(transparent)]
    Audit(#[from] crate::StoreError),
}

/// A live volume lease. `handoff_destination_node_id`/`handoff_epoch` are the
/// current destination ticket only while `state == handoff_prepared`; after an
/// aborted ticket they are retained as audit metadata (`handoff_released_unix_ms`
/// is set) and must not be read as authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub volume_id: ResourceId,
    pub owner_node_id: NodeId,
    pub epoch: u64,
    pub state: LeaseState,
    pub operation_id: String,
    pub purpose: LeasePurpose,
    pub acquired_unix_ms: i64,
    pub renewed_unix_ms: i64,
    pub expires_unix_ms: i64,
    pub handoff_destination_node_id: Option<NodeId>,
    pub handoff_epoch: Option<u64>,
    /// E09 review H4: the migration operation that prepared this ticket.
    /// `NULL` for a pre-0087 ticket and for a live write grant. Cleanup and
    /// admission use it to release exactly one migration's ticket instead of
    /// any ticket aimed at the same destination.
    pub handoff_operation_id: Option<String>,
    /// Set when a destination released (aborted) its ticket. Internal: the
    /// service does not expose it.
    pub handoff_released_unix_ms: Option<i64>,
    /// Durable explanation of a fail-closed violation (for example
    /// `write_unfenced: pause and stop both unconfirmed`). Only present on a
    /// `suspect` row closed by [`VolumeLeaseRepository::report_write_unfenced`];
    /// it is evidence, never authority.
    pub violation_reason: Option<String>,
}

impl Lease {
    /// Public view: an aborted ticket's destination/epoch are retained in the
    /// row for audit and idempotent replay, but they are not authority and
    /// must not be reported as a live ticket.
    fn reported(mut self) -> Self {
        if self.handoff_released_unix_ms.is_some() {
            self.handoff_destination_node_id = None;
            self.handoff_epoch = None;
            self.handoff_operation_id = None;
        }
        self
    }
}

/// The live-lease facts the destroy gate (contract §4 rule 10) needs.
///
/// Both callers read the row in *their own* transaction: the control plane
/// through [`VolumeLeaseRepository::get`], the BFF through an in-transaction
/// SQL read (the accept gate must share the tombstone's transaction). Neither
/// may act on a stale pre-transaction snapshot, so the decision itself is a
/// pure function over this reduced row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestroyLeaseRow {
    pub owner_node_id: String,
    pub epoch: u64,
    pub state: LeaseState,
    pub expires_unix_ms: i64,
}

impl From<&Lease> for DestroyLeaseRow {
    fn from(lease: &Lease) -> Self {
        Self {
            owner_node_id: lease.owner_node_id.as_str().to_string(),
            epoch: lease.epoch,
            state: lease.state,
            expires_unix_ms: lease.expires_unix_ms,
        }
    }
}

/// The outcome of the destroy gate when it does **not** refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestroyLeaseClearance {
    /// No live row: never leased, or already released. History rows are not
    /// authority.
    Absent,
    /// A live row whose `expires_unix_ms` has passed. Contract §4 rule 10
    /// allows an expired lease, and D-CL1 says expiry alone never transfers
    /// authority — so the destroy proceeds and the caller logs the reliance.
    Expired,
}

/// A contract-coded destroy refusal caused by a live `volume_lease` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestroyLeaseRefusal {
    /// Stable contract code (`NFS_LEASE_HELD`, `NFS_LEASE_FENCED`,
    /// `NFS_LEASE_SUSPECT`). Never synthesized.
    pub code: &'static str,
    /// Operator-facing text naming the holder, epoch, state, and remediation.
    pub message: String,
}

impl DestroyLeaseRefusal {
    fn held(volume_id: &str, row: &DestroyLeaseRow) -> Self {
        Self {
            code: "NFS_LEASE_HELD",
            message: format!(
                "NFS_LEASE_HELD: volume {volume_id} is still leased by node {} at epoch {} \
                 (state {}); stop/detach the VM on node {} — the volume stays leased until the \
                 holder releases it",
                row.owner_node_id,
                row.epoch,
                row.state.as_str(),
                row.owner_node_id
            ),
        }
    }

    fn handoff(volume_id: &str, row: &DestroyLeaseRow) -> Self {
        Self {
            code: "NFS_LEASE_HELD",
            message: format!(
                "NFS_LEASE_HELD: volume {volume_id} has a live {} lease held by node {} at epoch \
                 {}; a migration handoff is in flight (or a stale ticket remains) — finish or abort \
                 it and let the holder release the volume before destroying it",
                row.state.as_str(),
                row.owner_node_id,
                row.epoch
            ),
        }
    }

    fn fenced(volume_id: &str, row: &DestroyLeaseRow) -> Self {
        Self {
            code: "NFS_LEASE_FENCED",
            message: format!(
                "NFS_LEASE_FENCED: volume {volume_id} has a fenced lease held by node {} at epoch \
                 {}; operator reconciliation is required before the volume can be destroyed",
                row.owner_node_id, row.epoch
            ),
        }
    }

    fn suspect(volume_id: &str, row: &DestroyLeaseRow) -> Self {
        Self {
            code: "NFS_LEASE_SUSPECT",
            message: format!(
                "NFS_LEASE_SUSPECT: volume {volume_id} has a suspect lease held by node {} at \
                 epoch {}; operator reconciliation is required before the volume can be destroyed",
                row.owner_node_id, row.epoch
            ),
        }
    }
}

/// Contract §4 rule 10 destroy precondition (D-CL1) over one live row.
///
/// * `fenced`/`suspect` refuse regardless of expiry: expiry never clears a
///   row that needs operator reconciliation (D-CL1 "Expiry, renewal, and
///   runtime enforcement").
/// * `handoff_prepared`/`handoff_active` refuse regardless of expiry: a
///   migration is in flight and the destination (or the still-owning source)
///   may hold the file open. A destination ticket that was already aborted
///   still leaves the source's `held` authority on the same row, so refusing
///   here covers both the in-flight and the stale-ticket cases.
/// * `held` refuses while unexpired — including when the holder is the node
///   the destroy would run on. The holder releases authority when its session
///   closes (best-effort at detach, mandatory before destroy); a release that
///   did not happen must not be papered over at accept time. The agent's
///   volume-delete path additionally releases its own cached claim and aborts
///   the destroy if that release is unconfirmed, but that is a second check
///   for the expiry window, not permission to ignore a live claim.
/// * expired `held` clears, per rule 10. The caller logs the reliance.
pub fn destroy_lease_gate(
    volume_id: &str,
    row: Option<DestroyLeaseRow>,
    now_unix_ms: i64,
) -> Result<DestroyLeaseClearance, DestroyLeaseRefusal> {
    let Some(row) = row else {
        return Ok(DestroyLeaseClearance::Absent);
    };
    match row.state {
        LeaseState::Fenced => Err(DestroyLeaseRefusal::fenced(volume_id, &row)),
        LeaseState::Suspect => Err(DestroyLeaseRefusal::suspect(volume_id, &row)),
        LeaseState::HandoffPrepared | LeaseState::HandoffActive => {
            Err(DestroyLeaseRefusal::handoff(volume_id, &row))
        }
        LeaseState::Held if row.expires_unix_ms <= now_unix_ms => {
            Ok(DestroyLeaseClearance::Expired)
        }
        LeaseState::Held => Err(DestroyLeaseRefusal::held(volume_id, &row)),
    }
}

#[derive(Debug, sqlx::FromRow)]
struct LeaseRow {
    volume_id: String,
    owner_node_id: String,
    epoch: i64,
    state: String,
    operation_id: String,
    purpose: String,
    acquired_unix_ms: i64,
    renewed_unix_ms: i64,
    expires_unix_ms: i64,
    handoff_destination_node_id: Option<String>,
    handoff_epoch: Option<i64>,
    handoff_operation_id: Option<String>,
    handoff_released_unix_ms: Option<i64>,
    violation_reason: Option<String>,
}

impl LeaseRow {
    fn into_lease(self) -> Result<Lease, VolumeLeaseError> {
        let volume_id =
            ResourceId::new(self.volume_id).map_err(|error| VolumeLeaseError::Corrupt {
                reason: format!("invalid stored volume_id: {error}"),
            })?;
        let owner_node_id =
            NodeId::new(self.owner_node_id).map_err(|error| VolumeLeaseError::Corrupt {
                reason: format!("invalid stored owner_node_id: {error}"),
            })?;
        let epoch = u64::try_from(self.epoch).map_err(|_| VolumeLeaseError::Corrupt {
            reason: format!("negative stored epoch {}", self.epoch),
        })?;
        let state =
            LeaseState::from_str(&self.state).map_err(|error| VolumeLeaseError::Corrupt {
                reason: error.to_string(),
            })?;
        let purpose =
            LeasePurpose::from_str(&self.purpose).map_err(|error| VolumeLeaseError::Corrupt {
                reason: error.to_string(),
            })?;
        let handoff_epoch = self
            .handoff_epoch
            .map(|value| {
                u64::try_from(value).map_err(|_| VolumeLeaseError::Corrupt {
                    reason: format!("negative stored handoff_epoch {value}"),
                })
            })
            .transpose()?;
        let handoff_destination_node_id = self
            .handoff_destination_node_id
            .map(|value| {
                NodeId::new(value).map_err(|error| VolumeLeaseError::Corrupt {
                    reason: format!("invalid stored handoff_destination_node_id: {error}"),
                })
            })
            .transpose()?;
        Ok(Lease {
            volume_id,
            owner_node_id,
            epoch,
            state,
            operation_id: self.operation_id,
            purpose,
            acquired_unix_ms: self.acquired_unix_ms,
            renewed_unix_ms: self.renewed_unix_ms,
            expires_unix_ms: self.expires_unix_ms,
            handoff_destination_node_id,
            handoff_epoch,
            handoff_operation_id: self.handoff_operation_id,
            handoff_released_unix_ms: self.handoff_released_unix_ms,
            violation_reason: self.violation_reason,
        })
    }
}

const SELECT_LIVE_LEASE_SQL: &str = r#"
SELECT
    volume_id,
    owner_node_id,
    epoch,
    state,
    operation_id,
    purpose,
    acquired_unix_ms,
    renewed_unix_ms,
    expires_unix_ms,
    handoff_destination_node_id,
    handoff_epoch,
    handoff_operation_id,
    handoff_released_unix_ms,
    violation_reason
FROM volume_lease
WHERE volume_id = ? AND released_unix_ms IS NULL
"#;

const EPOCH_CEILING_SQL: &str = r#"
SELECT
    COALESCE(MAX(epoch), 0) AS max_epoch,
    COALESCE(MAX(handoff_epoch), 0) AS max_handoff_epoch
FROM volume_lease
WHERE volume_id = ?
"#;

const INSERT_LEASE_SQL: &str = r#"
INSERT INTO volume_lease (
    volume_id,
    owner_node_id,
    epoch,
    state,
    operation_id,
    purpose,
    acquired_unix_ms,
    renewed_unix_ms,
    expires_unix_ms
)
VALUES (?, ?, ?, 'held', ?, ?, ?, ?, ?)
"#;

const RENEW_LEASE_SQL: &str = r#"
UPDATE volume_lease
SET renewed_unix_ms = ?, expires_unix_ms = ?
WHERE volume_id = ? AND released_unix_ms IS NULL AND epoch = ?
"#;

/// E09: the destination's first `write` acquire after a CP-internal handoff
/// activation promotes the completed handoff to the ordinary `held` state.
/// The contract's `handoff_active` row is a completed handoff owned by the
/// destination; leaving it in that state would make `verify_start_authority`
/// (which requires `held`) refuse every explicit restart of the migrated VM
/// forever. Promotion is guarded in the same `BEGIN IMMEDIATE` transaction as
/// the ownership check, so a third node can never promote.
const PROMOTE_HANDOFF_SQL: &str = r#"
UPDATE volume_lease
SET state = 'held', renewed_unix_ms = ?, expires_unix_ms = ?
WHERE volume_id = ? AND released_unix_ms IS NULL AND state = 'handoff_active'
    AND epoch = ? AND owner_node_id = ?
"#;

const PREPARE_HANDOFF_SQL: &str = r#"
UPDATE volume_lease
SET
    state = 'handoff_prepared',
    handoff_destination_node_id = ?,
    handoff_epoch = ?,
    handoff_operation_id = ?,
    handoff_prepared_unix_ms = ?,
    handoff_released_unix_ms = NULL,
    handoff_release_reason = NULL
WHERE volume_id = ? AND released_unix_ms IS NULL AND epoch = ?
"#;

const RELEASE_OWNER_SQL: &str = r#"
UPDATE volume_lease
SET
    state = ?,
    released_unix_ms = ?,
    release_reason = ?,
    handoff_released_unix_ms = ?,
    handoff_release_reason = ?
WHERE volume_id = ? AND released_unix_ms IS NULL AND owner_node_id = ? AND epoch = ?
"#;

const RELEASE_HANDOFF_TICKET_SQL: &str = r#"
UPDATE volume_lease
SET
    state = 'held',
    handoff_released_unix_ms = ?,
    handoff_release_reason = ?
WHERE volume_id = ? AND released_unix_ms IS NULL AND state = 'handoff_prepared'
    AND handoff_destination_node_id = ? AND handoff_epoch = ?
"#;

/// Owner-scoped variant: cleanup must never release a ticket that changed
/// owner between selection and update. Foreign/malformed owners are refused
/// before any query in `release_prepared_handoffs*`.
const RELEASE_OWNED_HANDOFF_TICKET_SQL: &str = r#"
UPDATE volume_lease
SET
    state = 'held',
    handoff_released_unix_ms = ?,
    handoff_release_reason = ?
WHERE volume_id = ? AND released_unix_ms IS NULL AND state = 'handoff_prepared'
    AND handoff_destination_node_id = ? AND handoff_epoch = ?
    AND handoff_operation_id = ?
"#;

const REPORT_WRITE_UNFENCED_SQL: &str = r#"
UPDATE volume_lease
SET
    state = 'suspect',
    violation_reason = ?
WHERE volume_id = ? AND released_unix_ms IS NULL
    AND owner_node_id = ? AND epoch = ?
"#;

const ACTIVATE_HANDOFF_SQL: &str = r#"
UPDATE volume_lease
SET
    owner_node_id = ?,
    epoch = ?,
    state = 'handoff_active',
    renewed_unix_ms = ?,
    expires_unix_ms = ?,
    handoff_destination_node_id = NULL,
    handoff_epoch = NULL,
    -- Review finding: `handoff_operation_id` is deliberately retained. It is
    -- not authority (state/owner/epoch govern), but it is the only durable
    -- provenance that this row was activated by that migration. Startup
    -- forward recovery must recognise an activation that committed before the
    -- crash; without it the ticket is unlinkable and D-CL2 rule 7 would
    -- terminalise a completed cutover. Inert everywhere else: prepare keys on
    -- `handoff_destination_node_id`, ticket release keys on
    -- destination+epoch, and the orphan sweep filters `handoff_prepared`.
    handoff_prepared_unix_ms = NULL,
    handoff_released_unix_ms = NULL,
    handoff_release_reason = NULL
WHERE volume_id = ? AND released_unix_ms IS NULL AND state = 'handoff_prepared'
    AND handoff_destination_node_id = ? AND handoff_epoch = ? AND handoff_released_unix_ms IS NULL
"#;

fn ensure_operation_id(operation_id: &str) -> Result<(), VolumeLeaseError> {
    if operation_id.trim().is_empty() {
        return Err(VolumeLeaseError::Invalid {
            reason: "operation_id must not be empty".into(),
        });
    }
    Ok(())
}

/// E09 review H4: adopt an existing same-destination ticket that predates
/// ticket ownership. A retry of the same handoff may claim the ticket it is
/// about to use, but only while the ticket is still live and aimed at this
/// destination.
const CLAIM_HANDOFF_OWNER_SQL: &str = r#"
UPDATE volume_lease
SET handoff_operation_id = ?
WHERE volume_id = ? AND released_unix_ms IS NULL AND state = 'handoff_prepared'
    AND handoff_destination_node_id = ? AND handoff_epoch = ?
    AND handoff_released_unix_ms IS NULL AND handoff_operation_id IS NULL
"#;

/// Prepare (or idempotently replay) one destination `E+1` ticket inside an
/// already-open `BEGIN IMMEDIATE` transaction.
///
/// Shared by the single-volume [`VolumeLeaseRepository::acquire`] path and
/// the atomic [`VolumeLeaseRepository::prepare_handoff_batch`] path so the
/// two can never drift: the batch is exactly N of these in one transaction.
async fn prepare_handoff_ticket_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    volume_id: &ResourceId,
    node_id: &NodeId,
    operation_id: &str,
    now_unix_ms: i64,
    mut lease: Lease,
) -> Result<Lease, VolumeLeaseError> {
    match lease.state {
        LeaseState::Fenced => {
            return Err(VolumeLeaseError::Fenced {
                volume_id: volume_id.to_string(),
                holder: lease.owner_node_id.to_string(),
                epoch: lease.epoch,
            });
        }
        LeaseState::Suspect => {
            return Err(VolumeLeaseError::Suspect {
                volume_id: volume_id.to_string(),
                holder: lease.owner_node_id.to_string(),
                epoch: lease.epoch,
            });
        }
        LeaseState::Held | LeaseState::HandoffPrepared => {}
        LeaseState::HandoffActive => {
            return Err(VolumeLeaseError::Held {
                volume_id: volume_id.to_string(),
                holder: lease.owner_node_id.to_string(),
                epoch: lease.epoch,
            });
        }
    }

    if lease.handoff_destination_node_id.as_ref() == Some(node_id)
        && lease.handoff_released_unix_ms.is_none()
    {
        // Same destination replay: keep the source's expiry untouched (the
        // source renews it).
        match lease.handoff_operation_id.clone() {
            // A different migration already owns this destination's ticket.
            // Never adopt it: two attempts sharing one ticket cannot release it
            // safely, and the losing attempt would keep a live claim it does
            // not own. Fail closed; owner-scoped cleanup has to run first.
            Some(owner) if owner != operation_id => {
                return Err(VolumeLeaseError::Held {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            Some(_) => {}
            // Ticket predates 0087: claim ownership while it is still live.
            None => {
                if let Some(epoch) = lease.handoff_epoch {
                    sqlx::query(CLAIM_HANDOFF_OWNER_SQL)
                        .bind(operation_id)
                        .bind(volume_id.as_str())
                        .bind(node_id.as_str())
                        .bind(i64::try_from(epoch).map_err(|_| VolumeLeaseError::Corrupt {
                            reason: "epoch does not fit the store".into(),
                        })?)
                        .execute(&mut **tx)
                        .await?;
                    lease.handoff_operation_id = Some(operation_id.to_string());
                }
            }
        }
        return Ok(lease);
    }
    if lease.state == LeaseState::HandoffPrepared {
        // A different destination already holds the one allowed ticket.
        return Err(VolumeLeaseError::Held {
            volume_id: volume_id.to_string(),
            holder: lease.owner_node_id.to_string(),
            epoch: lease.epoch,
        });
    }
    if lease.owner_node_id == *node_id {
        return Err(VolumeLeaseError::Invalid {
            reason: format!(
                "handoff destination must differ from the current holder of volume {volume_id}"
            ),
        });
    }
    let next_epoch = epoch_ceiling(tx, volume_id.as_str())
        .await?
        .saturating_add(1);
    let next_epoch = u64::try_from(next_epoch).map_err(|_| VolumeLeaseError::Corrupt {
        reason: "epoch counter overflowed".into(),
    })?;
    sqlx::query(PREPARE_HANDOFF_SQL)
        .bind(node_id.as_str())
        .bind(
            i64::try_from(next_epoch).map_err(|_| VolumeLeaseError::Corrupt {
                reason: "epoch does not fit the store".into(),
            })?,
        )
        .bind(operation_id)
        .bind(now_unix_ms)
        .bind(volume_id.as_str())
        .bind(
            i64::try_from(lease.epoch).map_err(|_| VolumeLeaseError::Corrupt {
                reason: "epoch does not fit the store".into(),
            })?,
        )
        .execute(&mut **tx)
        .await?;
    load_live(tx, volume_id.as_str())
        .await?
        .ok_or_else(|| VolumeLeaseError::Corrupt {
            reason: "prepared handoff was not readable in the same transaction".into(),
        })
}

async fn load_live(
    conn: &mut SqliteConnection,
    volume_id: &str,
) -> Result<Option<Lease>, VolumeLeaseError> {
    let row = sqlx::query_as::<_, LeaseRow>(SELECT_LIVE_LEASE_SQL)
        .bind(volume_id)
        .fetch_optional(&mut *conn)
        .await?;
    row.map(LeaseRow::into_lease).transpose()
}

async fn epoch_ceiling(
    conn: &mut SqliteConnection,
    volume_id: &str,
) -> Result<i64, VolumeLeaseError> {
    let (max_epoch, max_handoff_epoch): (i64, i64) = sqlx::query_as(EPOCH_CEILING_SQL)
        .bind(volume_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(max_epoch.max(max_handoff_epoch))
}

async fn ensure_parents(
    conn: &mut SqliteConnection,
    volume_id: &ResourceId,
    node_id: &NodeId,
) -> Result<(), VolumeLeaseError> {
    let volume_exists: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM volumes WHERE volume_id = ?")
            .bind(volume_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    if volume_exists.is_none() {
        return Err(VolumeLeaseError::NotFound {
            entity: "volume",
            id: volume_id.to_string(),
        });
    }
    let node_exists: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM nodes WHERE node_id = ? AND removed_at IS NULL")
            .bind(node_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
    if node_exists.is_none() {
        return Err(VolumeLeaseError::NotFound {
            entity: "node",
            id: node_id.to_string(),
        });
    }
    Ok(())
}

async fn ensure_not_deleting(
    conn: &mut SqliteConnection,
    volume_id: &ResourceId,
) -> Result<(), VolumeLeaseError> {
    let tombstoned: Option<String> = sqlx::query_scalar(
        "SELECT desired_status FROM volume_desired_state \
         WHERE volume_id = ? AND desired_status = 'Deleting'",
    )
    .bind(volume_id.as_str())
    .fetch_optional(&mut *conn)
    .await?;
    if tombstoned.is_some() {
        return Err(VolumeLeaseError::VolumeDeleting {
            volume_id: volume_id.to_string(),
        });
    }
    Ok(())
}

fn expires_at(now_unix_ms: i64) -> i64 {
    now_unix_ms.saturating_add(VOLUME_LEASE_TTL_MS)
}

#[derive(Clone)]
pub struct VolumeLeaseRepository {
    pool: StorePool,
}

impl VolumeLeaseRepository {
    pub fn new(pool: StorePool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &StorePool {
        &self.pool
    }

    /// Acquire or renew write authority, or prepare a handoff destination
    /// ticket.
    ///
    /// * No live claim -> a `held` grant at `max(epoch) + 1`.
    /// * Same owner, `held`/`handoff_prepared`/`handoff_active`, `write` ->
    ///   idempotent renewal at the same epoch (TTL extended).
    /// * Another owner while a claim is live -> [`VolumeLeaseError::Held`].
    /// * `handoff_prepare` on a `held` claim by another node -> a live
    ///   destination ticket at the next epoch, source still the writer.
    /// * `fenced`/`suspect` -> refuse.
    pub async fn acquire(
        &self,
        volume_id: &ResourceId,
        node_id: &NodeId,
        operation_id: &str,
        purpose: LeasePurpose,
        now_unix_ms: i64,
    ) -> Result<Lease, VolumeLeaseError> {
        ensure_operation_id(operation_id)?;
        // One `BEGIN IMMEDIATE` transaction serializes the two-node race in
        // the database: readers cannot both observe "no live claim".
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        ensure_parents(&mut tx, volume_id, node_id).await?;
        ensure_not_deleting(&mut tx, volume_id).await?;

        let live = load_live(&mut tx, volume_id.as_str()).await?;
        let lease = match live {
            None => {
                if purpose == LeasePurpose::HandoffPrepare {
                    return Err(VolumeLeaseError::Invalid {
                        reason: format!(
                            "handoff_prepare requires a live source claim on volume {volume_id}"
                        ),
                    });
                }
                let next_epoch = epoch_ceiling(&mut tx, volume_id.as_str())
                    .await?
                    .saturating_add(1);
                let next_epoch =
                    u64::try_from(next_epoch).map_err(|_| VolumeLeaseError::Corrupt {
                        reason: "epoch counter overflowed".into(),
                    })?;
                sqlx::query(INSERT_LEASE_SQL)
                    .bind(volume_id.as_str())
                    .bind(node_id.as_str())
                    .bind(
                        i64::try_from(next_epoch).map_err(|_| VolumeLeaseError::Corrupt {
                            reason: "epoch does not fit the store".into(),
                        })?,
                    )
                    .bind(operation_id)
                    .bind(purpose.as_str())
                    .bind(now_unix_ms)
                    .bind(now_unix_ms)
                    .bind(expires_at(now_unix_ms))
                    .execute(&mut *tx)
                    .await?;
                load_live(&mut tx, volume_id.as_str())
                    .await?
                    .ok_or_else(|| VolumeLeaseError::Corrupt {
                        reason: "inserted lease was not readable in the same transaction".into(),
                    })?
            }
            Some(mut lease) => {
                match lease.state {
                    LeaseState::Fenced => {
                        return Err(VolumeLeaseError::Fenced {
                            volume_id: volume_id.to_string(),
                            holder: lease.owner_node_id.to_string(),
                            epoch: lease.epoch,
                        });
                    }
                    LeaseState::Suspect => {
                        return Err(VolumeLeaseError::Suspect {
                            volume_id: volume_id.to_string(),
                            holder: lease.owner_node_id.to_string(),
                            epoch: lease.epoch,
                        });
                    }
                    LeaseState::Held | LeaseState::HandoffPrepared | LeaseState::HandoffActive => {}
                }

                match purpose {
                    LeasePurpose::Write => {
                        if lease.owner_node_id != *node_id {
                            return Err(VolumeLeaseError::Held {
                                volume_id: volume_id.to_string(),
                                holder: lease.owner_node_id.to_string(),
                                epoch: lease.epoch,
                            });
                        }
                        // E09: a completed CP-internal handoff is promoted to
                        // the ordinary `held` state by the destination's first
                        // write acquire. Everything else is the idempotent
                        // same-epoch renewal (expiry alone never loses
                        // authority to the owner).
                        let updated = if lease.state == LeaseState::HandoffActive {
                            sqlx::query(PROMOTE_HANDOFF_SQL)
                                .bind(now_unix_ms)
                                .bind(expires_at(now_unix_ms))
                                .bind(volume_id.as_str())
                                .bind(i64::try_from(lease.epoch).map_err(|_| {
                                    VolumeLeaseError::Corrupt {
                                        reason: "epoch does not fit the store".into(),
                                    }
                                })?)
                                .bind(node_id.as_str())
                                .execute(&mut *tx)
                                .await?
                        } else {
                            sqlx::query(RENEW_LEASE_SQL)
                                .bind(now_unix_ms)
                                .bind(expires_at(now_unix_ms))
                                .bind(volume_id.as_str())
                                .bind(i64::try_from(lease.epoch).map_err(|_| {
                                    VolumeLeaseError::Corrupt {
                                        reason: "epoch does not fit the store".into(),
                                    }
                                })?)
                                .execute(&mut *tx)
                                .await?
                        };
                        if updated.rows_affected() != 1 {
                            return Err(VolumeLeaseError::Corrupt {
                                reason: "live lease disappeared inside its own transaction".into(),
                            });
                        }
                        if lease.state == LeaseState::HandoffActive {
                            lease.state = LeaseState::Held;
                        }
                        lease.renewed_unix_ms = now_unix_ms;
                        lease.expires_unix_ms = expires_at(now_unix_ms);
                        lease
                    }
                    LeasePurpose::HandoffPrepare => {
                        prepare_handoff_ticket_tx(
                            &mut tx,
                            volume_id,
                            node_id,
                            operation_id,
                            now_unix_ms,
                            lease,
                        )
                        .await?
                    }
                }
            }
        };

        tx.commit().await?;
        Ok(lease.reported())
    }

    /// Commit a destination `E+1` ticket for every volume in one
    /// `BEGIN IMMEDIATE` transaction (ADR-033 §5 step 2).
    ///
    /// All-or-nothing is the point: a partial commit leaves live
    /// `handoff_prepared` rows behind that block the retry and, before this
    /// method existed, could only be cleaned up by guessing at the
    /// destination node. Every committed ticket names `operation_id`, so an
    /// abandoned migration's cleanup can target exactly its own rows.
    pub async fn prepare_handoff_batch(
        &self,
        volume_ids: &[ResourceId],
        node_id: &NodeId,
        operation_id: &str,
        now_unix_ms: i64,
    ) -> Result<Vec<Lease>, VolumeLeaseError> {
        ensure_operation_id(operation_id)?;
        if volume_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let mut prepared = Vec::with_capacity(volume_ids.len());
        let mut uniform_epoch: Option<u64> = None;
        for volume_id in volume_ids {
            ensure_parents(&mut tx, volume_id, node_id).await?;
            ensure_not_deleting(&mut tx, volume_id).await?;
            let live = load_live(&mut tx, volume_id.as_str()).await?;
            let lease = match live {
                None => {
                    return Err(VolumeLeaseError::Invalid {
                        reason: format!(
                            "handoff_prepare requires a live source claim on volume {volume_id}"
                        ),
                    });
                }
                Some(lease) => {
                    prepare_handoff_ticket_tx(
                        &mut tx,
                        volume_id,
                        node_id,
                        operation_id,
                        now_unix_ms,
                        lease,
                    )
                    .await?
                }
            };
            let ticket = lease.reported();
            let epoch = ticket
                .handoff_epoch
                .ok_or_else(|| VolumeLeaseError::Invalid {
                    reason: format!(
                    "MIGRATION_LEASE_CONFLICT: volume {volume_id} prepared without a handoff epoch"
                ),
                })?;
            if epoch == 0 {
                return Err(VolumeLeaseError::Invalid {
                    reason: format!(
                        "MIGRATION_LEASE_CONFLICT: volume {volume_id} prepared without a positive handoff epoch"
                    ),
                });
            }
            match uniform_epoch {
                Some(expected) if expected != epoch => {
                    return Err(VolumeLeaseError::Invalid {
                        reason: format!(
                            "MIGRATION_LEASE_CONFLICT: mixed handoff epochs (expected {expected}, volume {volume_id} prepared at {epoch}); rolling back the whole batch"
                        ),
                    });
                }
                Some(_) => {}
                None => uniform_epoch = Some(epoch),
            }
            prepared.push(ticket);
        }
        tx.commit().await?;
        Ok(prepared)
    }

    /// Release every live `handoff_prepared` ticket owned by
    /// `operation_id`. Used by pre-send rollback and by the timeout/reaper
    /// cleanup that has no live task left.
    pub async fn release_prepared_handoffs(
        &self,
        operation_id: &str,
        now_unix_ms: i64,
        reason: &str,
    ) -> Result<usize, VolumeLeaseError> {
        ensure_operation_id(operation_id)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            r#"SELECT volume_id, handoff_destination_node_id, handoff_epoch
               FROM volume_lease
               WHERE released_unix_ms IS NULL AND state = 'handoff_prepared'
                 AND handoff_released_unix_ms IS NULL
                 AND handoff_operation_id = ?"#,
        )
        .bind(operation_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut released = 0;
        for (volume_id, destination, epoch) in rows {
            let result = sqlx::query(RELEASE_OWNED_HANDOFF_TICKET_SQL)
                .bind(now_unix_ms)
                .bind(reason)
                .bind(&volume_id)
                .bind(&destination)
                .bind(epoch)
                .bind(operation_id)
                .execute(&mut *tx)
                .await?;
            released += usize::try_from(result.rows_affected()).unwrap_or(0);
        }
        tx.commit().await?;
        Ok(released)
    }

    /// Review finding: release the prepared handoffs of `operation_id` **only
    /// while no row of `migrations` for that operation is non-terminal**.
    ///
    /// The orphan sweep must not decide in one statement and release in
    /// another: a retry can reuse the operation id and prepare its ticket in
    /// between, and the release below is scoped only by operation id + state.
    /// The `NOT EXISTS` guard is part of the same `BEGIN IMMEDIATE`
    /// transaction, so the decision and the write cannot interleave.
    ///
    /// `terminal_phases` is the caller's terminality policy (`MigrationPhase`
    /// lives in the service crate); the placeholder list is generated, never
    /// interpolated from data.
    pub async fn release_prepared_handoffs_if_orphaned(
        &self,
        operation_id: &str,
        terminal_phases: &[&str],
        now_unix_ms: i64,
        reason: &str,
    ) -> Result<usize, VolumeLeaseError> {
        ensure_operation_id(operation_id)?;
        if terminal_phases.is_empty() {
            return Ok(0);
        }
        let placeholders = terminal_phases
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(", ");
        let orphan_sql = format!(
            r#"SELECT volume_id, handoff_destination_node_id, handoff_epoch
               FROM volume_lease
               WHERE released_unix_ms IS NULL AND state = 'handoff_prepared'
                 AND handoff_released_unix_ms IS NULL
                 AND handoff_operation_id = ?
                 AND NOT EXISTS (
                       SELECT 1 FROM migrations m
                        WHERE (m.destination_core_operation_id = ?
                               OR (m.operation_id = ?
                                   AND (m.phase NOT IN ({placeholders})
                                        OR COALESCE(m.migration_lane, 'legacy') != 'legacy')))
                 )"#
        );
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let mut query = sqlx::query_as::<_, (String, String, i64)>(sqlx::AssertSqlSafe(orphan_sql))
            .bind(operation_id)
            .bind(operation_id)
            .bind(operation_id);
        for phase in terminal_phases {
            query = query.bind(*phase);
        }
        let rows = query.fetch_all(&mut *tx).await?;
        let mut released = 0;
        for (volume_id, destination, epoch) in rows {
            let result = sqlx::query(RELEASE_OWNED_HANDOFF_TICKET_SQL)
                .bind(now_unix_ms)
                .bind(reason)
                .bind(&volume_id)
                .bind(&destination)
                .bind(epoch)
                .bind(operation_id)
                .execute(&mut *tx)
                .await?;
            released += usize::try_from(result.rows_affected()).unwrap_or(0);
        }
        tx.commit().await?;
        Ok(released)
    }

    /// Extend the TTL for the current authority at `epoch`. A different
    /// owner/epoch is [`VolumeLeaseError::Stale`]; no live claim (including a
    /// released authority) is [`VolumeLeaseError::Fenced`].
    pub async fn renew(
        &self,
        volume_id: &ResourceId,
        node_id: &NodeId,
        epoch: u64,
        now_unix_ms: i64,
    ) -> Result<Lease, VolumeLeaseError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        // Review R2-1: acquire already refuses the tombstone, but renew must
        // too. Destroy treats an expired `held` row as clear, so a holder that
        // still has a live open can otherwise renew after the dispatch read,
        // un-expire the row, and keep writing while the destroy unlinks the
        // backing file. Re-check inside this transaction, before extending the
        // TTL, so a renewal that lands in that window is refused.
        ensure_not_deleting(&mut tx, volume_id).await?;
        let mut lease = load_live(&mut tx, volume_id.as_str())
            .await?
            .ok_or_else(|| VolumeLeaseError::Fenced {
                volume_id: volume_id.to_string(),
                holder: node_id.to_string(),
                epoch,
            })?;
        match lease.state {
            LeaseState::Fenced => {
                return Err(VolumeLeaseError::Fenced {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            LeaseState::Suspect => {
                return Err(VolumeLeaseError::Suspect {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            LeaseState::Held | LeaseState::HandoffPrepared | LeaseState::HandoffActive => {}
        }
        if lease.owner_node_id != *node_id || lease.epoch != epoch {
            return Err(VolumeLeaseError::Stale {
                volume_id: volume_id.to_string(),
                expected: epoch,
                current: lease.epoch,
            });
        }
        // E09: a completed handoff converges to `held` on the destination's
        // first renewal as well (an agent may promote through either the
        // write acquire or the explicit renew path). Guarded on state, owner,
        // and epoch inside this transaction.
        let updated = if lease.state == LeaseState::HandoffActive {
            sqlx::query(PROMOTE_HANDOFF_SQL)
                .bind(now_unix_ms)
                .bind(expires_at(now_unix_ms))
                .bind(volume_id.as_str())
                .bind(
                    i64::try_from(lease.epoch).map_err(|_| VolumeLeaseError::Corrupt {
                        reason: "epoch does not fit the store".into(),
                    })?,
                )
                .bind(node_id.as_str())
                .execute(&mut *tx)
                .await?
        } else {
            sqlx::query(RENEW_LEASE_SQL)
                .bind(now_unix_ms)
                .bind(expires_at(now_unix_ms))
                .bind(volume_id.as_str())
                .bind(
                    i64::try_from(lease.epoch).map_err(|_| VolumeLeaseError::Corrupt {
                        reason: "epoch does not fit the store".into(),
                    })?,
                )
                .execute(&mut *tx)
                .await?
        };
        if updated.rows_affected() != 1 {
            return Err(VolumeLeaseError::Corrupt {
                reason: "live lease disappeared inside its own transaction".into(),
            });
        }
        if lease.state == LeaseState::HandoffActive {
            lease.state = LeaseState::Held;
        }
        lease.renewed_unix_ms = now_unix_ms;
        lease.expires_unix_ms = expires_at(now_unix_ms);
        tx.commit().await?;
        Ok(lease.reported())
    }

    /// Release authority. Missing claim is success (idempotent). A
    /// `handoff_prepared` destination releases only its ticket; the source
    /// keeps `held` at `E`. A source/`held`/`handoff_active` owner marks the
    /// row released; history is never deleted.
    pub async fn release(
        &self,
        volume_id: &ResourceId,
        node_id: &NodeId,
        epoch: u64,
        now_unix_ms: i64,
        reason: &str,
    ) -> Result<(), VolumeLeaseError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let Some(lease) = load_live(&mut tx, volume_id.as_str()).await? else {
            // Already released (or never leased): replay succeeds.
            return Ok(());
        };
        match lease.state {
            LeaseState::Fenced => {
                return Err(VolumeLeaseError::Fenced {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            LeaseState::Suspect => {
                return Err(VolumeLeaseError::Suspect {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            LeaseState::Held | LeaseState::HandoffPrepared | LeaseState::HandoffActive => {}
        }

        // Destination ticket release (or its idempotent replay).
        let is_ticket_holder = lease.handoff_destination_node_id.as_ref() == Some(node_id)
            && lease.handoff_epoch == Some(epoch);
        if is_ticket_holder {
            if lease.handoff_released_unix_ms.is_none() {
                let updated = sqlx::query(RELEASE_HANDOFF_TICKET_SQL)
                    .bind(now_unix_ms)
                    .bind(reason)
                    .bind(volume_id.as_str())
                    .bind(node_id.as_str())
                    .bind(i64::try_from(epoch).map_err(|_| VolumeLeaseError::Corrupt {
                        reason: "epoch does not fit the store".into(),
                    })?)
                    .execute(&mut *tx)
                    .await?;
                if updated.rows_affected() != 1 {
                    return Err(VolumeLeaseError::Corrupt {
                        reason: "live handoff ticket disappeared inside its own transaction".into(),
                    });
                }
            }
            tx.commit().await?;
            return Ok(());
        }

        if lease.owner_node_id != *node_id || lease.epoch != epoch {
            return Err(VolumeLeaseError::Stale {
                volume_id: volume_id.to_string(),
                expected: epoch,
                current: lease.epoch,
            });
        }

        // A released handoff_prepared source is recorded as having held write
        // authority at its epoch; the aborted ticket is retained for audit.
        let release_state = if lease.state == LeaseState::HandoffPrepared {
            LeaseState::Held
        } else {
            lease.state
        };
        let updated = sqlx::query(RELEASE_OWNER_SQL)
            .bind(release_state.as_str())
            .bind(now_unix_ms)
            .bind(reason)
            .bind(lease.handoff_released_unix_ms.or_else(|| {
                lease
                    .handoff_destination_node_id
                    .as_ref()
                    .map(|_| now_unix_ms)
            }))
            .bind(lease.handoff_destination_node_id.as_ref().map(|_| reason))
            .bind(volume_id.as_str())
            .bind(node_id.as_str())
            .bind(
                i64::try_from(lease.epoch).map_err(|_| VolumeLeaseError::Corrupt {
                    reason: "epoch does not fit the store".into(),
                })?,
            )
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() != 1 {
            return Err(VolumeLeaseError::Corrupt {
                reason: "live lease disappeared inside its own transaction".into(),
            });
        }
        tx.commit().await?;
        Ok(())
    }

    /// Durably fail a volume closed after its holder reports that it could
    /// neither pause nor stop the VMs writing it (D-CL1 rule 3).
    ///
    /// Only the live row's owner at `epoch` may report. The row moves to the
    /// existing `suspect` state (already defined as "authority is not
    /// trustworthy; refuse everything until operator reconciliation") and the
    /// durable `violation_reason` records `<kind>: <reason>`. Owner, epoch,
    /// and expiry are deliberately kept so the evidence survives; nothing is
    /// released or handed over.
    ///
    /// * No live row -> [`VolumeLeaseError::Fenced`] (same as a stale renew).
    /// * Live row owned by another node or at another epoch ->
    ///   [`VolumeLeaseError::Stale`]; another holder's row is never mutated.
    /// * Already `suspect` with the same violation -> `Ok(false)`; a replay
    ///   writes nothing and does not emit a second operator signal.
    /// * Otherwise -> `Ok(true)` after the durable update.
    ///
    /// `now_unix_ms` is part of the service boundary's clock contract but is
    /// intentionally not written: this transition is a closure, not a
    /// renewal, and it must not extend the lease.
    pub async fn report_write_unfenced(
        &self,
        volume_id: &ResourceId,
        node_id: &NodeId,
        epoch: u64,
        kind: &str,
        reason: &str,
        _now_unix_ms: i64,
    ) -> Result<bool, VolumeLeaseError> {
        let kind = kind.trim();
        if kind.is_empty() {
            return Err(VolumeLeaseError::Invalid {
                reason: "violation kind must not be empty".into(),
            });
        }
        let violation_reason = format!("{kind}: {}", reason.trim());

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let Some(lease) = load_live(&mut tx, volume_id.as_str()).await? else {
            return Err(VolumeLeaseError::Fenced {
                volume_id: volume_id.to_string(),
                holder: node_id.to_string(),
                epoch,
            });
        };
        if lease.owner_node_id != *node_id || lease.epoch != epoch {
            return Err(VolumeLeaseError::Stale {
                volume_id: volume_id.to_string(),
                expected: epoch,
                current: lease.epoch,
            });
        }
        if lease.state == LeaseState::Suspect
            && lease.violation_reason.as_deref() == Some(violation_reason.as_str())
        {
            return Ok(false);
        }
        let updated = sqlx::query(REPORT_WRITE_UNFENCED_SQL)
            .bind(&violation_reason)
            .bind(volume_id.as_str())
            .bind(node_id.as_str())
            .bind(i64::try_from(epoch).map_err(|_| VolumeLeaseError::Corrupt {
                reason: "epoch does not fit the store".into(),
            })?)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() != 1 {
            return Err(VolumeLeaseError::Corrupt {
                reason: "live lease disappeared inside its own violation report".into(),
            });
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Promote the prepared destination to the writer. Only from
    /// `handoff_prepared`, only the ticket holder, only at `handoff_epoch`,
    /// and only with positive evidence that the source stopped.
    ///
    /// **Control-plane-internal only.** This is the cutover primitive the E09
    /// orchestrator will call after it has verified from its own observed state
    /// that the source VM is paused/stopped, or after a recorded BMC/PDU fence.
    /// `source_confirmed_stopped` is the control plane's own assertion about
    /// the source, *never* a value supplied by the destination agent. No gRPC
    /// surface may expose this method or accept that boolean from a peer: a
    /// destination self-declaring its source stopped would be a split-brain
    /// grant. The agent-facing lease RPCs are acquire/renew/release/get only.
    pub async fn activate(
        &self,
        volume_id: &ResourceId,
        destination_node: &NodeId,
        epoch: u64,
        source_confirmed_stopped: bool,
        now_unix_ms: i64,
    ) -> Result<Lease, VolumeLeaseError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let Some(lease) = load_live(&mut tx, volume_id.as_str()).await? else {
            return Err(VolumeLeaseError::NotPrepared {
                volume_id: volume_id.to_string(),
            });
        };
        match lease.state {
            LeaseState::Fenced => {
                return Err(VolumeLeaseError::Fenced {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            LeaseState::Suspect => {
                return Err(VolumeLeaseError::Suspect {
                    volume_id: volume_id.to_string(),
                    holder: lease.owner_node_id.to_string(),
                    epoch: lease.epoch,
                });
            }
            LeaseState::Held | LeaseState::HandoffActive => {
                return Err(VolumeLeaseError::NotPrepared {
                    volume_id: volume_id.to_string(),
                });
            }
            LeaseState::HandoffPrepared => {}
        }
        if lease.handoff_destination_node_id.as_ref() != Some(destination_node) {
            return Err(VolumeLeaseError::NotDestination {
                volume_id: volume_id.to_string(),
                node: destination_node.to_string(),
            });
        }
        if lease.handoff_epoch != Some(epoch) {
            return Err(VolumeLeaseError::Stale {
                volume_id: volume_id.to_string(),
                expected: epoch,
                current: lease.handoff_epoch.unwrap_or(lease.epoch),
            });
        }
        if !source_confirmed_stopped {
            return Err(VolumeLeaseError::SourceNotStopped {
                volume_id: volume_id.to_string(),
            });
        }
        let updated = sqlx::query(ACTIVATE_HANDOFF_SQL)
            .bind(destination_node.as_str())
            .bind(i64::try_from(epoch).map_err(|_| VolumeLeaseError::Corrupt {
                reason: "epoch does not fit the store".into(),
            })?)
            .bind(now_unix_ms)
            .bind(expires_at(now_unix_ms))
            .bind(volume_id.as_str())
            .bind(destination_node.as_str())
            .bind(i64::try_from(epoch).map_err(|_| VolumeLeaseError::Corrupt {
                reason: "epoch does not fit the store".into(),
            })?)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() != 1 {
            return Err(VolumeLeaseError::Corrupt {
                reason: "live handoff ticket disappeared inside its own transaction".into(),
            });
        }
        let activated = load_live(&mut tx, volume_id.as_str())
            .await?
            .ok_or_else(|| VolumeLeaseError::Corrupt {
                reason: "activated lease was not readable in the same transaction".into(),
            })?;
        tx.commit().await?;
        Ok(activated.reported())
    }

    /// Operator reconciliation: clear a `suspect`/`fenced` row after a human
    /// has inspected the export, and record the decision durably.
    ///
    /// This is the ONLY transition that clears `suspect`/`fenced`, and it is
    /// deliberately narrow and evidence-bearing:
    ///
    /// * only `suspect` and `fenced` rows are eligible; a healthy `held` /
    ///   handoff row is refused (`NFS_FORCE_RELEASE_REFUSED`). Fail closed:
    ///   an operator cannot use this as an ordinary release or to steal a
    ///   live writer's authority;
    /// * the caller must name the holder + epoch it inspected. A different
    ///   live row (`Stale`) or a vanished row (`Fenced`) is refused, so a
    ///   stale operator command cannot clear a newer claim;
    /// * `operator` and `reason` are required and non-empty. They are joined
    ///   into `release_reason`, the durable row evidence the Admin API and
    ///   audit trail carry;
    /// * an idempotent replay of the same cleared row is a no-op success
    ///   (`Ok(false)`), like the other release paths.
    ///
    /// [`Self::force_release_with_audit`] enqueues the CP audit outbox row
    /// inside this method's own transaction so the mutation and its evidence
    /// share one commit; the bare `force_release` is the un-audited store API
    /// used by store tests and non-HTTP callers.
    pub async fn force_release(
        &self,
        volume_id: &ResourceId,
        operator: &str,
        reason: &str,
        expected_node_id: &NodeId,
        expected_epoch: u64,
        now_unix_ms: i64,
    ) -> Result<bool, VolumeLeaseError> {
        self.force_release_with_audit(
            volume_id,
            operator,
            reason,
            expected_node_id,
            expected_epoch,
            now_unix_ms,
            None,
        )
        .await
    }

    /// Audited form of [`Self::force_release`]: an optional audit outbox row
    /// is enqueued inside the same `BEGIN IMMEDIATE` transaction as the lease
    /// clear (including idempotent replays), and rolled back with it if the
    /// enqueue fails.
    #[allow(clippy::too_many_arguments)]
    pub async fn force_release_with_audit(
        &self,
        volume_id: &ResourceId,
        operator: &str,
        reason: &str,
        expected_node_id: &NodeId,
        expected_epoch: u64,
        now_unix_ms: i64,
        audit: Option<&crate::audit_outbox::AuditOutboxInsert>,
    ) -> Result<bool, VolumeLeaseError> {
        let operator = operator.trim();
        let reason = reason.trim();
        if operator.is_empty() {
            return Err(VolumeLeaseError::Invalid {
                reason: "NFS_FORCE_RELEASE_REFUSED: operator must not be empty".into(),
            });
        }
        if reason.is_empty() {
            return Err(VolumeLeaseError::Invalid {
                reason: "NFS_FORCE_RELEASE_REFUSED: reason must not be empty".into(),
            });
        }
        let evidence = format!("operator-force-release: {operator}: {reason}");
        let evidence: String = evidence.chars().take(1024).collect();

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE;").await?;
        let Some(lease) = load_live(&mut tx, volume_id.as_str()).await? else {
            // Already released/cleared: replay succeeds. This is the same
            // idempotent-release contract as `release`; commit the evidence
            // row in this transaction as well so every admin call lands in
            // the outbox atomically.
            if let Some(audit) = audit {
                crate::audit_outbox::enqueue_adopted_row(&mut tx, audit).await?;
            }
            tx.commit().await?;
            return Ok(false);
        };
        if lease.owner_node_id != *expected_node_id || lease.epoch != expected_epoch {
            return Err(VolumeLeaseError::Stale {
                volume_id: volume_id.to_string(),
                expected: expected_epoch,
                current: lease.epoch,
            });
        }
        if !matches!(lease.state, LeaseState::Suspect | LeaseState::Fenced) {
            return Err(VolumeLeaseError::Invalid {
                reason: format!(
                    "NFS_FORCE_RELEASE_REFUSED: volume {volume_id} is {} at epoch {}; only \
                     suspect/fenced rows may be force-released",
                    lease.state.as_str(),
                    lease.epoch
                ),
            });
        }
        let updated = sqlx::query(
            "UPDATE volume_lease SET state=?, released_unix_ms=?, release_reason=? \
             WHERE volume_id=? AND released_unix_ms IS NULL AND owner_node_id=? AND epoch=? \
             AND state IN ('suspect','fenced')",
        )
        .bind(lease.state.as_str())
        .bind(now_unix_ms)
        .bind(&evidence)
        .bind(volume_id.as_str())
        .bind(expected_node_id.as_str())
        .bind(
            i64::try_from(expected_epoch).map_err(|_| VolumeLeaseError::Corrupt {
                reason: "epoch does not fit the store".into(),
            })?,
        )
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(VolumeLeaseError::Corrupt {
                reason: "live suspect/fenced lease disappeared inside its own reconciliation"
                    .into(),
            });
        }
        if let Some(audit) = audit {
            crate::audit_outbox::enqueue_adopted_row(&mut tx, audit).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// P7-5: read-only preflight proving the current source claims on all
    /// attached volumes can produce one uniform positive `E+1` handoff epoch.
    ///
    /// Runs in a read transaction and mutates nothing. It mirrors the
    /// admission rules of [`Self::prepare_handoff_batch`] so a mismatch,
    /// unavailable source claim, fenced/suspect lease, or a ticket owned by a
    /// different operation refuses synchronously before any migration row,
    /// ticket, or dispatch exists. The persisted epoch is then enforced
    /// transactionally by `prepare_handoff_batch` and the service's defensive
    /// post-commit check.
    pub async fn preflight_uniform_handoff(
        &self,
        volume_ids: &[ResourceId],
        source_node_id: &NodeId,
        destination_node_id: &NodeId,
        operation_id: Option<&str>,
    ) -> Result<u64, VolumeLeaseError> {
        if volume_ids.is_empty() {
            // A diskless VM has no lease row to fence; E+1 from base epoch 0
            // is 1. The persisted fence stays positive and uniform.
            return Ok(1);
        }
        if source_node_id == destination_node_id {
            return Err(VolumeLeaseError::Invalid {
                reason: "handoff destination must differ from the current holder".into(),
            });
        }
        let mut tx = self.pool.begin_with("BEGIN;").await?;
        let mut uniform: Option<u64> = None;
        for volume_id in volume_ids {
            ensure_parents(&mut tx, volume_id, destination_node_id).await?;
            ensure_not_deleting(&mut tx, volume_id).await?;
            let Some(lease) = load_live(&mut tx, volume_id.as_str()).await? else {
                return Err(VolumeLeaseError::Invalid {
                    reason: format!(
                        "MIGRATION_LEASE_CONFLICT: handoff_prepare requires a live source claim on volume {volume_id}"
                    ),
                });
            };
            match lease.state {
                LeaseState::Fenced => {
                    return Err(VolumeLeaseError::Fenced {
                        volume_id: volume_id.to_string(),
                        holder: lease.owner_node_id.to_string(),
                        epoch: lease.epoch,
                    });
                }
                LeaseState::Suspect => {
                    return Err(VolumeLeaseError::Suspect {
                        volume_id: volume_id.to_string(),
                        holder: lease.owner_node_id.to_string(),
                        epoch: lease.epoch,
                    });
                }
                LeaseState::HandoffActive => {
                    return Err(VolumeLeaseError::Held {
                        volume_id: volume_id.to_string(),
                        holder: lease.owner_node_id.to_string(),
                        epoch: lease.epoch,
                    });
                }
                LeaseState::Held => {
                    if lease.owner_node_id != *source_node_id {
                        return Err(VolumeLeaseError::Held {
                            volume_id: volume_id.to_string(),
                            holder: lease.owner_node_id.to_string(),
                            epoch: lease.epoch,
                        });
                    }
                    let next = epoch_ceiling(&mut tx, volume_id.as_str())
                        .await?
                        .saturating_add(1);
                    let next = u64::try_from(next).map_err(|_| VolumeLeaseError::Corrupt {
                        reason: "epoch counter overflowed".into(),
                    })?;
                    if next == 0 {
                        return Err(VolumeLeaseError::Invalid {
                            reason: format!(
                                "MIGRATION_LEASE_CONFLICT: volume {volume_id} has no positive E+1"
                            ),
                        });
                    }
                    match uniform {
                        Some(expected) if expected != next => {
                            return Err(VolumeLeaseError::Invalid {
                                reason: format!(
                                    "MIGRATION_LEASE_CONFLICT: mixed handoff epochs (expected {expected}, volume {volume_id} would prepare at {next})"
                                ),
                            });
                        }
                        Some(_) => {}
                        None => uniform = Some(next),
                    }
                }
                LeaseState::HandoffPrepared => {
                    if lease.owner_node_id != *source_node_id {
                        return Err(VolumeLeaseError::Held {
                            volume_id: volume_id.to_string(),
                            holder: lease.owner_node_id.to_string(),
                            epoch: lease.epoch,
                        });
                    }
                    if lease.handoff_released_unix_ms.is_some()
                        || lease.handoff_destination_node_id.as_ref() != Some(destination_node_id)
                    {
                        return Err(VolumeLeaseError::Held {
                            volume_id: volume_id.to_string(),
                            holder: lease.owner_node_id.to_string(),
                            epoch: lease.epoch,
                        });
                    }
                    match lease.handoff_operation_id.as_deref() {
                        Some(owner) if operation_id != Some(owner) => {
                            return Err(VolumeLeaseError::Held {
                                volume_id: volume_id.to_string(),
                                holder: lease.owner_node_id.to_string(),
                                epoch: lease.epoch,
                            });
                        }
                        _ => {}
                    }
                    let epoch = lease
                        .handoff_epoch
                        .filter(|epoch| *epoch > 0)
                        .ok_or_else(|| VolumeLeaseError::Invalid {
                            reason: format!(
                                "MIGRATION_LEASE_CONFLICT: volume {volume_id} has no positive prepared handoff epoch"
                            ),
                        })?;
                    match uniform {
                        Some(expected) if expected != epoch => {
                            return Err(VolumeLeaseError::Invalid {
                                reason: format!(
                                    "MIGRATION_LEASE_CONFLICT: mixed handoff epochs (expected {expected}, volume {volume_id} prepared at {epoch})"
                                ),
                            });
                        }
                        Some(_) => {}
                        None => uniform = Some(epoch),
                    }
                }
            }
        }
        tx.commit().await?;
        uniform.ok_or_else(|| VolumeLeaseError::Invalid {
            reason: "MIGRATION_LEASE_CONFLICT: no uniform handoff epoch was established".into(),
        })
    }

    /// The live claim for a volume, or `None` when the volume is `free`
    /// (never leased or released). Released rows are history, not authority.
    pub async fn get(&self, volume_id: &ResourceId) -> Result<Option<Lease>, VolumeLeaseError> {
        let mut conn = self.pool.acquire().await?;
        Ok(load_live(&mut conn, volume_id.as_str())
            .await?
            .map(Lease::reported))
    }
}

#[cfg(test)]
mod tests {
    //! Store-level lease rules. Activation tests here exercise the
    //! control-plane-internal cutover primitive directly; they do not imply an
    //! agent RPC. The public proto service has no activate method by design.
    use super::*;
    use crate::test_util::TestDb;

    fn volume(id: &str) -> ResourceId {
        ResourceId::new(id).expect("valid volume id")
    }

    fn node(id: &str) -> NodeId {
        NodeId::new(id).expect("valid node id")
    }

    async fn seed_node(pool: &StorePool, id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(id)
            .bind(format!("host-{id}"))
            .bind(format!("node-{id}"))
            .execute(pool)
            .await
            .expect("seed node");
    }

    async fn seed_volume(pool: &StorePool, id: &str) {
        sqlx::query(
            "INSERT INTO volumes (volume_id, display_name, capacity_bytes) VALUES (?, ?, ?)",
        )
        .bind(id)
        .bind(format!("volume-{id}"))
        .bind(1_048_576_i64)
        .execute(pool)
        .await
        .expect("seed volume");
    }

    async fn seed_volume_status(pool: &StorePool, id: &str, status: &str) {
        sqlx::query(
            "INSERT INTO volume_desired_state (volume_id, desired_generation, desired_status) \
             VALUES (?, 1, ?)",
        )
        .bind(id)
        .bind(status)
        .execute(pool)
        .await
        .expect("seed volume desired state");
    }

    /// Temp-file SQLite pool with the production pragma profile. An in-memory
    /// database cannot express the cross-connection `BEGIN IMMEDIATE` lock the
    /// two-node race test pins.
    async fn race_pool() -> (tempfile::TempDir, StorePool) {
        use std::str::FromStr as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}", dir.path().join("lease.db").display());
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
            .expect("sqlite options")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(8)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_with(options)
            .await
            .expect("pool");
        crate::run_migrations(&pool, None)
            .await
            .expect("migrations");
        (dir, pool)
    }

    async fn live_count(pool: &StorePool, volume_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM volume_lease WHERE volume_id = ? AND released_unix_ms IS NULL",
        )
        .bind(volume_id)
        .fetch_one(pool)
        .await
        .expect("count live")
    }

    async fn history_count(pool: &StorePool, volume_id: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM volume_lease WHERE volume_id = ?")
            .bind(volume_id)
            .fetch_one(pool)
            .await
            .expect("count history")
    }

    #[tokio::test]
    async fn fresh_acquire_is_epoch_one_and_released_epochs_are_never_reused() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let first = repo
            .acquire(
                &volume("vol-1"),
                &node("node-a"),
                "op-1",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("first acquire");
        assert_eq!(first.epoch, 1);
        assert_eq!(first.state, LeaseState::Held);
        assert_eq!(first.owner_node_id, node("node-a"));
        assert_eq!(first.expires_unix_ms, 1_000 + VOLUME_LEASE_TTL_MS);

        repo.release(&volume("vol-1"), &node("node-a"), 1, 1_100, "detach")
            .await
            .expect("release");
        assert!(repo.get(&volume("vol-1")).await.expect("get").is_none());

        let second = repo
            .acquire(
                &volume("vol-1"),
                &node("node-a"),
                "op-2",
                LeasePurpose::Write,
                2_000,
            )
            .await
            .expect("second acquire");
        assert_eq!(second.epoch, 2, "a released epoch is never reused");

        repo.release(&volume("vol-1"), &node("node-a"), 2, 2_100, "detach")
            .await
            .expect("release second");

        let third = repo
            .acquire(
                &volume("vol-1"),
                &node("node-b"),
                "op-3",
                LeasePurpose::Write,
                3_000,
            )
            .await
            .expect("third acquire");
        assert_eq!(third.epoch, 3);
        assert_eq!(third.owner_node_id, node("node-b"));
        assert_eq!(
            history_count(&db.pool, "vol-1").await,
            3,
            "released rows are retained for audit"
        );
    }

    #[tokio::test]
    async fn same_owner_acquire_renews_the_same_epoch_and_extends_expiry() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let first = repo
            .acquire(
                &volume("vol-1"),
                &node("node-a"),
                "op-1",
                LeasePurpose::Write,
                10_000,
            )
            .await
            .expect("acquire");
        let renewed = repo
            .acquire(
                &volume("vol-1"),
                &node("node-a"),
                "op-renew",
                LeasePurpose::Write,
                12_000,
            )
            .await
            .expect("renewal acquire");

        assert_eq!(renewed.epoch, first.epoch, "renewal must not bump");
        assert_eq!(renewed.acquired_unix_ms, first.acquired_unix_ms);
        assert_eq!(renewed.renewed_unix_ms, 12_000);
        assert_eq!(renewed.expires_unix_ms, 12_000 + VOLUME_LEASE_TTL_MS);
        assert_eq!(history_count(&db.pool, "vol-1").await, 1);
    }

    #[tokio::test]
    async fn acquire_refuses_a_volume_tombstoned_for_deletion() {
        // Review B2: the destroy accept gate writes the `Deleting` tombstone in
        // a different transaction from dispatch's lease read. Acquisition must
        // re-check the tombstone inside its own `BEGIN IMMEDIATE` transaction,
        // otherwise a second node can lease (and write) a volume another node
        // is about to unlink.
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-del").await;
        seed_volume_status(&db.pool, "vol-del", "Deleting").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let error = repo
            .acquire(
                &volume("vol-del"),
                &node("node-b"),
                "op-late",
                LeasePurpose::Write,
                5_000,
            )
            .await
            .expect_err("a tombstoned volume must not grant write authority");
        match error {
            VolumeLeaseError::VolumeDeleting { volume_id } => assert_eq!(volume_id, "vol-del"),
            other => panic!("expected NFS_VOLUME_DELETING, got {other:?}"),
        }
        assert_eq!(live_count(&db.pool, "vol-del").await, 0);
        assert_eq!(history_count(&db.pool, "vol-del").await, 0);
    }

    #[tokio::test]
    async fn deletion_tombstone_also_refuses_the_current_holders_next_acquire() {
        // Expiry is not authority: once the accept gate has tombstoned the
        // volume (only possible after the live lease gate cleared), a lapsed
        // holder must not be able to resurrect the grant by acquiring again.
        // (R2-1: the direct `renew` path is covered separately below.)
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_volume(&db.pool, "vol-renew-del").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());
        repo.acquire(
            &volume("vol-renew-del"),
            &node("node-a"),
            "op-1",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("initial acquire");
        seed_volume_status(&db.pool, "vol-renew-del", "Deleting").await;

        let error = repo
            .acquire(
                &volume("vol-renew-del"),
                &node("node-a"),
                "op-2",
                LeasePurpose::Write,
                2_000,
            )
            .await
            .expect_err("a re-acquire after the tombstone must be refused");
        assert!(matches!(error, VolumeLeaseError::VolumeDeleting { .. }));
        let live = repo
            .get(&volume("vol-renew-del"))
            .await
            .expect("get")
            .expect("the old row is history, not cleared by the refusal");
        assert_eq!(live.expires_unix_ms, 1_000 + VOLUME_LEASE_TTL_MS);
    }

    #[tokio::test]
    async fn renew_refuses_a_volume_tombstoned_for_deletion() {
        // Review R2-1: `renew` is a separate RPC and must read the same
        // `Deleting` tombstone inside its own `BEGIN IMMEDIATE` transaction.
        // The holder can still have a live open and a running renewer after
        // its lease expired; without this check it un-expires the row.
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_volume(&db.pool, "vol-renew-direct").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());
        let lease = repo
            .acquire(
                &volume("vol-renew-direct"),
                &node("node-a"),
                "op-1",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("initial acquire");
        seed_volume_status(&db.pool, "vol-renew-direct", "Deleting").await;

        let error = repo
            .renew(
                &volume("vol-renew-direct"),
                &node("node-a"),
                lease.epoch,
                2_000,
            )
            .await
            .expect_err("renew must refuse a tombstoned volume");
        match error {
            VolumeLeaseError::VolumeDeleting { volume_id } => {
                assert_eq!(volume_id, "vol-renew-direct")
            }
            other => panic!("expected NFS_VOLUME_DELETING, got {other:?}"),
        }
        let live = repo
            .get(&volume("vol-renew-direct"))
            .await
            .expect("get")
            .expect("the live row is not cleared by the refusal");
        assert_eq!(
            live.expires_unix_ms,
            1_000 + VOLUME_LEASE_TTL_MS,
            "a refused renew must not extend the TTL"
        );
    }

    #[tokio::test]
    async fn late_renew_cannot_undo_a_destroy_dispatch_that_cleared_an_expired_lease() {
        // Review R2-1 interleaving: dispatch reads the live row, sees an
        // expired `held` lease, and treats it as clear. A renew that commits
        // after that read must not resurrect authority. Model the order
        // explicitly: acquire -> expire -> dispatch gate -> tombstone -> renew.
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_volume(&db.pool, "vol-renew-window").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());
        let lease = repo
            .acquire(
                &volume("vol-renew-window"),
                &node("node-a"),
                "op-1",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("initial acquire");

        let expired_at = 1_000 + VOLUME_LEASE_TTL_MS + 1;
        let row = repo
            .get(&volume("vol-renew-window"))
            .await
            .expect("get")
            .expect("live row");
        assert_eq!(
            destroy_lease_gate(
                "vol-renew-window",
                Some(DestroyLeaseRow::from(&row)),
                expired_at
            ),
            Ok(DestroyLeaseClearance::Expired),
            "dispatch clears an expired held lease"
        );

        // The BFF accept gate commits the tombstone; the holder's renew then
        // lands in the dispatch-to-unlink window.
        seed_volume_status(&db.pool, "vol-renew-window", "Deleting").await;
        let error = repo
            .renew(
                &volume("vol-renew-window"),
                &node("node-a"),
                lease.epoch,
                expired_at + 1,
            )
            .await
            .expect_err("the late renew must be refused");
        assert!(matches!(error, VolumeLeaseError::VolumeDeleting { .. }));

        let after = repo
            .get(&volume("vol-renew-window"))
            .await
            .expect("get")
            .expect("live row");
        assert_eq!(
            after.expires_unix_ms,
            1_000 + VOLUME_LEASE_TTL_MS,
            "the refused renew leaves the row expired"
        );
        assert_eq!(
            destroy_lease_gate(
                "vol-renew-window",
                Some(DestroyLeaseRow::from(&after)),
                expired_at + 1
            ),
            Ok(DestroyLeaseClearance::Expired),
            "the destroy dispatch still sees a clear lease after the refused renew"
        );
    }

    #[tokio::test]
    async fn two_nodes_race_and_exactly_one_wins() {
        let (_dir, pool) = race_pool().await;
        seed_node(&pool, "node-a").await;
        seed_node(&pool, "node-b").await;
        seed_volume(&pool, "vol-race").await;

        let repo_a = VolumeLeaseRepository::new(pool.clone());
        let repo_b = VolumeLeaseRepository::new(pool.clone());
        let a = tokio::spawn(async move {
            repo_a
                .acquire(
                    &volume("vol-race"),
                    &node("node-a"),
                    "op-a",
                    LeasePurpose::Write,
                    5_000,
                )
                .await
        });
        let b = tokio::spawn(async move {
            repo_b
                .acquire(
                    &volume("vol-race"),
                    &node("node-b"),
                    "op-b",
                    LeasePurpose::Write,
                    5_000,
                )
                .await
        });
        let (a, b) = (a.await.expect("join a"), b.await.expect("join b"));

        let winners = [&a, &b].iter().filter(|result| result.is_ok()).count();
        assert_eq!(winners, 1, "the database must serialize the two-node race");
        let loser = if a.is_err() { &a } else { &b };
        match loser {
            Err(VolumeLeaseError::Held { epoch, .. }) => assert_eq!(*epoch, 1),
            other => panic!("loser must be NFS_LEASE_HELD, got {other:?}"),
        }
        let winner_epoch = if let Ok(lease) = &a {
            lease.epoch
        } else {
            b.as_ref().expect("winner").epoch
        };
        assert_eq!(winner_epoch, 1);
        assert_eq!(live_count(&pool, "vol-race").await, 1);
    }

    #[tokio::test]
    async fn expiry_alone_never_transfers_authority() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            10_000,
        )
        .await
        .expect("acquire a");

        let error = repo
            .acquire(
                &volume("vol-1"),
                &node("node-b"),
                "op-b",
                LeasePurpose::Write,
                10_000 + VOLUME_LEASE_TTL_MS + 60_000,
            )
            .await
            .expect_err("expiry alone must not free the volume");
        assert!(
            matches!(
                error,
                VolumeLeaseError::Held { ref holder, epoch: 1, .. } if holder == "node-a"
            ),
            "{error:?}"
        );
        assert_eq!(live_count(&db.pool, "vol-1").await, 1);
    }

    #[tokio::test]
    async fn handoff_prepare_grants_a_non_writable_ticket_and_activation_switches_the_writer() {
        let db = TestDb::new().await;
        for id in ["node-src", "node-dst", "node-third"] {
            seed_node(&db.pool, id).await;
        }
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let source = repo
            .acquire(
                &volume("vol-1"),
                &node("node-src"),
                "op-src",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("source acquire");
        assert_eq!(source.epoch, 1);

        let prepared = repo
            .acquire(
                &volume("vol-1"),
                &node("node-dst"),
                "op-dst",
                LeasePurpose::HandoffPrepare,
                1_100,
            )
            .await
            .expect("prepare ticket");
        assert_eq!(prepared.state, LeaseState::HandoffPrepared);
        assert_eq!(
            prepared.owner_node_id,
            node("node-src"),
            "the source remains the writer"
        );
        assert_eq!(prepared.epoch, 1);
        assert_eq!(prepared.handoff_destination_node_id, Some(node("node-dst")));
        assert_eq!(prepared.handoff_epoch, Some(2));

        // Same destination replay is idempotent.
        let replay = repo
            .acquire(
                &volume("vol-1"),
                &node("node-dst"),
                "op-dst",
                LeasePurpose::HandoffPrepare,
                1_200,
            )
            .await
            .expect("ticket replay");
        assert_eq!(replay, prepared);

        // The destination has no write authority.
        let destination_write = repo
            .acquire(
                &volume("vol-1"),
                &node("node-dst"),
                "op-dst-write",
                LeasePurpose::Write,
                1_300,
            )
            .await
            .expect_err("a ticket is not a write lease");
        assert!(
            matches!(destination_write, VolumeLeaseError::Held { epoch: 1, .. }),
            "{destination_write:?}"
        );
        let destination_renew = repo
            .renew(&volume("vol-1"), &node("node-dst"), 2, 1_300)
            .await
            .expect_err("a ticket cannot renew write authority");
        assert!(matches!(destination_renew, VolumeLeaseError::Stale { .. }));

        // A third node write is refused.
        let third = repo
            .acquire(
                &volume("vol-1"),
                &node("node-third"),
                "op-third",
                LeasePurpose::Write,
                1_300,
            )
            .await
            .expect_err("third node must be refused");
        assert!(matches!(third, VolumeLeaseError::Held { epoch: 1, .. }));

        // Activation refuses missing source evidence / the wrong node / the
        // wrong epoch.
        let no_evidence = repo
            .activate(&volume("vol-1"), &node("node-dst"), 2, false, 1_400)
            .await
            .expect_err("activation without source confirmation must be refused");
        assert!(matches!(
            no_evidence,
            VolumeLeaseError::SourceNotStopped { .. }
        ));

        let wrong_node = repo
            .activate(&volume("vol-1"), &node("node-third"), 2, true, 1_400)
            .await
            .expect_err("a non-destination cannot activate");
        assert!(matches!(
            wrong_node,
            VolumeLeaseError::NotDestination { .. }
        ));

        let wrong_epoch = repo
            .activate(&volume("vol-1"), &node("node-dst"), 1, true, 1_400)
            .await
            .expect_err("activation must use the ticket epoch");
        assert!(matches!(wrong_epoch, VolumeLeaseError::Stale { .. }));

        let active = repo
            .activate(&volume("vol-1"), &node("node-dst"), 2, true, 1_500)
            .await
            .expect("activation");
        assert_eq!(active.state, LeaseState::HandoffActive);
        assert_eq!(active.owner_node_id, node("node-dst"));
        assert_eq!(active.epoch, 2);
        assert_eq!(active.handoff_destination_node_id, None);
        assert_eq!(active.handoff_epoch, None);
        assert_eq!(active.expires_unix_ms, 1_500 + VOLUME_LEASE_TTL_MS);

        // The destination now renews as the writer; the source is refused.
        // E09: that first renewal promotes the completed handoff to the
        // ordinary `held` state, which is what explicit start/reboot
        // authority requires; it never becomes a grant for another node.
        let renewed = repo
            .renew(&volume("vol-1"), &node("node-dst"), 2, 1_600)
            .await
            .expect("destination renewal");
        assert_eq!(
            renewed.state,
            LeaseState::Held,
            "a completed handoff must converge to held on the destination's renewal"
        );
        let reloaded = repo
            .get(&volume("vol-1"))
            .await
            .expect("get")
            .expect("live lease");
        assert_eq!(reloaded.state, LeaseState::Held);
        assert_eq!(reloaded.owner_node_id, node("node-dst"));
        assert_eq!(reloaded.epoch, 2);
        let source_after = repo
            .acquire(
                &volume("vol-1"),
                &node("node-src"),
                "op-src-again",
                LeasePurpose::Write,
                1_700,
            )
            .await
            .expect_err("the old source must be refused");
        assert!(
            matches!(source_after, VolumeLeaseError::Held { epoch: 2, .. }),
            "{source_after:?}"
        );
    }

    #[tokio::test]
    async fn destination_ticket_release_aborts_the_handoff_and_the_source_keeps_its_epoch() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-src").await;
        seed_node(&db.pool, "node-dst").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.acquire(
            &volume("vol-1"),
            &node("node-src"),
            "op-src",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("source acquire");
        repo.acquire(
            &volume("vol-1"),
            &node("node-dst"),
            "op-dst",
            LeasePurpose::HandoffPrepare,
            1_100,
        )
        .await
        .expect("prepare");

        repo.release(
            &volume("vol-1"),
            &node("node-dst"),
            2,
            1_200,
            "cutover aborted",
        )
        .await
        .expect("abort ticket");
        // Ticket release replay is idempotent.
        repo.release(
            &volume("vol-1"),
            &node("node-dst"),
            2,
            1_250,
            "cutover aborted",
        )
        .await
        .expect("abort ticket replay");

        let current = repo
            .get(&volume("vol-1"))
            .await
            .expect("get")
            .expect("source still holds");
        assert_eq!(current.state, LeaseState::Held);
        assert_eq!(current.owner_node_id, node("node-src"));
        assert_eq!(current.epoch, 1);
        assert_eq!(current.handoff_destination_node_id, None);
        assert_eq!(current.handoff_released_unix_ms, Some(1_200));

        // The source remains the writer.
        repo.renew(&volume("vol-1"), &node("node-src"), 1, 1_300)
            .await
            .expect("source renewal after aborted handoff");
        let destination_write = repo
            .acquire(
                &volume("vol-1"),
                &node("node-dst"),
                "op-dst-write",
                LeasePurpose::Write,
                1_300,
            )
            .await
            .expect_err("destination still has no write authority");
        assert!(matches!(
            destination_write,
            VolumeLeaseError::Held { epoch: 1, .. }
        ));

        // A fresh ticket must not reuse the aborted epoch 2.
        let reprepared = repo
            .acquire(
                &volume("vol-1"),
                &node("node-dst"),
                "op-dst-2",
                LeasePurpose::HandoffPrepare,
                1_400,
            )
            .await
            .expect("re-prepare");
        assert_eq!(reprepared.handoff_epoch, Some(3));
    }

    #[tokio::test]
    async fn stale_epoch_is_refused_for_renew_release_and_activate() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("acquire");

        let renew = repo
            .renew(&volume("vol-1"), &node("node-a"), 9, 1_100)
            .await
            .expect_err("stale renew");
        assert!(matches!(
            renew,
            VolumeLeaseError::Stale {
                expected: 9,
                current: 1,
                ..
            }
        ));
        let release = repo
            .release(&volume("vol-1"), &node("node-b"), 1, 1_100, "wrong owner")
            .await
            .expect_err("wrong owner release");
        assert!(matches!(release, VolumeLeaseError::Stale { .. }));

        repo.acquire(
            &volume("vol-1"),
            &node("node-b"),
            "op-b",
            LeasePurpose::HandoffPrepare,
            1_200,
        )
        .await
        .expect("prepare");
        let activate = repo
            .activate(&volume("vol-1"), &node("node-b"), 7, true, 1_300)
            .await
            .expect_err("stale activate");
        assert!(matches!(
            activate,
            VolumeLeaseError::Stale {
                expected: 7,
                current: 2,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn owner_release_is_idempotent_and_missing_claim_release_succeeds() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.release(&volume("vol-1"), &node("node-a"), 1, 1_000, "never leased")
            .await
            .expect("missing claim release is success");

        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            1_100,
        )
        .await
        .expect("acquire");
        repo.release(&volume("vol-1"), &node("node-a"), 1, 1_200, "detach")
            .await
            .expect("first release");
        repo.release(&volume("vol-1"), &node("node-a"), 1, 1_300, "detach")
            .await
            .expect("replayed release");
    }

    #[tokio::test]
    async fn fenced_and_suspect_authority_refuse_every_transition() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("acquire");

        for (state, expected_fenced) in [("fenced", true), ("suspect", false)] {
            sqlx::query("UPDATE volume_lease SET state = ? WHERE volume_id = ?")
                .bind(state)
                .bind("vol-1")
                .execute(&db.pool)
                .await
                .expect("force state");

            let acquire = repo
                .acquire(
                    &volume("vol-1"),
                    &node("node-b"),
                    "op-b",
                    LeasePurpose::Write,
                    1_200,
                )
                .await
                .expect_err("state must refuse acquire");
            let renew = repo
                .renew(&volume("vol-1"), &node("node-a"), 1, 1_200)
                .await
                .expect_err("state must refuse renew");
            let release = repo
                .release(&volume("vol-1"), &node("node-a"), 1, 1_200, "detach")
                .await
                .expect_err("state must refuse release");
            if expected_fenced {
                assert!(matches!(acquire, VolumeLeaseError::Fenced { .. }));
                assert!(matches!(renew, VolumeLeaseError::Fenced { .. }));
                assert!(matches!(release, VolumeLeaseError::Fenced { .. }));
            } else {
                assert!(matches!(acquire, VolumeLeaseError::Suspect { .. }));
                assert!(matches!(renew, VolumeLeaseError::Suspect { .. }));
                assert!(matches!(release, VolumeLeaseError::Suspect { .. }));
            }
        }
    }

    #[tokio::test]
    async fn operator_force_release_clears_only_suspect_or_fenced_rows_with_evidence() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("acquire");

        // Fail closed on a healthy held row: this is reconciliation, not an
        // ordinary release or an authority steal.
        let held = repo
            .force_release(
                &volume("vol-1"),
                "operator@example",
                "looks stuck",
                &node("node-a"),
                1,
                1_100,
            )
            .await
            .expect_err("a held row must refuse force-release");
        assert!(
            matches!(held, VolumeLeaseError::Invalid { ref reason } if reason.contains("NFS_FORCE_RELEASE_REFUSED")),
            "{held:?}"
        );

        sqlx::query("UPDATE volume_lease SET state = 'suspect' WHERE volume_id = ?")
            .bind("vol-1")
            .execute(&db.pool)
            .await
            .expect("force suspect");

        // Evidence is mandatory.
        for (operator, reason) in [("", "why"), ("operator@example", "  ")] {
            let refused = repo
                .force_release(
                    &volume("vol-1"),
                    operator,
                    reason,
                    &node("node-a"),
                    1,
                    1_200,
                )
                .await
                .expect_err("empty evidence must refuse");
            assert!(
                matches!(refused, VolumeLeaseError::Invalid { ref reason } if reason.contains("NFS_FORCE_RELEASE_REFUSED")),
                "{refused:?}"
            );
        }

        // A different observed holder/epoch must not clear this row.
        let stale = repo
            .force_release(
                &volume("vol-1"),
                "operator@example",
                "inspected the export",
                &node("node-b"),
                1,
                1_200,
            )
            .await
            .expect_err("a different holder must refuse");
        assert!(matches!(
            stale,
            VolumeLeaseError::Stale {
                expected: 1,
                current: 1,
                ..
            }
        ));

        let cleared = repo
            .force_release(
                &volume("vol-1"),
                "operator@example",
                "inspected the export; holder confirmed stopped",
                &node("node-a"),
                1,
                1_200,
            )
            .await
            .expect("force release");
        assert!(cleared);
        assert_eq!(live_count(&db.pool, "vol-1").await, 0);
        assert!(repo.get(&volume("vol-1")).await.expect("get").is_none());
        let reason: String = sqlx::query_scalar(
            "SELECT release_reason FROM volume_lease WHERE volume_id = ? AND release_reason IS NOT NULL",
        )
        .bind("vol-1")
        .fetch_one(&db.pool)
        .await
        .expect("release evidence");
        assert!(
            reason.contains("operator-force-release: operator@example:")
                && reason.contains("inspected the export"),
            "{reason}"
        );

        // Idempotent replay of a cleared row is a no-op success.
        assert!(!repo
            .force_release(
                &volume("vol-1"),
                "operator@example",
                "inspected the export; holder confirmed stopped",
                &node("node-a"),
                1,
                1_300,
            )
            .await
            .expect("replay"));

        // A fresh grant gets the next epoch (never reused) and can itself be
        // fenced, then cleared.
        let fresh = repo
            .acquire(
                &volume("vol-1"),
                &node("node-b"),
                "op-b",
                LeasePurpose::Write,
                1_400,
            )
            .await
            .expect("acquire after reconciliation");
        assert_eq!(fresh.epoch, 2);
        sqlx::query("UPDATE volume_lease SET state = 'fenced' WHERE volume_id = ?")
            .bind("vol-1")
            .execute(&db.pool)
            .await
            .expect("force fenced");
        assert!(repo
            .force_release(
                &volume("vol-1"),
                "operator@example",
                "power fence recorded",
                &node("node-b"),
                2,
                1_500,
            )
            .await
            .expect("clear fenced"));
        assert_eq!(live_count(&db.pool, "vol-1").await, 0);
    }

    #[tokio::test]
    async fn write_unfenced_report_closes_the_volume_and_refuses_every_transition() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        seed_volume(&db.pool, "vol-2").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let acquired = repo
            .acquire(
                &volume("vol-1"),
                &node("node-a"),
                "op-a",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("acquire");
        assert_eq!(acquired.epoch, 1);

        let recorded = repo
            .report_write_unfenced(
                &volume("vol-1"),
                &node("node-a"),
                1,
                "write_unfenced",
                "pause and stop both unconfirmed",
                1_100,
            )
            .await
            .expect("report");
        assert!(recorded, "the first report durably closes the volume");

        let closed = repo
            .get(&volume("vol-1"))
            .await
            .expect("get")
            .expect("live suspect row");
        assert_eq!(closed.state, LeaseState::Suspect);
        assert_eq!(closed.owner_node_id, node("node-a"));
        assert_eq!(closed.epoch, 1);
        assert_eq!(
            closed.expires_unix_ms,
            1_000 + VOLUME_LEASE_TTL_MS,
            "closing a volume is not a renewal"
        );
        assert_eq!(
            closed.violation_reason.as_deref(),
            Some("write_unfenced: pause and stop both unconfirmed"),
            "the durable reason is exposed to Get"
        );
        assert_eq!(
            history_count(&db.pool, "vol-1").await,
            1,
            "the report must not create a second row"
        );

        // Replay of the same violation is idempotent and writes nothing.
        let replay = repo
            .report_write_unfenced(
                &volume("vol-1"),
                &node("node-a"),
                1,
                "write_unfenced",
                "pause and stop both unconfirmed",
                1_200,
            )
            .await
            .expect("replay");
        assert!(!replay, "a replay must not re-record the violation");

        // A different violation on the already-suspect row is new evidence.
        let second = repo
            .report_write_unfenced(
                &volume("vol-1"),
                &node("node-a"),
                1,
                "write_unfenced",
                "stop also failed",
                1_300,
            )
            .await
            .expect("second violation");
        assert!(second);

        // Another node can never mutate this holder's row.
        let wrong_node = repo
            .report_write_unfenced(
                &volume("vol-1"),
                &node("node-b"),
                1,
                "write_unfenced",
                "not mine",
                1_400,
            )
            .await
            .expect_err("another node must not report for this holder");
        assert!(matches!(
            wrong_node,
            VolumeLeaseError::Stale {
                expected: 1,
                current: 1,
                ..
            }
        ));
        let wrong_epoch = repo
            .report_write_unfenced(
                &volume("vol-1"),
                &node("node-a"),
                9,
                "write_unfenced",
                "wrong epoch",
                1_400,
            )
            .await
            .expect_err("a stale epoch must not close the current row");
        assert!(matches!(
            wrong_epoch,
            VolumeLeaseError::Stale {
                expected: 9,
                current: 1,
                ..
            }
        ));
        let no_row = repo
            .report_write_unfenced(
                &volume("vol-never-leased"),
                &node("node-a"),
                1,
                "write_unfenced",
                "nothing live",
                1_400,
            )
            .await
            .expect_err("no live row is fenced, not silently created");
        assert!(matches!(no_row, VolumeLeaseError::Fenced { .. }));

        // Fail closed: no new grant, renewal, or release from any node.
        let acquire = repo
            .acquire(
                &volume("vol-1"),
                &node("node-b"),
                "op-b",
                LeasePurpose::Write,
                1_500,
            )
            .await
            .expect_err("suspect must refuse a new grant");
        assert!(matches!(
            acquire,
            VolumeLeaseError::Suspect { ref holder, epoch: 1, .. } if holder == "node-a"
        ));
        let renew = repo
            .renew(&volume("vol-1"), &node("node-a"), 1, 1_500)
            .await
            .expect_err("suspect must refuse renewal");
        assert!(matches!(renew, VolumeLeaseError::Suspect { .. }));
        let release = repo
            .release(&volume("vol-1"), &node("node-a"), 1, 1_500, "detach")
            .await
            .expect_err("suspect must refuse release");
        assert!(matches!(release, VolumeLeaseError::Suspect { .. }));

        // An unrelated, non-suspect volume still acquires normally.
        let fresh = repo
            .acquire(
                &volume("vol-2"),
                &node("node-b"),
                "op-fresh",
                LeasePurpose::Write,
                1_500,
            )
            .await
            .expect("a non-suspect volume is unaffected");
        assert_eq!(fresh.epoch, 1);
        assert_eq!(fresh.state, LeaseState::Held);
        assert!(fresh.violation_reason.is_none());
    }

    #[tokio::test]
    async fn migration_0083_applies_to_a_database_at_0082_and_reporting_works_after_it() {
        use crate::ControlPlaneStoreConfig;

        // E07's migrations were renumbered behind E01's last migration (0079):
        // 0080_node_nfs_mounts, 0081_volume_image_type, 0082_volume_lease,
        // 0083_volume_lease_violation, 0084_operations_expected_generation.
        // Stage only through 0079 so the database stops at the real pre-E07
        // schema, then let the full migrator apply E07's renumbered migrations
        // (0080-0084) **and** E09's later ones (0085-0087): never assume 0084
        // is the last migration on `main`.
        const PRE_E07_CEILING: u64 = 79;
        const E07_MIGRATIONS: [u64; 5] = [80, 81, 82, 83, 84];

        fn migration_version(entry: &std::fs::DirEntry) -> Option<u64> {
            entry
                .file_name()
                .to_string_lossy()
                .split('_')
                .next()
                .and_then(|prefix| prefix.parse().ok())
        }

        fn latest_migration_version(dir: &std::path::Path) -> u64 {
            std::fs::read_dir(dir)
                .expect("read migrations")
                .filter_map(|entry| entry.ok())
                .filter_map(|entry| migration_version(&entry))
                .max()
                .expect("at least one migration")
        }

        let source_dir = crate::migrations_path(None).into_owned();
        let staging = tempfile::tempdir().expect("staging dir");
        for entry in std::fs::read_dir(&source_dir).expect("read migrations") {
            let entry = entry.expect("migration entry");
            let Some(version) = migration_version(&entry) else {
                continue;
            };
            if version > PRE_E07_CEILING {
                continue;
            }
            std::fs::copy(entry.path(), staging.path().join(entry.file_name()))
                .expect("copy migration");
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}", dir.path().join("lease.db").display());
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url)
            .expect("sqlite options")
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .busy_timeout(std::time::Duration::from_secs(5));
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(8)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .connect_with(options)
            .await
            .expect("pool");

        let old_config = ControlPlaneStoreConfig {
            database_url: url,
            migrations_dir: staging.path().to_path_buf(),
            max_connections: 8,
            acquire_timeout_secs: 5,
        };
        crate::migrator(Some(&old_config))
            .await
            .expect("build pre-E07 migrator")
            .run(&pool)
            .await
            .expect("apply migrations through 0079");

        let applied: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .expect("max applied version");
        assert_eq!(
            applied, PRE_E07_CEILING as i64,
            "the fixture must stop at the pre-E07 ceiling (0079)"
        );

        crate::migrator(None)
            .await
            .expect("build full migrator")
            .run(&pool)
            .await
            .expect("apply E07 and later migrations to a 0079 database");

        let versions: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .expect("applied versions");
        for version in E07_MIGRATIONS {
            assert!(
                versions.contains(&(version as i64)),
                "renumbered E07 migration {version:03} must apply on top of 0079; applied: {versions:?}"
            );
        }
        let latest_on_disk = latest_migration_version(&source_dir) as i64;
        assert!(
            latest_on_disk > 84,
            "main carries migrations after E07 (0085-0087 E09); the test must not assume 0084 is last"
        );
        assert_eq!(
            versions.last().copied(),
            Some(latest_on_disk),
            "the full migrator must apply every migration on disk, not stop at 0084; applied: {versions:?}"
        );

        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('volume_lease')")
                .fetch_all(&pool)
                .await
                .expect("table info");
        assert!(
            columns.iter().any(|column| column == "violation_reason"),
            "0083 must add violation_reason"
        );

        seed_node(&pool, "node-a").await;
        seed_volume(&pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(pool.clone());
        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("acquire after 0083");
        assert!(repo
            .report_write_unfenced(
                &volume("vol-1"),
                &node("node-a"),
                1,
                "write_unfenced",
                "pause and stop both unconfirmed",
                1_100,
            )
            .await
            .expect("report after 0083"));
        let lease = repo
            .get(&volume("vol-1"))
            .await
            .expect("get after 0083")
            .expect("live row");
        assert_eq!(lease.state, LeaseState::Suspect);
        assert_eq!(
            lease.violation_reason.as_deref(),
            Some("write_unfenced: pause and stop both unconfirmed")
        );
    }

    #[tokio::test]
    async fn handoff_prepare_without_a_live_claim_is_invalid_and_missing_parents_are_not_found() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let prepare = repo
            .acquire(
                &volume("vol-1"),
                &node("node-a"),
                "op-a",
                LeasePurpose::HandoffPrepare,
                1_000,
            )
            .await
            .expect_err("a ticket needs a live source");
        assert!(matches!(prepare, VolumeLeaseError::Invalid { .. }));

        let missing_volume = repo
            .acquire(
                &volume("vol-missing"),
                &node("node-a"),
                "op-a",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect_err("missing volume");
        assert!(matches!(
            missing_volume,
            VolumeLeaseError::NotFound {
                entity: "volume",
                ..
            }
        ));

        let missing_node = repo
            .acquire(
                &volume("vol-1"),
                &node("node-missing"),
                "op-a",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect_err("missing node");
        assert!(matches!(
            missing_node,
            VolumeLeaseError::NotFound { entity: "node", .. }
        ));
    }

    #[tokio::test]
    async fn release_then_acquire_after_a_prepared_handoff_skips_the_aborted_ticket_epoch() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-a").await;
        seed_node(&db.pool, "node-b").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        repo.acquire(
            &volume("vol-1"),
            &node("node-a"),
            "op-a",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("acquire");
        repo.acquire(
            &volume("vol-1"),
            &node("node-b"),
            "op-b",
            LeasePurpose::HandoffPrepare,
            1_100,
        )
        .await
        .expect("prepare");
        repo.release(&volume("vol-1"), &node("node-a"), 1, 1_200, "destroy")
            .await
            .expect("source release");

        let next = repo
            .acquire(
                &volume("vol-1"),
                &node("node-b"),
                "op-b-write",
                LeasePurpose::Write,
                1_300,
            )
            .await
            .expect("fresh acquire");
        assert_eq!(
            next.epoch, 3,
            "the aborted ticket epoch 2 is never reissued"
        );
    }

    /// Review H4: a batch prepare is all-or-nothing. A later volume's refusal
    /// must not leave an earlier volume's ticket live, which would block the
    /// retry and be indistinguishable from another attempt's ticket.
    #[tokio::test]
    async fn prepare_handoff_batch_commits_every_ticket_or_none() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-src").await;
        seed_node(&db.pool, "node-dst").await;
        seed_volume(&db.pool, "vol-1").await;
        seed_volume(&db.pool, "vol-2").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());

        let first = repo
            .acquire(
                &volume("vol-1"),
                &node("node-src"),
                "op-src",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("first source claim");
        let second = repo
            .acquire(
                &volume("vol-2"),
                &node("node-src"),
                "op-src",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("second source claim");
        // Drop the second source claim so the batch fails on that volume.
        repo.release(
            &volume("vol-2"),
            &node("node-src"),
            second.epoch,
            1_050,
            "detached",
        )
        .await
        .expect("release second claim");

        let refused = repo
            .prepare_handoff_batch(
                &[volume("vol-1"), volume("vol-2")],
                &node("node-dst"),
                "op-mig",
                1_100,
            )
            .await
            .expect_err("a batch with a claimless volume must be refused");
        assert!(
            matches!(refused, VolumeLeaseError::Invalid { .. }),
            "{refused:?}"
        );

        let live = repo
            .get(&volume("vol-1"))
            .await
            .expect("get")
            .expect("source still holds");
        assert_eq!(
            live.state,
            LeaseState::Held,
            "the first volume must not stay handoff_prepared after a failed batch"
        );
        assert_eq!(live.handoff_destination_node_id, None);
        assert_eq!(live.handoff_operation_id, None);
        assert_eq!(live.epoch, first.epoch);
    }

    /// Review H4: a ticket records its owning operation, and cleanup releases
    /// only that operation's tickets.
    #[tokio::test]
    async fn prepared_tickets_name_their_operation_and_only_that_operation_releases_them() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-src").await;
        seed_node(&db.pool, "node-dst").await;
        seed_volume(&db.pool, "vol-1").await;
        seed_volume(&db.pool, "vol-2").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());
        for id in ["vol-1", "vol-2"] {
            repo.acquire(
                &volume(id),
                &node("node-src"),
                "op-src",
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("source claim");
        }

        let tickets = repo
            .prepare_handoff_batch(
                &[volume("vol-1"), volume("vol-2")],
                &node("node-dst"),
                "op-mig",
                1_100,
            )
            .await
            .expect("batch commit");
        assert_eq!(tickets.len(), 2);
        for ticket in &tickets {
            assert_eq!(ticket.state, LeaseState::HandoffPrepared);
            assert_eq!(ticket.handoff_operation_id.as_deref(), Some("op-mig"));
        }

        assert_eq!(
            repo.release_prepared_handoffs("op-other", 1_200, "wrong owner")
                .await
                .expect("scoped release"),
            0,
            "another operation's cleanup must not release these tickets"
        );
        for malformed in ["", "   ", "\t"] {
            let refused = repo
                .release_prepared_handoffs(malformed, 1_200, "malformed owner")
                .await
                .expect_err("malformed owner must fail closed");
            assert!(
                matches!(refused, VolumeLeaseError::Invalid { .. }),
                "{malformed:?}: {refused:?}"
            );
        }
        let live = repo.get(&volume("vol-1")).await.unwrap().unwrap();
        assert_eq!(live.state, LeaseState::HandoffPrepared);

        assert_eq!(
            repo.release_prepared_handoffs("op-mig", 1_300, "migration rollback")
                .await
                .expect("owner release"),
            2
        );
        for id in ["vol-1", "vol-2"] {
            let live = repo.get(&volume(id)).await.unwrap().unwrap();
            assert_eq!(live.state, LeaseState::Held);
            assert_eq!(live.owner_node_id, node("node-src"));
            assert_eq!(live.handoff_destination_node_id, None);
            assert_eq!(live.handoff_operation_id, None);
            assert_eq!(live.handoff_released_unix_ms, Some(1_300));
        }
    }

    /// Review finding: the orphan sweep's decision and its release must not
    /// interleave with a retry that reuses the operation id. The guarded
    /// release repeats the "no non-terminal row for this operation" predicate
    /// inside the same transaction as the UPDATE.
    #[tokio::test]
    async fn orphan_guarded_release_refuses_while_any_row_for_the_operation_is_active() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-src").await;
        seed_node(&db.pool, "node-dst").await;
        seed_volume(&db.pool, "vol-1").await;
        let repo = VolumeLeaseRepository::new(db.pool.clone());
        repo.acquire(
            &volume("vol-1"),
            &node("node-src"),
            "op-reap",
            LeasePurpose::Write,
            1_000,
        )
        .await
        .expect("source claim");
        repo.prepare_handoff_batch(&[volume("vol-1")], &node("node-dst"), "op-reap", 1_100)
            .await
            .expect("ticket");

        sqlx::query(r#"INSERT INTO vms (vm_id, display_name) VALUES ('vm-reap', 'vm-reap')"#)
            .execute(&db.pool)
            .await
            .expect("insert vm");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-reap', 'idem-reap', 'vm', 'vm-reap', 'MigrateVm', 'Running',
                       strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&db.pool)
        .await
        .expect("insert operation");
        for (migration_id, phase) in [
            ("mig-reap-old", "RolledBack"),
            ("mig-reap-live", "Prepared"),
        ] {
            sqlx::query(
                r#"INSERT INTO migrations
                       (migration_id, operation_id, vm_id, source_node_id,
                        destination_node_id, phase, mode)
                   VALUES (?, 'op-reap', 'vm-reap', 'node-src', 'node-dst', ?,
                           'shared_storage_memory')"#,
            )
            .bind(migration_id)
            .bind(phase)
            .execute(&db.pool)
            .await
            .expect("insert migration row");
        }

        const TERMINAL: [&str; 4] = ["Completed", "Failed", "RolledBack", "NeedsAttention"];
        assert_eq!(
            repo.release_prepared_handoffs_if_orphaned("op-reap", &TERMINAL, 1_200, "sweep")
                .await
                .expect("guarded release"),
            0,
            "a live row for the operation protects the ticket"
        );
        assert_eq!(
            repo.get(&volume("vol-1")).await.unwrap().unwrap().state,
            LeaseState::HandoffPrepared
        );

        sqlx::query(
            "UPDATE migrations SET phase = 'RolledBack' WHERE migration_id = 'mig-reap-live'",
        )
        .execute(&db.pool)
        .await
        .expect("terminalise the second row");
        assert_eq!(
            repo.release_prepared_handoffs_if_orphaned("op-reap", &TERMINAL, 1_300, "sweep")
                .await
                .expect("guarded release"),
            1,
            "with every row terminal the ticket is reclaimed"
        );
        let live = repo.get(&volume("vol-1")).await.unwrap().unwrap();
        assert_eq!(live.state, LeaseState::Held);
        assert_eq!(live.handoff_released_unix_ms, Some(1_300));
    }

    #[tokio::test]
    async fn orphan_guarded_release_never_sweeps_core_or_unknown_lane_tickets() {
        let db = TestDb::new().await;
        seed_node(&db.pool, "node-src").await;
        seed_node(&db.pool, "node-dst").await;
        for (volume_id, owner) in [
            ("vol-core-canonical", "migration:mig-core:destination"),
            ("vol-core-cp-owner", "op-core-pre-fix"),
            ("vol-unknown-lane", "op-unknown-lane"),
        ] {
            seed_volume(&db.pool, volume_id).await;
            sqlx::query(r#"INSERT INTO vms (vm_id, display_name) VALUES (?, ?)"#)
                .bind(format!("vm-{volume_id}"))
                .bind(format!("vm-{volume_id}"))
                .execute(&db.pool)
                .await
                .expect("insert vm");
            let repo = VolumeLeaseRepository::new(db.pool.clone());
            repo.acquire(
                &volume(volume_id),
                &node("node-src"),
                owner,
                LeasePurpose::Write,
                1_000,
            )
            .await
            .expect("source claim");
            repo.prepare_handoff_batch(&[volume(volume_id)], &node("node-dst"), owner, 1_100)
                .await
                .expect("ticket");
        }
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-core-pre-fix', 'idem-core-pre-fix', 'vm', 'vm-vol-core-cp-owner',
                       'MigrateVm', 'Failed', strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&db.pool)
        .await
        .expect("insert operation");
        sqlx::query(
            r#"INSERT INTO operations
                   (operation_id, idempotency_key, resource_kind, resource_id,
                    operation_type, status, requested_at)
               VALUES ('op-unknown-lane', 'idem-unknown-lane', 'vm', 'vm-vol-unknown-lane',
                       'MigrateVm', 'Failed', strftime('%Y-%m-%dT%H:%M:%SZ','now'))"#,
        )
        .execute(&db.pool)
        .await
        .expect("insert unknown-lane operation");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, migration_lane,
                    source_expected_vm_version, destination_expected_vm_version,
                    core_placement_generation, core_handoff_epoch,
                    source_core_operation_id, destination_core_operation_id)
               VALUES ('mig-core', 'op-core-pre-fix', 'vm-vol-core-cp-owner',
                       'node-src', 'node-dst', 'RolledBack', 'shared_storage_memory',
                       'core', 1, 1, 1, 1,
                       'migration:mig-core:source', 'migration:mig-core:destination')"#,
        )
        .execute(&db.pool)
        .await
        .expect("insert Core migration");
        let mut conn = db.pool.acquire().await.expect("acquire SQLite connection");
        sqlx::query("PRAGMA ignore_check_constraints = ON")
            .execute(&mut *conn)
            .await
            .expect("disable CHECK constraints for raw unknown-lane row");
        sqlx::query(
            r#"INSERT INTO migrations
                   (migration_id, operation_id, vm_id, source_node_id,
                    destination_node_id, phase, mode, migration_lane)
               VALUES ('mig-unknown', 'op-unknown-lane', 'vm-vol-unknown-lane',
                       'node-src', 'node-dst', 'RolledBack', 'shared_storage_memory',
                       'mystery')"#,
        )
        .execute(&mut *conn)
        .await
        .expect("insert unknown-lane migration");
        sqlx::query("PRAGMA ignore_check_constraints = OFF")
            .execute(&mut *conn)
            .await
            .expect("restore CHECK constraints");
        drop(conn);

        let repo = VolumeLeaseRepository::new(db.pool.clone());
        const TERMINAL: [&str; 4] = ["Completed", "Failed", "RolledBack", "NeedsAttention"];
        for owner in [
            "migration:mig-core:destination",
            "op-core-pre-fix",
            "op-unknown-lane",
        ] {
            assert_eq!(
                repo.release_prepared_handoffs_if_orphaned(owner, &TERMINAL, 1_200, "sweep")
                    .await
                    .expect("guarded release"),
                0,
                "{owner} must never be swept by the legacy orphan sweep"
            );
        }
        for volume_id in [
            "vol-core-canonical",
            "vol-core-cp-owner",
            "vol-unknown-lane",
        ] {
            let live = repo.get(&volume(volume_id)).await.unwrap().unwrap();
            assert_eq!(live.state, LeaseState::HandoffPrepared);
            assert_eq!(live.handoff_released_unix_ms, None);
        }
        for malformed in ["", "  "] {
            assert!(matches!(
                repo.release_prepared_handoffs_if_orphaned(malformed, &TERMINAL, 1_200, "sweep")
                    .await,
                Err(VolumeLeaseError::Invalid { .. })
            ));
        }
    }
}

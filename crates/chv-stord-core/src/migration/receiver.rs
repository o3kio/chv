use crate::migration::journal::{
    DestinationPhase, DestinationRecord, MigrationJournal, MIGRATION_JOURNAL_SCHEMA_VERSION,
};
use crate::migration::volume_digest;
use chv_errors::ChvError;
use chv_stord_api::chv_stord_api::{
    migration_message, Ack, AckStatus, FinalizeAck, MigrationMessage,
};
use chv_stord_backends::StorageBackend;
use std::sync::Arc;
use tokio::sync::mpsc;
use tonic::Streaming;
use tracing::{debug, error, info, warn};

const DEFAULT_ACK_INTERVAL: u32 = 64;

/// Maximum time the receiver will wait for the next message from an
/// authorized peer before closing the stream. Without this, a peer that
/// completes authorization and then stalls (or vanishes without a TCP reset)
/// could pin its admission slot indefinitely. Bulk copy sends continuously,
/// so 5 minutes is far longer than any healthy inter-message gap; a stalled
/// stream is failed and its RAII reservation released.
pub const RECEIVER_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Drives the destination side of a storage migration.
///
/// The receiver is created when an incoming stream starts with InitMigration.
/// It creates a receiving volume, acknowledges readiness, then processes
/// incoming BlockChunk messages, writing data to the volume.
///
/// # Acknowledgment protocol
///
/// The receiver sends an `Ack` every `ack_interval` chunks while streaming,
/// and additionally at stream boundaries so the sender's per-phase drains
/// complete for *arbitrary* chunk counts (not just multiples of the
/// interval):
///
/// - `RoundComplete` is always answered with an `Ack` carrying the highest
///   sequence number processed so far. By stream ordering that equals the
///   sender's cumulative sequence number at round end, so this one message
///   is both the round acknowledgment and the ack-window flush for the
///   round (issue #391).
/// - `FinalSync` and `FinalizeComplete` flush any chunks not yet
///   acknowledged (e.g. the bulk-copy remainder when no dirty round ran).
///
/// # Finalize verification
///
/// On `FinalizeComplete` the receiver re-computes the sender's versioned
/// full-volume digest over the destination volume (after the final ack
/// flush, before `FinalizeAck`) and reports the outcome in
/// `FinalizeAck.verified`. Unparseable/unknown digest formats and
/// unreadable destinations fail closed (`verified = false`), so the
/// sender's `Completed` state genuinely means "destination verified"
/// (issue #392).
/// Outcome of one receiver stream (issue #1057).
#[derive(Debug)]
pub enum ReceiverOutcome {
    /// Full-volume digest verified and the verified `FinalizeAck` was sent.
    /// The destination volume is committed.
    Verified,
    /// The stream ended without verified finalization. `cleanup_partial`
    /// distinguishes an explicit integrity/protocol rejection (whose partial
    /// volume is deliberately retained for operator inspection, matching the
    /// pre-#1057 fail-closed contract) from a transport/premature-close abort
    /// (whose stord-owned receiving volume must be destroyed so a killed
    /// source cannot leave an orphan).
    Failed {
        status: tonic::Status,
        cleanup_partial: bool,
        /// Set when an explicit integrity/protocol rejection could not record
        /// its deliberate `Retained` state. The caller must surface this as a
        /// severe fail-closed condition; it must never be reported as if
        /// retention metadata had been persisted.
        retention_failure: Option<String>,
    },
}

struct ReceiverFailure {
    status: tonic::Status,
    cleanup_partial: bool,
    retention_failure: Option<String>,
}

impl ReceiverFailure {
    fn cleanup(status: tonic::Status) -> Self {
        Self {
            status,
            cleanup_partial: true,
            retention_failure: None,
        }
    }

    fn retain(status: tonic::Status) -> Self {
        Self {
            status,
            cleanup_partial: false,
            retention_failure: None,
        }
    }

    fn with_retention_failure(mut self, retention_failure: Option<String>) -> Self {
        if let Some(message) = retention_failure {
            self.status = attach_retention_failure(self.status, &Some(message.clone()));
            self.retention_failure = Some(message);
        }
        self
    }
}

impl From<tonic::Status> for ReceiverFailure {
    fn from(status: tonic::Status) -> Self {
        Self::cleanup(status)
    }
}

enum RunCompletion {
    Verified,
    RetainedPartial {
        message: String,
        retention_failure: Option<String>,
    },
}

const MAX_RETAINED_PERSIST_ATTEMPTS: u32 = 3;

/// Result of trying to durably record a deliberately retained partial.
#[derive(Debug, PartialEq, Eq)]
enum RetentionOutcome {
    /// `Retained` phase persisted: restart recovery preserves volume + record.
    Persisted,
    /// `Retained` could not be persisted, but the stale active (`Receiving`)
    /// record was removed so restart recovery will not delete the retained
    /// partial. Operator-visible durable metadata is absent.
    StaleRecordRemoved { persist_error: String },
    /// Neither durable retention nor stale-record removal succeeded; restart
    /// recovery may still see the old active record and delete the partial.
    Unresolved {
        persist_error: String,
        remove_error: String,
    },
}

/// Owns the destination journal record for one receiving stream.
struct DestinationJournal {
    journal: Arc<MigrationJournal>,
    record: DestinationRecord,
}

impl DestinationJournal {
    fn new(journal: Arc<MigrationJournal>, record: DestinationRecord) -> Self {
        Self { journal, record }
    }

    async fn persist(&mut self) -> Result<(), ChvError> {
        self.record.schema_version = MIGRATION_JOURNAL_SCHEMA_VERSION;
        self.record.generation = self.record.generation.saturating_add(1);
        self.record.updated_at_unix_ms = chv_common::now_unix_ms();
        self.journal.persist_destination(&self.record).await
    }

    async fn mark_finalized(&mut self) -> Result<(), ChvError> {
        self.record.phase = DestinationPhase::Finalized;
        self.record.error_message.clear();
        self.persist().await
    }

    async fn mark_receiving_error(&mut self, message: String) -> Result<(), ChvError> {
        self.record.phase = DestinationPhase::Receiving;
        self.record.error_message = message;
        self.persist().await
    }

    /// Persist the `Retained` phase with bounded retries, falling back to
    /// removing the old active record if every write fails.
    ///
    /// A `Receiving` record left on disk after an explicit integrity/protocol
    /// rejection would make the next restart destroy the deliberately
    /// retained partial. Removing that stale record is the fail-closed
    /// fallback when writing `Retained` is impossible; it preserves the
    /// evidence at the cost of losing the durable ownership record. Every
    /// failed attempt is reported truthfully to the caller.
    async fn retain_with_fallback(&mut self, message: String) -> RetentionOutcome {
        let mut last_persist_error = None;
        for attempt in 0..MAX_RETAINED_PERSIST_ATTEMPTS {
            self.record.phase = DestinationPhase::Retained;
            self.record.error_message = message.clone();
            match self.persist().await {
                Ok(()) => return RetentionOutcome::Persisted,
                Err(e) => {
                    last_persist_error = Some(e.to_string());
                    if attempt + 1 < MAX_RETAINED_PERSIST_ATTEMPTS {
                        tokio::task::yield_now().await;
                    }
                }
            }
        }
        let persist_error = last_persist_error
            .unwrap_or_else(|| "unknown destination journal persistence error".to_string());
        match self
            .journal
            .remove_destination(&self.record.volume_id)
            .await
        {
            Ok(()) => RetentionOutcome::StaleRecordRemoved { persist_error },
            Err(e) => RetentionOutcome::Unresolved {
                persist_error,
                remove_error: e.to_string(),
            },
        }
    }

    async fn remove(&self) -> Result<(), ChvError> {
        self.journal
            .remove_destination(&self.record.volume_id)
            .await
    }
}

fn attach_retention_failure(
    status: tonic::Status,
    retention_failure: &Option<String>,
) -> tonic::Status {
    match retention_failure {
        Some(message) => {
            tonic::Status::new(status.code(), format!("{}; {message}", status.message()))
        }
        None => status,
    }
}

pub struct MigrationReceiver<B: StorageBackend> {
    backend: Arc<B>,
    volume_id: String,
    handle: String,
    size_bytes: u64,
    ack_interval: u32,
    blocks_received: u32,
    blocks_since_last_ack: u32,
    last_sequence_num: u32,
    /// Byte offset of the last processed chunk (carried by boundary acks).
    last_offset: u64,
    /// Durable destination ownership record (issue #1057), when attached by
    /// the serving handler.
    destination: Option<DestinationJournal>,
}

impl<B: StorageBackend> MigrationReceiver<B> {
    /// Create a new receiver (called after InitMigration is parsed).
    pub fn new(backend: Arc<B>, volume_id: String, handle: String, size_bytes: u64) -> Self {
        Self {
            backend,
            volume_id,
            handle,
            size_bytes,
            ack_interval: DEFAULT_ACK_INTERVAL,
            blocks_received: 0,
            blocks_since_last_ack: 0,
            last_sequence_num: 0,
            last_offset: 0,
            destination: None,
        }
    }

    /// Attach the destination journal record for this stream. The service
    /// creates the record before calling `create_receiving_volume`; the
    /// receiver marks it `Finalized` before sending `FinalizeAck{verified:true}`
    /// and removes it after the verified ack is queued.
    pub(crate) fn with_destination_journal(
        mut self,
        journal: Arc<MigrationJournal>,
        record: DestinationRecord,
    ) -> Self {
        self.destination = Some(DestinationJournal::new(journal, record));
        self
    }

    /// Durably record deliberate retention of the partial BEFORE an explicit
    /// rejection is communicated to the peer.
    ///
    /// `Retained` persistence is attempted with bounded retries; if writing
    /// it still fails, the stale active record is removed so restart recovery
    /// cannot destroy the retained partial. Any failure is logged and
    /// returned as a severe operator-visible message.
    async fn retain_destination_for_rejection(&mut self, message: String) -> Option<String> {
        let volume_id = self.volume_id.clone();
        let destination = self.destination.as_mut()?;
        match destination.retain_with_fallback(message).await {
            RetentionOutcome::Persisted => None,
            RetentionOutcome::StaleRecordRemoved { persist_error } => {
                let severe = format!(
                    "failed to persist Retained destination journal state after \
                     {MAX_RETAINED_PERSIST_ATTEMPTS} attempts ({persist_error}); \
                     removed the stale Receiving record so restart recovery will not \
                     destroy the retained partial, but durable Retained metadata was \
                     NOT persisted"
                );
                error!(
                    volume_id = %volume_id,
                    error = %persist_error,
                    "failed to persist retained destination journal state; removed stale Receiving record as fail-closed fallback"
                );
                Some(severe)
            }
            RetentionOutcome::Unresolved {
                persist_error,
                remove_error,
            } => {
                let severe = format!(
                    "SEVERE: failed to persist Retained destination journal state \
                     after {MAX_RETAINED_PERSIST_ATTEMPTS} attempts ({persist_error}) \
                     and failed to remove the stale Receiving record ({remove_error}); \
                     restart recovery may destroy the retained partial — preserve the \
                     partial volume before restarting stord"
                );
                error!(
                    volume_id = %volume_id,
                    error = %persist_error,
                    remove_error = %remove_error,
                    "SEVERE: failed to persist retained destination journal state and could not remove stale Receiving record"
                );
                Some(severe)
            }
        }
    }

    /// Run the receiver loop: process incoming messages and write blocks.
    ///
    /// This is spawned as a task and communicates back via the `tx` channel.
    /// However the stream ends, the receiving volume is closed exactly once:
    /// `create_receiving_volume` acquired a backend reference (an iSCSI
    /// session ref) that must be released to keep the backend refcount
    /// balanced.
    pub async fn run(
        mut self,
        mut inbound: Streaming<MigrationMessage>,
        tx: mpsc::Sender<MigrationMessage>,
    ) -> ReceiverOutcome {
        // Explicit rejection paths durably persist `Retained` (or remove the
        // stale active record) before sending their rejection Ack/FinalizeAck
        // in `run_inner`/`handle_chunk`. Do not re-persist here: the ack must
        // already have been ordered after durable retention.
        let result = self.run_inner(&mut inbound, &tx).await;
        if let Err(e) = self.backend.close(&self.volume_id, &self.handle).await {
            warn!(
                volume_id = %self.volume_id,
                error = %e,
                "failed to release receiving volume after migration stream ended"
            );
        }
        match result {
            Ok(RunCompletion::Verified) => ReceiverOutcome::Verified,
            Ok(RunCompletion::RetainedPartial {
                message,
                retention_failure,
            }) => {
                let status =
                    attach_retention_failure(tonic::Status::data_loss(message), &retention_failure);
                ReceiverOutcome::Failed {
                    status,
                    cleanup_partial: false,
                    retention_failure,
                }
            }
            Err(failure) => ReceiverOutcome::Failed {
                status: failure.status,
                cleanup_partial: failure.cleanup_partial,
                retention_failure: failure.retention_failure,
            },
        }
    }

    async fn run_inner(
        &mut self,
        inbound: &mut Streaming<MigrationMessage>,
        tx: &mpsc::Sender<MigrationMessage>,
    ) -> Result<RunCompletion, ReceiverFailure> {
        loop {
            let msg = match tokio::time::timeout(RECEIVER_IDLE_TIMEOUT, inbound.message()).await {
                Ok(result) => match result? {
                    Some(m) => m,
                    None => {
                        warn!(
                            volume_id = %self.volume_id,
                            "inbound stream closed before verified finalization"
                        );
                        return Err(ReceiverFailure::cleanup(tonic::Status::internal(
                            "inbound stream closed before verified finalization",
                        )));
                    }
                },
                Err(_) => {
                    warn!(
                        volume_id = %self.volume_id,
                        idle_timeout_secs = RECEIVER_IDLE_TIMEOUT.as_secs(),
                        "migration receiver idle timeout: closing stalled authorized stream"
                    );
                    return Err(ReceiverFailure::cleanup(tonic::Status::deadline_exceeded(
                        format!(
                            "migration receiver idle for {}s with no message from peer; \
                             closing stream and releasing its admission slot",
                            RECEIVER_IDLE_TIMEOUT.as_secs()
                        ),
                    )));
                }
            };

            match msg.payload {
                Some(migration_message::Payload::Chunk(chunk)) => {
                    self.handle_chunk(&chunk, tx).await?;
                }
                Some(migration_message::Payload::RoundStart(ref rs)) => {
                    debug!(
                        round_num = rs.round_num,
                        dirty_blocks = rs.dirty_block_count,
                        "dirty sync round starting"
                    );
                }
                Some(migration_message::Payload::RoundComplete(ref rc)) => {
                    info!(
                        round_num = rc.round_num,
                        blocks_sent = rc.blocks_sent,
                        bytes_sent = rc.bytes_sent,
                        "dirty sync round complete"
                    );
                    // Acknowledge the round (issue #391): the sender waits
                    // for this Ack after sending RoundComplete. It carries
                    // the highest sequence number processed so far — by
                    // stream ordering that includes every chunk of the
                    // round — so it simultaneously flushes the ack window
                    // and satisfies the sender's round-wait. Sent
                    // unconditionally: even when the interval acks already
                    // covered the round (chunk count a multiple of the
                    // interval), the sender may still be draining.
                    self.send_ack(AckStatus::AckOk, tx).await?;
                }
                Some(migration_message::Payload::FinalSync(ref fs)) => {
                    info!(
                        volume_id = %self.volume_id,
                        vm_paused = fs.vm_paused,
                        "received FinalSync"
                    );
                    // Flush the ack window at the phase boundary so the
                    // sender's post-FinalSync drain completes for chunk
                    // counts that are not a multiple of ack_interval (e.g.
                    // the bulk-copy remainder when no dirty round ran).
                    self.flush_pending_acks(tx).await?;
                }
                Some(migration_message::Payload::FinalizeComplete(ref fc)) => {
                    info!(
                        volume_id = %self.volume_id,
                        total_bytes = fc.total_bytes,
                        total_chunks = fc.total_chunks,
                        "received FinalizeComplete"
                    );

                    // Defense in depth: flush any still-unacknowledged
                    // chunks before the final verdict so the sender observes
                    // full acknowledgment (FinalSync normally already did).
                    self.flush_pending_acks(tx).await?;

                    // Destination verification (issue #392): re-compute the
                    // sender's full-volume digest over the destination and
                    // only then report `verified`. Per-chunk CRC32 catches
                    // corruption *in flight*; this catches corruption of the
                    // assembled volume (bit rot, truncation, external
                    // modification). Fails closed: an unparseable/unknown
                    // digest format or an unreadable destination yields
                    // `verified = false` — `Completed` at the sender
                    // genuinely means "destination verified".
                    let (verified, error_message) =
                        self.verify_destination(&fc.volume_checksum).await;
                    if verified {
                        info!(
                            volume_id = %self.volume_id,
                            blocks_received = self.blocks_received,
                            "destination volume digest verified"
                        );
                    } else {
                        error!(
                            volume_id = %self.volume_id,
                            error = %error_message,
                            "destination volume digest verification failed"
                        );
                    }

                    // A verified destination is committed only after its
                    // Finalized journal phase is durable: a crash after the
                    // verified ack must never make restart recovery delete the
                    // successfully verified volume.
                    if verified {
                        if let Some(ref mut destination) = self.destination {
                            if let Err(e) = destination.mark_finalized().await {
                                error!(
                                    volume_id = %self.volume_id,
                                    error = %e,
                                    "failed to persist destination finalization state"
                                );
                                return Err(ReceiverFailure::cleanup(tonic::Status::internal(
                                    format!(
                                        "failed to persist destination finalization state: {e}"
                                    ),
                                )));
                            }
                        }
                    }

                    // An unverified digest is an explicit fail-closed
                    // rejection that retains the partial. Persist `Retained`
                    // (or remove the stale active record) BEFORE sending
                    // `FinalizeAck{verified:false}`, so a crash immediately
                    // after the peer observes the rejection cannot cause
                    // restart recovery to delete the retained evidence.
                    let retention_failure = if verified {
                        None
                    } else {
                        let retained_message = format!(
                            "destination verification failed; partial receiving volume retained: {error_message}"
                        );
                        self.retain_destination_for_rejection(retained_message)
                            .await
                    };
                    let wire_error_message = match &retention_failure {
                        Some(retention_error) => {
                            format!("{error_message}; {retention_error}")
                        }
                        None => error_message.clone(),
                    };

                    // Send FinalizeAck
                    let ack_error_message = error_message;
                    let ack_msg = MigrationMessage {
                        payload: Some(migration_message::Payload::FinalizeAck(FinalizeAck {
                            verified,
                            error_message: wire_error_message,
                        })),
                    };
                    if tx.send(ack_msg).await.is_err() {
                        if verified {
                            if let Some(ref mut destination) = self.destination {
                                if let Err(e) = destination
                                    .mark_receiving_error(
                                        "failed to send verified FinalizeAck: channel closed"
                                            .to_string(),
                                    )
                                    .await
                                {
                                    warn!(
                                        volume_id = %self.volume_id,
                                        error = %e,
                                        "failed to revert destination journal phase after FinalizeAck send failure"
                                    );
                                }
                            }
                            return Err(ReceiverFailure::cleanup(tonic::Status::internal(
                                "failed to send FinalizeAck: channel closed",
                            )));
                        }
                        // The digest rejection was already durably retained
                        // above; never let a channel-close turn that into a
                        // cleanup/destroy outcome.
                        return Err(ReceiverFailure::retain(tonic::Status::internal(
                            "failed to send FinalizeAck{verified:false}: channel closed",
                        ))
                        .with_retention_failure(retention_failure));
                    }

                    info!(
                        volume_id = %self.volume_id,
                        blocks_received = self.blocks_received,
                        "migration receive complete"
                    );
                    if verified {
                        if let Some(ref destination) = self.destination {
                            if let Err(e) = destination.remove().await {
                                warn!(
                                    volume_id = %self.volume_id,
                                    error = %e,
                                    "migration verified but failed to remove destination journal record; restart recovery will retain the committed volume"
                                );
                            }
                        }
                        return Ok(RunCompletion::Verified);
                    }
                    return Ok(RunCompletion::RetainedPartial {
                        message: format!(
                            "destination verification failed; partial receiving volume retained: {ack_error_message}"
                        ),
                        retention_failure,
                    });
                }
                Some(migration_message::Payload::Error(ref err)) => {
                    error!(
                        volume_id = %self.volume_id,
                        code = ?err.code,
                        message = %err.message,
                        "received MigrationError from sender"
                    );
                    return Err(ReceiverFailure::cleanup(tonic::Status::internal(format!(
                        "sender reported error: {}",
                        err.message
                    ))));
                }
                _ => {
                    warn!(volume_id = %self.volume_id, "unexpected message in receiver loop");
                }
            }
        }
    }

    /// Process a single BlockChunk: verify CRC, write to volume, send Ack if needed.
    async fn handle_chunk(
        &mut self,
        chunk: &chv_stord_api::chv_stord_api::BlockChunk,
        tx: &mpsc::Sender<MigrationMessage>,
    ) -> Result<(), ReceiverFailure> {
        self.last_sequence_num = chunk.sequence_num;

        // Reject chunks that would write past the end of the receiving volume.
        let chunk_end = match chunk.offset.checked_add(chunk.data.len() as u64) {
            Some(end) => end,
            None => {
                let status = tonic::Status::invalid_argument(format!(
                    "BlockChunk at offset {} overflows u64",
                    chunk.offset
                ));
                let retention_failure = self
                    .retain_destination_for_rejection(status.message().to_string())
                    .await;
                return Err(
                    ReceiverFailure::retain(status).with_retention_failure(retention_failure)
                );
            }
        };
        if chunk_end > self.size_bytes {
            let status = tonic::Status::invalid_argument(format!(
                "BlockChunk at offset {} with {} bytes exceeds volume size {}",
                chunk.offset,
                chunk.data.len(),
                self.size_bytes
            ));
            let retention_failure = self
                .retain_destination_for_rejection(status.message().to_string())
                .await;
            return Err(ReceiverFailure::retain(status).with_retention_failure(retention_failure));
        }

        // Verify CRC32 (skip for sparse blocks)
        if !chunk.is_sparse {
            let computed_crc = crc32fast::hash(&chunk.data);
            if computed_crc != chunk.crc32 {
                warn!(
                    offset = chunk.offset,
                    sequence = chunk.sequence_num,
                    expected_crc = chunk.crc32,
                    computed_crc,
                    "CRC mismatch"
                );
                let rejection_message = format!("CRC mismatch at offset {}", chunk.offset);
                // Persist `Retained`/remove the stale journal record BEFORE
                // sending AckCrcMismatch so a crash right after the peer
                // observes the rejection cannot let restart recovery delete
                // the retained partial.
                let retention_failure = self
                    .retain_destination_for_rejection(rejection_message.clone())
                    .await;
                let ack_msg = MigrationMessage {
                    payload: Some(migration_message::Payload::Ack(Ack {
                        last_offset: chunk.offset,
                        last_sequence_num: chunk.sequence_num,
                        status: AckStatus::AckCrcMismatch.into(),
                    })),
                };
                if tx.send(ack_msg).await.is_err() {
                    warn!(
                        volume_id = %self.volume_id,
                        offset = chunk.offset,
                        "failed to send AckCrcMismatch after durably retaining partial; keeping retained outcome"
                    );
                    return Err(ReceiverFailure::retain(tonic::Status::data_loss(format!(
                        "{rejection_message}; failed to send AckCrcMismatch: channel closed"
                    )))
                    .with_retention_failure(retention_failure));
                }
                return Err(
                    ReceiverFailure::retain(tonic::Status::data_loss(rejection_message))
                        .with_retention_failure(retention_failure),
                );
            }
        }

        // Write the block
        if chunk.is_sparse {
            // For sparse blocks, write zeros. If the volume is sparse-allocated,
            // the backend may optimize this away.
            let zeros = vec![0u8; chunk.data.len().max(1)];
            // Only write if there's a meaningful block size. Sparse blocks with
            // empty data means the backend should already have zeros.
            if !chunk.data.is_empty() {
                self.backend
                    .write_block(&self.volume_id, &self.handle, chunk.offset, &zeros)
                    .await
                    .map_err(|e| {
                        ReceiverFailure::cleanup(tonic::Status::internal(format!(
                            "write_block failed at offset {}: {e}",
                            chunk.offset
                        )))
                    })?;
            }
            // If data is empty and is_sparse, skip write (volume was zero-initialized)
        } else {
            self.backend
                .write_block(&self.volume_id, &self.handle, chunk.offset, &chunk.data)
                .await
                .map_err(|e| {
                    ReceiverFailure::cleanup(tonic::Status::internal(format!(
                        "write_block failed at offset {}: {e}",
                        chunk.offset
                    )))
                })?;
        }

        self.blocks_received += 1;
        self.blocks_since_last_ack += 1;
        self.last_offset = chunk.offset;

        // Send Ack every ack_interval blocks
        if self.blocks_since_last_ack >= self.ack_interval {
            self.send_ack(AckStatus::AckOk, tx).await?;
        }

        Ok(())
    }

    /// Send an `Ack` covering everything processed so far.
    ///
    /// `last_sequence_num`/`last_offset` are the receiver's cumulative
    /// progress; the sender uses them to slide its send window and to
    /// complete its per-phase drain loops.
    async fn send_ack(
        &mut self,
        status: AckStatus,
        tx: &mpsc::Sender<MigrationMessage>,
    ) -> Result<(), ReceiverFailure> {
        let ack_msg = MigrationMessage {
            payload: Some(migration_message::Payload::Ack(Ack {
                last_offset: self.last_offset,
                last_sequence_num: self.last_sequence_num,
                status: status.into(),
            })),
        };
        tx.send(ack_msg).await.map_err(|_| {
            ReceiverFailure::cleanup(tonic::Status::internal(
                "failed to send Ack: channel closed",
            ))
        })?;
        self.blocks_since_last_ack = 0;
        Ok(())
    }

    /// Verify the destination volume against the sender's finalize digest.
    ///
    /// Returns `(verified, error_message)` for the `FinalizeAck`. Every
    /// failure path — unknown/unparseable digest format, unreadable
    /// destination, digest mismatch — returns `verified = false` with a
    /// precise, content-free message (algorithm names and hex digests
    /// only; never volume data).
    async fn verify_destination(&self, volume_checksum: &[u8]) -> (bool, String) {
        let expected = match volume_digest::parse_volume_digest(volume_checksum) {
            Ok(expected) => expected,
            // Fail closed on unknown/unsupported digest formats so a
            // future algorithm change is detected, not misverified.
            Err(reason) => return (false, reason),
        };
        let actual = match volume_digest::compute_volume_digest(
            self.backend.as_ref(),
            &self.volume_id,
            &self.handle,
            self.size_bytes,
        )
        .await
        {
            Ok(actual) => actual,
            Err(e) => {
                return (
                    false,
                    format!("failed to compute destination volume digest: {e}"),
                )
            }
        };
        if actual == expected {
            (true, String::new())
        } else {
            (
                false,
                format!(
                    "destination digest mismatch: expected {}, got {}",
                    expected.display(),
                    actual.display()
                ),
            )
        }
    }

    /// Flush the ack window at a phase boundary: send the outstanding Ack
    /// if any chunks are unacknowledged.
    ///
    /// The sender drains each phase until its last acknowledged sequence
    /// equals the last sequence it sent. Without this flush, any phase
    /// whose chunk count is not a multiple of `ack_interval` would leave
    /// the sender waiting until its 30 s timeout (issue #391).
    async fn flush_pending_acks(
        &mut self,
        tx: &mpsc::Sender<MigrationMessage>,
    ) -> Result<(), ReceiverFailure> {
        if self.blocks_since_last_ack == 0 {
            return Ok(());
        }
        debug!(
            volume_id = %self.volume_id,
            pending = self.blocks_since_last_ack,
            sequence = self.last_sequence_num,
            "flushing ack window at phase boundary"
        );
        self.send_ack(AckStatus::AckOk, tx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_stord_api::chv_stord_api::{BlockChunk, FinalizeComplete};
    use chv_stord_backends::LocalFileBackend;

    fn receiver_with_journal(
        journal: Arc<MigrationJournal>,
        runtime_dir: &std::path::Path,
        record: DestinationRecord,
    ) -> MigrationReceiver<LocalFileBackend> {
        let backend = Arc::new(LocalFileBackend::new(runtime_dir.to_path_buf()));
        MigrationReceiver::new(
            backend,
            record.volume_id.clone(),
            record.handle.clone(),
            record.size_bytes,
        )
        .with_destination_journal(journal, record)
    }

    fn destination_record(volume_id: &str) -> DestinationRecord {
        DestinationRecord {
            schema_version: MIGRATION_JOURNAL_SCHEMA_VERSION,
            generation: 1,
            volume_id: volume_id.to_string(),
            peer: "source-node".to_string(),
            size_bytes: 1024,
            format: "raw".to_string(),
            phase: DestinationPhase::Receiving,
            handle: format!("local-{volume_id}-{volume_id}.img"),
            backend_id: "local".to_string(),
            backend_class: "local".to_string(),
            locator: format!("{volume_id}.img"),
            preexisting_artifact: Some(false),
            error_message: String::new(),
            updated_at_unix_ms: 123,
        }
    }

    fn finalize_rejection_message() -> MigrationMessage {
        MigrationMessage {
            payload: Some(migration_message::Payload::FinalizeComplete(
                FinalizeComplete {
                    total_bytes: 1024,
                    total_chunks: 0,
                    volume_checksum: b"not-a-valid-digest".to_vec(),
                },
            )),
        }
    }

    /// Minimal tonic decoder that yields pre-queued messages for each gRPC
    /// frame in the in-memory inbound body.
    struct QueuedDecoder {
        messages: std::collections::VecDeque<MigrationMessage>,
    }

    impl tonic::codec::Decoder for QueuedDecoder {
        type Item = MigrationMessage;
        type Error = tonic::Status;

        fn decode(
            &mut self,
            _src: &mut tonic::codec::DecodeBuf<'_>,
        ) -> Result<Option<Self::Item>, Self::Error> {
            Ok(self.messages.pop_front())
        }
    }

    fn inbound_stream(messages: Vec<MigrationMessage>) -> Streaming<MigrationMessage> {
        let mut framed = Vec::new();
        for _ in &messages {
            // grpc frame header: uncompressed, zero-byte payload.
            framed.extend_from_slice(&[0u8; 5]);
        }
        tonic::Streaming::new_request(
            QueuedDecoder {
                messages: messages.into(),
            },
            http_body_util::Full::new(tonic::codegen::Bytes::from(framed)),
            None,
            None,
        )
    }

    async fn wait_for_journal_state(
        journal: &MigrationJournal,
        description: &str,
        mut ready: impl FnMut(&[crate::migration::journal::JournalRecord]) -> bool,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let records = journal.load_all().await.unwrap();
                if ready(&records) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {description}"));
    }

    #[tokio::test]
    async fn retain_persists_retained_phase() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let record = destination_record("vol-retain-ok");
        journal.persist_destination(&record).await.unwrap();
        let mut destination = DestinationJournal::new(journal.clone(), record);
        assert_eq!(
            destination
                .retain_with_fallback("CRC mismatch".to_string())
                .await,
            RetentionOutcome::Persisted
        );
        let records = journal.load_all().await.unwrap();
        assert!(matches!(
            records.as_slice(),
            [crate::migration::journal::JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Retained
                    && record.error_message == "CRC mismatch"
        ));
    }

    #[tokio::test]
    async fn retain_persist_failure_removes_stale_receiving_record() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let record = destination_record("vol-retain-fail");
        journal.persist_destination(&record).await.unwrap();
        journal.set_test_fail_destination_persist(true);

        let mut destination = DestinationJournal::new(journal.clone(), record);
        let outcome = destination
            .retain_with_fallback("CRC mismatch".to_string())
            .await;
        assert!(
            matches!(outcome, RetentionOutcome::StaleRecordRemoved { .. }),
            "unexpected retention outcome: {outcome:?}"
        );
        assert!(
            journal.load_all().await.unwrap().is_empty(),
            "fail-closed fallback must not leave a Receiving record that restart recovery would destroy"
        );

        let status = attach_retention_failure(
            tonic::Status::data_loss("CRC mismatch"),
            &Some("durable Retained metadata was NOT persisted".to_string()),
        );
        assert_eq!(status.code(), tonic::Code::DataLoss);
        assert!(status.message().contains("NOT persisted"), "{status}");
    }

    #[tokio::test]
    async fn retain_failure_with_failed_removal_is_unresolved_and_severe() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let record = destination_record("vol-retain-unresolved");
        journal.persist_destination(&record).await.unwrap();
        journal.set_test_fail_destination_persist(true);
        journal.set_test_fail_destination_remove(true);

        let mut destination = DestinationJournal::new(journal.clone(), record.clone());
        let outcome = destination
            .retain_with_fallback("CRC mismatch".to_string())
            .await;
        assert!(
            matches!(outcome, RetentionOutcome::Unresolved { .. }),
            "unexpected retention outcome: {outcome:?}"
        );
        assert!(
            matches!(
                journal.load_all().await.unwrap().as_slice(),
                [crate::migration::journal::JournalRecord::Destination(record)]
                    if record.phase == DestinationPhase::Receiving
            ),
            "when both persistence and removal fail the stale Receiving record remains (severe)"
        );

        let mut receiver = receiver_with_journal(journal.clone(), dir.path(), record);
        let severe = receiver
            .retain_destination_for_rejection("CRC mismatch".to_string())
            .await
            .expect("unresolved retention must surface a severe failure message");
        assert!(severe.contains("SEVERE"), "{severe}");
        assert!(
            severe.contains("preserve the partial volume before restarting stord"),
            "{severe}"
        );
    }

    #[tokio::test]
    async fn crc_rejection_neutralizes_stale_record_before_ack_is_observable() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let record = destination_record("vol-crc-order");
        journal.persist_destination(&record).await.unwrap();
        journal.set_test_fail_destination_persist(true);
        let mut receiver = receiver_with_journal(journal.clone(), dir.path(), record);

        // Fill the one-slot ack channel so the receiver's send blocks until
        // this test drains the channel. Persistence/neutralization must have
        // happened before the send can become observable.
        let (tx, mut rx) = mpsc::channel::<MigrationMessage>(1);
        tx.send(MigrationMessage { payload: None }).await.unwrap();
        let chunk = chv_stord_api::chv_stord_api::BlockChunk {
            offset: 0,
            data: vec![0xAB; 64],
            crc32: 0,
            is_sparse: false,
            sequence_num: 1,
        };
        let task = tokio::spawn(async move { receiver.handle_chunk(&chunk, &tx).await });

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if journal.load_all().await.unwrap().is_empty() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("stale Receiving record must be neutralized before Ack is sent");
        assert!(
            !task.is_finished(),
            "ack send must still be blocked on the full channel at this point"
        );

        // Drain the filler, then observe the rejection Ack and outcome.
        assert!(rx.recv().await.is_some());
        let ack = rx.recv().await.expect("CRC mismatch Ack must be sent");
        assert!(matches!(
            ack.payload,
            Some(migration_message::Payload::Ack(Ack { status, .. }))
                if status == i32::from(AckStatus::AckCrcMismatch)
        ));
        let failure = task
            .await
            .unwrap()
            .expect_err("CRC mismatch must fail the receiver stream");
        assert!(
            !failure.cleanup_partial,
            "CRC rejection retains the partial"
        );
        let retention_failure = failure
            .retention_failure
            .expect("neutralized fallback must be surfaced");
        assert!(
            retention_failure.contains("NOT persisted"),
            "{retention_failure}"
        );
        assert!(
            journal.load_all().await.unwrap().is_empty(),
            "restart recovery must not see a destructive Receiving record"
        );
    }

    #[tokio::test]
    async fn finalize_rejection_persists_retained_before_verified_false_ack_is_observable() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let record = destination_record("vol-digest-order");
        std::fs::write(
            dir.path().join(format!("{}.img", record.volume_id)),
            vec![0u8; record.size_bytes as usize],
        )
        .unwrap();
        journal.persist_destination(&record).await.unwrap();
        let receiver = receiver_with_journal(journal.clone(), dir.path(), record);

        // Fill the one-slot response channel so FinalizeAck cannot be sent
        // until this test drains the filler. The journal must already be
        // Retained at that point.
        let (tx, mut rx) = mpsc::channel::<MigrationMessage>(1);
        tx.send(MigrationMessage { payload: None }).await.unwrap();
        let task = tokio::spawn(async move {
            receiver
                .run(inbound_stream(vec![finalize_rejection_message()]), tx)
                .await
        });

        wait_for_journal_state(&journal, "Retained phase before FinalizeAck", |records| {
            matches!(
                records,
                [crate::migration::journal::JournalRecord::Destination(record)]
                    if record.phase == DestinationPhase::Retained
                        && record.error_message.contains("destination verification failed")
            )
        })
        .await;
        assert!(
            !task.is_finished(),
            "FinalizeAck send must still be blocked on the full response channel"
        );

        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("draining filler must complete")
                .is_some()
        );
        let ack = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("FinalizeAck must arrive promptly after draining")
            .expect("expected FinalizeAck");
        match ack.payload {
            Some(migration_message::Payload::FinalizeAck(ack)) => {
                assert!(!ack.verified, "invalid digest must not verify");
                assert!(!ack.error_message.is_empty());
            }
            other => panic!("expected FinalizeAck, got {other:?}"),
        }

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .expect("receiver must finish once the response channel drains")
            .unwrap();
        match outcome {
            ReceiverOutcome::Failed {
                status,
                cleanup_partial,
                retention_failure,
            } => {
                assert_eq!(status.code(), tonic::Code::DataLoss);
                assert!(!cleanup_partial, "digest rejection retains the partial");
                assert!(retention_failure.is_none());
            }
            other => panic!("expected retained failure outcome, got {other:?}"),
        }
        let records = journal.load_all().await.unwrap();
        assert!(matches!(
            records.as_slice(),
            [crate::migration::journal::JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Retained
        ));
    }

    #[tokio::test]
    async fn out_of_bounds_rejection_persists_retained_with_blocked_response_channel() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Arc::new(MigrationJournal::for_runtime_dir(dir.path()));
        let record = destination_record("vol-oob-order");
        journal.persist_destination(&record).await.unwrap();
        let receiver = receiver_with_journal(journal.clone(), dir.path(), record.clone());

        let data = vec![0xABu8; 64];
        let chunk = MigrationMessage {
            payload: Some(migration_message::Payload::Chunk(BlockChunk {
                offset: record.size_bytes,
                crc32: crc32fast::hash(&data),
                data,
                is_sparse: false,
                sequence_num: 1,
            })),
        };
        let (tx, mut rx) = mpsc::channel::<MigrationMessage>(1);
        tx.send(MigrationMessage { payload: None }).await.unwrap();
        let task = tokio::spawn(async move { receiver.run(inbound_stream(vec![chunk]), tx).await });

        // A full response channel must not delay or alter the fail-closed
        // outcome: rejection returns only after the retained journal phase is
        // durable (the channel stays full because out-of-bounds sends no Ack).
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .expect("out-of-bounds rejection must not block on the full response channel")
            .unwrap();
        match outcome {
            ReceiverOutcome::Failed {
                status,
                cleanup_partial,
                retention_failure,
            } => {
                assert_eq!(status.code(), tonic::Code::InvalidArgument);
                assert!(
                    !cleanup_partial,
                    "out-of-bounds rejection retains the partial"
                );
                assert!(retention_failure.is_none());
            }
            other => panic!("expected retained failure outcome, got {other:?}"),
        }
        let records = journal.load_all().await.unwrap();
        assert!(matches!(
            records.as_slice(),
            [crate::migration::journal::JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Retained
                    && record.error_message.contains("exceeds volume size")
        ));
        assert!(
            rx.try_recv().is_ok(),
            "the filler must still be the only queued response"
        );
        assert!(
            rx.try_recv().is_err(),
            "out-of-bounds rejection must not send any Ack"
        );
    }

    #[tokio::test]
    async fn closing_response_channel_after_retention_keeps_cleanup_off_and_journal_state() {
        // --- Retained was persisted, then the response channel closes ---
        let retained_dir = tempfile::tempdir().unwrap();
        let retained_journal = Arc::new(MigrationJournal::for_runtime_dir(retained_dir.path()));
        let retained_record = destination_record("vol-close-retained");
        std::fs::write(
            retained_dir
                .path()
                .join(format!("{}.img", retained_record.volume_id)),
            vec![0u8; retained_record.size_bytes as usize],
        )
        .unwrap();
        retained_journal
            .persist_destination(&retained_record)
            .await
            .unwrap();
        let retained_receiver = receiver_with_journal(
            retained_journal.clone(),
            retained_dir.path(),
            retained_record,
        );
        let (retained_tx, retained_rx) = mpsc::channel::<MigrationMessage>(1);
        retained_tx
            .send(MigrationMessage { payload: None })
            .await
            .unwrap();
        let retained_task = tokio::spawn(async move {
            retained_receiver
                .run(
                    inbound_stream(vec![finalize_rejection_message()]),
                    retained_tx,
                )
                .await
        });
        wait_for_journal_state(
            &retained_journal,
            "Retained before channel close",
            |records| {
                matches!(
                    records,
                    [crate::migration::journal::JournalRecord::Destination(record)]
                        if record.phase == DestinationPhase::Retained
                )
            },
        )
        .await;
        assert!(
            !retained_task.is_finished(),
            "FinalizeAck send must still be waiting on the full channel"
        );
        drop(retained_rx);
        let retained_outcome =
            tokio::time::timeout(std::time::Duration::from_secs(2), retained_task)
                .await
                .expect("closed response channel must unblock the receiver promptly")
                .unwrap();
        match retained_outcome {
            ReceiverOutcome::Failed {
                status,
                cleanup_partial,
                retention_failure,
            } => {
                assert_eq!(status.code(), tonic::Code::Internal);
                assert!(
                    !cleanup_partial,
                    "a channel close after retention must never destroy retained evidence"
                );
                assert!(retention_failure.is_none());
            }
            other => panic!("expected retained failure outcome, got {other:?}"),
        }
        let records = retained_journal.load_all().await.unwrap();
        assert!(matches!(
            records.as_slice(),
            [crate::migration::journal::JournalRecord::Destination(record)]
                if record.phase == DestinationPhase::Retained
        ));

        // --- Retained persistence failed, stale record removed, then channel closes ---
        let neutralized_dir = tempfile::tempdir().unwrap();
        let neutralized_journal =
            Arc::new(MigrationJournal::for_runtime_dir(neutralized_dir.path()));
        let neutralized_record = destination_record("vol-close-neutralized");
        neutralized_journal
            .persist_destination(&neutralized_record)
            .await
            .unwrap();
        neutralized_journal.set_test_fail_destination_persist(true);
        let neutralized_receiver = receiver_with_journal(
            neutralized_journal.clone(),
            neutralized_dir.path(),
            neutralized_record,
        );
        let (neutralized_tx, neutralized_rx) = mpsc::channel::<MigrationMessage>(1);
        neutralized_tx
            .send(MigrationMessage { payload: None })
            .await
            .unwrap();
        let neutralized_task = tokio::spawn(async move {
            neutralized_receiver
                .run(
                    inbound_stream(vec![finalize_rejection_message()]),
                    neutralized_tx,
                )
                .await
        });
        wait_for_journal_state(
            &neutralized_journal,
            "stale Receiving record removed before channel close",
            |records| records.is_empty(),
        )
        .await;
        assert!(
            !neutralized_task.is_finished(),
            "FinalizeAck send must still be waiting on the full channel"
        );
        drop(neutralized_rx);
        let neutralized_outcome =
            tokio::time::timeout(std::time::Duration::from_secs(2), neutralized_task)
                .await
                .expect("closed response channel must unblock the receiver promptly")
                .unwrap();
        match neutralized_outcome {
            ReceiverOutcome::Failed {
                status,
                cleanup_partial,
                retention_failure,
            } => {
                assert_eq!(status.code(), tonic::Code::Internal);
                assert!(
                    !cleanup_partial,
                    "a channel close after neutralization must never destroy retained evidence"
                );
                let retention_failure =
                    retention_failure.expect("neutralized fallback must be surfaced");
                assert!(
                    retention_failure.contains("NOT persisted"),
                    "{retention_failure}"
                );
            }
            other => panic!("expected retained failure outcome, got {other:?}"),
        }
        assert!(
            neutralized_journal.load_all().await.unwrap().is_empty(),
            "stale destructive Receiving record must stay removed"
        );
    }
}

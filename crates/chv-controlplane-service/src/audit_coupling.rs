//! Shared request-scoped handle for adopted audit-outbox mutations (#706).
//!
//! Every adopted gRPC service (enrollment, reconcile, lifecycle) receives an
//! [`AdoptedAudit`] from its adapter. It bundles the pre-minted outbox row the
//! service enqueues inside its mutation transaction with the per-request
//! committed flag the adapter's check-or-insert consults afterwards.

use chv_controlplane_store::AuditOutboxInsert;

/// Handler-side handle to one adopted mutation's audit evidence (#706).
///
/// Mirrors the BFF's `AuditOutboxTicket`: [`Self::insert`] is the
/// pre-minted outbox row the service enqueues inside its final mutation
/// transaction, and the committed flag is flipped only when the store
/// reports that its enqueue committed. A replay that enqueues nothing
/// (an already-accepted operation) must not flip it: the gRPC adapter then
/// records that request by the direct path. The adapter's check-or-insert
/// reads the flag to tell "nothing was enqueued" from "the evidence is
/// durable even though the final check failed", so a check error can never
/// produce a duplicate row.
pub struct AdoptedAudit<'a> {
    insert: &'a AuditOutboxInsert,
    committed: &'a std::sync::atomic::AtomicBool,
}

impl<'a> AdoptedAudit<'a> {
    pub fn new(
        insert: &'a AuditOutboxInsert,
        committed: &'a std::sync::atomic::AtomicBool,
    ) -> Self {
        Self { insert, committed }
    }

    /// The row to enqueue in the mutation's final transaction.
    pub fn insert(&self) -> &AuditOutboxInsert {
        self.insert
    }

    /// Record that this request's enqueue committed with its mutation.
    /// Called after an adopted store call reports that its enqueue is
    /// committed (the store enqueues as its last fallible statement).
    /// A replay that enqueues nothing must not call this: its request is
    /// recorded by the direct path instead.
    pub fn mark_committed(&self) {
        self.committed
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn was_committed(&self) -> bool {
        self.committed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

//! Replay/single-flight fence for the legacy volume copy handlers (#959).
//!
//! In `legacy` authority mode the agent's `snapshot_volume`, `restore_volume`,
//! and `clone_volume` handlers copy synchronously and return only when stord is
//! done. The control plane's dispatch deadline can cancel such a copy and
//! re-dispatch the same `operation_id`; before this fence every re-dispatch
//! started a second copy. The Core-managed handlers do not need this: they
//! journal and replay through the Core store.
//!
//! This module is deliberately small and per-`AgentServer`. It records:
//!
//! * a **live** entry per `operation_id` for as long as the handler future
//!   owns a [`CopyGuard`], plus the resource that copy holds;
//! * a **completed** entry holding the terminal `ResultMeta` (success or typed
//!   refusal) and its completion instant.
//!
//! Behaviour:
//!
//! * the same `operation_id` while its copy is live → [`Admission::Busy`] (the
//!   handler returns the existing `in_progress` ack) and stord is not called;
//! * a different `operation_id` that conflicts on any resource key while a
//!   copy is live → [`Admission::Busy`] as well, never a concurrent copy.
//!   Every copy uses the single `volume:<id>` namespace: snapshot/restore
//!   reserve their volume, and clone atomically reserves *both* endpoints as
//!   `volume:<source>` and `volume:<target>`. That makes `A→B` conflict with
//!   `B→C`/`C→B` (the shared endpoint is read by one copy and written by the
//!   other) and with a snapshot/restore of either endpoint, while disjoint
//!   clones still run concurrently;
//! * after completion, a replay carrying the
//!   [`chv_common::LEGACY_COPY_REPLAY_METADATA_KEY`] marker (a post-#959
//!   control plane) → [`Admission::Replay`] with the cached ack verbatim;
//! * after completion, a dispatch without the marker (a pre-#959 control plane)
//!   starts normally, matching the agent's historical behaviour.
//!
//! The live-duplicate bullets above describe `SnapshotVolume` / `CloneVolume`
//! in both modes, and `RestoreVolume` only when the marker is present. For
//! those fenced dispatches a live duplicate is suppressed as well, so the
//! marker changes whether a *completed* operation is replayed — not whether
//! the first dispatch runs. The one exception is `RestoreVolume` without the
//! marker, which bypasses the fence entirely (next paragraph).
//!
//! Restore asymmetry (#959 PR 2): `snapshot_volume` and `clone_volume` fence
//! in both modes because the existing control plane already treats their
//! `in_progress` ack as a non-terminal observation. `restore_volume` is
//! fenced **only when the marker is present**, because the pre-#959 control
//! plane's generic ack path maps every non-`ok` restore ack to terminal
//! `Failed`/`DISPATCH_FAILED` (and clears the in-flight marker). Without the
//! marker a duplicate restore therefore keeps the exact pre-#959 behaviour:
//! it starts the copy again rather than returning `in_progress` — including
//! when the first copy is still live. PR 3 teaches the control plane to
//! observe legacy restores and can then send the marker.
//!
//! Dropping the handler future (control-plane timeout, client disconnect,
//! task abort) drops its [`CopyGuard`], which removes the live entry and
//! releases the resource. The cleanup does not depend on the handler reaching
//! its end.
//!
//! Bounds: completed entries are capped ([`DEFAULT_COMPLETED_CAPACITY`]) and
//! expire after [`DEFAULT_COMPLETED_TTL`]; eviction only ever touches completed
//! entries. The live map is bounded too, and if a new copy would exceed it the
//! fence fails closed with [`BusyReason::CapacityExhausted`] instead of
//! evicting live state.
//!
//! The whole state sits behind one `std::sync::Mutex`, held only to
//! check/insert/remove — never across an `.await`. The fence is in-process:
//! an agent restart loses both live and completed entries, so a copy that was
//! live at restart is no longer observed as such. That is safe because the
//! control plane still owns the operation journal and a re-dispatch after
//! restart is an ordinary first dispatch (the historical behaviour); it only
//! means a terminal ack is not replayed across an agent restart.

use control_plane_node_api::control_plane_node_api as proto;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Completed-operation cache bound. Mirrors the other bounded in-process
/// registries in this crate (e.g. migration cancel tombstones).
pub const DEFAULT_COMPLETED_CAPACITY: usize = 256;

/// How long a terminal ack stays replayable. One hour comfortably covers the
/// control plane's retry/observation windows while keeping memory bounded.
pub const DEFAULT_COMPLETED_TTL: Duration = Duration::from_secs(60 * 60);

/// Live-copy bound. A node runs a handful of volume copies at once (the
/// control-plane lane will cap concurrency well below this); the bound exists
/// only so a pathological dispatcher cannot grow the map without limit.
pub const DEFAULT_LIVE_CAPACITY: usize = 64;

/// What a copy operates on. Volume snapshot/restore hold the volume id; clone
/// holds *both* ends of the pair, because the source is read and the target is
/// written by the same copy and neither may overlap another copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyResource {
    Volume(String),
    Clone {
        source_volume_id: String,
        target_volume_id: String,
    },
}

impl CopyResource {
    /// Normalized resource keys the copy holds. All copies share the single
    /// `volume:<id>` namespace so they conflict regardless of copy kind:
    ///
    /// * snapshot/restore reserve their one volume;
    /// * clone reserves both endpoints. `A→B` therefore conflicts with `B→C`
    ///   and `C→B` (a shared endpoint read by one copy and written by the
    ///   other), with the reversed `B→A`, and with a snapshot/restore of `A`
    ///   or `B`.
    ///
    /// A degenerate clone onto itself yields one key rather than a duplicate.
    fn keys(&self) -> Vec<String> {
        match self {
            Self::Volume(volume_id) => vec![volume_key(volume_id)],
            Self::Clone {
                source_volume_id,
                target_volume_id,
            } => {
                let source = volume_key(source_volume_id);
                let target = volume_key(target_volume_id);
                if source == target {
                    vec![source]
                } else {
                    vec![source, target]
                }
            }
        }
    }
}

fn volume_key(volume_id: &str) -> String {
    format!("volume:{volume_id}")
}

/// Whether a completed operation may be replayed. Driven by the request
/// metadata marker, not by the agent's advertised capability: the agent is
/// always capable, the control plane opts in per dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayMode {
    /// Pre-#959 control plane: suppress concurrent duplicates, but a completed
    /// operation is not replayed (the next dispatch runs as it always did).
    LiveOnly,
    /// Post-#959 control plane: also replay the cached terminal ack.
    LiveAndTerminal,
}

impl ReplayMode {
    pub fn from_marker(marker_present: bool) -> Self {
        if marker_present {
            Self::LiveAndTerminal
        } else {
            Self::LiveOnly
        }
    }
}

/// Why an admission did not start a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyReason {
    /// The same `operation_id` is already copying on this node.
    SameOperationRunning,
    /// A different operation holds one of the resource keys.
    ResourceBusy,
    /// The live map is at its bound; fail closed instead of evicting live
    /// state.
    CapacityExhausted,
}

impl BusyReason {
    /// Human summary carried by the `in_progress` ack. The status spelling is
    /// the existing `chv_common::ACK_STATUS_IN_PROGRESS`, never a new one.
    pub fn summary(self) -> &'static str {
        match self {
            Self::SameOperationRunning => {
                "this legacy volume copy operation is still running on the node; replay when it completes"
            }
            Self::ResourceBusy => {
                "another legacy volume copy is already running on this resource; retry after it completes"
            }
            Self::CapacityExhausted => {
                "too many legacy volume copies are running on this node; retry later"
            }
        }
    }
}

/// Result of [`LegacyCopyReplay::admit`].
pub enum Admission {
    /// The caller owns the copy. The guard releases the fence on drop and
    /// caches the terminal ack when [`CopyGuard::complete`] is called.
    Start(CopyGuard),
    /// A completed operation: return this ack verbatim, do not copy.
    Replay(proto::ResultMeta),
    /// A copy is live for this operation/resource, or live capacity is
    /// exhausted: return an `in_progress` ack.
    Busy(BusyReason),
}

struct CompletedEntry {
    result: proto::ResultMeta,
    completed_at: Instant,
}

struct ReplayState {
    /// Live operation ids → the resource keys they reserved. The keys are also
    /// present in `resources`; releasing either half must go through the same
    /// operation so a multi-key clone reservation is freed atomically.
    live: HashMap<String, Vec<String>>,
    /// Resource key → owning operation id.
    resources: HashMap<String, String>,
    completed: HashMap<String, CompletedEntry>,
    /// Insertion order of `completed`, oldest first, for TTL/capacity eviction.
    completed_order: VecDeque<String>,
}

impl ReplayState {
    fn new() -> Self {
        Self {
            live: HashMap::new(),
            resources: HashMap::new(),
            completed: HashMap::new(),
            completed_order: VecDeque::new(),
        }
    }

    /// Drop expired completed entries from the front. Insertion order is
    /// completion order, so the front is always the oldest. Stale order ids
    /// (an entry removed by an explicit overwrite) are skipped. Live entries
    /// are never touched here.
    fn prune_completed(&mut self, now: Instant, ttl: Duration) {
        while let Some(operation_id) = self.completed_order.front().cloned() {
            match self.completed.get(&operation_id) {
                Some(entry) if now.saturating_duration_since(entry.completed_at) < ttl => break,
                Some(_) => {
                    self.completed_order.pop_front();
                    self.completed.remove(&operation_id);
                }
                None => {
                    self.completed_order.pop_front();
                }
            }
        }
    }

    /// Evict the oldest completed entry. Callers only invoke this when the
    /// completed map is at capacity; the live map is never a candidate.
    fn evict_oldest_completed(&mut self) {
        if let Some(operation_id) = self.completed_order.pop_front() {
            self.completed.remove(&operation_id);
        }
    }
}

/// Per-agent legacy-copy replay fence. Construct one per [`AgentServer`] so
/// tests and independent servers do not share state.
///
/// [`AgentServer`]: crate::agent_server::AgentServer
pub struct LegacyCopyReplay {
    state: Mutex<ReplayState>,
    live_capacity: usize,
    completed_capacity: usize,
    completed_ttl: Duration,
}

impl Default for LegacyCopyReplay {
    fn default() -> Self {
        Self::new()
    }
}

impl LegacyCopyReplay {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_LIVE_CAPACITY,
            DEFAULT_COMPLETED_CAPACITY,
            DEFAULT_COMPLETED_TTL,
        )
    }

    /// Testable bounds. `completed_ttl == Duration::ZERO` makes every
    /// completed entry immediately ineligible for replay, which lets tests pin
    /// TTL eviction without sleeping.
    pub fn with_limits(
        live_capacity: usize,
        completed_capacity: usize,
        completed_ttl: Duration,
    ) -> Self {
        Self {
            state: Mutex::new(ReplayState::new()),
            live_capacity,
            completed_capacity,
            completed_ttl,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReplayState> {
        // A panic while the lock is held cannot leave partially written state:
        // every mutation is a short insert/remove under this mutex. Recover the
        // guard so one panicked handler cannot wedge all later copies.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Check for a replay/live conflict and, when clear, atomically reserve the
    /// operation and *all* of its resource keys. The caller must hold the
    /// returned guard for the whole copy window.
    pub fn admit(
        self: &Arc<Self>,
        operation_id: &str,
        resource: CopyResource,
        mode: ReplayMode,
    ) -> Admission {
        let now = Instant::now();
        let resource_keys = resource.keys();
        let mut state = self.lock();
        state.prune_completed(now, self.completed_ttl);

        if mode == ReplayMode::LiveAndTerminal {
            if let Some(entry) = state.completed.get(operation_id) {
                return Admission::Replay(entry.result.clone());
            }
        }

        if state.live.contains_key(operation_id) {
            return Admission::Busy(BusyReason::SameOperationRunning);
        }

        if state.live.len() >= self.live_capacity {
            return Admission::Busy(BusyReason::CapacityExhausted);
        }

        // Check every key before inserting any: a clone's two-endpoint
        // reservation must be all-or-nothing. A partial insert would leak a
        // key that no live operation owns after a `CapacityExhausted`-style
        // rejection, blocking later copies on that volume forever.
        for key in &resource_keys {
            if let Some(owner) = state.resources.get(key) {
                if owner != operation_id {
                    return Admission::Busy(BusyReason::ResourceBusy);
                }
            }
        }

        // A pre-#959 replay of an already-completed operation starts a fresh
        // copy, matching historical behaviour. Drop the stale terminal entry
        // so this attempt becomes the authoritative one.
        if state.completed.remove(operation_id).is_some() {
            state
                .completed_order
                .retain(|candidate| candidate != operation_id);
        }

        for key in &resource_keys {
            state
                .resources
                .insert(key.clone(), operation_id.to_string());
        }
        state
            .live
            .insert(operation_id.to_string(), resource_keys.clone());

        Admission::Start(CopyGuard {
            registry: Arc::clone(self),
            operation_id: operation_id.to_string(),
            resource_keys,
            completed: false,
        })
    }

    /// Release a live reservation on drop. Idempotent: `complete` disarms the
    /// guard before it is dropped. All of the guard's keys are removed, so a
    /// dropped clone frees both endpoints.
    fn release(&self, operation_id: &str, resource_keys: &[String]) {
        let mut state = self.lock();
        Self::release_locked(&mut state, operation_id, resource_keys);
    }

    /// Move a reservation from live to completed, caching `result` for a
    /// marker-carrying replay.
    fn complete(&self, operation_id: &str, resource_keys: &[String], result: proto::ResultMeta) {
        let now = Instant::now();
        let mut state = self.lock();
        Self::release_locked(&mut state, operation_id, resource_keys);

        state.prune_completed(now, self.completed_ttl);
        // A completed entry for the same operation is stale (the caller just
        // ran it); replace it rather than duplicating the order slot.
        if state.completed.remove(operation_id).is_some() {
            state
                .completed_order
                .retain(|candidate| candidate != operation_id);
        }
        while state.completed.len() >= self.completed_capacity {
            let before = state.completed.len();
            state.evict_oldest_completed();
            if state.completed.len() == before {
                // Only possible with a zero capacity: nothing may be cached.
                return;
            }
        }
        state.completed.insert(
            operation_id.to_string(),
            CompletedEntry {
                result,
                completed_at: now,
            },
        );
        state.completed_order.push_back(operation_id.to_string());
    }

    fn release_locked(state: &mut ReplayState, operation_id: &str, resource_keys: &[String]) {
        state.live.remove(operation_id);
        for key in resource_keys {
            if state
                .resources
                .get(key)
                .is_some_and(|owner| owner == operation_id)
            {
                state.resources.remove(key);
            }
        }
    }

    /// Test-only view: number of live reservations.
    #[cfg(test)]
    pub(crate) fn live_len(&self) -> usize {
        self.lock().live.len()
    }

    /// Test-only view: number of cached completed results.
    #[cfg(test)]
    pub(crate) fn completed_len(&self) -> usize {
        self.lock().completed.len()
    }
}

/// Ownership of one live legacy copy. Dropping it (including when the handler
/// future is cancelled) removes the live entry and releases every reserved
/// resource key — both endpoints of a clone.
pub struct CopyGuard {
    registry: Arc<LegacyCopyReplay>,
    operation_id: String,
    resource_keys: Vec<String>,
    completed: bool,
}

impl CopyGuard {
    /// Record the terminal ack and release the live reservation. The ack is
    /// replayed verbatim for a later marker-carrying dispatch.
    pub fn complete(mut self, result: proto::ResultMeta) {
        self.registry
            .complete(&self.operation_id, &self.resource_keys, result);
        self.completed = true;
    }
}

impl Drop for CopyGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.registry
                .release(&self.operation_id, &self.resource_keys);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(id: &str) -> CopyResource {
        CopyResource::Volume(id.to_string())
    }

    fn meta(operation_id: &str, status: &str, code: &str) -> proto::ResultMeta {
        proto::ResultMeta {
            operation_id: operation_id.to_string(),
            status: status.to_string(),
            node_observed_generation: "7".to_string(),
            error_code: code.to_string(),
            human_summary: "summary".to_string(),
            receiver_url: String::new(),
        }
    }

    fn start(
        registry: &Arc<LegacyCopyReplay>,
        operation_id: &str,
        resource: CopyResource,
        mode: ReplayMode,
    ) -> CopyGuard {
        match registry.admit(operation_id, resource, mode) {
            Admission::Start(guard) => guard,
            Admission::Replay(_) => panic!("unexpected terminal replay"),
            Admission::Busy(reason) => panic!("unexpected busy: {reason:?}"),
        }
    }

    fn busy(reason: Admission) -> BusyReason {
        match reason {
            Admission::Busy(reason) => reason,
            Admission::Start(_) => panic!("expected busy, got a copy permit"),
            Admission::Replay(_) => panic!("expected busy, got a replay"),
        }
    }

    #[test]
    fn same_operation_while_live_is_busy() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let _guard = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        assert_eq!(
            busy(registry.admit("op-1", volume("vol-1"), ReplayMode::LiveAndTerminal)),
            BusyReason::SameOperationRunning
        );
    }

    #[test]
    fn different_operation_on_the_same_volume_is_busy() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let _guard = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        assert_eq!(
            busy(registry.admit("op-2", volume("vol-1"), ReplayMode::LiveOnly)),
            BusyReason::ResourceBusy
        );
    }

    fn clone(src: &str, dst: &str) -> CopyResource {
        CopyResource::Clone {
            source_volume_id: src.to_string(),
            target_volume_id: dst.to_string(),
        }
    }

    #[test]
    fn clone_reserves_both_endpoints() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let _guard = start(
            &registry,
            "op-1",
            clone("vol-b", "vol-a"),
            ReplayMode::LiveOnly,
        );
        assert_eq!(
            busy(registry.admit("op-2", clone("vol-a", "vol-b"), ReplayMode::LiveOnly)),
            BusyReason::ResourceBusy,
            "both endpoints are reserved, so the reversed pair collides"
        );
    }

    #[test]
    fn clone_sharing_one_endpoint_conflicts_in_either_direction() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let _guard = start(
            &registry,
            "op-ab",
            clone("vol-a", "vol-b"),
            ReplayMode::LiveOnly,
        );

        // `A→B` reads A and writes B. A copy that writes B (`B→C`) or reads B
        // (`C→B`) touches the same volume and must not overlap.
        for (op, resource) in [
            ("op-bc", clone("vol-b", "vol-c")),
            ("op-cb", clone("vol-c", "vol-b")),
            // Sharing only the source is just as unsafe.
            ("op-ac", clone("vol-a", "vol-c")),
            ("op-ca", clone("vol-c", "vol-a")),
        ] {
            assert_eq!(
                busy(registry.admit(op, resource, ReplayMode::LiveOnly)),
                BusyReason::ResourceBusy,
                "a clone sharing an endpoint with A→B must not start"
            );
        }

        // Disjoint clones still run concurrently.
        start(
            &registry,
            "op-cd",
            clone("vol-c", "vol-d"),
            ReplayMode::LiveOnly,
        );
        start(
            &registry,
            "op-ef",
            clone("vol-e", "vol-f"),
            ReplayMode::LiveOnly,
        );
    }

    #[test]
    fn snapshot_and_restore_share_the_clone_endpoint_namespace() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let _guard = start(
            &registry,
            "op-clone",
            clone("vol-a", "vol-b"),
            ReplayMode::LiveOnly,
        );

        // A snapshot and a restore of either endpoint conflict with the clone.
        for (op, resource) in [
            ("op-snap-a", volume("vol-a")),
            ("op-snap-b", volume("vol-b")),
        ] {
            assert_eq!(
                busy(registry.admit(op, resource, ReplayMode::LiveOnly)),
                BusyReason::ResourceBusy,
                "snapshot/restore shares the volume key with clone"
            );
        }

        // And the reverse: a live snapshot blocks a clone on that volume.
        let registry = Arc::new(LegacyCopyReplay::new());
        let _snap = start(&registry, "op-snap", volume("vol-x"), ReplayMode::LiveOnly);
        assert_eq!(
            busy(registry.admit("op-clone-x", clone("vol-w", "vol-x"), ReplayMode::LiveOnly)),
            BusyReason::ResourceBusy
        );
    }

    #[test]
    fn releasing_a_clone_frees_both_endpoint_keys() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let guard = start(
            &registry,
            "op-ab",
            clone("vol-a", "vol-b"),
            ReplayMode::LiveOnly,
        );
        drop(guard);
        assert_eq!(registry.live_len(), 0);

        // Both ends are free again, independently.
        start(
            &registry,
            "op-snap-a",
            volume("vol-a"),
            ReplayMode::LiveOnly,
        );
        start(
            &registry,
            "op-snap-b",
            volume("vol-b"),
            ReplayMode::LiveOnly,
        );
    }

    #[test]
    fn live_capacity_rejection_leaves_no_partially_reserved_clone_key() {
        // One live copy may run; a clone needs two keys but fails on capacity
        // before inserting either, and must not strand one of them.
        let registry = Arc::new(LegacyCopyReplay::with_limits(
            1,
            DEFAULT_COMPLETED_CAPACITY,
            DEFAULT_COMPLETED_TTL,
        ));
        let _occupant = start(&registry, "op-0", volume("vol-0"), ReplayMode::LiveOnly);
        assert_eq!(
            busy(registry.admit("op-ab", clone("vol-a", "vol-b"), ReplayMode::LiveOnly)),
            BusyReason::CapacityExhausted
        );
        assert_eq!(registry.live_len(), 1, "the live entry must be retained");

        // Release the occupant; both clone endpoints were never reserved.
        drop(_occupant);
        start(
            &registry,
            "op-snap-a",
            volume("vol-a"),
            ReplayMode::LiveOnly,
        );
        start(
            &registry,
            "op-snap-b",
            volume("vol-b"),
            ReplayMode::LiveOnly,
        );
    }

    #[test]
    fn completion_releases_the_resource_and_caches_the_ack() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let ack = meta("op-1", chv_common::ACK_STATUS_OK, "");
        let guard = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        guard.complete(ack.clone());
        assert_eq!(registry.live_len(), 0);
        assert_eq!(registry.completed_len(), 1);

        match registry.admit("op-1", volume("vol-1"), ReplayMode::LiveAndTerminal) {
            Admission::Replay(result) => assert_eq!(result, ack),
            _ => panic!("a completed operation must replay"),
        }
        // A different operation may now use the same resource.
        start(&registry, "op-2", volume("vol-1"), ReplayMode::LiveOnly);
    }

    #[test]
    fn typed_refusal_is_cached_verbatim() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let ack = meta(
            "op-1",
            chv_common::ACK_STATUS_FAILED,
            chv_errors::ErrorCode::SNAPSHOT_IN_USE,
        );
        start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly).complete(ack.clone());
        match registry.admit("op-1", volume("vol-1"), ReplayMode::LiveAndTerminal) {
            Admission::Replay(result) => assert_eq!(result, ack),
            _ => panic!("a typed refusal must replay verbatim"),
        }
    }

    #[test]
    fn without_the_marker_a_completed_operation_starts_again() {
        let registry = Arc::new(LegacyCopyReplay::new());
        start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly).complete(meta(
            "op-1",
            chv_common::ACK_STATUS_OK,
            "",
        ));
        assert_eq!(registry.completed_len(), 1);
        let _guard = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        assert_eq!(
            registry.completed_len(),
            0,
            "the pre-#959 dispatch replaces the stale terminal entry"
        );
    }

    #[test]
    fn dropping_the_guard_releases_operation_and_resource() {
        let registry = Arc::new(LegacyCopyReplay::new());
        let guard = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        drop(guard);
        assert_eq!(registry.live_len(), 0);

        // Neither the operation nor the resource is still reserved.
        let _readmitted = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        assert_eq!(
            busy(registry.admit("op-2", volume("vol-1"), ReplayMode::LiveOnly)),
            BusyReason::ResourceBusy,
            "the re-admitted operation owns the resource again"
        );
    }

    #[test]
    fn live_capacity_fails_closed_without_evicting_live_state() {
        let registry = Arc::new(LegacyCopyReplay::with_limits(
            1,
            DEFAULT_COMPLETED_CAPACITY,
            DEFAULT_COMPLETED_TTL,
        ));
        let _guard = start(&registry, "op-1", volume("vol-1"), ReplayMode::LiveOnly);
        assert_eq!(
            busy(registry.admit("op-2", volume("vol-2"), ReplayMode::LiveOnly)),
            BusyReason::CapacityExhausted
        );
        assert_eq!(registry.live_len(), 1, "the live entry must be retained");
        // The first operation is still replayable as live-busy, not evicted.
        assert_eq!(
            busy(registry.admit("op-1", volume("vol-1"), ReplayMode::LiveAndTerminal)),
            BusyReason::SameOperationRunning
        );
    }

    #[test]
    fn completed_capacity_evicts_only_the_oldest_completed_entry() {
        let registry = Arc::new(LegacyCopyReplay::with_limits(
            DEFAULT_LIVE_CAPACITY,
            2,
            DEFAULT_COMPLETED_TTL,
        ));
        for (op, vol) in [("op-1", "vol-1"), ("op-2", "vol-2"), ("op-3", "vol-3")] {
            start(&registry, op, volume(vol), ReplayMode::LiveOnly).complete(meta(
                op,
                chv_common::ACK_STATUS_OK,
                "",
            ));
        }
        assert_eq!(registry.completed_len(), 2);
        match registry.admit("op-1", volume("vol-1"), ReplayMode::LiveAndTerminal) {
            Admission::Start(_) => {}
            _ => panic!("the evicted entry must not replay"),
        }
        match registry.admit("op-3", volume("vol-3"), ReplayMode::LiveAndTerminal) {
            Admission::Replay(result) => assert_eq!(result.operation_id, "op-3"),
            _ => panic!("the newest entry must replay"),
        }
    }

    #[test]
    fn completed_ttl_eviction_does_not_touch_live_entries() {
        let registry = Arc::new(LegacyCopyReplay::with_limits(
            DEFAULT_LIVE_CAPACITY,
            DEFAULT_COMPLETED_CAPACITY,
            Duration::ZERO,
        ));
        start(
            &registry,
            "op-done",
            volume("vol-done"),
            ReplayMode::LiveOnly,
        )
        .complete(meta("op-done", chv_common::ACK_STATUS_OK, ""));
        assert_eq!(registry.completed_len(), 1);
        let _live = start(
            &registry,
            "op-live",
            volume("vol-live"),
            ReplayMode::LiveOnly,
        );

        // Any admission prunes the expired completed entry...
        assert_eq!(
            busy(registry.admit("op-live", volume("vol-live"), ReplayMode::LiveAndTerminal)),
            BusyReason::SameOperationRunning
        );
        assert_eq!(registry.completed_len(), 0, "expired terminal ack is gone");
        assert_eq!(registry.live_len(), 1, "the live copy is untouched");
    }
}

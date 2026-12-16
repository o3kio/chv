//! Pluggable wall-clock abstraction.
//!
//! The CHV control plane uses [`time::OffsetDateTime`] UTC instants for plan
//! lifetimes (apply gating, expiry, drift) and apply-run bookkeeping. Tests
//! that exercise time-sensitive logic must not depend on the real clock —
//! they need to be able to advance time deterministically. This module
//! provides:
//!
//! * [`Clock`] — the abstraction. `Send + Sync + 'static` so it can be
//!   shared across async tasks behind an `Arc<dyn Clock>`.
//! * [`SystemClock`] — production implementation that returns
//!   [`OffsetDateTime::now_utc`].
//! * [`ManualClock`] — test implementation backed by an [`Arc<Mutex<…>>`]
//!   so multiple references can advance the held instant.
//!
//! ```
//! use chv_common::clock::{Clock, ManualClock};
//! use time::macros::datetime;
//! use time::Duration;
//!
//! let start = datetime!(2026-01-01 00:00:00 UTC);
//! let clock = ManualClock::new(start);
//! assert_eq!(clock.now(), start);
//! clock.advance(Duration::seconds(30));
//! assert_eq!(clock.now(), start + Duration::seconds(30));
//! ```

use std::sync::{Arc, Mutex};
use time::OffsetDateTime;

/// Abstraction over the wall clock. Implementations must be cheap to call
/// and free of side effects beyond reading time.
pub trait Clock: Send + Sync + 'static {
    /// Current UTC instant according to this clock.
    fn now(&self) -> OffsetDateTime;
}

/// Production [`Clock`] that returns [`OffsetDateTime::now_utc`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl SystemClock {
    /// Construct a new [`SystemClock`]. Equivalent to [`SystemClock::default`].
    pub fn new() -> Self {
        Self
    }
}

impl Clock for SystemClock {
    fn now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }
}

/// Test [`Clock`] whose held instant can be advanced or set explicitly.
///
/// Cloning a [`ManualClock`] yields a handle to the same underlying instant,
/// so a test fixture and the system under test can share one clock.
#[derive(Debug, Clone)]
pub struct ManualClock {
    inner: Arc<Mutex<OffsetDateTime>>,
}

impl ManualClock {
    /// Construct a [`ManualClock`] starting at `initial`.
    pub fn new(initial: OffsetDateTime) -> Self {
        Self {
            inner: Arc::new(Mutex::new(initial)),
        }
    }

    /// Advance the held instant by `delta`. `delta` may be negative; the
    /// clock will move backwards in that case (useful for testing
    /// pathological skew).
    ///
    /// Recovers the held instant if another test thread panicked while
    /// holding the lock; production code does not use [`ManualClock`].
    pub fn advance(&self, delta: time::Duration) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard += delta;
    }

    /// Set the held instant to exactly `t`.
    ///
    /// Recovers the held instant if another test thread panicked while
    /// holding the lock; production code does not use [`ManualClock`].
    pub fn set(&self, t: OffsetDateTime) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = t;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> OffsetDateTime {
        *self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;
    use time::Duration;

    #[test]
    fn system_clock_returns_recent_instants() {
        let clock = SystemClock::new();
        let before = OffsetDateTime::now_utc();
        let observed = clock.now();
        let after = OffsetDateTime::now_utc();
        assert!(
            observed >= before,
            "clock went backwards: {observed} < {before}"
        );
        assert!(
            observed <= after,
            "clock jumped forward: {observed} > {after}"
        );
    }

    #[test]
    fn manual_clock_honors_advance() {
        let start = datetime!(2026-06-13 10:00:00 UTC);
        let clock = ManualClock::new(start);
        assert_eq!(clock.now(), start);
        clock.advance(Duration::minutes(15));
        assert_eq!(clock.now(), start + Duration::minutes(15));
        clock.advance(Duration::seconds(-30));
        assert_eq!(
            clock.now(),
            start + Duration::minutes(14) + Duration::seconds(30)
        );
    }

    #[test]
    fn manual_clock_honors_set() {
        let start = datetime!(2026-06-13 10:00:00 UTC);
        let target = datetime!(2030-01-01 00:00:00 UTC);
        let clock = ManualClock::new(start);
        clock.set(target);
        assert_eq!(clock.now(), target);
    }

    #[test]
    fn manual_clock_clones_share_instant() {
        let start = datetime!(2026-06-13 10:00:00 UTC);
        let a = ManualClock::new(start);
        let b = a.clone();
        a.advance(Duration::minutes(5));
        assert_eq!(b.now(), start + Duration::minutes(5));
    }
}

//! Small in-memory sliding-window limiter for enrollment-adjacent requests.
//!
//! Both the browser-admin enrollment mutations and the unauthenticated agent
//! enrollment RPCs are rare, operator-driven events. This limiter is a
//! process-local abuse guard (no persistence is needed: a restart simply
//! clears the window), keyed by actor or source IP. It is intentionally
//! bounded so an attacker cycling keys cannot grow memory without limit.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_TRACKED_KEYS: usize = 4096;

#[derive(Clone)]
pub(crate) struct RequestRateLimiter {
    inner: Arc<LimiterInner>,
}

struct LimiterInner {
    limit: usize,
    window: Duration,
    entries: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RequestRateLimiter {
    pub(crate) fn new(limit: usize, window: Duration) -> Self {
        Self {
            inner: Arc::new(LimiterInner {
                limit,
                window,
                entries: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub(crate) fn allow(&self, key: &str) -> bool {
        self.allow_at(key, Instant::now())
    }

    fn allow_at(&self, key: &str, now: Instant) -> bool {
        let mut entries = self.lock();
        let window = self.inner.window;
        let allowed = {
            let timestamps = entries.entry(key.to_string()).or_default();
            while timestamps
                .front()
                .is_some_and(|stamp| now.duration_since(*stamp) >= window)
            {
                timestamps.pop_front();
            }
            if timestamps.len() >= self.inner.limit {
                false
            } else {
                timestamps.push_back(now);
                true
            }
        };
        if entries.len() > MAX_TRACKED_KEYS {
            entries.retain(|_, timestamps| {
                while timestamps
                    .front()
                    .is_some_and(|stamp| now.duration_since(*stamp) >= window)
                {
                    timestamps.pop_front();
                }
                !timestamps.is_empty()
            });
            // If the window is still saturated with live keys, evict entries
            // other than the key just accounted for so memory stays bounded.
            while entries.len() > MAX_TRACKED_KEYS {
                let Some(evict) = entries
                    .keys()
                    .find(|existing| existing.as_str() != key)
                    .cloned()
                else {
                    break;
                };
                entries.remove(&evict);
            }
        }
        allowed
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, VecDeque<Instant>>> {
        self.inner
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_per_key_and_recovers_after_the_window() {
        let limiter = RequestRateLimiter::new(2, Duration::from_secs(60));
        let start = Instant::now();
        assert!(limiter.allow_at("admin", start));
        assert!(limiter.allow_at("admin", start + Duration::from_secs(1)));
        assert!(!limiter.allow_at("admin", start + Duration::from_secs(2)));
        assert!(limiter.allow_at("other-admin", start + Duration::from_secs(2)));
        assert!(limiter.allow_at("admin", start + Duration::from_secs(61)));
    }

    #[test]
    fn tracked_keys_stay_bounded_under_a_live_window() {
        let limiter = RequestRateLimiter::new(1, Duration::from_secs(60));
        let start = Instant::now();
        for index in 0..(MAX_TRACKED_KEYS + 100) {
            assert!(limiter.allow_at(&format!("key-{index}"), start));
        }
        let entries = limiter.lock();
        assert_eq!(entries.len(), MAX_TRACKED_KEYS);
        assert!(entries.contains_key(&format!("key-{}", MAX_TRACKED_KEYS + 99)));
    }
}

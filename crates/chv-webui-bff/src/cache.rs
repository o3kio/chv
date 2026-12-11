use moka::future::Cache;
use std::time::Duration;

/// Short-lived response cache for list endpoints.
///
/// **Bounded eventual consistency, by design:** BFF mutations invalidate
/// their prefixes explicitly, but transitions written by the control-plane
/// orchestrator (for example a `DeleteVolume`/`DeleteVm` operation reaching
/// terminal `Succeeded`) cannot invalidate this process-local cache. A list
/// read can therefore serve the pre-transition row — including a `Deleting`
/// row whose delete has just completed — for up to the configured TTL
/// (5 seconds in production). Get/detail routes are not cached and observe
/// the new state immediately. Do not remove the cache for this window; it is
/// the documented trade-off, and the next read after the TTL is current.
#[derive(Clone)]
pub struct BffCache {
    inner: Cache<String, String>,
}

impl BffCache {
    pub fn new(ttl_secs: u64) -> Self {
        let ttl = Duration::from_secs(ttl_secs);
        Self {
            inner: Cache::builder()
                .max_capacity(2000)
                .time_to_live(ttl)
                // Required for `invalidate_entries_if`; without it every
                // prefix invalidation below fails with
                // `PredicateError::InvalidationClosuresDisabled` and is
                // silently dropped (the pre-#792 behavior).
                .support_invalidation_closures()
                .build(),
        }
    }

    pub async fn get(&self, key: &str) -> Option<String> {
        self.inner.get(key).await
    }

    pub async fn set(&self, key: &str, data: String) {
        self.inner.insert(key.to_string(), data).await;
    }

    pub async fn invalidate(&self, prefix: &str) {
        let prefix_owned = prefix.to_string();
        match self
            .inner
            .invalidate_entries_if(move |k, _v| k.starts_with(&prefix_owned))
        {
            Ok(_) => {
                // Moka applies a predicate invalidation during its
                // maintenance pass. Mutations call this right before
                // returning to the client and the UI immediately re-reads,
                // so drain the pending work now rather than waiting on the
                // short TTL window (#792 retry-after-success reads).
                self.inner.run_pending_tasks().await;
            }
            Err(e) => {
                tracing::warn!(prefix, error = %e, "cache prefix invalidation failed");
            }
        }
    }
}

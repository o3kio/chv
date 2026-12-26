//! #1249: shared per-VM lifecycle serialization for the legacy agent paths.
//!
//! The legacy NMI state proof + adapter injection, direct lifecycle RPC
//! handlers, legacy desired-state acceptance, and the legacy reconciler all
//! mutate the same VM/provider state. They must agree on one per-VM lock
//! registry so an NMI can never interleave with a transition that invalidates
//! its proof. Lock order is always per-VM lifecycle lock first, then the
//! global `NodeCache` mutex; callers must never hold the cache lock while
//! awaiting this lock.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Cloneable registry of per-VM lifecycle mutexes.
#[derive(Clone, Default)]
pub struct VmLifecycleLocks {
    locks: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
}

impl VmLifecycleLocks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquire the lifecycle lock for one VM, creating its entry on demand.
    ///
    /// Entries are stored as `Weak` refs and dead entries are pruned under
    /// the registry lock so a long-lived node with VM churn does not retain
    /// one mutex per historical VM id forever. An active holder or queued
    /// waiter owns an `Arc` strong ref, so its entry cannot be pruned or
    /// replaced until it drops; two concurrent callers for the same live
    /// VM id always upgrade the same mutex.
    pub async fn lock(&self, vm_id: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().await;
            locks.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = locks.get(vm_id).and_then(Weak::upgrade) {
                existing
            } else {
                let lock = Arc::new(Mutex::new(()));
                locks.insert(vm_id.to_string(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }
}

#[cfg(test)]
mod tests {
    use super::VmLifecycleLocks;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn concurrent_callers_for_same_vm_serialize() {
        let locks = VmLifecycleLocks::new();
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..16 {
            let locks = locks.clone();
            let active = active.clone();
            let max_active = max_active.clone();
            let completed = completed.clone();
            tasks.push(tokio::spawn(async move {
                let _guard = locks.lock("vm-shared").await;
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_active.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(2)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
            }));
        }
        for task in tasks {
            task.await.expect("task joins");
        }
        assert_eq!(completed.load(Ordering::SeqCst), 16);
        assert_eq!(
            max_active.load(Ordering::SeqCst),
            1,
            "the same VM lifecycle lock must not be held by two callers at once"
        );
    }

    #[tokio::test]
    async fn different_vm_ids_do_not_block_each_other() {
        let locks = VmLifecycleLocks::new();
        let _held_a = locks.lock("vm-a").await;
        let lock_b = tokio::time::timeout(Duration::from_millis(200), locks.lock("vm-b")).await;
        assert!(
            lock_b.is_ok(),
            "a different VM id must acquire its own lifecycle lock while vm-a is held"
        );
    }

    #[tokio::test]
    async fn waiting_callers_preserve_their_entry_and_dead_entries_prune() {
        let locks = VmLifecycleLocks::new();
        let held = locks.lock("vm-wait").await;

        let waiter = tokio::spawn({
            let locks = locks.clone();
            async move {
                let _guard = locks.lock("vm-wait").await;
            }
        });
        // Wait until the waiter has reached `lock_owned().await` while
        // holding an Arc to the same mutex; acquiring another id then
        // triggers dead-entry pruning.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        loop {
            let entry = locks
                .locks
                .lock()
                .await
                .get("vm-wait")
                .map(std::sync::Weak::strong_count)
                .unwrap_or(0);
            if entry >= 2 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "waiter never shared the holder's live Arc, strong count {entry}"
            );
            tokio::task::yield_now().await;
        }
        drop(locks.lock("vm-other").await);

        let entry = locks
            .locks
            .lock()
            .await
            .get("vm-wait")
            .map(std::sync::Weak::strong_count)
            .unwrap_or(0);
        assert!(
            entry >= 2,
            "holder and waiter must share one live Arc, got strong count {entry}"
        );

        drop(held);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("waiter must acquire after the holder releases")
            .expect("waiter joins");

        // The waiter dropped its guard; the next acquisition prunes the dead
        // entry before inserting its own.
        drop(locks.lock("vm-sweep").await);
        let map = locks.locks.lock().await;
        assert_eq!(map.len(), 1, "dead per-VM lock entries must be pruned");
        assert!(map.contains_key("vm-sweep"));
    }

    #[tokio::test]
    async fn churned_vm_ids_keep_the_registry_bounded() {
        let locks = VmLifecycleLocks::new();
        for index in 0..256 {
            let vm_id = format!("vm-churn-{index}");
            let guard = locks.lock(&vm_id).await;
            drop(guard);
        }
        // One more acquisition prunes every dead empty entry from the churn.
        drop(locks.lock("vm-final").await);
        let len = locks.locks.lock().await.len();
        assert!(
            len <= 1,
            "registry must not retain dead entries across VM churn, got {len}"
        );
    }
}

//! The Core executor's lease-fence oracle (E07 round-4, D-CL1 rule 3).
//!
//! `CloudHypervisorCoreRuntime` performs `StartVm`/`RebootVm`/`ResumeVm`
//! directly, so the [legacy `AgentServer`](crate::agent_server) handlers' fence
//! handling alone would not stop a start or resume in the
//! Core-managed/core-native compositions. The runtime consults a
//! [`LeaseFenceOracle`] before every adapter start and resume and reports a
//! successful call back to it.
//!
//! The protocol is operation-scoped:
//!
//! 1. The explicit `StartVm`/`RebootVm` handler verifies the VM's attached
//!    `nfs` volumes against the live CP `volume_lease` rows
//!    ([`VolumeLeaseManager::verify_start_authority`](crate::VolumeLeaseManager::verify_start_authority)),
//!    then records its Core operation id on the durable fence
//!    ([`NodeCache::authorize_lease_fence_start`](crate::cache::NodeCache::authorize_lease_fence_start))
//!    and persists it **before** submitting the Core operation.
//! 2. The executor asks [`LeaseFenceOracle::start_refusal`]. Only the matching
//!    operation id is admitted; anything else (including a fence enforcement
//!    rewrote after the authorization was minted) is refused before the
//!    hypervisor call.
//! 3. After the adapter start succeeds, [`LeaseFenceOracle::start_admitted`]
//!    clears the fence and persists it once. A failed start never reaches this
//!    point, so the fence survives.
//!
//! `ResumeVm` uses a separate operation-scoped authorization
//! ([`NodeCache::authorize_lease_fence_resume`](crate::cache::NodeCache::authorize_lease_fence_resume))
//! because a successful resume must **retain** the fence. The resume handler
//! verifies the same current-epoch authority before persisting its Core
//! operation id; the executor asks [`LeaseFenceOracle::resume_refusal`] and,
//! after a successful adapter resume, [`LeaseFenceOracle::resume_admitted`]
//! clears only the matching resume authorization while keeping the fence.
//! Both handlers persist the authorization only while the fence is unchanged
//! from the snapshot whose authority they verified, and an enforcement rewrite
//! clears both authorizations.
//!
//! [`LeaseFenceOracle`]: chv_agent_runtime_ch::core_runtime::LeaseFenceOracle

use std::path::PathBuf;
use std::sync::Arc;

use chv_agent_runtime_ch::core_runtime::LeaseFenceOracle;
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::cache::NodeCache;
use crate::volume_lease_renewal::NFS_LEASE_FENCED_VM_MARKER;

/// [`LeaseFenceOracle`] backed by the agent's durable [`NodeCache`].
pub struct CacheLeaseFenceOracle {
    cache: Arc<Mutex<NodeCache>>,
    /// Where the fence is persisted. `None` keeps the in-memory behavior (the
    /// core-native composition never persists `cache.json`).
    cache_path: Option<PathBuf>,
}

impl CacheLeaseFenceOracle {
    pub fn new(cache: Arc<Mutex<NodeCache>>, cache_path: Option<PathBuf>) -> Self {
        Self { cache, cache_path }
    }
}

#[async_trait::async_trait]
impl LeaseFenceOracle for CacheLeaseFenceOracle {
    async fn start_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String> {
        let cache = self.cache.lock().await;
        let fence = cache.lease_fence(vm_id)?;
        if fence.authorized_operation_id.as_deref() == Some(operation_id) {
            return None;
        }
        Some(format!(
            "{NFS_LEASE_FENCED_VM_MARKER} vm {vm_id} is lease-fenced \
             (volume {} epoch {} action {}); operation {operation_id} is not the \
             authorized explicit start and must not boot the guest",
            fence.volume_id,
            fence.epoch,
            fence.action.as_str()
        ))
    }

    async fn start_admitted(&self, vm_id: &str, operation_id: &str) {
        let mut cache = self.cache.lock().await;
        let authorized = cache
            .lease_fence(vm_id)
            .is_some_and(|fence| fence.authorized_operation_id.as_deref() == Some(operation_id));
        if !authorized {
            // The fence was already cleared, or an enforcement batch rewrote
            // it while the adapter call was in flight. Either way this start
            // does not own the authorization to clear it.
            return;
        }
        cache.clear_lease_fence(vm_id);
        if let Some(path) = &self.cache_path {
            if let Err(error) = cache.save(path).await {
                warn!(
                    vm_id,
                    operation_id,
                    error = %error,
                    "started a lease-fenced VM but failed to persist the fence clear; the in-memory fence is cleared and a restart may re-fence the VM"
                );
            }
        }
        info!(
            vm_id,
            operation_id, "explicit authorized start cleared the durable lease fence"
        );
    }

    async fn resume_refusal(&self, vm_id: &str, operation_id: &str) -> Option<String> {
        let cache = self.cache.lock().await;
        let fence = cache.lease_fence(vm_id)?;
        if fence.resume_authorized_operation_id.as_deref() == Some(operation_id) {
            return None;
        }
        Some(format!(
            "{NFS_LEASE_FENCED_VM_MARKER} vm {vm_id} is lease-fenced \
             (volume {} epoch {} action {}); operation {operation_id} is not the \
             authorized explicit resume and must not resume the guest",
            fence.volume_id,
            fence.epoch,
            fence.action.as_str()
        ))
    }

    async fn resume_admitted(&self, vm_id: &str, operation_id: &str) {
        let mut cache = self.cache.lock().await;
        if !cache.clear_lease_fence_resume_authorization(vm_id, operation_id) {
            // The fence was already cleared, or an enforcement batch rewrote
            // it while the adapter call was in flight. Either way this resume
            // does not own the authorization to clear it.
            return;
        }
        if let Some(path) = &self.cache_path {
            if let Err(error) = cache.save(path).await {
                warn!(
                    vm_id,
                    operation_id,
                    error = %error,
                    "resumed a lease-fenced VM but failed to persist the resume authorization clear; the in-memory fence still blocks starts and a restart may re-admit a terminal retry until the operation finishes"
                );
            }
        }
        info!(
            vm_id,
            operation_id, "explicit authorized resume retained the durable lease fence"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{LeaseFence, LeaseFenceAction};

    fn fence() -> LeaseFence {
        LeaseFence {
            volume_id: "vol-1".to_string(),
            epoch: 7,
            action: LeaseFenceAction::Paused,
            at_unix_ms: 1_700_000_000_000,
            authorized_operation_id: None,
            resume_authorized_operation_id: None,
        }
    }

    #[tokio::test]
    async fn refusal_only_admits_the_authorized_operation() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let oracle = CacheLeaseFenceOracle::new(cache.clone(), None);

        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_none(),
            "an unfenced VM needs no authorization"
        );

        cache.lock().await.record_lease_fence("vm-1", fence());
        let refusal = oracle
            .start_refusal("vm-1", "op-start")
            .await
            .expect("a fenced VM without an authorization is refused");
        assert!(
            refusal.contains(NFS_LEASE_FENCED_VM_MARKER),
            "the executor refusal must carry the stable marker: {refusal}"
        );

        cache
            .lock()
            .await
            .authorize_lease_fence_start("vm-1", "op-start");
        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_none(),
            "the authorized operation is admitted"
        );
        assert!(
            oracle.start_refusal("vm-1", "op-other").await.is_some(),
            "the authorization is scoped to one operation id"
        );
    }

    #[tokio::test]
    async fn admission_clears_only_a_matching_authorization_and_persists_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.record_lease_fence("vm-1", fence());
        cache.lock().await.save(&path).await.unwrap();
        let oracle = CacheLeaseFenceOracle::new(cache.clone(), Some(path.clone()));

        // A non-matching admission leaves the fence alone.
        oracle.start_admitted("vm-1", "op-other").await;
        assert!(cache.lock().await.lease_fence("vm-1").is_some());

        cache
            .lock()
            .await
            .authorize_lease_fence_start("vm-1", "op-start");
        cache.lock().await.save(&path).await.unwrap();
        oracle.start_admitted("vm-1", "op-start").await;

        assert!(cache.lock().await.lease_fence("vm-1").is_none());
        let reloaded = NodeCache::load(&path).await.expect("reload cache");
        assert!(
            reloaded.lease_fence("vm-1").is_none(),
            "the admitted start must persist the fence clear"
        );
    }

    #[tokio::test]
    async fn an_enforcement_rewrite_invalidates_a_prior_authorization() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let oracle = CacheLeaseFenceOracle::new(cache.clone(), None);
        {
            let mut cache = cache.lock().await;
            cache.record_lease_fence("vm-1", fence());
            cache.authorize_lease_fence_start("vm-1", "op-start");
        }

        // Enforcement rewrites the fence for a new episode; it always writes
        // `authorized_operation_id: None`.
        cache.lock().await.record_lease_fence(
            "vm-1",
            LeaseFence {
                action: LeaseFenceAction::Stopped,
                ..fence()
            },
        );

        assert!(
            oracle.start_refusal("vm-1", "op-start").await.is_some(),
            "a rewritten fence must invalidate the stale authorization"
        );
        oracle.start_admitted("vm-1", "op-start").await;
        assert!(
            cache.lock().await.lease_fence("vm-1").is_some(),
            "a stale admission must not clear the rewritten fence"
        );
    }

    #[tokio::test]
    async fn resume_refusal_admits_only_the_matching_resume_authorization() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let oracle = CacheLeaseFenceOracle::new(cache.clone(), None);

        assert!(
            oracle.resume_refusal("vm-1", "op-resume").await.is_none(),
            "an unfenced VM needs no resume authorization"
        );

        cache.lock().await.record_lease_fence("vm-1", fence());
        let refusal = oracle
            .resume_refusal("vm-1", "op-resume")
            .await
            .expect("a fenced VM without a resume authorization is refused");
        assert!(
            refusal.contains(NFS_LEASE_FENCED_VM_MARKER),
            "the executor refusal must carry the stable marker: {refusal}"
        );

        cache
            .lock()
            .await
            .authorize_lease_fence_start("vm-1", "op-shared");
        assert!(
            oracle.resume_refusal("vm-1", "op-shared").await.is_some(),
            "a start authorization must not authorize a resume"
        );

        assert!(cache
            .lock()
            .await
            .authorize_lease_fence_resume("vm-1", "op-resume"));
        assert!(
            oracle.resume_refusal("vm-1", "op-resume").await.is_none(),
            "the authorized resume operation is admitted"
        );
        assert!(
            oracle.resume_refusal("vm-1", "op-other").await.is_some(),
            "the resume authorization is scoped to one operation id"
        );
        assert!(
            oracle.start_refusal("vm-1", "op-resume").await.is_some(),
            "a resume authorization must not authorize a start"
        );
    }

    #[tokio::test]
    async fn resume_admission_clears_only_its_authorization_and_retains_the_fence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        cache.lock().await.record_lease_fence("vm-1", fence());
        cache
            .lock()
            .await
            .authorize_lease_fence_resume("vm-1", "op-resume");
        cache.lock().await.save(&path).await.unwrap();
        let oracle = CacheLeaseFenceOracle::new(cache.clone(), Some(path.clone()));

        // A non-matching admission leaves the authorization and fence alone.
        oracle.resume_admitted("vm-1", "op-other").await;
        assert_eq!(
            cache
                .lock()
                .await
                .lease_fence("vm-1")
                .and_then(|fence| fence.resume_authorized_operation_id.as_deref()),
            Some("op-resume")
        );

        oracle.resume_admitted("vm-1", "op-resume").await;
        {
            let cache = cache.lock().await;
            let fence = cache
                .lease_fence("vm-1")
                .expect("a successful resume retains the fence");
            assert_eq!(fence.action, LeaseFenceAction::Paused);
            assert!(
                fence.resume_authorized_operation_id.is_none(),
                "the admitted resume clears only its authorization"
            );
        }
        let reloaded = NodeCache::load(&path).await.expect("reload cache");
        let fence = reloaded
            .lease_fence("vm-1")
            .expect("the fence clear/retention must be persisted");
        assert!(
            fence.resume_authorized_operation_id.is_none(),
            "the cleared resume authorization must be persisted while the fence stays"
        );
    }

    #[tokio::test]
    async fn an_enforcement_rewrite_invalidates_a_prior_resume_authorization() {
        let cache = Arc::new(Mutex::new(NodeCache::new("node-1")));
        let oracle = CacheLeaseFenceOracle::new(cache.clone(), None);
        {
            let mut cache = cache.lock().await;
            cache.record_lease_fence("vm-1", fence());
            cache.authorize_lease_fence_resume("vm-1", "op-resume");
        }

        cache.lock().await.record_lease_fence(
            "vm-1",
            LeaseFence {
                action: LeaseFenceAction::Stopped,
                ..fence()
            },
        );

        assert!(
            oracle.resume_refusal("vm-1", "op-resume").await.is_some(),
            "a rewritten fence must invalidate the stale resume authorization"
        );
        oracle.resume_admitted("vm-1", "op-resume").await;
        assert!(
            cache.lock().await.lease_fence("vm-1").is_some(),
            "a stale resume admission must not clear the rewritten fence"
        );
    }
}

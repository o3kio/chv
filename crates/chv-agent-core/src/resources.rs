//! Production [`HostResourceController`] implementation for the Core runtime.
//!
//! The single-effector Core runtime (M2.2a) performs every stord/nwd side
//! effect through the neutral `chv_hypervisor_api::HostResourceController`
//! trait; this module is the production adapter that speaks to the real
//! `chv-stord` / `chv-nwd` daemons.
//!
//! It also hosts [`NodeCacheAttachmentSource`], the production
//! [`ObservedAttachmentSource`] for the runtime's delete-time side-effect
//! fallback drain (#405).
//!
//! # Client connect model (Decision 3)
//! Each method connects a **fresh** `StordClient`/`NwdClient` over its socket
//! and immediately closes it when the call returns, exactly matching the
//! existing agent convention (`agent_server.rs` and `reconcile.rs` connect per
//! call every time; `Reconciler` holds socket `PathBuf`s, never persistent
//! clients). There are no persistent clients and no lazy caching.
//!
//! Construction never fails fast: a down stord/nwd is only observable at
//! `execute()` time as a failed connect, which the Core runtime maps to
//! `RuntimeFailure::RuntimeUnavailable`. That keeps the agent alive for
//! start/stop (which do not touch stord/nwd); only create/delete are affected
//! by a down provider.

use crate::cache::NodeCache;
use crate::daemon_clients::{NwdClient, StordClient};
use crate::volume_lease_client::{VolumeLeaseManager, REASON_VM_DELETE};
use async_trait::async_trait;
use chv_agent_runtime_ch::core_runtime::VolumeInUseOracle;
use chv_errors::ChvError;
use chv_hypervisor_api::resources::HostResourceController;
use chv_hypervisor_api::resources::NetworkL2Spec;
use chv_hypervisor_api::resources::ObservedAttachmentSource;
use chv_hypervisor_api::resources::ObservedVmAttachments;
use chv_hypervisor_api::resources::VmNicAttachmentRef;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Production host-resource controller connecting `chv-stord` and `chv-nwd`
/// on demand, per call.
#[derive(Debug, Clone)]
pub struct AgentResourceController {
    stord_socket: PathBuf,
    nwd_socket: PathBuf,
    /// E07.3: class-`nfs` opens acquire a CP grant before stord is contacted
    /// and releases it after the session closes. `None` fails closed for
    /// `nfs` (no grant can be obtained); every other class is unaffected.
    volume_leases: Option<VolumeLeaseManager>,
}

impl AgentResourceController {
    pub fn new(stord_socket: PathBuf, nwd_socket: PathBuf) -> Self {
        Self {
            stord_socket,
            nwd_socket,
            volume_leases: None,
        }
    }

    /// Install the agent's class-`nfs` lease coordinator (E07.3). Builder
    /// shape, mirroring the other optional authorities on this controller.
    pub fn with_volume_leases(mut self, volume_leases: VolumeLeaseManager) -> Self {
        self.volume_leases = Some(volume_leases);
        self
    }

    /// Whether this controller can authorize class-`nfs` opens. Diagnostic
    /// for composition tests: an `nfs` open without it fails closed.
    pub fn has_volume_leases(&self) -> bool {
        self.volume_leases.is_some()
    }

    /// Network ids nwd currently owns in its in-memory topology table.
    ///
    /// The startup replay uses this to leave an already-owned topology alone:
    /// nwd recovers its journal before it starts serving, and re-applying a
    /// live topology from a VM definition (a snapshot taken at create time)
    /// could roll a later network CIDR/gateway change back. A failed query is
    /// not fatal for the caller; it falls back to replaying every network,
    /// which is what the pre-journal upgrade needs.
    pub async fn network_topology_ids(&self) -> Result<Vec<String>, ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        let response = client.list_namespace_state().await?;
        Ok(response
            .items
            .into_iter()
            .map(|item| item.network_id)
            .collect())
    }
}

#[async_trait]
impl HostResourceController for AgentResourceController {
    async fn open_volume(
        &self,
        volume_id: &str,
        backend_class: &str,
        locator: &str,
        read_only: bool,
        options: HashMap<String, String>,
        operation_id: Option<&str>,
    ) -> Result<(String, String, String), ChvError> {
        let lease = match &self.volume_leases {
            Some(manager) => {
                // The `read_only` intent rides the trait so this seam can
                // refuse a read-only `nfs` disk before the CP is contacted:
                // v1 has no shared-reader authority, and acquiring here
                // would take (and fence) the writer's write lease.
                manager
                    .grant_for_open_with_options(
                        volume_id,
                        backend_class,
                        locator,
                        &options,
                        operation_id.unwrap_or(""),
                        read_only,
                    )
                    .await?
            }
            None if backend_class == "nfs" => {
                return Err(chv_errors::ChvError::ControlPlaneUnavailable {
                    reason:
                        "class nfs open requires a volume lease authority, and none is configured"
                            .to_string(),
                });
            }
            None => None,
        };
        let mut client = match StordClient::connect(&self.stord_socket).await {
            Ok(client) => client,
            Err(error) => {
                if let Some(manager) = &self.volume_leases {
                    let _ = manager.release(volume_id, REASON_VM_DELETE).await;
                }
                return Err(error);
            }
        };
        match client
            .open_volume_with_options(
                volume_id,
                backend_class,
                locator,
                options,
                lease,
                false,
                operation_id,
            )
            .await
        {
            Ok(opened) => Ok(opened),
            Err(error) => {
                // The grant committed but the handle never existed.
                if let Some(manager) = &self.volume_leases {
                    if let Err(release_error) = manager.release(volume_id, REASON_VM_DELETE).await {
                        tracing::warn!(
                            volume_id,
                            error = %release_error,
                            "volume lease release after a failed open also failed"
                        );
                    }
                }
                Err(error)
            }
        }
    }

    async fn attach_volume_to_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        let attached = client
            .attach_volume_to_vm(volume_id, vm_id, attachment_handle, operation_id)
            .await?;
        if let Some(manager) = &self.volume_leases {
            manager.mark_attached(volume_id, vm_id);
        }
        Ok(attached)
    }

    async fn detach_volume_from_vm(
        &self,
        volume_id: &str,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .detach_volume_from_vm(volume_id, vm_id, force, operation_id)
            .await?;
        if let Some(manager) = &self.volume_leases {
            manager.mark_detached(volume_id, vm_id);
        }
        Ok(())
    }

    async fn close_volume(
        &self,
        volume_id: &str,
        attachment_handle: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .close_volume(volume_id, attachment_handle, operation_id)
            .await?;
        // E07.3: the session is closed, so this node's write authority ends.
        // Release the CP row first and the witness second; a release failure
        // says so but never makes the close fail (the safe direction is a
        // still-leased volume, not a resurrected writer).
        if let Some(manager) = &self.volume_leases {
            if let Err(error) = manager.release(volume_id, REASON_VM_DELETE).await {
                tracing::warn!(
                    volume_id,
                    error = %error,
                    "volume lease release after close failed; the volume may stay leased"
                );
            }
        }
        Ok(())
    }

    async fn close_detached_volume_sessions(
        &self,
        volume_id: &str,
        operation_id: Option<&str>,
    ) -> Result<usize, ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        let closed = client
            .close_detached_volume_sessions(volume_id, operation_id)
            .await?;
        // E07.3: the delete path closes detached sessions here instead of
        // the single-handle `close_volume`. Only release when a session was
        // actually closed: zero closed rows can mean a live attachment is
        // still using the volume, whose authority must survive.
        if closed > 0 {
            if let Some(manager) = &self.volume_leases {
                if let Err(error) = manager.release(volume_id, REASON_VM_DELETE).await {
                    tracing::warn!(
                        volume_id,
                        error = %error,
                        "volume lease release after detached-session close failed; the volume may stay leased"
                    );
                }
            }
        }
        Ok(closed)
    }

    async fn prepare_volume_snapshot(
        &self,
        volume_id: &str,
        snapshot_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .prepare_snapshot_checked(volume_id, snapshot_name, operation_id)
            .await
    }

    async fn prepare_volume_clone(
        &self,
        source_volume_id: &str,
        clone_name: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = StordClient::connect(&self.stord_socket).await?;
        client
            .prepare_clone_checked(source_volume_id, clone_name, operation_id)
            .await
    }

    async fn ensure_network_topology(
        &self,
        network_id: &str,
        bridge_name: &str,
        subnet_cidr: &str,
        gateway_ip: &str,
        l2: Option<&NetworkL2Spec>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .ensure_network_topology(
                network_id,
                bridge_name,
                subnet_cidr,
                gateway_ip,
                l2,
                operation_id,
            )
            .await
    }

    async fn set_firewall_policy(
        &self,
        network_id: &str,
        policy_version: &str,
        policy_json: &[u8],
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .set_firewall_policy(
                network_id,
                policy_version,
                policy_json.to_vec(),
                operation_id,
            )
            .await
    }

    async fn delete_network_topology(
        &self,
        network_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .delete_network_topology(network_id, operation_id)
            .await
    }

    async fn attach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        ip_address: &str,
        operation_id: Option<&str>,
    ) -> Result<(String, String), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        client
            .attach_vm_nic(
                nic_id,
                vm_id,
                network_id,
                mac_address,
                ip_address,
                operation_id,
            )
            .await
    }

    async fn detach_vm_nic(
        &self,
        nic_id: &str,
        vm_id: &str,
        network_id: &str,
        mac_address: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let mut client = NwdClient::connect(&self.nwd_socket).await?;
        // #792: the guest MAC is threaded so nwd can release exactly this
        // NIC's DHCP reservation. An empty MAC (a source that predates the
        // field) is an explicit no-op in nwd, never a failed detach.
        client
            .detach_vm_nic(nic_id, vm_id, network_id, mac_address, operation_id)
            .await
    }
}

/// Production [`ObservedAttachmentSource`] for the Core runtime's
/// delete-time side-effect fallback drain (#405): the NodeCache
/// compatibility projection, shared with the agent server and the
/// `ProjectingCoreRuntime` wrapper.
///
/// Why the cache is a sound fallback source: in core-managed mode its VM
/// axis is a projection of the durable Core store — the startup rebuild
/// (`NodeCache::rebuild_from_core`) re-seeds `vm_fragments` and
/// `vm_attachments` from the authority's VM list BEFORE the executor
/// starts, so a VM created before an agent restart still has its
/// attachments recorded here even though the runtime's in-memory handle
/// map died with the process.
///
/// Derivation mirrors the agent-server legacy delete cleanup
/// (`reconcile.rs::cleanup_vm_resources`) so the two authorities cannot
/// diverge on the same data: the observed `vm_attachments` axis wins; a
/// missing observation falls back to deriving volume ids and
/// `{vm_id}-{network_id}` nic ids from the projected `vm_fragments`
/// spec; stord attachment handles ride `volume_handles` when recorded
/// (legacy-mode RPCs record them; the Core create path does not). When a
/// handle is absent the fallback drain detaches by `(volume, vm)` and then
/// closes every session stord marks `detached` (#711), so the
/// detach-then-close pair runs on the post-restart path too instead of
/// leaking an open session.
///
/// Read-only by contract: nothing is removed here. The delete's own
/// projection (`ProjectingCoreRuntime` → `remove_vm_state`) owns cache
/// mutation, so a FAILED delete can retry the fallback drain
/// idempotently against the same observed state.
pub struct NodeCacheAttachmentSource {
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
}

impl NodeCacheAttachmentSource {
    pub fn new(cache: Arc<tokio::sync::Mutex<NodeCache>>) -> Self {
        Self { cache }
    }
}

#[async_trait]
impl ObservedAttachmentSource for NodeCacheAttachmentSource {
    async fn observed_attachments(&self, vm_id: &str) -> ObservedVmAttachments {
        let cache = self.cache.lock().await;
        // Observed attachment axis first; the projected spec fragment is
        // the fallback (same precedence as cleanup_vm_resources).
        let derived_nics = || {
            cache
                .vm_fragments
                .get(vm_id)
                .and_then(|fragment| std::str::from_utf8(&fragment.spec_json).ok())
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
                .map(|spec| {
                    // The legacy-compatible nic id `{vm_id}-{network_id}` is
                    // the same deterministic function the Core runtime used
                    // at create time (`chv_hypervisor_api::nic_id`).
                    spec.nics
                        .into_iter()
                        .map(|nic| VmNicAttachmentRef {
                            nic_id: format!("{vm_id}-{}", nic.network_id),
                            network_id: nic.network_id,
                            mac_address: nic.mac_address,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let (volume_ids, nics): (Vec<String>, Vec<VmNicAttachmentRef>) =
            match cache.vm_attachment_state(vm_id) {
                Some(state) => {
                    // #792: prefer the MAC the attachment recorded; a cache
                    // written before the field existed backfills from the
                    // projected spec for the same nic id.
                    let derived = derived_nics();
                    let nics = state
                        .nics
                        .iter()
                        .map(|nic| {
                            let mac_address = if nic.mac_address.is_empty() {
                                derived
                                    .iter()
                                    .find(|d| d.nic_id == nic.nic_id)
                                    .map(|d| d.mac_address.clone())
                                    .unwrap_or_default()
                            } else {
                                nic.mac_address.clone()
                            };
                            VmNicAttachmentRef {
                                nic_id: nic.nic_id.clone(),
                                network_id: nic.network_id.clone(),
                                mac_address,
                            }
                        })
                        .collect();
                    (state.volume_ids.clone(), nics)
                }
                None => {
                    let volume_ids = cache
                        .vm_fragments
                        .get(vm_id)
                        .and_then(|fragment| std::str::from_utf8(&fragment.spec_json).ok())
                        .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
                        .map(|spec| spec.disks.into_iter().map(|disk| disk.volume_id).collect())
                        .unwrap_or_default();
                    (volume_ids, derived_nics())
                }
            };
        let volumes = volume_ids
            .into_iter()
            .map(|volume_id| {
                let handle = cache.volume_handles.get(&volume_id).cloned();
                (volume_id, handle)
            })
            .collect();
        ObservedVmAttachments { volumes, nics }
    }
}

/// E04 M2: production [`VolumeInUseOracle`] over the NodeCache projection.
///
/// The cache's VM axis is re-seeded from the Core store before the executor
/// starts and updated by the Succeeded-outcome projection, so "attached to a
/// running VM" is a durable answer rather than in-memory executor state. A VM
/// counts as running when its desired-state fragment says `Running` (a
/// stopped/stopping VM is safe to copy). An attachment recorded either in the
/// observed attachment axis or in the projected disk spec counts, so a lagging
/// projection cannot make a live disk look detached.
pub struct NodeCacheVolumeInUse {
    cache: Arc<tokio::sync::Mutex<NodeCache>>,
}

impl NodeCacheVolumeInUse {
    pub fn new(cache: Arc<tokio::sync::Mutex<NodeCache>>) -> Self {
        Self { cache }
    }
}

#[async_trait]
impl VolumeInUseOracle for NodeCacheVolumeInUse {
    async fn running_attachment(&self, volume_id: &str) -> Option<String> {
        let cache = self.cache.lock().await;
        for (vm_id, fragment) in &cache.vm_fragments {
            let Some(spec) = std::str::from_utf8(&fragment.spec_json)
                .ok()
                .and_then(|raw| crate::spec::VmSpec::from_json(raw).ok())
            else {
                // A fragment we cannot parse is not proof the disk is idle;
                // fail closed for the volume rather than copying it.
                if cache
                    .vm_attachment_state(vm_id)
                    .map(|state| state.volume_ids.iter().any(|id| id == volume_id))
                    .unwrap_or(false)
                {
                    return Some(vm_id.clone());
                }
                continue;
            };
            if !spec.desired_state.eq_ignore_ascii_case("running") {
                continue;
            }
            let observed = cache
                .vm_attachment_state(vm_id)
                .map(|state| state.volume_ids.iter().any(|id| id == volume_id))
                .unwrap_or(false);
            let projected = spec.disks.iter().any(|disk| disk.volume_id == volume_id);
            if observed || projected {
                return Some(vm_id.clone());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{DesiredStateFragment, VmNicAttachment};
    use chv_stord_api::chv_stord_api as stord_proto;
    use chv_stord_api::chv_stord_api::storage_service_server::StorageService;
    use std::sync::Mutex as StdMutex;
    use tonic::{Request, Response, Status};

    fn fragment(vm_id: &str, spec_json: &str) -> DesiredStateFragment {
        DesiredStateFragment {
            id: vm_id.to_string(),
            kind: "vm".to_string(),
            generation: "1".to_string(),
            spec_json: spec_json.as_bytes().to_vec(),
            policy_json: Vec::new(),
            updated_at: "2024-01-01T00:00:00Z".to_string(),
            updated_by: "cp".to_string(),
        }
    }

    fn source_with(cache: NodeCache) -> NodeCacheAttachmentSource {
        NodeCacheAttachmentSource::new(Arc::new(tokio::sync::Mutex::new(cache)))
    }

    #[tokio::test]
    async fn observed_attachment_axis_wins_and_carries_handles() {
        // The exact shape `project_vm` (live projection AND the startup
        // rebuild) records for a Core-created VM: vm_attachments with the
        // Core attachment ids, plus a legacy-mode volume handle.
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment(
            "vm-1",
            &["vol-0".to_string(), "vol-1".to_string()],
            &[
                VmNicAttachment {
                    nic_id: "vm-1-net-0".to_string(),
                    network_id: "net-0".to_string(),
                    mac_address: String::new(),
                },
                VmNicAttachment {
                    nic_id: "vm-1-net-1".to_string(),
                    network_id: "net-1".to_string(),
                    mac_address: String::new(),
                },
            ],
        );
        cache
            .volume_handles
            .insert("vol-0".to_string(), "handle-vol-0".to_string());
        let attachments = source_with(cache).observed_attachments("vm-1").await;
        assert_eq!(
            attachments.volumes,
            vec![
                ("vol-0".to_string(), Some("handle-vol-0".to_string())),
                ("vol-1".to_string(), None),
            ]
        );
        assert_eq!(
            attachments.nics,
            vec![
                VmNicAttachmentRef {
                    nic_id: "vm-1-net-0".to_string(),
                    network_id: "net-0".to_string(),
                    mac_address: String::new(),
                },
                VmNicAttachmentRef {
                    nic_id: "vm-1-net-1".to_string(),
                    network_id: "net-1".to_string(),
                    mac_address: String::new(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn missing_observation_derives_from_the_projected_spec_fragment() {
        // vm_attachments can be absent (a restored legacy cache the
        // startup rebuild refused to overwrite, or a hand-written cache);
        // the projected spec fragment still names the disks and networks,
        // and the derived nic id is the same `{vm}-{network}` function the
        // Core runtime used at create time.
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "vm",
            "vm-2",
            fragment(
                "vm-2",
                r#"{"name":"vm-2","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[{"volume_id":"vol-a"},{"volume_id":"vol-b"}],
                    "nics":[{"network_id":"net-x","mac_address":"02:00:00:00:00:01","ip_address":"10.0.0.2"}]}"#,
            ),
        );
        let attachments = source_with(cache).observed_attachments("vm-2").await;
        assert_eq!(
            attachments.volumes,
            vec![("vol-a".to_string(), None), ("vol-b".to_string(), None),]
        );
        assert_eq!(
            attachments.nics,
            vec![VmNicAttachmentRef {
                nic_id: "vm-2-net-x".to_string(),
                network_id: "net-x".to_string(),
                mac_address: "02:00:00:00:00:01".to_string(),
            }]
        );
    }

    #[tokio::test]
    async fn unknown_vm_observes_nothing() {
        // Neither axis knows the VM: the honest empty answer, which the
        // runtime turns into the logged crash residual (never a wrong
        // drain).
        let attachments = source_with(NodeCache::new("node-1"))
            .observed_attachments("vm-unknown")
            .await;
        assert!(attachments.is_empty());
    }

    // ---- E04 M2: live-disk copy gate --------------------------------------

    #[tokio::test]
    async fn volume_in_use_oracle_treats_running_attachments_as_live() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-live", &["vol-live".to_string()], &[]);
        cache.store_fragment(
            "vm",
            "vm-live",
            fragment(
                "vm-live",
                r#"{"name":"vm-live","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],"nics":[],"desired_state":"Running"}"#,
            ),
        );
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-live").await.as_deref(),
            Some("vm-live")
        );
        assert_eq!(oracle.running_attachment("vol-idle").await, None);
    }

    #[tokio::test]
    async fn volume_in_use_oracle_reads_the_projected_spec_disks() {
        let mut cache = NodeCache::new("node-1");
        cache.store_fragment(
            "vm",
            "vm-projected",
            fragment(
                "vm-projected",
                r#"{"name":"vm-projected","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[{"volume_id":"vol-projected"}],"nics":[],"desired_state":"Running"}"#,
            ),
        );
        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-projected").await.as_deref(),
            Some("vm-projected")
        );
    }

    #[tokio::test]
    async fn volume_in_use_oracle_ignores_stopped_vms_and_fails_closed_on_bad_specs() {
        let mut cache = NodeCache::new("node-1");
        cache.observe_vm_attachment("vm-stopped", &["vol-stopped".to_string()], &[]);
        cache.store_fragment(
            "vm",
            "vm-stopped",
            fragment(
                "vm-stopped",
                r#"{"name":"vm-stopped","cpus":1,"memory_bytes":1024,"kernel_path":"/dev/null",
                    "disks":[],"nics":[],"desired_state":"Stopped"}"#,
            ),
        );
        // An unparseable fragment is not proof the disk is idle. If the
        // observed axis still names the volume, refuse rather than copy.
        cache.observe_vm_attachment("vm-bad", &["vol-bad".to_string()], &[]);
        cache.store_fragment("vm", "vm-bad", fragment("vm-bad", "{not json"));

        let oracle = NodeCacheVolumeInUse::new(Arc::new(tokio::sync::Mutex::new(cache)));
        assert_eq!(
            oracle.running_attachment("vol-stopped").await,
            None,
            "a stopped VM is safe to copy"
        );
        assert_eq!(
            oracle.running_attachment("vol-bad").await.as_deref(),
            Some("vm-bad"),
            "an unparseable spec with an observed attachment fails closed"
        );
    }

    // ---- E07.3 class-`nfs` lease seam ------------------------------------

    #[tokio::test]
    async fn nfs_open_without_a_lease_manager_is_refused_before_any_stord_call() {
        let dir = tempfile::tempdir().unwrap();
        // The socket is deliberately absent: reaching stord would produce a
        // different (I/O) error, so the exact lease refusal proves no call.
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        );

        let error = controller
            .open_volume(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                false,
                HashMap::new(),
                Some("op-open"),
            )
            .await
            .expect_err("an nfs open without a lease manager must fail closed");
        match error {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(
                    reason.contains("requires a volume lease authority"),
                    "{reason}"
                );
            }
            other => panic!("expected ControlPlaneUnavailable, got {other:?}"),
        }
    }

    #[derive(Clone, Default)]
    struct RecordingStord {
        leases: Arc<StdMutex<Vec<Option<stord_proto::VolumeLeaseGrant>>>>,
    }

    #[tonic::async_trait]
    impl StorageService for RecordingStord {
        async fn open_volume(
            &self,
            req: Request<stord_proto::OpenVolumeRequest>,
        ) -> Result<Response<stord_proto::OpenVolumeResponse>, Status> {
            let inner = req.into_inner();
            self.leases.lock().unwrap().push(inner.lease.clone());
            Ok(Response::new(stord_proto::OpenVolumeResponse {
                result: Some(stord_proto::Result {
                    status: "ok".to_string(),
                    error_code: String::new(),
                    human_summary: String::new(),
                }),
                volume_id: inner.volume_id,
                attachment_handle: "handle-1".to_string(),
                export_kind: String::new(),
                export_path: String::new(),
            }))
        }

        async fn list_volume_sessions(
            &self,
            _req: Request<stord_proto::ListVolumeSessionsRequest>,
        ) -> Result<Response<stord_proto::ListVolumeSessionsResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn close_volume(
            &self,
            _req: Request<stord_proto::CloseVolumeRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn release_volume_lease(
            &self,
            _req: Request<stord_proto::ReleaseVolumeLeaseRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Ok(Response::new(stord_proto::Result {
                status: "ok".to_string(),
                error_code: String::new(),
                human_summary: String::new(),
            }))
        }
        async fn destroy_volume(
            &self,
            _req: Request<stord_proto::DestroyVolumeRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn stat_volume(
            &self,
            _req: Request<stord_proto::StatVolumeRequest>,
        ) -> Result<Response<stord_proto::StatVolumeResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn get_volume_health(
            &self,
            _req: Request<stord_proto::VolumeHealthRequest>,
        ) -> Result<Response<stord_proto::VolumeHealthResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn attach_volume_to_vm(
            &self,
            _req: Request<stord_proto::AttachVolumeToVmRequest>,
        ) -> Result<Response<stord_proto::AttachVolumeToVmResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn detach_volume_from_vm(
            &self,
            _req: Request<stord_proto::DetachVolumeFromVmRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn resize_volume(
            &self,
            _req: Request<stord_proto::ResizeVolumeRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn prepare_snapshot(
            &self,
            _req: Request<stord_proto::PrepareSnapshotRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn prepare_clone(
            &self,
            _req: Request<stord_proto::PrepareCloneRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn restore_snapshot(
            &self,
            _req: Request<stord_proto::RestoreSnapshotRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn delete_snapshot(
            &self,
            _req: Request<stord_proto::DeleteSnapshotRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn set_device_policy(
            &self,
            _req: Request<stord_proto::SetDevicePolicyRequest>,
        ) -> Result<Response<stord_proto::Result>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn trigger_disk_migration(
            &self,
            _req: Request<stord_proto::TriggerDiskMigrationRequest>,
        ) -> Result<Response<stord_proto::TriggerDiskMigrationResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn get_disk_migration_status(
            &self,
            _req: Request<stord_proto::GetDiskMigrationStatusRequest>,
        ) -> Result<Response<stord_proto::GetDiskMigrationStatusResponse>, Status> {
            Err(Status::unimplemented(""))
        }
        async fn resume_disk_migration(
            &self,
            _req: Request<stord_proto::ResumeDiskMigrationRequest>,
        ) -> Result<Response<stord_proto::ResumeDiskMigrationResponse>, Status> {
            Err(Status::unimplemented(""))
        }
    }

    struct GrantingAuthority;

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for GrantingAuthority {
        async fn acquire(
            &self,
            node_id: &str,
            volume_id: &str,
            operation_id: &str,
            _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Ok(
                control_plane_node_api::control_plane_node_api::VolumeLease {
                    volume_id: volume_id.to_string(),
                    owner_node_id: node_id.to_string(),
                    epoch: 7,
                    state: control_plane_node_api::control_plane_node_api::VolumeLeaseState::Held
                        as i32,
                    operation_id: operation_id.to_string(),
                    purpose:
                        control_plane_node_api::control_plane_node_api::VolumeLeasePurpose::Write
                            as i32,
                    acquired_unix_ms: 1,
                    renewed_unix_ms: 1,
                    expires_unix_ms: 1_700_000_030_000,
                    handoff_destination_node_id: None,
                    handoff_epoch: None,
                    violation_reason: None,
                },
            )
        }

        async fn renew(
            &self,
            node_id: &str,
            volume_id: &str,
            epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: format!("unexpected renew for {volume_id} on {node_id} at {epoch}"),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(None)
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Ok(true)
        }
    }

    /// Authority that counts acquisition attempts and refuses them. A
    /// read-only `nfs` Core open must be refused before this is reached.
    #[derive(Clone, Default)]
    struct CountingAuthority {
        acquires: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::VolumeLeaseAuthority for CountingAuthority {
        async fn acquire(
            &self,
            _node_id: &str,
            volume_id: &str,
            _operation_id: &str,
            _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            self.acquires
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(ChvError::Internal {
                reason: format!(
                    "read-only nfs volume {volume_id} must be refused before acquisition"
                ),
            })
        }

        async fn renew(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
        ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected renew in a read-only refusal test".to_string(),
            })
        }

        async fn release(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }

        async fn get(
            &self,
            _volume_id: &str,
        ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
        {
            Ok(None)
        }

        async fn report_volume_lease_violation(
            &self,
            _node_id: &str,
            _volume_id: &str,
            _epoch: u64,
            _kind: &str,
            _reason: &str,
        ) -> Result<bool, ChvError> {
            Err(ChvError::Internal {
                reason: "unexpected violation report in a read-only refusal test".to_string(),
            })
        }
    }

    struct NoopWitness;

    /// Witness releaser that counts calls, so a refusal test can assert the
    /// Core seam never reached the export witness either.
    struct CountingWitness {
        releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::LeaseWitnessReleaser for CountingWitness {
        async fn release(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: &HashMap<String, String>,
            _holder_node_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            self.releases
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    #[tonic::async_trait]
    impl crate::volume_lease_client::LeaseWitnessReleaser for NoopWitness {
        async fn release(
            &self,
            _volume_id: &str,
            _backend_class: &str,
            _locator: &str,
            _options: &HashMap<String, String>,
            _holder_node_id: &str,
            _epoch: u64,
            _reason: &str,
        ) -> Result<(), ChvError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn nfs_open_with_an_unreachable_cp_is_refused_before_stord() {
        // CP-unreachable fail-closed: an acquire that errors must stop the
        // open at the lease seam. The stord socket is deliberately absent, so
        // reaching stord would surface a different (I/O) error and the exact
        // CP refusal proves the open never got there.
        struct UnreachableAuthority;
        #[tonic::async_trait]
        impl crate::volume_lease_client::VolumeLeaseAuthority for UnreachableAuthority {
            async fn acquire(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _operation_id: &str,
                _purpose: control_plane_node_api::control_plane_node_api::VolumeLeasePurpose,
            ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError>
            {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn renew(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
            ) -> Result<control_plane_node_api::control_plane_node_api::VolumeLease, ChvError>
            {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn release(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
                _reason: &str,
            ) -> Result<(), ChvError> {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn get(
                &self,
                _volume_id: &str,
            ) -> Result<Option<control_plane_node_api::control_plane_node_api::VolumeLease>, ChvError>
            {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }

            async fn report_volume_lease_violation(
                &self,
                _node_id: &str,
                _volume_id: &str,
                _epoch: u64,
                _kind: &str,
                _reason: &str,
            ) -> Result<bool, ChvError> {
                Err(ChvError::ControlPlaneUnavailable {
                    reason: "hermetic test: control plane unreachable".to_string(),
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(UnreachableAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache,
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager);

        let error = controller
            .open_volume(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                false,
                HashMap::new(),
                Some("op-open"),
            )
            .await
            .expect_err("an unreachable CP must fail the nfs open closed");
        match error {
            ChvError::ControlPlaneUnavailable { reason } => {
                assert!(reason.contains("unreachable"), "{reason}");
            }
            other => panic!("expected ControlPlaneUnavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn nfs_open_with_a_manager_acquires_and_sends_the_exact_grant() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("stord.sock");
        let sink = RecordingStord::default();
        let recorded = sink.leases.clone();
        let uds = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(stord_proto::storage_service_server::StorageServiceServer::new(sink))
                .serve_with_incoming(tokio_stream::wrappers::UnixListenerStream::new(uds))
                .await
                .unwrap();
        });

        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(GrantingAuthority),
            Arc::new(NoopWitness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(socket, dir.path().join("nwd.sock"))
            .with_volume_leases(manager);

        let (opened_volume, attachment_handle, export_path) = controller
            .open_volume(
                "vol-1",
                "nfs",
                "/mnt/chv-shared/vol-1.img",
                false,
                HashMap::new(),
                Some("op-open"),
            )
            .await
            .expect("a manager-authorized nfs open succeeds");

        assert_eq!(opened_volume, "vol-1");
        assert_eq!(attachment_handle, "handle-1");
        assert_eq!(export_path, "");
        let (grant_epoch, grant_holder, grant_operation) = {
            let leases = recorded.lock().unwrap();
            let grant = leases[0].as_ref().expect("open carries a lease grant");
            (
                grant.lease_epoch,
                grant.lease_holder_node_id.clone(),
                grant.lease_operation_id.clone(),
            )
        };
        assert_eq!(grant_epoch, 7);
        assert_eq!(grant_holder, "node-1");
        assert_eq!(grant_operation, "op-open");
        assert_eq!(
            cache
                .lock()
                .await
                .volume_leases
                .get("vol-1")
                .map(|hint| hint.epoch),
            Some(7)
        );
    }

    #[tokio::test]
    async fn nfs_read_only_open_through_the_core_seam_is_refused_before_any_grant_or_stord_call() {
        let dir = tempfile::tempdir().unwrap();
        // Both sockets are deliberately absent: reaching the CP or stord
        // would surface a different error, so the exact typed refusal
        // proves neither was contacted.
        let acquires = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let witness_releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let authority = CountingAuthority {
            acquires: acquires.clone(),
        };
        let witness = CountingWitness {
            releases: witness_releases.clone(),
        };
        let cache = Arc::new(tokio::sync::Mutex::new(NodeCache::new("node-1")));
        let manager = VolumeLeaseManager::new(
            Arc::new(authority),
            Arc::new(witness),
            "node-1",
            cache.clone(),
            None,
        );
        let controller = AgentResourceController::new(
            dir.path().join("missing-stord.sock"),
            dir.path().join("missing-nwd.sock"),
        )
        .with_volume_leases(manager);

        let error = controller
            .open_volume(
                "vol-ro",
                "nfs",
                "/mnt/chv-shared/vol-ro.img",
                true,
                HashMap::new(),
                Some("op-ro"),
            )
            .await
            .expect_err("a read-only nfs open has no v1 shared-reader mode");
        match error {
            ChvError::InvalidArgument { field, reason } => {
                assert_eq!(field, "read_only");
                assert!(
                    reason.contains("NFS_READ_ONLY_UNSUPPORTED:"),
                    "the exact refusal code must survive the Core seam: {reason}"
                );
                assert!(reason.contains("vol-ro"), "{reason}");
            }
            other => panic!("expected InvalidArgument, got {other:?}"),
        }
        assert_eq!(
            acquires.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no CP grant may be acquired for a read-only nfs disk"
        );
        assert_eq!(
            witness_releases.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no export-witness call may happen for a refused read-only open"
        );
        assert!(
            cache.lock().await.volume_leases.is_empty(),
            "no lease hint may be persisted for a refused read-only open"
        );
    }
}

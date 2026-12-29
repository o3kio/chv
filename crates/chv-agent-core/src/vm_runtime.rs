use chv_errors::ChvError;
use chv_hypervisor_api::{BootObservation, HypervisorAdapter, VmConfig, VmCounters, VmInfo};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
pub struct VmRecord {
    pub vm_id: String,
    pub observed_generation: String,
    pub runtime_status: String,
    /// Observed health from the legacy runtime (`Unknown` until a start is
    /// observed, `Healthy` after a successful start, `Unhealthy` after a
    /// recorded failure). Core-managed telemetry does not use this record and
    /// continues to report `Unknown`.
    pub health_status: String,
    pub last_error: Option<String>,
    pub consecutive_failures: u32,
    pub cpus: u32,
    pub memory_bytes: u64,
    /// Configured virtio-balloon settings for this VM, including the current
    /// desired target. `None` means the VM was created without a balloon.
    pub balloon: Option<chv_common::balloon::BalloonConfig>,
    /// Whether the mutable `balloon.size_bytes` target is backed by a live
    /// observation/apply for this VMM generation. Adopted VMs whose live
    /// target could not be read stay unverified so the next Running reconcile
    /// applies the desired target once (#1254 review).
    pub balloon_target_verified: bool,
}

/// Balloon evidence supplied by startup adoption: immutable device features
/// come from the desired-state fragment, while the mutable target is seeded
/// from the live VMM observation when available (#1254 review).
pub struct AdoptedBalloon {
    pub config: chv_common::balloon::BalloonConfig,
    pub live_target_bytes: Option<u64>,
}

pub struct VmRuntime {
    vms: Arc<RwLock<HashMap<String, VmRecord>>>,
    failure_counts: Arc<RwLock<HashMap<String, (u32, String)>>>,
    adapter: Arc<dyn HypervisorAdapter>,
}

impl Clone for VmRuntime {
    fn clone(&self) -> Self {
        Self {
            vms: self.vms.clone(),
            failure_counts: self.failure_counts.clone(),
            adapter: self.adapter.clone(),
        }
    }
}

impl VmRuntime {
    pub fn new(adapter: Arc<dyn HypervisorAdapter>) -> Self {
        Self {
            vms: Arc::new(RwLock::new(HashMap::new())),
            failure_counts: Arc::new(RwLock::new(HashMap::new())),
            adapter,
        }
    }

    pub async fn pty_master(&self, vm_id: &str) -> Option<OwnedFd> {
        self.adapter.pty_master(vm_id).await
    }

    pub async fn pty_output_rx(
        &self,
        vm_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>> {
        self.adapter.pty_output_rx(vm_id).await
    }

    pub async fn pty_scrollback(&self, vm_id: &str) -> Option<Vec<u8>> {
        self.adapter.pty_scrollback(vm_id).await
    }

    pub async fn create_vm(
        &self,
        vm_id: impl Into<String>,
        generation: impl Into<String>,
        config: &VmConfig,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        let id = vm_id.into();
        self.adapter.create_vm(config, operation_id).await?;
        let prior_failures = self
            .failure_counts
            .read()
            .await
            .get(&id)
            .map(|(c, _)| *c)
            .unwrap_or(0);
        let mut map = self.vms.write().await;
        map.insert(
            id.clone(),
            VmRecord {
                vm_id: id,
                observed_generation: generation.into(),
                runtime_status: "Created".to_string(),
                health_status: "Unknown".to_string(),
                last_error: None,
                consecutive_failures: prior_failures,
                cpus: config.cpus,
                memory_bytes: config.memory_bytes,
                balloon: config.balloon,
                balloon_target_verified: config.balloon.is_some(),
            },
        );
        Ok(())
    }

    /// #1032: record an explicit start/reboot failure truthfully. Every failed
    /// start is `Unhealthy` with its stable code (not only liveness timeouts).
    /// The runtime status is derived from the adapter's observed `vm.info`
    /// state when available, otherwise the previous status is preserved — a
    /// paused VM must not be reported `Running` merely because an operation
    /// failed.
    async fn record_start_failure(&self, vm_id: &str, error: &ChvError) {
        let observed_runtime_status = self
            .adapter
            .vm_info(vm_id)
            .await
            .ok()
            .map(|info| Self::runtime_status_from_ch_state(&info.state));
        let mut map = self.vms.write().await;
        if let Some(rec) = map.get_mut(vm_id) {
            if let Some(status) = observed_runtime_status {
                rec.runtime_status = status.to_string();
            }
            rec.health_status = "Unhealthy".to_string();
            rec.last_error = Some(error.error_code().to_string());
        }
    }

    pub async fn start_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        let observation = match self.adapter.start_vm(vm_id, operation_id).await {
            Ok(observation) => observation,
            Err(error) => {
                self.record_start_failure(vm_id, &error).await;
                return Err(error);
            }
        };
        let mut map = self.vms.write().await;
        let rec = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        rec.runtime_status = "Running".to_string();
        match observation {
            // #1032 review: only a serial-console observation of guest
            // execution is positive health evidence. It is the sole outcome
            // allowed to clear failure bookkeeping.
            BootObservation::Observed => {
                rec.health_status = "Healthy".to_string();
                rec.last_error = None;
                rec.consecutive_failures = 0;
            }
            // #1032 review: `AlreadyRunning` is idempotent runtime status, not
            // proof that this VM is healthy. An adopted VM may be `Unknown`
            // and a previously unhealthy VM may still be broken; preserve
            // both the health verdict and the failure bookkeeping.
            BootObservation::AlreadyRunning => {}
            // Off/Null: the start succeeded but liveness is unobservable, so
            // health stays whatever it was (Unknown for a fresh VM).
            BootObservation::Unobservable => {}
        }
        let observed = matches!(observation, BootObservation::Observed);
        drop(map);
        if observed {
            self.failure_counts.write().await.remove(vm_id);
        }
        Ok(())
    }

    /// Record that the VM is running because the hypervisor resumed it out of
    /// band — the E09 destination's `receive-migration` completes by resuming
    /// the guest, so no `start_vm` call observes the transition. Updates the
    /// same bookkeeping `start_vm` does, without touching the adapter. A VM
    /// with no runtime record is left alone.
    pub async fn mark_running(&self, vm_id: &str) {
        let mut map = self.vms.write().await;
        let Some(rec) = map.get_mut(vm_id) else {
            return;
        };
        rec.runtime_status = "Running".to_string();
        // #1032 review: resuming out of band proves the VM is running, not
        // that the guest executed. Preserve the source record's health verdict
        // and failure bookkeeping; only a serial-console `Observed` start may
        // promote health or clear failures.
    }

    /// Map Cloud Hypervisor's `vm.info` state to the runtime vocabulary.
    ///
    /// `--no-shutdown` keeps the VMM process alive after a guest-initiated
    /// poweroff, so `Shutdown` is a *stopped* VM (the VMM is only the shell),
    /// not a missing one. An explicit operator StopVm does not use this
    /// steady state: it terminates the VMM and removes the runtime entry.
    pub fn runtime_status_from_ch_state(state: &str) -> &'static str {
        match state {
            "Running" => "Running",
            "Paused" => "Paused",
            "Shutdown" => "Stopped",
            _ => "Created",
        }
    }

    /// Restore the observation/reconcile record for a VM whose VMM was
    /// adopted at agent startup.
    ///
    /// Adoption rebuilds the adapter's *process* map, but the runtime map is
    /// in-memory bookkeeping that is lost with the process. Without this,
    /// reconciliation sees a `Running` VM as missing (and tries to re-create
    /// it over its own live VMM), `start_vm` returns `NotFound`, and telemetry
    /// never updates the control plane's observed state. The caller supplies
    /// the state Cloud Hypervisor itself reports; an existing record is never
    /// overwritten.
    pub async fn record_adopted(
        &self,
        vm_id: &str,
        generation: String,
        cpus: u32,
        memory_bytes: u64,
        runtime_status: &str,
    ) {
        self.record_adopted_with_balloon(
            vm_id,
            generation,
            cpus,
            memory_bytes,
            runtime_status,
            None,
        )
        .await;
    }

    /// Adoption variant carrying the fragment's configured balloon so runtime
    /// target reconciliation has the authoritative configured-device state.
    /// Without a live VMM observation the mutable target stays unverified, so
    /// the next Running reconcile applies the desired target once.
    pub async fn record_adopted_with_balloon(
        &self,
        vm_id: &str,
        generation: String,
        cpus: u32,
        memory_bytes: u64,
        runtime_status: &str,
        balloon: Option<chv_common::balloon::BalloonConfig>,
    ) {
        let balloon = balloon.map(|config| AdoptedBalloon {
            config,
            live_target_bytes: None,
        });
        self.record_adopted_with_live_balloon(
            vm_id,
            generation,
            cpus,
            memory_bytes,
            runtime_status,
            balloon,
        )
        .await;
    }

    /// Adoption variant that seeds the mutable balloon target from the live
    /// VMM observation while taking immutable device identity/features from
    /// the desired-state fragment. A missing live target (`None`) leaves the
    /// target unverified so the next Running reconcile applies the fragment's
    /// desired target once instead of masking the mismatch (#1254 review).
    pub async fn record_adopted_with_live_balloon(
        &self,
        vm_id: &str,
        generation: String,
        cpus: u32,
        memory_bytes: u64,
        runtime_status: &str,
        balloon: Option<AdoptedBalloon>,
    ) {
        let (balloon, balloon_target_verified) = match balloon {
            Some(AdoptedBalloon {
                mut config,
                live_target_bytes: Some(live_target),
            }) => {
                config.size_bytes = live_target;
                (Some(config), true)
            }
            Some(AdoptedBalloon {
                config,
                live_target_bytes: None,
            }) => (Some(config), false),
            None => (None, false),
        };
        let mut map = self.vms.write().await;
        if map.contains_key(vm_id) {
            return;
        }
        map.insert(
            vm_id.to_string(),
            VmRecord {
                vm_id: vm_id.to_string(),
                observed_generation: generation,
                runtime_status: runtime_status.to_string(),
                health_status: "Unknown".to_string(),
                last_error: None,
                consecutive_failures: 0,
                cpus,
                memory_bytes,
                balloon,
                balloon_target_verified,
            },
        );
    }

    /// Numeric-generation ordering used by every runtime write.
    ///
    /// #876 review: operations on one VM are dispatched concurrently, so a
    /// newer generation can complete before an older one. Legacy telemetry
    /// reads this record, so an older completion must not regress it below
    /// the (now monotonic) cache. A non-numeric pair is not ordered and keeps
    /// the previous replace behaviour.
    fn is_lower_generation(incoming: &str, current: &str) -> bool {
        match (incoming.parse::<u64>(), current.parse::<u64>()) {
            (Ok(incoming), Ok(current)) => incoming < current,
            _ => false,
        }
    }

    /// Advance the observed generation of an existing runtime record.
    ///
    /// #860: the control plane's lifecycle generation is the authority for
    /// drift, so a successful Start/Reboot/Stop/Resume/Pause/Resize must move
    /// the record past the generation it was created with. Returns `false`
    /// when no record exists (nothing to report).
    pub async fn observe_generation(&self, vm_id: &str, generation: impl Into<String>) -> bool {
        let generation = generation.into();
        let mut map = self.vms.write().await;
        match map.get_mut(vm_id) {
            Some(record) => {
                if !Self::is_lower_generation(&generation, &record.observed_generation) {
                    record.observed_generation = generation;
                }
                true
            }
            None => false,
        }
    }

    pub async fn stop_vm(
        &self,
        vm_id: &str,
        force: bool,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter.stop_vm(vm_id, force, operation_id).await?;
        let mut map = self.vms.write().await;
        if let Some(rec) = map.get_mut(vm_id) {
            rec.runtime_status = "Stopped".to_string();
        }
        Ok(())
    }

    pub async fn delete_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        self.adapter.delete_vm(vm_id, operation_id).await?;
        self.vms.write().await.remove(vm_id);
        Ok(())
    }

    pub async fn reboot_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        let observation = match self.adapter.reboot_vm(vm_id, operation_id).await {
            Ok(observation) => observation,
            Err(error) => {
                self.record_start_failure(vm_id, &error).await;
                return Err(error);
            }
        };
        let mut map = self.vms.write().await;
        let rec = map.get_mut(vm_id).ok_or_else(|| ChvError::NotFound {
            resource: "vm".to_string(),
            id: vm_id.to_string(),
        })?;
        rec.runtime_status = "Running".to_string();
        // #1032: a reboot starts a fresh boot; it is Healthy only once guest
        // execution was observed. Off/Null leave the prior health untouched.
        if observation == BootObservation::Observed {
            rec.health_status = "Healthy".to_string();
            rec.last_error = None;
            rec.consecutive_failures = 0;
        }
        Ok(())
    }

    pub async fn resize_vm(
        &self,
        vm_id: &str,
        cpus: Option<u32>,
        memory_bytes: Option<u64>,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .resize_vm(vm_id, cpus, memory_bytes, operation_id)
            .await
    }

    pub async fn vm_info(&self, vm_id: &str) -> Result<VmInfo, ChvError> {
        self.adapter.vm_info(vm_id).await
    }

    pub async fn vm_counters(&self, vm_id: &str) -> Result<VmCounters, ChvError> {
        self.adapter.vm_counters(vm_id).await
    }

    pub async fn snapshot_vm(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .snapshot_vm(vm_id, destination, operation_id)
            .await
    }

    pub async fn restore_snapshot(
        &self,
        vm_id: &str,
        source: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.restore_snapshot_with_options(
            vm_id,
            source,
            &chv_common::restore_options::RestoreOptions::default(),
            operation_id,
        )
        .await
    }

    pub async fn restore_snapshot_with_options(
        &self,
        vm_id: &str,
        source: &str,
        restore_options: &chv_common::restore_options::RestoreOptions,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .restore_snapshot_with_options(vm_id, source, restore_options, operation_id)
            .await
    }

    pub async fn pause_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        self.adapter.pause_vm(vm_id, operation_id).await?;
        let mut map = self.vms.write().await;
        if let Some(rec) = map.get_mut(vm_id) {
            rec.runtime_status = "Paused".to_string();
        }
        Ok(())
    }

    pub async fn resume_vm(&self, vm_id: &str, operation_id: Option<&str>) -> Result<(), ChvError> {
        self.adapter.resume_vm(vm_id, operation_id).await?;
        let mut map = self.vms.write().await;
        if let Some(rec) = map.get_mut(vm_id) {
            rec.runtime_status = "Running".to_string();
            // #1032 review: resuming an already-running VM is an adapter
            // no-op. It is not evidence of guest execution, so a prior
            // `Unhealthy` liveness verdict must survive it. Only an observed
            // boot sets Healthy.
        }
        Ok(())
    }

    pub async fn power_button(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter.power_button(vm_id, operation_id).await
    }

    /// Journal-only diagnostic NMI injection. Delegates to the adapter without
    /// mutating runtime status: the guest may crash or continue.
    pub async fn inject_nmi(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter.inject_nmi(vm_id, operation_id).await
    }

    /// #1249 review: atomically prove the live VMM Running and inject NMI
    /// under the adapter's per-VM lifecycle lock so legacy pause/stop/reconcile
    /// paths cannot invalidate the proof between probe and send.
    pub async fn inject_nmi_if_running(
        &self,
        vm_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .inject_nmi_if_running(vm_id, operation_id)
            .await
    }

    pub async fn add_disk(
        &self,
        vm_id: &str,
        params: &chv_hypervisor_api::AddDiskParams,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        self.adapter.add_disk(vm_id, params, operation_id).await
    }

    pub async fn remove_device(
        &self,
        vm_id: &str,
        device_id: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .remove_device(vm_id, device_id, operation_id)
            .await
    }

    pub async fn add_net(
        &self,
        vm_id: &str,
        params: &chv_hypervisor_api::AddNetParams,
        operation_id: Option<&str>,
    ) -> Result<String, ChvError> {
        self.adapter.add_net(vm_id, params, operation_id).await
    }

    pub async fn resize_disk(
        &self,
        vm_id: &str,
        disk_id: &str,
        new_size_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .resize_disk(vm_id, disk_id, new_size_bytes, operation_id)
            .await
    }

    pub async fn ping(&self, vm_id: &str) -> Result<bool, ChvError> {
        self.adapter.ping(vm_id).await
    }

    pub async fn coredump(
        &self,
        vm_id: &str,
        destination: &str,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .coredump(vm_id, destination, operation_id)
            .await
    }

    pub async fn send_migration(
        &self,
        vm_id: &str,
        destination_url: &str,
        options: &chv_common::migration_tuning::MigrationSendOptions,
        tls_dir: Option<&str>,
        operation_id: Option<&str>,
        migration_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .send_migration(
                vm_id,
                destination_url,
                options,
                tls_dir,
                operation_id,
                migration_id,
            )
            .await
    }

    pub async fn receive_migration(
        &self,
        vm_id: &str,
        receiver_url: &str,
        tls_dir: Option<&str>,
        operation_id: Option<&str>,
        migration_id: Option<&str>,
    ) -> Result<(), ChvError> {
        self.adapter
            .receive_migration(vm_id, receiver_url, tls_dir, operation_id, migration_id)
            .await
    }

    /// Wait until the adapter's migration receiver is listening on
    /// `receiver_url` (E09 H1: the destination ACKs only after this).
    pub async fn receive_migration_ready(
        &self,
        receiver_url: &str,
        timeout: std::time::Duration,
    ) -> Result<(), ChvError> {
        self.adapter
            .receive_migration_ready(receiver_url, timeout)
            .await
    }

    pub async fn get_vm_state(&self, vm_id: &str) -> Result<String, ChvError> {
        self.adapter.get_vm_state(vm_id).await
    }

    pub async fn get(&self, vm_id: &str) -> Option<VmRecord> {
        self.vms.read().await.get(vm_id).cloned()
    }

    pub async fn list(&self) -> Vec<VmRecord> {
        self.vms.read().await.values().cloned().collect()
    }

    pub async fn record_failure(
        &self,
        vm_id: impl Into<String>,
        generation: impl Into<String>,
        error: impl Into<String>,
    ) {
        let vm_id = vm_id.into();
        let generation = generation.into();
        let error = error.into();
        let mut map = self.vms.write().await;
        // Only update existing records; do not create phantom records for VMs
        // that were never successfully created. A phantom record causes the
        // reconciler to skip creation and try start/stop on a non-existent VM.
        if let Some(entry) = map.get_mut(&vm_id) {
            let stale = Self::is_lower_generation(&generation, &entry.observed_generation);
            if !stale {
                entry.observed_generation = generation;
                entry.runtime_status = "Failed".to_string();
                entry.health_status = "Unhealthy".to_string();
                entry.last_error = Some(error);
            }
            // Backoff bookkeeping advances even for a stale completion, but
            // the failure is attributed to the generation telemetry actually
            // reports: a lower generation must not surface as `Failed` at the
            // newer one (the control-plane upsert refreshes status on an
            // equal generation).
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            let count = entry.consecutive_failures;
            let backoff_generation = entry.observed_generation.clone();
            drop(map);
            self.failure_counts
                .write()
                .await
                .insert(vm_id, (count, backoff_generation));
        } else {
            drop(map);
            let mut fc = self.failure_counts.write().await;
            let entry = fc.entry(vm_id).or_insert((0, generation.clone()));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = generation;
        }
    }

    pub async fn consecutive_failures(&self, vm_id: &str) -> u32 {
        self.failure_counts
            .read()
            .await
            .get(vm_id)
            .map(|(c, _)| *c)
            .unwrap_or(0)
    }

    pub async fn consecutive_failures_for_generation(&self, vm_id: &str, generation: &str) -> u32 {
        self.failure_counts
            .read()
            .await
            .get(vm_id)
            .filter(|(_, gen)| gen == generation)
            .map(|(c, _)| *c)
            .unwrap_or(0)
    }

    pub async fn clear_failure_count(&self, vm_id: &str) {
        self.failure_counts.write().await.remove(vm_id);
    }

    /// Converge a live balloon target under the adapter's lifecycle lock.
    /// Requires the VM to already have a configured balloon and validates the
    /// target against the VM's configured memory before any VMM side effect.
    pub async fn update_vm_balloon_target(
        &self,
        vm_id: &str,
        desired_balloon_bytes: u64,
        operation_id: Option<&str>,
    ) -> Result<(), ChvError> {
        {
            let map = self.vms.read().await;
            let record = map.get(vm_id).ok_or_else(|| ChvError::NotFound {
                resource: "vm".to_string(),
                id: vm_id.to_string(),
            })?;
            let Some(mut balloon) = record.balloon else {
                return Err(ChvError::Precondition {
                    code: "BALLOON_NOT_CONFIGURED".to_string(),
                    reason: format!(
                        "vm {vm_id} has no virtio-balloon device configured; balloon target updates are refused"
                    ),
                });
            };
            balloon.size_bytes = desired_balloon_bytes;
            balloon
                .validate_for_memory(record.memory_bytes)
                .map_err(|reason| ChvError::InvalidArgument {
                    field: "balloon.size_bytes".to_string(),
                    reason,
                })?;
        }
        self.adapter
            .update_vm_balloon_target(vm_id, desired_balloon_bytes, operation_id)
            .await?;
        let mut map = self.vms.write().await;
        if let Some(record) = map.get_mut(vm_id) {
            if let Some(balloon) = record.balloon.as_mut() {
                balloon.size_bytes = desired_balloon_bytes;
            }
            record.balloon_target_verified = record.balloon.is_some();
        }
        Ok(())
    }

    pub async fn update_vm_config(&self, vm_id: &str, cpus: u32, memory_bytes: u64) -> bool {
        let mut map = self.vms.write().await;
        if let Some(rec) = map.get_mut(vm_id) {
            rec.cpus = cpus;
            rec.memory_bytes = memory_bytes;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chv_agent_runtime_ch::mock::MockCloudHypervisorAdapter;
    use std::path::PathBuf;

    fn test_runtime() -> (VmRuntime, Arc<MockCloudHypervisorAdapter>) {
        let mock = Arc::new(MockCloudHypervisorAdapter::default());
        (VmRuntime::new(mock.clone()), mock)
    }

    #[tokio::test]
    async fn vm_runtime_create_and_get() {
        let (rt, mock) = test_runtime();
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        rt.create_vm("vm-1", "5", &config, Some("op-1"))
            .await
            .unwrap();
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.observed_generation, "5");
        assert_eq!(rec.runtime_status, "Created");
        assert_eq!(rec.health_status, "Unknown");
        assert!(mock.vms.lock().unwrap().contains_key("vm-1"));
    }

    #[tokio::test]
    async fn vm_runtime_start_and_stop() {
        let (rt, _mock) = test_runtime();
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        rt.create_vm("vm-1", "5", &config, Some("op-1"))
            .await
            .unwrap();
        rt.start_vm("vm-1", Some("op-2")).await.unwrap();
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(rec.health_status, "Healthy");
        assert_eq!(rec.last_error, None);
        rt.stop_vm("vm-1", false, Some("op-3")).await.unwrap();
        assert_eq!(rt.get("vm-1").await.unwrap().runtime_status, "Stopped");
    }

    #[tokio::test]
    async fn vm_runtime_boot_liveness_timeout_reports_running_unhealthy_and_code() {
        let (rt, mock) = test_runtime();
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        rt.create_vm("vm-1", "5", &config, Some("op-1"))
            .await
            .unwrap();
        *mock.boot_did_not_execute.lock().unwrap() = true;

        let error = rt.start_vm("vm-1", Some("op-2")).await.unwrap_err();
        assert!(
            matches!(error, ChvError::BootDidNotExecute { .. }),
            "got {error:?}"
        );
        assert_eq!(error.error_code(), "BOOT_DID_NOT_EXECUTE");
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(
            rec.runtime_status, "Running",
            "the VMM is left running on a liveness timeout"
        );
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("BOOT_DID_NOT_EXECUTE"));

        // A later successful start heals the observed health.
        *mock.boot_did_not_execute.lock().unwrap() = false;
        rt.start_vm("vm-1", Some("op-3")).await.unwrap();
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.health_status, "Healthy");
        assert_eq!(rec.last_error, None);
    }

    fn test_config(vm_id: &str) -> VmConfig {
        VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: vm_id.to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from(format!("/var/lib/chv/agent/vms/{vm_id}/vm.sock")),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,
            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        }
    }

    /// #1032 review: `Off`/`Null` boot successfully but guest execution is
    /// unobservable. A fresh VM must stay `Unknown` rather than being promoted
    /// to `Healthy` on no evidence.
    #[tokio::test]
    async fn vm_runtime_unobservable_start_preserves_unknown_health() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        *mock.start_outcome.lock().unwrap() = BootObservation::Unobservable;
        rt.start_vm("vm-1", Some("op-2")).await.unwrap();
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(
            rec.health_status, "Unknown",
            "an unobservable boot must not claim Healthy"
        );
        assert_eq!(rec.last_error, None);
    }

    /// #1032 review: every explicit-start failure is `Unhealthy` with its
    /// stable code — not just liveness timeouts.
    #[tokio::test]
    async fn vm_runtime_non_liveness_start_failure_after_healthy_is_recorded() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        rt.start_vm("vm-1", Some("op-2")).await.unwrap();
        assert_eq!(rt.get("vm-1").await.unwrap().health_status, "Healthy");

        *mock.fail_start.lock().unwrap() = true;
        let error = rt.start_vm("vm-1", Some("op-3")).await.unwrap_err();
        assert!(matches!(error, ChvError::Internal { .. }), "{error:?}");
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("INTERNAL_ERROR"));
        assert_eq!(
            rec.runtime_status, "Running",
            "status is derived from the adapter's observed vm.info"
        );
    }

    /// #1032 review: a failed start must not hardcode `Running`; a VM the
    /// adapter reports as `Paused` stays `Paused` while its health records the
    /// failure.
    #[tokio::test]
    async fn vm_runtime_failure_after_timeout_preserves_paused_status() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        *mock.boot_did_not_execute.lock().unwrap() = true;
        rt.start_vm("vm-1", Some("op-2")).await.unwrap_err();
        assert_eq!(rt.get("vm-1").await.unwrap().runtime_status, "Running");

        mock.vm_states
            .lock()
            .unwrap()
            .insert("vm-1".to_string(), "Paused".to_string());
        let error = rt.start_vm("vm-1", Some("op-3")).await.unwrap_err();
        assert_eq!(error.error_code(), "BOOT_DID_NOT_EXECUTE");
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(
            rec.runtime_status, "Paused",
            "the observed paused state must not be overwritten with Running"
        );
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("BOOT_DID_NOT_EXECUTE"));
    }

    /// #1032 review: reboot uses the same liveness gate and bookkeeping as
    /// start — a timeout is `Unhealthy` with the exact stable code.
    #[tokio::test]
    async fn vm_runtime_reboot_timeout_is_unhealthy_with_exact_code() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        *mock.boot_did_not_execute.lock().unwrap() = true;
        let error = rt.reboot_vm("vm-1", Some("op-2")).await.unwrap_err();
        assert!(matches!(error, ChvError::BootDidNotExecute { .. }));
        assert_eq!(error.error_code(), "BOOT_DID_NOT_EXECUTE");
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("BOOT_DID_NOT_EXECUTE"));
    }

    /// #1032 review: a non-2xx/equivalent reboot error is an error and must
    /// never leave the VM marked `Healthy`.
    #[tokio::test]
    async fn vm_runtime_reboot_error_does_not_set_healthy() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        *mock.fail_start.lock().unwrap() = true;
        let error = rt.reboot_vm("vm-1", Some("op-2")).await.unwrap_err();
        assert!(matches!(error, ChvError::Internal { .. }), "{error:?}");
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("INTERNAL_ERROR"));
    }

    /// #1032 review: `resume` is an adapter no-op for an already-running VM.
    /// It must not erase a prior liveness verdict.
    #[tokio::test]
    async fn vm_runtime_resume_preserves_unhealthy_after_timeout() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        *mock.boot_did_not_execute.lock().unwrap() = true;
        rt.start_vm("vm-1", Some("op-2")).await.unwrap_err();
        assert_eq!(rt.get("vm-1").await.unwrap().health_status, "Unhealthy");

        *mock.boot_did_not_execute.lock().unwrap() = false;
        rt.resume_vm("vm-1", Some("op-3")).await.unwrap();
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(
            rec.health_status, "Unhealthy",
            "a resume no-op is not evidence of guest execution"
        );
        assert_eq!(rec.last_error.as_deref(), Some("BOOT_DID_NOT_EXECUTE"));
    }

    #[tokio::test]
    async fn vm_runtime_delete() {
        let (rt, _mock) = test_runtime();
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        rt.create_vm("vm-1", "5", &config, Some("op-1"))
            .await
            .unwrap();
        rt.delete_vm("vm-1", Some("op-4")).await.unwrap();
        assert!(rt.get("vm-1").await.is_none());
    }

    #[tokio::test]
    async fn vm_runtime_record_failure_upserts_failed_state() {
        let (rt, _mock) = test_runtime();
        let config = VmConfig {
            max_vcpus: None,
            max_memory_bytes: None,
            memory_hotplug_method: None,
            balloon: None,
            vm_id: "vm-1".to_string(),
            cpus: 2,
            memory_bytes: 1024,
            topology: None,
            core_scheduling: None,
            kernel_path: PathBuf::from("/dev/null"),
            firmware_path: None,
            disks: vec![],
            nics: vec![],
            api_socket_path: PathBuf::from("/var/lib/chv/agent/vms/vm-1/vm.sock"),
            cloud_init_userdata: None,
            hypervisor_overrides: None,
            vsock: None,
            platform_identity: None,

            boot_mode: None,
            initramfs_path: None,
            cmdline: None,
            boot_identity: None,
        };
        rt.create_vm("vm-1", "5", &config, Some("op-1"))
            .await
            .unwrap();
        rt.record_failure("vm-1", "7", "kernel missing").await;
        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.observed_generation, "7");
        assert_eq!(rec.runtime_status, "Failed");
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("kernel missing"));
        assert_eq!(rec.consecutive_failures, 1);
        assert_eq!(rt.consecutive_failures("vm-1").await, 1);

        rt.record_failure("vm-1", "7", "kernel missing again").await;
        assert_eq!(rt.get("vm-1").await.unwrap().consecutive_failures, 2);
        assert_eq!(rt.consecutive_failures("vm-1").await, 2);
    }

    #[tokio::test]
    async fn vm_runtime_record_failure_does_not_regress_generation() {
        // #876 review: a stale failure completion must not move the runtime
        // generation backwards or surface `Failed` at the newer generation;
        // it still records backoff under the generation telemetry reports.
        let (rt, _mock) = test_runtime();
        rt.record_adopted("vm-gen", "9".to_string(), 2, 1024, "Running")
            .await;
        rt.record_failure("vm-gen", "8", "stale completion").await;
        let rec = rt.get("vm-gen").await.unwrap();
        assert_eq!(rec.observed_generation, "9");
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(rec.last_error, None);
        assert_eq!(rec.consecutive_failures, 1);
        assert_eq!(
            rt.consecutive_failures_for_generation("vm-gen", "9").await,
            1,
            "backoff must be attributed to the current generation"
        );
        assert_eq!(
            rt.consecutive_failures_for_generation("vm-gen", "8").await,
            0
        );
    }

    #[tokio::test]
    async fn vm_runtime_record_failure_does_not_create_phantom() {
        let (rt, _mock) = test_runtime();
        rt.record_failure("vm-phantom", "1", "prepare failed").await;
        assert!(rt.get("vm-phantom").await.is_none());
        assert_eq!(rt.consecutive_failures("vm-phantom").await, 1);
    }

    #[tokio::test]
    async fn vm_runtime_record_adopted_seeds_record_and_never_overwrites() {
        let (rt, _mock) = test_runtime();
        rt.record_adopted("vm-adopted", "9".to_string(), 4, 2048, "Running")
            .await;
        let rec = rt.get("vm-adopted").await.unwrap();
        assert_eq!(rec.observed_generation, "9");
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(rec.health_status, "Unknown");
        assert_eq!(rec.cpus, 4);
        assert_eq!(rec.memory_bytes, 2048);
        assert_eq!(rec.consecutive_failures, 0);

        // A second recovery pass must not clobber live bookkeeping (e.g. a
        // failure recorded between adoption and the recovery call).
        rt.record_failure("vm-adopted", "9", "later failure").await;
        rt.record_adopted("vm-adopted", "9".to_string(), 4, 2048, "Created")
            .await;
        assert_eq!(rt.get("vm-adopted").await.unwrap().runtime_status, "Failed");
    }

    /// #1032 review: resuming a migrated VM out of band changes only the
    /// runtime status. The destination must not promote an adopted `Unknown`
    /// (or preserve-confused) record to `Healthy` without a console
    /// observation, and it must not clear failure bookkeeping.
    #[tokio::test]
    async fn vm_runtime_mark_running_preserves_source_health_and_failures() {
        let (rt, _mock) = test_runtime();
        rt.record_adopted("vm-migrated", "9".to_string(), 2, 1024, "Paused")
            .await;
        rt.mark_running("vm-migrated").await;
        let rec = rt.get("vm-migrated").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(
            rec.health_status, "Unknown",
            "an out-of-band resume is not guest-execution evidence"
        );
        assert_eq!(rec.last_error, None);
        assert_eq!(rec.consecutive_failures, 0);

        // A source record that was already unhealthy keeps that verdict and
        // its failure state.
        rt.record_failure("vm-migrated", "9", "source unhealthy")
            .await;
        rt.mark_running("vm-migrated").await;
        let rec = rt.get("vm-migrated").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(rec.health_status, "Unhealthy");
        assert_eq!(rec.last_error.as_deref(), Some("source unhealthy"));
        assert_eq!(rec.consecutive_failures, 1);
    }

    /// #1032 review: `AlreadyRunning` is idempotent runtime status, not
    /// positive health evidence. An adopted VM starts `Unknown` and must stay
    /// `Unknown` when a re-driven start finds it already running.
    #[tokio::test]
    async fn vm_runtime_already_running_preserves_adopted_unknown_health() {
        let (rt, mock) = test_runtime();
        rt.record_adopted("vm-adopted", "9".to_string(), 2, 1024, "Running")
            .await;
        *mock.start_outcome.lock().unwrap() = BootObservation::AlreadyRunning;

        rt.start_vm("vm-adopted", Some("op-1")).await.unwrap();

        let rec = rt.get("vm-adopted").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(
            rec.health_status, "Unknown",
            "AlreadyRunning must not promote an adopted VM to Healthy"
        );
        assert_eq!(rec.last_error, None);
        assert_eq!(rec.consecutive_failures, 0);
    }

    /// #1032 review: a previously unhealthy VM that already runs keeps its
    /// health verdict, last error, and failure bookkeeping on `AlreadyRunning`.
    #[tokio::test]
    async fn vm_runtime_already_running_preserves_unhealthy_health_and_failures() {
        let (rt, mock) = test_runtime();
        rt.create_vm("vm-1", "5", &test_config("vm-1"), Some("op-1"))
            .await
            .unwrap();
        rt.record_failure("vm-1", "5", "previous start failure")
            .await;
        assert_eq!(rt.get("vm-1").await.unwrap().health_status, "Unhealthy");
        let failures_before = rt.consecutive_failures("vm-1").await;
        assert_eq!(failures_before, 1);

        *mock.start_outcome.lock().unwrap() = BootObservation::AlreadyRunning;
        rt.start_vm("vm-1", Some("op-3")).await.unwrap();

        let rec = rt.get("vm-1").await.unwrap();
        assert_eq!(rec.runtime_status, "Running");
        assert_eq!(
            rec.health_status, "Unhealthy",
            "AlreadyRunning must not clear an Unhealthy verdict"
        );
        assert_eq!(rec.last_error.as_deref(), Some("previous start failure"));
        assert_eq!(rec.consecutive_failures, failures_before);
        assert_eq!(
            rt.consecutive_failures("vm-1").await,
            failures_before,
            "AlreadyRunning must preserve failure bookkeeping"
        );
    }

    #[tokio::test]
    async fn vm_runtime_observe_generation_advances_an_existing_record() {
        let (rt, _mock) = test_runtime();
        rt.record_adopted("vm-gen", "9".to_string(), 2, 1024, "Running")
            .await;
        assert!(rt.observe_generation("vm-gen", "42").await);
        assert_eq!(rt.get("vm-gen").await.unwrap().observed_generation, "42");
        // An unknown VM has nothing to report, so the caller's telemetry
        // stays honest instead of inventing a record.
        assert!(!rt.observe_generation("vm-absent", "42").await);
    }

    #[tokio::test]
    async fn vm_runtime_observe_generation_does_not_regress() {
        // #876 review: concurrent completions can arrive out of order; the
        // legacy telemetry record must keep the newest generation, matching
        // the cache's monotonic write.
        let (rt, _mock) = test_runtime();
        rt.record_adopted("vm-gen", "9".to_string(), 2, 1024, "Running")
            .await;
        assert!(rt.observe_generation("vm-gen", "8").await);
        assert_eq!(
            rt.get("vm-gen").await.unwrap().observed_generation,
            "9",
            "an older completion must not regress the runtime record"
        );
        assert!(rt.observe_generation("vm-gen", "10").await);
        assert_eq!(
            rt.get("vm-gen").await.unwrap().observed_generation,
            "10",
            "a newer generation still advances"
        );
    }

    #[test]
    fn vm_runtime_maps_cloud_hypervisor_states() {
        assert_eq!(
            VmRuntime::runtime_status_from_ch_state("Running"),
            "Running"
        );
        assert_eq!(VmRuntime::runtime_status_from_ch_state("Paused"), "Paused");
        // `--no-shutdown`: a live VMM with a powered-off guest is Stopped.
        assert_eq!(
            VmRuntime::runtime_status_from_ch_state("Shutdown"),
            "Stopped"
        );
        assert_eq!(
            VmRuntime::runtime_status_from_ch_state("Created"),
            "Created"
        );
    }

    #[tokio::test]
    async fn vm_runtime_update_balloon_target_validates_tracks_and_refuses() {
        let (rt, mock) = test_runtime();
        let mut config = test_config("vm-1");
        config.balloon = Some(chv_common::balloon::BalloonConfig::default());
        rt.create_vm("vm-1", "5", &config, Some("op-1"))
            .await
            .unwrap();
        rt.update_vm_balloon_target("vm-1", 512, Some("op-balloon"))
            .await
            .expect("valid target converges");
        assert_eq!(
            rt.get("vm-1").await.unwrap().balloon.unwrap().size_bytes,
            512
        );
        assert_eq!(
            mock.balloon_target_updates.lock().unwrap().as_slice(),
            &[("vm-1".to_string(), 512, Some("op-balloon".to_string()))]
        );

        // Out of bounds fails before adapter dispatch.
        assert!(matches!(
            rt.update_vm_balloon_target("vm-1", 1024, Some("op-bad"))
                .await,
            Err(ChvError::InvalidArgument { ref field, .. }) if field == "balloon.size_bytes"
        ));
        assert_eq!(
            mock.balloon_target_updates.lock().unwrap().len(),
            1,
            "bounds refusal must not reach the adapter"
        );

        // VM without device refuses typed.
        let mut plain = test_config("vm-plain");
        plain.balloon = None;
        rt.create_vm("vm-plain", "5", &plain, Some("op-2"))
            .await
            .unwrap();
        assert!(matches!(
            rt.update_vm_balloon_target("vm-plain", 0, None).await,
            Err(ChvError::Precondition { ref code, .. }) if code == "BALLOON_NOT_CONFIGURED"
        ));
    }
}

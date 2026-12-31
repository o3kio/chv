pub mod adapter;
pub use chv_boot_artifacts as boot_artifacts;
pub mod ch_api;
pub mod core_runtime;
#[cfg(target_os = "linux")]
// Phase C deliberately compiles this observer without production composition.
#[allow(dead_code)]
pub(crate) mod linux_observation;
pub mod live_compute_granularity;
pub mod migration_tls;
pub mod mock;
pub mod process;
pub mod restore_marker;
pub mod vm_boot_identity;
pub mod vsock_relay;

pub use adapter::{CloudHypervisorAdapter, VmConfig};
pub use cellhv_core_executor;
pub use cellhv_core_operations;
pub use ch_api::CloudHypervisorApiClient;
pub use chv_hypervisor_api::HypervisorAdapter;
pub use mock::{MockCloudHypervisorAdapter, MockHostResourceController};
pub use process::{
    probe_vm_runtime_liveness, ProcessCloudHypervisorAdapter, StartupVmAdoption, VmRuntimeLiveness,
};

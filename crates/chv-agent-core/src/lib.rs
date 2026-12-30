#![allow(clippy::result_large_err)]
pub mod agent_server;
pub mod cache;
pub mod config;
pub mod connectivity;
pub mod console_server;
mod console_service;
pub mod control_plane;
pub mod controlplane_identity;
pub mod core_migration_fence_oracle;
pub mod cpu_topology;
pub mod daemon_clients;
pub use cellhv_core_types as domain;
pub mod enrollment;
pub mod health;
pub mod inventory;
pub mod lease_fence_oracle;
pub mod legacy_copy_replay;
pub mod legacy_core_adapter;
pub mod lifecycle_locks;
pub mod metrics_server;
pub mod migration;
pub mod migration_registry;
pub mod migration_tls;
pub mod migration_tls_material;
pub mod network_replay;
pub mod network_usage;
pub mod nfs_advertisement;
pub mod nfs_mount;
pub mod projection;
pub mod reconcile;
pub mod resources;
pub mod spec;
pub mod startup_retirement;
pub mod state_machine;
pub mod stord_backend;
pub mod supervisor;
pub mod telemetry;
pub mod tls;
pub mod vm_runtime;
pub mod volume_lease_client;
pub mod volume_lease_renewal;
pub mod volume_unwind;

pub use agent_server::{AgentAuth, AgentServer};
pub use cache::NodeCache;
pub use config::AgentConfig;
pub use connectivity::{ConnectivityMetrics, ConnectivityState, ConnectivityTracker};
pub use console_server::ConsoleServer;
pub use control_plane::ControlPlaneClient;
pub use core_migration_fence_oracle::CoreMigrationFenceOracle;
pub use daemon_clients::{NwdClient, StordClient};
pub use enrollment::{BootstrapResponse, EnrollmentClient};
pub use health::{check_host_resources, HealthAggregator, ResourcePressure};
pub use inventory::InventoryReporter;
pub use lease_fence_oracle::CacheLeaseFenceOracle;
pub use lifecycle_locks::VmLifecycleLocks;
pub use metrics_server::{metrics_router, MetricsState};
pub use nfs_advertisement::{
    nfs_inventory_report, probe_for_inventory, to_proto_facts, NfsInventoryReport,
};
pub use nfs_mount::{probe_nfs_mount, NfsMountConfig, NfsMountError, NfsMountFacts, NfsProber};
pub use reconcile::Reconciler;
pub use resources::{AgentResourceController, NodeCacheAttachmentSource};
pub use spec::{DiskSpec, NicSpec, VmSpec};
pub use state_machine::{NodeState, StateMachine};
pub use supervisor::DaemonSupervisor;
pub use telemetry::TelemetryReporter;
pub use tls::{control_plane_server_name, ensure_distinct_ca, first_certificate_der_from_pem};
pub use vm_runtime::{VmRecord, VmRuntime};
pub use volume_lease_client::{
    is_definitive_lease_loss, ControlPlaneVolumeLease, LeaseWitnessReleaser, StordLeaseWitness,
    VolumeLeaseAuthority, VolumeLeaseManager, REASON_VM_DELETE, REASON_VM_STOP,
    REASON_VOLUME_DELETE,
};
pub use volume_lease_renewal::{
    spawn_volume_lease_renewal, AdapterLeasePauser, LeasePauseOutcome, LeaseVmPauser,
    LegacyLeaseVmPauser, RenewalTickReport, VolumeLeaseRenewer, LEASE_RENEW_INTERVAL, LEASE_TTL_MS,
    NFS_LEASE_SELF_PAUSED_MARKER, NFS_WRITE_UNFENCED_MARKER,
};

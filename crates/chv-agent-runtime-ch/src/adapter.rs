//! Hypervisor adapter types and trait.
//!
//! The canonical definitions live in [`chv_hypervisor_api`]. This module
//! re-exports them and provides the legacy `CloudHypervisorAdapter` alias
//! so that existing downstream code continues to compile without changes.

pub use chv_hypervisor_api::{
    AddDiskParams, AddNetParams, AddedDiskObservation, AddedNetObservation, BootObservation,
    ComputeUpdateOutcome, HypervisorAdapter as CloudHypervisorAdapter, LiveComputeProgressSink,
    LiveComputeUpdateOutcome, LiveVmNetworkAttachMutation, LiveVmNetworkAttachMutationError,
    SnapshotResumeGate, SnapshotVmFailure, StoppedVmNetworkMutation, StoppedVmNetworkMutationError,
    VmConfig, VmCounters, VmDiskConfig, VmInfo, VmNicConfig, VmVsockConfig,
};

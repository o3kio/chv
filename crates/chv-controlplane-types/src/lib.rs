#![deny(unsafe_code)]

pub mod architecture;
pub mod cluster;
pub mod constants;
pub mod domain;
pub mod fragment;
pub mod state;

pub use cluster::{
    derive_node_health, node_is_schedulable, HEALTH_HEALTHY, HEALTH_SUSPECT, HEALTH_UNKNOWN,
    HEALTH_UNREACHABLE, INVENTORY_STALE_AFTER_SECONDS,
};
pub use domain::{
    ActorId, DesiredState, EventRecord, EventSeverity, EventType, Generation, IdentifierError,
    NodeId, NodeState, ObservedState, OperationId, OperationRecord, OperationStatus, ResourceId,
    ResourceKind, ResourceRef,
};
pub use fragment::{NetworkExposureSpec, NetworkSpec, NodeSpec, VmSpec, VolumeSpec};

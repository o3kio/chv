//! Architecture Designer repositories.
//!
//! One repository struct per table, mirroring the layout in
//! `cmd/chv-controlplane/migrations/0046..0050_*.sql`. Repos that back
//! validate/plan/apply (the read-only-from-Phase-0 surfaces) are stubs
//! returning [`StoreError::NotImplemented`] until later phases land.

mod apply_run;
mod drift;
mod netbox_config;
mod netbox_run;
mod plan;
mod snapshot;
mod topology;
mod version;

#[cfg(test)]
mod netbox_tests;
#[cfg(test)]
mod tests;

pub use apply_run::{ApplyRunCreateInput, ApplyRunRepository, ApplyRunUpdateInput};
pub use drift::{DriftReportCreateInput, DriftReportRepository};
pub use netbox_config::{NetboxProjectionConfigRepository, NetboxProjectionConfigUpsertInput};
pub use netbox_run::{
    is_active_run_conflict, NetboxProjectionRunCreateInput, NetboxProjectionRunRepository,
    ACTIVE_RUN_CONFLICT_MARKER, MAX_ATTEMPTS,
};
pub use plan::{PlanCreateInput, PlanRepository, PlanStatusUpdateInput};
pub use snapshot::{InventorySnapshotCreateInput, InventorySnapshotRepository};
pub use topology::{
    TopologyCreateInput, TopologyListFilter, TopologyRepository, TopologyUpdateInput,
};
pub use version::{VersionCreateInput, VersionRepository};

use crate::StoreError;
use time::OffsetDateTime;

/// Parses the `text` timestamp columns produced by
/// `strftime('%Y-%m-%dT%H:%M:%SZ', ...)` back into an instant.
fn parse_ts(value: &str, column: &'static str) -> Result<OffsetDateTime, StoreError> {
    chv_common::datetime::parse_rfc3339(value).map_err(|err| StoreError::InvalidConfiguration {
        reason: format!("invalid timestamp in column {column}: {err} (value={value:?})"),
    })
}

fn parse_ts_opt(
    value: Option<&str>,
    column: &'static str,
) -> Result<Option<OffsetDateTime>, StoreError> {
    match value {
        None => Ok(None),
        Some(v) => parse_ts(v, column).map(Some),
    }
}

/// Formats a timestamp into the SQLite RFC3339-Z form used throughout the
/// schema. The companion of [`parse_ts`].
///
/// Subsecond precision is truncated here to keep every store-written row in
/// the same second-granularity shape as the legacy `strftime` columns, so
/// lexicographic ordering stays chronological across old and new rows.
fn format_ts(value: OffsetDateTime) -> String {
    chv_common::datetime::format_rfc3339_seconds(value)
}

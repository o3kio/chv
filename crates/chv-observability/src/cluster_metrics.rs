//! cluster-1.0 canonical metric dictionary (E06).
//!
//! Every cluster capability declares its metric names, kinds, label keys, and
//! histogram buckets here exactly once. Feature epics emit these series; this
//! module only describes them, so declaring a metric creates no series.
//!
//! Why a table instead of ad-hoc constants: the alert/emitter drift gate
//! (`scripts/check_metric_labels.py`) and the alert rules in
//! `monitoring/rules/` must agree with the emitters. A typed, golden-tested
//! table catches a misspelled name, a renamed label, or a histogram whose
//! buckets were never registered in the recorder — the failures that make an
//! alert dead-on-arrival.
//!
//! Sources (all normative, verbatim):
//! - `docs/specs/contracts/chv-cluster-api-v1.md` §9
//! - `docs/specs/contracts/chv-live-migration-v1.md` §9
//! - `docs/specs/contracts/chv-cluster-storage-profile-v1.md` §9
//! - `docs/specs/contracts/chv-network-model-v1.md` §9
//! - `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` §9
//! - `docs/specs/contracts/chv-backup-restore-v1.md` §9
//! - `docs/specs/contracts/chv-ha-policy-v1.md` §9
//!
//! D-CL12 (`docs/plans/2026-12-08-cluster-canonical-decisions.md`) fixes the
//! five migration/lease/quorum names below canonical. A differently spelled
//! variant is a defect, not a second series. The legacy pre-copy
//! `chv_migration_duration_seconds` (`vm_id`, `outcome`) is intentionally not
//! listed: it is not part of the cluster dictionary.

use std::fmt;

/// Prometheus metric type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    Counter,
    Gauge,
    Histogram,
}

impl MetricKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
        }
    }
}

/// One declared metric: name, kind, label keys, and (histograms only) buckets.
#[derive(Debug, Clone, Copy)]
pub struct MetricSpec {
    pub name: &'static str,
    pub kind: MetricKind,
    /// Label keys, in documentation order. The empty slice means no labels.
    pub labels: &'static [&'static str],
    /// Histogram buckets in ascending order; empty for counters and gauges.
    pub buckets: &'static [f64],
}

/// Duration buckets for cluster control-plane operations (seconds).
const DURATION_SECONDS_BUCKETS: &[f64] = &[1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0];

/// Migration blackout buckets (seconds). D-CL8's SLO gate is 5 s, so the
/// boundary sits on 5 s with room on both sides for the p99 query.
const BLACKOUT_SECONDS_BUCKETS: &[f64] = &[0.1, 0.25, 0.5, 1.0, 2.0, 3.0, 5.0, 10.0, 30.0, 60.0];

/// Backup/restore job buckets (seconds).
const BACKUP_SECONDS_BUCKETS: &[f64] = &[10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 7200.0];

/// Backup pause-window buckets (seconds). The window is a VM pause, so the
/// lower boundaries are sub-minute.
const PAUSE_WINDOW_BUCKETS: &[f64] = &[0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 300.0];

/// Fence operation buckets (seconds).
const FENCE_SECONDS_BUCKETS: &[f64] = &[1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0];

/// Restart-after-fence latency buckets (seconds, measured against RTO).
const RESTART_LATENCY_BUCKETS: &[f64] = &[5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0];

const NO_LABELS: &[&str] = &[];
const NO_BUCKETS: &[f64] = &[];

/// The canonical cluster-1.0 metric dictionary, sorted by family.
pub const CLUSTER_METRICS: &[MetricSpec] = &[
    // --- cluster / node / placement (chv-cluster-api-v1 §9) ----------------
    MetricSpec {
        name: crate::CHV_CLUSTER_NODES,
        kind: MetricKind::Gauge,
        labels: &["state", "health"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_SCHEDULABLE_NODES,
        kind: MetricKind::Gauge,
        labels: NO_LABELS,
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
        kind: MetricKind::Gauge,
        labels: &["node_id"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_NODE_PRESENT,
        kind: MetricKind::Gauge,
        labels: &["node_id"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_PLACEMENT_DECISIONS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["policy", "result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_PLACEMENT_REFUSALS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["code"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_DRAIN_DURATION_SECONDS,
        kind: MetricKind::Histogram,
        labels: &["result"],
        buckets: DURATION_SECONDS_BUCKETS,
    },
    // E06 operational collector health, not a contract capability series. It
    // lives in the dictionary so a rule that alerts on it passes the same
    // label/name drift gate as every capability metric.
    MetricSpec {
        name: crate::CHV_CLUSTER_METRICS_COLLECTION_SUCCESS,
        kind: MetricKind::Gauge,
        labels: NO_LABELS,
        buckets: NO_BUCKETS,
    },
    // --- live migration, lease, quorum (D-CL12) ----------------------------
    MetricSpec {
        name: crate::CHV_MIGRATION_TOTAL,
        kind: MetricKind::Counter,
        labels: &["mode", "result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_MIGRATION_PREFLIGHT_REFUSAL_TOTAL,
        kind: MetricKind::Counter,
        labels: &["code"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_MIGRATION_BLACKOUT_SECONDS,
        kind: MetricKind::Histogram,
        labels: &["mode"],
        buckets: BLACKOUT_SECONDS_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_LEASE_RENEWAL_FAILURES_TOTAL,
        kind: MetricKind::Counter,
        labels: &["class"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_CLUSTER_QUORUM_STATE,
        kind: MetricKind::Gauge,
        labels: &["state"],
        buckets: NO_BUCKETS,
    },
    // --- shared-storage leases (chv-cluster-storage-profile-v1 §9) ---------
    MetricSpec {
        name: crate::CHV_NFS_EXPORT_HEALTH,
        kind: MetricKind::Gauge,
        labels: &["export_ref", "status"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NFS_EXPORT_FREE_BYTES,
        kind: MetricKind::Gauge,
        labels: &["export_ref"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NFS_LEASE_HELD,
        kind: MetricKind::Gauge,
        labels: &["export_ref"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NFS_LEASE_CONFLICTS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["code"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NFS_LEASE_TAKEOVERS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NFS_IO_ERRORS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["export_ref", "op"],
        buckets: NO_BUCKETS,
    },
    // --- cluster network (chv-network-model-v1 §9) -------------------------
    MetricSpec {
        name: crate::CHV_NETWORK_HEALTH,
        kind: MetricKind::Gauge,
        labels: &["network_id", "status"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NETWORK_VLAN_REALIZED,
        kind: MetricKind::Gauge,
        labels: &["node_id", "network_id"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NETWORK_APPLY_TOTAL,
        kind: MetricKind::Counter,
        labels: &["result", "code"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NETWORK_MTU_MISMATCH_TOTAL,
        kind: MetricKind::Counter,
        labels: &["network_id"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_NETWORK_TAP_PRECREATE_FAILURES_TOTAL,
        kind: MetricKind::Counter,
        labels: &["node_id"],
        buckets: NO_BUCKETS,
    },
    // --- rolling upgrade / compatibility (matrix v1 §9) --------------------
    MetricSpec {
        name: crate::CHV_COMPAT_NODES_TOTAL,
        kind: MetricKind::Gauge,
        labels: &["status"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_COMPAT_REFUSALS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["code"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_COMPAT_HANDSHAKE_AGE_SECONDS,
        kind: MetricKind::Gauge,
        labels: &["node_id"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_COMPAT_FEATURE_ENABLED,
        kind: MetricKind::Gauge,
        labels: &["node_id", "token"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_UPGRADE_NODES_TOTAL,
        kind: MetricKind::Gauge,
        labels: &["phase"],
        buckets: NO_BUCKETS,
    },
    // --- backup and restore (backup-restore-v1 §9) -------------------------
    MetricSpec {
        name: crate::CHV_BACKUP_RUNS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_BACKUP_DURATION_SECONDS,
        kind: MetricKind::Histogram,
        labels: &["target_kind"],
        buckets: BACKUP_SECONDS_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_BACKUP_BYTES_TOTAL,
        kind: MetricKind::Counter,
        labels: &["target_kind"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_BACKUP_PAUSE_WINDOW_SECONDS,
        kind: MetricKind::Histogram,
        labels: NO_LABELS,
        buckets: PAUSE_WINDOW_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_BACKUP_LAST_SUCCESS_AGE_SECONDS,
        kind: MetricKind::Gauge,
        labels: &["job_id"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_RESTORE_DURATION_SECONDS,
        kind: MetricKind::Histogram,
        labels: &["result"],
        buckets: BACKUP_SECONDS_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_RESTORE_VALIDATION_TOTAL,
        kind: MetricKind::Counter,
        labels: &["result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_BACKUP_RPO_VIOLATIONS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["job_id"],
        buckets: NO_BUCKETS,
    },
    // --- HA-lite (ha-policy-v1 §9) -----------------------------------------
    MetricSpec {
        name: crate::CHV_HA_VMS_TOTAL,
        kind: MetricKind::Gauge,
        labels: &["state"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_HA_FENCE_TOTAL,
        kind: MetricKind::Counter,
        labels: &["provider", "result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_HA_FENCE_DURATION_SECONDS,
        kind: MetricKind::Histogram,
        labels: &["provider"],
        buckets: FENCE_SECONDS_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_HA_RESTARTS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["result"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_HA_RESTART_LATENCY_SECONDS,
        kind: MetricKind::Histogram,
        labels: &["result"],
        buckets: RESTART_LATENCY_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_HA_LEASE_CONFLICTS_TOTAL,
        kind: MetricKind::Counter,
        labels: &["code"],
        buckets: NO_BUCKETS,
    },
    MetricSpec {
        name: crate::CHV_HA_OVERRIDES_TOTAL,
        kind: MetricKind::Counter,
        labels: &["action"],
        buckets: NO_BUCKETS,
    },
];

/// Look up a declared metric by name.
pub fn metric_spec(name: &str) -> Option<&'static MetricSpec> {
    CLUSTER_METRICS.iter().find(|spec| spec.name == name)
}

/// A caller passed a label set that does not match the dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricLabelError {
    pub metric: String,
    pub missing: Vec<&'static str>,
    pub unexpected: Vec<String>,
}

impl fmt::Display for MetricLabelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "metric {} label mismatch (missing: {:?}, unexpected: {:?})",
            self.metric, self.missing, self.unexpected
        )
    }
}

impl std::error::Error for MetricLabelError {}

/// Validate the label keys an emitter (or a rule) uses against the dictionary.
///
/// Order does not matter: Prometheus labels are unordered key/value pairs.
/// An undeclared metric is a refusal, not a pass — a series outside the
/// dictionary cannot be alerted on by a contract-derived rule.
pub fn validate_labels(metric: &str, labels: &[&str]) -> Result<(), MetricLabelError> {
    let Some(spec) = metric_spec(metric) else {
        return Err(MetricLabelError {
            metric: metric.to_string(),
            missing: vec![],
            unexpected: labels.iter().map(|s| s.to_string()).collect(),
        });
    };
    let mut missing: Vec<&'static str> = spec
        .labels
        .iter()
        .copied()
        .filter(|declared| !labels.contains(declared))
        .collect();
    let mut unexpected: Vec<String> = labels
        .iter()
        .filter(|used| !spec.labels.contains(used))
        .map(|used| used.to_string())
        .collect();
    missing.sort_unstable();
    unexpected.sort_unstable();
    if missing.is_empty() && unexpected.is_empty() {
        Ok(())
    } else {
        Err(MetricLabelError {
            metric: spec.name.to_string(),
            missing,
            unexpected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn spec(name: &str) -> &'static MetricSpec {
        metric_spec(name).unwrap_or_else(|| panic!("metric {name} is not declared"))
    }

    /// D-CL12 is normative: names, kinds, and labels must be exact.
    #[test]
    fn d_cl12_canonical_five_are_verbatim() {
        let expected = [
            (
                "chv_migration_total",
                MetricKind::Counter,
                &["mode", "result"][..],
            ),
            (
                "chv_migration_preflight_refusal_total",
                MetricKind::Counter,
                &["code"][..],
            ),
            (
                "chv_migration_blackout_seconds",
                MetricKind::Histogram,
                &["mode"][..],
            ),
            (
                "chv_lease_renewal_failures_total",
                MetricKind::Counter,
                &["class"][..],
            ),
            (
                "chv_cluster_quorum_state",
                MetricKind::Gauge,
                &["state"][..],
            ),
        ];
        for (name, kind, labels) in expected {
            let spec = spec(name);
            assert_eq!(spec.kind, kind, "{name} kind");
            assert_eq!(spec.labels, labels, "{name} labels");
        }
    }

    #[test]
    fn every_declared_name_is_unique_and_prefixed() {
        let mut seen = BTreeSet::new();
        for spec in CLUSTER_METRICS {
            assert!(
                spec.name.starts_with("chv_"),
                "{} must keep the chv_ metric prefix",
                spec.name
            );
            assert!(seen.insert(spec.name), "duplicate metric {}", spec.name);
        }
    }

    #[test]
    fn label_keys_are_unique_and_non_empty() {
        for spec in CLUSTER_METRICS {
            let mut seen = BTreeSet::new();
            for label in spec.labels {
                assert!(!label.is_empty(), "{} has an empty label", spec.name);
                assert!(
                    seen.insert(*label),
                    "{} declares label {label} twice",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn only_histograms_carry_buckets_and_they_ascend() {
        for spec in CLUSTER_METRICS {
            if spec.kind == MetricKind::Histogram {
                assert!(
                    !spec.buckets.is_empty(),
                    "histogram {} has no registered buckets",
                    spec.name
                );
                assert!(
                    spec.buckets.windows(2).all(|w| w[0] < w[1]),
                    "histogram {} buckets must strictly ascend",
                    spec.name
                );
                assert!(
                    spec.buckets.iter().all(|b| b.is_finite() && *b > 0.0),
                    "histogram {} buckets must be positive and finite",
                    spec.name
                );
            } else {
                assert!(
                    spec.buckets.is_empty(),
                    "{} is not a histogram but declares buckets",
                    spec.name
                );
            }
        }
    }

    /// The blackout SLO gate is 5 s (D-CL8); the bucket boundary must exist so
    /// a `histogram_quantile`/`_bucket` query can express it.
    #[test]
    fn blackout_buckets_include_the_slo_boundary() {
        assert!(spec("chv_migration_blackout_seconds")
            .buckets
            .contains(&5.0));
    }

    /// Every contract family is present; a dropped row silently removes a
    /// metric the later epics are told to emit.
    #[test]
    fn all_contract_families_are_covered() {
        for (family, expected) in [
            // Six contract families, the collector-health gauge, the presence
            // tombstone, and the D-CL12 quorum state.
            ("chv_cluster_", 9),
            ("chv_migration_", 3),
            ("chv_nfs_", 6),
            ("chv_network_", 5),
            ("chv_compat_", 4),
            ("chv_upgrade_", 1),
            ("chv_backup_", 6),
            ("chv_restore_", 2),
            ("chv_ha_", 7),
        ] {
            let count = CLUSTER_METRICS
                .iter()
                .filter(|s| s.name.starts_with(family))
                .count();
            assert_eq!(count, expected, "{family} family metric count");
        }
        // D-CL12 adds the lease/quorum names outside those prefixes.
        assert!(metric_spec("chv_lease_renewal_failures_total").is_some());
        assert!(metric_spec("chv_cluster_quorum_state").is_some());
    }

    #[test]
    fn validate_labels_accepts_exact_set_in_any_order() {
        assert!(validate_labels("chv_migration_total", &["result", "mode"]).is_ok());
        assert!(validate_labels("chv_cluster_schedulable_nodes", &[]).is_ok());
    }

    #[test]
    fn validate_labels_rejects_missing_unexpected_and_unknown() {
        let err = validate_labels("chv_migration_total", &["mode"]).unwrap_err();
        assert_eq!(err.missing, vec!["result"]);

        let err = validate_labels("chv_migration_total", &["mode", "result", "vm_id"]).unwrap_err();
        assert_eq!(err.unexpected, vec!["vm_id"]);

        let err = validate_labels("chv_not_declared", &["mode"]).unwrap_err();
        assert_eq!(err.unexpected, vec!["mode"]);
    }
}

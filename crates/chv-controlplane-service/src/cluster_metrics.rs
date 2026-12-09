//! cluster-1.0 E06: emit the node/cluster metrics baseline.
//!
//! These series are the ones a single control plane can honestly observe today:
//! node lifecycle state, derived node health, the count of schedulable nodes,
//! and the age of each node's last evidence. Storage, network, migration, and
//! HA families are declared in [`chv_observability::cluster_metrics`] but have
//! no observer until E07/E03/E09/E12 — a fabricated zero would be worse than an
//! absent series (E06 design).
//!
//! Freshness is measured from `node_observed_state.last_seen_at`, the
//! control-plane receipt time written by SQLite `now`. `observed_at` is the
//! agent's own clock and is never used as evidence age
//! (cluster-control-plane-spec §9.5); an agent with a wrong clock must not be
//! able to make itself look fresh or stale.
//!
//! The queries read the same `nodes` + `node_observed_state` +
//! `node_desired_state` rows the orchestrator uses for convergence and
//! placement, so a scrape can never disagree with what the scheduler sees by
//! more than one tick.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use chv_observability::{
    CHV_CLUSTER_METRICS_COLLECTION_SUCCESS, CHV_CLUSTER_NODES,
    CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS, CHV_CLUSTER_NODE_PRESENT, CHV_CLUSTER_QUORUM_STATE,
    CHV_CLUSTER_SCHEDULABLE_NODES,
};
use sqlx::SqlitePool;
use tracing::warn;

/// Inventory evidence older than this is not schedulable and renders `unknown`
/// in the health surface (cluster-control-plane-spec §8.4:
/// `inventory.stale_after = 45 s`). The value lives in
/// `chv-controlplane-types` so placement and observability cannot drift.
pub use chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS as NODE_EVIDENCE_STALE_AFTER_SECONDS;

/// Sentinel state for a node with no observation. It is not a lifecycle state
/// ([`chv_controlplane_types::NodeState`] has no `Unknown`), but it is a real
/// `chv_cluster_nodes` sample and must be zero-filled like the rest.
const UNKNOWN_STATE: &str = "Unknown";

/// Derived health vocabulary from cluster-control-plane-spec §6.1/§8.1.
/// Agent-reported severity is collapsed into these four values; the health
/// endpoint keeps the severity breakdown separately.
const HEALTH_STATES: &[&str] = &["healthy", "suspect", "unreachable", "unknown"];

/// Lifecycle states that can carry a node sample, plus the no-observation
/// sentinel. Derived from [`chv_controlplane_types::NodeState::ALL`] so the
/// metric vocabulary cannot drift from the domain enum; a labeled gauge leaves
/// a stale series behind when its last sample disappears, so every expected
/// combination is written each tick.
fn matrix_states() -> impl Iterator<Item = &'static str> {
    chv_controlplane_types::NodeState::ALL
        .iter()
        .map(|state| state.as_str())
        .chain(std::iter::once(UNKNOWN_STATE))
}

/// One node's row, already interpreted against the freshness bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSample {
    pub node_id: String,
    /// Observed lifecycle state, or `Unknown` when the node never reported.
    pub state: String,
    /// Desired lifecycle state; a `Draining`/`Maintenance` intent blocks
    /// placement before the agent acks it.
    pub desired_state: String,
    /// Derived cluster health (`healthy`/`suspect`/`unreachable`/`unknown`).
    pub health: &'static str,
    /// Heartbeat evidence age from the CP receipt timestamp; `None` when
    /// unknown.
    pub age_seconds: Option<i64>,
    /// Inventory age from the CP receipt timestamp; `None` when the node never
    /// reported inventory.
    pub inventory_age_seconds: Option<i64>,
    pub scheduling_paused: bool,
}

/// Collapse an agent health value into the derived health vocabulary.
///
/// See [`chv_controlplane_types::cluster::derive_node_health`]; this wrapper
/// keeps the E06 name and documents the two age inputs.
pub fn derive_health(
    has_observation: bool,
    state: &str,
    health_status: Option<&str>,
    age_seconds: Option<i64>,
    inventory_age_seconds: Option<i64>,
) -> &'static str {
    chv_controlplane_types::cluster::derive_node_health(
        has_observation,
        state,
        health_status,
        age_seconds,
        inventory_age_seconds,
    )
}

/// A node is schedulable when it is `TenantReady`, not scheduling-paused, has
/// fresh heartbeat and inventory evidence, and derives `healthy`.
///
/// This is the same predicate placement enforces
/// (`chv-controlplane-types::cluster::node_is_schedulable`): capacity,
/// affinity, and storage-class filtering belong to E05 and are not guessed
/// here.
pub fn is_schedulable(sample: &NodeSample) -> bool {
    chv_controlplane_types::cluster::node_is_schedulable(
        &sample.state,
        Some(&sample.desired_state),
        sample.health,
        sample.age_seconds,
        sample.inventory_age_seconds,
        sample.scheduling_paused,
    )
}

/// Load every node with its observed state, derived health, and CP-receipt
/// ages for heartbeat and inventory evidence.
pub async fn load_node_samples(pool: &SqlitePool) -> Result<Vec<NodeSample>, sqlx::Error> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
            i64,
            i64,
        ),
    >(
        r#"
        SELECT
            n.node_id,
            COALESCE(NULLIF(nos.observed_state, ''), 'Unknown') AS state,
            COALESCE(NULLIF(nds.desired_state, ''), 'TenantReady') AS desired_state,
            nos.health_status,
            CASE
                WHEN nos.last_seen_at IS NULL OR nos.last_seen_at = '' THEN NULL
                ELSE MAX(0, CAST(strftime('%s','now') AS INTEGER)
                            - CAST(strftime('%s', nos.last_seen_at) AS INTEGER))
            END AS age_seconds,
            CASE
                WHEN ni.last_reported_at IS NULL OR ni.last_reported_at = '' THEN NULL
                ELSE MAX(0, CAST(strftime('%s','now') AS INTEGER)
                            - CAST(strftime('%s', ni.last_reported_at) AS INTEGER))
            END AS inventory_age_seconds,
            COALESCE(nds.scheduling_paused, 0) AS scheduling_paused,
            CASE WHEN nos.node_id IS NULL THEN 0 ELSE 1 END AS has_observation
        FROM nodes n
        LEFT JOIN node_observed_state nos ON nos.node_id = n.node_id
        LEFT JOIN node_desired_state nds ON nds.node_id = n.node_id
        LEFT JOIN node_inventory ni ON ni.node_id = n.node_id
        WHERE n.removed_at IS NULL
        "#,
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(
                node_id,
                state,
                desired_state,
                health_status,
                age_seconds,
                inventory_age_seconds,
                scheduling_paused,
                has_observation,
            )| {
                let has_observation = has_observation != 0;
                let health = derive_health(
                    has_observation,
                    &state,
                    health_status.as_deref(),
                    age_seconds,
                    inventory_age_seconds,
                );
                NodeSample {
                    node_id,
                    state,
                    desired_state,
                    health,
                    age_seconds,
                    inventory_age_seconds,
                    scheduling_paused: scheduling_paused != 0,
                }
            },
        )
        .collect())
}

/// Full `(state, health)` matrix with zeros, plus any observed state outside
/// the known lifecycle vocabulary (a newer agent must not disappear from the
/// scrape).
pub fn state_health_matrix(samples: &[NodeSample]) -> BTreeMap<(String, String), f64> {
    let mut matrix: BTreeMap<(String, String), f64> = matrix_states()
        .flat_map(|state| {
            HEALTH_STATES
                .iter()
                .map(move |health| (state.to_string(), (*health).to_string()))
        })
        .map(|pair| (pair, 0.0))
        .collect();
    for sample in samples {
        *matrix
            .entry((sample.state.clone(), sample.health.to_string()))
            .or_insert(0.0) += 1.0;
    }
    matrix
}

/// Cross-tick memory needed to retire label sets that disappeared.
///
/// The Prometheus recorder has no delete API: once a labeled gauge is sampled,
/// it renders forever. Writing zero for a departed pair is the only correct
/// in-process retirement. The tracker is process-local and held by the
/// orchestrator, so tests can create independent instances.
#[derive(Debug, Default)]
pub struct ClusterMetricTracker {
    node_pairs: Mutex<BTreeSet<(String, String)>>,
    node_ids: Mutex<BTreeSet<String>>,
}

/// Record one snapshot of samples. Synchronous so a test can run it under a
/// local recorder; the async [`emit_cluster_metrics`] loads the snapshot first.
pub fn emit_snapshot(samples: &[NodeSample], tracker: &ClusterMetricTracker) {
    let matrix = state_health_matrix(samples);
    let current_pairs: BTreeSet<(String, String)> = matrix.keys().cloned().collect();
    {
        let mut previous = tracker
            .node_pairs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (state, health) in previous.difference(&current_pairs) {
            metrics::gauge!(
                CHV_CLUSTER_NODES,
                "state" => state.clone(),
                "health" => health.clone()
            )
            .set(0.0);
        }
        for ((state, health), count) in &matrix {
            metrics::gauge!(
                CHV_CLUSTER_NODES,
                "state" => state.clone(),
                "health" => health.clone()
            )
            .set(*count);
        }
        *previous = current_pairs;
    }

    let current_ids: BTreeSet<String> = samples
        .iter()
        .map(|sample| sample.node_id.clone())
        .collect();
    {
        let mut previous = tracker
            .node_ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A node removed from the store retires its presence series. The
        // Prometheus recorder has no delete API, so `present=0` is the
        // explicit tombstone; the stale alert requires `present == 1`, so a
        // departed node neither stays "fresh at age 0" nor keeps alerting.
        for node_id in previous.difference(&current_ids) {
            metrics::gauge!(
                CHV_CLUSTER_NODE_PRESENT,
                "node_id" => node_id.clone()
            )
            .set(0.0);
            metrics::gauge!(
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                "node_id" => node_id.clone()
            )
            .set(0.0);
        }
        for sample in samples {
            metrics::gauge!(
                CHV_CLUSTER_NODE_PRESENT,
                "node_id" => sample.node_id.clone()
            )
            .set(1.0);
            // An existing observation with an unreadable/missing receipt must
            // fail closed: report at least the stale bound, never a fresh
            // value that would clear the alert.
            let age = sample
                .age_seconds
                .map(|age| age as f64)
                .unwrap_or(NODE_EVIDENCE_STALE_AFTER_SECONDS as f64 + 1.0);
            metrics::gauge!(
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                "node_id" => sample.node_id.clone()
            )
            .set(age);
        }
        *previous = current_ids;
    }

    let schedulable = samples
        .iter()
        .filter(|sample| is_schedulable(sample))
        .count();
    metrics::gauge!(CHV_CLUSTER_SCHEDULABLE_NODES).set(schedulable as f64);
}

/// Emit this tick's cluster metrics. A query failure is logged, marks the
/// collection gauge unhealthy, and never fails a reconcile tick.
pub async fn emit_cluster_metrics(pool: &SqlitePool, tracker: &ClusterMetricTracker) {
    match load_node_samples(pool).await {
        Ok(samples) => {
            metrics::gauge!(CHV_CLUSTER_METRICS_COLLECTION_SUCCESS).set(1.0);
            emit_snapshot(&samples, tracker);
        }
        Err(error) => {
            warn!(%error, "cluster metrics: node sample query failed");
            metrics::gauge!(CHV_CLUSTER_METRICS_COLLECTION_SUCCESS).set(0.0);
        }
    }

    // Single active control plane (ADR-011): there is no voter set, so quorum
    // is honestly NotApplicable. E12 replaces this sample when a voter set
    // exists; the series name and `state` label are fixed by D-CL12.
    metrics::gauge!(CHV_CLUSTER_QUORUM_STATE, "state" => "not_applicable").set(1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics_exporter_prometheus::PrometheusBuilder;

    fn sample_with_inventory(
        node_id: &str,
        state: &str,
        health: &'static str,
        age_seconds: Option<i64>,
        inventory_age_seconds: Option<i64>,
        scheduling_paused: bool,
    ) -> NodeSample {
        NodeSample {
            node_id: node_id.to_string(),
            state: state.to_string(),
            desired_state: "TenantReady".to_string(),
            health,
            age_seconds,
            inventory_age_seconds,
            scheduling_paused,
        }
    }

    fn sample(
        node_id: &str,
        state: &str,
        health: &'static str,
        age_seconds: Option<i64>,
        scheduling_paused: bool,
    ) -> NodeSample {
        sample_with_inventory(
            node_id,
            state,
            health,
            age_seconds,
            Some(0),
            scheduling_paused,
        )
    }

    #[test]
    fn matrix_zero_fills_every_known_combination() {
        let matrix =
            state_health_matrix(&[sample("n-1", "TenantReady", "healthy", Some(0), false)]);
        assert_eq!(
            matrix.len(),
            matrix_states().count() * HEALTH_STATES.len(),
            "one sample per lifecycle state (plus Unknown) x derived health value"
        );
        assert_eq!(
            matrix
                .get(&("TenantReady".to_string(), "healthy".to_string()))
                .copied(),
            Some(1.0)
        );
        assert!(matrix
            .iter()
            .filter(|((state, health), _)| { !(state == "TenantReady" && health == "healthy") })
            .all(|(_, count)| *count == 0.0));
    }

    #[test]
    fn matrix_keeps_an_observed_state_outside_the_enum() {
        let matrix = state_health_matrix(&[sample("n-1", "FutureState", "unknown", None, false)]);
        assert_eq!(
            matrix
                .get(&("FutureState".to_string(), "unknown".to_string()))
                .copied(),
            Some(1.0)
        );
        assert_eq!(
            matrix.len(),
            matrix_states().count() * HEALTH_STATES.len() + 1
        );
    }

    #[test]
    fn matrix_vocabulary_tracks_the_domain_enum() {
        // Derived from `NodeState::ALL`, so a new lifecycle state cannot be
        // omitted from zero-fill. The sentinel `Unknown` is the one extra.
        let states: Vec<&str> = matrix_states().collect();
        assert_eq!(
            states.len(),
            chv_controlplane_types::NodeState::ALL.len() + 1
        );
        for state in chv_controlplane_types::NodeState::ALL {
            assert!(
                states.contains(&state.as_str()),
                "matrix is missing {}",
                state.as_str()
            );
        }
        assert!(states.contains(&UNKNOWN_STATE));
        assert_eq!(
            states
                .iter()
                .filter(|state| **state == UNKNOWN_STATE)
                .count(),
            1
        );
    }

    #[test]
    fn derived_health_is_fail_closed() {
        // Fresh, explicitly healthy evidence is the only healthy result.
        assert_eq!(
            derive_health(true, "TenantReady", Some("Healthy"), Some(0), Some(0)),
            "healthy"
        );
        for severity in ["degraded", "warning", "critical"] {
            assert_eq!(
                derive_health(true, "TenantReady", Some(severity), Some(0), Some(0)),
                "suspect",
                "{severity} must not be healthy"
            );
        }
        for value in [None, Some(""), Some("throttled"), Some("error")] {
            assert_eq!(
                derive_health(true, "TenantReady", value, Some(0), Some(0)),
                "unknown",
                "{value:?} must fail closed"
            );
        }
        // Missing receipt time cannot prove freshness.
        assert_eq!(
            derive_health(true, "TenantReady", Some("healthy"), None, Some(0)),
            "unknown"
        );
        // D-CL3: suspect after 15 s, unreachable after 30 s (strict >).
        assert_eq!(
            derive_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(chv_controlplane_types::HEARTBEAT_SUSPECT_AFTER_SECONDS),
                Some(0)
            ),
            "healthy"
        );
        assert_eq!(
            derive_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(chv_controlplane_types::HEARTBEAT_SUSPECT_AFTER_SECONDS + 1),
                Some(0)
            ),
            "suspect"
        );
        assert_eq!(
            derive_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(chv_controlplane_types::HEARTBEAT_UNREACHABLE_AFTER_SECONDS + 1),
                Some(0)
            ),
            "unreachable"
        );
        // Inventory staleness with a fresh heartbeat is suspect, not healthy
        // and not unknown (spec §8.4).
        assert_eq!(
            derive_health(
                true,
                "TenantReady",
                Some("healthy"),
                Some(0),
                Some(NODE_EVIDENCE_STALE_AFTER_SECONDS + 1)
            ),
            "suspect"
        );
        // A lifecycle Unreachable is the explicit unreachable signal.
        assert_eq!(
            derive_health(true, "Unreachable", Some("healthy"), Some(0), Some(0)),
            "unreachable"
        );
        // Never observed.
        assert_eq!(derive_health(false, "Unknown", None, None, None), "unknown");
    }

    #[test]
    fn schedulable_gate_includes_pause_health_and_freshness() {
        assert!(is_schedulable(&sample(
            "n-1",
            "TenantReady",
            "healthy",
            Some(0),
            false
        )));
        assert!(is_schedulable(&sample(
            "n-1",
            "TenantReady",
            "healthy",
            Some(chv_controlplane_types::HEARTBEAT_SUSPECT_AFTER_SECONDS),
            false
        )));
        assert!(!is_schedulable(&sample(
            "n-1",
            "TenantReady",
            "healthy",
            Some(chv_controlplane_types::HEARTBEAT_SUSPECT_AFTER_SECONDS + 1),
            false
        )));
        assert!(!is_schedulable(&sample(
            "n-1",
            "TenantReady",
            "healthy",
            None,
            false
        )));
        assert!(!is_schedulable(&sample(
            "n-1",
            "TenantReady",
            "healthy",
            Some(0),
            true
        )));
        assert!(!is_schedulable(&sample_with_inventory(
            "n-1",
            "TenantReady",
            "healthy",
            Some(0),
            Some(NODE_EVIDENCE_STALE_AFTER_SECONDS + 1),
            false
        )));
        assert!(!is_schedulable(&sample_with_inventory(
            "n-1",
            "TenantReady",
            "healthy",
            Some(0),
            None,
            false
        )));
        for health in ["suspect", "unreachable", "unknown"] {
            assert!(!is_schedulable(&sample(
                "n-1",
                "TenantReady",
                health,
                Some(0),
                false
            )));
        }
        for state in ["Draining", "Maintenance", "Degraded", "Unreachable"] {
            assert!(!is_schedulable(&sample(
                "n-1",
                state,
                "healthy",
                Some(0),
                false
            )));
        }
    }

    fn render_with_local_recorder(f: impl FnOnce()) -> String {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, f);
        handle.render()
    }

    fn sample_value(text: &str, metric: &str, labels: &[(&str, &str)]) -> f64 {
        text.lines()
            .find_map(|line| {
                let (head, value) = line.rsplit_once(' ')?;
                if head != metric && !head.starts_with(&format!("{metric}{{")) {
                    return None;
                }
                labels
                    .iter()
                    .all(|(key, value)| head.contains(&format!("{key}=\"{value}\"")))
                    .then(|| value.parse::<f64>().ok())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("{metric} with {labels:?} not found in:\n{text}"))
    }

    #[test]
    fn snapshot_renders_and_retires_departed_series() {
        let tracker = ClusterMetricTracker::default();
        let first = render_with_local_recorder(|| {
            emit_snapshot(
                &[
                    sample("n-1", "TenantReady", "healthy", Some(5), false),
                    sample("n-2", "HostReady", "healthy", Some(7), false),
                ],
                &tracker,
            );
        });
        assert_eq!(
            sample_value(
                &first,
                CHV_CLUSTER_NODES,
                &[("state", "TenantReady"), ("health", "healthy")]
            ),
            1.0
        );
        assert_eq!(
            sample_value(
                &first,
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                &[("node_id", "n-1")]
            ),
            5.0
        );
        assert_eq!(
            sample_value(&first, CHV_CLUSTER_SCHEDULABLE_NODES, &[]),
            1.0
        );

        // n-1 and its state/health pair disappear; n-2 changes state.
        let second = render_with_local_recorder(|| {
            emit_snapshot(
                &[sample("n-2", "Draining", "healthy", Some(3), false)],
                &tracker,
            );
        });
        assert_eq!(
            sample_value(
                &second,
                CHV_CLUSTER_NODES,
                &[("state", "TenantReady"), ("health", "healthy")]
            ),
            0.0,
            "a departed state/health pair must be retired to zero"
        );
        assert_eq!(
            sample_value(
                &second,
                CHV_CLUSTER_NODES,
                &[("state", "HostReady"), ("health", "healthy")]
            ),
            0.0
        );
        assert_eq!(
            sample_value(
                &second,
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                &[("node_id", "n-1")]
            ),
            0.0,
            "a departed node must not keep a frozen age"
        );
        assert_eq!(
            sample_value(&second, CHV_CLUSTER_NODE_PRESENT, &[("node_id", "n-1")]),
            0.0,
            "a departed node is tombstoned, not left looking present"
        );
        assert_eq!(
            sample_value(&second, CHV_CLUSTER_NODE_PRESENT, &[("node_id", "n-2")]),
            1.0
        );
        assert_eq!(
            sample_value(
                &second,
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                &[("node_id", "n-2")]
            ),
            3.0
        );
        assert_eq!(
            sample_value(&second, CHV_CLUSTER_SCHEDULABLE_NODES, &[]),
            0.0
        );
    }

    #[test]
    fn never_observed_node_is_present_with_a_fail_closed_age() {
        let tracker = ClusterMetricTracker::default();
        let text = render_with_local_recorder(|| {
            emit_snapshot(
                &[sample("never", "Unknown", "unknown", None, false)],
                &tracker,
            );
        });
        assert_eq!(
            sample_value(&text, CHV_CLUSTER_NODE_PRESENT, &[("node_id", "never")]),
            1.0,
            "an enrolled node without evidence still exists"
        );
        assert_eq!(
            sample_value(
                &text,
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                &[("node_id", "never")]
            ),
            NODE_EVIDENCE_STALE_AFTER_SECONDS as f64 + 1.0,
            "missing receipt time must fail closed past the stale bound, not render fresh"
        );
        assert_eq!(
            sample_value(
                &text,
                CHV_CLUSTER_NODES,
                &[("state", "Unknown"), ("health", "unknown")]
            ),
            1.0
        );
        assert_eq!(sample_value(&text, CHV_CLUSTER_SCHEDULABLE_NODES, &[]), 0.0);
    }

    // --- SQL against a real migrated database --------------------------------

    async fn migrated_pool() -> (tempfile::TempDir, sqlx::SqlitePool) {
        let dir = tempfile::tempdir().expect("temp dir");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("cluster-metrics.db"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open sqlite");
        chv_controlplane_store::run_migrations(&pool, None)
            .await
            .expect("migrate");
        (dir, pool)
    }

    async fn seed_node(pool: &sqlx::SqlitePool, node_id: &str) {
        sqlx::query("INSERT INTO nodes (node_id, hostname, display_name) VALUES (?, ?, ?)")
            .bind(node_id)
            .bind(format!("host-{node_id}"))
            .bind(format!("Node {node_id}"))
            .execute(pool)
            .await
            .expect("seed node");
    }

    async fn seed_inventory(pool: &sqlx::SqlitePool, node_id: &str) {
        sqlx::query(
            "INSERT INTO node_inventory \
             (node_id, architecture, cpu_count, memory_bytes, last_reported_at) \
             VALUES (?, 'x86_64', 8, 8589934592, strftime('%Y-%m-%dT%H:%M:%SZ','now'))",
        )
        .bind(node_id)
        .execute(pool)
        .await
        .expect("seed inventory");
    }

    #[allow(clippy::too_many_arguments)]
    async fn seed_observation(
        pool: &sqlx::SqlitePool,
        node_id: &str,
        state: &str,
        health: &str,
        last_seen_seconds_ago: i64,
        observed_seconds_ago: i64,
        scheduling_paused: bool,
    ) {
        sqlx::query(
            "INSERT INTO node_observed_state \
             (node_id, observed_generation, observed_state, health_status, runtime_status, \
              last_seen_at, observed_at) \
             VALUES (?, 1, ?, ?, 'Running', \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now',?), \
                     strftime('%Y-%m-%dT%H:%M:%SZ','now',?))",
        )
        .bind(node_id)
        .bind(state)
        .bind(health)
        .bind(format!("{:+} seconds", -last_seen_seconds_ago))
        .bind(format!("{:+} seconds", -observed_seconds_ago))
        .execute(pool)
        .await
        .expect("seed observation");
        if scheduling_paused {
            sqlx::query(
                "INSERT INTO node_desired_state \
                 (node_id, desired_generation, desired_state, scheduling_paused) \
                 VALUES (?, 1, ?, 1)",
            )
            .bind(node_id)
            .bind(state)
            .execute(pool)
            .await
            .expect("seed desired state");
        }
    }

    #[tokio::test]
    async fn samples_use_receipt_time_and_derived_health() {
        let (_dir, pool) = migrated_pool().await;
        seed_node(&pool, "fresh").await;
        // Agent clock is one hour behind; CP receipt is current. Must be fresh.
        seed_observation(&pool, "fresh", "TenantReady", "healthy", 5, 3600, false).await;
        seed_inventory(&pool, "fresh").await;

        seed_node(&pool, "stale").await;
        // Agent clock is one hour ahead; CP receipt is old. Must be stale.
        seed_observation(&pool, "stale", "TenantReady", "healthy", 300, -3600, false).await;

        seed_node(&pool, "paused").await;
        seed_observation(&pool, "paused", "TenantReady", "healthy", 5, 5, true).await;
        seed_inventory(&pool, "paused").await;

        seed_node(&pool, "degraded").await;
        seed_observation(&pool, "degraded", "TenantReady", "degraded", 5, 5, false).await;

        seed_node(&pool, "unreachable").await;
        seed_observation(&pool, "unreachable", "Unreachable", "healthy", 5, 5, false).await;

        seed_node(&pool, "never-seen").await;

        let samples = load_node_samples(&pool).await.expect("load samples");
        let by_id = |id: &str| {
            samples
                .iter()
                .find(|sample| sample.node_id == id)
                .unwrap_or_else(|| panic!("missing sample {id}"))
        };

        assert_eq!(by_id("fresh").health, "healthy");
        assert!(by_id("fresh").age_seconds.is_some_and(|age| age <= 45));
        assert!(is_schedulable(by_id("fresh")));

        assert_eq!(by_id("stale").health, "unreachable");
        assert!(by_id("stale").age_seconds.is_some_and(|age| age >= 290));
        assert!(!is_schedulable(by_id("stale")));

        assert_eq!(by_id("paused").health, "healthy");
        assert!(!is_schedulable(by_id("paused")));

        assert_eq!(by_id("degraded").health, "suspect");
        assert!(!is_schedulable(by_id("degraded")));

        assert_eq!(by_id("unreachable").health, "unreachable");
        assert!(!is_schedulable(by_id("unreachable")));

        assert_eq!(by_id("never-seen").state, UNKNOWN_STATE);
        assert_eq!(by_id("never-seen").health, "unknown");
        assert_eq!(by_id("never-seen").age_seconds, None);
        assert!(!is_schedulable(by_id("never-seen")));
    }

    #[tokio::test]
    async fn emit_cluster_metrics_renders_every_family_from_a_migrated_database() {
        let (_dir, pool) = migrated_pool().await;
        seed_node(&pool, "fresh").await;
        seed_observation(&pool, "fresh", "TenantReady", "healthy", 5, 5, false).await;
        seed_inventory(&pool, "fresh").await;
        seed_node(&pool, "paused").await;
        seed_observation(&pool, "paused", "TenantReady", "healthy", 5, 5, true).await;
        seed_inventory(&pool, "paused").await;

        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let tracker = ClusterMetricTracker::default();
        {
            // Explicitly documented as suitable for async single-threaded
            // runtimes: the future is polled on this thread, so the recorder
            // sees every gauge the emitter writes.
            let _guard = metrics::set_default_local_recorder(&recorder);
            emit_cluster_metrics(&pool, &tracker).await;
        }
        let text = handle.render();

        assert_eq!(
            sample_value(
                &text,
                CHV_CLUSTER_NODES,
                &[("state", "TenantReady"), ("health", "healthy")]
            ),
            2.0,
            "both fresh nodes must be counted in the state/health matrix"
        );
        assert_eq!(
            sample_value(&text, CHV_CLUSTER_SCHEDULABLE_NODES, &[]),
            1.0,
            "the paused node must not be schedulable"
        );
        assert!(
            sample_value(
                &text,
                CHV_CLUSTER_NODE_LAST_SEEN_AGE_SECONDS,
                &[("node_id", "fresh")]
            ) <= NODE_EVIDENCE_STALE_AFTER_SECONDS as f64,
            "a five-second-old receipt must render inside the freshness bound"
        );
        assert_eq!(
            sample_value(&text, CHV_CLUSTER_METRICS_COLLECTION_SUCCESS, &[]),
            1.0
        );
        assert!(text.contains("chv_cluster_quorum_state{state=\"not_applicable\"}"));
    }

    #[tokio::test]
    async fn emit_marks_collection_failure_when_the_query_errors() {
        let dir = tempfile::tempdir().expect("temp dir");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("unmigrated.db"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open sqlite");

        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let tracker = ClusterMetricTracker::default();
        {
            let _guard = metrics::set_default_local_recorder(&recorder);
            emit_cluster_metrics(&pool, &tracker).await;
        }
        assert_eq!(
            sample_value(
                &handle.render(),
                CHV_CLUSTER_METRICS_COLLECTION_SUCCESS,
                &[]
            ),
            0.0
        );
    }

    #[tokio::test]
    async fn sample_query_fails_on_a_schema_without_the_expected_columns() {
        // Guards against the original regression: a query against a column that
        // does not exist must surface as an error, not as silently empty data.
        let dir = tempfile::tempdir().expect("temp dir");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("empty.db"))
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open sqlite");
        assert!(load_node_samples(&pool).await.is_err());
    }
}

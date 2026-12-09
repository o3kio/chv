//! Operator health endpoints (`chvctl health ...`).
//!
//! `chvctl health check | cluster | report <node_id>` issue GET requests
//! against `/v1/health`, `/v1/cluster/health`, and
//! `/v1/nodes/{node_id}/health`. These routes were previously unimplemented
//! (the CLI always failed with NOT_IMPLEMENTED/404 on a healthy deployment —
//! issue #320). They are read-only aggregates over the control-plane store:
//!
//! - `/v1/health` — liveness plus a database ping. Authentication is still
//!   required (viewer tier); it is not an anonymous probe endpoint — the
//!   BFF surface is authenticated by design and `chvctl` carries the token.
//! - `/v1/cluster/health` — fleet aggregate of `node_observed_state`.
//! - `/v1/nodes/{node_id}/health` — per-node observed health.
//!
//! Health-status vocabulary matches the rest of the BFF
//! (`healthy`, `degraded`, `warning`, `critical`, `unknown` for NULL/absent
//! rows — see `handlers::overview`). Evidence age is measured from the
//! control-plane receipt time (`node_observed_state.last_seen_at`), never the
//! agent-supplied `observed_at`.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::Json;
use serde_json::{json, Value};

use crate::auth::BearerToken;
use crate::{AppState, BffError};

/// GET /v1/health — liveness + database reachability.
pub async fn health(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    // Any successful round-trip to the store proves the pool answers;
    // `SELECT 1` avoids depending on table shape.
    let db_ok: i64 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .map_err(|e| BffError::Internal(format!("health: database unreachable: {}", e)))?;

    Ok(Json(json!({
        "status": if db_ok == 1 { "ok" } else { "degraded" },
        "database": "reachable",
        // Disposable telemetry (ADR-027): monitoring degradation NEVER
        // flips the overall status — it is surfaced, not escalated.
        // Detail lives on GET /v1/monitoring/health.
        "monitoring": if state.monitoring.is_some() { "ok" } else { "degraded" },
    })))
}

/// Node health evidence older than this renders as `Unknown` and is not
/// schedulable. 45 s is the cluster-control-plane spec's `inventory.stale_after`
/// (cluster-control-plane-spec §8.4); it matches
/// `chv_controlplane_service::cluster_metrics::NODE_EVIDENCE_STALE_AFTER_SECONDS`
/// (the BFF cannot depend on the service crate, so the two are pinned together
/// by contract and by tests in both crates).
pub(crate) const NODE_HEALTH_STALE_AFTER_SECONDS: i64 = 45;

/// One node's health evidence, already stripped of the SQL row shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeHealthSample {
    /// Normalized health after the freshness decision.
    pub health: String,
    /// Age of the evidence, `None` when the node never reported.
    pub age_seconds: Option<i64>,
    /// True when an observation exists but is older than the freshness bound.
    pub stale: bool,
}

/// Classify one node's stored health evidence against the freshness bound.
///
/// `received_at` is the control-plane receipt time (`last_seen_at`), never the
/// agent's own `observed_at`. Freshness is a property of when the CP heard from
/// the node; an agent clock that is ahead or behind must not be able to make
/// itself look fresh or stale (cluster-control-plane-spec §9.5).
///
/// A node with no observation is `Unknown` but not stale (nothing has aged);
/// an unparseable receipt timestamp is treated as stale — the control plane
/// cannot prove the evidence is fresh, and guessing healthy is the failure this
/// endpoint exists to prevent.
pub(crate) fn classify_node(
    health_status: Option<&str>,
    received_at: Option<&str>,
    now_unix: i64,
) -> NodeHealthSample {
    let Some(received_at) = received_at else {
        return NodeHealthSample {
            health: "unknown".to_string(),
            age_seconds: None,
            stale: false,
        };
    };
    let age_seconds = chv_common::datetime::parse_rfc3339(received_at)
        .ok()
        .map(|received| (now_unix - received.unix_timestamp()).max(0));
    let stale = age_seconds
        .map(|age| age > NODE_HEALTH_STALE_AFTER_SECONDS)
        .unwrap_or(true);
    if stale {
        return NodeHealthSample {
            health: "unknown".to_string(),
            age_seconds,
            stale: true,
        };
    }
    let health = health_status
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_else(|| "unknown".to_string());
    NodeHealthSample {
        health,
        age_seconds,
        stale: false,
    }
}

/// Fleet aggregate, with both the legacy lowercase status and the contract
/// vocabulary (`Healthy`/`Degraded`/`Unknown`/`Unavailable`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClusterSummary {
    pub counts: BTreeMap<&'static str, i64>,
    pub total: i64,
    pub stale_nodes: i64,
    pub oldest_age_seconds: Option<i64>,
    pub legacy_status: &'static str,
    pub contract_status: &'static str,
}

const HEALTH_KEYS: [&str; 5] = ["healthy", "degraded", "warning", "critical", "unknown"];

impl ClusterSummary {
    pub fn count(&self, key: &str) -> i64 {
        self.counts.get(key).copied().unwrap_or(0)
    }
}

/// Aggregate classified node samples. `Unknown` is never promoted to healthy:
/// a single stale or never-observed node keeps the fleet out of `healthy`.
pub(crate) fn aggregate_nodes(samples: &[NodeHealthSample]) -> ClusterSummary {
    let mut counts: BTreeMap<&'static str, i64> = HEALTH_KEYS.iter().map(|key| (*key, 0)).collect();
    let mut stale_nodes = 0;
    let mut oldest_age_seconds: Option<i64> = None;
    for sample in samples {
        // Any health value outside the fleet vocabulary is still unhealthy
        // evidence; count it as unknown rather than dropping the node.
        let key = HEALTH_KEYS
            .iter()
            .find(|key| **key == sample.health)
            .copied()
            .unwrap_or("unknown");
        *counts.get_mut(key).expect("key initialized above") += 1;
        if sample.stale {
            stale_nodes += 1;
        }
        if let Some(age) = sample.age_seconds {
            oldest_age_seconds = Some(oldest_age_seconds.map_or(age, |oldest| oldest.max(age)));
        }
    }
    let total = samples.len() as i64;
    let count = |key: &str| counts.get(key).copied().unwrap_or(0);

    let legacy_status = if total == 0 || count("unknown") == total {
        "unknown"
    } else if count("critical") > 0 {
        "critical"
    } else if count("degraded") > 0
        || count("warning") > 0
        || count("unknown") > 0
        || stale_nodes > 0
    {
        "degraded"
    } else {
        "healthy"
    };

    let contract_status = if total == 0 || count("unknown") == total {
        "Unknown"
    } else if count("critical") > 0 {
        "Unavailable"
    } else if count("degraded") > 0
        || count("warning") > 0
        || count("unknown") > 0
        || stale_nodes > 0
    {
        "Degraded"
    } else {
        "Healthy"
    };

    ClusterSummary {
        counts,
        total,
        stale_nodes,
        oldest_age_seconds,
        legacy_status,
        contract_status,
    }
}

/// Worst contract status across dimensions. Order: `Unavailable` >
/// `Degraded` > `Unknown` > `Healthy`; `Unknown` is never promoted.
fn worst_dimension_status(statuses: &[&str]) -> &'static str {
    let rank = |status: &str| match status {
        "Unavailable" => 3,
        "Degraded" => 2,
        "Unknown" => 1,
        _ => 0,
    };
    let worst = statuses
        .iter()
        .copied()
        .max_by_key(|status| rank(status))
        .unwrap_or("Healthy");
    match worst {
        "Unavailable" => "Unavailable",
        "Degraded" => "Degraded",
        "Unknown" => "Unknown",
        _ => "Healthy",
    }
}

/// GET /v1/cluster/health — aggregate node health across the fleet.
///
/// Legacy fields (`status`, `total_nodes`, per-health counts) keep their
/// meaning and gain staleness: a node whose control-plane receipt is older
/// than the freshness bound counts as `unknown`. The contract-shaped additions
/// are `cluster` (the worst dimension), `age_seconds`, `stale_nodes`,
/// `dimensions`, and `quorum`.
///
/// Storage, network, and migration observers ship with E07/E03/E09. Until
/// then they are present as explicit `Unknown` dimensions with a null age, and
/// the aggregate is never promoted above `Unknown` on their account. Omitting
/// them would make a healthy node fleet look `Healthy` while half the contract
/// dimensions were unobserved (chv-cluster-api-v1 §3.7).
pub async fn cluster_health(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
) -> Result<Json<Value>, BffError> {
    let rows = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        r#"
        SELECT nos.health_status, nos.last_seen_at
        FROM nodes n
        LEFT JOIN node_observed_state nos ON n.node_id = nos.node_id
        "#,
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("cluster health: query failed: {}", e)))?;

    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp();
    let samples: Vec<NodeHealthSample> = rows
        .iter()
        .map(|(health, received_at)| {
            classify_node(health.as_deref(), received_at.as_deref(), now_unix)
        })
        .collect();
    let summary = aggregate_nodes(&samples);

    let nodes_dimension = json!({
        "status": summary.contract_status,
        "healthy": summary.count("healthy"),
        "total": summary.total,
        "age_seconds": summary.oldest_age_seconds,
    });
    let nodes_status = summary.contract_status;
    let cluster_status = worst_dimension_status(&[
        "Healthy", // control_plane: answering this request is the proof
        nodes_status,
        "Unknown", // storage: observer ships with E07
        "Unknown", // network: observer ships with E03
        "Unknown", // migrations: observer ships with E09
    ]);
    let mut body = json!({
        "status": summary.legacy_status,
        "cluster": cluster_status,
        "total_nodes": summary.total,
        "stale_nodes": summary.stale_nodes,
        "age_seconds": summary.oldest_age_seconds,
        "dimensions": {
            // The endpoint answering the request is the control-plane proof.
            "control_plane": {"status": "Healthy", "age_seconds": 0},
            "nodes": nodes_dimension,
            "storage": {
                "status": "Unknown",
                "age_seconds": Value::Null,
                "detail": "no storage observer until E07",
            },
            "network": {
                "status": "Unknown",
                "age_seconds": Value::Null,
                "detail": "no network observer until E03",
            },
            "migrations": {
                "status": "Unknown",
                "age_seconds": Value::Null,
                "detail": "no migration observer until E09",
            },
        },
        "quorum": {
            "voters": 0,
            "majority": 0,
            "reachable": 0,
            // Single active control plane (ADR-011): no voter set exists.
            // E12 replaces this block when HA introduces one.
            "status": "NotApplicable",
        },
    });
    if let Value::Object(map) = &mut body {
        for (key, count) in &summary.counts {
            map.insert((*key).to_string(), json!(count));
        }
    }
    Ok(Json(body))
}

/// GET /v1/nodes/{node_id}/health — per-node observed health.
///
/// Adds `age_seconds` and `stale`. A stale observation is reported as
/// `health: "unknown"`: health is a freshness-bounded observation, so an old
/// "healthy" row must never be served as current.
pub async fn node_health(
    BearerToken(_claims): BearerToken,
    State(state): State<AppState>,
    Path(node_id): Path<String>,
) -> Result<Json<Value>, BffError> {
    let row = sqlx::query_as::<
        _,
        (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ),
    >(
        r#"
        SELECT
            n.node_id,
            n.hostname,
            COALESCE(nos.observed_state, 'Unknown'),
            nos.health_status,
            nos.runtime_status,
            nos.state_reason,
            nos.entered_at,
            nos.observed_at,
            nos.last_seen_at
        FROM nodes n
        LEFT JOIN node_observed_state nos ON n.node_id = nos.node_id
        WHERE n.node_id = ?
        "#,
    )
    .bind(&node_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| BffError::Internal(format!("node health: query failed: {}", e)))?;

    let row = row.ok_or_else(|| BffError::NotFound(format!("node {} not found", node_id)))?;

    let (
        node_id,
        hostname,
        state_,
        health_status,
        runtime_status,
        state_reason,
        entered_at,
        observed_at,
        last_seen_at,
    ) = row;

    let now_unix = time::OffsetDateTime::now_utc().unix_timestamp();
    let sample = classify_node(health_status.as_deref(), last_seen_at.as_deref(), now_unix);

    Ok(Json(json!({
        "node_id": node_id,
        "hostname": hostname,
        "state": state_,
        "health": sample.health,
        "health_raw": health_status,
        "stale": sample.stale,
        "age_seconds": sample.age_seconds,
        "runtime_status": runtime_status,
        "state_reason": state_reason,
        "entered_at": entered_at,
        "observed_at": observed_at,
        "received_at": last_seen_at,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn observed_at(seconds_ago: i64) -> String {
        chv_common::datetime::format_rfc3339_seconds(
            time::OffsetDateTime::from_unix_timestamp(NOW - seconds_ago)
                .expect("unix timestamp in range"),
        )
    }

    #[test]
    fn fresh_healthy_evidence_stays_healthy() {
        let sample = classify_node(Some("Healthy"), Some(&observed_at(5)), NOW);
        assert_eq!(sample.health, "healthy");
        assert_eq!(sample.age_seconds, Some(5));
        assert!(!sample.stale);

        let summary = aggregate_nodes(&[sample]);
        assert_eq!(summary.legacy_status, "healthy");
        assert_eq!(summary.contract_status, "Healthy");
        assert_eq!(summary.stale_nodes, 0);
    }

    #[test]
    fn stale_evidence_is_unknown_and_never_promoted_to_healthy() {
        let stale = classify_node(Some("Healthy"), Some(&observed_at(120)), NOW);
        assert_eq!(stale.health, "unknown");
        assert!(stale.stale);
        assert_eq!(stale.age_seconds, Some(120));

        let fresh = classify_node(Some("Healthy"), Some(&observed_at(5)), NOW);
        let summary = aggregate_nodes(&[fresh, stale]);
        assert_eq!(summary.count("healthy"), 1);
        assert_eq!(summary.count("unknown"), 1);
        assert_eq!(summary.stale_nodes, 1);
        // A partially stale fleet is degraded, not healthy — the legacy
        // status must not hide the unknown node.
        assert_eq!(summary.legacy_status, "degraded");
        assert_eq!(summary.contract_status, "Degraded");
        assert_eq!(summary.contract_status, "Degraded");
    }

    #[test]
    fn exactly_at_the_bound_is_still_fresh() {
        let sample = classify_node(
            Some("healthy"),
            Some(&observed_at(NODE_HEALTH_STALE_AFTER_SECONDS)),
            NOW,
        );
        assert!(!sample.stale);
        assert_eq!(sample.health, "healthy");
    }

    #[test]
    fn never_observed_is_unknown_but_not_stale() {
        let sample = classify_node(None, None, NOW);
        assert_eq!(sample.health, "unknown");
        assert_eq!(sample.age_seconds, None);
        assert!(!sample.stale);

        let summary = aggregate_nodes(&[sample]);
        assert_eq!(summary.legacy_status, "unknown");
        assert_eq!(summary.contract_status, "Unknown");
        assert_eq!(summary.oldest_age_seconds, None);
    }

    #[test]
    fn empty_fleet_is_unknown() {
        let summary = aggregate_nodes(&[]);
        assert_eq!(summary.legacy_status, "unknown");
        assert_eq!(summary.contract_status, "Unknown");
        assert_eq!(summary.contract_status, "Unknown");
        assert_eq!(summary.total, 0);
    }

    #[test]
    fn malformed_timestamp_fails_closed() {
        let sample = classify_node(Some("healthy"), Some("not-a-timestamp"), NOW);
        assert_eq!(sample.health, "unknown");
        assert!(sample.stale);
        assert_eq!(sample.age_seconds, None);
    }

    #[test]
    fn future_timestamp_clamps_to_zero_age() {
        let future = observed_at(-3600);
        let sample = classify_node(Some("healthy"), Some(&future), NOW);
        assert_eq!(sample.age_seconds, Some(0));
        assert!(!sample.stale);
    }

    #[test]
    fn critical_outranks_degraded_and_unknown() {
        let samples = [
            classify_node(Some("healthy"), Some(&observed_at(1)), NOW),
            classify_node(Some("critical"), Some(&observed_at(1)), NOW),
            classify_node(Some("degraded"), Some(&observed_at(1)), NOW),
        ];
        let summary = aggregate_nodes(&samples);
        assert_eq!(summary.legacy_status, "critical");
        assert_eq!(summary.contract_status, "Unavailable");
        assert_eq!(summary.contract_status, "Unavailable");
    }

    #[test]
    fn unknown_health_values_count_as_unknown() {
        let sample = classify_node(Some("Error"), Some(&observed_at(1)), NOW);
        assert_eq!(sample.health, "error");
        let summary = aggregate_nodes(&[sample]);
        assert_eq!(summary.count("unknown"), 1);
        assert_eq!(summary.count("error"), 0);
        // The only node's evidence is not a recognized healthy value, so the
        // fleet is unknown — never optimistic.
        assert_eq!(summary.legacy_status, "unknown");
        assert_eq!(summary.contract_status, "Unknown");
    }

    #[test]
    fn oldest_age_is_the_maximum_and_missing_ages_are_skipped() {
        let samples = [
            classify_node(Some("healthy"), Some(&observed_at(5)), NOW),
            classify_node(Some("healthy"), Some(&observed_at(30)), NOW),
            classify_node(None, None, NOW),
        ];
        let summary = aggregate_nodes(&samples);
        assert_eq!(summary.oldest_age_seconds, Some(30));
        assert_eq!(summary.total, 3);
    }
}

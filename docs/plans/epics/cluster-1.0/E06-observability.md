---
title: "E06 — Cluster observability baseline"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 3
depends_on:
  - E00
---

## 1. Summary

Land the observability baseline the later epics must prove their SLOs against:
cluster/node health metrics, migration and storage metric families (emitted as
zero until their features land), network health, admin alerts, and the health
endpoint that never promotes `Unknown` to healthy.

## 2. Goal

An operator can scrape one endpoint and see node state, schedulable count,
health age, and per-dimension cluster status, with alert rules that fire on
stale evidence rather than on absence of data.

## 3. Scope

- Metric names for cluster, node, placement, migration, storage, network,
  control-plane replication/S3, and backup families (contracts already name
  them).
- Health endpoint aggregation with observation age.
- Alert rules: stale node, export unmounted, migration stalled, lease
  conflict, membership quorum lost, and CP replication/S3 states (emitters land
  with E14; no fabricated zero).
- Audit/log field conventions for cluster operations.
- Dashboards or a documented query set.

## 4. Non-goals

- Changing the existing monitoring architecture (ADR-025/027).
- Long-term metric retention or a new TSDB.
- Per-tenant observability or billing metrics.
- Implementing the features whose metrics are declared here.

## 5. Dependencies

- E00. Independent of E01–E05; emits zeros until those features land.

## 6. Design

Metrics are declared once, in `chv-observability`, with a stable name and label
set; feature epics wire the emitters. A metric that cannot be observed is not
emitted at all — a fabricated zero is worse than an absent series. The health
endpoint aggregates dimensions and carries `age_seconds`; `Unknown` is never
rendered as `Healthy`. Health follows the D-CL3 timeline on CP receipt time
(`>15 s` suspect, `>30 s` unreachable) and treats missing/stale inventory
(45 s) as suspect; a `stale` flag and `age_seconds` expose the evidence gap.

Alerting is evidence-based: "no data" is its own alert, distinct from
"healthy".

The canonical cluster names (D-CL12, normative) are:

| Metric | Type | Labels |
|---|---|---|
| `chv_migration_total` | counter | `mode`, `result` |
| `chv_migration_preflight_refusal_total` | counter | `code` |
| `chv_migration_blackout_seconds` | histogram | `mode` |
| `chv_lease_renewal_failures_total` | counter | `class` |
| `chv_cluster_quorum_state` | gauge | `state` |

Feature epics MUST emit these exact names and labels; a differently spelled
variant is a defect. Families for storage, network, control-plane replication/
S3, and backup follow the same rule and are enumerated in their contracts
(D-CL12), but these five are fixed here so migration and cluster evidence is
comparable before E09/E14 land. D-CL12 also fixes the CP replication/S3 names
(`chv_cp_replication_state`, `chv_cp_replication_lag_seconds`,
`chv_cp_replication_peer_ack_age_seconds`,
`chv_cp_replication_failures_total`, `chv_cp_snapshot_last_verified_timestamp_seconds`,
`chv_cp_snapshot_failures_total`, `chv_cp_s3_state`,
`chv_cp_s3_last_success_timestamp_seconds`); E14 wires their emitters and
`chv_cluster_quorum_state` is membership-only, not a replication state.

### Files and crates

- `crates/chv-observability/src/lib.rs`, `metrics_server.rs`,
  `grpc_metrics.rs`
- `crates/chv-monitoring-core/src/**`, `crates/chv-monitoring-store/src/**`
- `crates/chv-monitor-collectors/src/**` (if node metrics are collected here)
- `crates/chv-webui-bff/src/handlers/health.rs`,
  `crates/chv-webui-bff/src/handlers/metrics.rs`
- `cmd/chv-monitor-agent/src/**`
- `proposed: docs/operations/cluster-alerts.md` (alert catalogue)
- `proposed: docs/evidence/cluster-1.0/E06-observability.md`

## 7. Work breakdown

1. Declare metric families and label sets from the seven contracts, using the
   D-CL12 canonical names verbatim.
2. Wire node/cluster/health emitters to existing state.
3. Implement `chv_cluster_quorum_state` and
   `chv_lease_renewal_failures_total{class}` early, so membership/storage
   evidence has a stable series (the passive CP peer is not a voter; E12 is
   superseded by E14/ADR-051).
4. Implement the health aggregation endpoint with ages.
5. Add alert rules and a query/dashboard set.
6. Add log/audit field conventions (`node_id`, `operation_id`, `code`).
7. Golden tests for metric output and health aggregation.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `METRIC_EXPORT_UNAVAILABLE` | Metrics listener cannot bind or serve | `Unavailable`, 503 |
| `HEALTH_STALE` | Dimension evidence older than bound | surfaced as `Unknown`/`Degraded`/`Unreachable`, 200 |
| `ALERT_RULE_INVALID` | Rule references an unknown metric or label | `InvalidArgument`, 400 |

`HEALTH_STALE` is a status, not a transport error: the endpoint succeeds and
reports the derived health (`degraded`/`unreachable`/`unknown`) with the age.
`METRIC_EXPORT_UNAVAILABLE` is retried by the supervisor, not by a request
handler.

## 9. Tests and evidence

- Unit: health aggregation (worst dimension, `Unknown` never promoted), metric
  label sets match the D-CL12 dictionary, rule validation.
- Integration: scrape endpoint with features off → declared families absent or
  zero as specified, no panics; stale node → `degraded`/`unreachable` with age,
  never `healthy`.
- 3-node lane: scrape from the CP and assert per-node series cardinality.
- 5-node lane: one node stops reporting; alert fires on staleness, not on a
  missing series alone.
- Evidence (proposed): `docs/evidence/cluster-1.0/E06-observability.md` with scrape
  output and alert-firing transcripts.

## 10. Risks and rollback

- Risk: high-cardinality labels (`vm_id` on a cluster metric). Mitigation:
  label review against the contract; no unbounded label values.
- Risk: alert fatigue from zero-data series. Mitigation: separate "no data"
  from "unhealthy".
- Rollback: remove alert rules and keep the endpoint; metrics are additive.

## 11. References

- `docs/specs/adr/025-native-monitoring-architecture.md`
- `docs/specs/adr/027-monitoring-history-alerts-and-export.md`
- `docs/specs/contracts/chv-cluster-api-v1.md` (§9)
- `docs/specs/contracts/chv-live-migration-v1.md` (§9)
- `docs/specs/contracts/chv-cluster-storage-profile-v1.md` (§9)
- `docs/specs/contracts/chv-control-plane-replication-v1.md` (§11)
- `docs/specs/contracts/chv-ha-policy-v1.md` (§9, superseded historical)

**No capability claim.** Dashboards do not prove an SLO; the SLO claim requires
the E09/E14/E13 evidence, not this baseline.

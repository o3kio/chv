# Cluster alerts and evidence conventions

**Status:** baseline (cluster-1.0 E06). No capability claim; see
[`docs/evidence/cluster-1.0/INDEX.md`](../evidence/cluster-1.0/INDEX.md).

This page is the operator-facing companion to
`monitoring/rules/chv.yml`. It lists the cluster alerts that exist, the ones the
contracts require but whose emitter lands with a later epic, and the field
conventions cluster logs and audits must use.

## Evidence rules

1. **Unknown is not healthy.** Health follows D-CL3 on the control-plane
   receipt clock: `> 15 s` is `degraded`, `> 30 s` is `unreachable`, and an
   explicit `Unreachable` overlay wins immediately. A missing or older-than-45 s
   (`inventory.stale_after`) inventory report is `degraded`/`suspect`: capacity
   cannot be trusted. No such node is schedulable, and any of them keeps the
   fleet out of `healthy`.
2. **No data is its own alert.** An absent series is not evidence of health; it
   is evidence that observability stopped. `ClusterMetricsAbsent` covers the
   family-level case.
3. **No fabricated zeros.** A family is emitted only when a component can
   observe it. Storage, network, migration, and HA families are declared in
   `chv-observability`'s dictionary but produce no series until their epic
   lands an observer.

The `45 s` inventory bound appears in three places and must stay in step; the
value itself lives once in `chv-controlplane-types`:

| Place | Constant |
|---|---|
| Shared source | `chv_controlplane_types::cluster::INVENTORY_STALE_AFTER_SECONDS` |
| Emitter / schedulability | `chv_controlplane_service::cluster_metrics::NODE_EVIDENCE_STALE_AFTER_SECONDS` (re-export) |
| Health endpoint | `chv_webui_bff::handlers::health::NODE_HEALTH_STALE_AFTER_SECONDS` (delegates) |
| Alert rule | `chv_cluster_node_last_seen_age_seconds > 45 and present == 1` |

## Alerts that exist now

### ClusterNodeEvidenceStale

Fires when
`chv_cluster_node_last_seen_age_seconds{node_id} > 45 and on(node_id)
chv_cluster_node_present == 1` for one minute. Triage:

1. Check whether the node's agent is running and can reach the control plane.
2. Check whether the whole control plane is paused or stuck
   (`ClusterMetricsAbsent`, `process_start_time_seconds` restarts).
3. Do not treat the node as failed lifecycle state from this alert alone:
   health is a freshness-bounded observation, not lifecycle
   (cluster-control-plane-spec §6.1; cluster API §3.7). Evacuation decisions
   belong to E09; control-plane replication/recovery belongs to E14
   (HA-lite/E12 is superseded by ADR-051).

The series is per enrolled node. A node that never reported renders the stale
bound + 1 with `chv_cluster_node_present = 1`, so missing evidence is never
mistaken for fresh. A removed node is tombstoned (`present = 0`) and stops
alerting; `ClusterMetricsAbsent` still covers a missing family.

### ClusterMetricsAbsent

Fires when `absent(chv_cluster_nodes)` holds for ten minutes. The control plane's
orchestrator tick emits this family; absence means the tick is failing, the
metrics listener is not scraped, or the process is gone. Treat every cluster
aggregate as unknown until it returns — `absent()` does not mean zero.

### ClusterMetricsCollectionFailing

Fires when `chv_cluster_metrics_collection_success == 0` for five minutes. The
scrape target is alive (otherwise `up == 0` and `ClusterMetricsAbsent` fire
instead), but the cluster-metric tick cannot read `node_observed_state`
(schema drift, database lock, or a failed query). Previous node state and
evidence-age samples are frozen, so treat the fleet view as unknown. A
successful tick resets the gauge to 1.

### ControlPlaneReconcileStalled

Fires when `increase(chv_cp_reconcile_ticks_total[5m]) == 0` for five minutes.
The orchestrator tick itself stopped advancing, so the cluster gauges keep
their last values while `/metrics` still answers. Neither `ClusterMetricsAbsent`
(the family exists) nor `ClusterMetricsCollectionFailing` (collection never ran
and failed) can catch this. Treat all cluster state as unknown and check the
control-plane log for a panic, deadlock, or blocked store call.

## Alerts required by contract, owned by later epics

The rule is added with the emitter, not before: a rule over a series nothing
produces is dead on arrival, which is exactly what
`scripts/check-metric-labels.sh` exists to prevent.

| Alert (contract) | Metric | Emitter epic |
|---|---|---|
| NFS export unmounted | `chv_nfs_export_health{status}` | E07 |
| NFS lease conflict | `chv_nfs_lease_conflicts_total{code}` | E07 |
| Migration stalled | `chv_migration_total` / non-terminal row age | E09 |
| Migration blackout over SLO | `chv_migration_blackout_seconds` p99 > 5 s | E09 |
| Cutover unknown | `MIGRATION_CUTOVER_UNKNOWN` journal code | E09 |
| Compatibility refusal | `chv_compat_refusals_total{code}` | E10 |
| Backup RPO violation | `chv_backup_rpo_violations_total{job_id}` | E11 |
| Historical HA fence failed/unknown | `chv_ha_fence_total{result}` | E12 (superseded; do not add new emitters) |
| Quorum lost | `chv_cluster_quorum_state{state="lost"}` | membership quorum (D-CL4; not CP replication/promotion) |
| Historical HA restart over RTO | `chv_ha_restart_latency_seconds` | E12 (superseded; do not add new emitters) |
| CP replication state `restore_required`/`degraded` | `chv_cp_replication_state{state}` | E14 (design-only; add rule with emitter) |
| CP peer ack age over threshold | `chv_cp_replication_peer_ack_age_seconds` | E14 (design-only; add rule with emitter) |
| CP replication lag over threshold | `chv_cp_replication_lag_seconds` | E14 (design-only; add rule with emitter) |
| CP replication failures | `chv_cp_replication_failures_total{reason}` | E14 (design-only; add rule with emitter) |
| CP snapshot missing/stale/failure | `chv_cp_snapshot_last_verified_timestamp_seconds`, `chv_cp_snapshot_failures_total{reason}` | E14 (design-only; add rule with emitter) |
| CP S3 state degraded/required failure | `chv_cp_s3_state{state}`, `chv_cp_s3_last_success_timestamp_seconds` | E14 (design-only; separate from peer state) |

`chv_cluster_quorum_state{state="not_applicable"}` is emitted today because a
single active control plane (ADR-011) has no voter set; it describes membership
quorum only and is **not** a control-plane replication state. Membership quorum
(D-CL4) is not used for CP promotion; ADR-051 promotes manually and fenced.
The CP replication/S3 metrics above are proposed in D-CL12 and are added with
their emitters, not before (as with every rule in this table). ADR-051
supersedes the former HA-lite host-fencing/automatic VM restart direction, so no
new HA-lite emitter is added.

## Query set

The baseline set an operator can run against the control-plane scrape:

```promql
# Nodes by lifecycle state and health
sum by (state, health) (chv_cluster_nodes)

# Schedulable vs ready
chv_cluster_schedulable_nodes
chv_nodes_ready

# Oldest evidence age across the fleet
max(chv_cluster_node_last_seen_age_seconds)

# Nodes whose evidence is stale (ignore decommissioned tombstones)
chv_cluster_node_last_seen_age_seconds > 45
  and on(node_id) chv_cluster_node_present == 1

# Inventory/placement trust: present but not fresh
chv_cluster_node_present == 1
  unless on(node_id) chv_cluster_node_last_seen_age_seconds <= 45

# Is the control plane collecting cluster evidence at all?
chv_cluster_metrics_collection_success
```

## Log and audit field conventions

Cluster operations carry these fields so a log line, an audit row, and a metric
label can be joined without translation:

| Field | Carried by | Meaning |
|---|---|---|
| `node_id` | logs, audit, metrics (`node_id` label) | Stable enrolled node identity; never a hostname or IP |
| `operation_id` | logs, audit | Operation journal id; the join key to desired/observed generations |
| `code` | logs, audit, metric `code` label | The typed refusal code from `chv-errors` (for example `TOPOLOGY_MISMATCH`), not a prose message |
| `placement_generation` | logs, audit | Committed generation at the time of the decision |

Rules:

- Log the identity and the code; never log a bootstrap token, certificate
  private key, or the token hash.
- Audit rows use the existing `audit_log`/`audit_outbox` pattern; cluster
  enrollment, rotation, revocation, removal, maintenance, placement override,
  fences, lease takeovers, and overrides are audited (per the owning ADR).
- A refusal is logged once at the decision point with its `code`; do not log
  the same refusal again in the caller with a different spelling.

## Validating changes

```bash
promtool check rules monitoring/rules/chv.yml
./scripts/check-metric-labels.sh
```

Both run in CI. A new alert that references a metric or label outside
`chv-observability`'s dictionary fails the label gate, which is intentional.

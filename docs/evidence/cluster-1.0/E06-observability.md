# E06 — cluster observability baseline

**Status:** local verification complete; scrape/KVM lanes not run in this
environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E06](../../plans/epics/cluster-1.0/E06-observability.md)
**Capability claim:** none. This is the observability baseline later epics prove
their SLOs against; it does not satisfy an SLO by itself.

## Environment

| Field | Value |
|---|---|
| Source | this branch, stacked on the cluster-1.0 docs branch |
| OS | Linux (container host) |
| Rust | workspace `rust-toolchain.toml` pin |
| Prometheus tooling | `promtool` (local) |
| CP + 3-node / 5-node | not available in this environment |

## 1. Metric dictionary (single source of truth)

`crates/chv-observability/src/cluster_metrics.rs` declares every metric from the
seven cluster contracts: name, kind, label keys, and histogram buckets. The
D-CL12 five are asserted verbatim.

```bash
cargo test -p chv-observability --features http-metrics
# 26 passed
```

The tests that matter here:

| Test | Proves |
|---|---|
| `d_cl12_canonical_five_are_verbatim` | the five normative names/kinds/labels are exact |
| `every_declared_name_is_unique_and_prefixed` | no duplicate and no non-`chv_` name |
| `label_keys_are_unique_and_non_empty` | no duplicate/empty label keys |
| `only_histograms_carry_buckets_and_they_ascend` | counters/gauges have no buckets; histograms have positive ascending buckets |
| `blackout_buckets_include_the_slo_boundary` | 5 s is a real bucket boundary |
| `all_contract_families_are_covered` | every contract family has its full count |
| `validate_labels_*` | emitters/rules can be checked against the dictionary |

D-CL12 fixes the cluster migration metric set to `chv_migration_total`,
`chv_migration_preflight_refusal_total`, and `chv_migration_blackout_seconds`
(plus the lease/quorum names). The legacy pre-copy
`chv_migration_duration_seconds` (`vm_id`, `outcome`) is intentionally **not**
in the dictionary; it keeps its own labels until the pre-copy path is retired,
and the source note says so.

Histogram buckets are registered in the recorder from the same table, so a
histogram added without buckets fails the dictionary test instead of silently
exporting as a summary.

## 2. Emitters

`crates/chv-controlplane-service/src/cluster_metrics.rs`, called from the
orchestrator tick (the same tick that already emits `chv_vms_total` and
`chv_nodes_ready`):

| Metric | Source | Notes |
|---|---|---|
| `chv_cluster_nodes{state,health}` | `nodes` ⟕ `node_observed_state` | `health` is the derived vocabulary (`healthy`/`suspect`/`unreachable`/`unknown`); zero-filled over `NodeState::ALL` + `Unknown` × 4 so a node leaving a pair does not leave a stale gauge |
| `chv_cluster_node_last_seen_age_seconds{node_id}` | `node_observed_state.last_seen_at` (CP receipt time) | only nodes that have reported; never-seen nodes stay absent. Agent `observed_at` is never used: a wrong agent clock cannot fake freshness (spec §9.5) |
| `chv_cluster_schedulable_nodes` | `TenantReady` ∧ not `scheduling_paused` ∧ fresh (≤45 s) ∧ `health == healthy` | explicit health allowlist, fail closed on unknown values; capacity/affinity is E05 |
| `chv_cluster_metrics_collection_success` | emitter query result | `1` on a successful read, `0` on a query/early-return failure; paired with `ClusterMetricsCollectionFailing` |
| `chv_cluster_quorum_state{state="not_applicable"}` | constant | single active CP (ADR-011); E12 replaces with a real voter set |

Departed state/health pairs and node ids are explicitly rewritten to zero on
the next snapshot (the recorder has no delete API), so a removed node cannot
keep a frozen age or a phantom state sample.

Queries run against the same rows convergence and placement use; a query error
is logged, sets the collection gauge to 0, and never fails the reconcile tick.
Storage, network, migration, and HA families are declared but not emitted — no
observer exists until E07/E03/E09/E12, and a fabricated zero is worse than an
absent series (epic §6).

`chv_lease_renewal_failures_total{class}` is declared by D-CL12 but intentionally
not emitted in E06: lease renewal belongs to E07/E09, and a zero would claim a
lease system that does not exist yet. The dictionary test still pins its exact
name and labels so the owning epic cannot drift.

```bash
cargo test -p chv-controlplane-service --lib cluster_metrics::
# 10 passed
```

The suite includes a real migrated-SQLite integration test: it applies every
migration, seeds fresh/stale/paused/degraded/unreachable/never-seen nodes,
calls the loader, and asserts receipt-time freshness, derived health, and
schedulability. A second test runs `emit_cluster_metrics` against the migrated
database under a recorder and renders all five families (`nodes`, age,
schedulable, collection-success, quorum) with representative values. Two
failure-path tests assert the loader errors on an unmigrated schema and that a
failed collection sets the collection gauge to 0.

## 3. Health endpoint

`GET /v1/cluster/health` and `GET /v1/nodes/{node_id}/health` now carry
evidence age and refuse to promote stale evidence:

- Node evidence whose **control-plane receipt** (`last_seen_at`) is older than
  45 s → `health: "unknown"`, `stale: true`, `age_seconds: <n>`, with
  `health_raw` retaining the stored value. The agent's `observed_at` is
  returned as observation/skew data and never decides freshness.
- Fleet aggregate: `status` keeps the legacy lowercase vocabulary but a single
  unknown/stale node now makes the fleet `degraded` (previously only all-unknown
  did). New contract-shaped fields: `cluster` (the worst dimension),
  `age_seconds`, `stale_nodes`, `dimensions`, and `quorum`
  (`NotApplicable`). Existing fields are unchanged.
- `dimensions` always includes `control_plane`, `nodes`, `storage`, `network`,
  and `migrations`. Until their observers land, the last three are explicit
  `Unknown` dimensions with a null age, and the aggregate is never promoted
  above `Unknown` on their account (chv-cluster-api-v1 §3.7). Omitting them
  would let a healthy node fleet look `Healthy` while half the contract
  dimensions were unobserved.
- An unparseable receipt timestamp fails closed as stale/unknown; a future
  receipt timestamp clamps to age 0 rather than producing a negative age.

```bash
cargo test -p chv-webui-bff --lib health::
# 10 passed
cargo test -p chv-webui-bff --test health_routes
# 10 passed
```

The integration tests seed a stale node (300 s receipt age) and assert
`degraded` / `Degraded`, `stale_nodes: 1`, `age_seconds ≥ 290`, and per-node
`health: "unknown"`, `stale: true`. A clock-skew test proves freshness follows
receipt time: an agent an hour behind with a current receipt is healthy, while
an agent an hour ahead with a 300 s-old receipt is stale. Another test proves
a healthy node fleet still reports `cluster: "Unknown"` while storage/network/
migration observers are absent.

## 4. Alerts

`monitoring/rules/chv.yml` gains `chv.cluster.node_freshness`:

- `ClusterNodeEvidenceStale` — `chv_cluster_node_last_seen_age_seconds > 45`
  for 1 m.
- `ClusterMetricsAbsent` — `absent(chv_cluster_nodes)` for 10 m; no data is not
  healthy.
- `ClusterMetricsCollectionFailing` — `chv_cluster_metrics_collection_success
  == 0` for 5 m; the scrape is alive but the collector query failed, so the
  previous samples are frozen.

Alerts for export/migration/lease/quorum/fence/backup are catalogued in
[`docs/operations/cluster-alerts.md`](../../operations/cluster-alerts.md) with
their owning epic. They are not added before their emitter, because a rule over
a series nothing produces is dead on arrival — the failure the label gate
exists to prevent.

```bash
promtool check rules monitoring/rules/chv.yml
# SUCCESS: 15 rules found
./scripts/check-metric-labels.sh
# check-metric-labels: OK - 9 rule label-refs across 69 emitted metrics align.
```

## 5. Conventions and query set

[`docs/operations/cluster-alerts.md`](../../operations/cluster-alerts.md)
records the field conventions (`node_id`, `operation_id`, `code`,
`placement_generation`), the audit expectations, the `45 s` bound in its three
locations, and the baseline PromQL query set.

## Not run

- Scrape transcript from a live control plane with a real agent: this
  environment has no separate hosts and the container has no systemd-managed
  stack. The emitters are covered by unit tests, including a real
  migrated-SQLite integration test for the loader/query, and compile-time
  checks; the first E02 lane should capture a `curl /metrics` transcript.
- 3-node cardinality lane and 5-node stop-reporting lane: require the
  self-hosted `chv-kvm` runner (`kvm-test` label).
- Alert firing transcript: requires Prometheus with the rule file loaded and a
  live scrape (same runner).
- Dashboards: the documented query set is the baseline; a rendered dashboard is
  E13 evidence, not an E06 claim.

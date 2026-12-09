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
| `chv_cluster_nodes{state,health}` | `nodes` ⟕ `node_observed_state` | `health` is the named shared derivation (`healthy`/`suspect`/`unreachable`/`unknown`); zero-filled over `NodeState::ALL` + `Unknown` × 4 so a node leaving a pair does not leave a stale gauge |
| `chv_cluster_node_last_seen_age_seconds{node_id}` | `node_observed_state.last_seen_at` (CP receipt time) | every enrolled node; a node that never reported renders the stale bound + 1 so missing evidence fails closed instead of looking fresh. Agent `observed_at` is never used: a wrong agent clock cannot fake freshness (spec §9.5) |
| `chv_cluster_node_present{node_id}` | `nodes` existence | `1` while the row exists, `0` after removal: the recorder has no delete API, so the tombstone keeps a departed node from rendering a frozen fresh age |
| `chv_cluster_schedulable_nodes` | observed **and desired** `TenantReady` ∧ not `scheduling_paused` ∧ heartbeat ≤ 15 s ∧ inventory ≤ 45 s ∧ derived `healthy` | same predicate placement and `Orchestrator::require_node_schedulable` call; a drain/maintenance intent blocks before the agent acks it; capacity/affinity is E05 |
| `chv_cluster_metrics_collection_success` | emitter query result | `1` on a successful read, `0` on a query/early-return failure; paired with `ClusterMetricsCollectionFailing` |
| `chv_cluster_quorum_state{state="not_applicable"}` | constant | single active CP (ADR-011); E12 replaces with a real voter set |

Departed state/health pairs are zeroed and node ids are tombstoned
(`chv_cluster_node_present = 0`) on the next snapshot, so a removed node cannot
keep a frozen age, a phantom state sample, or keep the stale alert firing.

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
# 11 passed
```

The suite includes a real migrated-SQLite integration test: it applies every
migration, seeds fresh/stale/paused/degraded/unreachable/never-seen nodes,
calls the loader, and asserts receipt-time freshness, derived health, and
schedulability. A second test runs `emit_cluster_metrics` against the migrated
database under a recorder and renders the families (`nodes`, age, presence,
schedulable, collection-success, quorum) with representative values. Two
failure-path tests assert the loader errors on an unmigrated schema and that a
failed collection sets the collection gauge to 0. Boundary tests pin D-CL3
strict `>` at 15 s and 30 s, the 45 s inventory bound, the never-observed
fail-closed age, and the presence tombstone.

## 3. Health endpoint

`GET /v1/cluster/health` and `GET /v1/nodes/{node_id}/health` now carry
evidence age and refuse to promote stale evidence:

- Health follows **D-CL3** on the control-plane receipt clock
  (`last_seen_at`): `> 15 s` is `degraded`, `> 30 s` is `unreachable`, and an
  `Unreachable` lifecycle/health overlay wins immediately (strict `>`, so the
  exact boundary is still the better state). `health_raw` retains the stored
  agent value; the agent's `observed_at` is returned as skew data and never
  decides freshness.
- Inventory is part of health, not just schedulability: a missing report or
  one older than **45 s** (`inventory.stale_after`, spec §8.4) is `suspect`
  (`degraded` on the operator surface). `stale: true` and the `stale_nodes`
  aggregate keep that same 45 s flag, so a node can be heartbeat-suspect
  (16–30 s) without being stale in the capacity sense. The two clocks are
  deliberately distinct and both documented.
- A node with no observation is `unknown` but not `stale`; an unparseable
  receipt timestamp is `unknown` and `stale` (fail closed).
- Fleet aggregate: `status` keeps the legacy lowercase vocabulary
  (`healthy`/`degraded`/`warning`/`critical`/`unreachable`/`unknown`) and a
  single unknown, stale, or unreachable node makes the fleet `degraded`
  (previously only all-unknown did). New contract-shaped fields: `cluster`
  (the worst dimension),
  `age_seconds`, `stale_nodes`, `dimensions`, and `quorum`
  (`NotApplicable`). Existing fields are unchanged.
- `dimensions` always includes `control_plane`, `nodes`, `storage`, `network`,
  and `migrations`. Until their observers land, the last three are explicit
  `Unknown` dimensions with a null age, and the aggregate is never promoted
  above `Unknown` on their account (chv-cluster-api-v1 §3.7). Omitting them
  would let a healthy node fleet look `Healthy` while half the contract
  dimensions were unobserved.
- A future receipt timestamp clamps to age 0 rather than producing a negative
  age.

```bash
cargo test -p chv-webui-bff --lib handlers::health
# 14 passed
cargo test -p chv-webui-bff --test health_routes
# 11 passed
```

The integration tests seed a 300 s-old receipt and assert `degraded` /
`Degraded`, `unreachable: 1`, `stale_nodes: 1`, `age_seconds ≥ 290`, and
per-node `health: "unreachable"`, `stale: true`. A 20 s node proves the
suspect window: `degraded` with `stale_nodes: 0`. A clock-skew test proves
freshness follows receipt time: an agent an hour behind with a current receipt
is healthy, while an agent an hour ahead with a 300 s-old receipt is
`unreachable`. Another test proves a healthy node fleet still reports
`cluster: "Unknown"` while storage/network/migration observers are absent.

## 4. Alerts

`monitoring/rules/chv.yml` gains `chv.cluster.node_freshness`:

- `ClusterNodeEvidenceStale` — `chv_cluster_node_last_seen_age_seconds > 45`
  **and** `chv_cluster_node_present == 1` for 1 m, so a removed node's
  tombstoned series neither pages nor looks fresh.
- `ClusterMetricsAbsent` — `absent(chv_cluster_nodes)` for 10 m; no data is not
  healthy.
- `ClusterMetricsCollectionFailing` — `chv_cluster_metrics_collection_success
  == 0` for 5 m; the scrape is alive but the collector query failed, so the
  previous samples are frozen.
- `ControlPlaneReconcileStalled` — `increase(chv_cp_reconcile_ticks_total[5m])
  == 0` for 5 m; the tick itself stopped, so neither absence nor collection
  failure can catch the frozen samples.

Alerts for export/migration/lease/quorum/fence/backup are catalogued in
[`docs/operations/cluster-alerts.md`](../../operations/cluster-alerts.md) with
their owning epic. They are not added before their emitter, because a rule over
a series nothing produces is dead on arrival — the failure the label gate
exists to prevent.

```bash
promtool check rules monitoring/rules/chv.yml
# SUCCESS: 16 rules found
./scripts/check-metric-labels.sh
# check-metric-labels: self-test OK - 9 parser fixtures.
# check-metric-labels: OK - 36 rule metric/label-refs across 72 emitted metrics
#   and 44 dictionary families align.
```

The gate now resolves bare metric references (`increase(x[5m])`) and validates
them against `CLUSTER_METRICS`, so a rule that names a typo no emitter or
dictionary declares fails instead of silently never firing. Its `--self-test`
runs negative fixtures (unknown metric, undeclared label) before the real scan.

## 5. Conventions and query set

[`docs/operations/cluster-alerts.md`](../../operations/cluster-alerts.md)
records the field conventions (`node_id`, `operation_id`, `code`,
`placement_generation`), the audit expectations, the D-CL3 timeline and the
separate 45 s inventory bound, and the baseline PromQL query set.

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

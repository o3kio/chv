# E05 — inventory and placement primitives

**Status:** local verification complete; 3-node and 5-node KVM lanes not run in
this environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E05](../../plans/epics/cluster-1.0/E05-inventory-and-placement.md)
**Capability claim:** none. `least-allocated` is a documented tie-break, not a
general scheduler; HA restart placement is E12.

## Environment

| Field | Value |
|---|---|
| Source | this branch, branched from `d0105074` |
| OS | Linux container host |
| Rust | workspace `rust-toolchain.toml` pin |
| Database | SQLite in-memory through `run_migrations` |
| CP + 3-node / 5-node | not available in this environment |

## 1. Schema

`cmd/chv-controlplane/migrations/0073_inventory_and_placement.sql` adds:

- `vms.placement_generation` (default 0; create commits 1, every move bumps);
- `placement_decisions` (decision id, VM, operation, candidate list, chosen
  node, policy, inputs);
- `anti_affinity_groups` / `anti_affinity_members` (hard-only in v1, one group
  per VM via `PRIMARY KEY(vm_id)`);
- recreates the `live_vms` view so the new `vms` column is visible.

## 2. Predicate

`crates/chv-controlplane-store/src/placement.rs`:

| Rule | Implementation |
|---|---|
| schedulable | `TenantReady` ∧ ¬paused ∧ heartbeat ≤15 s ∧ inventory ≤45 s ∧ derived health `healthy` ∧ advertised capacity (D-CL3) |
| immutable target | observed **or desired** `Draining`, `Maintenance`, `Degraded`, `Failed`, `Unreachable` is not schedulable; the desired check blocks a placement before the agent acks a drain/maintenance intent |
| explicit | `policy=explicit` requires `node_id`; target must be schedulable |
| implicit | no policy and no node id: exactly one **schedulable** node, else `INVALID_ARGUMENT`; the count is taken before request-specific eligibility, so two schedulable nodes still require a choice when only one can serve the request |
| least-allocated | lowest committed vCPU ratio, then memory ratio, then `node_id` ascending |
| capacity | committed = `SUM` over `live_vms` using `COALESCE(vm_desired_state.target_node_id, vms.node_id)`; tombstones excluded; a live VM without a desired-state row fails placement closed instead of consuming zero |
| storage | `node_offers_storage_class` (fail open on unreported classes) |
| network | a requested `networks.network_class` is binding against a node's advertised list; an empty list means "legacy: bridge only", so a `bridge` network still places through a CP-first upgrade while `vlan-access`/a named uplink stay fail-closed until the agent advertises them (E03). The agent advertises `vlan-access`/`vlan-uplink:*` only when the host's read-only 8021q capability probe proves support; a probe failure advertises only `bridge`, so placement refuses VLAN requests and leaves legacy/non-VLAN bridge placement unaffected (#1398). An ambiguous network name that maps to different classes is a `400` rather than a silent drop |
| anti-affinity | hard; membership joined against `live_vms` so tombstoned VMs do not block |
| freshness | one predicate in `chv-controlplane-types::cluster`: D-CL3 heartbeat (suspect >15 s, unreachable >30 s, strict `>`) plus the 45 s inventory bound, also used by E06 observability and the orchestrator |

Every decision writes one `placement_decisions` row in the same transaction as
`vms` / `vm_desired_state` / `volumes` / `operations`; a refusal rolls back to
zero rows.

## 3. Commands and results

```bash
cargo test -p chv-controlplane-types --lib cluster::
cargo test -p chv-controlplane-store --lib placement::
cargo test -p chv-webui-bff --test vm_placement
cargo test -p chv-webui-bff
cargo test -p chvctl
cd ui && npm run check && npm test
```

Captured results:

| Command | Result |
|---|---|
| `chv-controlplane-types --lib cluster::` | 8 passed |
| `chv-controlplane-store --lib placement::` | 14 passed |
| `chv-webui-bff --test vm_placement` | 9 passed |
| `chv-webui-bff` (all integration binaries) | pass |
| `chvctl` contract | 54 passed |
| `ui` `svelte-check` | 0 errors, 0 warnings |
| `ui` vitest | 453 passed |

The integration rows that matter:

| Test | Proves |
|---|---|
| `multi_schedulable_without_node_is_invalid_argument` | >1 schedulable and no `node_id` → 400 `INVALID_ARGUMENT`, no journal |
| `single_schedulable_places_implicitly` | exactly one eligible node may place implicitly; generation starts at 1 |
| `least_allocated_picks_lowest_ratio_and_journals_the_decision` | vCPU ratio ordering and candidate audit evidence |
| `explicit_unschedulable_node_is_refused` | paused node → 409 `NODE_NOT_SCHEDULABLE`, no journal |
| `capacity_refusal_is_placement_unsatisfiable` | committed + requested > advertised → 409, no journal |
| `anti_affinity_refuses_before_journaling_and_records_membership` | group auto-created, same-node second member refused (`PLACEMENT_UNSATISFIABLE`), other node accepted |
| `node_list_projects_schedulability_and_committed_capacity` | BFF projection `schedulable` / `cpu_committed` / `cpu_free` |
| `least_allocated_breaks_ties_by_node_id` (store) | deterministic tie-break |
| `stale_inventory_is_not_a_placement_target` (store) | freshness bound |
| `drain_intent_blocks_placement_before_the_agent_acks` (store) | desired `Draining` refuses even while observed state is `TenantReady` |
| `implicit_requires_a_choice_even_when_only_one_node_is_eligible` (store) | the explicit-node rule counts schedulable nodes, not request-eligible ones |
| `an_advertised_network_list_is_binding_but_unreported_fails_open` (store) | unreported capabilities are unknown; an advertised list that lacks the class is refused |
| `live_vm_without_desired_state_still_consumes_capacity` (store) | missing desired row fails closed rather than overcommitting |
| `template_instantiation_obeys_explicit_node_requirement` | template clone uses the same placement contract as `POST /v1/vms` |
| `template_instantiation_refuses_a_draining_node_and_journals_the_decision` | template clone refuses a drain intent and records the decision |
| `compare_and_set_commits_exactly_once` (store) | one winner; second writer `STALE_GENERATION` |
| `committed_capacity_counts_live_vms_only` (store) | delete tombstones release capacity |
| `vm_create_placement_row` (chvctl) | CLI `--placement least-allocated` + `--anti-affinity-group` reach the journal; `explicit` without `--node` is refused client-side |
| `network_capabilities_withhold_vlan_when_8021q_support_is_unproven` (agent inventory) | gate on + declared uplinks still advertises only `bridge` when the shared 8021q probe reports false; disabled gate stays bridge-only |
| `probe_unproven_bridge_only_node_places_legacy_bridge_and_refuses_vlan` (store) | a probe-false `bridge`-only inventory shape still places legacy bridge while `vlan-access` stays refused; no non-VLAN placement regression |
| `probe_requires_alias_and_complete_dependency_closure_and_rejects_non_modules`, `probe_rejects_unconfined_module_paths_and_symlink_escape`, `probe_rejects_cmdline_and_all_modprobe_blocks_and_install_overrides`, `probe_supports_gzip_proc_config_builtin_vlan` (chv-common) | probe fails closed on missing/transitive dependencies or explicit closure metadata entries, `.sign`/unknown suffixes, absent/stale metadata, path/symlink escapes, `/proc/cmdline module_blacklist`, modprobe blacklist/install overrides (including `/etc/modprobe.conf` and `/usr/local/lib/modprobe.d`), and oversized gzip/plain configs, while accepting built-in `=y`; see E03 for full probe contract |
| `tagged_topology_refuses_unsupported_8021q_before_staging`, `recovery_refuses_tagged_topology_without_8021q_probe_before_executor`, `existing_tagged_topology_replay_succeeds_when_probe_false`, `bridge_only_and_untagged_access_topologies_accept_when_probe_false` (nwd) | nwd refuses new tagged/active-tagged recovery with typed `VLAN_UNSUPPORTED` before staging/host mutation, while existing tagged replay, bridge-only, and untagged accept paths remain unaffected; see E03 |

## 4. Projection and clients

- `GET /v1/nodes` items now carry `schedulable` and a `placement` object
  (`derived_health`, evidence/inventory ages, `cpu_threads`, `memory_bytes`,
  committed/free, storage classes, network capabilities, labels).
  `chvctl node list` surfaces `schedulable`; `chvctl node get` prints the
  full projection.
- `chvctl vm create` gained `--placement explicit|least-allocated` and
  `--anti-affinity-group`.
- The WebUI create modal loads nodes, defaults to automatic least-allocated,
  and offers only schedulable nodes for an explicit pin; the review step shows
  the choice.
- Live-migration completion compares `vms.placement_generation` against the
  value observed at migration start, updates `vms.node_id`, and bumps the
  generation in the same transaction as `vm_desired_state.target_node_id`.
  A concurrent placement wins and the stale completion is refused.
- Template instantiation (`POST /v1/vm-templates/{id}/clone`) resolves through
  the same predicate, records a `placement_decisions` row, and starts at
  generation 1.

## Not run

- 3-node lane: fill a node, assert least-allocated picks the intended target on
  real KVM.
- 5-node lane: anti-affinity across five nodes and a node losing
  schedulability mid-flight.
- Concurrency on a real multi-client CP proxy (the store test uses one
  connection and pins the compare-and-set semantics).

These lanes require the self-hosted KVM runner and real hosts; they remain open
under E05 and are listed in the epic's test plan.

## Known gaps

- Placement now emits `chv_cluster_placement_decisions_total{policy,result}`
  and `chv_cluster_placement_refusals_total{code}` through the same metrics
  facade/registry the control plane scrapes; the durable
  `placement_decisions` row remains the per-decision audit source.
- The agent now advertises real `network_capabilities` when `network.vlan` is
  enabled, uplinks are declared, and `chv_common::vlan_support` proves the
  running host kernel can realize 8021q VLAN links (`vlan-access`,
  `vlan-uplink:<name>`, and `vlan-uplink:<name>:mtu=<n>`); with the gate off
  the list stays empty and a request that names a non-null network class is
  still refused. With the gate on but probe support unproven (including
  `CONFIG_VLAN_8021Q=m` without loadable module metadata/closure and explicit
  `modules.dep` entries, `.ko.sign`, path escapes, `/proc/cmdline
  module_blacklist`, modprobe blacklist or any `install 8021q` override,
  oversized config, or stale/missing metadata), only `bridge` is advertised and
  VLAN placement is refused fail-closed.
  Default networks carry a null class and are unaffected. The probe is static
  and read-only in the agent/nwd mount namespace; container or minimal-host
  deployments must expose the matching host `/lib/modules` and config (or
  `/proc/config.gz`) or modular VLAN support fails closed. Targeted review-fix
  tests are listed in E03 §2/§3; they are not a production or multi-node
  qualification claim and do not replace the unrun 3-node/5-node lanes above.

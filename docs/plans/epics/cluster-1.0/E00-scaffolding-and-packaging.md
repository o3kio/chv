---
title: "E00 — Cluster program scaffolding, feature flags, and packaging split"
labels:
  - p1
  - pre-production
program: cluster-1.0
wave: 0
depends_on: []
---

## 1. Summary

Stand up the program scaffolding every later epic builds on: OFF-by-default
feature flags, the cluster config schema, the `chv-node` / `chv-controlplane`
packaging split (ADR-029 P2.1), the contract/ADR index, and the evidence
directory. No cluster capability is delivered here; this epic makes the
program buildable, installable, and gated.

## 2. Goal

A single-host install and a clean checkout build the workspace with every
cluster feature disabled, and an operator can enable a feature flag that is
still fenced with a typed refusal rather than a silent no-op.

## 3. Scope

- Add `cluster.enabled`, `migration.live.enabled`, `storage.nfs.enabled`,
  `network.vlan.enabled`, `ha.enabled`, `backup.enabled` to
  `crates/chv-config/src/lib.rs`; all default `false`.
- Validate `deployment.topology = single-host | multi-host` and refuse an
  unsupported value at startup.
- Split packaging so `chv-node` does not hard-depend on `chv-controlplane`
  (ADR-029 P2.1), without changing current single-host behaviour.
- Create `docs/evidence/cluster-1.0/` and an `INDEX.md` listing the evidence
  each later epic must add.
- Publish the contract index and the ADR 030–036 cross-reference table.

## 4. Non-goals

- No node enrollment, no cluster API, no placement.
- No migration, storage, network, HA, or backup implementation.
- No new proto messages; this epic may add additive config fields only.
- No change to ADR-011 (single active control plane).

## 5. Dependencies

- None. E00 is the root of the program graph.
- Must land before E01 and the Wave 3/4 epics can enable anything.

## 6. Design

Feature gating is a two-level model: a config flag decides whether a route is
registered, and a capability token (compatibility matrix) decides whether a
node may execute. A disabled feature MUST return `FEATURE_DISABLED` (HTTP
501, gRPC `UNIMPLEMENTED`) — never a 404 that looks like a routing bug and
never a permissive default.

`deployment.topology` is validated once at boot; a `multi-host` value with a
unix-only agent listener is `TOPOLOGY_MISMATCH` (ADR-029 §7).

### Files and crates

- `crates/chv-config/src/lib.rs` — flag parsing and validation.
- `cmd/chv-controlplane/src/bootstrap.rs` — topology check, config wiring.
- `cmd/chv-agent/src/main.rs` — flag surface for node-local features.
- `packaging/nfpm/chv-node.yaml`, `packaging/nfpm/chv-controlplane.yaml` —
  dependency split.
- `scripts/install.sh` — role selection (`--role controlplane|node`).
- `docs/examples/compat.toml` — feature-token rows (schema owned by E10).
- `proposed: docs/evidence/cluster-1.0/INDEX.md` — evidence registry.

## 7. Work breakdown

1. Add flags + typed `ConfigError` variants; unit-test defaults and parsing.
2. Add the startup topology check and its refusal path.
3. Split nfpm packaging and adjust `scripts/install.sh` role logic.
4. Create the evidence directory and the index with one row per epic.
5. Add a contract/ADR index page under `docs/specs/contracts/README.md`
   (`proposed:` file) linking the cluster contracts.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `CONFIG_INVALID` | Unknown flag, bad type, or missing required value | `InvalidArgument`, 400 |
| `FEATURE_DISABLED` | Route or operation reached while its flag is off | `Unimplemented`, 501 |
| `TOPOLOGY_MISMATCH` | `multi-host` declared with an incompatible listener | `InvalidArgument`, 409 |

All three are terminal at startup or per request; none may be downgraded to a
warning. Errors use `chv-errors`, never `panic!` or `unwrap` in service code.

## 9. Tests and evidence

- Unit: config parse matrix (each flag on/off, bad values, topology values).
- Integration: control plane boots with flags off and refuses each fenced
  route with `FEATURE_DISABLED`; boots with an invalid topology and exits
  non-zero with `TOPOLOGY_MISMATCH`.
- 3-node lane: `make integration-kvm-packages` installs `chv-node` on a host
  without `chv-controlplane` and the agent starts.
- 5-node lane: packaging install is repeated at 5 nodes to prove no
  control-plane dependency leaks in.
- Evidence (proposed): `docs/evidence/cluster-1.0/E00-scaffolding.md` with
  build logs, install transcripts, and the flag matrix.

## 10. Risks and rollback

- Risk: a flag defaulting to `true` silently changes single-host behaviour.
  Mitigation: defaults asserted in a unit test and reviewed in the PR.
- Risk: packaging split breaks the current dev-install. Mitigation:
  `make dev-install` is part of the acceptance check; rollback is reverting
  the nfpm dependency edge only.

## 11. References

- `docs/specs/adr/029-multi-host-dispatch.md` (P2.1 packaging split)
- `docs/specs/adr/030-cluster-topology-and-control-plane-availability.md`
- `docs/specs/contracts/chv-cluster-api-v1.md` (§7 topology, §8 security)
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (§3.3 tokens)
- `docs/specs/cluster/cluster-control-plane-spec.md`
- `docs/plans/2026-12-08-chv-cluster-program-brief.md` (§6 Wave 0, §9 DoD)

**No capability claim.** Until E13 records qualification evidence, no document,
UI string, or release note may describe the cluster as production-capable; the
flags stay off by default.

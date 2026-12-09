# E00 — cluster scaffolding, feature flags, and packaging split

**Status:** local verification complete; package/KVM lanes not run in this
environment (see “Not run”).
**Program:** `cluster-1.0`
**Epic:** [E00](../../plans/epics/cluster-1.0/E00-scaffolding-and-packaging.md)
**Capability claim:** none. Flags stay off; this evidence proves the gates, not
cluster operation.

## Environment

| Field | Value |
|---|---|
| Source | this branch, based on `main` @ the docs PR merge |
| OS | Linux (container host) |
| Rust | workspace `rust-toolchain.toml` pin |
| NFS / 3-node / 5-node | not available in this environment |

## 1. Feature-gate matrix

All six gates default to `false` and parse when explicitly enabled. The test
also asserts `deployment.topology` defaults to `single-host` and that the
`[agent.grpc]` declaration is absent by default.

Commands:

```bash
cargo test -p chv-config -p chv-errors
cargo test -p chv-webui-bff --lib error::
```

Observed: `48 passed` (`chv-config`), `4 passed` (`chv-errors`), `3 passed`
(`chv-webui-bff` error mapping). The relevant tests are:

| Test | Proves |
|---|---|
| `cluster_feature_gates_default_off` | every gate is off by default on CP, agent, stord, and nwd |
| `cluster_feature_gates_parse_when_enabled` | `[cluster]`, `[storage.nfs]`, `[network.vlan]`, `[ha]`, `[backup]`, `[migration.live]` parse |
| `agent_cluster_feature_gates_parse_when_enabled` | the same gates on the node, plus `[agent.grpc]` |
| `unknown_topology_is_a_parse_error` | `deployment.topology` is an enum, not a free string |
| `feature_gate_refuses_when_disabled` | disabled features produce `FeatureDisabled`, not a silent no-op |
| `multi_host_control_plane_requires_non_loopback_bind` | multi-host + loopback CP gRPC is `TOPOLOGY_MISMATCH` |
| `single_host_refuses_agent_grpc_and_multi_host_requires_it` | the node half of the declaration is enforced |
| `agent_grpc_rejects_wildcard_and_bad_advertise_addresses` | wildcard, loopback, unspecified, link-local, and multicast advertise addresses are refused |
| `control_plane_loader_refuses_topology_mismatch` | the startup loader returns `TopologyMismatch` |
| `agent_loader_refuses_multi_host_without_grpc_block` | the agent startup loader returns `TopologyMismatch` |
| `feature_disabled_preserves_its_code_and_maps_to_unimplemented` | `FEATURE_DISABLED` → gRPC `UNIMPLEMENTED` |
| `topology_mismatch_preserves_its_code_and_maps_to_invalid_argument` | `TOPOLOGY_MISMATCH` → gRPC `INVALID_ARGUMENT` |
| `feature_disabled_renders_http_501_with_its_code` | BFF maps a disabled feature to HTTP 501 / `FEATURE_DISABLED` |
| `topology_mismatch_renders_http_409` | BFF maps a topology mismatch to HTTP 409 / `TOPOLOGY_MISMATCH` |

The startup refusal is also proven against the real binary:

```bash
cargo test -p chv-controlplane --test config_topology
# control_plane_exits_non_zero_on_multi_host_with_loopback_grpc_bind ... ok
```

The test writes a config that passes every other loader check (only the
topology pairing is wrong), runs `chv-controlplane <config>`, and asserts a
non-zero exit with `TopologyMismatch` and `multi-host` on stderr. It exercises
argument parsing, config loading, and the error return path, not just the
loader function.

No cluster HTTP route exists yet, so there is no route-level 501 test to run.
The typed refusal path is exercised at the error boundary; the route that uses
it lands with the feature epic that registers it.

## 2. Packaging split

`packaging/nfpm/chv-node.yaml` no longer depends on `chv-controlplane` in the
base, deb, or rpm sections. `wireguard-tools` remains a deb hard dependency and
an rpm recommendation (unchanged EPEL rationale).

Static parse check:

```text
depends top-level: None
deb depends: ['wireguard-tools']
rpm depends: None
```

This is the dependency-edge check, not an install transcript. The package
smoke lanes (`make package-smoke-deb`, `make package-smoke-rpm`) install
`chvctl`, `chv-controlplane`, and `chv-node` explicitly and therefore still
cover the single-host shape.

### 2.1 Installer role gate

`scripts/install.sh` now parses `--role=all-in-one|control-plane|node`
(`INSTALL_CHV_ROLE` is the environment equivalent) and refuses unknown
arguments and unknown role values with exit 2. `all-in-one` stays the default
and is the only role that installs today: `control-plane` and `node` fail
closed with a message pointing at E01 (authenticated transport) and E02
(enrollment + role-aware install).

Refusing is the deliberate choice. A node-only install without an authenticated
transport has nothing to enroll with, and a control plane without node
listeners can manage no node; silently installing the all-in-one shape under a
different name would produce a host that looks configured for a role it cannot
perform. The flag surface lands now so E02 changes behaviour, not syntax.

```bash
./tests/scripts/install-role-negative.sh
# install role negative test passed.
```

The test also sources the installer with no arguments and asserts the default
role is `all-in-one`. All refusal cases exit during argument parsing, before
any host mutation.

## 3. Contract and evidence indexes

- [`docs/specs/contracts/README.md`](../../specs/contracts/README.md) lists the
  existing contracts, the seven cluster-1.0 contracts, the ADR 030–036
  cross-reference, and the canonical-decision precedence rule.
- [`docs/evidence/cluster-1.0/INDEX.md`](INDEX.md) lists the required evidence
  per epic and its lane.

## Not run

- 3-node and 5-node package install lanes: this environment has no separate
  kernels/hosts. They require the self-hosted `chv-kvm` runner with the
  `kvm-test` label and are owned by the E00/E02 package lanes. The required
  evidence is "`chv-node` installs and `chv-agent` starts on a host without
  `chv-controlplane`", which needs that lane.
- `make dev-install`: cannot run in this container (no systemd). The dependency
  edge is removed without changing the single-host package set, so the
  all-in-one install remains the tested shape until E02 implements the
  node/control-plane roles.
- `docs/examples/compat.toml` feature-token rows: the token schema is owned by
  E10 (ADR-035). E00 does not invent rows ahead of that schema.

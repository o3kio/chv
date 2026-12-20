![CHV — Cloud Hypervisor Virtualization](docs/assets/readme/chv-wordmark.svg)

**Control plane for Cloud Hypervisor.** Run KVM-based virtual machines on the
Linux host you control — lifecycle, serial console, storage, networking, and
topology design from one Web UI and API.

[![CI](https://github.com/o3kio/chv/actions/workflows/ci.yml/badge.svg)](https://github.com/o3kio/chv/actions/workflows/ci.yml)
[![Latest tag](https://img.shields.io/github/v/release/o3kio/chv?include_prereleases&label=latest%20tag)](https://github.com/o3kio/chv/releases)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

**Technical Preview** · [Release status](docs/release/current-status.md) · [Quick start](#quick-start) · [Documentation](#documentation) · [Architecture](docs/ARCHITECTURE.md)

![CHV dashboard: fleet summary with one reporting host, three of five workloads running, and a live topology canvas linking the host to web, API, database, cache, and batch workloads](docs/assets/readme/dashboard-dark.png)

*Demo environment with example data. CHV's qualified deployment envelope remains
single-host; this image does not imply qualified or supported multi-host
operation. [Capture provenance](docs/assets/readme/PROVENANCE.md).*

## Why CHV

- **Run Cloud Hypervisor VMs from one control plane.** Create, start, stop, and
  inspect workloads without hand-writing VMM commands or per-VM scripts.
- **Design the topology before you apply it.** Start from a seeded topology,
  validate it, and work through plan and drift views in the Architecture
  Designer.
- **Operate the stack from one place.** VM lifecycle, serial console, storage,
  networking, tasks, events, and alerts share one UI and one API.

## Take a look

### Fleet and workload lifecycle

![CHV VM detail page for api-01: Running state, desired and observed state, 1 vCPU, 512 MiB RAM, and resource overview](docs/assets/readme/vm-detail-dark.png)

The VM detail view combines desired and observed power state, resource
allocation, and recent tasks so an operator can see what the control plane asked
for and what the host reports. Health stays `Unknown` until agent-side health
reporting lands.

### Topology designer

![CHV Architecture Designer showing the Production Web Tier draft with host, network, datastore, image, template, and instance nodes](docs/assets/readme/architectures-dark.png)

Build a topology from hosts, networks, datastores, images, templates, and
instances. Starter topologies are seeded by the control plane, so the designer
is useful before any workload exists. Validation, fleet check, plan, and drift
are separate views over the same design.

### Serial console

![CHV serial console for api-01 connected and showing the Ubuntu login prompt](docs/assets/readme/vm-console-dark.png)

Open the guest serial console from the VM page. The browser connects through
the same HTTP proxy edge that fronts the Web UI; the console is not a mock
terminal.

## How it works

![CHV runtime shape: browser to control plane to node agent, with Cloud Hypervisor, chv-stord, and chv-nwd on the host](docs/assets/readme/architecture-diagram.svg)

The browser talks to `chv-controlplane`, which owns desired state, the lifecycle
journal, node enrollment, and the BFF API. On the host, `chv-agent` owns Cloud
Hypervisor, the serial console, and observed state; `chv-stord` owns volumes and
`chv-nwd` owns networks. The qualified deployment envelope is one host with the
control plane and agent co-located. Remote control-plane-to-agent transport over
mTLS is implemented for explicitly configured multi-host topologies and
lab-exercised on nested KVM, but it is **code-supported, not qualified or
supported** (ADR-029; [E01 evidence](docs/evidence/cluster-1.0/2026-12-15-e01-three-node-transport.md)).

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for data flow, boundaries, and
the component specifications.

## Quick start

One Ubuntu 24.04 x86_64/amd64 host with a working `/dev/kvm`, root access,
`bash`, the documented ports free, and outbound HTTPS. The qualified all-in-one
path takes about 10–15 minutes.

<!-- BEGIN GENERATED: readme-install-pin -->
```bash
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.23 bash -s
```
<!-- END GENERATED: readme-install-pin -->

Open `https://<host-ip>/` (trust `/etc/chv/certs/ca.crt` or supply
`INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`; `:80` redirects to HTTPS, and
plaintext requires `INSTALL_CHV_PLAINTEXT_HTTP=1`) and read the bootstrap admin
password on the host:

```bash
sudo cat /etc/chv/initial_admin_password
```

<!-- BEGIN GENERATED: readme-pin-note -->
**Why pin the version?** The pin avoids depending on whatever
`releases/latest` currently resolves to. `v0.3.0` is the last stable release
documented in the [current release status](docs/release/current-status.md), but
it predates the binary-served Web UI and the proxy-only nginx TLS edge shape.
`v0.4.0-rc.23` is the latest **published** candidate (2026-12-18), but it is
**not qualified, Stage C open**. Pin it only when you need the latest
published artifact. It is an unqualified pre-release: the exact-tag real-KVM 6/6 and fresh-host 4/4 lanes passed on rc.23, and a clean install of the published artifact opened its Stage C window at 2026-12-18T15:00:19Z (day 1 recorded); no completed window or qualification is claimed. The lanes ran on an isolated nested-KVM guest (fresh-host uses systemd-nspawn on that guest), and the clean install ran on the nested-KVM test host `dev`; none is bare-metal or field qualification evidence. `v0.4.0-rc.24` has not been cut.
Check the status page before changing the pin.
<!-- END GENERATED: readme-pin-note -->

The full prerequisites, verification steps, and teardown are in the
[installation quickstart](docs/install/quickstart.md). Every installer flag and
environment variable is in the [installer reference](docs/install/installer-reference.md).

## Scope and status

<!-- BEGIN GENERATED: readme-status-table -->
| Dimension | Current state |
|---|---|
| Status | **Technical Preview.** Latest published candidate: `v0.4.0-rc.23` (published 2026-12-18; **not qualified, Stage C open**). Last stable release documented: `v0.3.0`. Stable `v0.4.0` is not tagged and `v0.4.0-rc.24` is not cut. |
| Deployment | Qualified path: one Linux host. Ubuntu 24.04 x86_64/amd64 is qualified; Ubuntu 22.04 amd64 is build-supported. arm64 is not supported. |
| Hypervisor | Cloud Hypervisor v53.0, with KVM and `/dev/kvm`. |
| Networking | One seeded network on `10.200.0.0/24` by default, on the single-host CHV-owned bridge/tap profile. `chv-nwd` owns topology; the agent reports network runtime/health into `network_observed_state` ([#794](https://github.com/o3kio/chv/issues/794), fixed by [#829](https://github.com/o3kio/chv/pull/829)). Core-managed generation acknowledgement remains a separate convergence boundary; VLAN and multi-host fabric are outside the qualified profile. |
| Unsupported / not claimed | Multi-host transport is **code-supported and lab-exercised**, but multi-host operation is **not qualified or supported**; automatic control-plane HA/failover, live/concurrent-write migration, and tenant-data backup/restore are not implemented. Active-passive control-plane SQLite replication with manual fenced promotion is design-only (ADR-051/E14). Pause-first stop-the-world maintenance migration is the only operator-facing mode; tenant backup/restore is hard-fenced with `501 NOT_IMPLEMENTED`. |
| Support matrix | **[v0.4.0-rc.23 support matrix](docs/release/v0.4.0-rc.23-support-matrix.md)** — the current artifact-specific matrix. It describes the rc.23 artifact only: the published successor carrying #1104 and the #1100 qualification-harness corrections via #1105. Its exact-tag real-KVM 6/6 and fresh-host 4/4 lanes passed on the immutable tag, and a clean install opened its Stage C window on 2026-12-18 (day 1 recorded), but the window is not complete, so rc.23 cannot supply qualification yet. rc.22 remains non-qualifying; rc.20 and rc.21 are blocked. No evidence transfers between candidates. None is a qualification. |
<!-- END GENERATED: readme-status-table -->

The supported envelope and its exclusions are defined in
[`docs/DEPLOYMENT-ARCHITECTURE.md` §7](docs/DEPLOYMENT-ARCHITECTURE.md#7-supported-envelope).
Security assumptions and operator responsibilities are in the
[security-provisioning model](docs/DEPLOYMENT-ARCHITECTURE.md#4-security-provisioning-model)
and the [operations runbook](docs/OPERATIONS.md). Report vulnerabilities through
[`SECURITY.md`](SECURITY.md).

## Documentation

**Install**

- [Installation quickstart](docs/install/quickstart.md) — one host, one command.
- [Install path overview](docs/install/README.md) — compare all-in-one, quick
  install, packages, and offline tarball.
- [Installer reference](docs/install/installer-reference.md) — flags, paths,
  trust checks, and overrides.

**Operate**

- [Operations runbook](docs/OPERATIONS.md) — day-2 tasks, monitoring, and
  troubleshooting.
- [Observability contract](docs/OBSERVABILITY.md) — metrics, SLIs/SLOs, logs,
  and alerts.

**Design**

- [Architecture](docs/ARCHITECTURE.md) — system shape, data flow, and
  boundaries.
- [Architecture Decision Records](docs/specs/adr/) — the invariants behind the
  agent, storage, network, and control-plane split.
- [WebUI UX qualification gallery](docs/evidence/webui-ux/gallery.md) — actual
  light/dark and desktop/mobile captures from the mocked deterministic
  qualification fixture; not production, human-usability, WCAG, or
  color-contrast qualification.

**Contribute**

- [Contributing](CONTRIBUTING.md) — development setup, code style, and the PR
  workflow.

## Build from source

Prerequisites: the pinned Rust toolchain (installed automatically by
[rustup](https://rustup.rs/)), Node.js 22.17+, npm, and `protobuf-compiler`.

```bash
# Rust workspace (regenerates gen/rust from proto/)
cargo build --workspace

# Web UI
cd ui && npm install && npm run build
```

Run the local release checks with `make check` (formatting, clippy, workspace
tests, release build, CLI version, and hosting templates), or see
[`CONTRIBUTING.md`](CONTRIBUTING.md) for the full test matrix, doctests, UI
build, and release packaging.

## Contributing, security, and license

- Read [`CONTRIBUTING.md`](CONTRIBUTING.md) before opening a pull request.
- Report vulnerabilities through the process in [`SECURITY.md`](SECURITY.md).
- Participation is governed by the [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
- CHV is licensed under the [Apache License 2.0](LICENSE).
- Project site: [cellhv.com](https://cellhv.com?utm_source=github&utm_medium=readme).

Rust is the active backend and control-plane language. New backend work belongs
in the Rust workspace (`cmd/`, `crates/`, `gen/rust/`), driven by the proto
contracts in `proto/` and the specs in `docs/specs/`.

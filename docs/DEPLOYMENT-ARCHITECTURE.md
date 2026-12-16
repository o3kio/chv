# CHV Deployment Architecture — Single Source of Truth

> **Status (2026-12-15 reconciliation; original baseline 2026-11-29, `main`
> `95e23f8b`; Prompt-06 status updated 2026-12-03):**
> this document is the authoritative reference for **what deploys, how the
> components connect, and which use cases are supported at which confidence
> tier**. It does not replace the operator how-to ([DEPLOYMENT.md](DEPLOYMENT.md)),
> the package contract ([release/package-contract.md](release/package-contract.md)),
> release engineering ([release/PIPELINE.md](release/PIPELINE.md)), or day-2
> operations ([OPERATIONS.md](OPERATIONS.md)); those documents link here for
> architecture and capability tier, and keep their own roles.
> Qualified capability claims in this document are capped at **KVM-VERIFIED
> (single host)** per the frozen release declaration
> ([evidence/production-readiness/v0.3.0-rc1/00-execution-declaration.md](evidence/production-readiness/v0.3.0-rc1/00-execution-declaration.md)
> §5). MULTI-HOST-VERIFIED and FIELD-QUALIFIED are **unprovable** on the
> qualification infrastructure and are reported as unproven, never claimed.
> Multi-host transport is separately **code-supported and lab-exercised** on
> nested KVM; that evidence does not promote it to a qualified or supported
> deployment profile.
>
> **Post-campaign reconciliation (2026-11-05).** Findings that the prompt-04
> close-out recorded as open have since been fixed on `main`:
> **#368** (create re-drive) by #484, **#378** (accept-time snapshot/clone
> refusal) by #495, **#355/#360** (network-policy dispatch and empty-ruleset
> handling) by #565/#566/#567 and #452, **#394** (concurrent-write migration)
> by the pause-first mode #578 plus the #582 follow-ups, and **#379** (LVM)
> by #510/#511/#512. The full real-KVM lane (m4.3–m4.8) is green on
> [run 41938443045](https://github.com/o3kio/chv/actions/runs/41938443045)
> (`e82d49a1`; at the time of that run `main` was `406b7d08`, and the two trees
> were code-identical on the qualified Rust/proto/packaging paths), and the
> rc.10 literal tag passes all six scenarios on
> [run 46612877066](https://github.com/o3kio/chv/actions/runs/46612877066)
> (`2ed17803`), recorded in the
> [nightly evidence note](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/nightly-kvm-2026-11-04.md)
> and §5 below.
> Prompt 06 (reference deployment / field qualification): the rc.10 Stage C
> 21–30 day window opened on 2026-12-01 (clean rc.10 install, day-1 baseline
> recorded in
> [01-deployment.md](evidence/production-readiness/v0.4.0/field-qualification/01-deployment.md))
> and was **terminated on 2026-12-02** by the superseded-lifecycle-operation
> defect ([#798](https://github.com/o3kio/chv/issues/798)). `v0.4.0-rc.11`
> carried the #798 fix and reopened the window on 2026-12-02; its Stage C
> window was **superseded before completion** because `pin-project-lite
> 0.2.18` was yanked and `v0.4.0` cannot pass its release preflight on rc.11's
> lockfile ([#803](https://github.com/o3kio/chv/issues/803)). `v0.4.0-rc.12`
> carries the one-line lockfile fix (0.2.19), was published on 2026-12-03,
> passed its exact-tag real-KVM (6/6) and fresh-host (4/4) lanes, and opened
> its Stage C window with a clean install at 2026-12-03T12:16:44Z; day 1
> completed, then the window **closed on 2026-12-04** when #815/#816 landed on
> `main`. rc.12 is not qualified and no completion result is claimed. rc.13
> through rc.17 were published in turn; each was superseded before completing
> its window, and rc.17 closed on 2026-12-12 when the cluster-1.0 wave landed.
> `v0.4.0-rc.18` was the stable-base candidate, published 2026-12-12 with a
> green exact-tag real-KVM lane and an open Stage C window; it was **superseded
> on 2026-12-14** by post-rc.18 product work and is not qualified.
> `v0.4.0-rc.19` was cut from the frozen tree at `8d7b3a94` and published on
> 2026-12-14. Its clean install opened a Stage C window that day, but the first
> Phase 1 product merge invalidated that window; rc.19 is now **superseded as
> the stable base** and is not qualified. Its exact-tag real-KVM 6/6 lane has
> not run, and its fresh-host 4/4 lane passed locally at the tag rather than in
> GitHub Actions. `v0.4.0-rc.20` has not been cut. See the
> [release status page](release/current-status.md) for the current candidate,
> evidence, and window. rc.10's pre-window drills and tag lanes are recorded in
> §5 and are not claimed as field-window evidence.

---

## 1. Purpose and scope

### 1.1 What this document owns

| Question | Owner |
|---|---|
| What are the deployable components and their responsibilities? | This document (§2) |
| Which interfaces, ports, and sockets exist, and which may be exposed? | This document (§3) |
| How is a deployment provisioned (identity, keys, secrets)? | This document (§4) |
| Which deployment topologies and use cases are supported, and at what tier? | This document (§5–§7) |
| What are the upgrade and lifecycle paths? | This document (§6) |
| Which design decisions remain open? | This document (§8) |
| What is explicitly not supported? | This document (§9–§10) |
| Which document owns which kind of truth? | This document (§11) |

### 1.2 Capability tier vocabulary

Every capability claim in this document carries one of these labels. The
labels map to the campaign vocabulary in
[prompts/production-readiness/README.md](prompts/production-readiness/README.md)
(CODED / CI-VERIFIED / KVM-VERIFIED / MULTI-HOST-VERIFIED / FIELD-QUALIFIED /
RELEASED), narrowed to what is provable today.

| Label | Meaning | Typical evidence |
|---|---|---|
| **[QUALIFIED — KVM-VERIFIED]** | Behavior proven on the real KVM host, in-stack, with forbidden-outcome assertions. Single host only. | Prompt-04 milestone evidence: [m4.1](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.1-harness.md)–[m4.9](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.9-status.md) |
| **[CI-VERIFIED]** | Repository CI proves the contract at non-privileged tiers (package build, smoke, and lifecycle tests). | [release/PIPELINE.md](release/PIPELINE.md); `scripts/package/` tests in `release.yml` / `package-nightly.yml` |
| **[CONTAINER-VERIFIED]** | A clean-container leg proves the packaging/systemd/installer contract, not host-level behavior. A subset of CI-VERIFIED evidence, called out where the distinction matters. | [m4.2 install-sh leg](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.2-clean-install.md) |
| **[CODE-SUPPORTED, UNQUALIFIED]** | Code exists and is wired, but no qualified path exercises it. Lab evidence may exist; it does not promote the tier or create a supported profile. | Code references and explicitly labelled lab evidence in this document |
| **[DESIGN-ONLY]** | An accepted ADR defines the design; the capability is not qualified (and may not be implemented end-to-end). | [specs/adr/](specs/adr/) |
| **[UNSUPPORTED/ABSENT]** | No support. Stated as an explicit non-claim. | Declaration §3/§6; this document |

**Cap:** the qualification infrastructure is a single shared host (16 vCPU /
31 GiB, nested KVM). Per declaration §5, no qualified capability may be labeled
above KVM-VERIFIED. Multi-host transport is
**[CODE-SUPPORTED, UNQUALIFIED]**: the E01 lanes exercise it on nested KVM, but
it is not `MULTI-HOST-VERIFIED`, `FIELD-QUALIFIED`, or a supported deployment
profile. E13 owns bare-metal multi-host qualification.

### 1.3 Terminology

- **CHV** names the platform only. The VMM is **Cloud Hypervisor** (binary
  `cloud-hypervisor`), never "CHV" or "CH".
- **node** is the managed host in prose. The UI label **"Hosts"** and the
  Designer YAML key **`servers`** are synonyms for node; the mapping is noted
  here once and not repeated.
- **VM** is used in prose. The UI label **"Instances"** is a synonym.
- Daemon names: `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`,
  `chvctl` (this is a developer-facing document — full names at first
  mention, bare `stord`/`nwd` may follow, per the documentation standard).
  **chv-agent (CellHV Core)** is the agent runtime; the CellHV Core
  lifecycle authority is the single-writer authority it hosts.
- **control plane** is the noun; **control-plane** is the adjective. This
  document abbreviates it as **CP** on later reference.
- Inter-process local endpoints are **Unix sockets**.
- **O3K** names the sibling Kubedo edge-fabric project whose provider code
  CHV consumes for the fabric design.
- The web API layer behind nginx is the **backend-for-frontend (BFF)**. The
  BFF is embedded in `chv-controlplane`; there is no separate BFF binary.
- Versions are written as `<version>` except where this document states a
  pinned fact (for example the qualified Cloud Hypervisor pin in §7).

## 2. Component inventory

### 2.1 CHV daemons and tools

| Component | Role | Key details | Tier of the role statement |
|---|---|---|---|
| `chv-controlplane` | Single control-plane daemon | Orchestrator (desired-state operations), node enrollment, CA issuer, SQLite persistence. Embeds the backend-for-frontend (BFF) on its HTTP listener. gRPC on `127.0.0.1:8443` (mTLS), HTTP/BFF on `127.0.0.1:8080`. | [QUALIFIED — KVM-VERIFIED] ([m4.1](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.1-harness.md), [m4.3](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.3-lifecycle.md)) |
| `chv-agent` | Node lifecycle agent | VM lifecycle; spawns, supervises, and adopts `cloud-hypervisor`; serial-console WebSocket on `127.0.0.1:8444`; metrics on `127.0.0.1:9901` (qualification config uses `127.0.0.1:9100`). Hosts the CellHV Core single-writer lifecycle authority (`authority_mode = "core-managed"` is the qualified default). Supervises `chv-stord` and `chv-nwd` as a fallback when no daemon is already serving their socket (for example, when their units are absent). | [QUALIFIED — KVM-VERIFIED] (as above) |
| `chv-stord` | Storage daemon | Volumes, pools, images, snapshots. Backends: local file and LVM (qualified, §7); Ceph RBD and iSCSI are coded but unqualified. Opt-in mTLS migration TCP listener, disabled by default. | Storage paths: [QUALIFIED — KVM-VERIFIED] within profiles ([m4.5](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.5-storage.md)); Ceph/iSCSI: [CODE-SUPPORTED, UNQUALIFIED] |
| `chv-nwd` | Network daemon | Bridges, taps, per-network namespaces, nftables policy, dnsmasq DHCP/DNS. Stretched-L2 VXLAN + WireGuard fabric via `fabric-linux` v0.2.0 (`Cargo.toml` pin) — disabled and fails closed in the qualification configuration. | Local-bridge topology + host-safety gate: [QUALIFIED — KVM-VERIFIED] ([m4.4](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.4-network.md)); fabric: [DESIGN-ONLY] ([ADR-021](specs/adr/021-stretched-l2-vxlan-her-wireguard-fabric.md)) |
| `chvctl` | CLI client | Talks to the BFF on `:8080`. Packaged standalone; not part of `chv-node`. | [QUALIFIED — KVM-VERIFIED] as the campaign's driver surface (all prompt-04 scenarios drive chvctl/BFF/API) |
| `chv-monitor-agent` | Optional in-guest monitoring agent (ADR-026) | Guest-side only: installed inside a Linux VM image, never on the host. Read-only `/proc` collectors (CPU, memory, load, filesystem, uptime, OS identity), one-time claim enrollment over outbound HTTPS with mTLS, bounded disk spool, credential rotation. Opt-in install only; **not installed by default** and not pulled in by any host package — a VM without it is fully usable. First platform is Linux x86-64; arm64 and Windows are not claims. Reports observations only and holds no VM lifecycle authority: no lifecycle RPCs, no Core or VMM socket access; VM authority stays with `chv-agent`. | [CODE-SUPPORTED, UNQUALIFIED] — [ADR-026](specs/adr/026-optional-monitor-agent-and-guest-identity.md) is **Proposed**; package/unit install, disabled-by-default, and removal are container-smoke-tested, but the agent's collection and enrollment paths have no qualification evidence |

### 2.2 Web UI and edge

| Component | Role | Key details | Tier |
|---|---|---|---|
| SvelteKit UI statics | Browser application | Built to static files. `scripts/install.sh` serves them from `/opt/chv/ui` through **nginx** on `:80` — the only component that listens on a non-loopback address. Since #447 (D3 target) the control plane binary itself can serve the tree: opt-in `[webui]` config section (`chv-config`), disabled by default, prefix-guarded static fallback with SPA + cache headers on the HTTP listener (`crates/chv-controlplane-service/src/api/router.rs`); install.sh enables it and its nginx edge is proxy-only. The `.deb`/`.rpm` ships the same tree at `/usr/share/chv/ui` plus the proxy-only example configuration under `/usr/share/chv/examples/` — no web server is installed or enabled (see §5 UC-3 and decision D3). | UI serving via install.sh: [CONTAINER-VERIFIED] — the packaging/systemd contract, proven in a clean container by the [m4.2 install-sh leg](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.2-clean-install.md) (the pre-#447 nginx-statics shape; the proxy-only shape re-qualification is the #447 container leg). UI serving from the packaged tree via the example conf / `[webui]`: [CONTAINER-VERIFIED] — the #549 container package-smoke leg (`scripts/package/smoke-webui.sh`, built from the `.deb`s and wired into `package-pr.yml`, 2026-10-08) starts the binary with `[webui] enabled = true` behind the packaged proxy-only edge and asserts shell, cache headers, login round-trip, BFF API, and the `/ws/` console proxy. UI behavior end-to-end is not separately qualified; see §9. |
| nginx | Edge reverse proxy | Terminates HTTP `:80`; proxies `/api/` and `/v1/` to the BFF `:8080`; proxies `/ws/vms/{node_id}/…` to the agent console `:8444`. Installed and configured by `scripts/install.sh`; the packages ship an example configuration only (D3 interim). | [CONTAINER-VERIFIED] — the same m4.2 install-sh contract leg |

### 2.3 External dependencies

| Dependency | Version fact | Notes |
|---|---|---|
| Cloud Hypervisor | Qualified pin **v53.0** (moved from v43.0 by the #448 re-qualification campaign — decision D6, option (b); `scripts/integration/kvm-smoke.sh` default `v53.0`) | `scripts/install.sh` downloads the same **v53.0** and verifies the qualified sha256 digests before install (campaign evidence: [v53.0 tree](evidence/vmm-requalification/v53.0/README.md)). |
| Cloud Hypervisor edk2 UEFI firmware | `ch-97eeb7b09` (`CLOUDHV.fd` x86_64, `CLOUDHV_EFI.fd` aarch64; `scripts/install.sh` `FIRMWARE_URL`) | `scripts/install.sh` downloads the pinned UEFI build, verifies its SHA-256 and expected size, and installs it to `/var/lib/chv/hypervisor-fw` (#1002). A local image is used only when `INSTALL_CHV_FIRMWARE_OVERRIDE` names it explicitly; a bare `/root/CLOUDHV.fd` is ignored, an explicitly named path that is missing/symlinked/non-regular/unreadable is fatal, and an explicit override is recorded in root-owned `/etc/chv/firmware-provenance.json` but is unqualified. An existing artifact is re-verified each run: a match is kept and a mismatch (for example the legacy rust-hypervisor-firmware 0.5.0 file) is atomically replaced by the verified pin, or the install aborts rather than keeping an unknown firmware. Firmware boot requires an EFI system partition plus bootloader; BIOS-only images need explicit direct-kernel boot, with no silent fallback. Not qualified as a firmware profile — see §9. |
| fabric-linux | v0.2.0 (`Cargo.toml` git tag pin) | Consumed by `chv-nwd` for the (design-only) fabric. |
| Host OS | Linux x86_64; `.deb` (Debian/Ubuntu) + `.rpm` | Qualified on Ubuntu noble amd64; `.rpm` built but untested in prompt-04 (declaration §3, m4.2). |

### 2.4 Package set (nfpm; `.deb` and `.rpm`)

Source of truth for contents: the nfpm configurations
([`../packaging/nfpm/chv-controlplane.yaml`](../packaging/nfpm/chv-controlplane.yaml),
[`../packaging/nfpm/chv-node.yaml`](../packaging/nfpm/chv-node.yaml),
[`../packaging/nfpm/chvctl.yaml`](../packaging/nfpm/chvctl.yaml),
[`../packaging/nfpm/chv-monitor-agent.yaml`](../packaging/nfpm/chv-monitor-agent.yaml)).
These four configurations are the complete packaged set (three host packages
plus one optional guest package). Where
[release/package-contract.md](release/package-contract.md) disagrees with the
nfpm configurations, the nfpm configurations win; one such contradiction is
recorded below.

| Package | Contents | Dependencies | Notes |
|---|---|---|---|
| `chv-controlplane` | Binary; UI tree at `/usr/share/chv/ui`; example reverse-proxy conf at `/usr/share/chv/examples/` (D3 interim, documentation only); migrations; `chv-controlplane.service`; `/etc/chv/controlplane.toml` (`config\|noreplace`) | `libssl3` (deb) / `openssl-libs` (rpm) | — |
| `chv-node` | `chv-agent`, `chv-stord`, `chv-nwd` binaries; 3 units; tmpfiles.d entry; 4 configs (`agent.toml`, `stord.toml`, `nwd.toml`, plus the reference-only `chv.yaml`) | **no dependency on `chv-controlplane`**; deb hard-depends `wireguard-tools`, `dnsmasq-base`, `genisoimage`, `qemu-utils`; rpm hard-depends `dnsmasq`, `qemu-img` and recommends `wireguard-tools`/`genisoimage` | A node-only host installs `chv-node` alone; a single host installs both packages. `chvctl` is **not** included (nfpm is truth). |
| `chvctl` | Binary only | `libssl3` / `openssl-libs` | Install separately on any management machine. |
| `chv-monitor-agent` | **Guest package** (installs inside a VM, not on a host): `chv-monitor-agent` binary; `chv-monitor-agent.service`; tmpfiles.d entry; `/etc/chv-monitor/agent.toml` (`config\|noreplace`); README at `/usr/share/chv-monitor-agent/README.md` | `libc6` (deb) / `glibc` (rpm) only — deliberately **no** dependency on `chv-controlplane` or `chv-node` | Opt-in per-VM install; disabled by default (the unit is installed but not enabled) and never pulled in by a host package. ADR-026 is **Proposed**; see §2.1 for the capability tier. |

Packaged systemd units ([`../packaging/systemd/`](../packaging/systemd/)):

| Unit | Key facts |
|---|---|
| `chv-controlplane.service` | `User=chv`; loads `-/etc/chv/encryption.env` via `EnvironmentFile` (a pointer shim to the 0600 `/etc/chv/encryption.key`); `ProtectSystem=strict`. |
| `chv-agent.service` | `User=chv`; `After=` the other three units; `Wants=` only `chv-stord`/`chv-nwd` (the control plane is not pulled in); `SupplementaryGroups=kvm`; `TimeoutStopSec=75` so SIGTERM drain (60 s budget) always completes before SIGKILL. |
| `chv-stord.service` | `User=chv` by design (socket is 0600 with `chv-agent` as sole client; `cloud-hypervisor` spawned as `chv` must read/write volume files). Storage dirs `chv:chv-stord 0770`; the `chv-stord` group is the documented future isolation seam. |
| `chv-nwd.service` | `User=chv`; `AmbientCapabilities`/`CapabilityBoundingSet` = `CAP_NET_ADMIN CAP_NET_RAW CAP_SYS_ADMIN CAP_NET_BIND_SERVICE`; `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK` as the compensating control. The `CAP_SYS_ADMIN` grant (needed for `ip netns add`) is a documented, deliberately accepted tradeoff — see the unit file and issue #328. `CAP_NET_BIND_SERVICE` is required because the dnsmasq child binds UDP/67 (`net.ipv4.ip_unprivileged_port_start` is 1024); without it the documented DHCP path fails closed (rc.8 blocker B8). The unit also creates `/var/lib/chv/nwd/topologies`, `/var/lib/chv/nwd/policies`, and `/var/lib/chv/nwd/dhcp` (`0700 chv:chv`) before `ExecStart` for the durable topology journal, policy journal, and DHCP reservations (B9; rc.8), plus `/var/lib/chv/nwd/exposures` for the service-exposure journal (added after rc.8 by #776). |

Package scripts ([`../packaging/scripts/`](../packaging/scripts/)):

| Script | Behavior |
|---|---|
| `postinstall.sh` | Mints `/etc/chv/encryption.key` once from `/dev/urandom` (never regenerated — regeneration would make existing encrypted credentials unrecoverable) and writes a pointer-only `encryption.env`; migrates a legacy `CHV_ENCRYPTION_KEY=...` env file verbatim. Creates `chv` and `chv-stord` users and group memberships (`chv`→`kvm`, `chv-stord`→`disk`, `chv-stord`→`chv`). Creates state dirs; storage dirs `chv:chv-stord 0770`. Explicitly does **not** create bridges, pools, VMs, or firewall rules. Reloads systemd; does **not** enable or start services. |
| `preremove.sh` | On remove/purge: stops the four services (control plane and agent first), terminates CHV-owned cloud-hypervisor processes that outlive the agent, then removes the host network state nwd materializes outside `/var/lib/chv` (per-network bridges, netns, CHV tap slaves, `inet chv-*` nftables tables, baseline bridge). Skips everything on upgrade. |
| `postremove.sh` | Preserves `/var/lib/chv`, `/etc/chv`, `/var/log/chv`. Destructive cleanup requires explicit operator action. |

## 3. Interface and port contract

This table is the contract. "Loopback" means the endpoint binds `127.0.0.1`
and must not be exposed. Changes to this table are architecture changes and
require review against the declaration.

### 3.1 TCP listeners

| Listener | Bind (qualified config) | Protocol | Consumers | Exposure rule | Tier |
|---|---|---|---|---|---|
| Control-plane gRPC | `127.0.0.1:8443` | gRPC, mTLS (server cert + client CA; agents present CA-signed certs) | `chv-agent` (enrollment, reports), loopback tooling | Do not expose. | [QUALIFIED — KVM-VERIFIED] ([m4.1](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.1-harness.md)) |
| Control-plane HTTP / BFF | `127.0.0.1:8080` | HTTP (BFF `/v1/…`, admin `/api/v1/…`, health) | nginx, `chvctl` | Do not expose directly; nginx is the edge. | [QUALIFIED — KVM-VERIFIED] |
| Agent serial console | `127.0.0.1:8444` | WebSocket (`/vms/{vm_id}/console`, ticket in `Sec-WebSocket-Protocol`) | nginx (`/ws/vms/…` proxy) | **Must not be exposed.** Default from `chv-config` (`crates/chv-config/src/lib.rs:1758-1759`). | [QUALIFIED — KVM-VERIFIED] |
| Agent metrics | `127.0.0.1:9100` (qualification config, `deploy.sh`); packaged/install.sh default `127.0.0.1:9901`; code fallback when `metrics_bind` is unset: `127.0.0.1:9100` (loopback) | HTTP `/metrics` | Prometheus-style scrapers | Loopback in the qualified config. | [QUALIFIED — KVM-VERIFIED] |
| Control-plane metrics | `127.0.0.1:9103` (`metrics_bind` default) | HTTP `/metrics` | Prometheus-style scrapers | Dedicated unauthenticated loopback listener; the legacy `/metrics` on `http_bind` stays admin-gated. | [IMPLEMENTED] — #657 tests; not KVM-qualified |
| Storage daemon metrics | `127.0.0.1:9101` (`metrics_bind` default) | HTTP `/metrics` | Prometheus-style scrapers | Loopback by default; invalid bind aborts startup. | [IMPLEMENTED] — #657 tests; not KVM-qualified |
| Network daemon metrics | `127.0.0.1:9102` (`metrics_bind` default) | HTTP `/metrics` | Prometheus-style scrapers | Loopback by default; invalid bind aborts startup. | [IMPLEMENTED] — #657 tests; not KVM-qualified |
| nginx edge | `:80` (all interfaces) | HTTP; UI statics; proxies `/api/`, `/v1/` → `:8080`, `/ws/vms/{node_id}/…` → `:8444` | Browsers | The only externally listening component. TLS at the edge is a recommendation, not a default — see decision D7. | [CONTAINER-VERIFIED] — the m4.2 install-sh contract leg |
| stord migration receiver | disabled by default; example `127.0.0.1:50052` | gRPC, mTLS, mandatory client certs; no plaintext mode | peer `chv-stord` | Opt-in only. With any receiver field set while `enabled = false`, the daemon refuses to start (fail-closed). | [QUALIFIED — KVM-VERIFIED] between two stord instances on one host ([m4.6](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.6-migration.md)) |
| Fabric WireGuard | `65001/udp` (default; configurable) | WireGuard underlay mesh | peer `chv-nwd` | Underlay network only; peer-authenticated. | [DESIGN-ONLY] — [ADR-021](specs/adr/021-stretched-l2-vxlan-her-wireguard-fabric.md); fails closed today. |
| Fabric VXLAN | `4789/udp` | kernel VXLAN overlay | peer `chv-nwd` | Underlay network only; peered to ADR-021's WireGuard fabric. | [DESIGN-ONLY] — ADR-021. |
| Control-plane gRPC (multi-host) | operator-declared management bind (for example `:8443`) | gRPC, mTLS (server cert carries the advertised management identity; client CA = node CA) | remote `chv-agent` (enrollment, reports) | Management network only; never public. Requires `deployment.topology = "multi-host"` and validated TLS material. | [CODE-SUPPORTED, UNQUALIFIED] — E01 lab evidence |
| Agent gRPC (multi-host) | operator-declared management bind + `advertise_addr` (default port `:9443`) | gRPC, mTLS (server cert `CN=<node_id>`; client CA = dedicated control-plane client CA) | `chv-controlplane` (dispatch) | Management network only; requires explicit multi-host topology, `advertise_addr`, and a non-wildcard bind. | [CODE-SUPPORTED, UNQUALIFIED] — E01 lab evidence |

The two multi-host rows implement the transport accepted in
[ADR-029](specs/adr/029-multi-host-dispatch.md) (ratified 2026-11-03). The
control plane binds its management listener and dials learned TCP endpoints;
the agent binds its mTLS listener and advertises a unicast endpoint. The
single-host Unix-socket path remains the default. E01 exercised the transport
on a five-node nested-KVM lab and on a package-installed three-node lab
([E01](evidence/cluster-1.0/E01-transport.md),
[three-node lane](evidence/cluster-1.0/2026-12-15-e01-three-node-transport.md)).
This is lab evidence only: neither listener is qualified or part of the
supported deployment envelope.

### 3.2 Unix sockets

| Socket | Owner | Clients | Notes | Tier |
|---|---|---|---|---|
| `/run/chv/agent/api.sock` | `chv-agent` | `chv-controlplane` (dispatch) | Legacy gRPC API surface; the agent sets the socket mode after bind. | [QUALIFIED — KVM-VERIFIED] |
| `/run/chv/core/core-v1.sock` | `chv-agent` (CellHV Core) | Core clients | Directory `0700`. Native Core API. | [QUALIFIED — KVM-VERIFIED] |
| `/run/chv/stord/api.sock` | `chv-stord` | `chv-agent` | Mode 0600; sole client is `chv-agent`. | [QUALIFIED — KVM-VERIFIED] |
| `/run/chv/nwd/api.sock` | `chv-nwd` | `chv-agent` | Mode 0600; sole client is `chv-agent`. | [QUALIFIED — KVM-VERIFIED] |

### 3.3 The control-plane → agent dispatch constraint (decisive)

`chv-controlplane` selects one of two explicit transport paths:

- **Unix socket (single-host default).** The configured
  `agent_socket_pattern` resolves to a filesystem path; node ids are validated
  as single safe path components. The node client connects with
  `UnixStream::connect`, and the agent serves gRPC from a `UnixListener`.
- **TCP with mandatory mTLS (multi-host).** Authenticated inventory persists a
  `NodeEndpoint::Tcp { host, port, server_name }`. The node client pool dials
  it through `NodeClient::connect_tcp`, pinning the certificate subject CN to
  the node id and checking the revocation denylist. On the node,
  `load_tcp_listener_config` loads the managed node-server identity and
  `AgentServer::serve_tcp` serves the listener. A multi-host topology requires
  this path; a failed TCP dial never falls back to a local socket.

The Unix path remains the qualified single-host mechanism. The TCP path makes
remote agents reachable when the multi-host topology is explicitly configured;
it is **[CODE-SUPPORTED, UNQUALIFIED]**, not a supported deployment profile.

#### 3.3.1 Implemented multi-host dispatch (ADR-029 P1)

[ADR-029](specs/adr/029-multi-host-dispatch.md)'s `NodeEndpoint` resolver
(`Unix { path }` | `Tcp { host, port, server_name }`), learned endpoints,
per-node client/server identities, generation-fenced pooled clients, and
optional agent TCP listener are implemented. E01 records enrollment,
inventory, rotation, revocation, endpoint-generation eviction,
control-plane restart, partition, and node-reboot scenarios on nested KVM,
including the package-installed three-node lane. E13 still owns
`MULTI-HOST-VERIFIED`; no qualification or support claim follows from these
labs.

### 3.4 Certificate and identity model

| Item | Value | Evidence |
|---|---|---|
| CA | `/etc/chv/certs/ca.crt` + `ca.key`, held by the control plane | `docs/examples/controlplane.toml` `[tls]`; [m4.1](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.1-harness.md) |
| Node certificates | Issued by the control plane at enrollment; subject `CN = <node_id>`; serial recorded in the nodes table | `crates/chv-controlplane-service/src/enrollment.rs`; `peer_identity.rs` |
| Enrollment client cert | Pre-placed by the operator/installer at `/run/chv/agent/agent.crt` (+ key), with `CN`/`DNS` = the node id; used only for the EnrollNode handshake | `scripts/install.sh` `generate_certs`; `scripts/quick-install.sh` `generate_certs`; m4.1 harness invariants |
| Steady-state agent TLS | Managed generation under `/var/lib/chv/agent/identity/<generation>/` (`client.crt`/`client.key`/`ca.crt`, node-server pair); the cache points at it and `identity/current` is the commit pointer. The old flat `runtime_dir/agent.crt` is a read-only legacy fallback | `docs/examples/agent.toml`; [multi-host PKI](runbooks/multi-host-pki.md) §4 |
| Bootstrap token | One-time; minted/rotated over loopback `/internal/bootstrap-token` | `scripts/install.sh:3300-3306` (mint), `:3466-3476` (API seed); m4.1 asserts single consumption |
| Peer identity enforcement | stord↔stord migration peers authenticate by certificate identity; negative cases fail closed with zero bytes leaving the source | [m4.6](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.6-migration.md) |

**Multi-host identity (ADR-029 P1, implemented):** the TCP transport uses split
node identities (`node-client` / `node-server`), a dedicated control-plane
client CA for CP→agent dispatch, explicit EKUs, and an IP SAN for the
advertised endpoint. These credentials and their rotation/revocation behavior
are code-supported and lab-exercised, not qualified or supported. The Unix
path retains the local bearer-token and `SO_PEERCRED` model described above.

## 4. Security-provisioning model

Two install paths provision differently. Both end in the same qualified
runtime posture.

| Path | Provisioning | Result |
|---|---|---|
| `scripts/install.sh` (all-in-one) | Generates CA + server/client certs, writes configs, mints the encryption key and bootstrap token, seeds the admin user (forced password change), base image, default network, and `dev-vm-1` (skippable with `INSTALL_CHV_NO_SEED=1`), installs and starts nginx + the four units. Root-only (`scripts/install.sh:4621-4624`). | Working single-host deployment. [QUALIFIED — KVM-VERIFIED] topology; the install path itself carries the m4.2 install-sh contract leg (clean container, ~30 assertions + 7 host-side checks, errors=0 warnings=0). |
| Packages on a clean host | Layout only. The control plane **fails closed** at startup without operator provisioning: CA + server/client certs, a real `jwt_secret`, and admin seeding (typed error, restart loop, no insecure fallback). | [QUALIFIED — KVM-VERIFIED] as the fail-closed boundary ([m4.2](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.2-clean-install.md) §3). |

Additional provisioning facts:

- `CHV_ALLOW_INSECURE` is refused by production binaries; the qualification
  harness asserts its absence (m4.1).
- The credential-encryption key lives in `/etc/chv/encryption.key` (mode
  `0600`, owned by the service user; `/etc/chv/encryption.env` is a pointer
  shim). It is minted once by postinstall and never regenerated. The old
  `CHV_JWT_SECRET` fallback was removed in #336; hosts that used it must set
  the key file to the old JWT secret value or re-enter credentials.
- Authority mode: every shipped configuration surface selects
  `authority_mode = "core-managed"` (single durable CellHV Core authority).
  The reference-only `packaging/config/chv.yaml` now matches (`core-managed`,
  fixed via #424); no daemon consumes it for authority selection (§10).
  See the [authority-mode feature matrix](specs/ops/mode-feature-matrix.md)
  for what each mode composes and the maintainer target for removing
  `legacy` (`2027-06-30`).
- The optional legacy `chvbr0` host bridge/NAT bootstrap exists only when
  default-network seeding is disabled, and is also opt-out
  (`INSTALL_CHV_NO_BRIDGE=1`). Qualified networks are created via the API and
  managed by `chv-nwd` as `br-<net_id>` (hashed to 15 characters when the id
  does not fit). When the installer seeds the default network
  (`INSTALL_CHV_NO_SEED` unset), it **removes any legacy `chvbr0` bridge, its
  persisted networkd/ifupdown config, and its NAT rules, and does not create
  it again**, so chv-nwd is the single owner of that `/24`; it keeps IPv4
  forwarding and the NAT rule, and fails the install unless exactly one
  interface owns the gateway (rc.6 blocker B3). The legacy bridge is created
  only when seeding is disabled.
- `--wipe` tears down the deployment **including the identity-bound Core
  authority state** (`core.db`, its WAL/SHM/journal, the runtime-authority
  lease, and the node-cache archive). The node identity is regenerated by the
  fresh install, so retaining that state made the new agent fail
  `Identity(Conflict)` (rc.6 blocker B5); the removal happens only after every
  Core writer is stopped and never on a normal stop/restart. `--wipe` is
  otherwise a full destructive teardown: it also removes `/etc/chv` (including
  its certificates) and the legacy agent certificate copies.

## 5. Deployment topologies and use cases

Each use case states: status tier, what it includes, what it excludes, and
evidence. Pending Prompt-05/Prompt-06 results slot into this section.

### UC-1 — Single-host reference deployment via `scripts/install.sh`

**Status: [QUALIFIED — KVM-VERIFIED] (topology); install-path contract
evidenced at container tier.**

| Aspect | Statement |
|---|---|
| Topology | One host runs `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, nginx. All internal listeners loopback; nginx is the edge. |
| Includes | Everything in §2; core-managed authority; enrollment with real mTLS; seeded admin (forced password change), base image, default network, `dev-vm-1`. |
| Excludes | Multi-host anything (UC-6), fabric (UC-7), backup/restore as DR (declaration §3), HA (UC-9). |
| Evidence | Declaration §3/§5; prompt-04 milestones ran this topology on the qualification host (m4.3–m4.8). The install.sh path itself has permanent coverage via `scripts/integration/qual/install-sh-leg.sh` (m4.2 §"New harness leg"): clean container, all four units active, contract assertions — with `NO_SEED`/`NO_BRIDGE` set, so it proves the packaging/systemd contract, not VM end-to-end behavior. |
| Disclosed conflicts | (a) Repository identity — **resolved 2026-10-30**: `github.com/kubedoio/chv` now returns HTTP 301 to the canonical `github.com/o3kio/chv` (which matches `git remote` and the installer defaults); old-name references are historical only. The former firmware exception (the pinned rust-hypervisor-firmware artifact published from the old org) no longer applies: the pin now comes from `github.com/cloud-hypervisor/edk2` (#1002), so `scripts/install.sh` downloads firmware from the upstream org. The `get.cellhv.com` hosting surface is **not stood up** (NXDOMAIN) and is optional/future (§9). (b) Firmware — **resolved**: `scripts/install.sh` downloads the pinned Cloud Hypervisor edk2 UEFI firmware (`ch-97eeb7b09`) to `/var/lib/chv/hypervisor-fw`; a clean host now has firmware. A local image is used only through the explicit `INSTALL_CHV_FIRMWARE_OVERRIDE` opt-in (a bare `/root/CLOUDHV.fd` is ignored) and is recorded as unqualified provenance. The previous rust-hypervisor-firmware 0.5.0 pin reported `Running` without the guest ever executing (#1002), hence the move to UEFI. Images with only a BIOS boot partition need explicit direct-kernel boot; there is no silent fallback. (The former installer/qualification VMM version conflict was resolved by moving the pin: `scripts/install.sh` now installs the qualified **v53.0** — decision D6, option (b).) |

### UC-2 — Package-based clean-host install

**Status: [QUALIFIED — KVM-VERIFIED] (packages provide layout; control plane
fails closed until operator provisioning).**

| Aspect | Statement |
|---|---|
| Includes | The `.deb`/`.rpm` static contract (users, groups, modes, units, conffiles, migrations, tmpfiles), boot behavior with packaged configs, and a real-host package smoke against `/dev/kvm`. |
| Excludes | A working deployment from packages alone. The operator must provision CA + certs, a real `jwt_secret`, and admin seeding (documented in [PACKAGING.md](PACKAGING.md) and m4.2 §3). |
| Evidence | [m4.2](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.2-clean-install.md) Legs A/B/C + fix rounds; residue after removal is exactly the deb contract (conffiles, users, data dirs). |
| Notes | Ubuntu noble amd64 qualified; `.rpm` built but untested in prompt-04. No apt/dnf repository yet; no package signing yet (verify checksums out-of-band) — [PACKAGING.md](PACKAGING.md) "Known Gaps". |

### UC-3 — Headless / package-only deployment

**Status: [CONTAINER-VERIFIED].**

The packages install all daemons (`chvctl` is a separate package, §2.4)
but no web server. The UI tree ships at `/usr/share/chv/ui`. Under the
D3 interim resolution, `chv-controlplane` also ships an example nginx
configuration (`/usr/share/chv/examples/chv-example.conf`)
and [DEPLOYMENT.md](DEPLOYMENT.md) "Serving the Web UI in package mode"
documents how an operator serves the tree with it. The operator owns
the edge, including TLS (decision D7). A headless
operator can still drive the platform with `chvctl` against the BFF.
Decision **D3** is resolved as interim (b), target (d) — see §8.

[2026-10-07, #447:] the D3 target (d) is now implemented — the control
plane binary serves the tree itself through the opt-in `[webui]`
config section (disabled by default, fail-closed), and the example
conf is a proxy-only edge pointing at the control plane's HTTP
listener. The `/ws/`
serial-console proxy stays an edge concern (the binary does not proxy
`/ws/` — documented, per the #447 decision).

[2026-10-08, #549:] the container package-smoke leg ran and passed —
`scripts/package/smoke-webui.sh` builds the converged image from the
`.deb`s (the packaged proxy-only edge + `[webui] enabled` + the
packaged UI tree + the agent console behind `/ws/`) and asserts the
single-listener shape end to end; it is wired into `package-pr.yml`.
The label moved [CODE-SUPPORTED, UNQUALIFIED] → [CONTAINER-VERIFIED]
per the tier-path convention. The scope is the packaging/serving
contract in a clean container — not guest-level UI behavior (§9; the UI was
not re-qualified end-to-end)
and not a published container image (none exists; the leg builds a
local one).

### UC-4 — Development install

**Status: [CODE-SUPPORTED, UNQUALIFIED] (development surface).**

`make dev-install` → `scripts/dev-install.sh` → builds a release tarball and
runs `scripts/install.sh` with `INSTALL_CHV_TARBALL_PATH` pointing at the
local tarball (skipping the GitHub download). Dev defaults (bridge iface,
name, CIDR) and seeds are documented in the script header. Used for
development; not a qualified deployment path.

### UC-5 — Qualification harness topology

**Status: [QUALIFIED — KVM-VERIFIED] (this is the topology that produced the
evidence).**

`scripts/integration/qual/deploy.sh` deploys the candidate as plain processes
into throwaway directories with real mTLS, core-managed authority, and
teardown that asserts forbidden residue (no `cloud-hypervisor` processes, no
new links, no new nft tables). Every prompt-04 milestone cites these scripts
at the exact SHA. Treat this as the reproducibility reference for any future
re-qualification; it is not an operator install path.

### UC-6 — Multi-host (control plane + remote nodes)

**Status: [CODE-SUPPORTED, UNQUALIFIED]. The transport is implemented and
lab-exercised; multi-host operation is not qualified or supported. The
supported deployment envelope remains single-host.**

| Aspect | Statement |
|---|---|
| Transport | CP→agent dispatch uses a learned `NodeEndpoint::Tcp` and `NodeClient::connect_tcp` over mTLS; the agent loads its managed node-server identity and serves `AgentServer::serve_tcp`. Multi-host topology requires TCP and refuses Unix fallback (§3.3). |
| The packaging blocker | Resolved: `chv-node` no longer depends on `chv-controlplane`, so a node-only host does not install a control plane (decision D2). |
| What IS code-supported | Token-gated enrollment, per-node client/server identities, certificate rotation and revocation, endpoint advertisement and generation-fenced pooled clients, the CP management listener, and CP→agent TCP dispatch. |
| Lab evidence | [E01](evidence/cluster-1.0/E01-transport.md) records a five-node nested-KVM lane. The [2026-12-15 package-installed three-node lane](evidence/cluster-1.0/2026-12-15-e01-three-node-transport.md) re-exercised rotation, endpoint-generation eviction, CP restart, partition, node reboot, and revocation/re-enrollment. Both are lab-only and make no qualification claim. |
| What IS documented | Multi-node serial-console routing via nginx (`agent_ws_address` direct mode, or the proxied `/ws/vms/{node_id}` map) — [DEPLOYMENT.md](DEPLOYMENT.md) "Multi-Node WebSocket Console Routing". |
| Declaration | MULTI-HOST-VERIFIED is **unprovable** on the qualification infrastructure (declaration §5); multi-host migration and multi-node network semantics are not claimed. E13 owns bare-metal multi-host qualification. |
| Posture | **Code-supported, unqualified, and not a supported deployment profile.** E01 does not promote the tier. The [current release status](release/current-status.md) records that the E01 package-installed three-node lane has run as Stage 1.3 lab evidence; the remaining Stage 1.3 lanes (E07, E04, E03 three-node, E08/#893, E09 three-node, #480) have not run on the Phase 1 tree. E07 and E04 have earlier partial lab records at `1d9f56a5`, and #480 has a later partial smoke record at `6f7c0d36`; those are lab evidence, not the outstanding Stage 1.3 runs. E03 three-node, E08/#893, and E09 three-node remain unrun. E01 lab evidence must not be recast as those lanes or as qualification. |
| Options | Decision **D1** (and D2). D1 selected the ADR-029 transport design; D2 (the `chv-node` dependency) is resolved independently. |
| Accepted design / implementation | [ADR-029](specs/adr/029-multi-host-dispatch.md) (ratified 2026-11-03) selected opt-in agent TCP gRPC with mandatory mTLS, split node identities, a dedicated control-plane client CA, learned endpoints, and a CP gRPC management bind. E01 ([#863](https://github.com/o3kio/chv/issues/863)) implemented that transport; the qualification tier is unchanged. |

### UC-7 — Multi-host stretched-L2 fabric (VXLAN over WireGuard)

**Status: [DESIGN-ONLY] ([ADR-021](specs/adr/021-stretched-l2-vxlan-her-wireguard-fabric.md),
accepted; not qualified).**

The fabric (kernel VXLAN head-end replication over a WireGuard mesh, ports
65001/udp and 4789/udp, `fabric-linux` v0.2.0 provider) fails closed in the
qualification configuration. The agent logs a benign, non-fatal
fabric-identity warning at enrollment when the nwd fabric provider is
disabled (`failed to fetch fabric identity from nwd; reporting empty fabric
identity`, m4.1 §6). No multi-host fabric behavior is claimed.

### UC-8 — Air-gapped / offline install

**Status: [UNSUPPORTED/ABSENT].**

Escape hatches exist in `scripts/install.sh` — `INSTALL_CHV_TARBALL_PATH`
(local tarball), `INSTALL_CHV_SKIP_DEPS=1`, `INSTALL_CHV_SKIP_CLOUD_HV=1`,
and pre-staged base-image paths (`scripts/install.sh:1755-1769`) — but no
documented offline recipe exists, and the installer's default flow downloads
the tarball, Cloud Hypervisor, and the base image from the network. Whether
to define and document an air-gap profile is decision **D4**.

### UC-9 — High availability and disaster recovery

**Status: [UNSUPPORTED/ABSENT] for HA — explicitly rejected by design.**

- [ADR-011](specs/adr/011-single-node-controlplane.md): one control-plane
  process per cluster; SQLite single-writer; **no leader election, no
  replication, no multi-instance deployment**. "Speculative control-plane HA"
  is declaration §6 non-scope.
- DR posture: pre-migration and operator-run SQLite backups plus runbooks
  ([runbooks/control-plane-dr.md](runbooks/control-plane-dr.md),
  [runbooks/full-site-recovery.md](runbooks/full-site-recovery.md)). The
  control plane keeps pre-migration DB backups under
  `/var/lib/chv/backups/` (last 10).
- **Backup/restore is hard-fenced, not merely unfinished** (declaration
  §3: "a backup without restore validation is not DR"). CHV ships no
  tenant-data backup execution engine, so the whole surface — every
  `/v1/backups/**`, `/v1/backup-jobs`, `/v1/backup-history`, and legacy
  `/api/v1/backup*` route — answers `501 NOT_IMPLEMENTED`, and the WebUI
  exposes no backup navigation or actions. Tenant-data backup and restore
  are the operator's responsibility outside CHV. Snapshot/restore at the
  agent layer is a separate, existing surface, not a DR claim.

### UC-10 — Edge / resource-constrained profiles

**Status: [UNSUPPORTED/ABSENT].**

ADR-011 positions CHV for "sovereign edge environments with small cluster
sizes of approximately 20 nodes" — that is a management-plane **design
target**, not a qualified scale claim (see §7). No resource profiles (small
footprints, tuned limits, constrained-kernel variants) exist. Whether to
define them is decision **D5**.

### UC-11 — Field-qualification reference profile (planned; not a claim)

**Status: PLANNED — not a capability claim.** No field deployment has been
executed and no `FIELD-QUALIFIED` tier is asserted here. The canonical
campaign plan is
[plans/2026-11-05-v0.4.0-field-qualification.md](plans/2026-11-05-v0.4.0-field-qualification.md).
This section becomes an evidence-backed tier only when the filled field
report is linked from §7 and the support decision document is published.

This is the narrow, reproducible profile Prompt 06 will exercise. It is
deliberately **single-host** because that is the declared qualified/supported
envelope. Multi-host TCP transport is implemented and lab-exercised, but it is
not qualified or supported, so a multi-node deployment would not exercise a
supported product path. The Prompt 06 example of one control plane plus two or
three compute nodes is therefore out of scope for this field profile; multi-host
qualification belongs to the cluster E13 lane.

| Aspect | Profile (planned) | Boundary |
|---|---|---|
| Topology | One host runs `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, and nginx; internal listeners loopback; nginx is the edge | Multi-host and remote nodes: outside this single-host field profile; node-only packaging: code-supported, but not field-qualified here (D2) |
| Host | Ubuntu 24.04 noble amd64; **bare metal preferred**. A KVM-capable cloud VM is allowed only when it exposes `/dev/kvm`, and it is recorded as virtualized — never described as bare metal. Hardware is recorded, not promoted to a qualified minimum | arm64 unsupported; no qualified hardware minimum (§7) |
| VMM | Cloud Hypervisor **v53.0**, digest-verified by the installer | Serial-console containment boundary remains (#345/#409) |
| Artifacts | Published **`.deb`** set for the tag, installed by the published quick installer pinned to that tag; the upgrade drill starts from the previous published RC's tarball and moves to the candidate's packages | RPM built but unexercised; no source builds or local patches |
| Storage | Local directory + **LVM** only, through per-volume `storage_class` | iSCSI, Ceph, Volvisor, shared/multi-host storage excluded |
| Network | Default single-host bridge; operator policy materialized at attach and on update; DP4 baseline for an empty ruleset | VLAN (#517), fabric/VXLAN, multi-host L2 excluded |
| Lifecycle | Core-managed authority; **stop-first** operator flow | Pause-first convergence residual (#582) excluded |
| Workload | 3–5 VMs; repeated create/delete; start/stop/reboot; console; one live policy change; LVM attach/use/detach | Migration and backup/restore excluded |
| Upgrade | Previous published RC → current RC through the supported package upgrade; config, database, certificates, and operator account preserved | Downgrade unsupported; rolling node upgrade absent |
| Data | **Disposable qualification data only** | No backup engine (`501`); no data-protection claim |
| Duration | 21 days minimum, 30 preferred | A shorter window does not satisfy the campaign plan (Stage C / decision D2) |

**Claim boundary.** Even a passing field run of this profile would not
establish multi-host, HA/control-plane failover, backup/restore, migration,
scale/density/throughput, RPM support, arm64 support, hardware minimums, or
Volvisor. Those remain governed by §7, §9, and the transition plan.

**Stable relevance.** Field evidence from this profile is an input to the
`v0.4.0` stable decision, not a pre-approval. The stable gate also requires no
product-source changes after the final RC (a disclosed docs/evidence-only
stable-prep commit is permitted), a signed tag, verified assets, and a support
matrix no broader than the evidence.

## 6. Upgrade and lifecycle paths

| Path | Status | Statement |
|---|---|---|
| Package upgrade (deb/rpm) | **[CI-VERIFIED]** | Conffiles are `config\|noreplace`; services are not auto-restarted on upgrade (`preremove` skips stop on upgrade); SQLite migrations are forward-only; **downgrade is unsupported**; manual rollback procedure is documented in [release/package-contract.md](release/package-contract.md) ("Manual rollback procedure"). Evidence: `scripts/package/lifecycle-{deb,rpm}.sh` (fresh install, upgrade, remove, reinstall, persistent-data safety) run in `release.yml` and `package-nightly.yml`; `scripts/package/smoke-{deb,rpm}.sh` (install/remove/reinstall) in PR/nightly CI. |
| Agent drain on stop | **[QUALIFIED — KVM-VERIFIED]** | SIGTERM drains in-flight journal operations for up to 60 s; the unit's `TimeoutStopSec=75` protects the budget (unit file; m4.7 F1→F2 ordering). |
| Node-upgrade orchestration | **[CODE-SUPPORTED, UNQUALIFIED]** — partial, and narrower than documented | What exists: the compatibility-matrix boot gate (`crates/chv-controlplane-service/src/compat.rs`, wired at startup via `cmd/chv-controlplane/src/bootstrap.rs`, opt-in through `CHV_COMPAT_MATRIX_PATH`, fail-closed) and the `DrainNode` / `EnterMaintenance` / resume-scheduling gRPC handlers. What does **not** exist: the `SystemdNodeUpgrader` rolling-upgrade stack was **deleted as dead code** (PR #213, commit `26209555`); [ARCHITECTURE.md](ARCHITECTURE.md) still references it (stale — see §9). ADR-007's bundle-upgrade/one-step-rollback model is not implemented by the package lifecycle; how to present that gap is decision **D8**. |
| `chvctl upgrade` subcommands | **Removed** | `chvctl upgrade start/status/rollback/list` POSTed to BFF `/v1/upgrades` routes, which were **never registered** in the BFF router (`crates/chv-webui-bff/src/router.rs`), so the commands could not succeed. Originally recorded here as a finding (same class as the fixed #320); the dead surface was **removed** in #427. |
| Live network-policy update | **[QUALIFIED — KVM-VERIFIED]** | Policy enforcement is end-to-end: attach-time materialization plus live re-dispatch. #355 PRs #565/#566/#567 journal `UpdateNetworkPolicy` on `POST /v1/networks/update` and fan the stored ruleset out to every node with a live attached VM; the UI firewall editor that wrote a dead-end store was removed (#451), and the legacy empty-ruleset hazard is guarded (#360 → #452). An empty or never-set ruleset resolves to the DP4 baseline (DHCP/DNS/conntrack allowed, default-deny otherwise), never a bare default-deny. The 2026-11-04 nightly m4.4 leg proves the empty-ruleset baseline and a both-direction allow through the BFF on real KVM ([run 41938443045](https://github.com/o3kio/chv/actions/runs/41938443045)). Pre-fix stored-data caveats (pre-#365 NULL gateways, pre-#369 dialect rules) are repaired by re-saving the network. |
| Storage migration during upgrade | Boundary | **Pause-first stop-the-world is the only operator-facing mode (#656/#683):** the BFF, control-plane mutation service, `chvctl`, and the WebUI reject `pause_first=false` (and a missing field), so the VM is paused before any source byte is read and the transfer is correct for any write pattern at the cost of downtime equal to the full disk+memory transfer. The underlying stord↔stord disk-transfer primitive (mTLS, SHA-256 finalize digest) is qualified with a quiescent source; concurrent-write ("live") migration remains **not claimed**. #394 closed by #578; the #582 tracker items landed (#583/#584/#585/#590), with the multi-volume convergence-skew residual disclosed in the adoption record. stord-side task state is in-memory (a stord restart loses a live transfer); the control-plane migration registry is persisted and reconciled (#691). No cross-restart stord resume claim. |

## 7. Supported envelope

Only declaration-backed statements appear here. Anything not in this section
is not supported.

| Dimension | Supported statement | Source |
|---|---|---|
| Host count | **Single host for the qualified/supported envelope.** All qualification evidence is single-host (nested KVM on a shared self-hosted qualification host; 16 vCPU / 31 GiB at campaign close-out, reported as 12 vCPU / 31 GiB on the 2026-11-04 nightly runner). Multi-host transport has separate lab evidence but is not qualified or supported; see the Multi-host row. | Declaration §5; m4.9 §3; [nightly note](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/nightly-kvm-2026-11-04.md) §2 |
| VMM | Cloud Hypervisor only, pinned **v53.0** (moved from v43.0 via the #448 campaign — [campaign evidence root](evidence/vmm-requalification/v53.0/README.md); installer digest-verifies the qualified assets). The CH serial-console upstream defect (silent serial-manager thread death — present at both v43.0 and v53.0, campaign leg 02) is the recorded gate above KVM-VERIFIED; re-verify at any Cloud Hypervisor upgrade. | Declaration §3; m4.9 §3; #448 leg 02 |
| Architecture / OS | Linux x86_64; `.deb` + `.rpm`. Qualified on Ubuntu noble amd64; `.rpm` built but not exercised end-to-end on a real host. arm64 is **not** a support claim (no released artifact). | Declaration §3; m4.2; declaration §10 |
| Network profile | Single-host CHV-owned bridge overlay (local bridge + taps) with the nwd host-safety gate. Operator firewall policy materializes at attach time and on update, with the DP4 baseline for empty rulesets. Multi-host VXLAN fabric unproven. | Declaration §3 with the m4.9 §4.5 precision record; m4.4; run 41938443045 |
| Storage profiles | **Local file + LVM, both VM-integrated** through per-volume `storage_class` (#379; PRs #510/#511/#512). LVM boot volumes are provisioned create-on-open and addressed by dm-path locators; the m4.5 Leg G end-to-end run passed in the 2026-11-04 full lane. Ceph RBD / iSCSI are coded but unqualified. | m4.5 §9; [run 41938443045](https://github.com/o3kio/chv/actions/runs/41938443045) |
| Migration | **Pause-first stop-the-world is the only operator-facing mode** (#656/#683); the live/concurrent-write path is rejected. The underlying quiescent-source stord↔stord disk transfer over mTLS is qualified (m4.6). The pause-first BFF/CP/agent orchestration is CI-verified but not separately real-KVM-qualified. Multi-host migration unproven. | m4.6; [live-migration spec](specs/component/live-migration-spec.md); #578/#582 |
| Lifecycle authority | Exactly one durable CellHV Core authority per node; legacy/control-plane paths are compatibility adapters only. | Declaration §3; prompt-02 |
| Backup/restore | **Hard-fenced (`501 NOT_IMPLEMENTED`).** No execution engine or restore validation exists; tenant-data backup is the operator's responsibility. | Declaration §3; this document §5 UC-9 |
| Upgrade | Package upgrade (deb/rpm) is CI-verified; migrations are forward-only and **downgrade is unsupported**. Rolling node upgrade is absent (the `SystemdNodeUpgrader` stack was deleted in #213; ADR-007 is not implemented). The fresh-host install + package upgrade + uninstall path (#666) and the published quick installer (#556) passed on `v0.4.0-rc.1` in a clean container — [CONTAINER-VERIFIED], not bare-metal evidence. `v0.4.0-rc.2`'s clean-install path has a blocker-class data-loss defect (acknowledged API writes lost on restart/upgrade, #722), fixed in `scripts/install.sh` for `v0.4.0-rc.3`; the rc.3 quick installer still had it, fixed in `v0.4.0-rc.4` (#725). rc.4's quick installer itself has two blocker-class defects (a fresh install can complete with no enrolled node; a documented re-run destroys the enrolled identity), fixed in `v0.4.0-rc.5` (#727); the rc.4 tarball/package and upgrade path is unaffected and passed its lane. `v0.4.0-rc.5` then failed the field plan §6.4 agent-restart-with-running-VMs drill blocker-class (the VMM was killed after `TimeoutStopSec`, and a plain stop/start removed `/run/chv`, unlinking the stord/nwd sockets), fixed in `v0.4.0-rc.6` (#732); every final removal path in rc.6 also stops surviving VMMs and deletes the host network state. **`v0.4.0-rc.6` is disqualified as the field/stable base:** a clean install from the published rc.6 tarball reproduced four blocker-class defects and two operational install defects (device cgroup denied `/dev/net/tun`; swallowed `vm.boot` failure; duplicate default gateway; unwritable dnsmasq lease file; `--wipe` identity conflict; and local release mode reporting `0.3.0` while installing the rc artifact), fixed in `v0.4.0-rc.7` (B1–B5 and B7, with B6 as the visible consequence). The rc.5 post-publication lane ([42159563210](https://github.com/o3kio/chv/actions/runs/42159563210)) passed all four legs, including the published quick installer in candidate mode (node enrolled, credential persistence across a restart, WAL retained); it is evidence for the #727 installer fixes, **not** for the rc.6/rc.7 runtime or removal paths. Neither the rc.6 nor the rc.7 post-publication lane has run at tag time. See the [rc.5 evidence report](evidence/production-readiness/v0.4.0-rc5/fresh-host-qualification.md), [rc.6 blocker report](evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md), and [rc.7 release notes](release/v0.4.0-rc.7-release-notes.md). | §6; `scripts/package/lifecycle-{deb,rpm}.sh`; [fresh-host report](evidence/production-readiness/v0.4.0-rc1/fresh-host-qualification.md); [rc.5 release notes](release/v0.4.0-rc.5-release-notes.md) |
| Scale | **No concurrency, density, throughput, or requests-per-second claim.** M4.8 numbers are baselines on the qualification host only. | m4.8; m4.9 §3 |
| Multi-host | **[CODE-SUPPORTED, UNQUALIFIED] — not a supported deployment profile.** ADR-029 P1 transport is implemented: the control plane dials learned TCP endpoints over mTLS and the agent serves its managed-identity TCP listener. E01 is nested-KVM lab evidence, including a package-installed three-node lane; it is not `MULTI-HOST-VERIFIED`, `FIELD-QUALIFIED`, or a support claim. | §3.3, §5 UC-6; [ADR-029](specs/adr/029-multi-host-dispatch.md); [E01](evidence/cluster-1.0/E01-transport.md); [three-node lane](evidence/cluster-1.0/2026-12-15-e01-three-node-transport.md) |
| Volvisor | **Design-only.** ADR-028 selects Volvisor as the future storage authority; runtime integration is pending (pin/contract work upstream). The qualified storage path remains `chv-stord`. | [ADR-028](specs/adr/028-volvisor-storage-orchestration.md) |
| Hardware minimums | **No qualified minimum.** [DEPLOYMENT.md](DEPLOYMENT.md) states "Minimum 4 cores, 8 GB RAM, 50 GB disk" and labels it an **unevidenced recommendation**. ADR-011's "approximately 20 nodes" is a design target, not a qualified scale claim. | This document; [DEPLOYMENT.md](DEPLOYMENT.md) Prerequisites; ADR-011 |
| Qualification status | The full real-KVM lane (m4.3–m4.8) is green on **run 41938443045** (`e82d49a1`) and on the `v0.4.0-rc.1` lineage (`c25360a8`) in **Stage A run 42055268623** for m4.3–m4.7. Stage A's m4.8 leg failed only the pre-#702 metric-cardinality baseline (the registry families materialize on first use); the harness verdict was corrected and the **rc.2 lane [42067288852](https://github.com/o3kio/chv/actions/runs/42067288852)** is green on the rc.2 product+harness tree (`c1effc71`; the tag adds docs only). rc.3, rc.4, and rc.5 change no runtime code, so that lane remains the runtime evidence for the pre-rc.6 runtime; the installer fixes (#722/#725/#727) are covered by the fresh-host lane instead. **rc.6 changes the agent runtime, the packaged agent unit, and the removal scripts (#732), so the rc.2 lane does not cover the rc.6 restart/drain or removal paths.** Those paths are covered by unit/runtime tests, packaging tests, and a pre-publication field-host drill; no rc.6 real-KVM lane has run. **rc.6 is disqualified by its own clean install** (B1–B5, B7 in the [blocker report](evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md)); **rc.7 changes the agent unit, the boot-verdict path, the nwd dnsmasq spawn paths, three installer paths, and local-mode version reporting**, so no existing lane covers rc.7 either. rc.7's deltas are covered by targeted Rust tests, packaging contract tests, and the rc.6 pre-window mechanism probes; no rc.7 real-KVM lane or post-publication lane has run at tag time. **rc.7 is disqualified by its own pre-window upgrade drill on `field-host-1`** (B8/B9 — see the [rc.8 release notes](release/v0.4.0-rc.8-release-notes.md)). **rc.8 changes the nwd sandbox capabilities, the durable nwd topology/policy/DHCP journals, the `--wipe` durable-state cleanup, and persistent DHCP reservations**, so the rc.2 lane and the rc.6/rc.7 mechanism probes do not cover the rc.8 runtime. rc.8's deltas are covered by targeted Rust tests, packaging contract tests (22/22), and the pre-window drill evidence that reproduced B8/B9; **no rc.8 real-KVM lane or post-publication lane has run**, and neither is claimed. `main` has since advanced past rc.8 with product changes (#706 outbox adoption, #776 fixes, the Tailwind 3→4 move and dependency majors), so **`v0.4.0-rc.9` was cut from `main` on 2026-11-30** as the stable base. Its post-publication fresh-host lane passed ([46391384862](https://github.com/o3kio/chv/actions/runs/46391384862)) and the real-KVM full lane passed on the byte-identical product tree ([46438537855](https://github.com/o3kio/chv/actions/runs/46438537855), final harness); `m4.4` also passes on the literal tag when run alone ([46432615523](https://github.com/o3kio/chv/actions/runs/46432615523)). A literal-tag *full* lane fails m4.4 because m4.3's durable nwd journal survives the tag harness's teardown and is replayed — rc.9 introduced those journals, so this is a harness ordering defect, not a product result. **The §6.4 pre-window drill disqualified rc.9:** its upgrade leg passed, but the clean-install leg exited 1 because the single-owner gateway gate ran before the installer's VM attach could materialize the seeded network. `v0.4.0-rc.10` fixes that ordering and the silent seeding skips; it was qualified as an artifact (its §6.4 pre-window drills passed on `field-host-1` on 2026-12-01, [field profile](evidence/production-readiness/v0.4.0/field-qualification/00-profile-and-host.md#rc10-64-pre-window-drills-on-field-host-1-2026-12-01), its exact-tag real-KVM lane passed 6/6 on the literal tag ([run 46612877066](https://github.com/o3kio/chv/actions/runs/46612877066)), and its post-publication fresh-host lane passed 4/4 ([run 46622413438](https://github.com/o3kio/chv/actions/runs/46622413438), container tier)), but **its Stage C 21–30 day field window, opened 2026-12-01 with a clean rc.10 install and a day-1 baseline, was terminated on 2026-12-02** by a lifecycle state divergence that does not self-heal ([#798](https://github.com/o3kio/chv/issues/798)); see [01-deployment.md](evidence/production-readiness/v0.4.0/field-qualification/01-deployment.md). rc.10 is not the stable base; `v0.4.0-rc.11` carried the fix and reopened the window on 2026-12-02, but its Stage C window was superseded before completion because `pin-project-lite 0.2.18` was yanked and `v0.4.0` cannot pass its release preflight on rc.11's lockfile ([#803](https://github.com/o3kio/chv/issues/803)). `v0.4.0-rc.12` carries the one-line lockfile fix (0.2.19), was published on 2026-12-03, passed its exact-tag real-KVM lane 6/6 on the literal tag ([run 47094630524](https://github.com/o3kio/chv/actions/runs/47094630524)) and its post-publication fresh-host lane 4/4 ([run 47094636952](https://github.com/o3kio/chv/actions/runs/47094636952), container tier), and opened its Stage C window with a clean install at 2026-12-03T12:16:44Z; day 1 completed, then the window closed on 2026-12-04 when #815/#816 landed on `main`. rc.12 is not qualified, a new `v0.4.0-rc.13` is required, and no completion result is claimed. #666's fresh-host demonstration passed on `v0.4.0-rc.1` in a clean container (run [42042149140](https://github.com/o3kio/chv/actions/runs/42042149140)), which is [CONTAINER-VERIFIED], not bare metal; #556's published quick installer passed in the same run. The rc.3 post-publication lane ([42139285660](https://github.com/o3kio/chv/actions/runs/42139285660)) is green on the tarball/package path, but its quick leg did not run the persistence gate and the rc.3 quick installer is defective. The rc.4 post-publication lane ([42148690329](https://github.com/o3kio/chv/actions/runs/42148690329)) passed tarball, packages, and upgrade, but its quick leg failed `node enrolled and visible`; the rc.4 quick installer is defective and fixed in rc.5 (#727). The rc.5 post-publication lane ([42159563210](https://github.com/o3kio/chv/actions/runs/42159563210)) passed all four legs, including the quick leg in candidate mode (an enrolled node and credential persistence across a control-plane restart); it is evidence for the #727 installer fixes only, and rc.5 was superseded by rc.6 for the restart defect. **rc.6 is disqualified by its clean-install blocker report and superseded by rc.7.** See the [rc.5 evidence report](evidence/production-readiness/v0.4.0-rc5/fresh-host-qualification.md), [rc.6 blocker report](evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md), and [rc.7 release notes](release/v0.4.0-rc.7-release-notes.md). | [nightly note](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/nightly-kvm-2026-11-04.md) §4–§5; [fresh-host report](evidence/production-readiness/v0.4.0-rc1/fresh-host-qualification.md); Stage A run 42055268623 |

**Pending:** Prompt 06 (reference deployment / field qualification) will add the
first field-evidence tier and is not pre-claimed here. The current release
support matrix is
[`release/v0.4.0-rc.18-support-matrix.md`](release/v0.4.0-rc.18-support-matrix.md);
it governs the rc.18 artifact only, and the historical
[rc.8 matrix](release/v0.4.0-rc.8-support-matrix.md) remains the record for
the rc.8 artifact. `v0.4.0-rc.18` is a pre-release, not a stable support
announcement. **rc.8 is no longer the
stable base:** `main` received product changes that no rc lane had exercised,
so `v0.4.0-rc.9` was cut from `main` on 2026-11-30 to supersede it; rc.9 was
then disqualified by its own pre-window clean-install drill (the seeded default
network was never materialized because the single-owner gate ran before the VM
attach), so `v0.4.0-rc.10` superseded it as an artifact; rc.10's exact-tag
real-KVM lane (6/6), post-publication fresh-host lane (4/4) and §6.4
pre-window drills passed, but its Stage C field window was **terminated on
2026-12-02** by a lifecycle state divergence that does not self-heal
([#798](https://github.com/o3kio/chv/issues/798)). rc.10 is no longer the
stable-base candidate; `v0.4.0-rc.11` carried the fix and reopened the 21–30
day window on 2026-12-02, but its window was superseded before completion
because `pin-project-lite 0.2.18` was yanked and `v0.4.0` cannot pass its
release preflight on rc.11's lockfile
([#803](https://github.com/o3kio/chv/issues/803)). `v0.4.0-rc.12` carries the
one-line lockfile fix (0.2.19), was published on 2026-12-03, passed its
exact-tag real-KVM (6/6) and fresh-host (4/4) lanes, and opened its Stage C
window with a clean install at 2026-12-03T12:16:44Z; day 1 completed, then
the window **closed on 2026-12-04** when #815/#816 landed on `main`. rc.12 is
not qualified, no completion result is claimed, and a new `v0.4.0-rc.13` is
required (see the 2026-12-04 amendment in the
[field qualification plan](plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-04--rc12-window-closed-by-post-rc12-fixes-rc13-required)).
`v0.4.0-rc.2` is retained only
as a historical, disclosed-defective build; the rc.3 quick installer is
likewise disclosed as defective and superseded by rc.4, rc.4's quick installer
is disclosed as defective and superseded by rc.5, `v0.4.0-rc.5` is disclosed
as defective for agent restart with running VMs and superseded by rc.6,
`v0.4.0-rc.6` is disclosed as defective for the default clean-install and
superseded by rc.7, and `v0.4.0-rc.7` is disqualified by its own pre-window
drill (B8: dnsmasq could not bind UDP/67 without `CAP_NET_BIND_SERVICE`;
B9: an nwd restart lost the in-memory topology table, so the next policy
update failed `NOT_FOUND`/`DISPATCH_FAILED`) and superseded by rc.8.

## 8. Open design decisions

None of these is decided by this document. Each row names the decision, the
options, the trade-offs, and what would unblock it.

| # | Decision | Options | Trade-offs | What unblocks it |
|---|---|---|---|---|
| D1 | Multi-host dispatch: how can a control plane reach remote agents? | (a) Add an opt-in TCP gRPC listener to `chv-agent` (mTLS, node-cert identity). (b) Declare single-host-only and document it. (c) Stage both: document single-host now, land the listener behind a feature flag later. | (a) Unblocks real multi-host but adds an exposed listener, new attack surface, and requires MULTI-HOST-VERIFIED evidence that the current infrastructure cannot produce (declaration §5). (b) Honest and cheap, but strands the code-supported enrollment protocol and the documented console routing. (c) Keeps both paths open, but carries undecided surface area longer. | **Resolved 2026-11-03 — ADR-029 selects a refined option (a).** [ADR-029](specs/adr/029-multi-host-dispatch.md) ratifies the opt-in agent TCP gRPC listener with mandatory mTLS, split node identities, a dedicated control-plane client CA, and learned endpoints. E01 implemented that transport ([#863](https://github.com/o3kio/chv/issues/863)) and exercised it on nested-KVM labs. The tier remains **[CODE-SUPPORTED, UNQUALIFIED]**: the supported envelope stays single-host, and E13 owns `MULTI-HOST-VERIFIED`. The original 2026-10-30 option-(b) declaration is historical, not the current transport status. |
| D2 | `chv-node` package dependency: keep or relax the hard dependency on `chv-controlplane`? | (a) Keep. (b) Drop to `recommends`/`suggests`. (c) Split a `chv-node-common` and make the CP dependency explicit only in a meta-package. | (a) Simple, matches the qualified single-host topology; installs a useless control plane on every future node host. (b) Correct shape for node-only hosts, but changes tested install semantics and can produce half-provisioned hosts (CP fails closed anyway). (c) Cleanest dependency graph, most packaging work. | D1: node-only hosts only matter if multi-host dispatch exists. [2026-11-02: ADR-029 does not decide D2. The transition plan sequenced the package split after remote dispatch.] [2026-12-11: **Resolved — the hard dependency was dropped.** `chv-node` declares only its runtime tools (`dnsmasq`/`qemu-img` hard, `wireguard-tools`/`genisoimage` recommends on rpm; deb equivalents); nfpm is authoritative. A `chv-node-common` split is not planned unless multi-host changes the packaging shape.] |
| D3 | Serving the UI from packages | (a) Headless-only posture: document `chvctl` as the package-mode interface; UI requires install.sh. (b) Document an operator-provided reverse proxy against `/usr/share/chv/ui` + the BFF/console proxies. (c) The deb configures nginx itself (or ships a snippet). (d) Serve the UI from `chv-controlplane` itself (tower-http `ServeDir` from disk, opt-in `[webui]` config section). | (a) Cheapest, narrows the product. (b) Flexible, pushes TLS/edge concerns to the operator with no contract. (c) Best out-of-box parity with install.sh, but adds a web-server dependency and edge ownership to the packages. (d) Out-of-box parity without an edge dependency, but adds a serving surface to the binary and needs its own qualification. | **Resolved 2026-10-03, phased: interim (b), target (d); (c) rejected.** Interim: the packages ship an example nginx conf (`/usr/share/chv/examples/chv-example.conf`) plus operator docs ([DEPLOYMENT.md](DEPLOYMENT.md) "Serving the Web UI in package mode"); serving-from-packages is [CODE-SUPPORTED, UNQUALIFIED] until a container qualification leg exists. Target: serve from the binary — tracked in #447. (c) is rejected permanently: it breaks the fail-closed "packages provide layout only" contract (§4) and forces nginx onto every host. [2026-10-07, #447:] target (d) implemented — `tower-http` `ServeDir` from disk behind an opt-in `[webui]` config section (`enabled`, default `false`; `dir`, default `/usr/share/chv/ui`), prefix-guarded static fallback with SPA and cache headers in `admin_router`; `install_nginx` and the example conf shrunk to proxy-only edges; the `/ws/` console proxy stays at the edge by decision (maintainer-ratified 2026-10-07). [2026-10-08, #549:] the container package-smoke leg ran and passed (`scripts/package/smoke-webui.sh`, wired into `package-pr.yml`) — serving-from-packages moved [CODE-SUPPORTED, UNQUALIFIED] → [CONTAINER-VERIFIED] (§5 UC-3). |
| D4 | Air-gapped support | (a) Not supported; state it. (b) Document an offline recipe from the existing escape hatches (`INSTALL_CHV_TARBALL_PATH`, `INSTALL_CHV_SKIP_DEPS`, `INSTALL_CHV_SKIP_CLOUD_HV`, pre-staged images). (c) Add a first-class offline mode to the installer. | (a) Free, loses sovereign/edge adopters the positioning targets. (b) Cheap documentation work; the hatches exist but are untested as a recipe. (c) Real installer work plus a qualification leg. | Maintainer priority; a qualification leg if (b) or (c). |
| D5 | Edge / resource profiles | (a) None; the current units and defaults are the only profile. (b) Document one "small" profile (documented unit overrides). (c) Ship alternate unit/config variants in the packages. | (a) Honest, no false edge signal. (b) Documentation-only, unqualified. (c) Real surface area, needs evidence on constrained hardware. | Field evidence from Prompt-06; ADR-011 positioning vs. actual demand. |
| D6 | Installer VMM pin reconciliation | (a) Change `scripts/install.sh` to download the qualified pin (v43.0). (b) Re-qualify against the newer VMM and move the pin. (c) Make the VMM version an installer variable with the qualified pin as default. | (a) Aligns installer with evidence; pins all installs to a VMM with a known serial-console defect (contained, not cured — m4.9 §3). (b) Gets fixes but requires full re-qualification and re-verification of the #345/#409-class thread-name coupling. (c) Flexible, but a default that differs from evidence is a footgun either way. | **Resolved 2026-10-03 — option (a) implemented**: the installer downloads the qualified v43.0 pin (#422); the v51.1 drift is closed. Follow-up (2026-10-03): upstream stable is now **v53.0** (released 2026-07-12); the resulting 10-release gap is deliberate — the recorded path to close it is option (b), tracked as issue **#448** (see the §9 CVE disclosure for what the gap costs). **Resolved 2026-10-03 (later) — option (b) implemented**: the #448 campaign re-qualified v43.0 → v53.0 on the qualification host across six evidence legs (anchor kvm-smoke; serial-console re-check; M4.3 lifecycle — the #345 stop wedge not reproduced at v53 with a v43 control reproducing it; M4.6 migration; M4.2/M4.4/M4.5 smokes; security regression — CVE-2026-27211 closed with runtime proof, CVE-2026-45782 closed at records tier, no new advisories, no new regressions). The pin moves to **v53.0** with download digest verification; Landlock stays off (the CVE closes via the version move — `backing_files=false` + the agent's existing `image_type` pinning, leg 06 §4.2); the silent serial-manager thread death remains upstream-unfixed at v53.0 and is carried by existing containment (adaptations tracked: #469; the merged #284 rotation and #410 heal detector carry the rest). [Campaign evidence root](evidence/vmm-requalification/v53.0/README.md). |
| D7 | TLS termination at the edge | (a) Keep `:80` plaintext as the documented default; recommend TLS in nginx. (b) Make the installer configure TLS by default (self-signed or operator cert). | (a) Matches all qualified evidence; ships plaintext by default in a product positioned for sovereign environments. (b) Stronger default posture; no qualified evidence for the TLS-edge shape, cert-management burden lands on install.sh. | Prompt-06 deployment profile; security review appetite. |
| D8 | Presenting ADR-007 (upgrade/rollback policy) against reality | (a) Mark ADR-007 as aspirational relative to the shipped lifecycle and point here. (b) Update ADR-007 to the qualified package-upgrade model. (c) Re-implement the rolling-upgrade stack (deleted in #213) and qualify it. | (a) Cheap, leaves a stale-looking ADR. (b) Honest and small, narrows the design promise. (c) Largest effort, restores the designed capability, needs qualification evidence that does not exist. | Maintainer decision on whether node rolling upgrade is roadmap or non-goal; the dead `chvctl upgrade` surface was removed via #427, so option (c) would also require re-adding a client surface (§6). |

## 9. Known boundaries and residual risk

Consolidated from [m4.9 §3](evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.9-status.md).
Nothing here is a surprise; each item is disclosed in the milestone that
found it.

**Infrastructure-provability boundaries:**

- Host reboot is not provable on the qualification topology; the
  four-daemon cold restart + cold reconcile leg is the labeled subset.
- Lifecycle evidence is single-VM, single-node, serial. Concurrency evidence
  is limited to the bounded M4.8 read/write workload.
- Nested virtualization only; bare-metal KVM behavior is not separately
  evidenced.
- All M4.8 numbers are baselines on this host; no scale claims derivable.
- Multi-host qualification is unprovable on the qualification infrastructure
  (declaration §5); qualified capability is capped at KVM-VERIFIED. E01's
  nested-KVM transport labs do not change that boundary or create a supported
  multi-host profile.

**Still-true boundaries (worst-first; reconciled with the issue tracker on
2026-11-05):**

- **#345/#409 (Cloud Hypervisor side)** — the Cloud Hypervisor control-loop
  hang after guest poweroff and the silent serial-manager thread death are
  **contained, not cured**, at the v53.0 pin. Upstream has fixed parts of the
  chain (Pty flush gate + socket fd leak, v50.0 #7502; pre-connect output
  buffering, v53.0 #8322), but per source inspection the serial-manager
  thread death is still present at v53.0. CHV's containment (reboot rotation,
  drain-then-close, console healing, `/proc`-proven dead-thread heal) carries
  the boundary, and the gate above KVM-VERIFIED survives any pin move,
  including the #448 campaign. Re-verify at every Cloud Hypervisor upgrade.
- **Migration is stop-the-world only.** Pause-first is the only
  operator-facing mode (#656/#683); live/concurrent-write migration is not
  claimed. The underlying stord↔stord primitive assumes a quiescent source;
  its dirty bitmap observes only stord-mediated writes, and the write canary
  / finalize digest turn a concurrent write into a fast or late *failure*,
  never a claimed live migration. One disclosed #582 residual remains: in
  multi-volume skew an early volume can declare convergence while a later
  volume is still in bulk copy, starting the memory-phase timeout budget
  early (the migration still completes correctly; a telemetry-contract
  change is needed to close it). stord-side task state is in-memory, so a
  stord restart loses a live transfer; the control-plane registry is
  persisted and reconciled (#691).
- **M2.5 delete retention: partially fixed; a narrower #974 residual remains.**
  #792 (merged in PR #824, shipped in rc.14) removed the operator-visible
  `Deleted` tombstone, clears `volume_desired_state.attached_vm_id`, and
  releases the VM's DHCP reservation after a successful delete. The internal
  `vms` row remains only as an idempotency/audit tombstone. Materialized
  volumes are intentionally **detached and retained** with their backing
  files; explicit `volume delete` is the destructive action. For a failed
  create, #1015 releases a never-materialized boot volume at a fresh
  generation with no observed row or artifact. The remaining **#974** problem
  is safe reclamation of the resulting detached, never-materialized boot-volume
  rows (and any partially materialized artifact): the row has no owner/product
  delete path on core-managed nodes, and a row delete cannot prove artifact
  absence. It is deferred post-stable; #792 retention for materialized volumes
  is unchanged. Evidence: [rc.19 day-1](evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md)
  and the [Phase 1 three-node refresh](evidence/cluster-1.0/2026-12-15-phase1-three-node-refresh.md).
- **CP-orchestrated migration** (`agent migrate_vm`) fails closed in
  core-managed mode by design (single-writer enforcement); M4.6 drives
  stord↔stord directly and makes no claim about the legacy CP path.
- **The dnsmasq runtime path is hardcoded to `/run/chv/nwd`**
  (`crates/chv-nwd-core/src/dns.rs`) — a single-host assumption.
- **Cross-restart snapshot-lifecycle edge** — a stord restart does not
  rehydrate handles taken before the restart (#376 side effect).
- **#336 (resolved in this release)** — the `CHV_JWT_SECRET` fallback that
  coupled S3 credential encryption to the JWT signing secret has been removed.
  Credential encryption now requires the dedicated key file (or explicit
  config key / deprecated env key) and fails closed otherwise.
- **#700 — `chv-agent` and `chv-stord` share the `chv` user.** A compromised
  stord process can read agent Core state, the legacy cache, and the agent
  API socket; a compromised agent can read/write storage files and the stord
  socket. The systemd `ReadWritePaths` sandbox limits writes but is not a
  same-UID read-confidentiality boundary. The dedicated-user split and its
  socket/volume permission contract are specified in
  [service-user-isolation.md](specs/ops/service-user-isolation.md) and remain
  a disclosed residual.
- **#706 — audit crash window (partly closed).** The remaining window is the
  post-hoc direct insert: the audit row is written after the mutation's
  handler returns, so a crash between commit and insert can leave a mutation
  unrecorded. The transactional outbox (migration `0071`, dispatcher in
  `chv-controlplane`) closes it for the adopted paths, where the evidence row
  commits in the mutation's own transaction and is dispatched afterwards:
  the nine adopted BFF routes (users create/update/delete, tokens
  create/revoke, networks create/update/delete, and the final transaction of
  `vm.import`), the three gRPC enrollment RPCs, all five reconcile RPCs, the
  five gRPC node-lifecycle transitions (pause/resume scheduling, drain,
  enter/exit maintenance), and the three volume snapshot-family RPCs. On those
  paths a crash leaves a `pending` row — evidence is delayed, not lost.
  `EnrollNode` couples the row only to its final write; the earlier
  bootstrap-token consumption and node/inventory commits are not covered. The
  window still applies to every other audited path, notably the rest of the
  gRPC `LifecycleService` (`StartVm`, `CreateVm`, `StopVm`, `RebootVm`,
  `DeleteVm`, `ResizeVm`, `PauseVm`, `ResumeVm`, `PowerButtonVm`, volume
  attach/resize/clone, network lifecycle, `MigrateVm`, `UpdateOverlay`, and the
  `Unimplemented` shims), the BFF twins of the adopted gRPC intents
  (`POST /v1/nodes/mutate` and the three `/v1/volumes/*snapshot*` routes),
  `vm.delete`, `volume.delete`, the guest-agent browser routes, and the denial
  writer's queued rows on shutdown. mTLS-interceptor denials
  (missing, unparseable, or revoked certificate) now write a durable anonymous
  `audit_log` row (`action=interceptor_denied`, `outcome=denied`,
  `status_code=401`, `path=<gRPC service>`, 60s
  per-`(service, reason, peer)` dedupe) instead of only metrics/logs.
  See [audit-log.md](specs/component/audit-log.md) and the
  [audit-outbox runbook](runbooks/audit-outbox.md). Tracked in #706 for the
  remaining outbox slices.
- **#709 — fixed in the rc.2 build.** In the `e82d49a1` candidate the
  first-enrollment `ReportBootstrapResult` was sent on the pre-enrollment
  certificate and rejected by the peer-node-id check, so a fresh install did
  not record bootstrap success and audited a spurious denial. The fix
  reports the result on the issued node identity. The rc.2 qualification
  deploy leg now asserts `node_bootstrap_results.success = 1` for the node
  after first enrollment (run
  [42067288852](https://github.com/o3kio/chv/actions/runs/42067288852));
  Stage A (`c25360a8`) exercised
  enrollment but did not yet assert the row.
- **#711 — fixed in the rc.2 build.** In the `e82d49a1` candidate a VM
  created before an agent restart was detached but its stord session could
  not be closed (the M2.2a residual). The fix marks the session `detached`
  and closes it after detach. The rc.2 lane's F7 leg deletes a base VM
  created before an agent restart and asserts zero live stord sessions (run
  [42067288852](https://github.com/o3kio/chv/actions/runs/42067288852));
  Stage A recorded the same zero-session result on `c25360a8`. No VM remains
  attached and the backing is retained in either case. Under the current #792
  semantics that retention is the expected detach-and-retain behavior for a
  materialized volume; #974 owns the narrower never-materialized boot-volume
  residual. Sessions orphaned by a crash on a
  **pre-upgrade** stord (the old detach left `runtime_status = "open"`) are
  not reclaimed by the VM-delete sweep, because they are indistinguishable from
  a live opened-but-attach-pending session; `DeleteVolume` closes every session
  with no attached VM before destroying, so these orphans clear on volume
  destroy. A session still attached to a VM keeps the destroy refusal.
- **Multi-stord-per-host metrics** — more than one stord on a host must set
  distinct `metrics_bind` values (the harness now uses ephemeral ports; the
  operator requirement is documented in [DEPLOYMENT.md](DEPLOYMENT.md)).
- **Pre-fix stored-data caveats** — pre-#365 NULL gateways and pre-#369
  dialect rules are repaired by re-saving the network; pre-#481
  imported/template volumes remain ownerless and admin-only.
- **The UI itself was not re-qualified end-to-end in prompt-04**; scenario
  evidence is chvctl/BFF/API-driven (the 2026-11-04 lane also drives the
  network-policy path through the BFF). The declaration's "UI/BFF/CLI:
  supported for the reference deployment" remains scoped to the exercised
  surfaces.
- **Backup/restore is hard-fenced** (§5 UC-9), not DR-validated.
- **Multi-host qualification and Volvisor integration remain unclaimed** —
  ADR-029's multi-host transport is implemented and lab-exercised, but it is
  not qualified or supported. ADR-028's Volvisor storage orchestration remains
  design-only and unintegrated. No `MULTI-HOST-VERIFIED`, field-qualified
  multi-host, or Volvisor capability is claimed.

**Resolved since close-out (history preserved, not a boundary):**

- **Pinned-VMM CVE exposure — CLOSED 2026-10-03 (D6 option (b)).** The former
  v43.0 pin was in the affected range of CVE-2026-27211
  (GHSA-jmr4-g2hv-mjj6) and CVE-2026-45782 (GHSA-f47p-p25q-83rh); both close
  at v53.0, with runtime proof for CVE-2026-27211 —
  [campaign leg 06](evidence/vmm-requalification/v53.0/06-security-regression.md).
- **#368 → #484** — a transient effector failure no longer terminally fails a
  journaled VM create: a bounded orchestrator pass issues a new `RecreateVm`
  operation per attempt (10 s / 20 s / 40 s backoff, at most 3 attempts),
  then marks the VM terminally Failed with `CREATE_REDRIVE_EXHAUSTED`. A
  re-drive is always a new operation, never a resurrection of a terminal one.
- **#378 → #495** — the volume snapshot family (snapshot/clone/restore/
  delete-snapshot) is rejected at accept time on core-managed nodes: HTTP 400
  before any journaling (no operations row, no desired-state intent, no clone
  target row), keyed on the node authority mode carried in inventory and
  failing open on an unknown mode; the agent-side `Unimplemented` dispatch
  refusal remains the enforcement backstop.
- **#355 → #565/#566/#567; #360 → #452** — network policy now dispatches
  end-to-end (journaled update → fan-out to nodes with live attached VMs),
  the dead UI firewall editor was removed (#451), and legacy empty-ruleset
  call sites are guarded.
- **#394 → #578 (+ #583/#584/#585/#590)** — pause-first stop-the-world mode
  is the operator answer to concurrent writes; the write canary (#571) and
  the bound FinalizeAck wait (#683) carry the failure paths. The live path
  stays fail-closed at the API surface until it is proven.
- **#379 → #510/#511/#512** — LVM is VM-integrated through per-volume
  `storage_class`, with create-on-open, real-class inventory, accept-time
  rejection for unsupported classes, and dm-path locators. The m4.5 Leg G
  end-to-end run is green in the 2026-11-04 full lane.
- **#384/#385/#386, #401/#402, #351, #372** — clone/upsert TOCTOU and
  last-writer-wins (#384), respawned-stord config fidelity (#385), owner
  stamping for imported/template volumes (#386, #481), independent migration
  halves (#401, #483), migration-rejection observability (#402, #479),
  delete-path kill-refusal (#351, #415), and the chvctl↔BFF contract drift
  (#372, #519–#521) are fixed on `main`. The pre-fix data caveats above
  remain.
- **Installer and agent-restart defect lineage (#722/#725/#727/#732), rc.6
  clean-install blockers (B1–B5, B7), and rc.7 pre-window blockers (B8/B9) —
  fixed in rc.8; rc.9 was cut from `main` on 2026-11-30 but is disqualified by
  its own clean-install drill, rc.10's field window was terminated on
  2026-12-02 (#798), and rc.11's window was superseded before completion by
  the yanked `pin-project-lite 0.2.18` (#803). rc.12 was published on
  2026-12-03 and opened its window that day, but the window **closed on
  2026-12-04** when #815/#816 landed on `main`; rc.12 is not qualified. rc.13
  through rc.17 were superseded before completing their windows, and
  `v0.4.0-rc.18` was superseded as the stable base on 2026-12-14 after its
  window opened but before completion (not qualified). `v0.4.0-rc.19` was
  published on 2026-12-14 and opened its Stage C window that day, but its
  exact-tag real-KVM lane has not run and it is not qualified. The first Phase
  1 product merge then invalidated that window; rc.19 is superseded as the
  stable base.**
  `v0.3.0`, `v0.4.0-rc.1`, and `v0.4.0-rc.2` could lose API writes
  acknowledged during the install process lifetime (a direct `sqlite3` write
  unlinked the WAL the live control plane still held open); fixed in
  `scripts/install.sh` for rc.3 (#722) and in the quick installer for rc.4
  (#725). rc.4's quick installer then had two further blocker-class defects:
  a fresh install could complete with no enrolled node (the agent started
  before the offline admin writes), and a documented re-run destroyed the
  enrolled agent identity (deleted cache + consumed one-time token +
  `RuntimeDirectory=chv` wiping `/run/chv`). Both are fixed in rc.5 (#727).
  rc.5 itself then failed the §6.4 agent-restart drill blocker-class: the
  unit-level causes (`RuntimeDirectory=chv` deleting the stord/nwd sockets,
  `KillMode=mixed` killing the VMM cgroup, and the shutdown drain never
  unblocking the serial reader) are fixed in rc.6 (#732), together with every
  final removal path stopping surviving VMMs and deleting the host network
  state. rc.6's own clean install then reproduced six further defects: the
  packaged device cgroup denied `/dev/net/tun` (no VM could boot with a NIC),
  `start_vm` reported success on a failed `vm.boot`, the legacy `chvbr0` and
  nwd's bridge both owned the seeded default gateway, dnsmasq had no writable
  lease file, `--wipe` regenerated the node identity while retaining the old
  Core store (an `Identity(Conflict)` crash loop), and local release mode
  reported `0.3.0` while installing the rc artifact. rc.7 fixes B1–B5 and B7,
  adds the post-boot NIC assertion (B6), and makes `--wipe` remove the
  identity-bound authority state after every Core writer stops. rc.5's quick
  installer worked around the runtime-dir wipe by restarting stord/nwd after
  the agent stop. The rc.5 post-publication lane
  ([42159563210](https://github.com/o3kio/chv/actions/runs/42159563210))
  then passed all four legs, including the published quick installer in
  candidate mode (node enrolled, credential persistence across a restart, WAL
  retained); that evidence covers the #727 installer fixes, not the rc.6/rc.7
  runtime, network, or removal paths. Upgrading fixes the installers, the
  restart/drain path, the boot verdict, the DHCP lease file, and the running
  process's durability; a fresh install or `--wipe` rebuild creates a single
  gateway owner, while a package-only upgrade needs the documented one-time
  legacy-`chvbr0` removal. Upgrading cannot restore writes or VMs
  already lost, and a VM that lost its NIC under rc.6 must be deleted and
  recreated. The tarball/package path was unaffected by the rc.4
  quick-install defects and passed the rc.4 lane. The rc.7 pre-window upgrade
  drill on `field-host-1` then reproduced two further blocker-class defects:
  the non-root nwd unit lacked `CAP_NET_BIND_SERVICE`, so dnsmasq could not
  bind the DHCP server port (B8), and an nwd restart discarded the in-memory
  topology table, so the next policy update failed `not found: topology <id>`
  and the operation ended `DISPATCH_FAILED` (B9). rc.8 fixes both (capability
  grant plus a durable topology/policy/DHCP-reservation journal that replays
  on startup), adds persistent DHCP reservations, and makes `--wipe` remove
  identity-bound durable state. The rc.7 → rc.8 upgrade requires the
  documented nwd restart ordering so the journal replay seeds rc.8 nwd; a VM
  re-create or clean rc.8 install repopulates any pre-journal state.

**Documentation drift recorded at authoring time (not all of it is fixed in
this pass):**

- [ARCHITECTURE.md](ARCHITECTURE.md) still describes `SystemdNodeUpgrader`
  at `crates/chv-controlplane-service/src/systemd_upgrader.rs`; that file was
  deleted in PR #213. The ADR-007 presentation gap is decision D8.
  *(Resolved after this document was written: PR #433 rewrote the
  ARCHITECTURE.md upgrade section to the surviving surfaces, and the
  `chvctl upgrade` dead surface was removed per #427.)*
- [release/package-contract.md](release/package-contract.md) contradicts
  itself on whether `chv-node` includes `chvctl` (nfpm is truth: it does
  not).
- `packaging/config/chv.yaml` shipped `authority_mode: legacy` while every
  shipped `.toml` config selected core-managed (§10) — resolved via #424.
- `scripts/install.sh` formerly defaulted to the `cellhv/chv` repository and
  downloaded Cloud Hypervisor v51.1 (§5 UC-1, decision D6; also the
  `get.cellhv.com` hosting design in [DEPLOYMENT.md](DEPLOYMENT.md)). The
  repository is now canonical at `o3kio/chv` (`kubedoio/chv` returns HTTP 301
  there; the installer default follows it), and the installer pins the
  qualified v53.0 (#448). `get.cellhv.com` is **not stood up** (NXDOMAIN);
  [DEPLOYMENT.md](DEPLOYMENT.md#hosting-the-installer-getcellhvcom) keeps only
  the optional hosting design — it is not a live command.

## 10. Legacy and unsupported surfaces

The following surfaces are **not part of any supported topology**. Do not
deploy them; do not file evidence against them.

| Surface | Status | Why fenced |
|---|---|---|
| `docker-compose.yml`, `docker-compose.prod.yml` | `docker-compose.yml`: Legacy / DEV-ONLY; `docker-compose.prod.yml`: Legacy / UNMAINTAINED (both explicit in-repo banners) | **The image builds on amd64; the stacks remain unsupported.** Neither compose file provisions TLS/mTLS material or a bootstrap token, and the control plane fails closed without them by design, so the stacks do not run end-to-end as configured. Use the `.deb`/`.rpm` packages or `scripts/install.sh`. |
| `Dockerfile`, `deploy/entrypoint.sh` | DEV / LAB convenience only (explicit in-repo banner) | The image builds on amd64 (Rust 1.98.1 pin, protoc/cmake, `VERSION`, digest-verified Cloud Hypervisor v53.0); non-amd64 builds fail fast because the pinned VMM assets are x86_64-only. It is useful for local iteration and image-build smoke checks, but it is not a supported deployment path. |
| Legacy `chvbr0` host bridge/NAT bootstrap | Opt-out dev convenience (`INSTALL_CHV_NO_BRIDGE=1`) | Qualified networks are API-created and `chv-nwd`-managed (`br-<net_id>` or its 15-char hashed form). |
| `authority_mode = "legacy"` | Compatibility adapter only | Explicit opt-in; the agent logs a warning. Qualified posture is core-managed everywhere. |
| `packaging/config/chv.yaml` (`/etc/chv/chv.yaml` in `chv-node`) | Reference-only | Ships `authority_mode: core-managed` (aligned with the shipped `.toml` configs via #424). No daemon consumes it for authority selection. |
| `docs/examples/bootstrap.sh` | Manual helper | Points operators to `scripts/install.sh`; not a supported install path. |
| BFF backup manager | Hard-fenced (`501 NOT_IMPLEMENTED`) | No execution engine. The API and WebUI surface are disabled rather than left as a broken no-op; tenant-data backup is the operator's responsibility (declaration §3). |
| `chvctl upgrade` subcommands | Removed | Targeted unimplemented BFF routes (§6); removed via #427. |

## 11. Source-of-truth map

| Document | Owns | Relationship to this document |
|---|---|---|
| **This document** (`docs/DEPLOYMENT-ARCHITECTURE.md`) | Deployment architecture: components, interface/port contract, provisioning model, topology + use-case tiers, upgrade paths, supported envelope, open design decisions | Authoritative for the above; all other docs link here for architecture and tier claims. |
| [DEPLOYMENT.md](DEPLOYMENT.md) | Single-host operator how-to (quick start, manual steps, multi-node console routing, installer hosting) | How-to only; its hardware minimums are labeled an **unevidenced recommendation** in §7. |
| [release/PIPELINE.md](release/PIPELINE.md) | Release engineering: versioning, CI/CD, artifact pipeline | Links here for what the artifacts deploy. |
| [release/package-contract.md](release/package-contract.md) | The package contract: contents, ownership, upgrade/rollback procedures | nfpm configurations remain the mechanical truth for contents (§2.4). |
| [PACKAGING.md](PACKAGING.md) | Packaging overview and operator package steps | Links here for topology and tiers. |
| [OPERATIONS.md](OPERATIONS.md) | Day-2 operations: monitoring, CLI reference, live-database access, multi-node operations | Day-2 only. |
| [install/](install/) (channels, debian-ubuntu, rhel-rocky-alma, from-github-release, uninstall) | Per-distro install instructions | Use the canonical `o3kio/chv` repository URLs; `kubedoio/chv` 301-redirects there. The installer/repository resolution is recorded in §5 UC-1. |
| [runbooks/](runbooks/) | Incident procedures (control-plane DR, full-site recovery, snapshot restores) | DR procedures; the DR *claim* boundary is §5 UC-9. |
| [ARCHITECTURE.md](ARCHITECTURE.md) | System design and data flow | The deleted upgrade stack and the removed `chvctl upgrade` surface are recorded there in past tense; this document supersedes on deployment matters. |
| [specs/adr/](specs/adr/) | Design authority | ADRs are decisions; this document records their qualification tier (for example ADR-021 is DESIGN-ONLY). |
| [evidence/](evidence/) (frozen prompt-04 milestones) | Proof | Every [QUALIFIED — KVM-VERIFIED] label here cites a milestone doc. |
| [prompts/production-readiness/](prompts/production-readiness/) | Campaign definitions | Prompt 06 is pending and will extend §5 and §7 when it has field evidence. The current [v0.4.0-rc.18 support matrix](release/v0.4.0-rc.18-support-matrix.md) governs the rc.18 artifact; the historical [v0.4.0-rc.8 support matrix](release/v0.4.0-rc.8-support-matrix.md) and [release notes](release/v0.4.0-rc.8-release-notes.md) remain the record for rc.8. The RC is a **pre-release**, not a stable support announcement. |

---

*Terminology in this document follows the controlled technical English
standard: CHV names the platform; the VMM is Cloud Hypervisor; node (UI
"Hosts", Designer `servers`) and VM (UI "Instances") are the prose terms;
daemons are named in full; local endpoints are Unix sockets.*

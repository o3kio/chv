# Nested-lab topology, scenario, and failure matrix (#480)

**Status:** declared matrix and offline-tested harness slice only. **No live
lab was run for this slice, no scenario below has been executed by the
harness, and no qualification claim is made.** This document does not create a
new qualification matrix, change any evidence tier, or close #480.

- Issue: [#480](https://github.com/o3kio/chv/issues/480) (remains open)
- Harness: [`scripts/labs/nested-lab/nested_lab.py`](../../scripts/labs/nested-lab/nested_lab.py)
  and [`topology.json`](../../scripts/labs/nested-lab/topology.json)
- Existing runbook (preserved, manual path):
  [`docs/labs/nested-lab.md`](nested-lab.md)
- Existing partial lab evidence (not expanded by this slice):
  [`E12-nested-lab.md`](../evidence/cluster-1.0/E12-nested-lab.md),
  [`2026-12-15-480-partial-smoke.md`](../evidence/cluster-1.0/2026-12-15-480-partial-smoke.md),
  [`2026-12-19-phase-3-lab-smoke.md`](../evidence/cluster-1.0/2026-12-19-phase-3-lab-smoke.md),
  [`2026-12-20-phase-4-lab-smoke.md`](../evidence/cluster-1.0/2026-12-20-phase-4-lab-smoke.md)

## 1. What is implemented versus live-verification-only

| Area | This slice | Status |
|---|---|---|
| 3-node and parameterized 5-node topology definition | `topology.json` + `build_topology()`; 3-node is the existing node1/node3 agents + node2 control-plane shape; 5-node adds node4/node5 as agents; validation rejects duplicate MAC/address/tap, node address colliding with host/gateway, protected interface names on bridges/taps, and overlapping networks/protected CIDRs | code + offline unit tests |
| Host-safety preflight | root, x86_64, `/dev/kvm` char device, nested `svm`/`npt` (or `vmx`), `ip_forward=1`, CPU/memory reserve, free disk on the requested lab root's existing parent filesystem, required tools, Cloud Hypervisor executable/version, protected interface/CIDR and foreign link/route/address collision checks | code + offline unit tests; **not run against a live host by this slice** |
| Render path | deterministic cloud-init network/meta/user-data, `net-setup.sh`, `prepare-disks.sh`, `launch-nodes.sh`, `verify-nodes.sh`, `lab-state.json`, and a per-render ownership nonce/token; staged in a sibling temporary directory and renamed into the final lab root only after all assets and ownership files exist (failed renders clean up the staging directory); renders only, mutates nothing | code + offline unit tests + `bash -n` on rendered scripts |
| Provision path | requires `--execute` and root; runs preflight, renders into a fresh lab root, then executes disk/network/launch/verify scripts | implemented, **not live-run**; live failures require verification |
| Deprovision path | state-scoped only: stops recorded PIDs only when both argv[0] and `/proc/<pid>/exe` resolve to the recorded binary (canonical path/inode) and the argv has an exact `--disk path=<lab-root>/<disk-file>,...` argument; revalidates PID start time, executable identity, and exact argv (with pidfd when available) immediately before SIGTERM and SIGKILL, verifies process absence, and propagates signal failures; deletes only recorded taps/bridges/NAT rule; refuses missing/forged/mismatched ownership state, wrong root/token ownership, mode, or hard links, and any unresolved or mismatched live PID | code + offline unit tests with fake host ops |
| Cleanup path | validates denied roots, `//` anchors, basename, symlinks, safe ancestor hierarchy (non-writable non-sticky ancestors; root-owned for `--execute`), root ownership/mode, and state/token ownership/mode/nonce/hard-link state through opened directory/file descriptors; deprovisions + verifies no owned or unresolved live PID residue + revalidates through opened descriptors and deletes through a held `O_DIRECTORY|O_NOFOLLOW` fd with fd-relative recursion, refusing path/inode swaps and symlink escapes; never removes the root on an unresolved live PID; without `--execute` prints plan only | code + offline unit tests with fake host ops |
| Scenario executor / live assertions / evidence runner | **not implemented in this slice**; only offline scenario planning/manifest/run-record validation (`scenario-plan`, `validate-scenarios`, `validate-run-record`) and fail-closed run-bundle skeleton initialization (`init-run-bundle`, skeleton only — not evidence) exist — `scenario-plan` prints prerequisites/assertions/forbidden outcomes/expected evidence/stop conditions without host access or execution | declared below; live execution requires live #480 work |
| 5-node live topology | parameterized and rendered offline only | **never live-tested**; no 5-node capacity/lane claim |

The harness does not modify the host primary NIC, default route, DNS, SSH
path, or `/dev/kvm`; it requires `net.ipv4.ip_forward=1` to already be set
rather than changing host forwarding itself. It refuses a lab root whose
basename is unsafe, that is a denied root such as `/tmp` or `/var`,
that already exists, whose path has a symlink component, or whose root has an
ambiguous `//` anchor. For any destructive operation it also requires a safe
ancestor hierarchy (no symlink components; ancestors not group/other writable
unless root-owned sticky directories such as `/tmp`; root-owned ancestors when
running `--execute`) and requires the lab root, state file, and ownership-token
file to be owned by the effective user (root for `--execute`) with modes
`0700`/`0600`, no hard links on ownership files, and a per-render nonce matching
the marker/state and token file. Cleanup holds validated directory descriptors
and removes entries fd-relatively so a path swap cannot redirect deletion. The only host
network mutation path is the generated `net-setup.sh` plus the scoped
management `MASQUERADE` rule; `net-setup.sh` fails closed rather than modifying
pre-existing links whose type and per-render lab alias do not prove harness
ownership. Cleanup removes only the resource names recorded in the
harness-owned state file and only after revalidating ownership and confirming no
recorded VMM PID remains unresolved.

## 2. Harness command surface (live path unverified)

All commands are code/test-only in this slice. Substitute `<lab-root>`,
`<lab-key>`, `<base-image>`, `<cloud-hypervisor>`, `<kernel>`, and
`<initramfs>` with disposable lab-owned paths outside production directories.

```bash
HARNESS=scripts/labs/nested-lab/nested_lab.py

# Deterministic topology inspection (no host mutation).
python3 -B "$HARNESS" topology --profile 3-node
python3 -B "$HARNESS" topology --profile 5-node

# Offline scenario plan/dry-run (no host access, no scenario execution): resolves
# declared rows/profile and prints prerequisites, assertion, forbidden outcomes,
# expected evidence/artifacts, and stop conditions; fails closed on malformed input.
python3 -B "$HARNESS" scenario-plan --profile 3-node --scenario NL-E1
python3 -B "$HARNESS" scenario-plan --profile 3-node --all --json

# Offline scenario-manifest and evidence run-record validation (no host access,
# no scenario execution). `--artifact-base` optionally checks artifact existence.
python3 -B "$HARNESS" validate-scenarios
python3 -B "$HARNESS" validate-run-record --record <run-record.json> \
  --artifact-base <artifact-dir>

# Offline fail-closed run-record skeleton initializer (no host access, no
# scenario execution, skeleton only — not evidence; validate-run-record must
# fail until filled from a real authorized run).
python3 -B "$HARNESS" init-run-bundle --profile 3-node \
  --commit <7-40 lowercase hex commit> \
  --run-id YYYY-MM-DDTHHMMSSZ-3-node-<shortsha> \
  --bundle-dir <fresh-bundle-dir>

# Offline run-bundle sealing/integrity validation (no host access, no scenario
# execution, not evidence; writes/validates deterministic GNU-style SHA256SUMS
# at the bundle root and refuses to overwrite an existing SHA256SUMS).
python3 -B "$HARNESS" seal-run-bundle --bundle-dir <bundle-dir>
python3 -B "$HARNESS" validate-run-bundle --bundle-dir <bundle-dir>

# Read-only host-safety preflight for a fresh, non-existent lab root.
python3 -B "$HARNESS" preflight --profile 3-node --lab-root <lab-root> \
  --ch-binary <cloud-hypervisor>

# Render cloud-init, launch/network scripts, and the ownership state only.
python3 -B "$HARNESS" render --profile 3-node --lab-root <lab-root> \
  --lab-key <lab-key> --base-image <base-image> \
  --ch-binary <cloud-hypervisor> --kernel <kernel> --initramfs <initramfs>

# Live provisioning (NOT run by this slice; requires root and --execute).
python3 -B "$HARNESS" provision --profile 3-node --lab-root <lab-root> \
  --lab-key <lab-key> --base-image <base-image> \
  --ch-binary <cloud-hypervisor> --kernel <kernel> --initramfs <initramfs> \
  --execute

# State-scoped deprovision/cleanup: without --execute only prints a plan.
python3 -B "$HARNESS" deprovision --lab-root <lab-root>
python3 -B "$HARNESS" cleanup --lab-root <lab-root>
```

Package installation, role configuration, CA/bootstrap material, service
startup, and agent enrollment are **not** implemented by this harness slice.
Live runs must follow the existing manual prerequisites in
[`docs/labs/nested-lab.md`](nested-lab.md) §3–§8 and the multi-host PKI/enrollment
runbook [`docs/runbooks/multi-host-pki.md`](../runbooks/multi-host-pki.md),
with role setup per [`docs/DEPLOYMENT.md`](../DEPLOYMENT.md). A 3-node live run
uses `node2` as control plane and enrolls `node1`/`node3` as agents; the
parameterized 5-node profile adds `node4`/`node5` as agents and has never been
live-tested.

## 3. Topology profiles

Addresses use the existing runbook conventions: management `192.168.122.0/24`
(`.11`...), storage `192.168.123.0/24`, migration `10.77.0.0/24`; bridges
`br-lab-mgmt`, `br-lab-storage`, `br-lab-mig`; taps
`tap-n<N>-{mgmt,stor,mig}`; MACs `52:54:00:0N:00:{01,02,03}`.

| Profile | L2 node VMs | Control plane | Enrolled agent nodes | Default per-node resources | Aggregate | Live status |
|---|---:|---|---|---|---|---|
| `3-node` | 3 (`node1`..`node3`) | `node2` (control-plane-only) | 2 (`node1`, `node3`) | 6 vCPU, 8 GiB, 12 GiB disk | 18 vCPU, 24 GiB, 36 GiB disk | existing lab convention; this slice not live-run |
| `5-node` | 5 (`node1`..`node5`) | `node2` (control-plane-only) | 4 (`node1`, `node3`, `node4`, `node5`) | 6 vCPU, 8 GiB, 12 GiB disk | 30 vCPU, 40 GiB, 60 GiB disk | **parameterized only; never live-tested** |

Host preflight requires the aggregate plus the declared reserve (2 vCPU,
4096 MiB, 5 GiB disk) before provisioning. The control-plane node is separate
from the enrolled agents, matching the existing lab stop/rotation/transport
evidence; the topology override `--control-plane-node` exists for future
placement experiments but no alternate placement is qualified here.

Each L2 node launches with the required nested settings
`--cpus boot=6,nested=on,profile=host`, standalone qcow2 disks (Cloud
Hypervisor v55 rejects qcow2 backing chains), and three dedicated taps. The
l3 proof, package install, enrollment, shared storage, migration, and scenario
execution remain live steps — this harness slice only prepares and cleans up
the substrate.

## 4. Declared scenario matrix

All rows are **declared — unrun by this harness slice**. Existing partial lab
records listed at the top of this file are separate evidence and do not mark
any row below as passed. A row may only become pass/refusal/blocker with a
dated evidence record under `docs/evidence/cluster-1.0/` that names the run id,
commit/package versions, topology profile, and captured artifacts.

Id mapping is to the scenario matrix in
[`docs/specs/cluster/cluster-qualification-spec.md`](../specs/cluster/cluster-qualification-spec.md)
§7 where one exists; `NL-*` rows add #480 lab-specific legs without creating
a qualification claim.

| ID | Spec mapping | Scenario / pass assertion | Profiles | Forbidden outcomes | Evidence artifact (future) | Status |
|---|---|---|---|---|---|---|
| NL-L1 | L1 | Provision L2 nodes from the defined topology; install packages; enroll agent nodes; verify inventory/roles (`node2` not enrolled as agent) | 3, 5 | unowned host links touched; wrong-role enrollment; re-used identity | `topology.json`, node list JSON, service/version captures | declared — unrun |
| NL-L2 | L2 | Create/start/stop/reboot/delete a bounded lifecycle set on every enrolled node | 3, 5 | leaked VMM/tap/volume; guest booted without KVM marker; stale operation | lifecycle outputs, console markers, post-state | declared — unrun |
| NL-L3 | L4 | Drain/uncordon a node with a migratable VM after migration prerequisites exist | 3, 5 | VM lost or duplicated; drain succeeds with blocked VMs | drain output, placement state | declared — unrun |
| NL-M1 | M1 | Shared-storage live migration loop (including 100 consecutive runs when capacity exists) with memory/data integrity and measured blackout | 3, 5 | data-loss/corruption; split-VM; fabricated blackout value; source resumed after cutover | per-run metrics, checksums, host-timeline blackout | declared — unrun |
| NL-M2 | M2 | Typed preflight refusals before journaling (missing signing secret, non-isolated migration network, pause-first/mode refusal, capacity/CPU baseline) | 3, 5 | VM mutated; operation journaled anyway; unregistered refusal code | CLI/API refusal captures, operation table delta | declared — unrun |
| NL-M3 | M3 | Pre-cutover failure (destination kill/link break before `send_migration`) rolls back and keeps source Running | 3, 5 | duplicate VM; source left stopped; partial destination presented as ready | migration logs, VM lists on both nodes | declared — unrun |
| NL-M4 | M4 | Post-cutover/activation failure enters `NeedsAttention`/blocked reaper state and never auto-resumes source, including across CP restart | 3, 5 | source auto-resumed; duplicate writer; silent success | operation/VM state, CP restart logs | declared — unrun |
| NL-M5 | M5 | Non-isolated migration network refused unconditionally | 3 | migration sent; toggle bypass | refusal capture | declared — unrun |
| NL-M6 | M6 | `pause_first=true`/absent mode refusal behavior matches contract | 3 | silent legacy/precopy fallback | refusal capture | declared — unrun |
| NL-M7 | M7 | Unverified clocks report `blackout_unknown=true` without fabricated value | 3 | synthesized blackout number | migration record | declared — unrun |
| NL-S1 | S1, S5 | NFS/shared-storage disconnect during I/O: degraded/typed failure, lease expiry behavior, no silent success or split writer | 3, 5 | silent success; writes unfenced without reporting; second writer | storage logs, lease/witness state | declared — unrun |
| NL-S2 | S2 | NFS disconnect during migration: pre-cutover rollback, no split-VM | 3, 5 | split-VM; source resumes after cutover | migration/storage logs | declared — unrun |
| NL-S3 | S3, S4 | Export ENOSPC and fsid-identity mismatch typed refusals | 3 | partial volume ready; writes after mismatch | refusal captures, export state | declared — unrun |
| NL-E1 | E08 (#870) | Local→NFS volume copy, checksum/commit, cross-node start on second node, source retention/rollback | 3, 5 | checksum mismatch accepted; partial presented ready; lease split | copy journal, checksum outputs | declared — unrun |
| NL-N1 | N1, N2 | CP↔node and node↔node partition: VMs keep running, creates denied, heal converges, no false failover | 3, 5 | VM killed/restarted by partition; false failover; stale health accepted | partition commands, node state timeline | declared — unrun |
| NL-N2 | N4, E03 | Network preservation across migration; VLAN-aware uplink/MTU refusal behavior when E03 is available | 3, 5 | guest connectivity lost across migration; wrong-bridge tap; MTU mismatch accepted | capture outputs, VM NIC/tap mapping | declared — unrun |
| NL-F1 | F1, F4 | Node kill and node reboot with running VMs: documented no-auto-failover behavior, health classification, no DB corruption | 3, 5 | auto-restart/duplicate VM; silent data corruption | node logs, VM/volume state, SQLite integrity check | declared — unrun |
| NL-F2 | F2 | Control-plane process kill/restart during create and during migration; agents keep VMs, operations reconcile, no duplicate effects | 3, 5 | duplicate side effects; lost operation; re-enrollment loop | CP/agent logs, operation rows | declared — unrun |
| NL-F3 | F3 | CP host loss with manual fenced promotion from verified replica/snapshot (E14 prerequisite) | 3, 5 (+2 CP hosts) | stale CP accepted; epoch/trust not advanced; VM recreated | replication/promotion evidence pack | declared — unrun (gated on E14) |
| NL-F4 | S1/S2/F1 | Agent restart mid-guest and storage disconnect during copy; documented recovery without VMM loss | 3, 5 | VMM killed by restart; lost console; leaked handle | agent/stord logs, console growth | declared — unrun |
| NL-F5 | M3/M4 | Migration failure/cancel mid-operation; cancel before/after cutover; terminal state and cleanup | 3, 5 | stuck non-terminal operation; split-VM; leaked partial | operation timeline, destination/source state | declared — unrun |
| NL-F6 | F1/F2 | Cleanup/recovery verification after each failure: no leaked VMMs, taps, bridges, NAT rule, volumes, leases, or operations | 3, 5 | leaked owned resources; broad host cleanup; deleted foreign links | harness `deprovision`/`cleanup` output, post-state sweep | declared — unrun |
| NL-F7 | E03 (#865) | Fabric (`[fabric]`) configuration and cross-node network extension when available | 3, 5 | unconfigured/disabled fabric treated as pass; host route hijack | nwd/fabric config, packet/capture evidence | declared — unrun (blocked on #865) |

## 5. Declared failure/chaos matrix

Failure injection stays explicit and bounded per lane. Each leg requires:
setup, exact injected fault, expected observable state, forbidden outcomes,
cleanup verification, and a recorded run id. No failure leg may be claimed from
a single happy-path re-run or from a refusal-only preflight probe.

| Failure class | Required injection | Expected behavior | Cleanup / recovery assertion | Status |
|---|---|---|---|---|
| Node process kill | kill a lab node VMM / node agent process | VMs on that node stop; cluster records degraded/unreachable; no auto-restart or silent data loss | restart node or deprovision; no orphaned VMM/tap/volume | declared — unrun |
| Node reboot | reboot one L2 node with a running VM | documented no-HA behavior; identity/service state truthful | node returns healthy; no duplicate VM/volume | declared — unrun |
| CP restart | kill/restart `chv-controlplane` mid-session/mid-operation | agents stay up; operations reconcile; no duplicate side effects | no re-enrollment loop; operation reaches terminal | declared — unrun |
| Agent restart | restart `chv-agent` while guest runs | running VMM adopted, console resumes, no power-state change | same VMM PID/state; no leaked runtime dir | declared — unrun |
| Network partition | scoped firewall drop between CP/node or node/node | VMs keep running; creates denied; heal converges | rule removed; no stale `Schedulable`/healthy state | declared — unrun |
| Storage disconnect | disconnect NFS export / block storage path during I/O or copy | typed degraded/error; no silent success; no split writer | reconnect/lease recovery leaves no partial ready volume | declared — unrun |
| Migration failure/cancel | fail or cancel migration pre-/post-cutover | rollback or `NeedsAttention`/blocked per contract; source never auto-resumes after cutover | terminal operation; no split-VM/leaked partial | declared — unrun |
| Cleanup residue | run cleanup after each leg; inspect owned resources only | recorded VMMs/links/NAT/state removed or explicitly disclosed | `lab-state.json` validation, no broad sweeps, tree removed only after residue check | declared — unrun |

## 6. Evidence and run-id convention for future live runs

When live runs are authorized, each run should record under
`docs/evidence/cluster-1.0/` (or the owning epic's evidence file) with:

- run id: UTC timestamp plus topology profile and commit, e.g.
  `2026-12-30T120000Z-3-node-<shortsha>`;
- exact topology profile, host facts (nested KVM truthfully labelled), CHV
  image/kernel/initramfs paths and hashes, package versions, and commit;
- per-scenario row status: `pass`, `refusal` (with expected refusal), `fail`,
  or `blocker` (with linked issue), never an inferred pass from a skipped leg;
- raw command outputs/logs/state captures, and explicit non-claims/out-of-lane
  rows.

The offline `validate-run-record` command enforces the
`chv-nested-lab-run-record-v1` record fields, run-id/profile/commit
consistency, status vocabulary (`pass`, `refusal`, `fail`, `blocker`),
conditional `refusal_code`/`failure_reason`/`linked_issue`, relative artifact
references, explicit `not_run` rows and `non_claims`, and failure preservation
(overall `pass` is rejected if any row is `fail` or `blocker`). Scenario IDs
are declared in [`scenarios.json`](../../scripts/labs/nested-lab/scenarios.json);
E07/E08/E09 live qualification preparation is in
[`e07-e08-e09-qualification-prep.md`](e07-e08-e09-qualification-prep.md); the
offline scenario-plan usage, run-bundle skeleton initializer usage,
evidence-directory skeleton, and run-record template are in
[`nested-lab-evidence-prep.md`](nested-lab-evidence-prep.md). The
`init-run-bundle` command only creates a fail-closed skeleton that is not
evidence and must fail `validate-run-record` until filled by an actual
authorized run. The offline `seal-run-bundle` and `validate-run-bundle`
commands seal and verify an existing run bundle with a deterministic GNU-style
root `SHA256SUMS` (refusing overwrite) without host access, scenario execution,
or evidence creation; see [`nested-lab-evidence-prep.md`](nested-lab-evidence-prep.md).

This slice does **not** add an evidence file, change any release/support
matrix, modify a capability token, or run any live lab command.

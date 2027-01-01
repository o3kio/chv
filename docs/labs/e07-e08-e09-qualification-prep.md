# E07/E08/E09 qualification-prep runbooks (#869 / #870 / #871)

**Status: preparation only.** No live lab leg, scenario executor, capability
enablement, qualification, approval, or closure is claimed here. This document
prepares the E07 (`#869`), E08 (`#870`), and E09 (`#871`) live lanes that are
sequenced after the `#480` repeatable lab and gated by the plans in
[`W11`](../plans/2026-12-30-gap-closure-and-implementation-progress-plan.md)
and [`Q11`](../plans/2026-12-30-claim-approval-and-qualification-plan.md). It
does not modify those plans, any evidence file, a capability token, the
support/release matrix, or any existing qualification matrix.

Related offline contracts:

- Topology/harness: [`nested_lab.py`](../../scripts/labs/nested-lab/nested_lab.py),
  [`topology.json`](../../scripts/labs/nested-lab/topology.json)
- Declared scenario IDs: [`scenarios.json`](../../scripts/labs/nested-lab/scenarios.json)
  and [`nested-lab-matrix.md`](nested-lab-matrix.md)
- Spec scenario matrix: [`cluster-qualification-spec.md`](../specs/cluster/cluster-qualification-spec.md#7-scenario-matrix)
- Epic records: [`E07-nfs-class.md`](../evidence/cluster-1.0/E07-nfs-class.md),
  [`E08-volume-migration.md`](../evidence/cluster-1.0/E08-volume-migration.md),
  [`E09-live-migration.md`](../evidence/cluster-1.0/E09-live-migration.md)
- Manual lab/package/enrollment path: [`nested-lab.md`](nested-lab.md) §3–§8,
  [`multi-host-pki.md`](../runbooks/multi-host-pki.md), and
  [`DEPLOYMENT.md`](../DEPLOYMENT.md)

## 1. Shared coordination and prerequisites

### Exclusive lab coordination with W1.3

- **Status update (2027-01-01):** the W1.3/Q1 live evidence on `1efaf7d0`
  merged in PR `#1428`; exercised narrowed Core-managed shared-storage scope
  PASS, but W1.3/Q1 remains **NOT QUALIFIED** pending G1 approver dispositions,
  G2 review/security acceptance, advisory-discharge plan §5 exit criteria,
  G3 maintainer approval, and D1 (see the
  [D1 decision request](../plans/2027-01-01-1246-d1-approval-decision-request.md)).
  No default W1.3 rerun is scheduled; if review requires a bounded W1.3
  rerun, it retains exclusive live lab priority.
- **Exclusive live lab rule:** do not start any E07/E08/E09 live leg while any
  other live `/dev/kvm` or deployment-root leg is running or holding the slot.
  Obtain the explicit exclusive lab slot/lane owner and Claim Approval Record
  first; no concurrent live legs.
- Ordering is fixed: `#480` live lab first, then E07 (`#869`), then E08
  (`#870`), then E09 (`#871`). E09 additionally requires `#1246` qualified
  (W1.3; currently pending G1/G2/G3/D1), E07/E08 lab evidence, and P7-5/P7-6
  lab evidence.
- Use one disposable lab root per leg; never share a lab root, ownership
  token, node image, NFS export mutation, or deployment root across legs.
- Build qualification binaries with `cargo build --release --workspace --locked`
  and keep default seccomp on every Cloud Hypervisor invocation. Keep all
  default-off gates off and never substitute a test/dev build for the recorded
  commit.
- Preserve failed attempts; never patch a harness, evidence binary, or record
  to turn a failure into a pass.

### Shared host and topology prerequisites

- Live execution requires root on an x86_64 host with `/dev/kvm`, nested
  `svm`/`npt` or `vmx`, `net.ipv4.ip_forward=1` already set, required tools
  (`ip`, `iptables`, `qemu-img`, `cloud-localds`, `ssh`, `ssh-keygen`),
  Cloud Hypervisor v55-compatible executable, and enough free disk/CPU/memory
  for the profile totals plus the declared host reserve. The harness never
  changes host sysctl state.
- Start with the read-only `preflight` for a fresh, non-existent lab root,
  then `render` (no host mutation), then `provision --execute` only after the
  exclusive slot is explicitly confirmed. Package installation, role
  configuration, PKI/bootstrap, service startup, and enrollment remain manual
  prerequisites per `nested-lab.md` and `multi-host-pki.md` until implemented.
- `3-node` uses `node2` as control plane and enrolls `node1`/`node3` as
  agents. `5-node` is parameterized only and has never been live-tested; its
  rows add `node4`/`node5` as agents and require 30 vCPU / 40 GiB / 60 GiB
  aggregate plus reserve. No alternate control-plane placement is qualified.
- NFS/shared-storage legs need a lab-owned NFS export with a nonzero `fsid`,
  real checksums of copied bytes, and (for portable `export_ref` legs) different
  absolute mount paths on participating nodes. Record the export identity and
  per-node mount paths without claiming dataset lineage from `fsid`.

### Host guards and cleanup requirements

- Harness safety properties stay intact: protected `eth0` and `10.1.199.0/24`,
  default-route/DNS/SSH path, and `/dev/kvm` are never mutated; `net-setup.sh`
  refuses pre-existing foreign links; cleanup removes only names recorded in
  the ownership state file and never broad-sweeps host links or processes.
- Every leg follows: `preflight` → `render` → `provision --execute` →
  verify nodes → run only the declared row(s) → `deprovision` dry-run →
  `deprovision --execute` → `cleanup` dry-run → `cleanup --execute` (or keep
  the lab root only with an explicit reason and state capture). After each
  failure leg, verify no leaked owned VMM/tap/bridge/NAT/volume/lease/operation
  residue before the next leg.
- `deprovision`/`cleanup` fail closed on unresolved or forged PID ownership,
  wrong ownership/mode, symlink/hard-link tampering, missing state, or a path
  swap. Never force a path-based delete or kill an unresolved PID; stop and
  record a blocker instead. Failed renders already remove their staging
  directory; verify no leftover lab root after any failed provision.

## 2. Run IDs, artifacts, and record validation

- Run ID format: `YYYY-MM-DDTHHMMSSZ-<profile>-<shortsha>`, for example
  `2026-12-30T120000Z-3-node-53b1fa2`, where profile is `3-node` or `5-node`
  and `<shortsha>` is a prefix of the recorded `commit`.
- Live evidence records belong under `docs/evidence/cluster-1.0/` (or the
  owning epic evidence file when maintainers authorize a refresh). Do not add
  one from this prep slice.
- Each record must satisfy schema `chv-nested-lab-run-record-v1`:

| Field | Requirement |
|---|---|
| `run_id`, `topology_profile`, `commit` | run-id format above; profile/commit consistent with run id |
| `host_facts` | object with boolean `nested_kvm` (truthful, never inferred), non-empty `kernel`, `cloud_hypervisor` |
| `inputs` | `base_image`, `ch_binary`, `kernel`, `initramfs`, each with `path` and 64-hex `sha256` |
| `package_versions` | non-empty package → version map |
| `rows` | non-empty unique rows: manifest `id` declared for the profile, `status` in `pass`/`refusal`/`fail`/`blocker`, non-empty relative `artifacts`; `refusal` requires `refusal_code`, `fail` requires `failure_reason`, `blocker` requires `linked_issue` (`#N` or GitHub issue URL) |
| `not_run` | list of `{id, reason}` for skipped/out-of-lane rows, never overlapping `rows`; no pass inferred from a skipped leg |
| `non_claims` | non-empty explicit non-claim/out-of-lane statements |
| `overall_status` | `pass`/`fail`/`blocker`, consistent with rows: any `fail` → `fail`, else any `blocker` → `blocker`, else `pass` (failure preservation) |

- Artifact references are relative paths without `..` or absolute roots. Store
  raw command outputs/logs/state captures/refusal captures and checksum outputs
  next to the record or under its artifact base.
- Validate offline before committing an evidence record (no host access, no
  scenario execution):

```bash
HARNESS=scripts/labs/nested-lab/nested_lab.py
python3 -B "$HARNESS" validate-scenarios
python3 -B "$HARNESS" scenario-plan --profile 3-node --scenario NL-E1
python3 -B "$HARNESS" scenario-plan --profile 3-node --all --json
python3 -B "$HARNESS" validate-run-record --record <run-record.json> \
  --artifact-base <artifact-dir>
```

- `scenario-plan` (alias `scenario-dry-run`) is an offline dry-run only: it
  resolves declared scenario ID(s)/profile, prints required prerequisites,
  manifest assertions, forbidden outcomes, expected evidence/artifacts, stop
  conditions, and validates declared rows without host access or executing
  anything. It fails closed on unknown scenarios/profiles or malformed
  manifests. Row-level prerequisites/evidence/stop-condition metadata is
  declared in [`scenarios.json`](../../scripts/labs/nested-lab/scenarios.json);
  the evidence directory skeleton, run-record template, and stop checklist are
  in [`nested-lab-evidence-prep.md`](nested-lab-evidence-prep.md). No leg,
  result, or status is changed by running offline planning commands.

## 3. E07 (#869) NFS qualification prep

Prerequisites: E08 not required; P6-5/E07 epic and merged E07 evidence; a real
NFS server/export (nonzero `fsid`) plus packaged/installed CP, agents, and
stord on the lab nodes; `#480` live lab substrate ready; E07 lane owns the
exclusive slot.

| Leg | Declared row(s) | Exact assertion / capture | Stop if |
|---|---|---|---|
| E07-1 | NL-L1, NL-S1 | Nonzero `fsid`, different absolute mount paths per node, same-export lifecycle attach/detach/open over a real cross-host VMM; capture export identity, mount paths, node inventory | zero-fsid/identity ambiguity accepted; host path/export unrelated touched |
| E07-2 | NL-S1, NL-F4 | Simultaneous attach race across hosts has exactly one winner; lease expiry alone transfers no authority; CP grant/takeover and renewal behave per contract | two writers/owners; lease split; expiry silently transfers authority |
| E07-3 | NL-S2, NL-M3, NL-M4 | Standby only under `handoff_prepared`; failed cutover revokes/rolls back; capture lease epoch/state and operation/journal rows | standby active outside `handoff_prepared`; source resumed after cutover; duplicate writer |
| E07-4 | NL-S1, NL-F4 | NFS disconnect during active I/O: typed degraded/error health, pause → stop → `write_unfenced` report when neither confirms; capture console/lease/health/interlocks | silent success; unfenced write reported as success; second writer |
| E07-5 | NL-S3 | Real `ENOSPC` fill and fsid/export-identity mismatch typed refusals (`NFS_EXPORT_IDENTITY_MISMATCH`); capture export state and refusal codes | partial volume ready; writes continue after mismatch |
| E07-6 | NL-S1 | 5-node simultaneous attach/degraded-health lane when capacity exists; keep 5-node explicitly unrun until executed | any 5-node behavior inferred from 3-node run |

## 4. E08 (#870) offline local→NFS volume migration prep

Prerequisites: E07 lab completed/recorded first; real NFS export and 3-node
(+ 5-node for contention) KVM substrate; packaged CP/agent/stord with default
seccomp; release binaries from the recorded commit; exclusive slot.

| Leg | Declared row(s) | Exact assertion / capture | Stop if |
|---|---|---|---|
| E08-1 | NL-E1 | 3-node KVM + NFS-server lane: local→NFS volume copy, real byte checksums/commit, cross-node start on the second node (including different absolute mount paths), source retention/rollback; capture copy journal, checksums, VM/volume state | checksum mismatch accepted; partial volume presented ready; lease split; checksum/timing fabricated |
| E08-2 | NL-E1 | 5-node capacity-contention lane: concurrent copies under export capacity pressure with typed refusal/queue behavior and no one-writer violation | capacity exhaustion presents partial ready; concurrent copy unowned; cross-export leak |
| E08-3 | NL-E1, NL-F2 | Crash/reaper recovery: kill/restart real CP+agent+stord mid-copy and between rename/swap; verify reaped temp, committed final preserved, retry/idempotency behavior | silent overwrite; committed final lost/corrupted; reaper deletes non-owned path |
| E08-4 | NL-E1 | Portable `export_ref` runtime lane across different mount paths; capture resolver/export identity and runtime results | registry/mount path mismatch treated as lineage; unrun runtime claimed from hermetic tests |

## 5. E09 (#871) shared-storage live-migration prep

Prerequisites: **all** of W1 (`#1246` qualified; W1.3/Q1 evidence merged in
`#1428` but pending G1/G2/G3/D1 as of 2027-01-01), `#480` lab, E07 and E08 lab
evidence, P7-5/P7-6 lab evidence, release binaries from the recorded commit,
dedicated migration signing secret, isolated migration network, and explicit
exclusive lab slot. No E09 live leg runs before those gates; the historical
2026-12-30 full-stack failure was fixed by `#1380` and superseded by the
`#1428` Q1 evidence for the exercised narrowed scope.

| Leg | Declared row(s) | Exact assertion / capture | Stop if |
|---|---|---|---|
| E09-1 | NL-M2, NL-M7 | Typed preflight refusals before journaling/`migration_intent` (missing signing secret, non-isolated network, pause-first/mode, capacity/CPU baseline, buffered-IO disk); unverified clocks set `blackout_unknown=true`; capture CLI/API refusals and operation-table delta | VM mutated; operation journaled on refusal; unregistered code; invented blackout value |
| E09-2 | NL-M1, NL-M6 | Shared-storage memory migration loop (100 consecutive runs when capacity exists) with actual stord/CP leases, data integrity, cutover, and measured host-timeline blackout; pause-first contract (`pause_first=true` with `shared_storage_memory` refused; absent mode matches contract; Core-managed pause-first `local_precopy` `tcp:` is out of current scope/unqualified per approved `#1399` and not a required E09 leg); capture per-run metrics/checksums/boot-id canary | data loss/corruption; split-VM; source resumed after cutover; concurrent-write/live migration claimed; fabricated blackout |
| E09-3 | NL-M5, NL-M6 | Non-isolated migration network refused unconditionally; pause-first/mode refusal behavior matches contract; no plaintext migration fallback; capture refusal/transport proof (packet capture/TLS) | toggle bypass; plaintext traffic; silent legacy fallback |
| E09-4 | NL-M3, NL-M4, NL-F5 | Pre-cutover failure rolls back with source Running; post-`send_migration`/activation failure enters `NeedsAttention`/blocked reaper and never auto-resumes source, including across CP restart; cancel before/after cutover terminalizes and cleans up; capture both-node VM lists, operations, leases | duplicate VM/writer; source auto-resumed; stuck non-terminal operation; leaked partial |
| E09-5 | NL-F2, NL-N1, NL-N2 | CP process kill/restart during migration reconciles without duplicate effects; scoped CP↔node/node↔node partition preserves running VMs and denies creates; network/tap mapping preserved; capture logs/state timelines | duplicate side effects; lost operation; VM restarted by partition; guest connectivity loss |
| E09-6 | NL-M1, NL-L3 | Drain/uncordon and 3-/5-node multi-run migration coverage after prerequisites; capture placement/drain output and per-host timelines | VM lost/duplicated; drain succeeds with blocked VMs; 5-node claim from 3-node run |

## 6. Global stop conditions and non-claims

Stop the leg immediately, preserve logs/state/console captures, and record a
`fail` or `blocker` row (with `failure_reason` or `linked_issue`) if any of the
following occurs:

- exclusive slot/coordination is absent or overlaps W1.3 (if a bounded rerun
  is requested) or another live leg;
- preflight fails, a planned link collides with a foreign/protected link,
  `ip_forward != 1`, or a required prerequisite/gate is missing;
- any forbidden outcome in the row or matrix is observed (data loss/corruption,
  split-VM/duplicate writer, source auto-resume, silent success, fabricated
  blackout/checksum/timing, leaked owned resource, wrong-role enrollment,
  plaintext migration, host primary NIC/route/DNS/SSH mutation);
- cleanup refuses due to unresolved PID/ownership/tamper or residue remains;
  never force deletion or broad-sweep the host;
- offline validation/tests/invariants fail, or the recorded binary/commit is
  not the release build under test.

This preparation slice and these runbooks make **no** capability, qualification,
approval, closure, HA, automatic-failover, multi-host support, live/concurrent-
write migration, blackout-SLO, 5-node-live, or field-qualification claim.

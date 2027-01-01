# Gap-closure and implementation-progress plan (2026-12-30)

**Status:** planning and tracking document only. This plan does not implement,
qualify, approve, enable, advertise, close, re-pin, or release any capability,
issue, or migration. It changes no production code, proto/generated Rust,
migration, capability token, issue state, or release status. Any fix or
implementation described below starts only in a separately reviewed branch/PR
with the required high-risk disclosure and evidence.

**Status reconciliation (2027-01-01):** Current baseline is
`origin/main@859136fc` (merge of PR `#1429`), which includes PR `#1428`
[W1.3/Q1 live qualification evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on tested product baseline `1efaf7d0` and PR `#1427` clean-install
control-plane firmware fix. The `#1428` evidence records live PASS for the
exercised narrowed Core-managed shared-storage Q1 scope, but W1.3/Q1 is
**NOT QUALIFIED / D1 STOP/PENDING** because G1 approver dispositions for
unexecuted/residual items, G2 independent high-risk review plus
security/data-protection approver acceptance, G3 maintainer approval, and the
D1 pin/advisory decision are pending; see the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md).
`#1396` closed 2027-01-01 within its own scope (fresh `1efaf7d0` evidence
merged in `#1426`; `#1427` fixed the clean-install CP-role firmware defect found
by the QFB campaign). The next action for W1.3/Q1 is the G1/G2/G3/D1 decision
path, not a default full-stack rerun. Dated 2026-12-30/31 statements below are
preserved as historical context; this 2027-01-01 state and the
[issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md) control.

**Baseline:** `origin/main@2a24e669` (merge of PR `#1374`, which includes the
2026-12-30 live lab record on `main`). The record is in
[`2026-12-30-claim-approval-and-qualification-plan.md`](2026-12-30-claim-approval-and-qualification-plan.md)
§6; it was committed on branch `evidence/1246-live-lab-20261230` at
`4ce01b58` and merged by PR `#1374`.
All statements below preserve that record's non-claims.

**Migration baseline:** For historical baseline `2a24e669`: Core
`0020_iso_media_boot_order_operations.sql`, control plane
`0119_vm_cpu_allocation_carrier.sql`, monitoring `0002_checks.sql`, and
nwd-core `0003_add_peer_vteps_column.sql`. Current committed heads on
2027-01-01 are Core `0020_iso_media_boot_order_operations.sql` and control
plane `0120_volume_attachment_identity.sql`; next free slots are Core `0021`
and CP `0121`. No slot is reserved by this plan; implementation time must
re-read the heads and pin any additive migration.

**Release truth:** stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C window
opened 2026-12-18 (earliest close 2027-01-08), `qualified: false`; multi-host
remains `[CODE-SUPPORTED, UNQUALIFIED]`; Cloud Hypervisor remains pinned to
v53.0 (`448af3d4…`). See
[`docs/release/status.yaml`](../release/status.yaml).

**Current baseline (2027-01-01):** `origin/main@859136fc` (merge of `#1429`)
includes `#1380` (W1.1/W1.2), `#1404`/`#1405`/`#1406` with `#1412`/`#1415`
follow-ups, `#1425` (product fixes through `1efaf7d0`), `#1426` (`#1396` live
verification and closure), `#1427` (clean-install CP-role firmware fix), and
`#1428` (Q1/W1.3 evidence on `1efaf7d0`). GitHub state checked 2027-01-01:
`#1395`–`#1399` are closed; `#1246` remains OPEN/CODE-SUPPORTED/UNQUALIFIED
pending G1/G2/G3/D1. Historical 2026-12-31 baseline `f4ada4ae` details below
are preserved as of their dates; that snapshot had `#1396` open before its
2027-01-01 evidence/closure.

**Authoritative inputs:** the
[2026-12-30 claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md),
the [Wave 11 open-issue plan](2026-12-29-wave11-open-issue-analysis-and-next-phase-plan.md),
the [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md),
the [Cloud Hypervisor reference](../specs/ops/cloud-hypervisor-reference.md),
the [legacy authority retirement matrix](../specs/ops/legacy-authority-retirement.md),
and the issue-specific plans/evidence linked in §2.

## 1. Today's truth and how progress is counted

On 2026-12-30 no claim was approved or qualified, no pin moved, no `#1262`
row was adopted, no default-off capability was enabled, no issue was closed,
and release status did not change. The 2026-12-30 lab table below is
historical; W1.1/W1.2 were fixed by `#1380` on `f4ada4ae`, `#1396` closed on
2027-01-01, and the 2027-01-01 Q1 evidence is recorded in
[`migration-tls-q1-qualification-1efaf7d0.md`](../evidence/migration-tls-q1-qualification-1efaf7d0.md).

**2027-01-01 Q1 update (still NOT QUALIFIED):** on tested baseline `1efaf7d0`,
the exercised narrowed Core-managed shared-storage Q1 matrix PASSED: shared-
storage migration with PCAP/plaintext scans, pre-send cancel, destination
pre-send failure/cleanup/retry, isolation and mismatched-CA refusals,
rotation/advertise ordering, orphan sweep, cleanup-pending/reaper convergence,
D-CL7 direct-CH TLS/wrong-CA/boundary/seccomp/guest continuity, exact-candidate
host security regression, and fresh advisory snapshot. W1.3/Q1 is **NOT
QUALIFIED** pending G1 approver dispositions, G2 review/security approval,
G3 maintainer approval, and D1; v53.0 remains pinned and the advisory-discharge
plan remains in force. `#1427` fixed the clean-install CP-role firmware defect
found by the QFB campaign.

Historical 2026-12-30 lab result:

| Result | Truth on 2026-12-30 |
|---|---|
| Unmanaged direct-CH D-CL7 cross-host TLS migration | **PASS** as partial supporting evidence only: 47,136 parsed TLS records on node1, zero plaintext/canary hits, zero migration-port packets on `mgmt0`/`storage0`, wrong-CA refusal, guest continuity with 346 heartbeats. Not full-stack qualification. |
| CP isolation preflight refusal | **Captured:** `409 MIGRATION_NETWORK_UNISOLATED`, no journal/ticket side effects, VM remained `Running`. |
| Rotation/advertise ordering | **Captured** restart-triggered rotation and CP refusal-before-convergence; not full CP-orchestrated rotation/CSR qualification. |
| Full-stack Core-managed shared-storage migration | **FAILED pre-send** on two baseline defects: CP handoff-ticket owner mismatch (`row.operation_id` vs destination `migration:<migration_id>:destination` → `NFS_LEASE_HELD`), then destination-absent `CancelMigration` returning `resource vm ... was not found`, deadlocking `core_cleanup_pending` reaper cleanup. No full-stack CP-orchestrated migration succeeded. Fixed later by `#1380` (W1.1/W1.2) and superseded by the 2027-01-01 Q1 evidence above. |

### 1.1 Completion vocabulary

The percentages in §3 are **planning estimates of implementation completion**
only. They are derived from merged code, merged slices, and the issue's
implementation scope/acceptance criteria. They are not test coverage, release
metrics, qualification results, approval records, capability enablement, or
closure decisions.

Each issue still requires its own G0–G4 gates from the
[2026-12-30 claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md)
§2. An issue showing `100%` implementation below is still **OPEN,
UNQUALIFIED, UNAPPROVED, NOT ENABLED, and NOT CLOSED** unless a maintainer
records the separate decision.

## 2. Prioritized gap-closure workstreams

### P0 — W1: Finish `#1246` / `#1262` (Q1 evidence merged; G1/G2/G3/D1 pending)

**Issues:** `#1246`, `#1262`. **Blocks:** `#1253` cross-host, `#1256`
cross-node, `#871`, `#1050` rows 5/6, and any multi-host migration claim.

**Current state (2027-01-01, baseline `859136fc`):** W1.1/W1.2 fixes merged
in PR `#1380` (with independent review). Post-W1.3 product fixes through
`#1425` merged (`1efaf7d0`); `#1395`–`#1399` are closed and `#1396` closed
2027-01-01 on its separate scope (fresh `1efaf7d0` evidence in `#1426`; `#1427`
fixed the clean-install CP-role firmware defect found by the QFB campaign).
PR `#1428` merged [Q1/W1.3 live evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS, but
W1.3/Q1 remains **NOT QUALIFIED / D1 STOP/PENDING** pending G1 approver
dispositions, G2 independent review/security approval, G3 maintainer approval,
and D1. Historical 2026-12-31 baseline `f4ada4ae` state (before the Q1
evidence) is preserved in the W1.3 subsection below.

#### W1.1 — One canonical destination handoff-ticket owner (historical; fixed by #1380)

**Gap (baseline defect 1):** CP prepares destination `E+1` tickets with the CP
journal operation id (`row.operation_id`, e.g. `MigrateVm-…`) in
`crates/chv-controlplane-service/src/migration_shared.rs`
(`core_prepare_handoff_tickets`, around line 3014), while the destination
Core agent uses the deterministic role operation id
`migration:<migration_id>:destination` in
`crates/chv-agent-core/src/legacy_core_adapter.rs` and passes it to
`open_volume_standby` in
`crates/chv-agent-runtime-ch/src/core_runtime.rs`. The store's
same-destination replay check in
`crates/chv-controlplane-store/src/volume_lease.rs` refuses a different owner
as `VolumeLeaseError::Held` → `NFS_LEASE_HELD`.

**Required fix:**

1. Define one canonical Core destination handoff owner derived from
   `(migration_id, MigrationRole::Destination)` using the existing
   `cellhv_core_types::migration_operation_id` helper; do not introduce a
   second ad hoc id format.
2. Use that owner consistently in CP destination ticket preparation,
   ownership verification, pre-send release, cleanup verification, pending
   cleanup drain, and orphan/stuck-row handling. Preserve the legacy
   `MigrationState`/pre-Core path's existing `state.operation_id` ownership
   unchanged.
3. Audit every `handoff_operation_id` reader/writer, including
   `migration_reaper.rs` cleanup/orphan sweeps that currently join a ticket
   owner to CP `migrations.operation_id`. Ensure Core rows are matched by
   `migration_id`/canonical destination owner, not by the CP parent operation
   id; never widen release authority to an unrelated attempt.
4. Keep owner-scoped release strict: a wrong/malformed/foreign owner still
   fails closed, and one failed attempt cannot release another attempt's
   ticket.
5. Add regression coverage against the real deterministic destination id, not
   only a mocked destination: CP prepare → destination standby replay →
   source/destination cleanup → reaper retry. Include mismatched-owner,
   foreign-ticket, restart, and legacy-path non-regression tests.

**Likely files:** `migration_shared.rs`, `migration_reaper.rs`,
`chv-controlplane-store/src/volume_lease.rs`,
`chv-agent-core/src/legacy_core_adapter.rs`,
`chv-agent-runtime-ch/src/core_runtime.rs`, plus focused tests. No migration
is expected; if implementation proves a durable owner column is needed, stop
and re-plan with a pinned additive migration.

#### W1.2 — Idempotent destination-absent `CancelMigration` cleanup (historical; fixed by #1380)

**Gap (baseline defect 2):** after the pre-send refusal, destination staging
does not exist, but `MutationCommand::CancelMigration` validation in
`crates/cellhv-core-operations/src/lib.rs` calls
`self.store.get_vm(vm_id)?` before accepting cancellation and returns
`resource vm ... was not found`. `core_abort_pre_send` and the
`core_cleanup_pending` reaper therefore fail identically every tick and never
release the prepared ticket or reach the absence observation.

**Required fix:**

1. Make destination-absent cancellation a first-class, idempotent pre-send
   outcome. Validation must not require a VM row when the destination is
   proving that staging was never created.
2. Before any VM read, validate the cancellation command's
   `(migration_id, vm_id, target_role, target_operation_id,
   placement_generation, handoff_epoch)` identity and durable authority fence.
   If no destination VM and no conflicting migration record exist, return the
   normal `cancelled=false, outcome="not_tracked"` result with no side
   effects. If a matching durable migration/operation record exists, cancel or
   confirm it through the durable marker path without creating a VM. If a VM
   exists, preserve the existing `expected` version/CAS check and all
   identity refusals.
3. Refuse mismatched, stale, foreign, post-send, or unknown-authority records
   exactly as before; do not weaken stale-version or post-boundary guards.
4. Update CP pre-send cleanup/reaper to:
   - accept `not_tracked`/absent destination as cleanup success,
   - release only the canonical owner's prepared tickets,
   - verify the destination observation is still `ABSENT` or the provenance-
     bound clean staging tombstone owned by this migration,
   - clear `core_cleanup_pending`, finalize the terminal phase, and confirm
     cancellation only from the fresh observation.
   A reaper retry after a successful cleanup must be a no-op, and a partial
   cleanup must still park `NeedsAttention` without claiming cancellation.
5. Add tests for: destination never created; refusal after standby opens but
   before send (if that path exists); existing VM with wrong expected version;
   wrong migration/owner/node/epoch; reaper retry/restart convergence;
   concurrent cancel/reaper/send races; and preservation of post-send
   `NeedsAttention` behavior.

**Likely files:** `cellhv-core-operations/src/lib.rs` (command validation),
`chv-agent-core`/`core_runtime.rs` cancellation marker path if the operation
never reaches the runtime, `migration_shared.rs` (`core_abort_pre_send`,
observation/cleanup), `migration_reaper.rs`, and focused tests. No migration
is expected.

#### W1.3 — Fixed-baseline full-stack qualification (evidence merged; G1/G2/G3/D1 pending)

**2027-01-01 update:** the Q1/W1.3 live campaign ran on clean fixed baseline
`1efaf7d0` and its evidence merged in PR `#1428`
([evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)): exercised
narrowed Core-managed shared-storage scope PASS, **NOT QUALIFIED**; G1
approver dispositions, G2 review/security approval, G3 maintainer approval,
and D1 remain pending. `#1396` closed 2027-01-01; `#1427` fixed the CP-role
firmware provisioning defect found by the QFB campaign. The default next action
is the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md),
not another full-stack rerun; request a bounded rerun only if review rejects
the evidence or requires a post-`#1427` candidate.

Historical pre-run state: Both W1.1/W1.2 fixes were merged with independent
review to `NO FINDINGS` (PR `#1380` on baseline `f4ada4ae`), and post-W1.3
product fixes merged in `#1404`/`#1405`/`#1406` with `#1412`/`#1415`
follow-ups (`#1395`/`#1397`/`#1398` closed; `#1396` was then open pending
fresh fixed-baseline live rerun/qualification; `#1411`/`#1414` partial/failed,
not qualification). Historical remaining steps on the clean fixed baseline:

1. Build with `cargo build --release --workspace --locked`; preserve failed
   attempts and do not use temporary lockfile normalization.
2. Run full `chvctl → BFF → CP → agent → stord/nwd` production-default TLS
   migration on the fixed baseline for Core-managed shared-storage memory
   migration with actual stord/CP lease handling and successful cutover,
   cancellation, and failure/cleanup paths. Under the approved 2026-12-31
   [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
   (approved by maintainer `senolcolak`,
   [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078);
   authoritative ADR-056 §11 / cluster spec §14 item 6 / contract §3.5/§11 item
   6 amendments recorded in the 2026-12-31 docs PR), Core-managed pause-first
   `local_precopy` is out of current Core-managed qualification scope and not
   a required W1.3 target, and `local_precopy` `tcp:` TLS remains separately
   unqualified/blocked per ADR-056 §11 with no encrypted-migration claim;
   shared-storage evidence does not substitute, and it is not a prerequisite
   for shared-storage qualification, `#1246` closure, or a conditional pin
   decision. `#1246` remains open/unqualified until its other shared-storage/
   D-CL7/security/advisory/provenance/independent-review/approval gates pass.
   Issue #1399 is closed; issue #1399 item 2 (no supported `receiver_url`
   CLI/BFF carrier; `chvctl migrate start --receiver-url` rejected) is tracked
   by open follow-up #1416; no code change is authorized.
3. Prove CP preflight before journaling/`migration_intent`, mismatched-CA
   refusal with source `Running`/resumable, CP-orchestrated rotation/CSR/
   advertise ordering, cleanup/orphan sweep, `unix:` unchanged (satisfied by
   existing automated/legacy regression evidence, not a Core-managed
   full-stack migration leg; end-to-end `unix:` legacy CLI/BFF proof remains
   blocked by issue #1399 item 2 / open follow-up #1416 and is out of current
   scope/follow-up),
   default seccomp on source/destination CH, packet-capture TLS/no-plaintext
   proof, and guest continuity.
4. Preserve the already-captured D-CL7, refusal, isolation, and
   ordering artifacts; complete the archive/host-guard provenance gaps or
   record explicit approver dispositions for each residual.
5. Run a fresh advisory/CVE snapshot and security-regression check on the
   exact candidate; obtain independent high-risk review; complete G0–G3.
6. Only at D1, once the W1.3 shared-storage/D-CL7/security/archive/review
   gates pass under the approved 2026-12-31 issue #1399 limitation/scope
   disposition and its authoritative spec/ADR/contract amendments, may
   maintainers decide on the atomic pin move and advisory closure. If any gate
   fails, keep v53.0 and the
   [advisory-discharge plan](https://github.com/o3kio/chv/blob/main/docs/plans/2026-12-29-1246-v53-advisory-discharge-plan.md)
   in force. `#1262` rows are revisited only at that qualified re-pin
   decision; no row is adopted now.

### P1 — W2: `#1350` node enrollment live qualification and Phase 4

**Merged implementation:** `#1371` (WebUI Add-host and pending invitations,
`chvctl node join-token`, `chv-node-join`, installer join-bundle/join-token,
token-only CSR enrollment, certificate-class enforcement, audit/rate-limit/
no-store handling, CP `0117`, targeted tests and review).

**Missing parts:**

- Fresh-host two-node nested-KVM live qualification of both WebUI bundle and
  CLI one-liner flows, including token list/create/revoke/cancel/reissue,
  max-uses/expiry/revocation, concurrent single-winner, wrong-node/tombstone/
  legacy/refusal matrix, and CSR/advertise mismatch.
- Zero-interruption evidence: existing CP/agent/stord/nwd/nginx PIDs,
  start times, `NRestarts`, continuous probes, in-flight VM/console operation,
  no config/cert/nginx rewrite, no CP migration/restart per add-host, no
  offline SQLite write, no `jwt.secret` in artifacts, no hidden
  `/etc/chv/jwt_secret`, no fixture/current-node key transfer, no new port.
- Upgrade/package evidence from pre-`0117` under the planned CP restart;
  `.deb`, `.rpm`, tarball, quick-install and package-smoke coverage.
- Phase 4 follow-up implementation/decision: per-node console trust (with
  `#1348`/`#1345`), WebUI CSR migration to token-only flow, legacy bootstrap
  retirement with compatibility policy, and 3-node join/rotation/revocation/
  reboot/console-trust evidence. Joined-node console stays unavailable until
  that trust is qualified.
- Close `#1350` only after the live evidence and Phase 4/follow-up
  dispositions are recorded.

### P1 — W3: `#1348` / `#1345` console and boot-log relay qualification

**Merged implementation:** `#1372` controller-side relay over existing agent
mTLS/UDS, CP-only Ed25519 node-bound tickets, additive `ConsoleService` RPCs,
default-off gate, typed old-agent refusal, installer/docs updates, no new
node port. `#1356`/`#1361` CSP and nginx-scope/browser-smoke fixes.

**Missing parts:**

- Live single-host browser → BFF → local agent UDS and multi-host browser →
  BFF → `NodeClientPool` → agent mTLS console/boot-log qualification on both
  direct CP `[http_tls]` and installed-edge paths.
- Ticket/authz matrix: key provisioning, node/audience/subject/expiry/`jti`
  binding, cross-node/replay/expiry/mismatch refusals, revoked/rotated node
  credentials, key rotation/rollback, missing/invalid key fail-closed,
  no legacy symmetric fallback, no ticket in URL/logs/metrics/errors.
- Compatibility/resource matrix: old agent typed unavailable with no `:8444`
  fallback; VM stop/delete drain; reconnect/backpressure; frame/idle/
  scrollback/connection limits; boot-log tail/cursor/path/traversal/symlink
  bounds; content-free audit/metrics.
- Exposure proof: `console_bind = "127.0.0.1:8444"` remains loopback, no new
  node port, nginx no longer requires per-node `:8444` map entries, and
  firewall/listener checks prove no exposure.
- `#1345` closure criterion: demonstrate the supported nginx-free serial-
  console path through the managed relay, or obtain explicit maintainer
  acceptance of the documented limitation. Its older issue AC assumes a
  routable `:8444`; that is superseded by the no-new-port invariant and must
  be reconciled by a maintainer disposition, not by exposing `:8444` or adding
  a port.
- Keep both managed relay and legacy direct mode default-off until separate
  security/authz review and enablement decisions.

### P1 — W4: `#974` never-materialised boot-volume reclamation qualification

**Merged implementation:** `#1370` Option A tombstone, immutable create marker,
guards, exact locator, stord partial-residue cleanup, CP `0118`, regression
tests, high-risk disclosure and independent review. Implementation is merged;
this is a data-loss/high-risk **lab qualification** gap.

**Missing parts:**

- Full-stack deterministic failed create before materialization → VM delete →
  terminal `DeleteVolume` tombstone with no live orphan; materialised boot
  volume retention (`#792`); partially materialised create convergence through
  journaled `DeleteVolume`; `#1015`/`#1036` retention and lease vetoes.
- Guard/refusal matrix: competing/dependent operations, backup, generation
  mismatch, provenance/authority absence, legacy/unmarked boot-delete typed
  refusal, symlink/sibling-VM/sibling-artifact/alternate-locator refusal,
  LVM/NFS locator parity, stord `.part`/conversion residue idempotence,
  absent-artifact/open-session/NFS-witness fail-closed behavior, no fallback
  into legacy direct-stord.
- Crash/restart/idempotency/rollback: duplicate ticks, reverse-order delete
  convergence, crash recovery, upgrade ordering (agents/Core runtimes before
  CP emits create-reclaim), `0118` immutability/pinning and additive-only
  rollback.
- Claim Approval Record with data-protection/high-risk approver and maintainer
  sign-off; no capability token is added; close only after evidence and
  accepted residual disposition.

### P1 — W5: `#1253` direct-kernel residual qualification

**Merged implementation:** ADR-022 direct-kernel boot paths are code-supported
and previously qualified for lifecycle, cloud-init/userspace marker, network
policy, reboot/stop-start, firmware regression, and full `chv-agent` restart.
Snapshot/restore L3b blockers were fixed in `#1302`; L2b requalification is
still pending.

**Missing parts:**

- L2b live full-stack snapshot/restore on current main after `#1246`/lab
  availability: exact boot identity/digest/cmdline/artifact paths/platform
  identity; typed refusals for missing/invalid/mismatched destination boot
  identity, missing artifact, digest mismatch, no firmware fallback; ADR-022
  destination resolution; terminal `vm_snapshots` lifecycle and observed-power
  gate.
- A second genuine direct-kernel image family or an explicit maintainer
  limitation record; record firmware full-agent-restart, timing, and unsynced
  crash-consistency limits truthfully.
- Cross-host migration/artifact distribution only after `#1246` qualified
  pin/TLS and a second-node lab; then prove destination artifact/identity
  resolution and typed refusals with a migration security review.
- Keep code-supported/unqualified until evidence or an explicit limitation
  record; no seccomp/plaintext bypass.

### P1 — W6: `#1203` online volume resize/attach/NIC closure

**Merged implementation:** offline resize and the online path behind
default-off tokens; `#1351` production-default refusal matrix and diagnostic
live resize/XFS/ext4/fault/race/retry evidence; `#1334` hermetic fault seams.
`online-volume-resize` is a scoped candidate; `online-volume-attach` and
`online-nic-attach` remain unqualified.

**Missing parts:**

- Remaining O3 live matrix on a clean fixed baseline and pinned CH: restart/
  crash of agent/stord/CP, lost-reply/ambiguous outcome, storage-grown/
  device-pending partial retry, concurrent lifecycle race, broader guest/
  filesystem/storage cases, and no state drift/duplicate work. Address or
  document the CP partial `RetryPending` message/UX observation; keep harness
  fault injection disclosed, not a production feature claim.
- Enablement prerequisites: separately reviewed durable attachment-identity/
  token handling (CP currently carries a caller-supplied attachment id),
  capability policy, and capability-specific UI/CLI controls for the qualified
  scope. Do not bundle attach or NIC enablement with resize.
- Capability-specific staged O4 decision for local raw `data`, growth-only,
  attached running VM resize only; guest filesystem growth remains operator
  responsibility; non-local/other classes and online detach stay out of scope.
- Keep both attach tokens default-off/unadvertised until their own failure/
  ambiguous/rollback and live matrices pass; update `#1050` row 16 only for
  the qualified scope; close only after evidence and decision.

### P1 — W7: `#1208` streamed image upload closure gaps

**Merged implementation/requalification:** implementation merged; `#1344`
requalification passed 176/176 on a clean locked build. The remaining work is
bounded live closure evidence, not a new feature lane unless a product defect
appears.

**Missing parts:**

- Exclusive `/dev/kvm` boot and matching-node template/VM create.
- Live `chv-stord` process restart.
- Non-local delete end-to-end.
- Real crash/race fault injection instead of SQLite-seeded rows.
- WebUI/browser upload qualification.
- Record 100 GiB cap boundary/non-resumable/raw-upload non-claims and any
  maintainer-accepted limitations. A discovered product defect stops the run
  and splits into a separately disclosed fix slice with regression tests.
- Close only after merged evidence and maintainer closure decision; no
  capability-token or release claim is implied beyond the proven upload path.

### P1 — W8: `#1213` ISO media and boot-order closure

**Merged implementation:** stopped-VM ISO media attach and boot-order edit;
non-root DAC refusal and UI smoke; CSP fixes (`#1356`/`#1361`). Both
`iso-media-attach` and `boot-order-ordering` remain default-off/unadvertised.

**Missing parts:**

- Build a valid independently bootable ISO fixture (GPT/MBR validation plus
  standalone boot proof) and capture firmware boot-manager enumeration/serial
  evidence showing ISO vs OS-disk selection under baseline/media-first/volume-
  first. The prior invalid fixture and all-boots-Ubuntu `Boot0007` run does
  not prove ordering.
- If pinned firmware does not predictably honor ordering, keep
  `boot-order-ordering` unadvertised and record the edit as unsupported/no-op
  rather than claiming success.
- Run direct-CP `[http_tls]` and installed-edge browser qualification for ISO
  attach/boot-order flows using the current CSP/serving fixes.
- Open/track create-time parity and cloud-init editing follow-ups; keep naming
  truthful (ISO media read-only disk; no ATAPI/CD-ROM/eject, live media, or
  boot-success guarantee).
- Separate maintainer enablement decisions per token; close only after
  evidence, decisions/holds, and follow-ups.

### P2 — W9: `#1256` performance profiles, hugepages, CPU allocation

**Merged implementation:** slices 1–2 (bounded 2 MiB evidence in `#1304`);
slice-3 design accepted; slice-3b CPU topology/SMT/offline/isolated inventory
and allocation carrier merged via `#1369` (CP `0119`, additive internal proto
field `23`). Slice 3b is inventory/carrier only; remaining slice-3 stages and
slice 4 are not implemented. `hugepage-accounting` is a fail-closed
compatibility token; `cpu-allocation` remains default-off/unadvertised.

**Missing parts:**

- Slice 2 requalification: fix/verify the parallel-start CP/BFF projection/
  truthfulness gap; provision a real 1 GiB hugepage pool and prove 1 GiB
  allocation/refusal, stop/start persistence, exhaustion/delete/withdrawal;
  rerun snapshot/restore after `#1253` L2b; prove cross-node migration only
  after `#1246` and multi-node/shared-storage lab; record the guest 128 MiB
  panic and other non-claims.
- Slice 3 implementation gate: maintainers must approve dedicated capacity
  that does not displace P0/P1 qualification lanes. Then implement remaining
  accepted-design stages (model/contract, Core durable allocation/admission,
  runtime payload/restore, CP/BFF/placement/migration carriers, dedicated
  resolution) per
  [the accepted slice-3 design](2026-12-29-1256-slice3-cpu-allocation-design.md),
  behind default-off gates. Do not start stages 3c–3f as a side effect of
  slice 3b; keep dedicated resolution gated until semantics are complete. No
  Core migration; if a CP migration is required, re-read the CP head and take
  the then-next free slot with pinning.
- Slice 3 live qualification: topology/SMT/offline/isolated inventory,
  explicit affinity, exclusive allocation/no overlap, placement refusal on
  insufficient/withdrawn/stale CPUs, `taskset -p` on vCPU threads, guest
  `lscpu` topology, stop/start/respawn reuse, restore normalization/mismatch
  refusal, migration preflight/re-pin/refusal and staging release, legacy/
  direct typed refusal, default-off/unadvertised token behavior.
- Slice 4 NUMA/zones remains deferred with `numa-aligned` refused until a
  separate design/qualification. Separate maintainer enablement decisions per
  token; close only when adopted slices are proven or explicitly descoped
  with recorded limitations.

### P2 — W10: `#1204` B4 live CPU/memory update

**Merged implementation/plan:** B4.1 create-time reservations (`#1364`,
internal support field `22`); B4.2 implementation plan merged (`#1367`) but
not approved for implementation. No durable CP carrier, live `/vm.resize`
execution, new operation kind, token, UI/CLI, or live KVM qualification.

**Missing parts:**

- Maintainers must approve starting B4.2 implementation. On current baseline,
  the plan's illustrative internal
  `NodeInventory.live_compute_update_support = 23` must be renumbered to the
  then-next free additive proto field after re-reading the proto, because
  `#1369` took field `23` (`cpu_topology_inventory`). Use additive
  `ResizeVmRequest.expected_generation = 7`; no migration unless separately
  planned/pinned.
- B4.2 implementation/review per the merged plan: default-off internal gates,
  Core `UpdateVm` authority, durable per-dimension progress events, CAS,
  fail-closed pending-resize/migration/old-agent behavior, no token/UI/CLI/CP
  live enablement, no legacy fallback, no snapshot/migration support claim
  from tests; automated gates, high-risk disclosure, independent review to
  `NO FINDINGS`.
- B4.3 nested-KVM qualification: guest CPU online/enumeration, ACPI memory
  online/growth/ceiling/alignment, no-op/retry idempotence, partial/lost-reply/
  ambiguous handling, host memory pressure/refusal, stop/start preservation,
  snapshot/restore and migration fail-closed behavior; `virtio-mem` remains
  separate/unqualified.
- B4.4 enablement only after B4.3 evidence and a separate maintainer decision
  for `live-update-vcpus`/`live-update-memory` and CP/BFF/UI/CLI flows with
  enforced CAS/409 semantics; no overcommit guarantee or shrink claim; update
  `#1050` rows only for qualified scope.

### P2 — W11: `#480` lab, then `#869` / `#870` / `#871` storage and live migration

**Current truth (2027-01-01):** partial 3-node nested-KVM lab progress and
2026-12-30 evidence exist; no declared repeatable topology/harness matrix or
5-node topology. E07 NFS is `[CODE-SUPPORTED, UNQUALIFIED]`; E08
implementation is merged with hermetic/contract evidence but its
3-node/5-node/cross-host lanes are unrun; E09 remains blocked by `#1246`
(qualification pending G1/G2/G3/D1) plus E07/E08/P7-5/P7-6 lab evidence.
W1.1/W1.2 fixes (`#1380`) and `#1395`–`#1399` resolutions are merged;
`#1396` closed 2027-01-01 and `#1428` merged the Q1/W1.3 evidence (exercised
narrowed Core-managed shared-storage scope PASS; NOT QUALIFIED pending
G1/G2/G3/D1).

**Missing parts:**

- `#480`: repeatable 3-node and 5-node nested-KVM provisioning/package/service
  enrollment, isolated networking/storage, host guards, cleanup, and declared
  scenario matrix with pass/fail/run IDs under `docs/evidence/cluster-1.0/`.
  Include failure/partition/restart scenarios and multi-migration runs. This
  is enabling infrastructure, not a capability claim.
- `#869` E07: run the declared NFS matrix: nonzero `fsid`, different absolute
  mount paths, same-export lifecycle, simultaneous attach race with exactly
  one winner, lease expiry without authority transfer, CP grant/takeover,
  standby only under `handoff_prepared`/revocation on failed cutover, NFS
  disconnect degraded health/typed error, active-I/O expiry pause/stop +
  `write_unfenced`, cross-host real VMM. No new code unless evidence exposes a
  defect.
- `#870` E08: run the 3-node KVM + NFS-server lane, 5-node capacity-contention
  lane, and cross-host/different-mount-path runtime lane required by the epic;
  verify checksum/commit/rollback, crash/reaper recovery, source retention,
  and `export_ref` portability. Split any discovered defect into a disclosed
  fix slice.
- `#871` E09: only after W1 (`#1246` fixed/qualified), W11 lab, E07/E08, and
  P7-5/P7-6 lab evidence, run the shared-storage live-migration matrix
  including pause-first refusal/negative-check scope only, not a Core-managed
  pause-first stop-the-world migration leg (see the approved
  [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)),
  failure/refusal paths, leases, no plaintext, D-CL7, 3-/5-node and multi-run
  scenarios, then a separate token-enablement review. The prior 2026-12-30
  full-stack failure was fixed by `#1380` and superseded by the merged
  2027-01-01 Q1/W1.3 evidence (`#1428`); `#1246` qualification awaits
  G1/G2/G3/D1, and `#1396` closed 2027-01-01. No claim of
  live/concurrent-write migration, multi-host support, HA, automatic failover,
  or blackout SLO.

### P2 — W12: Tracking, governance, and deferred issues

These stay open under their recorded dispositions; they are not independent
implementation lanes unless a prerequisite closes or maintainers record a new
ruling:

- `#1244` program umbrella and `#1193` Day-2 tracker stay open while children
  remain open/dispositioned.
- `#1050` remains OPEN/NO-GO; legacy authority is frozen/compatibility-only.
  Row 16 waits for `#1203` scoped enablement; rows 5/6 wait for W1 plus
  P7-5/P7-6 lab qualification; no legacy handler deletion or removal date is
  authorized by this plan.
- `#1262` stays open for its tracking role until a qualified re-pin decision
  and recorded dispositions meet its acceptance criteria; no independent code
  lane.
- `#875` needs an explicit tiered qualification scope/exclusions record and
  dependency/support-matrix alignment; no field-qualification claim.
- `#1112` E14 implementation remains held behind E09 M4 + E11 key-separation
  gates; no work item 1, migration slot, transport, S3, promotion, or HA/DR
  claim now.
- Deferred/design-only: `#186`, `#865`, `#866`, `#872`, `#873`, `#1024`,
  `#1028`, `#1051`, `#1255`, `#1257`, `#1261` retain their recorded
  dispositions (see §3). `#866` snapshot/clone qualification waits for lab/
  `#1246`; `#872` rolling upgrade waits for qualified E09; `#873` backup/
  restore stays fenced pending E04/E07/E09; `#1051` is opportunistic
  non-conflicting extraction only; post-stable items stay post-stable.

## 3. Per-issue implementation completion estimate

**Estimates are planning-only and do not change issue/qualification status.**
Every open issue below remains open; no qualification, approval, enablement,
pin move, or closure is claimed.

| Issue | Scope | Implementation estimate | Basis and remaining gaps | Qualification / approval / enablement / closure |
|---|---|---:|---|---|
| `#1246` | CH migration mTLS, pin, advisories | 65% (evidence merged) | TLS/seccomp/pin fixes and r4 evidence merged; `#1428` merged the 2027-01-01 Q1/W1.3 evidence on tested baseline `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS (shared-storage migration with PCAP/plaintext scans, cancel, failure/cleanup/retry, refusals, rotation/advertise ordering, orphan sweep/reaper convergence, D-CL7, host security regression, fresh advisory snapshot). `#1396` closed 2027-01-01; `#1427` fixed clean-install CP-role firmware provisioning. Remaining: G1 approver dispositions for unexecuted/residual items, G2 independent high-risk review + security/data-protection approver acceptance, G3 maintainer approval, advisory-discharge plan §5 exit criteria disposition, and D1 conditional pin/advisory decision. Under the approved 2026-12-31 issue #1399 limitation/scope disposition, Core-managed pause-first `local_precopy` is out of current Core-managed qualification scope and `local_precopy` `tcp:` TLS remains separately unqualified/blocked per ADR-056 §11 with no encrypted-migration claim; shared-storage evidence does not substitute and is not a prerequisite. Issue #1399 is closed; issue #1399 item 2 (`receiver_url` CLI/BFF gap) is tracked by open follow-up #1416. | Unqualified/unapproved; pinned v53.0 with advisory exposure; no pin move or closure. |
| `#1262` | Post-v53 CH feature tracking | 50% (tracking/disposition only) | Per-row dispositions recorded (no adopt; 11 defer; `cpus.kvm_hint_realtime` won't-do); re-pin decision and any adopted child updates pending. | No code lane, no row adopted; stays open for tracking role. |
| `#1350` | WebUI/CLI node enrollment | 85% | WebUI/CLI/helper/installer/CSR/audit/cert-class/CP `0117` merged with tests/review. Remaining: two-node live qualification/refusal/zero-interruption/packaging evidence; Phase 4 console trust, WebUI CSR migration, legacy retirement. | Unqualified; multi-host still unqualified; no closure. |
| `#1348` | Managed console/boot-log relay | 90% | Controller relay, node-bound tickets, agent RPCs, BFF bridge, default-off gate, audit/metrics merged. Remaining: live single/multi-host transport, ticket/key rotation/revocation, drain/backpressure/bounds, exposure proof, issue AC reconciliation with no-new-port invariant. | Code-supported/unqualified; default-off; no closure. |
| `#1345` | WebUI CSP and nginx-free edge | 90% | CSP hash/bootstrap fix, proxy-only nginx examples, browser smoke, managed relay merged. Remaining: supported nginx-free serial-console live proof or explicit limitation disposition on current baseline. | Open/unqualified; no enablement claim. |
| `#974` | Never-materialised boot-volume reclamation | 100% code | Option A tombstone, create marker, guards, exact locator, stord residue cleanup, CP `0118`, tests/review merged. Remaining: W4 live data-loss/refusal/crash/upgrade qualification and approver record. | Unqualified/unapproved data-loss path; no closure. |
| `#1256` | Per-VM performance profiles | 45% | Slices 1–2 and slice-3b carrier/inventory (`#1369`) merged; bounded 2 MiB evidence. Remaining: slice 2 1 GiB/parallel-start/snapshot/cross-node gaps; slice 3 remaining stages + live qual; slice 4 deferred. | Unqualified; `cpu-allocation` default-off/unadvertised; no closure. |
| `#1204` | B4 live CPU/memory update | 35% | B4.1 reservations (`#1364`) and B4.2 plan (`#1367`) merged. Remaining: B4.2 approval/implementation (field renumber, CAS/progress/gates), B4.3 nested-KVM qual, B4.4 enablement. | No live token/claim; B4.2+ gated; no closure. |
| `#1203` | Online disk resize/attach/NIC | 65% | Offline + online path merged behind default-off gates; bounded O3 evidence and refusal matrix. Remaining: O3 fault/race/restart/partial-retry/broader matrix, durable attachment identity/token + policy + UI/CLI prerequisite, scoped O4 enablement. | Attach/NIC unqualified; all tokens default-off; no closure. |
| `#1208` | Streamed image upload | 100% code | Implementation merged; `#1344` requal 176/176 PASS. Remaining: W7 closure-gap requal (exclusive KVM boot/create, stord restart, non-local delete, real fault/race, UI) or accepted limitations. | Requalified subset only; closure decision pending; no release claim. |
| `#1213` | ISO media attach and boot-order | 75% | Stopped-VM ISO/boot-order implementation, DAC/UI smoke, CSP fixes merged. Remaining: valid bootable ISO/firmware enumeration/ordering proof (or no-op hold), direct-CP/installed-edge UI qual, create-time/cloud-init follow-ups. | Both tokens default-off/unadvertised; no closure. |
| `#1253` | Direct-kernel boot | 85% | Lifecycle/cloud-init/network/firmware/full-agent-restart evidence and `#1302` blockers fixed; code-supported/unqualified. Remaining: L2b snapshot/restore requal, second image family or limitation, post-hardening legs, cross-host after `#1246`. | Unqualified for remaining scope; no closure. |
| `#480` | Repeatable nested-virt multi-node lab | 20% | Partial lab smoke and 2026-12-30 3-node evidence only. Remaining: repeatable 3/5-node harness/topology, provisioning, isolation/storage, host guards/cleanup, declared scenario/failure matrix. | Enabling infrastructure only; no qualification claim; open. |
| `#869` | E07 interim NFS class | 90% | Lease/witness/renewal/self-pause/Core-managed attach/detach/portable export registry implemented and lab-smoked. Remaining: declared NFS matrix incl. 5-node, different mount paths, races, disconnect/active-I/O/`write_unfenced`, cross-host VMM. | Code-supported/unqualified; no closure. |
| `#870` | E08 offline volume migration | 90% | Copy/verify/commit/rollback/reaper/CP journal/BFF/CLI implementation merged with hermetic tests. Remaining: 3-node/5-node/cross-host/different-mount runtime lanes and any defect fixes. | Code-supported/unqualified; no closure. |
| `#871` | E09 live migration | 70% | Core/CP orchestration, re-home callers, lease/TLS work merged; 2027-01-01 Q1/W1.3 evidence records exercised narrowed Core-managed shared-storage scope PASS but W1.3/Q1 remains unqualified pending G1/G2/G3/D1, with `#1396` closed 2027-01-01. Remaining: complete `#1246` G1/G2/G3/D1, E07/E08/lab, full matrix + token review. | Unqualified; no multi-host/live claim; no closure. |
| `#1050` | Retire legacy authority | 55% (tracking/matrix estimate) | Many Core-managed paths/routes landed; matrix has closed/partial rows and retained legacy compatibility. Remaining: rows 1/3/4/5/6/8/9/10/11/12/13/14/15/16 gates, P7-5/P7-6/P7-7 lab, deprecation/rollback/removal decision. | OPEN/NO-GO; legacy compatibility retained; no removal date. |
| `#1112` | E14 active-passive replication | 10% (design/plan only) | ADR/spec/contract and bounded plan merged; implementation held. Remaining: explicit waiver or E09 M4 + E11 gates; no config/identity/transport/S3/promotion work started. | Design-only; no HA/DR claim; no migration slot; open. |
| `#875` | E13 hardening/field qualification | 10% | Existing infra/qualification docs only; no field qualification. Remaining: tiered scope/exclusions doc, scale/chaos/field evidence, dependency/support-matrix alignment. | Tracking; no field claim; open. |
| `#1193` | Day-2 VM operations tracker | 65% (tracking estimate) | Many Day-2 child capabilities implemented/partially qualified; open children remain (`#1203`, `#1204`, console, etc.). Remaining: close/disposition children truthfully. | Tracking only; no separate qualification claim; open. |
| `#1244` | CH capability roadmap umbrella | 50% (tracking estimate) | Several child slices/qualifications merged and partial lab evidence captured; cross-host/multi-host and several capabilities unqualified. Remaining: child lanes above. | Tracking only; no umbrella support claim; open. |
| `#186` | VMware migration assessment/import | 0% | No code; deferred until real vSphere fixtures/offline inventory scope and naming/adoption decisions. | Deferred/backlog; no claim; open. |
| `#865` | E03 VLAN-aware networking | 5% (design only) | Explicitly deferred; no partial VLAN code until 3/5-node uplink lab and packet-capture isolation proof. | Deferred; gate off; open. |
| `#866` | E04 snapshot/clone | 65% | Prior bounded work exists; running-VM nested-KVM/cross-node/concurrency evidence still gated by lab/`#1246`. | Qualification-gated; no new implementation push; open. |
| `#872` | E10 rolling upgrade/evacuation | 10% (design only) | Waits for qualified E09; no implementation now. | Design/spec gate; open. |
| `#873` | E11 backup/restore v1 | 15% (route fence/design) | Route remains fenced (`501 NOT_IMPLEMENTED`); bounded plan only after E04/E07/E09 prerequisites. | Design-first/fenced; open. |
| `#1024` | YAML parser `serde-saphyr` 3.x | 0% | Deferred post-stable; needs own PR with strict numeric rejection/YAML-contract tests. | Deferred post-stable; open. |
| `#1028` | Dedicated `chv-stord` user | 0% | Option B retained through v0.4.0 stable; Option A post-stable with validator/permission migration/rollback/smoke. | Deferred post-stable; open. |
| `#1051` | Split oversized production modules | 30% | Opportunistic non-conflicting extraction only; must avoid active high-risk lane files. | Refactor backlog; no behavior/qualification claim; open. |
| `#1255` | VFIO PCI passthrough | 0% | Deferred until named operator need + IOMMU/device lab; no ADR/implementation. | Deferred/design-first; open. |
| `#1257` | virtio-fs host directory shares | 0% | Deferred; no named need; external `virtiofsd` lifecycle/sandboxing/packaging unplanned. | Deferred/design-first; open. |
| `#1261` | AMD SEV-SNP/IGVM | 0% | Deferred pending AMD SNP hardware/firmware lab and attestation product decision; no ADR/claim. | Deferred/design-first; open. |

## 4. Sequencing, lab exclusivity, and approval gates

### 4.1 Recommended order

1. **Completed P0 fix lane (historical; baseline `f4ada4ae`):** W1.1/W1.2
   merged in PR `#1380` with real deterministic-id regression tests and
   independent review; `#1395`–`#1398` product fixes merged in `#1404`/
   `#1405`/`#1406` with `#1412`/`#1415` follow-ups; `#1395`/`#1397`/`#1398`
   closed; `#1396` subsequently closed 2027-01-01 on fresh `1efaf7d0`
   evidence. Keep all default-off capabilities off.
2. **Completed P0 Q1 live lane (evidence merged; G1/G2/G3/D1 pending):** the
   narrowed W1.3/Q1 campaign ran on clean fixed baseline `1efaf7d0` and its
   evidence merged in PR `#1428`: exercised Core-managed shared-storage scope
   PASS, NOT QUALIFIED. `#1427` merged the clean-install CP-role firmware fix
   found by the QFB campaign. The next step is the
   [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md)
   (G1 dispositions, G2 review/security approval, G3 maintainer approval,
   advisory-discharge exit criteria disposition, D1 conditional pin/advisory
   decision). Under the approved 2026-12-31
   [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md),
   Core-managed `local_precopy` is out of current Core-managed qualification
   scope and `local_precopy` `tcp:` TLS remains separately unqualified/blocked
   per ADR-056 §11 with no encrypted-migration claim; shared-storage evidence
   does not substitute and is not a prerequisite. Do not move the pin or adopt
   `#1262` rows before D1; request a bounded rerun only if review rejects the
   evidence or requires a post-`#1427` candidate.
3. **Parallel non-lab work:** prepare W2, W3, W4, W5, W6, W7, W8
   qualification packages and issue/tracker reconciliations; start no
   concurrent live leg without explicit exclusive lab coordination. W2/W3 can
   share the same two-node lab boundary, with W3 per-node console trust
   coordinated with W2 Phase 4.
4. **P1/P2 lab queue:** use exclusive slots for `#1350` and `#1348`/`#1345`
   first, then the bounded P1 evidence lanes (`#974`, `#1208`, `#1213`,
   `#1203`, `#1253` according to priority and prerequisites). Do not let
   `#1256` slice 3 or `#1204` B4.2 implementation displace P0/P1
   qualification; both need explicit maintainer capacity/implementation
   approval first.
5. **Cross-host/multi-node:** `#1253` cross-host and `#1256` cross-node wait
   for W1 plus a second-node lab. `#480` repeatable lab comes first, then
   `#869` E07, `#870` E08, and only then `#871` E09.
6. **Governance/deferred:** update tracking issues only with truthful status;
   do not schedule deferred/design-first items without a named need, reviewed
   plan, lab, and gate.

### 4.2 Lab exclusivity and package rules

- Live legs may not run concurrently without explicit exclusive `/dev/kvm`
  and deployment-root coordination.
- Build with the standard `cargo build --release --workspace --locked` release
  profile; temporary lockfile normalization, diagnostic flags, or host-side
  workarounds are not qualification.
- Keep default seccomp on every CH invocation. No `--seccomp false`, `log`, or
  `errno` qualification, no plaintext migration fallback, no `:8444`
  exposure/new node port, no `jwt.secret` distribution, no CP-minted node
  private keys, and no trust downgrade.
- Keep default-off gates off: `online-volume-resize`, `online-volume-attach`,
  `online-nic-attach`, `boot-order-ordering`, `iso-media-attach`,
  `cpu-allocation`, live-compute tokens/flags, and managed console/boot-log
  relay.
- Preserve failed attempts; never patch an evidence binary/harness to turn a
  failure into a pass.
- High-risk changes require PR disclosure and linked verification evidence per
  [`CONTRIBUTING.md`](../../CONTRIBUTING.md); independent read-only review to
  `NO FINDINGS` (or recorded findings disposition) is required before approval.

### 4.3 Decision checkpoints and closure

- **D0:** lane owners and Claim Approval Records accepted; baseline/issue
  truth reconciled; no capability changes.
- **D1:** W1.3/Q1 evidence merged (`#1428` on `1efaf7d0`; `#1396` closed
  2027-01-01; `#1427` post-baseline firmware fix), G1 approver dispositions,
  full-stack/D-CL7 evidence, provenance, advisory/CVE check, G2
  review/security acceptance, advisory-discharge plan §5 exit criteria, and
  G3 maintainer approval accepted → conditional atomic pin move/advisory
  decision and `#1262` revisit. Any failed/missing gate stops the pin move and
  keeps v53.0 plus the advisory-discharge plan.
- **D2:** W2 and W3 live evidence accepted → enrollment/console claim decision;
  Phase 4 and enablement separately.
- **D3:** W4–W8 evidence/limitations accepted → per-claim closure and
  per-token enablement decisions.
- **D4:** W9–W11 staged decisions only after prerequisites and capacity
  approval; release/status updates only after release-manager review and
  required gates.

Do not close an issue or change a claim/tier until the closure checklist in
the [2026-12-30 plan](2026-12-30-claim-approval-and-qualification-plan.md) §5.3
is satisfied, including merged evidence, high-risk/security review, explicit
maintainer decision, truthful issue wording, and (when claiming a release)
`python3 -B scripts/check-release-status.py --check` plus `make docs-check`.

## 5. Validation ladder for the first implementation PRs

The minimal validation for W1.1/W1.2 (historical; merged in `#1380`) and
fixed-baseline follow-up migration work is:

```bash
cargo check -p chv-controlplane-store -p chv-controlplane-service -p cellhv-core-operations -p chv-agent-core -p chv-agent-runtime-ch
cargo test -p chv-controlplane-store -p chv-controlplane-service -p cellhv-core-operations -p chv-agent-core -p chv-agent-runtime-ch
cargo clippy -p chv-controlplane-store -p chv-controlplane-service -p cellhv-core-operations -p chv-agent-core -p chv-agent-runtime-ch --all-targets -- -D warnings
```

Then widen to the repository gates before declaring the change complete:
workspace build, `cargo nextest run --workspace --no-fail-fast`,
`cargo test --workspace --doc`, workspace clippy/fmt, migration
immutability/uniqueness checks, frontend build if touched, and
`make docs-check` (plus `git diff --check`). The merged 2027-01-01 Q1/W1.3
evidence (`#1428`) preserves its own archive, host guards, artifact hashes, and
disclosures; any future bounded rerun requires the same plus independent review,
and no validation here is a qualification claim.

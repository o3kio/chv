# Wave 4 fast-spicy execution plan (2026-12-26)

**Status:** bounded execution plan recorded before implementation.
**Baseline:** `origin/main@fcbe91ac` (`Merge pull request #1281 from
o3kio/feat/1253-direct-kernel`), which already includes the merged #1253
direct-kernel work and the Wave 2/3 lanes. Current migration heads are Core
`0019` and CP `0112`.

This wave implements the next bounded, high-value lanes selected from the
open-issue analysis:

| Lane | Issue | Branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1 | `#1254` | `feat/1254-virtio-balloon` / `/tmp/opencode/chv-1254` | Virtio-balloon design addendum plus create/resize/runtime/BFF/CLI/metrics support | CP `0113_vm_balloon.sql` (additive typed columns on `vm_desired_state`; reserved after #1253 merged) |
| L2 | `#1256` slice 1 | `feat/1256-perf-profile-topology` / `/tmp/opencode/chv-1256` | Performance-profile ADR plus `cpus.topology` and `cpus.core_scheduling` implementation; no scheduler changes | None expected |
| L3a | `#1246` design | `docs/1246-migration-tls-adr` / `/tmp/opencode/chv-1246-adr` | Native TLS migration ADR/contract amendment only | None |
| L3b | `#1246` implementation | `feat/1246-migration-tls` / `/tmp/opencode/chv-1246` | `tls_dir` materialization, TCP migration preflight/runtime fields, typed refusals, tests and qualification evidence | None expected |

`#1253` is already merged as PR #1281 and is not reimplemented here.
`#1252`/`#1258` remain open only for unavailable guest `fio`/`iperf3`
performance evidence; `#1259` remains open because the release `OnDemand`
measurement was not faster; `#1024` remains post-stable-deferred; `#974` remains
product-decision-gated. Those are not implementation lanes in this wave.

## Shared rules

- Every branch starts from current `origin/main` (`fcbe91ac` or newer rebase);
  no stacking, except L3b explicitly starts only after L3a has merged.
- One owner per shared file/hunk. Do not edit `CHANGELOG.md`, `Cargo.lock`,
  `ui/package-lock.json`, historical migration files, or pinned historical
  migration hashes.
- No migration is planned for L2, L3a, or L3b. L1 owns the single reserved additive
  CP migration slot `0113_vm_balloon.sql` after #1253's merged `0112`; it must not
  edit historical migrations or take any other slot. If any other lane proves a
  migration is unavoidable, stop and report instead of editing migrations.
- Never hand-edit `gen/rust/`; regenerate via a workspace build and commit only
  affected generated output.
- Preserve single-writer/Core authority, typed refusals, fail-closed behavior,
  and existing legacy fences. Do not add new legacy fallbacks or capabilities.
- Use `tracing`, not `println!`, in library crates. Avoid panics in service
  code and use `chv-errors` structured errors.
- Keep Svelte components under the repository size limit and use
  `mutateWithRefresh()` for UI mutations.
- PRs use `Refs #<issue>` only (never closing keywords), include exact scope,
  tests/evidence, non-claims, and high-risk disclosure where applicable.
- Commit messages are signed. Before opening a PR, run an independent read-only
  review loop, fix all findings, and re-review until `NO FINDINGS`. Run the
  targeted checks and the repository gates that apply before declaring the
  branch complete.
- Truthfulness: do not claim qualification or capability beyond what tests or
  live evidence actually prove. If an acceptance criterion is not met, state it
  explicitly and keep the issue open rather than overclaiming.

## L1 — `#1254` virtio-balloon

### Decision (recorded in ADR-054)

Add `docs/specs/adr/054-virtio-balloon-and-memory-reclaim.md` as the short
addendum to ADR-052. Decisions:

- Balloon is **opt-in per VM**; absent configuration keeps the existing
  `vm.create` payload byte-identical and emits no balloon device.
- When configured, defaults are `size = 0`, `deflate_on_oom = true`,
  `free_page_reporting = true`.
- CHV does **not** perform memory overcommit in this slice. The balloon is
  reclaim-only; scheduling/quota accounting continues to charge configured
  guest memory. An automatic overcommit controller is out of scope.
- Hugepage/shared-memory interaction is documented; migration/snapshot must
  preserve the balloon config or fail closed on an incompatible/mismatched
  config. Guest-side free-page-reporting evidence remains a qualification gate.

### Required scope

1. **Durable model and compatibility**
   - Add the additive CP migration `0113_vm_balloon.sql` with typed nullable
     balloon columns on `vm_desired_state` (or equivalent typed carrier) so
     create-time settings survive asynchronous CP dispatch and restart; NULL/absent
     must preserve existing VM behavior. Do not edit historical migrations.
   - Add an optional balloon config carrier (`enabled`/size/`deflate_on_oom`/
     `free_page_reporting`, final naming determined by the existing serialization
     patterns) to the Core/legacy VM definition, CP desired-state/agent spec, and
     `chv-hypervisor-api::VmConfig`.
   - Keep absent fields serde-compatible with existing definitions/journals;
     validate all supplied values strictly, including bounds and coherent
     zero-size/headroom rules. Add parity tests at legacy/Core/CP boundaries.
2. **Runtime and Cloud Hypervisor payload**
   - Emit CH `balloon` (`size`, `deflate_on_oom`, `free_page_reporting`) at
     create time only when configured; persist the config in `vm-config.json`.
   - Normalize/validate it in `restore_marker.rs`; restore/migration config
     comparison must preserve it and refuse mismatches.
   - Add an adapter/runtime method to resize the balloon target using CH
     `PUT /api/v1/vm.resize` with `{"desired_balloon": N}`; validate bounds and
     VM state, keep the per-VM lifecycle lock, and never silently stop/restart
     the VM. Read actual memory from CH `vm.info` (`memory_actual_size` or the
     pinned v53 equivalent) for truthful reporting.
3. **Control-plane/BFF/CLI surface**
   - Carry create-time balloon settings through the authoritative
     Core/CP/BFF path without a raw VmConfig passthrough.
   - Expose an admin-only, audited BFF/CLI balloon target mutation with
     validation and refusal when the VM was not created with a balloon; read back
     target vs actual truthfully.
   - Add focused metrics/read-model support for balloon target vs actual memory
     without fabricating guest usage or overcommit claims. UI exposure is
     optional if a bounded metrics/read surface is sufficient; do not block the
     lane on a new WebUI control.
4. **Tests and evidence**
   - Exact payload JSON tests for absent balloon, explicit balloon defaults, and
     invalid config refusal before any VMM call.
   - Runtime/adapter `desired_balloon` body and state/bounds refusal tests.
   - Restore/migration normalization/preservation/mismatch tests.
   - BFF/CLI authorization, audit, validation, and replay/idempotence tests.
   - Add `docs/evidence/virtio-balloon-1254.md` only if a real nested-KVM
     qualification run is performed; otherwise record explicit non-claims and
     keep #1254 open for guest RSS/reclaim/inflate-deflate/snapshot/migration
     qualification.

### Risks / non-claims

- High-risk disclosure for memory accounting and lifecycle/device behavior.
- No overcommit controller, no `vm.balloon-stats` claim (upstream post-v53),
  no guest RSS drop claim without live evidence.

## L2 — `#1256` slice 1: `topology` + `core_scheduling`

### Decision (recorded in ADR-055)

Add `docs/specs/adr/055-vm-performance-profiles.md` defining named profiles
(`standard`, `dedicated`, `numa-aligned`) and the host CPU allocation, migration,
hugepage accounting, and hotplug interaction rules. This wave implements only
slice 1:

- explicit `cpus.topology` (threads/cores/dies/packages), with consistency
  validation against `vcpus`/reservations; and
- explicit `cpus.core_scheduling` (`Vm`, `Vcpu`, `Off`).

`cpus.affinity`/dedicated-CPU scheduler allocation, `memory.hugepage_size`
capacity accounting, and guest `numa[]`/`memory.zones[]` are follow-up slices,
not part of this lane.

### Required scope

1. **Model and validation**
   - Add optional topology/core-scheduling carriers through the durable
     Core/legacy VM definition and `chv-hypervisor-api::VmConfig` (no new
     database migration expected; preserve JSON compatibility).
   - Validate topology product and bounds consistently with existing nested
     topology rules and save/restore compatibility; reject partial/invalid
     combinations before journaling/VMM mutation.
   - Define named-profile mapping in the domain/API boundary; implementations
     may store the resolved explicit fields for the two slice-1 knobs without
     raw Cloud Hypervisor config passthrough.
2. **Runtime payload**
   - Emit CH `cpus.topology` and `cpus.core_scheduling` when configured; keep
     existing default payload bytes unchanged when absent.
   - Persist and preserve the fields across stop/start/respawn and
     restore/migration normalization/comparison.
3. **Tests and evidence**
   - Exact CH `cpus` JSON tests for absent, explicit topology, core scheduling,
     and validation refusals.
   - Core/legacy parity, restore/migration mismatch refusal, and profile
     validation tests.
   - Add `docs/evidence/performance-profile-slice1-1256.md` only for real
     qualification runs (`lscpu`/host thread evidence); otherwise record
     explicit non-claims. Slices 2-4 remain follow-ups and #1256 stays open.

### Risks / non-claims

- High-risk disclosure for CPU topology / SMT isolation semantics.
- No vCPU pinning, no scheduler exclusivity, no hugepage/NUMA/migration
  re-pin claim in this slice.

## L3a — `#1246` native TLS migration design

Write `docs/specs/adr/056-migration-memory-stream-tls.md` plus the necessary
amendments to `docs/specs/contracts/chv-live-migration-v1.md` and the cluster
spec. Must decide, using Cloud Hypervisor v53 `tls_dir` requirements:

- certificate source and issuance: reuse the existing node client/server
  enrollment identity or a dedicated migration identity; exact file names
  (`ca-cert.pem`, `client-cert.pem`, `client-key.pem` on source;
  `server-cert.pem`, `server-key.pem`, `ca-cert.pem` on destination);
- materialization directory location/permissions (`0600`, confined under the
  node/VM runtime state), no secret persistence in CP journals;
- rotation behavior for in-flight migrations and new handshakes;
- mandatory fail-closed preflight refusal when TLS material is missing,
  expired, malformed, or absent on either side before `migration_intent` is
  journaled;
- network isolation (D-CL7) remains mandatory defense-in-depth, not replaced by
  TLS; `unix:` same-node URLs remain unchanged;
- exact additive proto/config carriers and error codes.

L3a is docs-only and must merge before L3b starts.

## L3b — `#1246` native TLS migration implementation

After L3a merges:

- Materialize confined per-migration `tls_dir` material for source/destination
  VMMs from the approved agent identity/config without exposing private keys to
  the control plane.
- Pass `tls_dir` in both CH `vm.send-migration` and `vm.receive-migration`
  bodies for `tcp:` URLs; leave `unix:` unchanged and keep explicit tuning
  serialization intact.
- Add typed preflight/admission refusal for missing/invalid/expired material
  before journaling and VMM mutation; preserve source-running/resumable behavior
  and attributable handshake failures.
- Add exact payload/wire tests, missing/mismatched-CA refusal tests and
  high-risk disclosure. Run a live packet-capture qualification leg only when
  available and record it under `docs/evidence/`; otherwise state explicit
  non-claims and keep #1246 open.

### Risks / non-claims

- High-risk security/data-path change; no unencrypted fallback for `tcp:`,
  no stord disk-channel change, no post-copy, no qualification claim without
  evidence.

## Review, PR, and merge workflow

For every lane:
1. Implement on its own worktree/branch from the current `origin/main`.
2. Run targeted tests and checks; fix failures.
3. Run an independent read-only review subagent against the branch diff; fix
   every finding and re-review until `NO FINDINGS`.
4. Run applicable full repository gates (workspace build/test/doctest/clippy/fmt,
   migration checks if touched, docs check, UI checks if touched).
5. Rebase onto updated `origin/main` if needed, rerun affected checks, and open
   a PR with exact scope/non-claims/evidence, `Refs #<issue>`, and high-risk
   disclosure where required.
6. If the PR is green and mergeable, merge it following the repository
   protection workflow; otherwise report the exact blocker. Rebase remaining
   lanes after each merge.

No lane may claim qualification or capability beyond what its tests/evidence or
live run actually proves.

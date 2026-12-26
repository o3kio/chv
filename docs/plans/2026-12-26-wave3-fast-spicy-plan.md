# Wave 3 fast-spicy execution plan (2026-12-26)

**Status:** bounded execution plan recorded before implementation.
**Baseline:** `origin/main@a6a260a2` (`Merge pull request #1277 from o3kio/feat/1259-restore-options`).
Current migration heads: Core `0019`, CP `0111`.

This wave implements the next set of fast/easy/high-value lanes selected from the
open-issue analysis:

| Lane | Issue | Branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1 | `#1024` | deferred (no merge in this wave) | Deliberate `serde-saphyr` 3.x YAML contract migration; **deferred until after stable `v0.4.0` per issue `#1024` acceptance and current post-stable release gates** | None |
| L2 | `#1259` | `docs/1259-ondemand-release-evidence` / `/tmp/opencode/chv-1259-evidence` | Release-build `OnDemand` vs `Copy` restore qualification evidence and issue closeout | None |
| L3 | `#1253` | `feat/1253-direct-kernel` / `/tmp/opencode/chv-1253` | ADR-022 `direct_kernel` boot mode end to end: durable contract, artifact set resolution, runtime payload, authority/API/CLI, restore/migration checks, tests and qualification evidence | Only if proven unavoidable: next free CP `0112`, Core `0020` |

Issue `#1258`/`#1252` remain open only for guest `fio`/`iperf3` performance
evidence; those tools are still unavailable in the qualification guest, so they
are intentionally not part of this wave. `#974` remains decision-gated and
migration-scoped; it is not part of this wave.

## Shared rules

- Every branch starts from current `origin/main` (`a6a260a2` or newer rebase);
  no stacking.
- One owner per shared file. Only a future `#1024` post-stable lane may edit
  `Cargo.lock`. No lane edits `ui/package-lock.json`, historical migration
  files, or pinned historical migration hashes. `CHANGELOG.md` is not edited by
  implementation lanes; the coordinator records consolidated user-facing
  entries in a post-merge documentation PR, and PR bodies name the exact
  required entries (including breaking YAML/boot-contract changes).
- New migrations are allowed only where this plan assigns a slot (L3, if
  proven unavoidable); they must be additive and pinned correctly. If CP/Core
  schema change is not strictly required, prefer no migration.
- Never hand-edit `gen/rust/`; regenerate via workspace build and commit only
  generated output affected by proto changes.
- Preserve single-writer/Core authority, typed refusals, fail-closed behavior,
  and existing legacy fences. Do not add new legacy fallbacks.
- Use `tracing`, not `println!`, in library crates. Avoid panics in service
  code and use `chv-errors` structured errors.
- Keep Svelte components under the repository size limit and use
  `mutateWithRefresh()` for UI mutations.
- PRs use `Refs #<issue>` (never closing keywords), include exact evidence,
  scope/non-claims, and high-risk disclosure where applicable.
- Commits must be signed. Before opening a PR, run an independent read-only
  review loop, fix all findings, and re-review until `NO FINDINGS`. Run targeted
  checks and the repository gates that apply before declaring the branch
  complete.
- Truthfulness: do not claim qualification or capability beyond what tests or
  live evidence actually prove. If an acceptance criterion is not met, state it
  explicitly and keep the issue open rather than overclaiming.

## L1 — `#1024` deliberate serde-saphyr 3.x migration (deferred, not merged in this wave)

Issue `#1024` acceptance explicitly says "Land as its own PR after `v0.4.0`".
Current release status has stable `v0.4.0` untagged and the Stage C window open,
and prior phase plans classify this dependency migration as post-stable. Do not
open or merge an implementation PR for `#1024` in this wave. It remains queued
as a separate post-stable contract/lockfile lane; if a maintainer records an
explicit exception superseding the gate, use the bounded scope recorded in
issue `#1024` and the Phase 5 plan P5-P2
(`docs/plans/2026-12-20-phase-5-evidence-legacy-parity-and-cluster-execution-plan.md`):
three workspace consumers, parser options/tests, YAML contract, fixture audit,
Dependabot ignore removal, coordinated `Cargo.lock` ownership.

## L2 — `#1259` release-build OnDemand restore evidence

### Decision
Complete the unproven acceptance item for the already-merged restore options:
release-build evidence that `OnDemand` restores a large-memory VM measurably
faster than `Copy`, without changing product behavior.

### Required scope
1. Reuse the existing preserved 4 GiB qualification artifacts under
   `/tmp/opencode/qual-1259` and pinned Cloud Hypervisor v53.0.
2. Run fresh `Copy` and `OnDemand` restore legs using a release build and
   define the compared metric precisely: **fresh restore-to-`Running` total**
   (restore-to-`Paused` + resume) and **time to first observed vCPU execution**,
   in addition to reporting restore-to-`Paused`, resume-to-`Running`, CPU-tick
   advancement, and durable pin/staging lifecycle/cleanup separately. Do not
   describe a `1 ms` resume call alone as the speedup.
3. Update `docs/evidence/snapshot-restore-options-1259.md` with exact build
   profile, commands, artifact hashes, observed numbers, and explicit
   non-claims.
4. Tie closeout to the defined metrics: close `#1259` only if repeated
   release-build runs show `OnDemand` has a measurably lower fresh
   restore-to-`Running` total than `Copy`, while explicitly reporting the
   time-to-first-observed-vCPU-execution result and not claiming a speedup if
   it is worse or unchanged. If the defined metrics do not show improvement,
   truthfully report the result and keep the issue open; do not weaken the
   acceptance criterion.

### Tests / evidence
- Live release-build qualification using real KVM and real Cloud Hypervisor
  v53.0; temporary ignored harness must be removed before commit.
- Docs check and `git diff --check`.

### Risks / non-claims
- No product code change, no full BFF/CP stack, no shared/remote storage,
  cross-host restore, migration, or NIC claim unless actually exercised.
- Lazy-fault/first-access guest performance and steady-state throughput or
  latency are not claimed unless explicitly measured; state that the evidence
  measures restore/resume setup and first vCPU execution only.

## L3 — `#1253` ADR-022 direct_kernel implementation

### Decision
Implement ADR-022 / `chv-vm-boot-contract-v1` as designed, without redesigning
the boot model: explicit `firmware` and `direct_kernel` modes, digest-pinned
boot artifact sets, runtime-only resolved paths, and no silent firmware
fallback. Keep ADR-022 and the contract at `Proposed` status during this wave;
record support state as `CODE-SUPPORTED, UNQUALIFIED` only after implementation
and do not claim `QUALIFIED — KVM-VERIFIED` or flip the ADR to accepted/qualified
unless the full ADR-022 qualification gates pass. Firmware remains the default
while the ADR is Proposed.

### Required scope
1. **Durable contract and compatibility**
   - Tagged boot mode with `firmware` and `direct_kernel`; canonical artifact
     refs/set shape (`sha256:<64 lowercase hex>`), kernel + optional initramfs
     from the same set, source image/kernel release/architecture metadata.
   - Validate `cmdline` (non-empty after trimming, bounded length, no control
     characters) and reject malformed/inconsistent boot definitions.
   - Preserve legacy `BootSpec`/journal readability through compatibility
     readers; new writes use the explicit model; do not rewrite frozen
     journal history.
   - Additive proto/API fields; if schema change is strictly necessary, add
     only additive migrations in next free CP `0112` / Core `0020` slots and
     pin them; otherwise avoid migrations.

2. **Artifact resolution and runtime payload**
   - Resolve durable artifact identities to confined node-local paths before
     Cloud Hypervisor mutation; reject symlink/path traversal, verify digests,
     use atomic materialization, and never fall back to firmware on failure.
   - Emit `payload.kernel`, optional `payload.initramfs`, and `payload.cmdline`
     for direct-kernel boots; keep firmware payload behavior byte-identical for
     existing definitions.
   - Include boot mode/artifact identities/cmdline in persisted VM config,
     restore/migration normalization/comparison, and typed refusal paths for
     missing/digest-mismatched artifacts on target nodes.

3. **Authority, API, and CLI**
   - Carry boot mode and direct-kernel fields through Core/CP authority and BFF
     validation/authorization/audit without adding a raw VmConfig passthrough.
   - Add create surface/CLI: `chvctl vm create ... --boot-mode
     firmware|direct-kernel` plus validated cmdline and selection by **durable
     image/boot-artifact-set identity only**. Do not expose kernel/initramfs/
     firmware host paths or an operator path-injection escape hatch in normal
     CLI/API arguments.
   - UI exposure is optional under advanced settings; do not force a UI change
     if it blocks the bounded lane.

4. **Observability, tests, and qualification**
   - Record bounded-cardinality `boot_mode` metadata/label (never digest, VM ID,
     image ID, or path labels) and separate lifecycle timings: create acceptance
     to VMM-created, start request to first console output, boot start to Linux
     kernel banner, and kernel banner to userspace-ready marker where measured.
   - Exact payload JSON tests for firmware, kernel-only legacy compatibility,
     kernel+initramfs, and validation refusals.
   - Digest mismatch/missing artifact typed refusal before VMM mutation;
     migration/restore mismatch refusal; no firmware fallback.
   - Real KVM qualification with an unpatched Ubuntu cloud image, its own
     kernel + initramfs, and `root=` cmdline on pinned CH v53.0: cloud-init
     networking/user-data apply, create, start, reboot, graceful stop, restart,
     delete, agent restart/re-adoption or respawn, recovery from persisted VM
     state, guest-execution/kernel-banner liveness proof, firmware-boot
     lifecycle compatibility proof, boot-stage latency measurements for both
     boot modes on the same host/image family, and failure cases. Record
     evidence under `docs/evidence/`.
   - If image-import registration of kernel/initramfs sets is too large for
     this bounded lane, record an explicit follow-up issue/plan and state the
     non-claim; do not silently omit the operator path.

### Tests / evidence
- `cargo test -p chv-agent-runtime-ch payload`
- `cargo test -p chv-agent-core`
- targeted Core/CP/BFF/chvctl tests
- workspace clippy/nextest/doctests/fmt/UI build as applicable
- nested-KVM qualification evidence with explicit host/VMM/image/artifact
  digests and non-claims

### Risks / non-claims
- High-risk disclosure for boot artifact trust, digest verification, and
  migration/restore boot identity.
- Firmware boot remains the default and must stay unchanged; direct-kernel
  boot remains explicit opt-in and `CODE-SUPPORTED, UNQUALIFIED` until its own
  full ADR-022 qualification passes.
- v1 direct-kernel is Linux-only (no Windows); it does not provide Secure Boot
  or artifact signatures, does not automatically track in-VM kernel package
  updates, does not authorize arbitrary host paths or an operator escape hatch,
  and makes no boot-time SLO or default-mode-change claim.
- This is the largest lane; if implementation evidence requires splitting,
  split at clean contract boundaries rather than weakening validation or
  claiming partial qualification.

## Review, PR, and merge workflow

For every active lane (L2/L3; deferred L1 `#1024` is exempt and must not be
opened or merged in this wave):
1. Implement on its own worktree/branch from current `origin/main`.
2. Run targeted tests and checks; fix failures.
3. Run an independent read-only review subagent against the branch diff; fix
   every finding and re-review until `NO FINDINGS`.
4. Run the applicable full repository gates.
5. Rebase onto current `origin/main` if needed, rerun affected checks, and open
   a PR with exact scope/non-claims/evidence, `Refs #<issue>`, and high-risk
   disclosure where required.
6. If the PR is green and mergeable, merge it; otherwise report the exact
   blocker. After each merge, rebase remaining branches onto updated `main`
   before their own merge.

No lane may claim qualification or capability beyond what its tests/evidence or
live run actually proves.

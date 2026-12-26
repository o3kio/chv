# Wave 3 fast-spicy execution plan (2026-12-26)

**Status:** bounded execution plan recorded before implementation.
**Baseline:** `origin/main@a6a260a2` (`Merge pull request #1277 from o3kio/feat/1259-restore-options`).
Current migration heads: Core `0019`, CP `0111`.

This wave implements the next set of fast/easy/high-value lanes selected from the
open-issue analysis:

| Lane | Issue | Branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1 | `#1024` | `chore/1024-serde-saphyr-3` / `/tmp/opencode/chv-1024` | Deliberate `serde-saphyr` 3.x YAML contract migration and Dependabot ignore removal | None |
| L2 | `#1259` | `docs/1259-ondemand-release-evidence` / `/tmp/opencode/chv-1259-evidence` | Release-build `OnDemand` vs `Copy` restore qualification evidence and issue closeout | None |
| L3 | `#1253` | `feat/1253-direct-kernel` / `/tmp/opencode/chv-1253` | ADR-022 `direct_kernel` boot mode end to end: durable contract, artifact set resolution, runtime payload, authority/API/CLI, restore/migration checks, tests and qualification evidence | Only if proven unavoidable: next free CP `0112`, Core `0020` |

Issue `#1258`/`#1252` remain open only for guest `fio`/`iperf3` performance
evidence; those tools are still unavailable in the qualification guest, so they
are intentionally not part of this wave. `#974` remains decision-gated and
migration-scoped; it is not part of this wave.

## Shared rules

- Every branch starts from current `origin/main` (`a6a260a2` or newer rebase);
  no stacking.
- One owner per shared file. Only L1 edits `Cargo.lock`. No lane edits
  `CHANGELOG.md`, `ui/package-lock.json`, historical migration files, or pinned
  historical migration hashes.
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

## L1 — `#1024` deliberate serde-saphyr 3.x migration

### Decision
Migrate the workspace to `serde-saphyr` 3.x deliberately, preserving the
documented YAML contract except where 3.x changes are explicitly decided and
documented. Recommended numeric contract: reject integers above `u64::MAX`
with a clear single-line parse error (rather than reintroducing float
resolution via a pre-pass); update the contract and pinned tests accordingly.

### Required scope
1. Upgrade `serde-saphyr` to 3.x in the three workspace consumers
   (`chv-architecture-validate`, `chv-agent-runtime-ch`, `chvctl`) and refresh
   `granit-parser`/`Cargo.lock` transitively.
2. Adapt `crates/chv-architecture-validate/src/parse.rs` option set for 3.x
   renamed/inverted options while preserving strict booleans, literal merge
   keys, non-finite pass-through, single-line errors, alias/node budget, and
   duplicate-key rejection.
3. Audit fixtures, examples, UI-generated YAML, cloud-init metadata, and CLI
   YAML for quoted numerics, local tags vs built-in tags, and unit struct/null
   behavior; add regression tests for each kept behavior.
4. Update `docs/specs/architecture-designer/contracts/yaml-contract.md` and the
   pinned numeric resolution test.
5. Verify architecture-designer save/load round-trip, schema validation, BFF
   parse-error rendering, and `chvctl` YAML output/parse behavior.
6. Remove the Dependabot 3.x ignore rule in `.github/dependabot.yml`.

### Tests / evidence
- `cargo test -p chv-architecture-validate`
- `cargo test -p chvctl`
- `cargo test -p chv-agent-runtime-ch` (cloud-init/metadata tests)
- BFF/UI architecture-designer parse-error coverage
- workspace clippy, nextest, doctests, fmt, docs checks

### Risks / non-claims
- No production or qualification claim; dependency/contract lane only.
- Rollback: revert lockfile, parser options, contract doc, and tests together.

## L2 — `#1259` release-build OnDemand restore evidence

### Decision
Complete the unproven acceptance item for the already-merged restore options:
release-build evidence that `OnDemand` restores a large-memory VM measurably
faster than `Copy`, without changing product behavior.

### Required scope
1. Reuse the existing preserved 4 GiB qualification artifacts under
   `/tmp/opencode/qual-1259` and pinned Cloud Hypervisor v53.0.
2. Run fresh `Copy` and `OnDemand` restore legs using a release build,
   measuring restore-to-`Paused`, resume-to-`Running`, CPU-tick advancement,
   and durable pin/staging lifecycle/cleanup.
3. Update `docs/evidence/snapshot-restore-options-1259.md` with exact build
   profile, commands, artifact hashes, observed numbers, and explicit
   non-claims.
4. If the release-build evidence proves measurable faster resume, record it
   and close `#1259` after review/merge. If it does not, truthfully report the
   result and keep the issue open; do not weaken the acceptance criterion.

### Tests / evidence
- Live release-build qualification using real KVM and real Cloud Hypervisor
  v53.0; temporary ignored harness must be removed before commit.
- Docs check and `git diff --check`.

### Risks / non-claims
- No product code change, no full BFF/CP stack, no shared/remote storage,
  cross-host restore, migration, or NIC claim unless actually exercised.

## L3 — `#1253` ADR-022 direct_kernel implementation

### Decision
Implement ADR-022 / `chv-vm-boot-contract-v1` as designed, without redesigning
the boot model: explicit `firmware` and `direct_kernel` modes, digest-pinned
boot artifact sets, runtime-only resolved paths, and no silent firmware
fallback. Confirm the ADR/contract are authoritative for this implementation
(update proposed status to accepted as part of the contract alignment where
appropriate).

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
     firmware|direct-kernel` plus validated cmdline/artifact selection.
   - UI exposure is optional under advanced settings; do not force a UI change
     if it blocks the bounded lane.

4. **Tests and qualification**
   - Exact payload JSON tests for firmware, kernel-only legacy compatibility,
     kernel+initramfs, and validation refusals.
   - Digest mismatch/missing artifact typed refusal before VMM mutation;
     migration/restore mismatch refusal; no firmware fallback.
   - Real KVM qualification with an unpatched Ubuntu cloud image, its own
     kernel + initramfs, and `root=` cmdline on pinned CH v53.0: create, start,
     reboot, graceful stop, restart, delete, agent restart/re-adoption or
     respawn, and failure cases. Record evidence under `docs/evidence/`.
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
  boot remains explicit opt-in until its own qualification passes.
- This is the largest lane; if implementation evidence requires splitting,
  split at clean contract boundaries rather than weakening validation or
  claiming partial qualification.

## Review, PR, and merge workflow

For every lane:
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

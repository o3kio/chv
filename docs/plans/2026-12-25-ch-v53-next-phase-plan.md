# CH v53 next phase plan: explicit migration tuning and stable disk serials

**Status:** bounded execution plan (2026-12-25), recorded before implementation.
**Scope:** issue `#1247` (explicit Cloud Hypervisor v53 migration tuning) and
issue `#1251` (stable virtio-blk disk serial). Part of epic `#1244`.

**Implementation baseline:** `origin/main` at
`ca2431a862c6b988a6df44cb5aa25e83274f5b27` (`Merge pull request #1263 ...`)
when implementation branches were opened. Current `origin/main` is
`a403e71480aece18651710801cd936e9d6455596` after `#1264`/`#1265` merged; both
implementation branches must be rebased onto current `origin/main` before
opening PRs.
Worktree/branch for this plan:
`/tmp/opencode/chv-next-plan` on
`docs/2026-12-25-ch-v53-next-phase-plan`.

**In-flight coordination:** local unmerged P7-6 branches allocate CP migration
`0109`; Core migration `0019` remains the next slot only if P7-6 actually
allocates it. This phase adds **no migration and no schema change**. Do not
create or edit Core/CP migration files in either lane. (The previously open
`#1264`/`#1265` were open when implementation began, are unrelated to
migration tuning or disk serial identity, and have since merged; rebase lanes
onto current `origin/main` before opening PRs.)

This document is a plan only. It changes no product code, proto, migration,
release asset, qualification claim, or runtime state.

## 1. Batch summary

| Lane | Issue | Scope | Branch | Worktree | PR base |
|---|---|---|---|---|---|
| L1 | `#1247` | Explicit v53 `downtime_ms`, `timeout_s`, `timeout_strategy`, `connections` through adapter/runtime/proto/CP (all four) and optional BFF/CLI advanced `downtime_ms`/`timeout_s`; CHV-owned defaults and observed source-resumed timeout semantics | `feat/1247-migration-tuning` | `/tmp/opencode/chv-1247` | `main` (no stacking) |
| L2 | `#1251` | Deterministic ≤20-byte virtio-blk serial derived from durable CHV volume id, in create and live add-disk payloads, restore/migration comparison, and VM disk UI | `feat/1251-disk-serial` | `/tmp/opencode/chv-1251` | `main` (no stacking) |

Both lanes can run in parallel. They are independent capabilities, but both
touch a small set of shared Rust/proto seams (`chv-hypervisor-api`, runtime
`process.rs`, BFF `handlers/vms.rs`, and possibly `webui-bff.proto`). Each lane
owns only its own hunks; the coordinator resolves any post-review rebase or
generated-code conflict by rebasing and **regenerating** (never hand-editing
`gen/rust/`), then re-running review/tests on the final branch.

## 2. Shared execution rules

- **Fresh branches, no stacking.** Both implementation branches start from
  `origin/main@ca2431a8` and open against `main`. Do not base one lane on the
  other or on any local P7-6 branch.
- **No schema/proto migration.** No edits under `cmd/**/migrations/` or
  `crates/cellhv-core-store/migrations/`; no existing migration changes.
- **One owner per file hunk.** Each lane edits only its owned files in §3-§4.
  If a lane needs a broader change, stop and report instead of widening scope.
- **No shared `CHANGELOG.md`/lockfile edits.** Neither lane edits
  `CHANGELOG.md`, `Cargo.lock`, or `ui/package-lock.json`. A consolidated
  changelog/doc follow-up can be prepared after the implementation PRs land.
- **Authority and truthfulness.** BFF/CP remain the authority for validation,
  authorization, and audit. Existing single-writer/fail-closed authority rules
  stay intact; do not add a legacy fallback or bypass Core-managed routing.
- **High-risk disclosure.** `#1247` affects migration policy/source availability
  and `#1251` affects guest disk identity (data safety). Both PR bodies must use
  the `CONTRIBUTING.md` high-risk disclosure format with linked tests/evidence
  and explicit rollback/non-claims.
- **Review gate.** Before opening each PR, run an independent read-only review
  of the diff against its base, fix every finding, and re-review until no
  findings remain.
- **PR hygiene.** Use `Refs #N` only; never closing keywords. State exactly what
  is proven and what remains open/unqualified.

## 3. Lane L1 — `#1247` explicit v53 migration tuning

**Goal:** every `vm.send-migration` request carries all four CH v53 tuning
fields with explicit CHV-owned values, validated before any HTTP call, and
carried from the control-plane request through proto/persistence to the runtime;
a CH worker timeout under `Cancel` is classified as source-still-running only
after observed `MigrationSourceResumed` proof (bare HTTP/completion timeout
stays ambiguous/fail-closed).

### 3.1 Required implementation shape

1. **Single source of truth for constants/validation/options.** Define CHV
   migration send options/defaults (reusing an existing shared crate such as
   `chv-hypervisor-api` or `chv-common` so CP/runtime/BFF/CLI cannot drift):
   - `downtime_ms`: default `300` (explicit CH v53 default, CHV-owned constant),
     valid `>= 1`;
   - `timeout_s`: default `3600` (explicit CH v53 default, CHV-owned constant),
     valid `>= 1`;
   - `timeout_strategy`: CHV default `Cancel`, explicit allowed values
     `Cancel`/`Ignore`; document that `Cancel` keeps the source authoritative on
     timeout;
   - `connections`: default `1` (unqualified otherwise), valid `1..=128`;
     refuse `> 1` for `unix:` URLs before any HTTP call.
   Keep the defaults documented in
   `docs/specs/contracts/chv-live-migration-v1.md` as CHV-owned policy, not
   implicit upstream defaults.
2. **Hypervisor adapter/runtime.**
   - Extend the send-migration adapter contract with typed options and make the
     runtime always serialize all four keys alongside `destination_url` (exact
     JSON tested, including defaults and overrides).
   - Validate ranges/strategy/`unix:` restriction before connecting/sending.
   - Keep the adapter HTTP send timeout bounded and **distinct** from the
     CH worker-side `timeout_s` (Cloud Hypervisor's `vm.send-migration` returns
     after spawning the migration worker; `timeout_s` cancels during precopy
     and the worker resumes the source). A timed-out HTTP send or completion
     wait is ambiguous and must not be classified as a definite
     source-still-running outcome by itself.
   - Derive the completion wait deadline from `timeout_s` plus bounded grace
     (or cap `timeout_s`) and document alignment with the control plane's
     existing `MigrationConfig.total_timeout_seconds`/phase timeouts.
   - Classify source-still-running only from observed proof through the
     existing VMM lifecycle/`vm.counters` probe (`MigrationSourceResumed`): a
     CH worker timeout under `Cancel` that is followed by observed
     source-resumed proof yields the typed migration failure; an unproven
     timeout remains ambiguous/fail-closed. Preserve existing safe
     source-resume/cutover proofs for success, explicit failures, and ambiguous
     outcomes.
3. **Proto/CP/Core carry-through.**
   - Add additive proto fields (e.g. an optional migration-tuning message or
     validated scalar fields) to the migration request; old peers/legacy
     requests default to the CHV-owned values and stay wire-compatible.
   - Persist/carry the resolved options in the durable migration
     request/correlation/operation payload used for retries/replay so a replay
     uses frozen values rather than silently changing policy. Do not add a DB
     migration; if the current durable carrier cannot preserve options cleanly,
     stop and report a design blocker rather than weakening replay safety.
   - Validate at CP admission before journaling; propagate through both the
     legacy E09 path and the Core-managed P7-5 migration route where that route
     accepts migration options. Unknown/out-of-range values fail closed.
4. **BFF/CLI.**
   - Expose optional advanced `downtime_ms` and `timeout_s` fields (plus
     validation/error mapping) on the existing migrate mutation path in the BFF
     and `chvctl vm migrate`; defaults/omission preserve current API behavior.
   - UI exposure is optional and intentionally out of this bounded lane; do not
     add web UI controls unless required by a failing contract test.
5. **Contract documentation.** Update
   `docs/specs/contracts/chv-live-migration-v1.md` with the four CHV defaults,
   validation ranges, `unix:` restriction, timeout/cancel semantics, and
   failure typing. Update `docs/specs/ops/cloud-hypervisor-reference.md` only if
   needed for pin-capability accuracy.

### 3.2 Expected owned files

- `crates/chv-hypervisor-api/src/lib.rs` (adapter options call contract)
- `crates/chv-common/src/**` or a small shared helper if chosen for
  constants/validation (coordinate with L2 if `chv-hypervisor-api` shared structs
  are edited)
- `crates/chv-agent-runtime-ch/src/process.rs` (send-migration body/timeout)
- `crates/chv-agent-runtime-ch/src/core_runtime.rs` (Core migration request
  parsing/phase outcome)
- `crates/chv-agent-core/src/agent_server.rs` (request adaptation where needed)
- `proto/controlplane/control-plane-node.proto` (additive migration tuning)
- `crates/chv-controlplane-service/src/migration.rs`,
  `crates/chv-controlplane-service/src/lifecycle.rs`,
  `crates/chv-controlplane-service/src/orchestrator.rs` (as required for
  validation/persistence/dispatch)
- `proto/webui/webui-bff.proto`, `ui/src/lib/bff/types.ts` and BFF/CLI files
  only for the optional advanced fields and contract types:
  `crates/chv-webui-bff/src/handlers/vms.rs`,
  `cmd/chvctl/src/commands/vm.rs`
- `docs/specs/contracts/chv-live-migration-v1.md`
- Focused tests alongside the above files.

### 3.3 Required tests / acceptance evidence

- Exact JSON body assertions for default and overridden `downtime_ms`,
  `timeout_s`, `timeout_strategy`, `connections`; all four always present.
- Out-of-range/invalid strategy and `connections > 1` with `unix:` refused
  before any HTTP request.
- CH worker timeout under `Cancel` followed by observed source-resumed proof
  (injected/mock CH VMM lifecycle/`vm.counters`) leaves source VM Running and
  yields operation failure with typed reason, not `OutcomeUnknown`; a bare
  HTTP/completion timeout without proof remains ambiguous/fail-closed.
- Proto encode/decode/additive-default tests and CP admission validation tests.
- Replay/retry preserves options; legacy request shapes default to CHV values.
- BFF/CLI validation/default tests; contract doc updated.
- Targeted validation:
  `cargo test -p chv-agent-runtime-ch migration`,
  `cargo test -p chv-controlplane-service migration`,
  `cargo test -p chv-webui-bff`,
  `cargo test -p chvctl` (or the package's actual test target),
  `cargo clippy -p chv-agent-runtime-ch --all-targets -- -D warnings` and
  broader workspace gates before PR.

### 3.4 Risks / non-claims / rollback

- Risk: changing timeout defaults or misclassifying a timeout could strand a
  migration or resume a source incorrectly. Mitigation: explicit CHV-owned
  defaults matching v53, fail-closed replay values, exact-body and cancel-timeout
  tests, disclosure in the PR.
- Non-claims: no post-copy, no TLS migration (`#1246`), no new UI control, no
  qualification claim beyond the tests/evidence recorded in the PR.
- Rollback: revert the lane; older requests keep the previous implicit defaults
  on the wire once reverted.

## 4. Lane L2 — `#1251` stable virtio-blk disk serials

**Goal:** every CHV data disk gets a deterministic, stable, ≤20 ASCII-byte
`serial` derived from its durable CHV volume id, emitted in both create-time
and live `vm.add-disk` payloads, preserved in persisted config, compared in
restore/migration checks, and shown read-only with the guest `by-id` hint in the
VM hardware/disks UI.

### 4.1 Required implementation shape

1. **Shared serial derivation helper.** Add one documented deterministic
   function (shared by runtime and BFF, not duplicated) mapping a safe CHV
   volume id to a ≤20-byte ASCII serial. Choose a collision-resistant,
   documented scheme (for example a fixed CHV prefix plus a bounded encoding/hash
   of the volume id; preserve 1:1 practical mapping and assert ASCII/length).
   Reject/refuse unsafe or empty volume ids rather than silently truncating
   ambiguously. Document the scheme and `/dev/disk/by-id/virtio-<serial>`
   mapping in the disk/migration docs and UI help text.
2. **Create payload and persisted config.**
   - Extend `VmDiskConfig`/disk payload construction so each data disk emits
     `serial` from the durable volume id (`DiskSpec.volume_id` in legacy;
     `StorageAttachmentRef.storage_ref`/durable volume id in Core-managed, not
     the ephemeral attachment handle).
   - Exclude the cloud-init seed ISO from the data-disk serial scheme (keep its
     existing shape, or give it a fixed documented non-colliding marker; do not
     derive it from a volume id).
   - Persist `serial` in `vm-config.json` so VMM respawn keeps the same guest
     identity. Do not claim stop/start, respawn, or cold boot backfills
     pre-serial persisted configs: `respawn_vmm` replays `vm-config.json`
     verbatim. Document that pre-serial configs require VM recreation/rebuild
     through the create path or explicit config regeneration with derived
     serials before serial-aware attach/migration; serial-aware operations
     fail closed on pre-serial configs.
3. **Live add-disk / online attach.**
   - Add serial support to `AddDiskParams` and `add_disk_body`; pass the durable
     volume id through legacy `AddDisk` (additive field or existing contract
     fallback `disk_id` when it is the volume id, documented/tested) and
     Core-managed online attach (`storage_ref`/volume id). Ensure `vm.add-disk`
     emits the same serial as create-time for the same volume.
   - Ensure hot-added disk persistence (`persist_hot_added_disk`) includes the
     serial so VMM respawn/restore preserves identity.
4. **Restore/migration config comparison.**
   - `restore_marker.rs` already normalizes and strictly compares disk `serial`
     with the 20-byte limit, including 20/21-byte tests. Strengthen it rather
     than re-adding that surface: reject empty/non-ASCII/control-byte serials,
     ensure mismatch handling is typed/fail-closed, and add legacy-absent
     compatibility tests where appropriate.
   - Check migration target config/definition carries the same serial as source
     for the same volume; fail closed on mismatch, and ensure a pre-serial
     source config is refused with truthful recreation/config-regeneration
     remediation rather than a false cold-boot claim.
5. **BFF/UI.**
   - Include the derived serial in the VM detail attached-volume payload
     (derive server-side from the authoritative volume id; do not trust browser
     input) and update `proto/webui/webui-bff.proto`/BFF types if needed.
   - Show serial and `/dev/disk/by-id/virtio-<serial>` hint on VM
     hardware/disks surfaces (`VmDisksSection`/`VmSummaryAttachments` as
     appropriate), read-only, keeping Svelte components under the size limit
     and using existing UI test patterns. No new mutation.

### 4.2 Expected owned files

- `crates/chv-hypervisor-api/src/lib.rs` and `boot_image.rs` (shared serial
  helper + `VmDiskConfig`/`AddDiskParams` serial fields and compile-required
  construction/tests)
- `crates/chv-agent-runtime-ch/src/process.rs` (create payload, add-disk body,
  persistence, live replay/observation, payload tests)
- `crates/chv-agent-runtime-ch/src/core_runtime.rs` (Core create/online attach
  disk construction and migration destination config)
- `crates/chv-agent-core/src/agent_server.rs` and
  `crates/chv-agent-core/src/reconcile.rs` (legacy/Core-managed disk
  construction, reconcile path, AddDisk request serial/volume id plumbing)
- `crates/chv-agent-runtime-ch/src/restore_marker.rs` (disk serial strengthen
  normalize/compare tests)
- `crates/chv-errors/src/lib.rs` and `crates/cellhv-core-executor/src/lib.rs`
  only if a typed live serial-mismatch refusal needs new error code/mapping
- Compile-required fixture updates if shared struct literals change (for
  example `cmd/chv-agent/src/monitoring.rs`,
  `cmd/chv-monitor-agent/tests/g3_real_vm.rs`,
  `g4_real_vm.rs`, `g4b_alerting.rs`, `g5_real_vm.rs`, other in-tree
  fixture literals)
- `proto/controlplane/control-plane-node.proto` only if an additive volume id
  carrier is required for live AddDisk (coordinate with L1 proto hunks)
- `crates/chv-webui-bff/src/handlers/vms.rs` (attach serial to attached-volume
  projection), `proto/webui/webui-bff.proto`/`ui/src/lib/bff/types.ts` if needed
- `ui/src/lib/components/vms/VmDisksSection.svelte`,
  `ui/src/lib/components/vms/VmSummaryAttachments.svelte`, related
  `ui/src/lib/webui/vm-disks.ts`/tests (extract helpers if needed)
- Focused tests alongside the above files; relevant spec/UI docs if the disk
  mapping is documented there.

### 4.3 Required tests / acceptance evidence

- Serial helper tests: deterministic, ASCII, `<=20` bytes, distinct for
  representative distinct volume ids, rejects/refuses unsafe/empty ids.
- Create payload tests assert `serial` for data disks, seed disk unchanged/
  fixed, and exact JSON shape; add-disk body and persisted hot-add config tests
  assert the same serial.
- Restore-marker tests for matching, mismatch refusal, oversized/control-byte
  refusal, and legacy-absent compatibility.
- Runtime/agent tests that create and online-attach paths use the durable
  volume id (not ephemeral attachment id) and survive respawn/restore config
  comparison.
- BFF attached-volume payload test and UI component/helper tests showing serial
  and by-id hint, read-only, no direct refresh calls.
- Guest qualification attempt on local `/dev/kvm` + pinned CH v53.0: if a guest
  with ≥2 data volumes can be booted/inspected, capture `/dev/disk/by-id` /
  `virtio-*` evidence in the PR. If the environment cannot provide the guest
  proof, clearly state that qualification remains open and keep `#1251` open.
- Targeted validation:
  `cargo test -p chv-agent-runtime-ch disk`,
  `cargo test -p chv-agent-runtime-ch restore_marker`,
  `cargo test -p chv-agent-core` (targeted),
  `cargo test -p chv-webui-bff`,
  `cargo clippy -p chv-agent-runtime-ch --all-targets -- -D warnings`,
  `cd ui && npm run check && npm run build`,
  plus workspace gates before PR.

### 4.4 Risks / non-claims / rollback

- Risk: unstable or colliding identity can make a guest mount the wrong volume.
  Mitigation: durable volume-id derivation, collision-resistant documented
  encoding, exact payload/restore tests, no attachment-id instability, and
  explicit upgrade/cold-boot documentation.
- Non-claims: no claim that pre-existing guests/configs gain by-id links
  without recreation/rebuild or explicit config regeneration; no
  filesystem/guest-side udev configuration; no new disk detach/attach API;
  guest proof only as recorded in PR evidence.
- Rollback: revert the lane; `vm-config.json` containing serial is additive and
  older code either ignores/retains it, with restore compatibility tested; no
  schema migration is involved.

## 5. Deferred issues and reasons

- **`#1249` NMI injection:** deferred to the next phase. The existing
  `PowerButtonVm` pattern fails closed in Core-managed mode, and NMI has no Core
  operation model; deciding whether diagnostics are legacy-only or modeled in
  Core (and wiring guest kdump qualification) should be explicit rather than
  smuggling a new side effect behind Core authority.
- **`#1250` SMBIOS identity:** deferred. Persisting an assigned UUID/identity
  across create/restore/migration likely needs durable CP/Core desired-state
  storage while local unmerged P7-6 branches allocate CP `0109` (Core `0019`
  remains next only if P7-6 actually allocates it); coordinate the migration
  slot and boot-model design first.
- **`#1253` direct_kernel:** deferred. It is a cross-cutting artifact-set,
  image-import, cmdline validation, restore/migration digest, and BFF/CLI design
  slice; needs its own bounded plan.
- **`#1252` multiqueue/MTU and `#1259` restore OnDemand:** deferred until lab /
  benchmark qualification evidence and the snapshot-delete guard design are
  available.
- **`#1246` TLS migration:** design/ADR-first and high-risk; requires a merged
  spec addendum before code.

## 6. Validation and delivery ladder

For each lane, in order:

1. Implement in its subagent worktree from `origin/main@ca2431a8`.
2. Run the lane's targeted tests/clippy/fmt and fix failures.
3. Independent read-only review subagent against `origin/main` (correctness,
   authority/truthfulness, replay/timeout safety, serial stability, test
   quality, scope/non-claims); fix findings and re-review until `NO FINDINGS`.
4. Coordinator rebases/regenerates if needed, re-runs targeted checks and review
   if anything changed.
5. Run required broader gates (`cargo nextest run --workspace --no-fail-fast`,
   `cargo test --workspace --doc`, workspace clippy/build, UI check/test/build
   when UI touched, docs checks) once targeted checks pass, recording exact
   results in the PR body.
6. Push branches and open PRs only after reviews/fixes complete, using
   `Refs #1247` / `Refs #1251`, high-risk disclosures, evidence links, and
   explicit non-claims/remaining scope.

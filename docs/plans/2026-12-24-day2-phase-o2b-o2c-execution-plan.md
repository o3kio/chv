# Day-2 ADR-053 O2b/O2c execution plan (online disk attach and live NIC attach)

**Status:** execution plan (2026-12-24), recorded before implementation.

**Baseline:** `origin/main` at `171400b1` (PR #1231 merged, ADR-053 O2a
online volume resize behind the default-false internal gate).

**Predecessor plan:**
[`2026-12-23-day2-phase-c-and-o2a-online-volume-resize-plan.md`](2026-12-23-day2-phase-c-and-o2a-online-volume-resize-plan.md).
C1b and O2a are merged. This plan records the next bounded execution batch for
the remaining ADR-053 O2 implementation work; it does not replace the
authoritative ADR or retirement matrix.

## 1. Scope, invariants and non-claims

This batch implements the two remaining ADR-053 Phase O2 operations behind
default-false, unadvertised capability gates:

- **O2b:** online disk attach (`online-volume-attach`) to a strictly Running
  VM, reusing the existing Core `AttachVolume` carrier and execution seam with
  explicit online intent and no stopped/next-boot fallback.
- **O2c:** live NIC attach (`online-nic-attach`) to a strictly Running VM,
  using an additive explicit online intent on the existing network-attachment
  operations and a distinct live path (never the stopped B1 seam or legacy
  `AddNet`/`add_net`).

| Track | Work package | Issue | Branch / worktree | Mode |
|---|---|---|---|---|
| T0 | Record the plan, O2a migration outcome and prior execution log | — | `docs/next-phase-day2-o2b-o2c-plan` / `/root/chv-next-plan3` | Docs-only |
| T1 | O2b online disk attach behind default-off gates | ADR-053 §3, #1050 row 9/16 context | `feat/day2-o2b-online-disk-attach` / `/root/chv-o2b` | Fresh worktree from `origin/main` |
| T2 | O2c live NIC attach behind default-off gates | ADR-053 §4, #1050 row 8 context, #1201 step 2 | `feat/day2-o2c-live-nic-attach` / `/root/chv-o2c` | Stacked on T1 branch because of shared Core/CP/runtime files; retarget to `main` after T1 merges |
| T3 | O3 bounded nested-KVM lab qualification | ADR-053 §7, #480 | deferred | After O2b/O2c merge; tokens stay unadvertised |
| T4 | O4 token enablement, UI/CLI, docs | ADR-053 §7 | deferred | Only after O3 evidence |
| T5 | B4 live compute implementation, P7-5/P7-6 re-home | #1204, #871, #1050 rows 5/6 | deferred | Separate track |
| T6 | rc.23 Stage C operations | release status | observation only | No release mutation |

Hard invariants for every WP:

- Do not commit to `main`. One branch/worktree per WP; T2 is explicitly stacked
  on T1 only because both modify the shared Core/CP/runtime online-gate files.
  Open T2 as a stacked PR with its base set to the T1 branch and disclose the
  stack; retarget T2 to `main` after T1 merges and re-run the required checks.
- Commit messages and PR bodies use `Refs #N` only. Never put a closing
  keyword before an issue reference; grep before every commit/push/PR.
- Preserve release invariants: do not modify `release/0.4`, tags, assets, or
  host rc.23 services/configs/data; do not tag stable `v0.4.0`; Stage C stays
  open and time-gated.
- Keep #1050 OPEN/NO-GO. No legacy authority deletion, no second authority
  path, and no capability overclaim beyond the implemented default-off scope.
- ADR-053 tokens (`online-volume-attach`, `online-nic-attach`) stay default
  `false` and **unadvertised**. No agent reports them, no compatibility matrix
  row claims them, and no UI/CLI online control or capability claim is added.
- New SQL migrations are additive, never edit a pinned migration, register Core
  migrations in `crates/cellhv-core-store/src/lib.rs`, and pin every new
  migration in `tests/fixtures/immutable-migrations.sha256`.
- Never hand-edit `gen/rust`. If `/proto` changes, regenerate via workspace
  `cargo build` and commit only the refreshed generated output as part of the
  normal build workflow.
- UI mutations must go through `mutateWithRefresh()`; page components must not
  call `refreshAll()` or `invalidatePattern()` directly. Keep Svelte
  components under the size guard. This batch adds no UI/CLI online controls.
- Online operations are local raw data / access-mode qualified only, growth or
  add only, strictly desired+observed `Running`; paused/stopped/unobserved/
  ambiguous, non-local, qcow2/unknown, NFS/copy/lease-conflict, missing/
  mismatched attachment, and unqualified nodes fail closed with no side effect.
  No stop/restart/pause/recreate, no legacy fallback, and no silent downgrade
  to stopped/next-boot staging.
- O2b/O2c are high risk: each PR must carry the high-risk disclosure and linked
  verification evidence required by `CONTRIBUTING.md`, and update retirement
  rows 8/9/16 only with truthful implementation scope and qualification
  non-claims.

### Migration slot reservation

Current `main` is at Core migration `0017_network_attachment_operations.sql`
and CP migration `0107_node_feature_capabilities.sql` (added by O2a; the
`node_feature_capabilities` table is capability-string generic and must be
reused for O2b/O2c reports).

| Branch | Core migration | CP migration |
|---|---|---|
| O2b ADR-053 | Expected none: carry additive online intent in the existing Core journal request/events storage. Reserve `0018_*` only if durable step/effect evidence truly requires it; never edit `0017`. **Actual: none — reuses existing Core journal/events/attachments storage; no `0018` allocated.** | Expected none: reuse `0107_node_feature_capabilities.sql`. Reserve `0108_*` only if a CP projection/durability path requires it; never edit `0107`. **Actual: none — reuses CP `0107_node_feature_capabilities.sql`; no `0108` allocated.** |
| O2c ADR-053 | Expected none: reuse existing journal/events storage. If O2b allocated `0018`, next is `0019`; otherwise `0018`. Never reuse or skip. **Actual: none — reuses Core `0017_network_attachment_operations.sql` and existing operation-scoped `events` storage; no `0018`/`0019` allocated.** | Expected none: reuse `0107`. If O2b allocated `0108`, next is `0109`; otherwise `0108`. Never reuse or skip. **Actual: none — reuses CP `0107_node_feature_capabilities.sql`; no `0108`/`0109` allocated.** |

If implementation evidence requires a migration beyond this table, stop and
update this plan before adding it. Update this table with the actual outcome
before opening each PR.

**O2b migration/proto outcome (actual):** no new Core or CP migration was
required. O2b reuses existing Core journal/events/attachments storage and CP
`0107_node_feature_capabilities.sql`; stord session replay identity uses local
SQLite auto-migration (no pinned migration). Proto changes are additive:
`AttachVolumeRequest.attachment_id = 4`/`online = 5` and stord
`OpenVolumeRequest.attachment_id = 7`; generated Rust is produced by the
workspace build.

**O2c migration/proto outcome (actual):** no new Core or CP migration was
required. O2c reuses Core `0017_network_attachment_operations.sql` and CP
`0107_node_feature_capabilities.sql`; durable step evidence uses the existing
operation-scoped Core `events` table. The only proto change is additive
`DetachVmNicRequest.preserve_tap = 6` in `proto/node/chv-nwd-api.proto` for
reused-tap rollback; generated Rust is produced by the workspace build.

## 2. Track 1: O2b online disk attach (ADR-053 §3)

**Worktree:** `/root/chv-o2b`, branch `feat/day2-o2b-online-disk-attach` from
`origin/main` `171400b1`.

**Goal:** on core-managed nodes, an operator with the default-off internal
gate enabled and exact durable `online-volume-attach` capability evidence can
attach a clean local raw `data` volume to a strictly Running VM without
stopping or restarting it; default admission refuses `FEATURE_UNAVAILABLE`
before journaling and no token is advertised.

**Scope:**

1. **Core carrier/model/validation:** extend the existing `AttachVolume`
   command/journal carrier additively with explicit online intent and any
   required attachment identity/classification fields, preserving
   pre-existing stopped/offline canonical requests and idempotency digests
   byte-for-byte when absent/default. Bind online intent into the canonical
   request/digest; validate strict desired+observed Running state, local raw
   `data`/no NFS/copy/lease conflict, clean detached volume ownership, safe
   exact `attachment_id` never derived from `volume_id`, VM lock subject, and
   reject malformed/partial online fields fail-closed. Journaled desired
   attachment and observed device/session truth remain distinct.
2. **CP/BFF admission:** add the default-false internal gate (matching O2a's
   pattern) and exact durable owning-node `online-volume-attach` capability
   report check via `ServiceVersions.feature_capabilities` /
   `node_feature_capabilities`. Refuse malformed/unknown/partial online
   ingress and absent gate/token/legacy/NULL/unknown/`core-native` authority
   with `FEATURE_UNAVAILABLE` or typed validation errors before journaling.
   Never fall back to stopped attach or legacy `AddDisk`/`add_disk`.
3. **Runtime/executor:** for online-intent attach, resolve durable authority
   and prove the VM still strictly Running under the VM lock; open/attach the
   stord session with the exact attachment identity, then call
   `adapter.add_disk` against the reachable `Running` VMM with that id and
   declared image type. Observe the device as added; acceptance alone without
   proof is ambiguous, not success. A VMM `NotFound`, unreachable probe, or
   non-running observed state under online intent is a typed failure and MUST
   NOT stage `vm-config.json` for next boot, stop/restart, or fall back.
   Proven `AttachDiskNotApplied` may unwind the new stord detach/close; any
   other/ambiguous outcome preserves the session and enters `InspectRequired`.
   Preserve the existing stopped/next-boot attach path only when stopped intent
   is explicit.
4. **Truthful outcomes and docs:** no guest filesystem automation claim; expose
   online intent only as default-off/unqualified. Update relevant operation,
   runtime, volume-backend, compatibility/mode matrices and retirement rows
   only with truthful non-claims. No UI/CLI online controls or token
   advertisement.

**Required tests:**

- existing stopped/offline `AttachVolume` requests canonicalize/replay
  identically; absent/default online fields preserve old behavior;
- online attach accepts only qualified local raw `data` + strictly Running VM
  with exact attachment identity and locks, and is idempotent on replay;
- CP/BFF ingress fails closed before journaling for malformed/unknown/partial
  online fields, gate/token absent, stale/missing/malformed capability report,
  legacy/NULL/unknown/`core-native` authority, and unqualified node/state;
- runtime proves VMM device apply only after `add_disk`; no stopped staging
  under online intent, no stop/restart/VMM recreate, no legacy fallback;
- proven-not-applied unwind vs ambiguous `InspectRequired` preservation;
- desired vs observed separation and no success claim from journal acceptance
  alone;
- active attachment/delete/snapshot gates remain fail-closed and unchanged.

## 3. Track 2: O2c live NIC attach (ADR-053 §4)

**Worktree:** `/root/chv-o2c`, branch `feat/day2-o2c-live-nic-attach` stacked
on the T1 branch (retarget PR to `main` after T1 merges).

**Goal:** on core-managed nodes, with the default-off internal gate and exact
durable `online-nic-attach` capability evidence, add a new NIC to a strictly
Running VM without stopping/restarting it; default admission refuses
`FEATURE_UNAVAILABLE` before journaling and no token is advertised.

**Scope:**

1. **Core carrier/model/validation:** use additive online intent on the
   existing network-attachment operation (`AttachNetworkRequest.online`
   exists from O1; add any required additive Core command/model fields per
   ADR-014 preserving stopped B1 canonical requests/fingerprints when
   absent/default). Journal explicit online classification so execution and
   replay can never switch to the stopped seam if VM state changes. Validate
   strict desired+observed Running, access-mode network, canonical safe
   attachment/network/VM ids, valid MAC/addressing, no missing/duplicate
   attachment, VM lock subject; fail closed malformed/partial online intent.
2. **CP/BFF admission:** default-false internal gate plus exact durable
   owning-node `online-nic-attach` capability report reuse of
   `node_feature_capabilities`. Refuse before journaling with
   `FEATURE_UNAVAILABLE` for gate/token/capability absence, legacy/NULL/
   unknown/`core-native` authority, invalid network/mode/addressing, paused/
   stopped/unobserved target, and duplicate/conflicting attachment. Never use
   legacy `AddNet`/`add_net` or the stopped-only `apply_stopped_network_mutation`
   seam when online intent is set.
3. **Runtime/nwd execution order:** under nwd per-network serialization and
   lock ordering, ensure topology/firewall and transactionally attach the port
   through `AttachVmNic` with canonical `<attachment_id>::<network_ref>`
   identity, tap/MAC/IP/DHCP reservation, and existing tap reuse/rollback
   rules; then call the owning VMM adapter `add_net` for the exact new NIC
   id/tap/MAC against the reachable Running VMM; observe the resulting device
   state. After device apply, atomically upsert the `net` entry into persisted
   `vm-config.json` (temp write, fsync, rename, directory sync, readback
   verify) so a later respawn preserves it.
4. **Failure/ambiguity:** proven pre-device failure rolls back the newly
   created nwd port (and only newly created tap state/DHCP reservation) with
   typed `NetworkAttachmentRollbackFailed` propagation; proven `add-net`
   not-applied rolls back the newly created port; ambiguous/lost-reply
   preserves the port and enters `InspectRequired`; failure after device apply
   (including config-write failure) preserves the live NIC/port and surfaces
   partial/inspect-required for idempotent config convergence, never removing
   a live NIC or restarting the VM. No duplicate add-net retry; no automatic
   stop/restart. Detach/replace remain stopped-only.
5. **Truthful outcomes and docs:** host port/device exposure is not guest
   online proof; guest kernel/network configuration remains operator-owned.
   Update relevant network/API/runtime/matrix docs and retirement row 8
   truthfully; no UI/CLI online controls or token advertisement.

**Required tests:**

- stopped B1 attach/detach/replace behavior, canonical requests and migration
  pins remain unchanged;
- online NIC attach fails closed before journaling for malformed/partial
  fields, absent gate/token/capability report, legacy/NULL/unknown/
  `core-native` authority, paused/stopped/unobserved, invalid/duplicate
  attachment, unsupported network mode;
- online path uses distinct Core/runtime live execution and never the stopped
  seam or legacy handlers; replay is idempotent and never adds duplicate NIC;
- nwd port/tap/DHCP rollback on proven pre-device failure; ambiguous outcome
  preserves port/device and enters `InspectRequired`; config write/convergence
  is idempotent and failures preserve the live NIC;
- no VM stop/restart and no legacy fallback; detach/replace remain refused
  live.

## 4. Validation, review and PR gates

For each implementation branch:

1. Run cheapest targeted validation first:
   - Rust: `cargo fmt --all -- --check`, `cargo check -p <affected packages>`,
     targeted tests, `cargo clippy -p <affected packages> --all-targets -- -D warnings`.
   - Migrations: `python3 -B -m unittest tests/test_migrations_immutable.py`
     and confirm every new hash is pinned.
   - Proto/docs checks if touched: workspace build regeneration check and
     documentation link checks.
2. Before opening/updating PR, run the repository full gates required by
   `AGENTS.md`: `cargo nextest run --workspace --no-fail-fast`,
   `cargo test --workspace --doc`, `cargo clippy --workspace -- -D warnings`,
   `cargo fmt --all -- --check`, plus task-specific checks. Record exact
   commands and results in the PR body.
3. Run a read-only review loop on each branch diff against its base covering
   correctness, authority boundaries, capability-gate truthfulness, migration
   immutability, authz/audit, rollback/idempotency/CAS, failure/ambiguity
   semantics, test quality and scope. Fix every finding and re-review until
   `NO FINDINGS`.
4. Run the forbidden-closing-keyword grep before every commit, push and PR.
   Use `Refs #N` only.
5. Open one PR per WP (T0 plan PR, T1 O2b PR, T2 stacked O2c PR). Do not merge
   without separate instruction. Append results to §6 when PRs open.

## 5. Deferred items (not changed by this batch)

- **O3 bounded nested-KVM lab qualification:** after O2b/O2c merge; tokens stay
  false/unadvertised.
- **O4 token enablement/UI/CLI/docs:** only after O3 evidence.
- **B4 live CPU/memory implementation (#1204):** separate bounded plan from
  ADR-052.
- **P7-5/P7-6 CP migration/drain re-home (#871, #1050 rows 5/6):** rebase
  handover baseline to current Core 0017 / CP 0107 (plus actual O2b/O2c
  outcomes) before implementation.
- **rc.23 Stage C:** continue observation only; no release/tag/host mutation.

## 6. Execution log (append-only)

| Date | Track/WP | Outcome | PR / issue | Notes |
|---|---|---|---|---|
| 2026-12-24 | T0 plan | Plan recorded against `origin/main` `171400b1`; prior plan log and O2a migration outcome updated; merged | PR #1232 (`docs/next-phase-day2-o2b-o2c-plan`, merge `5a53da4f`) | O2a merged #1231; C1b merged #1230; O2a used no Core migration and CP `0107`, so next slots are Core `0018` / CP `0108` |
| 2026-12-24 | T1 O2b | Implemented online disk attach behind default-false internal CP/BFF gate; token unadvertised/unqualified, no UI/CLI, no live-KVM qualification/guest filesystem claim; offline/stopped canonical requests unchanged; retirement rows remain Open and #1050 NO-GO; read-only review loop `NO FINDINGS` after fixing three P1 and one P2 findings; approved and merged to `main` | PR #1233 (`feat/day2-o2b-online-disk-attach`, merge `ec9cc0ce`), ADR-053 / #1050 | Commits `118cf14d`, `5aa47e4f`, `1a21b63a`, `f54574a3`; no new Core/CP migration (reused existing Core storage and CP `0107`); additive proto `AttachVolumeRequest.attachment_id/online` and stord `OpenVolumeRequest.attachment_id`; full workspace gates passed (6,628 nextest tests, doctests, clippy, migration immutability, docs checks) |
| 2026-12-24 | T2 O2c | Implemented live NIC attach behind default-false internal CP/BFF gate; token unadvertised/unqualified, no UI/CLI, no live-KVM/guest-network claim; stopped B1 attach/detach/replace and pinned migrations unchanged; row 8 stays Open and #1050 NO-GO; read-only review loop `NO FINDINGS` after fixing two P1 and two P2 findings; opened stacked PR, retargeted to `main` after #1233 merged; awaiting approval and final CI | PR #1234 (`feat/day2-o2c-live-nic-attach`, base `main`), ADR-053 / #1201 / #1050 | Commits `6bda1bba`, `14419a16`; no new Core/CP migration (reused Core `0017` / CP `0107`); additive nwd proto `DetachVmNicRequest.preserve_tap = 6`; reuses existing Core `events`; full workspace gates passed (6,665 nextest tests, doctests, clippy, migration immutability, docs checks) |

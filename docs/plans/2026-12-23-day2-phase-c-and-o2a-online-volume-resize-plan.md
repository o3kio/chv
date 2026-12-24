# Day-2 Phase C completion and ADR-053 O2a online volume resize execution plan

**Status:** execution plan (2026-12-23), recorded before implementation.

**Baseline:** `origin/main` at `eb67a922dd2f3e0f410f6e3d5a28523d5bcc06c3`
(PR #1228 merged, ADR-053 contract/schema substrate).

**Predecessor plan:**
[`2026-12-23-day2-phase-b-next-execution-plan.md`](2026-12-23-day2-phase-b-next-execution-plan.md).
B1, B2, B3 step 1, and the ADR-053 Phase O1 design/contract substrate are
merged. C1b and ADR-053 Phase O2 remain deferred there.

This plan records the next bounded execution batch. It does not replace the
authoritative design or retirement matrix.

## 1. Scope, invariants and non-claims

This batch completes the deferred CLI parity work and implements the first
ADR-053 online operation behind default-off gates. All other online
operations and lab enablement remain deferred to separate reviewed changes.

| Track | Work package | Issue | Branch / worktree | Mode |
|---|---|---|---|---|
| T0 | Record the plan and migration reservations | — | `docs/next-phase-day2-c-o2a-plan` / `/root/chv-next-plan2` | Docs-only |
| T1 | C1b CLI NIC verbs and `vm disk resize` | #1205, #1193 | `feat/day2-c1b-cli-nic-disk-resize` / `/root/chv-c1b` | Fresh worktree from `origin/main` |
| T2 | ADR-053 O2a online volume resize behind default-off gates | ADR-053 §2, #1050 row 16 context | `feat/day2-o2a-online-volume-resize` / `/root/chv-o2a` | Fresh worktree from `origin/main` |
| T3 | O2b online disk attach, O2c live NIC attach, O3 lab, O4 enablement | ADR-053 §§3-7 | deferred | Next batch after O2a review/merge; no token advertisement |
| T4 | P7-5/P7-6 migration/re-home and B4 live compute implementation | #871, #1204, #1050 rows 5/6 | deferred | Separate track; handover baseline needs rebase |
| T5 | rc.23 Stage C operations | release status | observation only | No release mutation |

Hard invariants for every WP:

- Do not commit to `main`. Use one branch/worktree per WP from current
  `origin/main`.
- Commit messages and PR bodies use `Refs #N` only. Never put a closing keyword
  before an issue reference; grep before every commit/push/PR.
- Preserve release invariants: do not modify `release/0.4`, tags, assets, or
  host rc.23 services/configs/data; do not tag stable `v0.4.0`; Stage C stays
  open and time-gated.
- Keep #1050 OPEN/NO-GO. No legacy authority deletion, no second authority
  path, and no capability overclaim beyond the implemented/qualified scope.
- Phase O2a is high risk: the PR must carry the high-risk disclosure and
  linked verification evidence required by `CONTRIBUTING.md`, and update
  retirement row 16 only with truthful implementation scope and qualification
  non-claims.
- New SQL migrations are additive, never edit a pinned migration, register
  Core migrations in `crates/cellhv-core-store/src/lib.rs`, and pin every new
  migration in `tests/fixtures/immutable-migrations.sha256`.
- Never hand-edit `gen/rust`. If `/proto` changes, regenerate via workspace
  `cargo build` and commit only the refreshed generated output as part of the
  normal build workflow.
- UI mutations must go through `mutateWithRefresh()`; page components must not
  call `refreshAll()` or `invalidatePattern()` directly. Keep Svelte
  components under the size guard.
- ADR-053 online capability tokens stay default `false` and **unadvertised**.
  No UI/CLI online control or capability claim is added by this batch.
- Online volume resize is local raw `data`, growth-only, strictly `Running`
  desired+observed state; paused/stopped/unobserved/ambiguous, non-local,
  qcow2/unknown, NFS/copy/lease-conflict, missing/mismatched attachment, and
  unqualified nodes fail closed with no side effect. No stop/restart/pause, no
  legacy fallback, no `vm.resize-disk` before durable storage growth.

### Migration slot reservation

Current `main` is at Core migration `0017_network_attachment_operations.sql`
and CP migration `0106_vm_metadata.sql`.

| Branch | Core migration | CP migration |
|---|---|---|
| C1b #1205 | none | none |
| O2a ADR-053 | None allocated: online step evidence reuses existing Core `events` storage. Never edit `0017`. | Allocated `0107_node_feature_capabilities.sql` (pinned) for durable owning-node capability reports. Never edit `0106`. |
| O2b/O2c | If O2a allocates `0018`, later WPs start at `0019` and never reuse `0018`; if O2a allocates none, later WPs use `0018`. Never skip a version. | If O2a allocates `0107`, later WPs start at `0108` and never reuse `0107`; if O2a allocates none, later WPs use `0107`. Never skip a version. |

If implementation evidence requires a migration beyond this table, stop and
update this plan before adding it. Update this table with the actual O2a
migration outcome before opening the O2a PR.

## 2. Track 1: C1b CLI NIC verbs and attached-disk resize (#1205)

**Goal:** expose the already-merged B1/B3 Core-backed operations through
`chvctl` without introducing a second authority path or claiming running-VM
support.

**Worktree:** `/root/chv-c1b`, branch `feat/day2-c1b-cli-nic-disk-resize`
from `origin/main` `eb67a922`.

**Scope:**

1. Add `chvctl vm nic list <vm_id>` reading the VM detail/inventory surface and
   printing attachment ids, network refs, MAC/address truthfully.
2. Add `chvctl vm nic add <vm_id> --network <network> [--mac <mac>]
   [--attachment-id <id>]` posting to `/v1/vms/nics/attach`, with existing
   validation, output, confirmation where appropriate, and bounded
   `--wait`/`--timeout` conventions. The optional `--attachment-id` lets a
   caller supply the BFF idempotency identity; document that omitting it is a
   one-shot server allocation and a lost-response retry may allocate a new
   suffix, so operators must inspect/`vm nic list` before retrying.
3. Add `chvctl vm nic remove <vm_id> <attachment_id>` posting to
   `/v1/vms/nics/detach`, with destructive confirmation wiring and bounded
   `--wait`/`--timeout`.
4. Add `chvctl vm nic set <vm_id> <attachment_id> --network <network>`
   posting to `/v1/vms/nics/replace` as one operation; do not chain
   detach+attach; include bounded `--wait`/`--timeout`.
5. Add `chvctl vm disk resize <vm_id> <volume_id> --size <GiB>
   --expected-generation <n>` routing to the B3 volume-resize path. Require a
   positive `expected_generation`; reject zero/invalid locally before sending.
   Because the BFF resize mutation derives `attached_vm_id` from the durable
   volume row and ignores a caller-supplied VM id, the CLI MUST first verify
   `<vm_id>` against the VM/volume read surface (for example `/v1/vms/get`
   attachments or `/v1/volumes/get` `attached_vm_id`) and refuse a missing,
   detached, or mismatched VM/volume relation locally before any mutation
   request. Support bounded `--wait`/`--timeout` consistent with other
   mutating commands. Preserve server stopped-VM-only refusals and the
   guest-filesystem-growth operator note.
6. Extend `cmd/chvctl/tests/contract.rs` to assert route/body, shared
   `--wait`/`--timeout` deadline behavior, attachment-id propagation, local
   validation/ownership-mismatch no-request refusals for every new verb.
   Update `docs/specs/ops/chvctl-cli-spec.md`, `docs/OPERATIONS.md` command
   table, and any CLI help truthfulness text.

**Non-claims:** running-VM NIC attach/detach/replace and online disk resize are
not exposed; server refused codes remain verbatim; no backend changes.

**Validation:** `cargo fmt --all -- --check`, `cargo check/test/clippy -p
chvctl`, contract tests, docs checks, then workspace gates required by
`AGENTS.md`.

## 3. Track 2: ADR-053 O2a online volume resize

**Goal:** implement the ordered, recoverable online growth path in ADR-053 §2
behind default-off internal gates, with fake-adapter/unit/integration tests
and no capability advertisement.

**Worktree:** `/root/chv-o2a`, branch `feat/day2-o2a-online-volume-resize`
from `origin/main` `eb67a922`.

**Scope:**

1. **Core carrier/model/validation:** extend the existing `ResizeVolume`
   carrier/command additively with `attachment_id` and explicit `online`
   intent (proto fields already exist from O1; inspect generated types only
   through the normal build). Bind online intent, `attached_vm_id`, and
   `attachment_id` into the canonical request/digest; preserve pre-existing
   detached/offline canonical requests and idempotency behavior byte-for-byte.
   Validate strict desired+observed Running, growth-only bounds, positive
   generation, local raw data/no NFS, matching attachment ownership, and
   VM-subject lock participation. Reject malformed/partial online fields
   fail-closed. Add durable operation-scoped step/effect evidence only if
   needed; use additive migration `0018` if required and pin it.
2. **stord:** implement matching-active-session online resize safety:
   exactly one active session keyed by `(volume_id, attachment_handle =
   attachment_id)` bound to `attached_vm_id`, ordinary disk export kind,
   canonical local raw carrier path, matching backend class; reject missing,
   extra, unbound, wrong-owner, wrong-path, copy/volume-copy, ambiguous
   sessions, and conflicting resize claims. Grow carrier to exact new size
   with file and parent-directory sync, keep the matching session open, commit
   durable claim binding online flag/attached VM id/attachment id/old+new size/
   canonical options. Recovery promotes only exact-size evidence with no
   `.part` sibling and never closes a live session. Offline session-free path
   remains unchanged and byte-compatible.
3. **Core runtime/executor:** only after storage growth is durably confirmed,
   verify VM/attachment authority under the VM lock and call the owning VMM
   adapter `resize_disk` with exact disk id `attachment_id` and
   `desired_size = new_size_bytes`. Never stop/restart/recreate the VMM, never
   call legacy CP resize paths, never silently fall back. Record durable
   storage-grown/device-resize step evidence and typed partial/ambiguous
   outcomes (`InspectRequired`/`OutcomeUnknown`) with no destructive rollback
   or blind resend; retry of same operation revalidates exact new carrier size
   and retries only the device step. A new operation for a different size is
   refused until resolved/inspected.
4. **CP/BFF admission:** pin the additive HTTP/BFF ingress contract on the
   existing `POST /v1/volumes/mutate` resize action: optional JSON field
   `online` (boolean; absent means `false`) and optional JSON field
   `attachment_id` (string, safe ASCII identifier via `is_safe_id`). Validation
   must fail closed before journaling for malformed types, partial combinations
   (`online: true` without a non-empty `attachment_id`, or any `attachment_id`
   present while `online` is absent/false), or unknown/misspelled fields on the
   resize action, rather than silently ignoring them. Resolve durable
   volume/owner/class/format/attachment/VM state and node
   capability/enablement; require explicit online intent, positive generation,
   growth-only bounds, strict desired+observed Running; refuse online requests
   with `FEATURE_UNAVAILABLE` before journaling when the default-off internal
   gate/token is absent. Online intent targeting legacy/NULL/unknown/
   `core-native` authority, or any unqualified node, MUST refuse before
   journaling and MUST NOT fall back to legacy session-first resize or legacy
   `resize_disk` handlers. Do not advertise tokens and do not add UI/CLI online
   controls. Preserve existing stopped/offline behavior and explicit legacy
   behavior unchanged.
5. **Docs/evidence:** update retirement row 16 with truthful O2a
   implementation scope and explicitly retain Open/unqualified status pending
   O3 lab qualification/O4 enablement; update relevant operation/runtime
   contract docs only as needed for implemented default-off behavior. PR
   includes high-risk disclosure and linked tests.

**Required tests:**

- pre-existing detached/offline `ResizeVolume` requests canonicalize and
  replay identically; absent/default online fields preserve old behavior;
- online resize accepts only local raw `data` attached to strictly Running VM
  with matching active session and attachment id, locks VM+volume, and is
  idempotent on replay;
- BFF/CP ingress fails closed before journaling with no operation row or side
  effect for malformed `online`/`attachment_id` types, partial combinations
  (`online: true` without `attachment_id`, or `attachment_id` without online
  intent), and unknown/misspelled JSON fields on the resize action;
- refusal with no side effects for missing/mismatched/extra/wrong-owner/
  wrong-path/copy/ambiguous sessions, active-handle/running-state mismatch,
  paused/stopped/unobserved, non-local/qcow2/NFS, shrink/equal/zero/overlong/
  unsafe IDs, stale generation, conflicting operation, unqualified node/gate
  off, and online intent on legacy/NULL/core-native/unknown authority with no
  legacy fallback;
- stord grow exact size + fsync + durable claim; recovery exact-size only;
  never closes live session; offline path unchanged;
- runtime calls `resize_disk` only after durable growth proof, exact disk id
  and size; no stop/restart/VMM recreate; no legacy fallback; no `vm.info` or
  config mutation unless required by existing contract;
- storage-grown/device-pending typed partial, retry retries only device step,
  ambiguous/lost-reply `InspectRequired`, success ack loss/replay observes
  terminal operation without second growth;
- delete/snapshot `any_attachment` gates remain fail-closed and unchanged.

**Validation:** targeted Core/store/stord/agent-runtime/CP/BFF tests first,
migration immutability checks, proto regeneration check if touched, then full
workspace gates from `AGENTS.md`; read-only review loop to `NO FINDINGS`.

## 4. Deferred items (not changed by this batch)

- **O2b online disk attach and O2c live NIC attach:** next ADR-053
  implementation WPs after O2a review/merge; follow the O2a step-evidence and
  gate patterns without skipping migration numbers.
- **O3 bounded nested-KVM lab qualification:** only after O2 implementation
  merges; tokens remain false/unadvertised.
- **O4 token enablement/UI/CLI/docs:** only after O3 evidence; no current
  capability claim.
- **B4 live CPU/memory implementation (#1204):** requires its own bounded
  implementation plan from ADR-052.
- **P7-5/P7-6 CP migration/drain re-home (#871, #1050 rows 5/6):** handover
  baseline says Core through 0016 and CP through 0103; must rebase to current
  `0017`/`0106` and update pins before implementation.
- **rc.23 Stage C:** continue observation only; no release/tag/host mutation.

## 5. Validation, review and PR gates

For each implementation branch:

1. Run cheapest targeted validation first:
   - Rust: `cargo fmt --all -- --check`, `cargo check -p <affected packages>`,
     targeted tests, `cargo clippy -p <affected packages> --all-targets -- -D warnings`.
   - Migrations: `python3 -B -m unittest tests/test_migrations_immutable.py`
     and confirm every new hash is pinned.
   - Docs: relevant docs checks / `git diff --check`.
2. Before opening PR, run repository full gates required by `AGENTS.md`:
   `cargo nextest run --workspace --no-fail-fast`,
   `cargo test --workspace --doc`, `cargo clippy --workspace -- -D warnings`,
   `cargo fmt --all -- --check`, UI build if UI touched, plus task checks.
3. Run a read-only review loop on each branch diff against `origin/main`
   covering correctness, authority boundaries, migration immutability,
   authz/audit, rollback/idempotency/CAS, truthfulness, test quality and scope.
   Fix every finding and re-review until `NO FINDINGS`.
4. Run forbidden-closing-keyword grep before every commit, push and PR; use
   `Refs #N` only.
5. Open one PR per WP after review fixes are complete. Do not merge without
   separate instruction. Append results to §6 when PRs open.

## 6. Execution log (append-only)

| Date | Track/WP | Outcome | PR / issue | Notes |
|---|---|---|---|---|
| 2026-12-23 | T0 plan | Next bounded execution plan recorded against `origin/main` `eb67a922` | — | Scope: C1b + ADR-053 O2a; O2b/O2c/O3/O4 deferred |
| 2026-12-23 | T1 C1b | Implemented CLI NIC verbs and `vm disk resize`; merged to `main` | PR #1230 (`540ed3be`), `Refs #1205` | Workspace/UI/contract checks passed; merged 2026-12-23T22:31:36Z |
| 2026-12-23 | T2 O2a | Implemented ADR-053 O2a online volume resize behind default-false gate; review fixes and post-rebase review completed; merged to `main` | PR #1231 (`171400b1`), `Refs #1050` | Commits `33ef6990`, `fce2e51a`, `71157f13`, `51777961`; no Core migration (reused existing `events`); CP `0107_node_feature_capabilities.sql` added and pinned; CI run `51547249488` passed; merged 2026-12-24T08:37:45Z |

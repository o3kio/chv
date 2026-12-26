# Wave 2 fast-spicy execution plan (2026-12-26)

**Status:** bounded execution plan recorded before implementation.
**Baseline:** `origin/main@0f221b5d` after merging #1270, #1271, and #1272.
Current migration heads: Core `0019`, CP `0110`.

This wave implements the highest-value fast lanes selected from the open-issue
analysis:

| Lane | Issue | Branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1 | `#1252b` (part of `#1252`) | `feat/1252b-mtu-propagation` / `/tmp/opencode/chv-1252b` | Network MTU propagation end to end | None |
| L2 | `#1259` | `feat/1259-restore-options` / `/tmp/opencode/chv-1259` | Restore `prefault` and `OnDemand` with snapshot lifetime guard | None unless proven unavoidable; stop and report first |
| L3 | `#1258` | `feat/1258-disk-qos` / `/tmp/opencode/chv-1258` | Cloud Hypervisor per-disk token-bucket QoS | Next free slot only if required: CP `0111`, Core `0020` |
| L4a | `#1207-A` | `feat/1207a-console-restart` / `/tmp/opencode/chv-1207a` | Truthful console Restart-instance action and VGA scope update | None |
| L4b | `#1210-B` | `feat/1210b-maintenance-rehome` / `/tmp/opencode/chv-1210b` | P7-6 re-home/drain integration on maintenance UI | None |

Issue `#1024` (serde-saphyr 3.x dependency migration) remains queued as a
separate background contract/lockfile lane and is not part of this code wave.

## Shared rules

- Every branch starts from `origin/main@0f221b5d`; no stacking.
- Do not edit `CHANGELOG.md`, `Cargo.lock`, `ui/package-lock.json`, historical
  migration files, or pinned historical migration hashes. New migrations are
  allowed only where this plan explicitly assigns a slot; they must be additive
  and pinned correctly.
- Never hand-edit `gen/rust/`; regenerate via workspace build.
- Preserve single-writer/Core authority, typed refusals, fail-closed behavior,
  and existing legacy fences. Do not add new legacy fallbacks.
- Use `tracing`, not `println!`, in library crates. Avoid panics in service
  code and use `chv-errors` structured errors.
- Keep Svelte components under the repository size limit and use
  `mutateWithRefresh()` for UI mutations.
- PRs use `Refs #<issue>` (never closing keywords), include exact evidence,
  scope/non-claims, and high-risk disclosure where applicable.
- Commits must be signed. Before opening a PR, run an independent review loop,
  fix all findings, and re-review until `NO FINDINGS`. Run targeted checks and
  the repository gates that apply before declaring the branch complete.

## L1 — `#1252b` MTU propagation

### Decision
Propagate the existing network effective MTU without per-NIC overrides and
without a migration. The existing `#1252a` multiqueue behavior is unchanged.

### Required scope
1. nwd topology/TAP/DHCP path:
   - ensure bridge, VLAN/bridge ports, and created TAPs are set to the network
     effective MTU (1500 when unspecified);
   - pass effective MTU into `EnsureDhcpScope` so dnsmasq emits DHCP option 26;
   - fix the scope-config early-return/comparison so an MTU-only change still
     rewrites/restarts dnsmasq;
   - preserve existing validation/rollback/atomic-write behavior.
2. Agent/control plumbing:
   - carry the network effective MTU into `DhcpScope` instead of hard-coded
     `0`, and through any NIC/topology attach path needed by the runtime.
3. Cloud Hypervisor runtime:
   - include `mtu` in the `net` device payload when the network has an explicit
     usable MTU; omit when unset/default;
   - include MTU in generated cloud-init `network-config` for both static and
     DHCP configurations when apposite, without breaking existing seed
     generation/rebuild rollback;
   - include MTU in restore/migration definition normalization and comparison so
     queue/MTU differences are definition mismatches.
4. Do not add per-NIC overrides, operator override fields, or DB migrations.

### Tests / evidence
- nwd unit tests for MTU propagation to bridge/TAP, DHCP option 26 rendering,
  MTU-only scope update, and existing rollback/atomicity cases.
- Agent tests proving `DhcpScope.mtu` is populated from the network and mocked
  exact RPC payloads.
- Runtime tests asserting exact CH `net` JSON with explicit MTU and omitted
  default, cloud-init network-config static/DHCP MTU, and restore/migration
  comparison mismatch refusal.
- New live qualification evidence under `docs/evidence/` using a real VXLAN
  network and a guest: guest MTU matches network MTU for DHCP and static
  configuration. Include explicit non-claims.
- Gates: targeted `cargo test` for nwd/agent/runtime, clippy, then full
  workspace test/doctest/clippy/fmt/UI gates before PR.

## L2 — `#1259` restore prefault and OnDemand

### Decision
Cloud Hypervisor v53 restore options are exposed as an advanced restore option
while preserving default behavior: `prefault=false` and `memory_restore_mode=Copy`.

### Required scope
1. Adapter/runtime:
   - define validated `RestoreOptions { prefault: Option<bool>,
     memory_restore_mode: Option<Copy|OnDemand> }` and thread it through both
     restore paths (in-place and fresh restore);
   - serialize explicit restore fields in the CH body; defaults preserve the
     current effective behavior;
   - validate before any CH HTTP call and reject invalid combinations/values.
2. `OnDemand` backing-file lifetime:
   - a running `OnDemand` restore requires its snapshot file to remain available
     and unmodified;
   - deleting such a snapshot must be refused with a typed code and no
     destructive side effect;
   - define and implement stop/delete/crash/agent-restart cleanup or refusal so
     the guard never silently disappears while a guest still needs the file;
   - do not weaken existing snapshot retention/single-writer rules.
3. BFF/CLI:
   - expose advanced restore fields with validation, authorization, audit, and
     operator wording; omission preserves existing behavior;
   - no default-on `OnDemand` behavior.
4. Avoid a database migration. If durable cross-restart protection requires a
   new schema and cannot be implemented using existing durable carriers, stop
   and report the blocker rather than adding an unplanned migration.

### Tests / evidence
- Exact restore JSON body tests for defaults and overrides on both restore
  paths; refusal tests with zero CH HTTP calls.
- Snapshot-delete guard tests: active OnDemand restore refuses deletion with a
  typed error; normal/default restores retain existing delete behavior.
- Recovery/restart fail-closed tests for stale or unclear pin state.
- BFF/CLI validation, authz, and audit tests.
- Live qualification with a large-memory guest showing measurable faster
  resume under `OnDemand`; attach evidence and explicit caveats/non-claims.
- High-risk disclosure for snapshot lifecycle/delete and restore semantics.
- Full gates before PR.

## L3 — `#1258` per-disk I/O QoS

### Decision
Enforce storage QoS with **Cloud Hypervisor per-disk token buckets**, not host
cgroups. Record this decision and its trade-offs in the PR/spec note. Live QoS
changes are next boot or remove/re-add; no live-change claim.

### Required scope
1. Domain model/contract:
   - add validated per-volume QoS fields (`max_bytes_per_sec`, `max_iops`,
     optional burst) with sensible units/conversion and coherent validation;
   - persist them through the durable volume/VM desired-state path and preserve
     them in attachment/recreate/restore/migration definitions;
   - if schema changes are proven necessary, add only additive migrations in
     the assigned next slots and pin them; stop/report if a wider schema change
     is needed.
2. Runtime/adapter:
   - map QoS to CH `DiskConfig.rate_limiter_config` with bandwidth and ops
     buckets (`size`, `refill_time`, `one_time_burst`) at create time and live
     `vm.add-disk`;
   - normalize/validate/compare QoS in `restore_marker.rs`; reject malformed or
     unsupported combinations (for example vhost-user disks where existing
     normalization forbids rate limiter config);
   - no legacy-only live feature; preserve authority fences.
3. API/CLI/UI:
   - expose QoS on volume/disk create/update surfaces with operator/admin
     authorization and audit as appropriate;
   - show configured QoS on disk views; no browser-trusted authority for
     derived/server-side fields.
4. Documentation/evidence:
   - document units, supported backends, live-change limitation, and rollback;
   - unit tests assert exact token-bucket JSON and validation/refusal;
   - live `fio` qualification proves IOPS and bandwidth caps within ±10%;
     restore/migration preservation is covered by tests and evidence.

### Tests / evidence
- Store/CP/runtime/BFF/CLI tests for validation, persistence, exact payload,
  restore/migration comparison, and refusal paths.
- High-risk disclosure for storage isolation/resource-control behavior and
  migration compatibility.
- Full gates before PR.

## L4a — `#1207-A` console restart and truthful VGA scope

### Required scope
- Add a clearly labeled **Restart instance** affordance in the VM console
  toolbar/tab, using the existing audited VM restart mutation
  (`mutateWithRefresh()`, `POST /v1/vms/mutate`, action `restart`) with
  confirmation and running/observed gating consistent with existing VM actions.
- Copy must state it is a VMM-level restart (`RebootVm`), may interrupt a
  running guest, and is not Ctrl-Alt-Del. Do not fake Ctrl-Alt-Del over serial.
- Update issue/docs to record that graphical VGA/display is unsupported by
  pinned CH v53 without a separate display/VFIO decision; keep the VGA portion
  explicitly gated/out of scope rather than claimed.
- No BFF/proto/agent/runtime/migration changes.

### Tests
- Component tests for label, confirmation, cancel/no-mutation, success/failure
  notice, role/gating, and no Ctrl-Alt-Del claim; keep existing console tests
  green.
- `npm run check`, targeted tests, `npm run build`; targeted Playwright if the
  changed surface is covered there.

## L4b — `#1210-B` maintenance re-home/drain UI integration

### Required scope
- Verify the merged P7-6 contracts (`#1270`) and wire the existing maintenance
  page/host actions/status UX to truthful re-home/drain status and actions that
  already exist in the backend. Do not invent cluster-wide membership or
  scheduling semantics.
- Preserve confirmation, role gating, audit/operation identity, error states,
  and `mutateWithRefresh()` behavior.
- Cluster-scoped maintenance windows remain blocked on an authoritative
  membership contract; state this explicitly in docs/PR non-claims.
- Prefer no proto/migration changes; if an additive BFF field is required,
  keep it backward-compatible and regenerate code via build.

### Tests
- UI component/e2e tests for re-home/drain status, action gating,
  cancel/confirm, success/failure, and no optimistic state claims.
- BFF tests if any handler/contract changes are needed.
- `npm run check`, targeted tests, `npm run build`, and targeted Playwright.

## Review, PR, and merge workflow

For every lane:
1. Implement on its own worktree/branch from `origin/main@0f221b5d`.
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

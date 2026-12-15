# Phase 2 — remaining issue closure and a partial #480 smoke lane

**Status:** approved for execution (2026-12-15). Starts at `main` `159d91d9`
(the E01 three-node evidence merge). Phase 1 is closed except for the three
issues below, which this plan finishes before the #480 environment lane runs.

**Test environment:** the three nested-KVM lab nodes on this host
(`192.168.122.11/.12/.13`), plus this host itself for host-side validators
(`cloud-init`, package inspection). Every result is **lab evidence**, never a
qualification claim.

## 1. Objective

1. Close the three remaining actionable Phase-1 issues (#1066, #1070, #1071)
   with code, tests, and lab verification.
2. Then run a **partial** #480 smoke lane on the three-node lab and record
   results — pass, fail, and gaps — without overclaiming. This lane is the
   entry scenario set, not the whole of #480; §4.1 lists what stays open.

## 2. Release consequence

Unchanged from Phase 1: product merges move `main` past `v0.4.0-rc.19`, so
stable `v0.4.0` remains on the `rc.20` line pending the exact-tag real-KVM
lane, the CI fresh-host lane, the support matrix, and a completed Stage C
window. No qualification is claimed by this plan or its evidence.

## 3. Stage 2.1 — remaining issue closure

Each issue is one worktree/branch/PR, implemented by an implementation
subagent and taken to `NO FINDINGS` by review subagents before merge.

### 3.1 #1066 — agent-only nodes must not restart-loop an unconfigured control plane

**Root cause.** `chv-agent.service` carries `Wants=chv-controlplane.service`
(single-host convenience), so starting or restarting the agent pulls the
control plane in. The failure has two shapes: a role-installed agent-only host
has no `/etc/chv/controlplane.toml` (the unit exits 1 and `Restart=on-failure`
loops it — restart counter ~29 739 observed), and a host that installed every
package has the packaged config (`config|noreplace`) but no business running a
control plane at all.

**Change.** Remove the pull-in, keep the ordering, and make the unit inert
where it cannot run:

1. `packaging/systemd/chv-agent.service` and
   `docs/examples/systemd/chv-agent.service`: drop
   `Wants=chv-controlplane.service` from `Wants=` (keep
   `After=... chv-controlplane.service ...` and the `Wants=` for
   `chv-stord`/`chv-nwd`). Single-host installs are unaffected because
   `scripts/install.sh` enables and starts the control plane itself
   (`systemctl enable --now chv-controlplane`).
2. `packaging/systemd/chv-controlplane.service` and the examples copy: add
   `ConditionPathExists=/etc/chv/controlplane.toml` to `[Unit]`, so an explicit
   `systemctl start/restart chv-controlplane` on a role-installed agent-only
   host is a clean no-op (skipped, `Result=condition`, no restart) instead of a
   loop.
3. `docs/install/upgrade.md` §2–§5, role-specific: control-plane hosts
   stop/install/restart `chv-controlplane` and check `/health`; agent-only hosts
   stop/install/restart only the `chv-node` services and never install, stop or
   start the control-plane package. State the three cases: package absent (no
   unit at all); package present with `/etc/chv/controlplane.toml` absent (the
   condition skips an explicit start); package and config both present (the
   packaged `config|noreplace` config exists, so only the removed `Wants=`
   prevents an agent-driven pull-in).
4. `docs/release/package-contract.md`: replace the drop-in rationale with the
   ordered-but-not-pulled-in contract and the conditioned unit.

**Tests.** Packaging tests assert the agent unit no longer `Wants=` the
control plane but still `After=` it and still `Wants=` the sidecars; the
packaged and example control-plane units both carry the condition inside
`[Unit]`; packaged and example copies stay identical; no existing assertion is
weakened.

**Verification.** On the lab cover both agent-only shapes: (a) node1/node3 as
they are now — `chv-controlplane` package present, `/etc/chv/controlplane.toml`
absent — `systemctl start chv-controlplane` lands `inactive (dead)` /
`Result=condition` with the restart counter unchanged; (b) on that same host,
`systemctl restart chv-agent` must not start the control plane; (c) a host with
every package installed (config present) must also not start it from an agent
restart, which is the `Wants=` removal; node2 must still start and serve the
control plane normally.

### 3.2 #1071 — generated NoCloud seed must be cloud-init schema-clean

**Root cause.** The default user-data contains `ssh_authorized_keys: []`.
cloud-init's schema sets `minItems: 1` for that key, so every boot logs
`cloud-config failed schema validation`. Reproduced on this host:

```text
$ cloud-init schema --config-file user-data
Error: Cloud config schema errors: users.0.ssh_authorized_keys: [] is too short
```

**Change.** Omit the key when there are no keys (semantics unchanged: the user
still has no authorized keys), in `build_cloud_init_seed` and wherever the
default user-data is constructed. No other field change; the generated
`network-config`/`meta-data` stay byte-identical.

**Tests.** Extract the user-data resolution into a pure helper so the unit
tests need neither `cloud-init` nor `genisoimage`: assert the default omits
`ssh_authorized_keys`, stays valid YAML with the expected keys, and keeps any
future `ssh_authorized_keys` non-empty; assert caller-supplied bytes pass
through unchanged (including no trailing newline, CRLF and a non-empty key
list). Host-side acceptance: `cloud-init schema --config-file` on the generated
bytes exits 0.

**Verification.** Re-run the lab guest boot (create on node1 with the lab
image) and assert the console has no `schema.py[WARNING]` line and still
reaches cloud-init network/userspace.

### 3.3 #1070 — stale agent VM runtime records must converge

**Root cause (confirmed by code).** In core-managed mode
`Reconciler::reported_vms()` derives the report set from `cache.vm_fragments`
(the compatibility projection), not from the Core authority. A fragment for a
VM the CP has deleted — `2f44be0b…` on node3 — is reported every tick, the CP
answers `NotFound`, #1065/#1069 drop the message without connectivity churn,
and the fragment is never retired because the startup rebuild refuses to
overwrite a cache containing *any* unadopted VM
(`NodeCache::unadopted_cache_vm_ids`). Result: one bounded `WARN` per ~5 s
forever and an orphan runtime directory.

**Change (three bounded parts).**

1. **Retire stale fragments at startup, retaining them.** The existing startup
   rebuild already clears and re-projects the whole VM axis
   (`NodeCache::rebuild_from_core`), but only runs when *no* unadopted VM is
   present (`unadopted_cache_vm_ids`, keyed from `vm_generations`). Change the
   guard's outcome from "refuse the rebuild" to "retire the unadopted entries,
   then rebuild":
   - move each unadopted `vm_fragments` entry (with its generation) into a new
     bounded `retired_vm_fragments` map in the cache — id, fragment generation,
     retirement timestamp, reason — so the record is retained, inspectable and
     reversible instead of destroyed;
   - clear exactly the six per-VM maps `remove_vm_state(id)` owns
     (`vm_generations`, `vm_fragments`, `vm_attachments`,
     `pre_existing_volume_generations`, `lease_fenced_vms`,
     `migration_intents`) so a retired VM cannot leave a half-record behind.
     Local tombstones, the pending-message queue, and the retained
     `retired_vm_fragments` map are not part of that call and must not be
     bulk-cleared;
   - emit one structured `WARN` per retired id;
   - then run the normal `rebuild_from_core`.
   The new map is `#[serde(default)]` + `skip_serializing_if` so old caches
   load; because `crates/cellhv-nodecache-migration` mirrors the cache shape
   strictly, add the same optional field to the migration mirror and a
   migration test whose source cache contains a retired entry. The map keeps at
   most a fixed number of entries (drop oldest) so it cannot grow without
   bound.
2. **Quarantine, do not delete, the runtime directory.** Run the guards
   **before** part 1 mutates anything: for a candidate whose
   `/var/lib/chv/agent/vms/<vm_id>` exists, prove no live VMM owns it. If the
   guard says `Found` or `Unreadable`, leave both the cache state and the
   directory untouched (do not retire, do not call `remove_vm_state`, do not
   move) and log the refusal at `WARN`. If it says `None`, quarantine the
   directory in the guard phase before any cache mutation: move it to
   `/var/lib/chv/agent/orphaned-vms/<vm_id>-<unix_ms>/` (a same-filesystem
   sibling of `vms/`, so a VM id — including `.orphaned` — cannot collide with
   the quarantine root) with a single same-filesystem rename. A skip or rename
   error refuses the whole batch and rolls back earlier moves; a directory that
   was too new is retried on the next start. No `unlink`, no recursive delete;
   the operator can inspect or restore it. The liveness guard must use the real
   runtime primitives, not a bare socket `exists()`: expose
   `scan_live_vmm_on_socket` (`crates/chv-agent-runtime-ch/src/process.rs:899`,
   the existing fail-closed `/proc` scan) through a three-outcome wrapper
   (`None` / `Found` / `Unreadable`).
3. **Bound the warning.** Deduplicate repeated identical permanent drops by
   `(message kind, error code, subject)` in both the direct-report site
   (`cmd/chv-agent/src/main.rs`) and the shared drain
   (`crates/chv-agent-core/src/control_plane.rs`). Pending messages carry only
   kind/payload, so add `PendingControlPlaneMessage::subject()` that decodes the
   typed payload per kind (falling back to `<unknown>` on decode failure), never
   scrape the error text. One bounded deduper instance is shared by both paths:
   first occurrence `WARN`, repeats `DEBUG`, entry cleared when the subject
   disappears or the message is accepted, fixed size cap.

**Tests.** Fragment retirement moves exactly the authority-unknown entry into
`retired_vm_fragments` and leaves authority-known/adopted entries untouched;
exactly the six `remove_vm_state` maps are cleared for a retired id while
tombstones, pending messages and `retired_vm_fragments` survive; an in-flight
(accepted/running) create is never
retired (the guard must query all non-terminal VM-subject operations —
`operations()` is capped at 1,000 and `restart_operations()` excludes in-flight
work, so expose a purpose-built query); the retained map is bounded and the
cache round-trips (old cache loads, new cache reloads with the retired map,
migration mirror accepts it); quarantine renames and never unlinks; each scan
outcome is tested (`None` retires and moves, `Found`/`Unreadable` change
neither the cache nor the directory); the
warning deduper emits once per key and resets. Plus a `reported_vms` test that a
retired fragment is no longer reported and an end-to-end startup test that the
node3 shape (one stale fragment + one authority-known VM) converges in one
start.

**High-risk disclosure.** This touches the VM runtime directory and the
projection that drives telemetry. It is rename-only (no data destruction) and
guarded by the authority and live-VMM checks, but the PR must carry the
`High-risk changes` disclosure required by `CONTRIBUTING.md` with the linked
tests and the lab transcript.

**Verification.** On node3, the existing `2f44be0b…` orphan must converge
after an agent restart: exactly one retirement `WARN`, the entry present in
`retired_vm_fragments`, no further per-tick `dropping permanently
undeliverable` warnings for that subject, the directory present under
`orphaned-vms/`, and a live VM (create a guest, then delete it) must not be
touched by the reconciler.

## 4. Stage 2.2 — partial #480 smoke lane

Runs only after Stage 2.1 merges. Artifact: packages built from the post-2.1
`main` merge commit, installed on the three-node lab (control plane on node2,
agents on node1/node3), never the development checkouts.

This is the **first** test-environment run, and deliberately a partial one:
#480 asks for live migration, functional storage with live instance migration,
network continuity across migration, fabric extension between distant nodes,
and failure scenarios. Those need E07/E08/E09 to land first (§4.1). Claiming
#480 complete from this lane would be false, so #480 stays open and the
evidence document says so in its first paragraph.

Scenario matrix. Only rows whose commands exist in merged code are included;
each row records **pass / fail / gap** with the exact command and captured
output, and a gap is named with its owning issue, never silently skipped:

| # | Scenario | Expected observation | Explicit non-claim |
|---|---|---|---|
| 1 | 3-node package deploy and enrollment | three nodes enrolled once, `TenantReady`/`healthy`, generations unique, no control-plane restart loop on either agent-only node (#1066) | not a fresh-host CI lane |
| 2 | CPU/memory inventory and placement | placement selects an eligible node; an unsatisfiable request is refused with a typed error | no capacity/performance claim |
| 3 | Guest lifecycle on each agent node | create → kernel banner → stop → start → reboot → delete on node1 and node3; console captured; no `BOOT_DID_NOT_EXECUTE` | lab firmware boot only, no workload qualification |
| 4 | Second concurrent guest on the other node | both guests boot; per-node accounting correct; no cross-node interference | 2 guests, not a density test |
| 5 | Volume lifecycle on the local class | `chvctl volume create/list/delete`; attach/detach through the merged `POST /v1/volumes/mutate` requests the UI uses, recording `Attached`/`Detached`, artifact path and lease release | local class only; no NFS lifecycle (E07); no `chvctl` attach/detach verb — recorded as a CLI gap |
| 6 | Network attach and guest console network stage | tap/bridge realized on the target node, guest network stage reached | no external reachability or fabric claim (E03) |
| 7 | Failure: one agent node offline | placement excludes it, `schedulable=false`, queued work fails cleanly, recovery after restart | not an HA/blackout-SLO test |
| 8 | Failure: control-plane restart mid-session | agents reconnect without re-enrollment; generations unchanged | single restart, not a rolling upgrade |
| 9 | Failure: agent restart mid-guest | guest survives, console resumption recorded | no live-VM recovery claim beyond observation |
| 10 | Live-migration preflight refusals | for each attempted request, record the typed refusal and the missing prerequisite it names; E09 legs recorded as gaps (node2 `[migration].signing_secret_file`, shared-storage cell) | **no migration is executed**; this is not full E09 preflight coverage (shared storage and signing absent), E09 owns it |
| 11 | Fabric/network extension | recorded as a **gap**: nwd's fabric provider is disabled in the packaged config (#480 fabric leg; E03/E07/E08 owners) | no fabric testing at all |
| 12 | Evidence hygiene | no VMs/leases left behind; stale runtime records converge (#1070); disk and runtime-dir state captured | — |

Deliverable: `docs/evidence/cluster-1.0/<date>-480-partial-smoke.md` with the
matrix, exact commands, captured output, gaps, and non-claims, plus an INDEX
row. Lab-only; no `MULTI-HOST-VERIFIED`, no qualification.

### 4.1 What this lane does not close (and #480 must keep)

1. **E07 NFS class:** the agent `[storage.nfs]` config carries only
   `enabled = true` and `mount_path = /mnt/chv-shared` with no server/export
   contract, and nothing is mounted on the lab. Needs design plus the lease
   race and witness legs before any NFS volume lifecycle row can exist.
2. **E08 volume migration:** blocked by #893. There is no `chvctl`/BFF
   offline-volume migration verb or preflight today, so §4 row 10 cannot
   include it.
3. **E09 live migration:** node2 has no `[migration].signing_secret_file` and
   the lab has no shared-storage cell; only the refusal matrix is observable.
4. **Network continuity across migration** and **fabric extension across
   distant nodes:** no product path to exercise; E03 owns VLAN, the fabric
   provider is disabled in the packaged config.
5. **Failure legs #480 names but this lane omits:** storage disconnect during
   a copy, cancel-mid-operation, second writer, 5-node, host reboot/power cut
   (#1059), and long-run soak.

#480 stays open with this list; closing it requires those lanes, each with its
own evidence.

## 5. Out of scope / deferred

- Stable `v0.4.0` tagging, the real-KVM exact-tag lane, the GitHub Actions
  fresh-host lane, the support matrix, and Stage C — unchanged blockers.
- #974 (post-stable, Option A design recorded), #1024 (post-stable),
  #1028 (post-stable), E10–E13, #186.
- E07's full lease-race/witness lane, E08 volume migration, and E09 live
  migration: Stage 2.2 exercises no migration at all (§4.1). #480 stays open.
- No bare-metal, HA, blackout-SLO, 5-node, or performance claim.

## 6. Execution protocol

1. Plan PR first (this document); review to `NO FINDINGS`, merge with the
   verified cycle.
2. One issue per worktree/branch; implementation subagent produces code +
   tests + targeted validation, commits signed, pushes, opens the PR.
3. Review subagents check correctness, failure modes, test quality, claim
   accuracy; findings are fixed or deferred with a filed issue; repeat until
   `NO FINDINGS`.
4. CI green, then merge via `/tmp/opencode/merge-pr.sh` (bypass actor,
   `--admin --merge`, tree equals the pre-merge `merge-tree`, ruleset
   restored). No external approvals are requested; admin bypass is the
   documented path for same-account PRs.
5. Comment each issue with the merge commit and verification; close when the
   acceptance criteria are met.
6. Stage 2.2 runs after all three merges, from a package build of the merged
   `main`.

## 7. Validation ladder

```bash
cargo check -p <affected>
cargo nextest run -p <affected> --no-fail-fast
cargo clippy -p <affected> --all-targets -- -D warnings
# repository gate before merge
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
# packaging/systemd changes
python3 -m pytest tests/test_cellhv_core_packaging.py -q
# seed changes
cloud-init schema --config-file <generated user-data>
```

## 8. Completion criteria

- #1066, #1070, #1071 closed with merged fixes, tests, and lab verification.
- `main` passes the workspace gate and the packaging tests.
- The partial #480 smoke evidence document is merged with a complete
  pass/fail/gap matrix, and the issue is left open with §4.1's list.
- The lab is left clean: no VMs, no leases, no residual firewall rules,
  converged runtime state.
- No qualification or production claim is derived from lab evidence.

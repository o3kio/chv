# Phase 1 — defect closure and first test-environment readiness

**Status:** approved for execution (2026-12-14). This plan starts after the
`v0.4.0-rc.19` truth record (#1039). It closes the actionable open defects,
then stands up the first three-node nested-KVM test environment.

**Test environment:** the three nested-KVM lab nodes on this host
(`192.168.122.11/.12/.13`). Every result is **lab evidence**, never a
qualification claim.

## 1. Objective

1. Close the open defect, security, testing, and dependency issues on `main`
   with code, tests, and evidence.
2. Only after those fixes land, run the first test-environment lanes over the
   three-node lab and record results (pass *and* fail) without overclaiming.

## 2. Release consequence (explicit)

Product merges in Phase 1 move `main` past `v0.4.0-rc.19`, so **rc.19 is
superseded as the stable base**. The Stage C window opened on 2026-12-14 is
invalidated; stable `v0.4.0` moves to the `rc.20` line after Phase 1. No
qualification is claimed for rc.19 or rc.20 until the exact-tag real-KVM lane,
the GitHub Actions fresh-host lane, the support matrix, and a fresh 21–30 day
window complete. This plan records that consequence; it does not authorise a
stable tag.

## 3. Scope

### Stage 1.1 — defect and security closure (this plan's first execution)

| Issue | Pri | Work | Independence |
|---|---|---|---|
| #1036 | p1 | A create whose desired power state is `Running` must journal and execute the boot step before the create is reported `Succeeded`; otherwise create lands `Stopped` and the API never claims `Running`. | Boot path (`chv-webui-bff`, `chv-agent-core`, `chv-agent-runtime-ch`) |
| #1035 | p2 | Retry enrollment with bounded backoff while a bootstrap token exists, re-attempt on connectivity restore, and make `deploy.sh` wait for the CP gRPC listener on `127.0.0.1:8443`. | `cmd/chv-agent`, qual `deploy.sh` |
| #1037 | p2 | Install/refresh `chvctl` in the all-in-one tarball path; assert it in the fresh-host `install-tarball` leg. | `scripts/install.sh`, qual lane, packaging tests |
| #1038 | p2 | Fix the cosmetic per-leg `grep` in `fresh-host.sh` (read the copied evidence transcript). | qual `fresh-host.sh` |
| #1033 | p1 | Move `CHV_QUAL_ROOT` out of the `chv`-writable tree, stage/execute root-run artifacts from a root-owned tree, use root-only temp files for downloads, and add writable-ancestor invariants. | qual scripts + workflow + runner docs |

### Stage 1.2 — boot liveness (after #1036)

| Issue | Pri | Work |
|---|---|---|
| #1032 | p1 | Define the boot-liveness policy, add a typed boot failure, reject/flag BIOS-only images on the firmware path, account for unchecked `/root/CLOUDHV.fd`, and state the watchdog default. |

### Stage 1.3 — first test environment (after Stage 1.1/1.2)

W0 lab refresh and the first lanes from the post-rc.18 plan, in dependency
order: E01 package-installed 3-node, E07 3-node NFS, E04 snapshot/clone,
E03 3-node VLAN, E08 + #893, E09 3-node migration, then the #480 matrix.
Core-managed gaps that block a lane are fixed before that lane runs; a lane is
never reported as passing on legacy-mode evidence when the default is
core-managed.

## 4. Out of scope / deferred

- **#974** never-materialised boot-volume row reclamation: the scoping pass
  showed the remaining half is not a local store change. Core-managed nodes
  have no `DeleteVolume` kind in the Core journal and the agent refuses
  `delete_volume` under Core authority, so a CP-journaled `DeleteVolume`
  terminalizes `Unsupported` and leaves a `Deleting` row with the artifact
  still on the host. The only "never materialised" predicate (`Pending` + no
  observed row) does not prove the dispatch never reached the node, so a blind
  row/artifact delete could destroy a partially materialised disk. The product
  decision is recorded on the issue: Option A (tombstone + atomically journal
  `DeleteVolume`) is the future legacy-path design; core-managed needs a
  Core-owned volume-destroy path first. Post-stable, keeps #792 retention.
- **#1024** `serde-saphyr` 3.x migration: its own acceptance makes it a
  deliberate post-`v0.4.0` change, and it alters the pinned YAML/numeric
  contract. Bundling a parser-contract change into the cycle that must produce
  the stable tag adds release risk without closing a defect. It stays open and
  is scheduled after stable; the Dependabot 3.x ignore rule stays until then.
- **#1028** dedicated `chv-stord` user: a privileged permission-contract
  change, explicitly post-stable. Do not bundle it with Phase 1 defects.
- **#186** VMware assessment/import: backlog enhancement, non-blocking.
- **E10–E13** (#872–#875): rolling upgrade, backup, HA, scale/chaos/field.
- **Stable `v0.4.0` tagging**: not part of Phase 1.
- No bare-metal, HA, blackout-SLO, 5-node, or performance claim.

## 5. Execution protocol

1. One issue per worktree/branch; do not edit another issue's files.
2. Implementation subagent: code + tests + targeted validation, then commit
   (signed), push, open a PR, and report the PR number and checks.
3. Review subagent: correctness, security, failure modes, test quality, and
   claim accuracy. Fix or explicitly defer every finding; repeat until none.
4. Merge with the verified cycle (`/tmp/opencode/merge-pr.sh`: bypass actor,
   `--admin --merge`, tree equals pre-merge `merge-tree`, ruleset restored).
5. Comment the issue with the commit/evidence; close only when the acceptance
   criteria are met.
6. Update `docs/release/current-status.md` when the first product merge
   supersedes rc.19, and record the new RC line when it is cut.

## 6. Validation ladder

Targeted first, then the repository gate before merge:

```bash
cargo check -p <affected>
cargo nextest run -p <affected> --no-fail-fast
cargo clippy -p <affected> --all-targets -- -D warnings
# final gate for the touched surface
cargo nextest run --workspace --no-fail-fast
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
# UI only when UI files change
cd ui && npm run build
```

Script-only issues also run `bash -n`, `shellcheck -S warning`, and the
relevant `tests/test_*.py` suite. The PR's GitHub checks are the final gate.

## 7. Completion criteria

- Every Stage 1.1/1.2 issue is closed or has an explicit, agreed deferral with
  a filed issue.
- `main` passes the workspace checks.
- The lab is on the post-Phase-1 build and the first lanes are recorded in
  `docs/evidence/cluster-1.0/` with commands, failures, and non-claims.
- No qualification or production claim is derived from local/container/lab
  evidence.

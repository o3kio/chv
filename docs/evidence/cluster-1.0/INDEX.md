# cluster-1.0 evidence index

> **Maintainer qualification ruling (2026-12-22):** the project's truth is the
> nested-virtualization test substrate on the current host. When a test runs
> there without problems, hardware/bare-metal behavior is assumed equivalent;
> separate bare-metal lanes and the #1059 reboot/power-cut legs are waived.
> Existing records still truthfully identify their nested-KVM environment. See
> [`docs/specs/cluster/cluster-qualification-spec.md`](../../specs/cluster/cluster-qualification-spec.md) §5.

This directory holds the verification evidence for the `cluster-1.0` program.
An epic is **not** complete because code merged: it is complete when the rows
below have an evidence file with reproducible commands and captured results.

**No capability claim.** Until E13 records the qualification pack, no document,
UI string, or release note may describe the cluster as production-capable.

**Current tier truth and E13 scope (2026-12-30):** Single-host remains the only
qualified deployment profile; multi-host is `[CODE-SUPPORTED, UNQUALIFIED]`;
candidate `v0.4.0-rc.23` is unqualified; E13 is not started and no
`E13-qualification.md` evidence pack exists. `#1246` remains on pinned v53.0
with visible advisory exposure and only r4 leg/harness + adapter/runtime TLS
tiers plus 2026-12-30 partial lab evidence; no pin move, advisory closure, or
full-stack production-default TLS qualification is claimed. See
[E13 tiered qualification scope and exclusions](#e13-tiered-qualification-scope-and-exclusions-2026-12-30)
below.

## Evidence rule

Each file records:

1. the commit/version under test and the environment (bare metal, nested KVM,
   container — labelled honestly);
2. the exact command or scenario, including seed/config inputs;
3. the observed result, with the failing lines included when a negative test is
   the point;
4. what was **not** run, and which lane owns it.

A container leg or several processes on one kernel never counts as
`MULTI-HOST-VERIFIED` (ADR-029 qualification gates).

## Required evidence by epic

| Epic | Evidence file | Required content | Lane |
|---|---|---|---|
| E00 | [`E00-scaffolding.md`](E00-scaffolding.md) | flag matrix (all default off), topology refusal matrix, package dependency split, contract/ADR index | unit + package build |
| E01 | [`E01-transport.md`](E01-transport.md) | enroll → inventory → rotate → revoke; revoked reconnect refused; endpoint generation eviction; CP restart mid-session; one-node partition; node reboot | 3-node and 5-node nested-KVM lane; bare-metal requirement waived by the 2026-12-22 ruling |
| E02 | `E02-node-lifecycle.md` | explicit placement, drain block/allow-stop, maintenance, removal tombstone, console routing | 3-node KVM |
| E03 | `E03-vlan-networking.md` | same VLAN realized on all nodes, untagged tap, cross-host ping, MTU mismatch refusal, no wrong-bridge tap | 3-node and 5-node KVM |
| E04 | [`E04-snapshot-clone.md`](E04-snapshot-clone.md) | stopped/running snapshot, clone, agent restart mid-copy, no second writer | 3-node and 5-node KVM (partial: stopped snapshot + clone on node1 and node3 at `1d9f56a5`; node3 artifacts were absent on node1 — cross-node attach/denial not exercised; #938 live re-checked on the `SnapshotVolume`/`CloneVolume` path — CP reports `Failed/SNAPSHOT_IN_USE` and terminal success truthfully, `SnapshotVm` not run; `snapshot_op` retention polled on one failing copy; ENOSPC→`RESOURCE_EXHAUSTED` observed (#939); 30 s stord copy deadline (#955) and its full-size `.part` leak (#956) observed. Not run: running-VM snapshot, agent restart mid-copy, second-writer/`ESTALE`, 5-node) |
| E05 | `E05-inventory-placement.md` | tie-break determinism, unsatisfiable refusal, stale generation, anti-affinity | 3-node and 5-node KVM |
| E06 | `E06-observability.md` | scrape output, canonical metric/label sets, stale evidence → `Unknown`, alert firing | CP + 3-node and 5-node KVM |
| E07 | [`E07-nfs-class.md`](E07-nfs-class.md) | mount validation, raw lifecycle, lease acquire/renew/release/steal, witness crash recovery | 3-node KVM + NFS server (partial: three-host nested-KVM lane at `1d9f56a5` — legacy create/delete, core-managed attach/detach, shared marker and witness; no acquire race or cross-host attach; filed defects #949/#950/#951, plus the zero-fsid export-identity limitation tracked with #893) |
| E08 | [`E08-volume-migration.md`](E08-volume-migration.md) | offline local→NFS copy, checksum, rollback, lease handoff | 3-node KVM + NFS server |
| E09 | `E09-live-migration.md` | preflight refusal matrix, cutover, measured blackout, activation failure, split-VM prevention, no source resume | 3-node and 5-node KVM + NFS |
| E10 | `E10-rolling-upgrade.md` | N-1 lane with real binaries, drain/evacuate, abort, stop-based bootstrap | 3-node and 5-node KVM |
| E11 | `E11-backup-restore.md` | pause-window, manifest/checksums/`fsck -n`, `Uploaded→Verified→RestoreValidated`, restore drill | 3-node KVM + NFS/S3 |
| E12 | [`E12-ha-lite.md`](../../plans/epics/cluster-1.0/E12-ha-lite.md) | **Superseded by ADR-051/E14** — historical only: quorum loss, confirmed IPMI/Redfish fence, restart after fence, split-brain refusal, no fencing = no HA | not an active lane; retained for history |
| E13 | `E13-qualification.md` (not yet created; no evidence pack exists) | scale (40–100 VMs), soak, chaos, security, support matrix, field sign-off, CP replication/promotion/RustFS/UI qualification per qualification-spec `R1`–`R11` (mapping to ADR-051 gates 1–11 plus its gate-12 evidence record) only when required dependency epics qualify or are explicitly excluded; see scope/exclusions below | 3-node and 5-node nested-KVM on current host (bare-metal lanes waived by the 2026-12-22 ruling) |
| E14 | [`E14-control-plane-replication.md`](../../plans/epics/cluster-1.0/E14-control-plane-replication.md) (prospective evidence file; evidence pending) | verified snapshot/bundle/key hierarchy, commit-ordered stream + durable peer ack, restart resets to `syncing`, gap/checksum fail-closed `restore_required`, peer offline/retention new generation, optional/required S3 against RustFS, TLS refusal, fenced `adopt --new-instance` epoch/instance/trust update, truthful WebUI states; no automatic failover | 2-host active-passive pair (3/5-node for cluster interactions), RustFS test target; nested-KVM on current host (bare-metal requirement waived by the 2026-12-22 ruling) |

E12 HA-lite is superseded and is **not** an active evidence requirement; its
historical row and `E12-nested-lab.md` file are retained for history. E14 is
design-only until its evidence file exists, and no CP replication/promotion
claim is made before E14 and E13 qualification evidence is reviewed.

## E13 tiered qualification scope and exclusions (2026-12-30)

**No qualification claim.** E13 is not started as a terminal qualification
gate; no `E13-qualification.md` evidence pack exists. Scope authority:
[E13 epic](../../plans/epics/cluster-1.0/E13-hardening-and-qualification.md)
§2/§5 and the [qualification spec](../../specs/cluster/cluster-qualification-spec.md)
§5.1.

### Current implementation/evidence tiers vs unqualified claims

| Area | Current implementation/evidence tier | Claim status |
|---|---|---|
| Single-host | Existing single-host `[QUALIFIED — KVM-VERIFIED]` lineage; stable `v0.3.0`; candidate `v0.4.0-rc.23` published and unqualified (Stage C open, day 1 recorded) | Single-host remains the only qualified/supported deployment profile; no new E13 claim. |
| Multi-host / cluster-1.0 | Code-supported; existing nested-KVM lab/partial records: E01 (3/5-node transport), E04 (partial 3-node snapshot/clone), E07 (two-/three-host NFS), E09 (two-node legacy NFS shared-storage live-migration lab), E12 nested-lab infrastructure, and dated lab smokes; E02/E05/E06/E08 are local/unit/contract only. No repeatable 3/5-node matrix, soak, chaos, security, or field pack. | `[CODE-SUPPORTED, UNQUALIFIED]`; no `[MULTI-HOST-VERIFIED]`, field, HA, scale, or production claim. |
| E13 | Not started; no `E13-qualification.md` evidence pack | No `[FIELD-QUALIFIED]` or terminal qualification claim. |
| `#1246` | Pinned Cloud Hypervisor v53.0 with two high-severity advisories visible (`GHSA-3r3x-6hgg-2m38`; `GHSA-v7p5-939x-236r` / `CVE-2026-149223`); r4 six-leg passed at leg/harness tier; root/non-root adapter/runtime TLS tier; 2026-12-30 historical partial lab evidence only ([PR #1374](https://github.com/o3kio/chv/pull/1374), merged to `main` as `2a24e669`: unmanaged direct-CH D-CL7 cross-host TLS migration PASS with 47,136 parsed TLS records, zero plaintext/canary hits, guest continuity/346 heartbeats; wrong-CA and live CP `MIGRATION_NETWORK_UNISOLATED` refusals captured; restart-triggered rotation/advertise-inventory ordering observed; full-stack Core-managed shared-storage attempt blocked pre-send by two baseline `93c7afe9` defects fixed later by `#1380`). On 2027-01-01, PR `#1428` merged the [Q1/W1.3 evidence](../migration-tls-q1-qualification-1efaf7d0.md) on `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS; `#1396` closed 2027-01-01; `#1427` fixed clean-install CP-role firmware provisioning. | Not qualified at full L1; W1.3/Q1 pending G1 approver dispositions, G2 review/security acceptance, advisory-discharge plan §5 exit criteria disposition, G3 maintainer approval, and D1; no pin move, advisory closure, or `#1262` adoption. |

### E13 scope and exclusions

- **Included only when prerequisites/evidence exist:** the implemented cluster
  baseline and applicable qualification-spec scenarios, capped at the evidenced
  tier (nested-KVM on the current host per the 2026-12-22 ruling, recorded
  truthfully).
- **Existing E09 lab evidence caveat:** the
  [E09 live-migration lab record](E09-live-migration.md) is a two-node
  nested-KVM NFS shared-storage legacy-authority lane; it is not the repeatable
  3/5-node matrix or a Core-managed live-migration qualification.
- **Explicit exclusions:** E12 HA-lite is superseded by ADR-051/E14 and is
  historical only; E03 (`#865`) is deferred pending the 3/5-node uplink lab;
  E11 (`#873`) is route-fenced; E10 (`#872`) waits for qualified E09; E14
  (`#1112`) is gated behind E09 M4 and E11 key-separation gates.
- **Required dependency epics:** `#866` (E04), `#869` (E07), `#870` (E08),
  `#871` (E09), `#872` (E10), `#873` (E11), `#1112` (E14), and `#1246`; `#865`
  (E03) is explicitly deferred. E13 cannot pass while a required epic remains
  unqualified unless its capability is explicitly excluded from the claim.
- **Migration heads:** Core `0020_iso_media_boot_order_operations.sql` and CP
  `0120_volume_attachment_identity.sql`; next free slots are Core `0021` and CP
  `0121`. No E13 migration is expected.
- **References:** [Wave 9 maintainer decisions](../../plans/2026-12-29-wave9-maintainer-decisions.md)
  §4.3; [v53.0 advisory-discharge plan](../../plans/2026-12-29-1246-v53-advisory-discharge-plan.md);
  [fixed-baseline r4 evidence](../vmm-requalification/v54.2-restart-syscall-patched-requal-r4/README.md);
  [PR #1374](https://github.com/o3kio/chv/pull/1374) (branch `evidence/1246-live-lab-20261230`, commit `4ce01b58`; merged to `main` as `2a24e669`; 2026-12-30 lab plan/record).

## Lab infrastructure evidence (not epic completion)

These files support the cluster labs but do not complete an epic or a
qualification lane.

| File | Content | Lane |
|---|---|---|
| [`E12-nested-lab.md`](E12-nested-lab.md) | three nested L2 nodes on dedicated management/storage/migration networks, host SSH, nested `svm` + `KVM_CREATE_VM`, an L3 CHV guest boot proof, a managed tenant VM booting through the lifecycle path to a login prompt (tenant data plane still policy-gated), and `0.4.0` package install / single-host enrollment status | lab-only |
| [`2026-12-15-phase1-three-node-refresh.md`](2026-12-15-phase1-three-node-refresh.md) | three-node refresh at `ab3230e5`: snapshot.9 package upgrade and state preservation, node1/node3 lifecycle smoke, a real guest boot on node1, the node3 create that falsely reported `BOOT_DID_NOT_EXECUTE` after 15.082 s (#1064), the permanent-`NOT_FOUND` reconnect churn (#1065), #974 retention/artifact measurements, and the #1066 agent-node control-plane restart loop with its drop-in workaround | lab-only |
| [`2026-12-15-snapshot10-1064-1065-verification.md`](2026-12-15-snapshot10-1064-1065-verification.md) | snapshot.10 re-check at `e3302e15` on the failure host: a node3 create with the default boot-liveness window succeeds (27.100 s including 13.4 s pre-boot materialisation) with kernel banner, `Hypervisor detected: KVM` and cloud-init output, stop/start at 7.763 s/5.592 s, and #1065's journal change from 12 drop+contact-lost pairs to 12 drops/0 contact lost/0 restored; the stale-record warning residual is #1070 | lab-only |
| [`2026-12-13-first-test-environment.md`](2026-12-13-first-test-environment.md) | first test-environment run at `44b9a837`: pre-run cleanup, #970/#969/#968/#967 rechecks, #978/#979/#974/#972 checks, core lifecycle / volume / nfs / BFF restore; typed legacy refusals, single-dispatch target discard, unique+monotonic generations and the durable-floor term observed; #974, #990 and #969 reproduced; new defects #1001–#1005; guest boot through the create path **not** demonstrated (#1002); §11 (2026-12-14) re-verifies the seven defect-fix merges at `fc478869`/`dacc2484`: D1/D2/D5 pass, D3 files #1015, D7 reclaim fixed by #1014/PR #1016 and re-verified (clean probe, publish-file/class negatives, unconfirmed refusal, id-reuse re-clone), D8 clean after capacity cleanup; #1017 filed; §12 (2026-12-14) re-verifies the #1015/#1017 fixes at `c301b30f`/`29bca429`: a core-managed failed create releases its never-materialised boot volume in the correction transaction (#1015), the #1005 legacy release is unchanged, the reclaim audit row names the reclaimed volume and the minted `ReclaimCloneTarget` operation on success and the volume subject on 404 (#1017), and D8 is clean; #1023 filed for the raw authority-flip delete trap; §13 (2026-12-14) records the #1030 firmware pin at `8e5efaef` and re-runs #1002: the Cloud Hypervisor edk2 UEFI firmware boots the stock Ubuntu cloud image through CreateVm/StartVm on node3 (guest userspace, cloud-init, boot-disk writes), and the #974 freeze-without keeps the #1015 Detached release row; installer fresh-host/exact-tag lanes remain unrun and #1032/#1033 are explicitly not proven | lab-only |
| [`2026-12-15-e01-three-node-transport.md`](2026-12-15-e01-three-node-transport.md) | three-node E01 transport lane at `e3302e15` on the package-installed lab: forced rotation with generation `8→9` and serial advance plus dispatch under the new identity, endpoint-generation eviction (`9443→9444→9443`, generations `7→8→9`), two control-plane restarts with no re-enrollment, a host-firewall partition degrading `healthy→suspect→unreachable` with `schedulable=false` and recovery after the lift, a node reboot that keeps the managed identity, and a revocation denying the 14-serial lineage (`peer certificate is revoked`, placement `NODE_NOT_FOUND`) until a one-time-token re-enrollment (`generation 10`, new pair, old serials still denied) restores dispatch; no new defect (§7 also records that the `node-cache-v1.archive` cutover timestamp is stale by design) | lab-only |
| [`2026-12-15-480-partial-smoke.md`](2026-12-15-480-partial-smoke.md) | partial #480 entry smoke lane at `6f7c0d36` (snapshot.11 packages) on the three-node lab: #1066 verified in all three role shapes on the packaged units after removing installer-shadowed `/etc` copies (#1078 filed), #1071 verified with a guest whose console has no `schema.py`/schema-validation warning, #1070's synthetic tombstone path verified (one retirement + one quarantine into `orphaned-vms/<id>-<ts>`, retained in `retired_vm_fragments` after a later restart; the plan's existing `2f44be0b…` orphan leg is *not* demonstrated because the projection no longer carried it); matrix rows 1/2/4/6/7/8/9 pass, row 3 is partial with the #1079 unbounded graceful stop (stop/start needed a manual VMM kill), row 5 is a local-class partial pass with same-node attach/detach through `POST /v1/volumes/mutate`, a core-managed create/delete gap (#1080) and a cross-node attach defect (#1081), row 10 is refusal-only (no migration executed), row 11 a fabric gap and row 12 passes after a disclosed SQL/`rm -rf` cleanup intervention: VM/runtime state clean, no `stage2…` volume rows, and 22 `held` lease rows over 6 non-lane volumes (grouped by volume and state) left untouched, since force-release refuses healthy `held` leases; #480 stays open (§9 lists the unproven legs) | lab-only |
| [`2026-12-19-phase-3-lab-smoke.md`](2026-12-19-phase-3-lab-smoke.md) | Phase-3 nested-lab first smoke at `9f0d0778` (baseline package) and L1 commit `72720d53` (control-plane binary only): baseline create/start/stop/delete lifecycle on node1 with retained console/log evidence and one-shot marker limitation, plus L1 `AddDisk`/`RemoveDevice`/`AddNet`/`ResizeDisk`/`SendGratuitousArp` core-managed refusals returning gRPC `Unimplemented` with direct failed-501 audit rows, no new operation or audit-outbox rows, and run-2 retained metadata shows zero refusal-specific events (run-1 metadata predates that field and total events changed 388→389 from background `StateTransition` activity); direct `grpcurl` only, lifecycle only on node1, artifacts under `/tmp/opencode/lab` are not release evidence; lab-only, #1050 remains OPEN/NO-GO | lab-only |
| [`2026-12-20-phase-4-lab-smoke.md`](2026-12-20-phase-4-lab-smoke.md) | Phase-4 isolated nested-virt entry smoke at merged commit `c290e168`: host preflight and before/after rc.23 isolation (same service PIDs/start times, `/etc/chv`/`/var/lib/chv` mtimes and `eth0`/route unchanged; transparently recorded `/dev/kvm` metadata-timestamp update at lab-node launch), 3/3 lab nodes SSH + nested `svm`/`npt` + `KVM_CREATE_VM`, fresh L3 guest boot under lab Cloud Hypervisor, lab-node-only install of the Phase-4 build with matching hashes/versions, both nodes enrolled `core-managed` with `kvm`/`bridge`/`local`, and node1 lifecycle create/guest boot/stop/start/stop/delete with retained-volume detach plus an invalid 4 GiB create rejection whose control-plane cleanup succeeded while node1 logged a disclosed leaked-handle crash-residual/cleanup warning and retained detached metadata; fabric/storage-migration/live-migration/snapshot-clone and expanded #480 failure matrix not exercised and remain out of lane; raw artifacts under `/tmp/opencode/lab` are lab-only and not release evidence; #1050 remains OPEN/NO-GO | lab-only |

## Cross-references

- Canonical decisions: [`docs/plans/2026-12-08-cluster-canonical-decisions.md`](../../plans/2026-12-08-cluster-canonical-decisions.md)
- Program plan: [`docs/plans/2026-12-08-chv-cluster-live-migration-program.md`](../../plans/2026-12-08-chv-cluster-live-migration-program.md)
- Program brief: [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md)
- Contracts index: [`docs/specs/contracts/README.md`](../../specs/contracts/README.md)
- Epics: [`docs/plans/epics/cluster-1.0/`](../../plans/epics/cluster-1.0/)

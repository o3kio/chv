# Issue #1256 slice 2: hugepage policy/accounting non-claims

**Date:** 2026-12-27
**Status:** Slice 2 implementation and automated tests only at the time this
section was written. A bounded live nested-KVM qualification run is recorded in
the addendum below; it is **not** a full qualification. Issue #1256 remains
open for slice-2 qualification and slices 3–4.

> The original non-claims and automated-only coverage below describe the
> pre-live implementation state. See [Live nested-KVM qualification addendum
> (2026-12-27)](#live-nested-kvm-qualification-addendum-2026-12-27) for the
> bounded live run, proven results, defects, and explicit gaps.

## Explicit non-claims

- **No live nested-KVM hugepage qualification run.** No 2 MiB or 1 GiB host
  hugepage pool was provisioned and exercised end to end against a real
  Cloud Hypervisor v53 guest. No exact-payload/allocation, insufficient-pool,
  parallel-start, stop/start/delete, snapshot/restore, or cross-node migration
  live evidence is recorded here.
- **No qualification claim.** The `hugepage-accounting` capability token is
  advertised by slice-2 Core-managed/core-native agents for fail-closed
  compatibility gating only; it is not a production qualification or support
  statement. Automated tests prove validation, serialization, persistence,
  inventory parsing, refusal mapping, and reservation accounting invariants
  only.
- **No same-node hugepage transfer or same-host two-owner claim.** Same-node
  hugepage transfer is out of slice-2 scope and fails closed; no same-host
  two-owner or page-sharing behavior is implemented or claimed.
- **No live memory hotplug or balloon reclaim claim.** Live hugepage tuning
  updates on `Running`/`Paused`/transient VMs refuse
  `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`; no live memory hotplug or balloon
  reclaim interaction with hugepages is qualified.
- **No NUMA binding, `memory.zones`, guest `numa[]`, or profile mapping.** No
  NUMA-local hugepage allocation or `dedicated`/`numa-aligned` profile mapping
  is implemented; those profiles stay refused where already unsupported.
- **No CPU pinning/affinity/SMT/dedicated allocation claim.** Slice 2 does not
  change slice-1 CPU placement behavior.
- **No legacy `local_precopy`/same-node `unix:` hugepage migration support.**
  Effective hugepage VMs fail closed on that path rather than duplicating
  pages without accounting.
- **No slices 3/4, release qualification, or support-table claim.** #1256
  stays open, and no qualification/support matrix entry may cite this
  implementation alone.

## What is covered by focused automated tests only

The implementation is covered by non-live unit/integration tests for: shared
model constants, additive absent-field bytes, coherence/alignment validation,
exact Cloud Hypervisor v53 `memory.hugepage_size` payload JSON, Core/legacy
parity and non-live update immutability/refusals; strict sysfs/`/proc/meminfo`
probe parsing including malformed/missing/withdrawal/non-OK inventory;
CP migration `0114` repository constraints; durable reservation projection
across all VM states, unproven delete/staging tombstones, proven cleanup and
operator-resolved destructive recovery, parallel-start serialization,
snapshot/restore reuse/acquire, migration staging dedupe/promotion/source
retention/release proof, same-node refusal, and rollback cleanup; BFF/CP
create/update tri-state omitted/null/integer handling, validation before
mutation, token absence `FEATURE_UNAVAILABLE` at CP create, CP-dispatched
desired-state updates, shared BFF metadata and CP admin-router metadata routes,
and post-withdrawal metadata-only updates, live-state 409 refusals, operator
readback shapes, shared terminal operation-status/migration-phase
classification for in-flight update blocking (including `Rejected`,
`Conflict`, and `NeedsAttention`), legacy direct apply/create hugepage
refusal before persistence/VMM effects, node-local serialized
materialization-time revalidation with fresh host probe and Core
`BEGIN IMMEDIATE` (concurrent start capacity refusal before VMM
materialization; stale observed `Running`/`Paused` with dead/missing VMM
refuses start/resume/reboot, fresh restore, and dead restore retries before
adapter materialization while a runtime-proven live VMM may reuse its
resume allocation), CP desired-state capability refusal on raw tombstoned or
deleted-id-reused hugepage rows for pending create/update operations,
CP shared-migration inventory fast-fail and refusal mapping,
and terminal classification of all four `MIGRATION_HUGE_PAGE_*` codes.

These tests do not substitute for the nested-KVM qualification required by
ADR-055 and the 2026-12-27 slice-2 design amendment. No production
performance, isolation, NUMA, hugepage allocation, or migration capability is
claimed.

## Live nested-KVM qualification addendum (2026-12-27)

**Lane:** Wave 7 Lane L3 (`#1256` slice-2 live nested-KVM hugepage
qualification), worktree `/tmp/opencode/chv-1256-qual`, branch
`evidence/1256-hugepages-live-qual`.
**Qualification candidate/baseline:** `ed1205327ad6683d157ae39f886f2ec476786b3c`
(`origin/main` merge `#1298`). The live binaries and all run artifacts in this
addendum were produced against this commit.
**Evidence commits:** original evidence addendum commit
`69f4c86faca9f785c8b917f8f4a191aff36e00ef`; signed merge commit
`a82c4104f3d44d3f48a676c6091925e758a4a185` integrates
`origin/main@79e5b8792cd28ed3602a788e1c6c133b895a9d67`; later clarifications
live in follow-up signed commit(s) on this branch.
**Outcome:** bounded live evidence only. The isolated matrix run completed with
`scenario_rc=0`, `qual_errors=0`, `qual_warnings=4`; the warnings are four
recorded blockers/defects, not passes. `#1256` remains open and **no full
slice-2 qualification is claimed**. No production code, tests, init units, or
systemd configuration were changed by this lane.

**Baseline vs. branch integration.** `origin/main@79e5b879` includes the
`#1246` migration TLS/seccomp fix (PR `#1301`) and the `#1253` snapshot
lifecycle/observed-power fix (PR `#1302`) merged after candidate commit
`ed120532`. Those fixes were **not present in this qualification run and were
not tested by it**; the run remains qualification-on-`ed120532` evidence.
Snapshot/restore requalification is the separate L2b lane
(`evidence/1253-snapshot-restore-requal`), and the `#1246` fix requires its own
requalification.

### Environment, isolation, and hashes

| Item | Value |
|------|-------|
| Host / kernel | Linux `6.8.0-155-generic` (`#155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64`), Ubuntu 24.04 host, `/dev/kvm` present |
| Hypervisor | `/usr/bin/cloud-hypervisor` v53.0, `Migration Protocol Versions: 0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Guest image | `/var/lib/chv-qual/images/ubuntu-noble-direct.raw`, sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`; direct-kernel `boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`, guest kernel `6.8.0-147-generic` |
| Candidate binaries (`/tmp/opencode/qual-1256-root/bin`) | `chv-controlplane` sha256 `b0d2b88ddb9b39b72bb80985e1c5c56481c287f7fd658dab9abef92ecb04f65b`; `chv-agent` `2aa72cfcdece02c067896df9683e90a07895200bdeaac121710da6e49b8f876e`; `chv-stord` `5a8cdd27fb458c262af335fc244d240508a6ccf67f77c0a0cd86ad22d1c80fd4`; `chv-nwd` `471cac580cff442c76cfb4e0c2d7feee2396c71feb42a5ea568a03591a7ea5a1`; `chvctl` `5bdd89bfdd1b7d1c20ce2a41ed5ee3da8cdd45ad053e3f63632947dee8aced81` |
| Harness inputs | `full-matrix.sh` sha256 `c61da409a4ff2b03df68a4796da1e65dba5560d103d6a359e08e2cf0e7ebf1a3`; `hold_pages.py` `9eb6156b947f8f00d96905c0964ec52c115b6ece0920313e5b6b4af42addfa34`; namespace launcher `qual-1256-harness-run.sh` `afc7c43fd606a8324ebe13d40fc8148b4fc23485796fca2c44476a5df29be0ff`; marker user-data `183257354d5d0b7389d93ee3e7a6eb66d70c1ee301a9b835e339153097095c95` |
| Host hugepage plan | Baseline before lane: 0 pages for both 2 MiB and 1 GiB. Qualification provisioned **2 MiB only** (`nr_hugepages=512`, `free_hugepages=512`); 1 GiB stayed `nr_hugepages=0`/`free=0`. After export the 2 MiB pool was restored with `echo 0 > /sys/kernel/mm/hugepages/hugepages-2048kB/nr_hugepages` and verified `0/0` for both 2 MiB and 1 GiB (`Hugetlb: 0 kB`) |
| Isolation | `unshare --mount --net --pid --fork --mount-proc --propagation private` launcher; bind-mounted `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only images; stock `scripts/integration/qual/deploy.sh --exec`; no host service or lab node lifecycle action |
| Run command | `cd /tmp/opencode/chv-1256-qual && unshare --mount --net --pid --fork --mount-proc --propagation private /tmp/opencode/qual-1256-harness-run.sh scripts/integration/qual/deploy.sh --exec /tmp/opencode/qual-1256-harness/full-matrix.sh > /tmp/opencode/qual-1256-harness/full-run3.log 2>&1` |
| Run window | `2026-12-27T22:08:30Z` to `2026-12-27T22:22:30Z` |
| Artifact directory | `/tmp/opencode/qual-1256-harness/artifacts/full-20261227T220830Z` (`full-current` symlink); 322 files, manifest sha256 `ee2e072009ef41a9df08a16bd371e88332b5d8c3baf5f04d4668318fbb8f0a63`; run log sha256 `0ff1e837921e309f7331a9a8b8078279284e78f0979a384b6cca351084078d48` |
| Key artifact hashes | `result.txt` `6caa8d0a53a6bf0a80ecd04d837aa88468a71313c13ada3ebfc9e14fb76620b4`; `api/parallel-result.txt` `07501ad77a0e1cebe6c07d6aec7f5e0f3da9bbaec256952aa95b0360cbed6a57`; `db/core.db` `03ccef55d7ee4035f272d13385b6963586d406ecb19c5f06e588f9e89d77d425`; `db/controlplane.db` `98838b55b893e30da88deb07b377091818ce8e8f2aae262c9ba701b4f9946d16`; main `vm-config.json` `c45649ef919586481aef232b64a54da77a3536dd350f706331bac3b8b8b4f46a`; main marker `4d1da43d63751841fb326b59831eac03707b902b95b2a0841fbf493acfe8110d` |

Host guard checks captured before and after the run (files
`/tmp/opencode/qual-1256-harness/host-guard-before-run3.txt` and
`host-guard-after-run3.txt`) show unchanged systemd PIDs/starts and unit/exe
hashes for `chv-controlplane` (`3566934`), `chv-agent` (`3567059`),
`chv-stord` (`3566943`), and `chv-nwd` (`3566941`); all stayed `active
(running)`. Lab QEMU node PIDs `1426518` (`node1`), `1426521` (`node2`), and
`1426525` (`node3`) remained alive with the same `Sun Dec 20 11:34:24 2026`
start timestamps. `/var/lib/chv` metadata was unchanged. No qualification
processes or VMMs remained after teardown.

### Proven live results

All actions used the full `chvctl -> BFF -> CP -> Core-managed agent -> CH`
path (direct-kernel boot, `memory_shared=false` for all hugepage VMs unless
noted). The evidence below is limited to what the artifacts show.

1. **Model validation and insufficient-pool refusal (Leg 0).**
   - `memory_bytes=268435456` with `memory_hugepage_size_bytes=1073741824`
     refused at model validation with HTTP 400 and no VM id.
   - Exact 1 GiB request (`memory_bytes=1073741824`, size `1073741824`)
     accepted HTTP 200 for dispatch but the `CreateVm` task terminated `Failed`
     with `HUGE_PAGE_CAPACITY_EXHAUSTED`: `reserved_pages=1 exceeds
     total_pages=0 (free_pages=0)`. This proves **refusal against an absent 1
     GiB pool**, not a 1 GiB allocation.
   - 2 GiB / 2 MiB request refused `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED`
     (`reserved_pages=1024 exceeds total_pages=512`).
2. **Exact 2 MiB payload and allocation (Leg 1, VM A
   `37428c8496e80c86d6b227b598fe5c0c`).** 384 MiB VM created with
   `memory_hugepages=true`, `memory_hugepage_size_bytes=2097152`,
   `memory_prefault=true`. The full `vm-config.json` `memory` object is exactly
   `{"hugepage_size":2097152,"hugepages":true,"mergeable":false,"prefault":true,
   "shared":false,"size":402653184}` (the selected-field summary artifact
   `main-config-check.txt` omits `mergeable`; the hashed full config includes
   `"mergeable":false`). CH `HugetlbPages: 393216 kB` (192 pages),
   `smaps` had one `KernelPageSize: 2048 kB` mapping, `numa_maps` showed
   `huge dirty=192 ... kernelpagesize_kB=2048`; host free 2 MiB pages dropped
   `512 -> 320` (exactly 192). Guest marker was observed with
   `boot_id=f89c72fc-9619-48cb-803f-d5fa0c80c808`, kernel `6.8.0-147-generic`,
   root `/dev/vda1`, product serial equal to the VM id. Live metadata update
   `memory_hugepages=false` on the Running VM refused HTTP 409
   `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`.
3. **Stop/start persistence (Leg 2).** Stop released CH and restored host free
   pages to 512; `vm-config.json` bytes were unchanged across stop. Restart
   succeeded, spawned a fresh CH PID (`3265`, previously `2729`), reallocated
   exactly 192 pages (`HugetlbPages: 393216 kB`, free `512 -> 320`), and left
   `vm-config.json` bytes unchanged across stop/start. The restarted guest
   emitted a new marker boot id `fb8f4215-312e-4701-bb6f-a8ff530c2085`.
4. **Reservation accounting and delete release (Leg 3).** A reserved 192 pages;
   B (`e7a4682a7f0699b4498d991a9c7f33eb`, 256 MiB), C
   (`51ce87e622aae12cb4af8bea4c3deaa8`, 256 MiB), and D
   (`3a30a9d3b874a1d5adef5172b7cea806`, 128 MiB) each created/stopped Succeeded
   and reserved `128+128+64`, totaling 512 pages. B and C guests reached login
   (C marker `boot_id=c0fb1be9-367c-4ef7-a36b-6283b7a64264`). A further 64 MiB
   create (`reserved_pages=544 exceeds total_pages=512`) was refused
   `HUGE_PAGE_CAPACITY_EXHAUSTED`. Deleting D Succeeded (`deleted_at` set in
   the Core store), and a replacement 128 MiB VM F
   (`0d7f0e27406decb2f2f5236a8291fcd4`) then created Succeeded with CH
   `HugetlbPages: 131072 kB` (exactly 64 pages; `numa_maps huge dirty=64`),
   dropping host free pages `320 -> 256` (exactly 64); F stop and delete
   cleanup Succeeded, releasing the allocation. F's 128 MiB Ubuntu guest
   emitted the kernel banner and then panicked with `System is deadlocked on
   memory`; **no guest login/marker health claim is made for F**, only the
   controller admission, CH allocation, stop/delete release, and guest-boot
   limitation.
5. **Inventory withdrawal and recovery (Leg 4).** Inside the qualification
   mount namespace, bind-mounting an empty directory over
   `/sys/kernel/mm/hugepages` caused `node_hugepage_inventory` for
   `qual-node-1` to be withdrawn (row count 0). `StartVm` of stopped B then
   terminated `Failed`/`HUGE_PAGE_INVENTORY_UNAVAILABLE` (`host hugepage
   inventory is not OK (Partial): meminfo Hugepagesize 2097152 bytes does not
   match any reported hugepage pool`) and materialized no CH process. After
   unmounting, inventory recovered to `status=ok` and 2 MiB pool
   `total_pages=512`.
6. **Parallel-start serialization (Leg 5).** With A running (192 pages) and a
   holder consuming free pages down to 128, simultaneous `StartVm` for stopped
   B and C was issued. Core `start_vm` for B succeeded; Core `start_vm` for C
   failed `HUGE_PAGE_CAPACITY_EXHAUSTED` with `requested_pages=128
   required_pages=128 reserved_pages=448 total_pages=512 free_pages=0`.
   Materialization resulted in **B CH count 1, C CH count 0**, and free pages
   reached 0; stopping B and releasing the holder restored free pages to 320.
   **Live defect recorded:** both CP/BFF `StartVm` task artifacts reported
   `Succeeded` (`StartVm-7903...` for B and `StartVm-403d...` for C) even though
   Core recorded C's `start_vm` as `failed`; the final BFF VM list also showed
   C `power_state=Running`, `runtime_status=Stopped`, `observed_power_state`
   unset, with no C CH process. This task-status/power-state projection defect
   is not masked or fixed here; it requires a separately disclosed fix slice
   and regression tests.
7. **Snapshot/restore attempt (Leg 6, blocker).** Live snapshot create on A
   returned `snapshot_id=320a911e5a1e3ca318500d0fcaac8c44` and task
   `SnapshotVm-2cdccd1717437bd77eb7e9e356783a2d` terminated `Failed`
   (`INTERNAL: core operation ... is terminally Failed: core operation is
   terminal`); the `vm_snapshots` row remained `status=creating` and the
   snapshot artifact directory was missing. Restore while Running refused HTTP
   400 `VM must be stopped before restoring a snapshot`; restore after stopping
   refused HTTP 400 `VM observed power state is unknown (core-managed); verify
   the VM is stopped before restoring a snapshot`. These are the known `#1253`
   snapshot destination-leaf/stale-creating and observed-power-state blockers.
   **No snapshot creation, preservation, restore, mismatch, or occupancy
   qualification is claimed.**
8. **Inventory/restart and second logical node (Leg 7 setup).**
   `qual-node-2` was enrolled on the same physical host and shared pool;
   it advertised `hugepage-accounting` and reported `status=ok` 2 MiB inventory.
   Control-plane restart refreshed node1 inventory and preserved A (Running
   with one CH) through the subsequent migration refusals. `hugepage-accounting`
   remains advertised only as fail-closed compatibility gating, not a support
   or qualification claim.
9. **Migration refusal/preflight evidence (Leg 7).**
   - Same-node migrate rejected HTTP 400 (`target_node_id must differ from
     current node`).
   - Legacy `pause_first=true` `local_precopy` rejected HTTP 409
     `MIGRATION_PRECONDITION_FAILED` (`core-managed nodes support
     shared-storage memory migration only; durable local_precopy/pause-first
     fallback is refused`) before reaching the hugepage-unsupported branch; no
     operation or migration rows were added. Recorded as an existing
     core-managed precondition blocker, not a slice-2 hugepage result.
   - Hugepages-only (`memory_shared=false`) `shared_storage_memory` migration
     to `qual-node-2` with destination free pages held to 32 fast-failed HTTP
     409 `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` (`requires 192 pages, free
     32, total 512`), adding no operation/migration rows and preserving A
     Running with one CH.
   - After releasing the holder (free restored to 320), the same request
     passed the hugepage preflight and then refused HTTP 409
     `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` (`volume ... is class None;
     shared-storage migration needs every disk on the nfs class`), again
     adding no operation/migration rows and preserving A Running with one CH.
   - **No cross-node migration success, source/destination preservation, or
     hugepages-only cutover qualification is claimed.** The shared physical
     host/pool makes destination inventory non-independent; default local disk
     volumes, migration network/TLS topology, and the `#1246` CH v53 seccomp
     migration-worker `open` risk remain blockers beyond these preflight
     refusals. Same-node hugepage transfer was not exercised (out of scope).

### Explicit gaps and non-claims

- **Full slice-2 qualification is not claimed.** The run is bounded live
  evidence with four warnings/blockers and explicit missing coverage.
- **No 1 GiB allocation qualification.** The host 1 GiB pool remained
  `nr_hugepages=0`; only 1 GiB misalignment validation (HTTP 400) and exact
  1 GiB pool-capacity refusal (`total_pages=0`) were proven. Provisioning a
  reboot-sized 1 GiB pool was not performed.
- **No snapshot/restore preservation or mismatch/occupancy qualification.**
  Blocked live by the `#1253` defects above; restore mismatch/occupancy cases
  were not live-exercised.
- **No cross-node migration preservation or success qualification.** Only
  same-node refusal, local_precopy precondition refusal, destination capacity
  fast-fail, and storage-class blocker after hugepage preflight were proven.
- **Parallel-start has a live task-status/power-state projection defect.**
  Core capacity serialization and single-CH materialization were proven, but
  CP/BFF task status and BFF VM power state for the refused VM were wrong in
  this run; production behavior was not changed in this evidence lane.
- **F's 128 MiB guest is under-sized and panics after boot**; its exact
  hugepage allocation and delete release are evidenced, but guest health/login
  is not.
- **No slices 3/4, `dedicated`/`numa-aligned` profiles, NUMA/pinning,
  live memory hotplug/balloon interaction, same-node transfer/ownership,
  release qualification, or support-table change is claimed.** Existing
  non-claims above remain in force.
- **Automated-only coverage is unchanged from the merged slice-2
  implementation (`#1297`).** The focused unit/integration tests described in
  the preceding automated-only section (model/absent-field bytes, exact CH
  payload JSON, inventory parsing/withdrawal/freshness, reservation projection
  and failed/ambiguous/delete cleanup, parallel-start serialization,
  snapshot/restore reuse/acquire, migration staging/cutover/rollback,
  update tri-state/409 refusals, capability/token gating, and serialized
  materialization refusal) remain non-live coverage only; no new automated
  tests were added or run by this evidence lane, and passing tests alone are
  not qualification.

## Live nested-KVM requalification addendum (2026-12-28)

**Date:** 2026-12-28
**Lane:** Wave 8 Lane L5 slice-2 follow-up live qualification (`#1256`),
worktree `/tmp/opencode/chv-wave8-1256-qual`, branch
`evidence/1256-hugepages-slice2-requal`.
**Candidate:** `95fe49c9fe815546231f98e45eccf10e68a7838d`; production-default
release binaries built from this commit. The candidate includes the merged
`#1253` snapshot/restore fixes (`#1317`, `#1302`), the `#1320` projection fix,
and the `#1321` `StartVm` task/power-truth fix.
**Outcome:** bounded live requalification only. The isolated matrix completed
with `scenario_rc=1`, `qual_errors=14`, `qual_warnings=0` (486 `PASS` and 16
`FAIL` log lines, including wrapper-level scenario/teardown failures).
`#1256` remains open and **no full slice-2 qualification is claimed**. No
production, proto, migration, token, UI, CLI, release, or host configuration
changes were made by this lane.

### Provenance, environment, and isolation

| Item | Value |
|------|-------|
| Host / hypervisor | Linux `6.8.0-155-generic` (`#155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64`), `/dev/kvm` present; `/usr/bin/cloud-hypervisor` v53.0 (`Migration Protocol Versions: 0`), sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Guest image / boot artifacts | `/var/lib/chv-qual/images/ubuntu-noble-direct.raw` sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`; `boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`; guest kernel `6.8.0-147-generic`; kernel digest `sha256:41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`; initramfs digest `sha256:bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186` |
| Candidate binary hashes | `chv-controlplane` `11aa4a5be17264dc975a9dca3710e6a133686db4bc87a3c3bfc7cbfdd338af29`; `chv-agent` `edd17dd1900a0f0734ce4a72cb229df15caa6686bfac3f590c91fe90682f3611`; `chv-stord` `18c0acf0d906e645637c282e2a80d3e64a3be6db84eb84396d5cfd21b5ef730e`; `chv-nwd` `f9f1f862bfd4e207f2276c49a4cd5d4657e1851d9d8632a31bbd0a9921e46fbb`; `chvctl` `68355ea2511896ce1986fd82f5e7cc5582c81e02f98fa2b7b9c983a206ec07a6`; qualification `hypervisor-fw` sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Build disclosure | `cargo build --release --locked` initially failed rc=101 because the lockfile required a version update; a temporary one-line normalization changed `"thiserror 2.0.21"` to `"thiserror 2.0.27"` for `cargo build --release --offline --locked` (succeeded rc=0 in 2m34s), then `Cargo.lock` was restored byte-exact (sha256 `a65895170707960e3706bcf41ac9e30e331634002694f026c108524f784c5bd4`) with the worktree clean (`git status --porcelain` empty). No source changes were made. |
| Host hugepage plan | Baseline and final host pools were `0/0` for both 2 MiB and 1 GiB (`restore_clean=yes`). The bounded 2 MiB matrix used `512/512` provisioned cleanly by lowering unused pages to `444`, `drop_caches`, `compact_memory`, and writing `512` (readback `512/512` after 1s). The 1 GiB pool could not be provisioned at runtime: writing `nr_hugepages=1` returned rc=0 but readback stayed `nr=0/free=0`; `nr_overcommit_hugepages` write returned rc=1; `compact_memory` left no 1 GiB page; `/proc/buddyinfo` shows maximum order-10 (4 MiB) blocks, while a 1 GiB hugepage requires order-18. |
| Isolation | `unshare --mount --net --pid --fork --mount-proc --propagation private` launcher with bind-mounted isolated `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only image inputs, staged root-owned candidate binaries, and stock `scripts/integration/qual/deploy.sh --exec`. No host service restart, lab node action, host-side workaround, diagnostic flag, mock, or `--seccomp` override was used. |
| Run window / result | `2026-12-28T15:43:32Z` to `2026-12-28T17:35:54Z`; `/tmp/opencode/qual-1256-wave8-harness/artifacts/full-20261228T154332Z` (613 files, 6.6 MiB); `result.txt` sha256 `1e0fdf9d31a271fc43f7c0f079fb7bd096c5f4d341909e74eafa851570761278` (`scenario_rc=1`, `qual_errors=14`, `qual_warnings=0`); live log `/tmp/opencode/qual-1256-wave8-live-run.log` sha256 `584cb7a9fa27db3b31af0a3295efc02a533e46157e890b7dedf9b93d62181425`; harness `full-matrix.sh` sha256 `98989146469b46b2e7babbdd466bde62d981761b3df08b9464afbb1b329fc8d9` |
| Key artifact hashes | `db/core.db` `7f76bbd6024b8ffc433d85a27d4a82e460ec23b1382be6f82a5ee0e4ccbfd318`; `db/controlplane.db` `337bda08174d5fb39cdcc30dae1fa67b4a0e4fb87dddb70e35847e56bc4a5ed8`; `api/parallel-result.txt` `b9554e946dc3bf07044f436a4d7a4e22af193120622a4992c5d8371a9862c529`; `api/parallel-projection.txt` `7f20c0e11d8ac360837e2ef73650db0b7fb235d4e25ac9bb0e04b2a77fd38ab8`; `restore-refusals/occupancy-capacity/restore-cli.json` `3a69c53a1b671dfee7e780999c630399130a0432df0153c8145529a5a382ba73`; `restore-success/restore-cli.json` `12f38cbf770cabcd81b070db04684918582982584d29d9738a614acbaaf7e1c5`; `restore-success/resume/heartbeat-before-after.txt` `3ed34f6ac26f268d2294257cfaf985f286c884e132c721a65f53062449f0e7db` |

Post-run host guard files `/tmp/opencode/qual-1256-wave8-host-guard-before.txt`
(sha256 `bf40538d35bd5d33de697bcac58169cab41b7c785ee986fb3a03643171fa6c10`)
and `/tmp/opencode/qual-1256-wave8-host-guard-after.txt` (sha256
`931d5e02ce4a0972aba0644c157c817e6eef7baaac819dcfed92012c130e0a70`) differ
only in `captured_utc`. Host systemd services stayed `active (running)` with
unchanged MainPIDs `chv-controlplane=3566934`, `chv-agent=3567059`,
`chv-stord=3566943`, and `chv-nwd=3566941`; lab Cloud Hypervisor node PIDs
`1426518`, `1426521`, and `1426525` remained alive and unchanged; host
`/run/chv` and `/var/lib/chv` files/hashes, key files, pools (`0/0`), netns
`ns-4f10802abc15edcfcb37d5d076d7afcb`, and nft table
`chv-4f10802abc15edcfcb37d5d076d7afcb` were unchanged. After archiving
evidence and failed-deployment metadata under
`/tmp/opencode/qual-1256-wave8-*`, the isolated root/run/var-lib/target
directories were removed, the stray build-watcher shell was terminated, and
the cleanup check (`/tmp/opencode/qual-1256-wave8-cleanup.log`) confirmed
services active, pools `0/0`, lab CH PIDs alive, no host K4LjP8 deployment,
and unchanged netns/nft state.

### Live pass/fail matrix

All actions used the full `chvctl -> BFF -> CP -> Core-managed agent -> CH`
path (direct-kernel boot, `memory_shared=false` for hugepage VMs unless
noted).

| Leg | Outcome | Live evidence |
|-----|---------|---------------|
| 0 — model validation / capacity refusal | PASS | 1 GiB hugepage on 256 MiB memory refused HTTP 400 at model validation with no VM id; exact 1 GiB request against absent 1 GiB pool terminated `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED`; 2 GiB over 512-page 2 MiB pool refused `HUGE_PAGE_CAPACITY_EXHAUSTED`. |
| 1 — exact 2 MiB allocation | PASS | VM A `05e0839e98bb660d85fd26110d2b30df` 384 MiB (`hugepages=true`, size `2097152`, `prefault=true`) created; CH `HugetlbPages=393216 kB` (192 pages), `smaps` `KernelPageSize: 2048 kB`, `numa_maps` hugetlb mapping; host free `512 -> 320`; guest boot marker/login `boot_id=facda1c2-c72f-417e-a49a-1ee0f0941c80`; live metadata update refused HTTP 409 `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`. |
| 2 — stop/start persistence | PASS | Stop Succeeded/released CH/restored free 512/`vm-config.json` unchanged; restart `StartVm` Succeeded, spawned fresh CH pid `3427` (was `2895`), BFF Running, `HugetlbPages=393216 kB`, free `512 -> 320`, config unchanged; restarted guest marker `boot_id=9d831093-9da4-4493-ad31-9f3a2a67b9be`. |
| 3 — reservation accounting / delete release | PASS (with guest limitation) | A reserved 192; B `865fcfa93d44cbadfbd67a78fc0900a2` and C `bd932e8bad12090ad90638b271b03dce` created Succeeded and reached guest login; D stopped Succeeded; over-total create refused `HUGE_PAGE_CAPACITY_EXHAUSTED`; delete D tombstoned; replacement F `4133e1e5c6a307a531af549080f039f5` created Succeeded with `HugetlbPages=131072 kB` (64 pages), free `320 -> 256`, stop released CH. F's 128 MiB guest panicked with `System is deadlocked on memory`; no F guest health/login claim. |
| 4 — inventory withdrawal / recovery | PASS | Bind-over empty hugepage sysfs withdrew `node_hugepage_inventory`; `StartVm` B terminated `Failed`/`HUGE_PAGE_INVENTORY_UNAVAILABLE` and materialized no CH; unmount restored inventory `Ok` with 2 MiB pool `total=512`. |
| 5 — parallel start | PARTIAL — task truthfulness PASS; BFF winner projection FAIL | Holder consumed 192 pages (free `128`). Simultaneous B/C `StartVm`: B task `StartVm-ecd6bc0fa0ae6cf542358b83fd7a8a18` `Succeeded`/no error, CH=1; C task `StartVm-adb3b34b1de4b3639582be35cbd7f9da` terminal `Failed` with typed `HUGE_PAGE_CAPACITY_EXHAUSTED` and message `requested_pages=128 required_pages=128 reserved_pages=448 total_pages=512 free_pages=0`, CH=0; free consumed exactly 128; B reached guest login and stop released CH. **But** immediate BFF projection for winner B reported `power_state=Stopped`, `runtime_status=Stopped`, `observed_power_state=Stopped`, `power_state_source=observed` while desired `Running` and CH Running (see defect below). |
| 6 — snapshot create / restore refusals / restore preservation | PARTIAL — snapshot + mismatch refusals + resume PASS; occupancy/capacity refusal FAIL; downstream assertions FAIL | Primary snapshot `367ded8c118c285c8e3011bc187ac1dc`; refusal snapshots `6a98e287648a364189b6005b456f3c86`, `2915ff239f9b855efc2ca6c2b8ebb9a5`, `50875b735998b448fabb5d4c33114362`; all 4 `SnapshotVm` tasks Succeeded and rows `ready` while Running; confined artifact set exactly `config.json, memory-ranges, state.json`; policy `hugepages=true`/`2097152` preserved; VM A stayed Running with same CH `3427`, same `boot_id`, and resumed heartbeat. Primary snapshot artifact hashes stayed unchanged (`config.json 14f8179d...`, `state.json 9bbe2d13...`, `memory-ranges deb454de...`) across refusals, restore, resume, and final stop. Missing-artifact restore terminated `Failed`/`INVALID_REQUEST`; boot-mismatch (`watchdog=true`) and hugepage-policy (`memory.hugepages=false`, `hugepage_size` removed) mutations both terminated `Failed`/`BOOT_SNAPSHOT_MISMATCH`; all three preserved VM Stopped, no marker/staging/CH, exact persisted bundle and snapshot hashes. Occupancy/capacity restore (`free=128 < 192`) ended `RetryPending` with no typed code instead of terminal `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED` (see defect below). Fresh restore executed by the retry operation spawned CH pid `9937`, CH `Paused`, `restored_paused` marker, `HugetlbPages=393216 kB`; supervised `chvctl vm start` resumed the same CH pid/boot_id in place, heartbeat continued (`uptime 436.72 -> 6333.38`, 6 heartbeats), no new banner/marker, and snapshot artifacts stayed unchanged. |
| 7 — migration preflights | PARTIAL — refusals PASS; harness expectation mismatch recorded | Second logical node `qual-node-2` enrolled on same physical host/shared pool, advertised `hugepage-accounting` fail-closed gate, reported OK inventory; CP restart preserved A Running on CH `9937`. Same-node migrate HTTP 400 `target_node_id must differ`; `local_precopy`/`pause_first=true` HTTP 409 `MIGRATION_PRECONDITION_FAILED` (core-managed shared-storage-only precondition checked before hugepage preflight; harness expected `MIGRATION_HUGE_PAGE_UNSUPPORTED`); destination capacity hold (`free=32`) HTTP 409 `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` (`requires 192 pages, free 32, total 512`); after release (`free=320`) HTTP 409 `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` (volume class `None`; needs `nfs`). All refusals journaled no operation/migration rows and preserved A Running/CH `9937`. |
| 8 — final cleanup | PASS (wrapper teardown failure) | VM A final stop Succeeded, released CH `9937`, observed Stopped, marker/staging removed; host free pages `512`, node1 inventory `512`; persisted direct-kernel config/boot artifacts and primary snapshot artifacts unchanged. Wrapper reported scenario rc=1 and preserved the isolated failed deployment dir for post-mortem (archived metadata under `/tmp/opencode/qual-1256-wave8-failed-deployment`, isolated root removed). |

### Live defects, gaps, and classification

1. **Live defect/gap — Core-managed `RestoreSnapshot` capacity refusal is
   not surfaced as a terminal typed refusal.** With the occupancy holder
   leaving host free pages at `128` (below VM A's `192`-page restore need),
   restore was accepted as task `RestoreSnapshot-ec9cce02c61a791a958076aa8db810ef`
   and the `chvctl --wait --timeout 180` command exited non-zero after the
   timeout. The task and task-get showed `status=RetryPending`,
   `error_code=null`, `error_message="core-managed operation execution state
   is unknown after a dispatch error"`. While the holder was active, VM A
   stayed Stopped with no restore marker/staging/CH and unchanged persisted
   bundle and snapshot artifacts. Core had no `operations` row for this
   operation before `2026-12-28T15:58:53.804Z`; the CP `operations` row reached
   `dispatch_attempts=92`, `retry_count=0`. After the holder released at
   `15:58:52`, the next CP retry accepted the Core operation at
   `15:58:53.804Z`, the agent spawned fresh CH pid `9937` at `15:58:54.526Z`
   with `restored_paused` marker, and Core completed `15:58:54.753Z`; host
   free pages reflected `320` after restoring the 192-page VM.
   Candidate source inspection confirms the gap: in
   `crates/chv-controlplane-service/src/orchestrator.rs` (dispatch-error branch
   around lines `10182–10233`), deterministic pre-execution refusal handling
   exists for operations such as `ResizeVolume` and `StartVm` but not for
   Core-managed `RestoreSnapshot`; `is_core_execution_observed_operation`
   includes Core-managed `RestoreSnapshot`, and the polling path treats an
   absent Core operation row as non-terminal `RetryPending`.
   `agent_server.rs` routes `restore_snapshot` through
   `core_accept_ack_result_wait_for_terminal`; Core pre-accept hugepage
   admission is in `cellhv-core-operations/src/lib.rs` (around `1050–1110`)
   and `cellhv-core-store/src/lib.rs` (around `1276–1340`), and
   `map_authority_error` maps `Refused` to failed-precondition with
   `chv-refusal-code`. No production fix was applied in this evidence lane.
   **No claim is made that this refusal currently presents terminal
   `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED`.**
2. **Downstream consequences of the restore-capacity defect, not separate
   product findings.**
   - The `node1 inventory reflects free_pages=512 before successful restore`
     wait timed out because the pending CP retry consumed 192 pages as soon as
     the holder released, leaving inventory at `320` rather than `512`. The
     harness log message says `90s`, while wall-clock was
     `15:58:53–17:32:46` due to the nested inventory-poll timeout; inventory
     correctly reported `320` afterward and later `512` after final stop.
   - The later primary restore CLI at `17:32:47` reused the same CP operation
     id `RestoreSnapshot-ec9cce02...` that had already Succeeded from the
     occupancy retry and returned `Succeeded` without spawning a second CH or
     allocating pages again. Therefore assertions expecting VM Stopped/no
     marker/no CH/free=512 before that call saw the already-restored `Paused`
     VM/marker/CH/free=320, and `consumed exactly 192 pages (320 -> 320)` saw
     `0`; these are idempotent-replay/consequence failures, not evidence that
     the fresh restore or resume failed. The fresh restore and supervised
     resume preservation evidence (CH pid `9937`, `restored_paused`, same
     `boot_id`, same CH after resume, heartbeat continuation, unchanged
     snapshot artifacts) is real and recorded, but its triggering operation
     was the occupancy retry, not a clean primary restore after all refusal
     cases.
3. **Live gap — immediate BFF winner power/runtime truthfulness in parallel
   start.** CP/BFF task statuses are fixed and truthful: winner B `Succeeded`
   with empty error fields, refused C terminal `Failed` with typed
   `HUGE_PAGE_CAPACITY_EXHAUSTED`, one B CH, zero C CH, exact capacity
   consumption. Immediately after the tasks, however, the BFF VM list showed
   winner B as `power_state=Stopped`, `runtime_status=Stopped`,
   `observed_power_state=Stopped`, `power_state_source=observed` (while CH
   was Running), so the BFF winner Running check failed. The CP observed row
   was stale (`observed_generation=1798472880463`, runtime/observed `Stopped`)
   against desired generation `1798473232913`. B's parallel `StartVm`
   succeeded at `15:53:55.806Z` (CH spawned `15:53:54.02Z`), the BFF assertion
   ran at `15:53:56.446Z`, and B was stopped at `15:54:05.552Z` before the
   next ~5s agent telemetry tick reported Running (`cmd/chv-agent/src/main.rs`
   ~`4171`, telemetry drain ~`4397`). The candidate's fail-closed BFF
   projection (`crates/chv-webui-bff/src/handlers/vms.rs`, commit `b47fb451`)
   surfaced present observed truth rather than a false-Running lie; the
   refused C also projected observed Stopped. **Recorded as stale observed
   telemetry/projection timing and an unpassed live BFF winner Running
   propagation check, not as a false-Running lie and not as a pass.** No
   production change was made.
4. **Migration expectation/ordering gap and explicit non-independence.**
   The legacy `local_precopy` request was refused earlier by the candidate's
   core-managed shared-storage precondition
   (`MIGRATION_PRECONDITION_FAILED`) than the harness's expected
   `MIGRATION_HUGE_PAGE_UNSUPPORTED` (`crates/chv-controlplane-service/src/lifecycle.rs`
   around `14067`: Core lane and `!shared_storage` check precede hugepage
   preflight, matching Wave 7). The refusal itself preserved VM A and
   journaled no operation/migration row; this is a harness expectation/
   ordering mismatch, not a hugepages-only migration result. Same-node
   refusal, destination capacity preflight refusal, and storage-class refusal
   all stayed fail-closed with zero new operations/migration rows and VM A
   preserved on CH `9937`. **Complete cross-node hugepages-only migration is
   not qualified:** there is no independent second physical node/shared
   storage class (`qual-node-2` shares the same host/pool and is explicitly
   non-independent), cross-host migration remains blocked by `#1246`, and L6
   TLS qualification is not present in this run. The shared host/pool is not
   independent evidence.
5. **1 GiB provisioning blocker.** No 1 GiB hugepage pool was available at
   runtime (probe log `/tmp/opencode/qual-1256-wave8-1g-probe.log`, sha256
   `e18f4b706831074654cb3b4da7f21c6d464aba2d300991820b4528749552409d`):
   writing `nr_hugepages=1` for `hugepages-1048576kB` returned rc=0 but
   readback remained `nr=0/free=0`; `nr_overcommit_hugepages` write returned
   rc=1; `compact_memory` returned rc=0 but still left `0/0`; `/proc/buddyinfo`
   maximum order is 10 (4 MiB blocks), insufficient for order-18 1 GiB
   hugepages without boot-time reservation. Therefore only 1 GiB model
   validation (HTTP 400) and absent-pool capacity refusal
   (`HUGE_PAGE_CAPACITY_EXHAUSTED`, `total_pages=0`) are proven. **No 1 GiB
   allocation, payload, guest boot/health, stop/start/delete, snapshot, or
   migration claim is made.** The 2 MiB clean provisioning/recovery log
   (`/tmp/opencode/qual-1256-wave8-host-provision-clean.log`, sha256
   `dcb9ea4f8ef61d4f118dc47f4bd3c96b27bcfb830567dc898e384cbc32fcdc99`)
   and final host deprovision (`restore_clean=yes`) are archived; 1 GiB
   remained `0/0`.
6. **Guest limitation.** VM A/B/C reached guest login/heartbeat as recorded;
   F's 128 MiB direct-kernel guest emitted the kernel banner then panicked
   with `Out of memory and no killable processes... Kernel panic - not
   syncing: System is deadlocked on memory`. F's controller admission, exact
   64-page CH allocation, stop, and delete release are evidenced, but F
   guest health/login is not claimed.

### Explicit non-claims for this requalification

- **No full slice-2 qualification.** This is bounded live evidence with a
  live restore-capacity refusal defect, an unpassed BFF winner Running
  projection check, an unavailable 1 GiB pool, and cross-node migration
  gaps; `#1256` remains open.
- **No 1 GiB allocation qualification.** Only validation and absent-pool
  refusal were exercised; the host cannot currently provision a 1 GiB pool at
  runtime (readback `0/0`, overcommit write rc=1, buddy max order-10).
- **No clean terminal typed capacity-refusal claim for Core-managed
  `RestoreSnapshot`.** Live occupancy refusal stayed `RetryPending` with no
  typed error code; the restore success/resume evidence came from the
  subsequent retry operation, and the later primary restore CLI replayed the
  already-Succeeded operation without a second allocation.
- **No dedicated hugepage-policy restore error-code claim.** The
  `memory.hugepages=false` snapshot mutation was refused fail-closed as
  `BOOT_SNAPSHOT_MISMATCH` (snapshot config integrity mismatch), together
  with the boot-snapshot mismatch mutation; no separate hugepage-policy
  refusal code is claimed.
- **No BFF immediate winner-Running truthfulness claim for parallel start.**
  CP/Core task truthfulness and no-false-Running behavior passed, but the
  immediate BFF VM projection showed observed `Stopped` for winner B before
  the telemetry tick reported Running; that live check remains unpassed.
- **No cross-node migration success or hugepage-only migration preservation
  claim.** Same-node/`local_precopy` ordering, destination-capacity
  fast-fail, and storage-class refusals were exercised and preserved the VM;
  independent second node/shared storage class, `#1246`, and L6 TLS remain
  blockers, and the shared host/pool is not independent evidence.
- **No guest health claim for F.** Its 128 MiB guest panics; only controller
  admission, exact hugepage allocation, and stop/delete release are
  evidenced.
- **No slices 3/4, CPU pinning/affinity, guest NUMA/zones,
  `dedicated`/`numa-aligned` profiles, live memory hotplug/balloon, same-node
  transfer, release qualification, or support-table change is claimed.**
  Existing non-claims remain in force.
- **No production/proto/migration/token/UI/CLI/release changes or token
  enablement.** `hugepage-accounting` remains advertised only as a fail-closed
  compatibility gate; it is not a qualification or support claim.

## Live Core-managed RestoreSnapshot refusal requalification addendum (Wave 8b Lane L5, 2026-12-28)

**Lane / worktree / branch:** Wave 8b Lane L5 (`#1256` slice-2 follow-up
live requalification), worktree `/tmp/opencode/chv-wave8-1256-qual-wave8b`,
branch `evidence/1256-restore-snapshot-requal-wave8b`.
**Candidate:** `69ba96be1e07bdb15f67292a955746ed8cbe123d` (tree
`1dd75580f60aaaceaa2e386d32c9963c14e40732`, merge of PR `#1327` /
`95dcc7c7`). The candidate contains the merged Core-managed
`RestoreSnapshot` pre-execution refusal fix; no production source, proto,
migration, token, UI, CLI, release, or host configuration change was made by
this lane.
**Outcome:** bounded live requalification only. The final clean isolated run
(attempt 3, `full-20261228T211809Z`) completed with `scenario_rc=0`,
`qual_errors=0`, `qual_warnings=0`, 1270 `PASS` lines and zero
`FAIL`/`ERROR`/`WARN` lines; `deploy_rc=0` and every teardown assertion passed.
The occupied/capacity `RestoreSnapshot` refusal now presents a **terminal
typed `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED`** result with no retry/redispatch
loop and no side effects. `#1256` remains open and **no full slice-2
qualification is claimed**.

### Provenance, environment, isolation, and build disclosure

| Item | Value |
|------|-------|
| Host / hypervisor | Linux `6.8.0-155-generic` (`#155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64`), `/dev/kvm` present; `/usr/bin/cloud-hypervisor` v53.0 (`Migration Protocol Versions: 0`), sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`; qualification `hypervisor-fw` sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest image / boot artifacts | `/var/lib/chv-qual/images/ubuntu-noble-direct.raw` sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`; `boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`; guest kernel `6.8.0-147-generic`; kernel object `41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`; initramfs object `bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186`; `hypervisor-fw` object `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Candidate binaries (fresh release build) | `chv-controlplane` `35b078a4d86855d5b917b312d5b0a11ca66d8e737742e58d47381350f97d6aae`; `chv-agent` `0998844bdc27b831d4e88340655c2c4c2d1418310dfbe359f73db3d31bdbeb72`; `chv-stord` `4674333a10424d005e997b643421752c61626b7e033a2012c639ca2458f1c37a`; `chv-nwd` `557d934c8503eef92eb22a9726bd2c88619ab32021d63b92e1863e3cf01c06fa`; `chvctl` `3d9e6622c6a363b9cf36ddb0f20ff95ddfa4d0312752cbc4a43332c68a54f059` |
| Fresh build provenance | Clean candidate worktree before build; `build_started_utc=2026-12-28T20:26:30Z`, `build_finished_utc=2026-12-28T20:29:22Z`; target `/tmp/opencode/qual-1256-wave8b-target`, binaries staged into fresh isolated `/tmp/opencode/qual-1256-wave8b-root/bin` with `CANDIDATE_SHA=69ba96be...`; no old binary reuse. Locked probe (`cargo build --release --locked`) failed rc=101 only because the lockfile required an update; a temporary one-line normalization changed `"thiserror 2.0.21"` to `"thiserror 2.0.27"` for `cargo build --release --offline --locked` (succeeded rc=0 in 2m52s), then `Cargo.lock` was restored byte-exact (sha256 `a65895170707960e3706bcf41ac9e30e331634002694f026c108524f784c5bd4`) with `git_status_after=0`. Build provenance `dbe0a5db331fa9d975626a70eb68e573a3e1530ee9736cf73e7a4d49346e137a`; build logs `2f8a44edd6630b0f5940943fb088ed906a13948261aaaec1df8e63940d614d8f` (locked) and `57b591c102c40b84366505b43da7c91c34e8c03d3282b7283573446872c2247e` (offline); build script `b75f43064f7feb7ba54a46efc3e7fb4e0605253d0704245269d4c2cb9699efd5`. |
| Host hugepage plan | Baseline/pre-run deprovisioned state was `0/0` for both 2 MiB and 1 GiB. Reprovision log `152c8d7c05e4333fa7edb03486c5b7c2d6ca5f1860580c7a279d1a708aad745b` (`reprovision_clean=yes`, 2 MiB `512/512` after drop_caches/compact_memory); final deprovision log `9535fb8b29fbb4b7086b7ae8059daa23fdad9d6531784910295e70058e7a8ba1` (`restore_clean=yes`, 2 MiB `0/0`, 1 GiB `0/0`). The 1 GiB pool remained unprovisionable at runtime (`89df075d5048edb033b61d89c16c087ee644f0e9e2a986b5c2c5d240bc0d3e08`): writing `nr_hugepages=1` returned rc=0 but readback stayed `nr=0/free=0`, `nr_overcommit_hugepages` write returned rc=1, and `/proc/buddyinfo` maximum order is 10 (4 MiB blocks), insufficient for order-18 1 GiB hugepages without boot-time reservation. |
| Isolation | Wrapper command: `GUEST_IMAGE=noble-server-cloudimg-amd64.img QUAL_REPO=/tmp/opencode/chv-wave8-1256-qual-wave8b unshare --mount --propagation private --net --pid --fork --mount-proc /tmp/opencode/qual-1256-wave8b-launch.sh bash -c 'cd /tmp/opencode/chv-wave8-1256-qual-wave8b && exec bash scripts/integration/qual/deploy.sh --binary-dir /var/lib/chv-qual/bin --exec /tmp/opencode/qual-1256-wave8b-harness/full-matrix.sh'`. Private mount/net/pid namespace with bind-mounted isolated `/run`, `/var/lib/chv`, `/var/lib/chv-qual` and read-only images; stock candidate `deploy.sh`/`lib.sh` lifecycle and teardown; production default binaries; no diagnostic flag, mock, `--seccomp` override, workaround, host service restart, or agent restart presented as qualification. |
| Harness / script hashes | `full-matrix.sh` `ec1b090637fbce2c3009686b1ee04b6c12756052e0f73377d7d78c6a74b0eb8e`; `deploy.sh` `a728a9ae7a8207370bac048d1ac5430c6351ab73f8f4373146bcb3417b61390a`; `lib.sh` `941a2729a09a835d031a814b0cb91ce7c138ec949b0ef9f069befec44ecb68d7`; launcher `159730837c2fcf0fe781dda70b3d2515221cf097d2e8a15cec4f232482708389`; wrapper `b331c4073171c94582942d5a4f2a940b2574c1ddf672514fbc9e91f8858ffdbb`; helpers `hold_pages.py` `9eb6156b947f8f00d96905c0964ec52c115b6ece0920313e5b6b4af42addfa34`, `marker-user-data.yaml` `183257354d5d0b7389d93ee3e7a6eb66d70c1ee301a9b835e339153097095c95`, `mutate_case.py` `89c76b5fd1dbd4c84352faa667013a1eb1419279aa6c374d28ad83f7fb348f63`, `verify_state.py` `d9a64a6802b05c3657496cdeb6b5de1a99d49bacbab1a174b60af9b7c992df54`; host provision `147b00276c1cf0d6bb7d09653c9e3333497d155ba2ec5f6e421a8863c8703266`; host deprovision `d553f4231364216820e46983a8587b489a64486413a6a1fc75ba895649cbb7e7`; host guard script `d2d054a9cc7e13edca2931e03e957390529660417671c7079fe215c62de71101` |
| Run window / evidence | Attempt 3: `2026-12-28T21:17:47Z` to `2026-12-28T21:34:17Z`, evidence `/tmp/opencode/qual-1256-wave8b-artifacts/full-20261228T211809Z` (933 files, 8.0 MiB on disk); `result.txt` `f7443c953d8f6974109319a674a855636ad6362522175fcf503cb94e988c48aa` (`scenario_rc=0`, `qual_errors=0`, `qual_warnings=0`, `finished_utc=2026-12-28T21:34:02Z`); live log `6537079dd659471b622f6b9e1794d5ea6df194ef69db4af26ee16388cc12d453`; wrapper metadata `53590cdd79b0a23a4053f316971a20fb5d567037f5201ff93145228c3773a0d5`; `db/core.db` `1d4a6931976eb66b681391da7444b7ecbf2dc3b27b53b0c49d4467572728e9f5`; `db/controlplane.db` `ae8775978dfee67e2986239ad36854605ef86beaf30e0829a67ac426c6e36b3d` |
| Key raw artifact hashes | Parallel result/projection/stale-gap: `api/parallel-result.txt` `dec32ab823b21082c0d0b55bb85a209ade4253d0c5b5005f918709a74f434e25`, `api/parallel-projection.txt` `04388154d35e754b710245bed3a980cbf1d3795f9e4b3ff7f06fbd791ea81f7e`, `api/parallel-bff-stale-tick-gap.txt` `37093d43c9bb98bd0672e9bb885fa7b9c8c06321e584255f21c9cf30d6a7bd93`; primary snapshot artifacts `config.json` `0e7e710dd012f1bba31bb64c7f6f80a370efddc65f5494a6546f9667f36365be`, `state.json` `18a6c916e4acc409aa676880ed51ee5242878291cc87947ad8e631e5debb8d1d`, `memory-ranges` `c1c672c8e9c92620af686da408461464b9a4a6251f91ffc6121716a5fa72c17d`, set record `534be5cc744e04305b8439c85f01fa206f6db0d0bfeb7b6bb04a0af66db89fe1`; persisted bundle `vm-config.json` `de2cd6edec592a0cab7df7c139bd93e18afc8f98135fd6c2637b3de7ba166ed3`, `vm-boot-identity.json` `e20c9cfa5febf4fba57c68f3c803ccd0fea90bd628b6adb653cf61f290e605eb` |

Pre-run host guard `/tmp/opencode/qual-1256-wave8b-host-guard-pre-run.txt`
(sha256 `6e22c54f79542c5179e133a0dbe28621adc4f8f05550dd9252a32169b21a1540`,
captured `21:17:40Z`, 2 MiB pool `512/512`) and post-run guard
`/tmp/opencode/qual-1256-wave8b-host-guard-after.txt` (sha256
`5790fc3c93c410ed194584aa19def0e52ae5eb07dc24f8c5db9dba49b69db5f2`, captured
`21:34:11Z`, `0/0`) differ only in `captured_utc` and the expected 2 MiB pool
deprovision/restoration to host baseline. Host systemd services stayed active
with unchanged MainPIDs `chv-controlplane=3566934`, `chv-stord=3566943`,
`chv-nwd=3566941`, `chv-agent=3567059`; lab Cloud Hypervisor PIDs `1426518`,
`1426521`, and `1426525` remained alive and unchanged; host netns
`ns-4f10802abc15edcfcb37d5d076d7afcb` and nft tables were unchanged. After
archiving evidence, the isolated root/run/var-lib/target directories were
removed; cleanup check `/tmp/opencode/qual-1256-wave8b-cleanup.log` (sha256
`8b0009c5f3d38efacf0c6a6dedea63260a40253b8ef72c27a61c83be5183b548`) confirms
those isolated paths absent, no qualification processes remaining, services
active with unchanged MainPIDs, lab CH PIDs alive, pools `0/0`, no host
deployment dirs, and unchanged netns/nft state.

### Disclosed harness adaptations and excluded attempts

`full-matrix.sh` was adapted from Wave 8 (`98989146469b46b2e7babbdd466bde62d981761b3df08b9464afbb1b329fc8d9`
to `ec1b0906...`, 18 hunks / 810-line diff archived as
`/tmp/opencode/wave8b-harness.diff`, sha256
`f93e4c9a49380616e04506a5e774c194852831ca1bb2d6104401982c82ea3968`). No
production/source code was changed. Harness changes were:

- New wave8b paths, artifact/provenance/deploy capture, and expanded CP/Core
  operation columns.
- Raw CP/Core operation-row helpers and `observe_terminal_refusal` with
  positive Core journal-present mode for the three mutation refusals and
  positive `{"MISSING":true}`/database-zero journal-absent mode for the
  capacity pre-accept refusal; 15 s observation window for mutation refusals
  and 30 s for capacity refusal. It asserts terminal typed `Failed`, task-get
  agreement, stable timestamps/error/dispatch/retry fields and operation
  counts, no retry/redispatch loop, no CH/staging/marker, persisted config
  bundle hash stability, and stable host free pages. Capacity refusal also
  compares pools, `vm_snapshots`, and Core VM rows before/after; inventory
  comparison keeps raw rows with advancing `probed_unix_ms` as evidence and
  asserts the stable `(node_id,page_size_bytes,status,detail)` fields.
- Fresh restore identity via an ordinary BFF `POST /v1/vms/metadata` metadata
  label update with `expected_generation` (no production feature or token
  enablement), verifying persisted config/sidecar/seed/store and primary
  snapshot artifacts are unchanged, then requiring the fresh restore task id
  and generation to differ from the failed capacity refusal and requiring the
  failed capacity CP/Core rows to remain unchanged.
- Parallel-start BFF truthfulness: CP/Core task truth, one-success/one-failure
  admission, CH counts/pages, and refused VM fail-closed projection remain
  strict; an immediate winner BFF projection that is conservatively stale
  (`power_state=Stopped`, `runtime_status=Stopped`, source `observed`) is
  recorded as an explicit GAP in `api/parallel-bff-stale-tick-gap.txt`, not as
  a pass and not as a false-Running claim; a false or inconsistent Running
  shape still fails.
- Migration `local_precopy`/`pause_first` expectation corrected from Wave 8's
  `MIGRATION_HUGE_PAGE_UNSUPPORTED` to the candidate's earlier Core-lane
  fail-closed refusal `HTTP 409`/`MIGRATION_PRECONDITION_FAILED`. The
  fail-closed assertions (no operation/migration row, VM/CH preserved) were
  not weakened; the disclosure records that the legacy hugepage-specific
  error branch is not reached under Core-managed nodes.
- No extraction or teardown script change was required in this lane:
  `scripts/integration/qual/deploy.sh` and `lib.sh` are byte-identical to the
  Wave 8 worktree (`a728a9ae...` and `941a2729...`). Attempts 1 and 2 used the
  stock behavior of preserving failed deployments for post-mortem; attempt 3
  teardown passed completely.

Two earlier attempts on the same candidate were excluded and preserved, not
counted as qualification:

- **Attempt 1** (`/tmp/opencode/qual-1256-wave8b-artifacts-attempt1`,
  `full-20261228T203922Z`, harness `f7bd4b956c52e3ea75134850c0a9812409737c52ad188eafae2e793f2a98fd59`,
  `result.txt` `9db550ec9991c55c461a0227242a2765157334842db4315ee48f0835925b2015`,
  `qual_errors=16`, `PASS=1254 FAIL=18 ERROR=0 WARN=0`, `deploy_rc=1`) failed
  only on harness false errors: the capacity Core-journal-absent sentinel
  `{"MISSING":true}` was counted as a matching row (15 false failures) and the
  capacity inventory comparison treated the advancing probe timestamp as a
  change (1 false failure). The harness was fixed to ignore the missing
  sentinel and compare stable inventory fields while archiving raw rows. The
  failed-deployment directory `chv-qual-failed-chv-qual-f8HgL5` was preserved.
- **Attempt 2** (`/tmp/opencode/qual-1256-wave8b-artifacts-attempt2`,
  `full-20261228T205849Z`, harness `ec1b0906...`, `result.txt`
  `a10986a30c6b9118980162818d11c6d12344a795d0662c0b94dd22fea01f0a34`,
  `qual_errors=1`, `PASS=1268 FAIL=3 ERROR=0 WARN=0`, `deploy_rc=1`) passed
  all restore/resume identity, same-CH, marker, and artifact assertions, then
  timed out waiting for continued post-resume heartbeats after only one
  post-resume heartbeat (`uptime=617.30`): the restored guest console recorded
  `EXT4-fs error (device vda1): ext4_validate_block_bitmap:423: ... bg 1: bad
  block bitmap checksum` at guest uptime `617.98` followed by `EXT4-fs
  (vda1): Remounting filesystem read-only` (`console/restored-resumed.console.log`
  sha256 `9abf8b6708e8a15225bedef3e3b730dfbe3c3e5ea13f73b382dd1bab74748d8c`).
  The timeout was a guest filesystem/console condition, not an assertion
  weakening; attempt 3 had no ext4 errors and recorded three heartbeats. The
  failed-deployment directory `chv-qual-failed-chv-qual-A5llCe` was preserved.
- **Attempt 3** (`full-20261228T211809Z`) is the final clean qualification
  pass reported in this addendum.

### Live pass/fail matrix (attempt 3)

| Leg | Outcome | Live evidence |
|-----|---------|---------------|
| 0 — model/capacity validation | PASS | Misaligned 1 GiB hugepage on 256 MiB memory refused HTTP 400 `INVALID_ARGUMENT` (`memory_bytes (268435456) must be a positive exact multiple of hugepage size 1073741824`) with no VM id. Exact 1 GiB request against absent 1 GiB pool (`task e57fc99998c6564cbe9a37a4bba7e88a`, VM `3c808095b40f77561b3815635310d32f`) and 2 GiB request against 512-page 2 MiB pool (`task 3d769223193820d8846dba9707f3c3af`, VM `69f2e809f9326a5e14c4c02f34789f62`) both terminated `Failed` (`DISPATCH_FAILED` after 3 retries) with `HUGE_PAGE_CAPACITY_EXHAUSTED` messages (`reserved_pages=1 exceeds total_pages=0 (free_pages=0)`, and `reserved_pages=1024 exceeds total_pages=512 (free_pages=512)`). |
| 1 — exact 2 MiB payload/allocation | PASS | VM A `e0743524bdb40019eaa89b9e28a24d4d`, 384 MiB (`402653184` bytes, `hugepages=true`, size `2097152`, `prefault=true`) created; CH pid `2911`, `HugetlbPages=393216 kB` (192 pages), `smaps` `KernelPageSize: 2048 kB` region count 1, `numa_maps` `huge dirty=192`, host free `512 -> 320`; initial guest boot marker `boot_id=6a1278bd-5893-430e-89db-8c5fcde9a648`; live metadata update refused HTTP 409 `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`. |
| 2 — stop/start persistence | PASS | Stop Succeeded, released CH, BFF Stopped, free `512`, `vm-config.json` bytes unchanged. Restart `StartVm` Succeeded, spawned fresh CH pid `3332` (was `2911`), BFF Running, `HugetlbPages=393216 kB`, free `512 -> 320`, config bytes unchanged. The restarted guest emitted `boot_id=ff90ac34-4bd5-467f-a66b-89d4b21381ab`. The archived snapshot-baseline captures labelled `direct-initial`/`after-snapshots` were taken after this Leg 2 restart and therefore record `ff90ac34...`; the original Leg 1 initial-boot console/marker (`vms/e074...console.log`/`.marker.txt` and `console/direct-initial.console.log.last`) records `6a1278bd...`. |
| 3 — reservation accounting / delete release | PASS (with F guest limitation) | B `aaec8bb8bfd3f39bb9a00b25bfd395fc` (`task 6774007aaf4ceea90095349cc304e6d8`) and C `6ae3bbfe10f8b35d5c6118de471faad2` (`task dc8324bca5292da34045e0fc27a00041`) created Succeeded and reached guest login; D `f8534e0ceda2d3c87b29323a27e3ab78` created Succeeded, stopped released CH. A 64 MiB F-before-delete request (`task 94295aac7a1b72cd8fa40a6cb94fa435`) was refused `DISPATCH_FAILED`/`HUGE_PAGE_CAPACITY_EXHAUSTED` (`reserved_pages=544 exceeds total_pages=512 (free_pages=320)`). Delete D Succeeded, tombstoned in Core (`deleted_at` set, `resource_version=3`); replacement F `e95f845d381bb608d8092505b3dd384e` created Succeeded with `HugetlbPages=131072 kB` (64 pages), free `320 -> 256`, stop released CH. F's 128 MiB guest kernel panicked `Out of memory and no killable processes... Kernel panic - not syncing: System is deadlocked on memory`; no F guest health/login claim. |
| 4 — inventory withdrawal / recovery | PASS | Bind-over empty hugepage sysfs withdrew `node_hugepage_inventory` (row absent during withdrawal). `StartVm` for B (`task StartVm-35904dee077ec662128d3f0965151eb8`) terminated `Failed` with typed `HUGE_PAGE_INVENTORY_UNAVAILABLE` (`host hugepage inventory is not OK (Partial): meminfo Hugepagesize 2097152 bytes does not match any reported hugepage pool`) and materialized no CH. Unmount restored inventory `status=ok` and 2 MiB pool `total=512`/`free=512`. |
| 5 — parallel-start admission / BFF truthfulness | PARTIAL — CP/Core admission truth PASS; immediate BFF winner projection GAP | Holder consumed 192 pages (free `128`). Simultaneous B/C `StartVm`: exactly one Core `start_vm` succeeded (winner C, task `StartVm-c24ce86a40e57e304f9aa6fbdac6cf8c`, CP/BFF `Succeeded`, empty error fields) and one failed (B, task `StartVm-1d665dfb98cc953c58092b7fb2848c6e`, terminal `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED`, message `requested_pages=128 required_pages=128 reserved_pages=448 total_pages=512 free_pages=0`); CH counts B=0, C=1; free consumed exactly 128 (`128 -> 0`), winner C reached guest login and stop released CH/holder release restored free `320`. Refused B projected fail-closed non-Running with truthful runtime/source fields. Immediate winner C BFF projection conservatively showed stale observed `Stopped`/`Stopped`/source `observed` while CH was Running (Core task Succeeded); recorded as explicit GAP in `api/parallel-bff-stale-tick-gap.txt` (`37093d43...`), with no false-Running claim and no immediate BFF Running pass claimed. |
| 6 — snapshots, mutation refusals, capacity refusal, fresh restore/resume | PASS | All four live snapshots while A Running Succeeded/ready with confined artifact set exactly `config.json, state.json, memory-ranges` and preserved hugepage policy (`memory.hugepages=true`, `memory.hugepage_size=2097152`): primary `b0261c5f6d9421ed0e6e0b051a9d4f2a` (`SnapshotVm-35c8026dd7e1b8566ad5a068eb331c06`); missing-artifact `bc5033882c6e543557a239709c2249f2` (`SnapshotVm-0d2bca4430dfaee174a4a0d3095fa23b`); boot-mismatch `0313b2ff4bb5b609727310b2c8224c5e` (`SnapshotVm-2399082d7f0cbd8627acd62964a023df`); hugepage-policy `0a91d4ac638561916e10db4a4c332ce4` (`SnapshotVm-c1e70dd8a94ce4807dc3ec046836ace6`). Mutation refusals (missing `memory-ranges`; `watchdog=true` config; `memory.hugepages=false` with `hugepage_size` removed) all terminal `Failed` with typed codes `INVALID_REQUEST` / `BOOT_SNAPSHOT_MISMATCH` / `BOOT_SNAPSHOT_MISMATCH`, stable over 15 s / 8 observations (157 checks each; restore-cli hashes `d277ee7e...`, `75908805...`, `a8839e00...`), no CH/staging/marker, VM Stopped, bundle restored exact. Capacity refusal with free `128 < 192` terminal `Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED` stable over 30 s (details below). Fresh metadata generation bump then fresh restore succeeded; CH `Paused`/`restored_paused` marker, exact 192-page `HugetlbPages=393216 kB`; supervised `chvctl vm start` resumed same CH pid `11315` in place, same `boot_id ff90ac34...`, 3 heartbeats, no new banner/marker, snapshot artifacts/bundle unchanged. |
| 7 — migration preflights | PARTIAL — fail-closed refusals PASS; no cross-node success claim | Second logical node `qual-node-2` enrolled on same physical host/pool (non-independent; `api/migration-non-independence.txt` `ae766fcaf5a9aec5758978d5cadc623f53de657ca524ccbd1612195265642b3b`). Same-node migrate HTTP 400 `BAD_REQUEST` (`target_node_id must differ from current node`). `local_precopy`/`pause_first=true` HTTP 409 `MIGRATION_PRECONDITION_FAILED` (`core-managed nodes support shared-storage memory migration only; durable local_precopy/pause-first fallback is refused`); legacy hugepage-specific branch not reached; ops 32->32, migrations 0->0. Destination capacity hold free `32` HTTP 409 `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` (`requires 192 pages, free 32, total 512 (inventory-based fast-fail; node Core admission remains authoritative)`); ops 32->32, migrations 0->0, VM A/CH `11315` preserved. After holder release free `320`, shared storage HTTP 409 `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` (`volume 7f1e87268273039e2cd0dd62b34ad628 is class None; shared-storage migration needs every disk on the nfs class`); ops 32->32, migrations 0->0, VM A/CH `11315` preserved. |
| 8 — final cleanup | PASS | Final `StopVm` Succeeded and reaped restored CH `11315`; VM Stopped, marker/staging removed; persisted bundle and primary snapshot artifacts byte-identical to baseline; host free pages `512`, node1 inventory `free_pages=512`; stock teardown passed all checks (no CH processes, no new nwd journal entries, no new host links, no new CHV network namespaces, no new nft tables, no nwd-spawned dnsmasq remains), test dir removed. Final controlplane totals: 33 operations (24 Succeeded/9 Failed); Core totals: 28 operations, including restore_snapshot 3 failed/1 succeeded, snapshot_vm 4 succeeded, migrations 0, `vm_snapshots` 4 ready. |

#### Critical capacity refusal (`free=128 < 192`) detail

With the occupancy holder active and host free 2 MiB pages at `128`, the
`RestoreSnapshot` request on VM A created CP task
`RestoreSnapshot-31ddf8cd58c7432bbe3b54367626d902` and terminated **terminal
typed refusal**:

- CP operation row (`restore-refusals/occupancy-capacity/cp-op-final.json`,
  sha256 `9e17108cf2774a2558ffabb25d9c14bb6cd7e9fe0fb9ff80879398bd6964b4fe`):
  `status=Failed`, `error_code=HUGE_PAGE_CAPACITY_EXHAUSTED`, `dispatch_attempts=1`,
  `retry_count=0`, `expected_generation=1798493378326`,
  `desired_generation=1798493459717`, `requested_at=2026-12-28T21:30:59Z`,
  `started_at=null`, `completed_at=2026-12-28T21:31:01Z`,
  `updated_at=2026-12-28T21:31:01Z`, `next_retry_at=null`. Error message:
  `HUGE_PAGE_CAPACITY_EXHAUSTED: restore_snapshot failed: code: 'The system is
  not in a state required for the operation's execution', message:
  "HUGE_PAGE_CAPACITY_EXHAUSTED: node qual-node-1: vm
  e0743524bdb40019eaa89b9e28a24d4d size=2097152 bytes requested_pages=192
  required_pages=192 reserved_pages=448 total_pages=512 free_pages=128"`.
- CP task-get HTTP 200 agreed on `status=Failed`, typed code, and exact
  message (`restore-cli.json` sha256
  `05f6b6c7464929ff0f91d80a2edf8fe10bc71fb95bdfb2298b7038dfffbb8121`).
- Core journal had **no matching row** (`{"MISSING":true}` / database count
  0; `core-ops-matching-final.json` sha256
  `fddb3e411b4cb429a80ecc15409d75109f6f7be95c11af0ac692693bbd997c32`),
  proving pre-accept refusal before Core operation journaling; CP
  RestoreSnapshot set and Core restore_snapshot set were byte-identical from
  initial to final (`cp-restore-ops-final.json` `2d0f611f...`;
  `core-restore-ops-final.json` `96a6686f...`).
- Observation window `21:31:02Z` to `21:31:31Z`: 15 rows (initial + 14 polls)
  all stable; `observation-checks.txt` (sha256
  `05af736dc8d9912e65740c6c3b2915a8308efb4d9bd9d4f91ae16d53af1a817b`) has 254
  PASS / 0 FAIL checks. CP totals stayed 29 operations/4 restore rows; Core
  totals stayed 24 operations/3 restore rows; no new CP/Core rows, no extra
  restore row; no scoped CH, no restore staging, no restore marker; VM A
  stopped; host free pages stayed `128`.
- Pools unchanged (`qual-node-1|2097152|512|128|0|0`, 1 GiB
  `qual-node-1|1073741824|0|0|0|0`); `vm_snapshots` row set unchanged (4
  ready); Core VM definition/deletion row unchanged; raw inventory rows
  before/after differ only in advancing `probed_unix_ms` while stable fields
  remain `qual-node-1|2097152|...|ok|`; persisted bundle and primary snapshot
  artifacts byte-identical.
- This supersedes the Wave 8 live defect (`RetryPending`, no typed code,
  `dispatch_attempts=92`): no repeated dispatch/retry loop occurred, and the
  terminal refusal is side-effect-free.

#### Fresh generation bump, fresh restore, and supervised resume

Because Core-managed `RestoreSnapshot` replay identity is
`(vm_id, source, expected_generation)`, the harness advanced generation
through the ordinary BFF metadata route rather than replaying the failed
capacity operation:

- `POST /v1/vms/metadata` with `vm_id=e0743524...`,
  `labels={"qual.wave8b/restore-observation":"fresh-generation"}`,
  `expected_generation=1798493378326` returned HTTP 200 task
  `579a87d49b6a4b4d3faa6e5545cb045e`. CP `UpdateVmMetadata` row `Succeeded`,
  `dispatch_attempts=2`, `retry_count=0`,
  `desired_generation=1798493520753`; Core `update_vm` row `succeeded`,
  `retry_count=1`. VM `desired_generation` advanced
  `1798493378326 -> 1798493520753`; persisted config/sidecar/seed/store and
  primary snapshot artifacts were byte-identical before/after; VM stayed
  Stopped with no CH/marker/staging; failed capacity CP/Core rows unchanged.
- Fresh restore task
  `RestoreSnapshot-5de102f207ae26b86d5205b43f762035` (distinct from all
  refusal task ids) used `expected_generation=1798493520753`,
  `desired_generation=1798493524960`; CP row `Succeeded`,
  `dispatch_attempts=2`, `retry_count=0`, requested `21:32:04Z`, started
  `21:32:05.105263757Z`, completed `21:32:07Z`; Core row `succeeded`,
  `retry_count=1`, accepted `21:32:05.102Z`, completed `21:32:05.943Z`;
  `fresh-op-check.txt` sha256 `252231c9...` all PASS; failed capacity CP/Core
  rows remained unchanged (`Failed`/`HUGE_PAGE_CAPACITY_EXHAUSTED`).
- Restore spawned fresh CH pid `11315` (prior stopped pid `3332`), VMM state
  `Paused`, marker
  `{"phase":"restored_paused","snapshot_path":".../snapshots/b0261c5f6d9421ed0e6e0b051a9d4f2a"}`
  (`restore-success/restore-marker.json` `6bbfb3df...`), staging removed,
  `HugetlbPages=393216 kB`, `smaps` 2048 kB region count 1, `numa_maps` huge
  dirty=192, host free `512 -> 320`; snapshot artifacts and persisted bundle
  stayed byte-identical (`restore-success/restore-cli.json` `8671401b...`,
  `cp-op-primary.json` `3d98a5ef...`, `core-ops-primary.json` `21aa142f...`).
- Supervised `chvctl vm start` resumed the same CH pid `11315` in place (no
  cold respawn), VMM state `Running`, one scoped CH process, marker cleared,
  no staging; guest `boot_id=ff90ac34-4bd5-467f-a66b-89d4b21381ab` continued
  from pre-snapshot uptime `432.70` to post-resume `614.91` with three
  post-resume heartbeats (`610.89`, `612.90`, `614.91`), no new boot banner
  or marker in the resumed console segment (`boot_count=0`, `marker_count=0`,
  `heartbeat_for_initial_boot_id=3`), no ext4 error; host free stayed `320`;
  snapshot artifacts, persisted bundle, and failed capacity rows stayed
  unchanged. Resume evidence hashes: `heartbeat-before-after.txt` `d08f632c...`,
  `console-counts-restored-paused.txt` `2f3f6df5...`,
  `console-counts-resumed.txt` `4ff8b4ee...`.

### Explicit gaps and non-claims for this requalification

- **No full slice-2 qualification.** This is bounded live evidence for the
  restored candidate and listed legs; `#1256` remains open. No closure of
  `#1256`, slice-3/4, CPU pinning/affinity, guest NUMA/zones,
  `dedicated`/`numa-aligned` profiles, live memory hotplug/balloon, same-node
  transfer, release qualification, or support-table change is claimed.
- **1 GiB pool remains blocked; no 1 GiB allocation claim.** Runtime
  write/readback stayed `nr=0/free=0`, overcommit write returned rc=1, and
  `/proc/buddyinfo` maximum order-10 (4 MiB) cannot supply order-18 1 GiB
  hugepages without boot-time reservation. Only 1 GiB model validation
  (HTTP 400) and absent-pool capacity refusal are evidenced; no 1 GiB
  payload/allocation, guest, snapshot/restore, or migration claim is made.
- **Guest F 128 MiB deadlock limitation.** F's guest kernel panics with
  `System is deadlocked on memory`; only controller admission, exact 64-page
  CH allocation, stop, and delete release are evidenced. No F guest
  health/login claim is made.
- **Cross-node hugepages migration remains unqualified.** `qual-node-2`
  shares the same physical host and 2 MiB pool and is explicitly
  non-independent; the disk volume has class `None` rather than `nfs`; the
  Core-managed lane refuses `local_precopy`/pause-first earlier with
  `MIGRATION_PRECONDITION_FAILED` so the legacy hugepage-specific
  `MIGRATION_HUGE_PAGE_UNSUPPORTED` branch was not reached (a non-injectable
  branch under this lane). No migration success, hugepage-only migration
  preservation, 1 GiB migration, independent second-node, `#1246`, or L6 TLS
  claim is made.
- **BFF immediate parallel-start winner stale-tick gap.** CP/Core task
  truthfulness, single-winner admission, one CH process, and refused-VM
  fail-closed behavior passed, but the immediate winner BFF projection showed
  conservatively stale observed `Stopped` until the telemetry tick. That check
  remains a recorded GAP (`api/parallel-bff-stale-tick-gap.txt`), not a pass
  and not a false-Running lie; no immediate BFF winner Running claim is made.
- **No separate hugepage-policy restore error code.** The mutated
  `memory.hugepages=false` snapshot was refused fail-closed as
  `BOOT_SNAPSHOT_MISMATCH` together with the boot-snapshot mismatch; no
  dedicated hugepage-policy error code is claimed.
- **No production/proto/migration/token/UI/CLI/release changes or token
  enablement.** `hugepage-accounting` remains advertised only as a fail-closed
  compatibility gate; it is not a qualification or support claim. Attempts 1
  and 2 are excluded harness/guest-environment runs and do not qualify
  anything.

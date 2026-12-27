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

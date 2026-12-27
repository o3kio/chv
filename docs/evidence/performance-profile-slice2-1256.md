# Issue #1256 slice 2: hugepage policy/accounting non-claims

**Date:** 2026-12-27
**Status:** Slice 2 implementation and automated tests only. No live
nested-KVM hugepage qualification run was performed for this change. Issue
#1256 remains open for slice-2 qualification and slices 3–4.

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

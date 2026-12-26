# Issue #1256 slice 1: performance profile topology/core scheduling non-claims

**Date:** 2026-12-26
**Status:** Slice 1 implementation and focused automated tests only. No live
qualification run was performed for this change. Issue #1256 remains open for
slices 2–4.

## Explicit non-claims

- **No host-thread or `lscpu` qualification run.** No host SMT topology,
  sibling layout, CPU isolation, or scheduler capability evidence was collected
  or is recorded here. No claim is made about host thread/pinning behavior.
- **No vCPU pinning or scheduler exclusivity.** Slice 1 does not emit or
  implement `cpus.affinity`, dedicated host CPU allocation, pinning, or
  scheduler exclusivity. The `dedicated` profile is refused with a typed
  unsupported error; it is not mapped to weaker knobs.
- **No NUMA or hugepage claim.** Slice 1 does not implement guest `numa[]`,
  `memory.zones[]`, host NUMA binding, `memory.hugepage_size`, hugepage pool
  reservation, or free-page capacity accounting. The `numa-aligned` profile is
  refused with a typed unsupported error.
- **No migration re-pin claim.** Slice 1 refuses migration of VMs carrying
  explicit `compute.topology` or `compute.core_scheduling` with
  `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` because the control plane has no
  durable carrier for these fields and no database migration is part of this
  slice. No destination re-pin path is implemented or claimed.
- **No live hotplug claim.** Running VMs whose `topology` or `core_scheduling`
  would change are refused before side effects; live CPU/memory resize remains
  unsupported per ADR-052.
- **No `standard` claim beyond existing behavior.** `standard` resolves to
  absent placement fields and preserves historical payload bytes; this is not
  a performance guarantee.
- **No cross-host or full-stack qualification.** No `chvctl -> BFF -> CP ->
  agent -> nwd` end-to-end run, live KVM guest boot with explicit topology,
  or cross-host migration test was performed for slice 1.

## What is covered by focused tests only

The implementation is covered by unit/focused tests in the affected crates for:
exact Cloud Hypervisor v53 `cpus` JSON with absent placement, explicit
topology, and exact `Vm`/`Vcpu`/`Off` core scheduling strings; strict rejection
of partial/unknown topology fields and invalid scheduling spellings; topology
bounds/product/vCPU-cap validation; named-profile boundary resolution
(`standard` clears/sets nothing supported; `dedicated`/`numa-aligned` fail
closed unsupported); Core/legacy conversion/update/resize parity; legacy
cache import and projection round trips; stopped next-boot persistence
(preserve/replace/clear including clearing explicit default-shaped topology
and refusing legacy resize of `(1,vcpus,1,1)`; malformed persisted topology
bounds fail-closed; mismatch refusal); running placement-change refusal before
config/VMM side effects; restore config normalization/mismatch refusal
(including documented derived-default topology/default `Vm` equivalence to
absence); and migration preflight refusal for explicit placement.

These tests prove serialization, validation, persistence, and refusal behavior
only. They do not substitute for the host/guest qualification needed by ADR-055
slices 2–4. ADR-055 remains **Proposed** and this evidence file claims no
production performance, isolation, NUMA, hugepage, or migration capability.

# ADR-054 — Virtio-Balloon and Memory Reclaim

- **Status:** Accepted (implemented; scoped live qualification recorded in
  [`docs/evidence/virtio-balloon-live-1254.md`](../../evidence/virtio-balloon-live-1254.md))
- **Date:** 2026-12-26 (qualified 2026-12-27)
- **Issue:** #1254 (Wave 4 lane L1)
- **Related:** [ADR-052](052-live-vm-cpu-memory-hotplug-reservations.md),
  [ADR-031](031-shared-storage-migration-substrate.md) (storage formats), [ADR-050](050-retire-legacy-authority.md)

## Context

Cloud Hypervisor v53 exposes a `virtio-balloon` device through its top-level
`balloon` create payload and an additive `desired_balloon` field on
`PUT /api/v1/vm.resize`. The device lets a cooperative guest return memory to
the host (free-page reporting) and shrink/grow its balloon target
(`deflate_on_oom`). This platform has no memory overcommit controller; balloon
is a per-VM reclaim/cooperation feature only.

## Decision

### Opt-in and defaults

- Balloon is **opt-in per VM**. Absent configuration (`None`, SQL NULLs) attaches
  no device. The historical `vm.create` payload and all carrier bytes remain
  **byte-identical** when absent.
- When configured, defaults are:
  - `enabled = true` (must be `true`; omission of the whole object is the
    opt-out — `{ "enabled": false }` is refused, mirroring vsock);
  - `size_bytes = 0`;
  - `deflate_on_oom = true`;
  - `free_page_reporting = true`.
- An explicit defaults object (`{}` or all-default fields) is meaningful and
  must remain present: it enables the device with target size 0. Unlike disk
  QoS, a configured balloon is never collapsed to absent.

### Validation and bounds

- `size_bytes` must fit SQLite's signed 64-bit integer bound.
- The balloon target must be **strictly less than** the VM's configured guest
  memory (`0 <= size_bytes < memory_bytes`). Cloud Hypervisor rejects
  `size >= RAM`, and zero is valid only with positive VM memory. This is the
  coherent zero-size/headroom rule enforced at every boundary (Core
  definition, legacy spec, CP desired state, runtime create and resize).
- Resize target mutations are validated against the VM's current configured
  memory and require the VM to already have a configured balloon device. A VM
  without balloon refuses a balloon target mutation (typed error) rather than
  silently attaching or ignoring a device.
- Balloon target resize is a distinct operation from compute (vCPU/memory)
  resize and cannot be combined with it in one request.
- Balloon device features (`enabled`, `deflate_on_oom`, `free_page_reporting`)
  are create-time immutable. Only `size_bytes` is mutable after create.
- No memory overcommit accounting is introduced. The balloon does not reserve
  host memory, alter placement accounting, or promise guest RSS.

### Carriers and persistence

- Shared vocabulary lives in `chv-common::balloon::BalloonConfig`, with CH JSON
  conversion (`size`, `deflate_on_oom`, `free_page_reporting`).
- Legacy `VmSpec`, Core `VmDefinition`, `AgentVmSpec`, and
  `chv-hypervisor-api::VmConfig` carry additive `balloon` fields
  (`skip_serializing_if = None`), pinned by parity/absent-byte tests.
- CP additive migration `0113_vm_balloon.sql` adds nullable typed columns on
  `vm_desired_state`: `balloon_enabled`, `balloon_size_bytes`,
  `balloon_deflate_on_oom`, `balloon_free_page_reporting`. All NULL preserves
  historical rows and dispatch. No historical migration or pinned hash is
  edited.
- `ResizeVmRequest` gains additive
  `optional uint64 desired_balloon_bytes = 6`; CP persists the new target in
  `vm_desired_state` and dispatches through the existing generation ≥ 2
  Core `UpdateVm` path. Core classifies the authoritative effect as
  `BalloonTargetChanged` (compute unchanged, balloon target changed) and the
  runtime invokes the adapter's live balloon resize seam.

### Runtime behavior

- Create emits the CH `balloon` object **only when configured**, as the
  canonical three-key object (`size`, `deflate_on_oom`,
  `free_page_reporting`); a VM respawn replays it.
- Migrated/adopted `vm-config.json` payloads persisted from Cloud Hypervisor
  v53 `vm.info` can additionally carry v53's flattened PCI common fields
  (`id`, `iommu`, `pci_segment`, `pci_device_id`), typically default-valued
  such as `pci_segment: 0`. Persisted balloon validation and mutation require
  the three canonical keys, accept only strict default-valued PCI common
  fields, preserve them when rewriting only `size`, and refuse unknown keys,
  missing required keys, malformed types/ranges, and non-default PCI fields
  fail-closed.
- Restore/snapshot config normalization accepts that canonical `balloon`
  object plus Cloud Hypervisor v53's optional flattened PCI common fields
  (`id`, `iommu`, `pci_segment`, `pci_device_id`; no unknown keys). PCI
  defaults (`iommu: false`, `pci_segment: 0`, null optional ids) are stripped
  so a v53 snapshot matches the persisted three-key config, while non-default
  PCI fields are retained and validated; snapshot/persisted drift, invalid PCI
  placement, malformed types, and reserved/duplicate device ids are refused
  fail-closed.
- Live target mutation runs under the per-VM lifecycle lock, reads
  `vm.info`, requires a Running VMM and configured balloon, checks bounds
  against live configured memory, and issues
  `PUT /api/v1/vm.resize {"desired_balloon": N}`. It never restarts the VM.
  Pre-send failures are definitive; post-send ambiguity remains
  `OutcomeUnknown`. Persisted `vm-config.json` is converged to the new target.
- `VmInfo` gains additive `memory_actual_size` parsed from `vm.info`'s
  top-level `memory_actual_size`. Readback reports configured/target balloon
  size from desired state and actual memory from this live source; no guest
  RSS or ballooned-memory claim is fabricated.

### BFF and CLI

- Existing operator VM mutation surface rejects balloon for non-admin users
  before ownership/audit/dispatch; admin-only audited action
  `"balloon"` accepts `balloon_size_bytes` and an optional idempotent
  `operation_id` (same exact-replay semantics as NMI).
- Validation and "VM lacks balloon" refusal occur before journaling/audit
  commit. Readback exposes target (`balloon_size_bytes`) and, when reported,
  actual memory (`memory_actual_bytes`); absence is truthful `null`, never 0.
- CLI `chvctl vm balloon` (and create flags) carries the same validated
  fields. Focused metrics/read-model fields are additive.

### Interaction with hugepages, shared memory, migration, snapshots

- Hugepage and shared-memory VMs: balloon is allowed but only as explicit
  opt-in; a balloon target below RAM is validated. Reclaim behavior on
  hugepage-backed memory is guest-dependent and **not qualified** here.
- Snapshot/restore: the `balloon` config object must be present identically in
  snapshot and persisted config after strict normalization (including stripping
  Cloud Hypervisor v53 PCI common defaults); non-default PCI drift or mismatch
  is refused.
- Migration: the desired definition carries the full balloon config; the
  runtime's restore/migration config comparison preserves it and refuses a
  source/destination mismatch. The scoped live evidence covers same-host
  `unix:` migration with `memory.shared=true` and serial `Off` preserving the
  balloon target/config and allowing post-migration target mutation; other
  migration modes, serial-console migration, and hugepage reclaim are not
  claimed.
- Overcommit policy: reclaim only. No host accounting, cgroup, or
  overcommit-controller behavior.

## Qualification

Scoped live nested-KVM qualification is recorded in
[`docs/evidence/virtio-balloon-live-1254.md`](../../evidence/virtio-balloon-live-1254.md)
for: free-page-reporting host RSS drop after guest free, live inflate
reduction (observed to 581 MiB at a 512 MiB target when polling stopped) and
deflate recovery to configured RAM, same-host snapshot/restore/resume with a
non-zero balloon target and post-restore deflate, and same-host `unix:`
migration with `memory.shared=true` preserving the target/config and
post-migration deflate. Hugepage/shared-memory reclaim behavior, other
migration transports/contexts, full-stack API/UI/CLI metrics qualification, and
automatic overcommit remain **not claimed**; the evidence document lists the
explicit non-claims.

## Consequences

- Operators opt in at create and may retarget live under admin authority.
- Legacy payloads and rows stay unchanged when balloon is absent.
- Invalid combinations fail closed before journaling or VMM side effects.

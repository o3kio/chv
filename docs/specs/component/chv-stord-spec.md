# `chv-stord` Component Spec

> **Transition status:** ADR-028 selects Volvisor as CHV's storage lifecycle
> and provider authority. This specification describes the shipped legacy
> storage path and remains binding for volumes explicitly assigned to
> `chv-stord`; it is not the target for new storage capabilities.

## Purpose
`chv-stord` is the current host-side storage service. After the ADR-028 owner
transition, it becomes the compatibility boundary for legacy-owned volume
attach/open/serve and lifecycle hooks.

## MVP-1 storage classes
- local qcow2/raw file
- local block/LVM
- iSCSI block (adapter implemented; selectable via `backend_type = "iscsi"`)
- Ceph RBD (adapter implemented; selectable via `backend_type = "ceph"`)

## Responsibilities
- open and close volumes
- attach and detach volumes for VMs
- expose block endpoints for Cloud Hypervisor integration
- resize hooks
- snapshot preparation hooks
- clone preparation hooks
- publish volume health
- publish storage metrics
- apply per-device runtime policy
- serve only volumes explicitly assigned to the legacy storage owner

## Non-goals
- no global storage scheduler
- no distributed replication controller
- no control-plane client responsibilities
- no VM lifecycle management

## Online resize and disk-attach contract (ADR-053; O2a/O2b default-off/unqualified)

[ADR-053](../adr/053-online-volume-and-network-attachment.md) defines the
online attached-resize contract. O2a implements the local raw stord path only
behind a default-false internal CP/BFF gate; the agent does not advertise the
`online-volume-resize` compatibility token, CP/BFF admission requires the owning
node's exact durable capability report (additive CP migration
`0107_node_feature_capabilities.sql`), no UI/CLI control exists, and no
live-KVM qualification is claimed. Default online requests are refused before
reaching stord. Offline Core-managed `ResizeVolume` remains session-free and
refuses any open/ambiguous session (`ensure_no_session_for_core_resize`); only
explicit legacy session-first requests use a session.

The implemented O2a online path keeps the per-volume `mutation_guard` and
durable `volume_mutation_claims` kind `resize` while binding the online flag,
owning `attached_vm_id`, exact `attachment_id`, old/new sizes, and canonical
options into the claim digest; it reuses the existing Core `events` table for
runtime step evidence with no new Core migration (additive CP migration
`0107_node_feature_capabilities.sql` persists durable node capability reports).
It must accept **only** the single active session keyed by
`(volume_id, attachment_handle = attachment_id)` whose `vm_id` equals the
attached VM and whose export path/class/kind match the canonical local raw
`data` carrier; missing, extra, unbound, wrong-owner, mismatched, or
copy/volume-copy sessions fail closed. It grows the backing artifact to exact
new size with file+parent sync while keeping that session open, never closes/
detaches/reports the device resize, and its pending recovery commits only on
exact new-size/no-`.part` evidence and never closes a live session on
ambiguity. Old/offline callers (absent/false online) retain the session-free
refusal and byte-compatible digests. Runtime storage-then-device ordering,
partial storage-grown/device-pending retry, and ambiguous/`InspectRequired`
handling follow ADR-053; see
[`row-16-volume-resize.md`](../../design/row-16-volume-resize.md).

O2b adds the online disk-attach storage seam on the same default-false internal
gate (agent does not advertise `online-volume-attach`; CP/BFF require exact
durable owning-node capability via reused CP migration
`0107_node_feature_capabilities.sql`; no new Core/CP migration). Additive
`OpenVolumeRequest.attachment_id` requires a safe explicit id when online intent
is set and refuses an already-attached/conflicting existing session; stord uses
that exact id as the protocol `attachment_handle`, keeps the backend-derived
device handle separately (persisted in the session store's `backend_handle`
column with local SQLite auto-migration), and routes attach/detach/close/resize/
snapshot/migration operations through the backend handle. Exact-id replay is
idempotent for the same volume/VM identity, a different id conflicts, and an
empty/absent id preserves legacy behavior. Stord does no stopped/next-boot
staging; runtime proves observed VMM device presence after `adapter.add_disk`
and records durable step evidence in existing Core events. Proven-not-applied
device failure unwinds the new session via detach/close; ambiguous outcomes
preserve the session for `InspectRequired`. No live-KVM qualification or guest
filesystem automation is claimed.

## Required properties
- typed local API over Unix socket
- idempotent open/close behavior for repeated desired attachment intent
- reconstructable runtime state
- explicit error codes
- structured logging
- per-volume health visibility

## Security requirements
- dedicated service account
- restricted Unix socket permissions
- minimal filesystem visibility
- explicit device/path allowlists
- capability drop and sandboxing where possible

## Recovery model
- existing VMs should continue where safe if service restarts
- session/runtime state should be rebuilt from durable metadata plus local cache

## Implementation Status

| Area | Status |
|---|---|
| Local qcow2/raw file backend | Active implementation path |
| Local block/LVM backend | Active implementation path |
| iSCSI backend | Implemented; full `StorageBackend` trait with `iscsiadm`/`targetcli` integration |
| Ceph RBD backend | Implemented; full `StorageBackend` trait with `rbd` CLI integration |
| Disk migration bulk copy, flow control, CRC, resumability | Implemented |
| Prometheus `/metrics` listener (`metrics_bind`, loopback default `127.0.0.1:9101`) | Implemented (#657) |
| Disk migration dirty sync rounds and convergence reporting | Implemented; `MigrationTaskTable` tracks rounds, dirty blocks, bytes transferred |
| Paused final dirty flush | Implemented; `MigrationSender` pauses at `PausedFinalSync`, signals via watch channel, waits for agent `resume_disk_migration` |
| Pause-first mode (issue #394 Option C) | Implemented; `TriggerDiskMigrationRequest.pause_first` moves the same handshake before bulk copy (`PausedPreCopy`, zero bytes transferred); sender fails closed `failed_precondition` without a task; pause channel latches for senders not yet at their gate. Since #656 the user-facing API/UI/chvctl require `true` (live migration fails closed) until #394 is proven — see `disk-migration-protocol-spec.md` |

New storage capabilities and provider ownership are developed against
Volvisor per [ADR-028](../adr/028-volvisor-storage-orchestration.md). Existing
`chv-stord` behavior remains available only during the explicit ownership
transition; no volume may be mutated by both services.

# Plan: stable SMBIOS platform identity (`#1250`)

**Status:** bounded execution plan recorded before implementation.
**Scope:** issue `#1250`, part of epic `#1244`.
**Branch/worktree:** `feat/1250-platform-identity` in `/root/chv-1250`, based on
`origin/main@f8e135e6`.

This document is a plan only. Implementation follows after this commit.

## Goal

Give every CHV VM a stable, CHV-owned SMBIOS identity:

- `platform.system_uuid` is a canonical lowercase UUID persisted per VM and
  shared by CP legacy dispatch, Core `VmDefinition`, agent `VmSpec`,
  `vm-config.json`, restore/migration comparison, and VM detail read models.
- `platform.system_serial_number` is the durable CHV VM id.
- The v53 payload uses the canonical OpenAPI field names `system_uuid`,
  `system_serial_number`, and (when configured) `oem_strings`; the legacy
  aliases `uuid`/`serial_number` are not emitted by CHV.
- Existing `platform.kvm_hyperv` emission is merged into one `platform` object,
  never overwritten.

## Storage and compatibility decisions

1. **CP storage.** Add CP migration
   `0110_vm_platform_identity.sql` adding nullable
   `vm_desired_state.platform_uuid TEXT`. Migration `0109` is reserved for the
   in-flight P7-6 node-rehome branch; do not renumber or edit `0109`. The
   migration backfills every existing row once with a generated RFC-4122 v4
   UUID. No Core SQL migration is needed because Core persists
   `VmDefinition` as JSON.
2. **Assignment once.** BFF and gRPC create paths generate a server-side UUID
   at create time. `DesiredStateRepository` also provides an atomic
   `ensure_vm_platform_uuid` helper (single conditional update + read) used at
   dispatch for rows created before the column existed or inserted directly.
   A persisted value is never regenerated or client-overwritable.
3. **One-time Core assignment.** `VmDefinition` gains an optional
   `platform: Option<PlatformIdentity>` field with serde default/skip-None so
   pre-change journals parse unchanged. `UpdateVm` and the legacy Core adapter
   may transition `None -> Some(validated identity)` exactly once; any change
   to an already-set identity or removal is refused. Because this is not a
   compute change, Core classifies it metadata-only and does not touch a live
   VMM; it applies on the next cold boot/respawn. Existing VMs therefore get a
   persisted identity on their next dispatch and guest-visible identity on
   their next cold boot. Pre-existing snapshots retaining a no-identity
   snapshot/persisted config remain fail-closed rather than being silently
   rewritten; new snapshots/restores/migrations preserve the identity.
4. **Shared validation/type.** Add one `chv_common::platform::PlatformIdentity`
   (`uuid`, default empty `oem_strings`) plus validation helpers:
   - canonical lowercase hyphenated 36-byte UUID with hex groups
     `8-4-4-4-12`;
   - VM-id serial 1..=64 printable ASCII bytes, no controls/NUL (CHV VM ids
     are 32 lowercase hex bytes);
   - optional `oem_strings` max 8 entries, each 1..=64 printable ASCII bytes
     with no controls/NUL; empty means omitted.
   `cellhv-core-types`, agent/core specs, control-plane store/service, BFF,
   and runtime use this one type/validator; Core/legacy parity tests pin the
   rules. No `Cargo.lock` dependency addition is required.
5. **downgrade/rollout boundary.** Legacy agent `VmSpec` is serde-tolerant and
   nodecache `LegacyVmSpec` is not; update nodecache/cache projection with the
   additive field. Older agents ignore an unknown field, so the PR explicitly
   states that agents must be upgraded with the control plane for newly created
   VMs to receive identity; no live guest is retroactively changed.

## Implementation slices

1. **Shared model/validation** in `crates/chv-common/src/platform.rs` (module
   export in `lib.rs`) with unit tests for valid/invalid UUIDs, serials, OEM
   bounds.
2. **CP persistence/create/read**:
   - migration `cmd/chv-controlplane/migrations/0110_vm_platform_identity.sql`
     (add column + backfill UUIDv4 rows);
   - `DesiredStateRepository` upsert/input/select and atomic ensure helper;
   - BFF create inserts generated UUID; gRPC `lifecycle::create_vm` supplies
     one; orchestrator dispatch selects/ensures and emits `platform` in
     `AgentVmSpec`;
   - `migration_core::build_core_destination_definition` selects and emits the
     same `platform` identity;
   - BFF VM detail returns read-only `platform_uuid`; update
     `proto/webui/webui-bff.proto` `VmSummary` additively if gRPC mapping
     carries VM detail fields.
3. **Core/legacy/agent carry-through**:
   - `VmSpec`/`AgentVmSpec`/`LegacyVmSpec`/cache projection carry optional
     `platform`;
   - Core `VmDefinition`/`RawVmDefinition` carry optional `platform`; validate;
   - Core update authority and `reject_immutable_update_changes` allow the
     one-time `None -> Some` assignment only and reject drift/removal;
   - `VmConfig` gains `platform_identity: Option<PlatformIdentity>`; populate
     from all legacy, reconciler, and Core runtime constructors.
4. **Runtime payload and restore marker**:
   - `build_vm_create_payload` emits a single merged `platform` object with
     canonical `system_uuid`, `system_serial_number = vm_id`, optional
     `oem_strings`, and existing `kvm_hyperv`; when no identity is configured,
     preserve pre-change payload bytes (only optional `kvm_hyperv`).
   - Validate serial/identity before payload mutation.
   - Add restore-marker tests for canonical/alias equality, mismatch refusal,
     `kvm_hyperv` + identity coexistence, and old no-identity persisted configs.
   - Ensure snapshot/migration comparison uses the normalized platform values.
5. **UI**:
   - `ui/src/lib/bff/types.ts` adds `platform_uuid?: string | null`;
   - VM detail model and technical/summary surface show a read-only
     "Guest platform UUID" (and VM id is already shown as stable instance ID);
     extract helpers if needed and follow existing UI test patterns.
6. **Documentation**:
   - update Cloud Hypervisor v53 reference/contract notes with canonical
     `system_uuid`/`system_serial_number`/`oem_strings` keys and backfill /
     next-cold-boot semantics;
   - do not edit `CHANGELOG.md` or lockfiles.

## Validation and evidence

- Targeted unit/integration tests:
  - `cargo test -p chv-common platform`
  - `cargo test -p cellhv-core-types` (round-trip/old-journal/validation)
  - `cargo test -p cellhv-core-operations` (immutable/one-time identity)
  - `cargo test -p chv-agent-core` (legacy adapter parity, nodecache/cache)
  - `cargo test -p chv-controlplane-service` (orchestrator/migration identity)
  - `cargo test -p chv-webui-bff` (create/detail)
  - `cargo test -p chv-agent-runtime-ch platform` and `restore_marker`
- UI: `cd ui && npm run check && npm test && npm run build` (Node 22).
- Guest qualification on local `/dev/kvm` + pinned CH v53.0: if a guest can be
  booted, capture `dmidecode -s system-uuid` and
  `dmidecode -s system-serial-number` evidence matching the persisted VM id/
  UUID; if not possible, state qualification remains open explicitly.
- Before PR: independent read-only review loop until `NO FINDINGS`, then full
  workspace gates (`cargo fmt --all -- --check`, nextest workspace, doctests,
  workspace clippy, UI gates, docs-check) and PR with `Refs #1250`, high-risk
  disclosure (identity/restore/migration plus CP schema migration), evidence,
  rollback, and non-claims.

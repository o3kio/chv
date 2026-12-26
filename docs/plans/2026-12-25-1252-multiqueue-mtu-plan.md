# Wave 1 plan: #1252a virtio multiqueue and #1252b network MTU propagation

**Status:** bounded execution plan recorded 2026-12-25 before implementation.
**Issues:** #1252 (`perf: virtio multiqueue for disks/NICs and propagate network
MTU to the guest NIC`). Split into two independently reviewable PRs:
**#1252a multiqueue** and **#1252b MTU propagation**.

**Baseline:** `main@cee9a380`. Pinned Cloud Hypervisor is v53.0. No database
migration is required for either lane.

**Wave 1 selection note:** read-only planning showed `#1253` (`direct_kernel`)
requires a new versioned boot contract, content-addressed artifact store, CP
migration, image boot-set preparation/import, capability gating, migration
digest verification, and unpatched-image KVM qualification. `#1259`
(`prefault`/`OnDemand`) requires a cross-process snapshot-delete lifetime guard
and staged qualification. Both are larger high-risk lanes and are deferred to a
later wave. Wave 1 therefore delivers the bounded, spicy `#1252` slices, then
finishes `#1249`.

## 1. #1252a — virtio multiqueue for disks and NICs

### 1.1 Scope and decisions

- **No new operator override/API/CLI/UI surface.** The issue's optional
  `HypervisorOverrides` override is explicitly deferred unless a concrete
  operator need is stated. Queue counts are deterministic CHV defaults derived
  from the VM's boot vCPU count.
- **Chosen concurrency cap `N = 4`.**
  - Disk: `num_queues = min(boot_vcpus, 4)`, `queue_size = 128` (CH default).
  - NIC: `num_queues = 2 * min(boot_vcpus, 4)` (RX/TX pair; CH default is 2),
    `queue_size = 256` (CH default).
  - A 1-vCPU VM therefore gets disk `1` and net `2`; a 4+ vCPU VM gets disk
    `4` and net `8`.
- **Apply at create and live hot-add:** `vm.create` payload, `vm.add-disk`,
  and `vm.add-net` use the same derivation. The cloud-init seed ISO stays a
  serial-less read-only raw disk and is not a multiqueue data disk.
- **Defaults omitted when equal to CH defaults** to keep legacy payload bytes
  stable where possible: omit disk keys for `1/128`, omit net keys for `2/256`.
  Non-default values are emitted as explicit CH v53 `num_queues`/`queue_size`
  keys.
- **Persistence and respawn:** persist the emitted queue values in
  `vm-config.json` for new payloads and hot-added entries. Existing persisted
  payloads without queue keys remain valid and normalize to CH defaults; they
  are not retroactively rewritten and keep their old runtime behavior until
  cold boot/config regeneration. A VMM respawn replays the persisted payload
  unchanged.
- **Replay/idempotency:** live add-disk/add-net inspection must compare
  normalized queue values with the requested effective values. A live device
  with different queueing is a conflict/uninspectable refusal, not an
  idempotent `already-present` success. Existing malformed/ambiguous device
  handling stays fail-closed.
- **Snapshot/restore/migration comparison:** `restore_marker.rs` already
  normalizes disk `num_queues/queue_size` (defaults `1/128`) and net
  `num_queues/queue_size` (defaults `2/256`) and validates bounds. New payloads
  are persisted in `vm-config.json`; exact normalization/comparison means a
  queue difference is a definition mismatch. Do not relax the comparison.
- **Validation:** enforce CH/restore-marker bounds before sending CH requests
  (power-of-two queue sizes, disk queues `>=1` and `<= boot_vcpus`, net queues
  `>=2`, even, and pairs `<= boot_vcpus`). Boot vCPUs come from the durable
  persisted `cpus.boot` value (same source used later by hot-add persistence).
  If the persisted config is unreadable/malformed where derivation is needed,
  fail closed before `vm.add-disk`/`vm.add-net` rather than guessing defaults.
- **Offloads:** unchanged; no explicit `offload_*` flags in this slice.
- **Non-claims:** no benchmark throughput guarantee yet; no live queue
  mutation of an already-running device; no Windows guest qualification; no
  per-VM override; no claim that pre-existing persisted configs retroactively
  gain queues without cold boot/config regeneration.

### 1.2 Bounded implementation files

- `crates/chv-agent-runtime-ch/src/process.rs`:
  - Add a single internal queue-derivation/validation helper (boot vCPUs → disk
    and net effective `num_queues/queue_size`).
  - Create payload (`build_vm_create_payload`): emit non-default queue keys for
    data disks and NICs; keep seed ISO unchanged.
  - Hot-add disk/net: compute effective values from persisted `cpus.boot` under
    the per-VM lifecycle lock; fail closed on unreadable/malformed config.
  - `add_disk_body` / add-net body / persisted config writers/verifiers: emit,
    write, read back, and verify normalized queue fields; update existing
    entries only with the same effective intent.
  - Live disk/net inspection + replay decisions: include queue fields in
    normalized live-vs-requested comparison and refusal messages/markers
    without leaking host paths.
  - Helper to read boot vCPUs safely from persisted payload.
- `crates/chv-agent-runtime-ch/src/restore_marker.rs`:
  - Keep existing normalization; add explicit default-vs-explicit equality and
    non-default round-trip/snapshot-mismatch tests. Tighten net even-queue
    validation only if required consistently (preserve old-payload compatibility).
- Focused tests in `process.rs` / `restore_marker.rs` (and any affected
  `core_runtime_test.rs` fixtures): exact payload JSON for create (disk/net
  default and non-default vCPU counts), exact hot-add bodies, persisted config
  + respawn replay, queue mismatch refusal on replay, old payload/no-fields
  compatibility, snapshot/restore mismatch, and invalid derivation failure
  before any CH HTTP call.

No changes planned to Core types, CP/desired-state schema, BFF, CLI, UI,
lockfiles, or CHANGELOG.

### 1.2a Implementation amendment (2026-12-26): nwd TAP multiqueue requirement

Live qualification against pinned CH v53.0 exposed a host-TAP contract not in
the original bounded plan: CH's `net_util/src/open_tap.rs::check_mq_support`
requires the existing TAP's `IFF_MULTI_QUEUE` flag to match the virtio-net
queue-pair count. Specifically, for a 4-vCPU VM (`net num_queues = 8`,
4 queue pairs) CH refuses a plain TAP with `MultiQueueNoTapSupport`, while for
a 1-vCPU/legacy payload (`net num_queues = 2`, 1 queue pair) CH refuses a
`multi_queue` TAP with `MultiQueueNoDeviceSupport`. nwd previously always
created plain TAPs; unconditionally creating `multi_queue` TAPs instead would
break 1-vCPU VMs and unchanged legacy payloads.

The bounded implementation therefore adds one additive internal node-API field
`AttachVmNicRequest.multi_queue` (proto field 4, default false = plain TAP) and
threads the per-NIC decision from the runtime/agent callers through
`HostResourceController` to nwd. Derivation remains the single runtime queue
helper from persisted `cpus.boot_vcpus` (or from the existing persisted net
entry when reattaching a previous port during rollback): new/replaced/online
NICs use the effective net queue layout, while legacy no-queue entries
normalize to CH's default 2 queues and stay on plain TAPs. `multi_queue` is a
TAP-creation hint only: existing TAPs are reused as-is. Older plain TAPs
therefore cannot be upgraded in place and must be deleted/recreated before a
multiqueue cold boot; mixed-version old nwd ignores the additive field and
keeps creating plain TAPs (documented deployment caveat). A stopped-VM
same-port replace whose queue layout changes pre-detaches the existing port so
nwd recreates the TAP with the requested flag, and restores the old port on
failure. Running devices are never mutated in place.

No public API, CP/desired-state schema, DB migration, CLI/UI surface, or
lockfile change is introduced by this amendment.

### 1.2b Re-review hardening amendment (2026-12-26)

The review loop tightened four runtime/agent behaviors within the same bounded
scope (still no DB/API/CLI/UI/lockfile/CHANGELOG changes):

- **Create identity and metadata:** `VmNicConfig` gains an optional `id` that
  build emits as `net[].id` only when present, keeping legacy payload bytes
  identical when serialized without it. Core and legacy creates persist the
  encoded `<attachment_id>::<network_ref>` port id and matching
  `network-attachments.json` sidecar through a shared confined-write helper;
  durable create persistence requires an emitted NIC id and create persistence
  failures hard-fail and unwind partial runtime state.
- **Memory-only compute validation:** stopped-VM compute updates validate the
  full persisted device projection (disks/NICs/queues) before any no-op return
  or write, so malformed devices fail closed with zero nwd calls while valid
  memory-only updates preserve payload/device bytes and perform no queue
  rewrite.
- **Cancellation-safe rollback:** once TAP rollback starts, restorations run
  non-cancellably in a detached task that owns the lifecycle guard until all
  restores finish, preventing replay/duplicate detach/reattach after caller
  cancellation while preserving lifecycle serialization and error
  classification.
- **Legacy caveat:** pre-existing id-less persisted VMs (no encoded
  `net[].id`/sidecar metadata) remain bootable and valid for memory-only/no-op
  updates but continue to fail closed when a queue-flag change would require
  resolving NIC identity; documented in `docs/OPERATIONS.md` and the evidence
  file.

### 1.2c Re-review identity/cleanup hardening amendment (2026-12-26)

The final review closed two identity-version gaps within the same bounded scope
(no DB/API/CLI/UI/lockfile/CHANGELOG changes):

- **Projection/delete identity:** Core NodeCache projection now stores the
  encoded `<attachment_id>::<network_ref>` nwd port id for create/attach/
  replace/detach, with bidirectional matching for legacy rows that converge on
  reprojection. Restart-delete fallback and agent cleanup consult durable
  `vm-config.json` / `network-attachments.json` artifacts through a shared
  fail-closed persisted-identity resolver before the adapter removes them;
  conflicting/ambiguous identities return typed `Conflict` instead of detaching
  a bare id and leaking the encoded TAP/DHCP reservation. Pre-#1252a id-less
  payloads remain compatible by unique-MAC mapping to the legacy bare
  `{vm_id}-{network_id}` nwd id. Delete/orphan cleanup removes the sidecar with
  the persisted config.
- **Migration-authority metadata fallback:** the fallback previously always
  synthesized the legacy `nic_id(vm_id, network_ref)`; it now resolves the
  persisted identity version (`network_port_id` for encoded attachments, legacy
  bare id only for legacy id-less/old-format payloads) and fails closed when
  durable evidence is missing, conflicting, or ambiguous. Tests cover encoded,
  legacy, ambiguous/missing, and migration-validator encoded/legacy round-trip.

### 1.3 Validation and qualification

Targeted gates:
- `cargo test -p chv-agent-runtime-ch multiqueue`
- `cargo test -p chv-agent-runtime-ch payload`
- `cargo test -p chv-agent-runtime-ch restore_marker`
- `cargo test -p chv-agent-runtime-ch hot_add`
- `cargo clippy -p chv-agent-runtime-ch --all-targets -- -D warnings`
- `cargo fmt --all -- --check`

Live qualification on local `/dev/kvm` + pinned CH v53.0 (record evidence in
`docs/evidence/virtio-multiqueue-v53.0.md`):
- Boot a 4-vCPU Linux guest with a data disk and NIC; show multiple virtio-blk
  queues (`/sys/block/vda/mq/` or data disk) and multiple net channels
  (`ethtool -l eth0`).
- Capture `vm.info` / payload showing the expected `num_queues`/`queue_size`.
- Run a short before/after fio/iperf note if the guest tools/images permit;
  otherwise record honestly that benchmark evidence remains open and keep the
  issue open rather than claiming performance.
- Verify old no-queue persisted config still boots/respawns unchanged.

## 2. #1252b — network MTU propagation to guest NIC (next PR)

### 2.1 Scope

No new VM-side MTU API/CLI/UI: network MTU already exists in network
create/update/BFF/CLI/UI and Core/agent/nwd topology. Propagate that existing
effective MTU end-to-end:

1. **nwd datapath:** apply effective network MTU to bridge/TAP for plain tenant
   networks as well as access/fabric networks; reassert MTU on `l2.mtu` changes;
   emit/replace/remove dnsmasq `dhcp-option=26,<mtu>` from effective network
   MTU; fix `EnsureDhcpScope.mtu` ignored, early-return on MTU-only changes, and
   scope config rendering.
2. **Agent/nwd plumbing:** populate `DhcpScope.mtu` from network fragment/state
   instead of hardcoded `0`; keep `TopologySpec.mtu` propagation.
3. **CH runtime/cloud-init/sidecar:** carry optional effective MTU on
   `VmNicConfig`/`AddNetParams` (non-default only; 1500/None omitted to preserve
   legacy bytes), emit CH `NetConfig.mtu` only when pinned v53 supports/needs
   it and non-default, render `mtu:` in cloud-init v2 `network-config`, preserve
   MTU through `network-attachments.json` sidecar (`#[serde(default)]`), seed
   rebuild/recovery, online/stopped/replace/reattach/migration NIC paths, and
   live hot-add inspection/replay.
4. **Compatibility/restore:** keep default 1500 absent/omitted; canonicalize
   absent-vs-1500 consistently in restore/snapshot comparison; document that
   networks already configured with non-1500 MTU get corrected enforcement and
   existing guests need seed rebuild/reboot to pick up guest-side MTU.
5. **Non-claims:** no per-NIC MTU override; no benchmark claim; no claim for
   pre-existing guests until reboot/seed rebuild; no DB migration.

### 2.2 Validation and qualification

- nwd tests for bridge/TAP MTU, DHCP option 26 render/change/remove/early-return,
  topology MTU reassert, and uplink/fabric validation.
- agent/runtime tests for fragment→topology/DHCP MTU, cloud-init `mtu:`
  rendering, sidecar persistence/recovery, seed rebuild, hot-add replay MTU
  mismatch, snapshot/restore default-omission equivalence, migration source/
  destination preservation.
- Cross-layer existing BFF/CLI/UI network-MTU tests stay green.
- Live CH v53 qualification on a VXLAN/MTU network if the lab topology permits:
  guest NIC MTU for DHCP and static cloud-init; if full nwd/VXLAN qualification
  is not available, record exact scope and keep the issue open for missing
  acceptance evidence.

## 3. Delivery protocol

1. Implement #1252a first in `/root/chv-1252a`; targeted checks; independent
   review loop(s) to `NO FINDINGS`; fix findings and re-review.
2. Open PR for #1252a only after review completion with `Refs #1252`, evidence,
   compatibility/non-claims; wait for checks/approval and merge.
3. Sync `main`, then create the #1252b worktree/branch from merged main and
   implement using this plan's §2 scope, review loop, gates, qualification, and
   open its PR.
4. Do not edit `CHANGELOG.md`, `Cargo.lock`, `ui/package-lock.json`, or
   historical migration pins.

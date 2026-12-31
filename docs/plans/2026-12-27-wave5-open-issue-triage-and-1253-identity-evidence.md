# Wave 5 open-issue analysis and bounded execution plan (2026-12-27)

**Status:** analysis and bounded execution record. The selected lane is a
documentation/live-evidence increment for `#1253`; no production code or
migration changed in this wave.
**Baseline:** `origin/main@6db401bb69c9bead0e38d9f1636099436046283d` (`Merge pull
request #1290 from o3kio/evidence/1254-balloon-live`). Current migration heads
are Core `0019_inject_nmi_operation.sql` and CP `0113_vm_balloon.sql`.

## 1. Open-issue inventory and triage (30 issues at baseline)

The open set was re-checked against GitHub and the merged history on
2026-12-27. Every remaining issue is qualification-gated, design-first,
maintainer-decision-gated, deferred post-stable, or a large pre-production
epic/tracking item. There is no remaining fast, easy, code-only bug fix that
can be implemented safely without a product decision or a bounded plan.

| Issue | Title / theme | Current state | Why it is not a quick code fix / next action |
|---|---|---|---|
| `#186` | VMware migration assessment + deterministic import path | Backlog (`enhancement`) | Needs assessment/design and import contract; not a bounded fix. |
| `#480` | Full-stack test scenario with nested virtualization | Testing backlog | Requires nested-virt lab scenario, not an isolated code change. |
| `#865` | E03 VLAN-aware cluster networking | Pre-production epic | Cross-layer networking epic; needs design/slices. |
| `#866` | E04 Snapshot and clone in core-managed mode | Pre-production epic | Large Core/CP/stord/runtime capability. |
| `#869` | E07 NFS storage class with single-writer lease | Pre-production epic | Storage/lease design and qualification. |
| `#870` | E08 Offline volume migration local to NFS | Pre-production epic | Depends on storage-class and migration design. |
| `#871` | E09 Live migration v1 (shared storage) | Pre-production epic | Broad migration epic; `#1246` is only the mTLS sub-lane. |
| `#872` | E10 Rolling upgrade and host evacuation | Pre-production epic | Orchestration/recovery epic. |
| `#873` | E11 Backup and restore v1 | Pre-production epic | New backup/restore product surface. |
| `#875` | E13 Hardening, scale, chaos, and field qualification | Pre-production epic | Field qualification program, not a code-only fix. |
| `#974` | Never-materialised boot-volume rows leak after `#1015` | Implementation blocked | Needs maintainer product/data-protection decision (standard `DeleteVolume` tombstone vs hard-delete) and Core-managed volume-destroy authority; design feedback explicitly rejects naive row delete. Deferred post-stable. |
| `#1024` | Migrate YAML parser to `serde-saphyr` 3.x deliberately | Deferred post-stable | Acceptance explicitly requires landing after stable `v0.4.0`; changes pinned YAML contract and tests/dependabot ignore. |
| `#1028` | Run `chv-stord` as dedicated `chv-stord` user | Deferred post-stable | Permission/privilege contract change explicitly post-v0.4.0; high-risk packaging/systemd contract. |
| `#1050` | Retire legacy non-core-managed lifecycle authority path | Pre-production epic | Multi-row authority retirement; each row has fences and tests. |
| `#1051` | Split oversized production modules | Refactor backlog | Large mechanical refactor across `orchestrator`, `agent_server`, `process`, `chv-agent`, `core-store`; high review risk, not a quick win. |
| `#1112` | E14 Active-passive control-plane replication and recovery | Pre-production epic | Needs replication/recovery design and fault testing. |
| `#1193` | Day-2 VM operations and ergonomics (WebUI + `chvctl`) | Tracking epic | Parent epic for `#1203`, `#1208`, `#1213`, etc.; remains open while children are open. |
| `#1203` | Resize attached disks: offline first, then online | Code merged; qualification-gated | Offline merged in `#1226`; online merged behind default-off capability gates in `#1231`, but acceptance requires lab evidence before advertising the capability. Needs live nested-KVM/guest-filesystem qualification, not more simple code. |
| `#1204` | Live CPU/memory implementation (ADR-052 design merged) | Design merged, unimplemented | High-risk hotplug/accounting/migration behavior across CP/agent/runtime; needs slice plan and lab evidence. |
| `#1208` | Real image upload streamed through BFF to stord with checksum | Design merged; decision-blocked | Plan `docs/plans/2026-12-24-1208-image-upload-design.md` lists maintainer decisions D1-D8 (streaming path, node-local semantics, backend restriction, checksum/size contract, quota/ownership/migration, legacy tab behavior, proto/tag coordination, reclaim). |
| `#1213` | ISO/CD-ROM attach and boot-order edit | Plan merged; decision-blocked | Plan `docs/plans/2026-12-24-1213-iso-cdrom-boot-order-plan.md` has seven open maintainer decisions (media source/path policy, read-only disk contract, boot-order/direct-kernel behavior, capability gate, create parity, cloud-init follow-up, migration slots). |
| `#1244` | EPIC: Cloud Hypervisor v53 capability parity | Tracking epic | Tracks child issues such as `#1246`, `#1253`, `#1256`, `#1257`, `#1260`; stays open while children remain. |
| `#1246` | Native TLS (`tls_dir`) for VMM migration memory stream | Implementation merged (`#1287`); unqualified | ADR-056 plus fail-closed implementation merged, but live nested-KVM migration and packet-capture qualification (both `shared_storage_memory` and `local_precopy` `tcp:` paths, mismatched-CA handshake, source-running rollback) is required. No simple code fix remains in this lane. |
| `#1253` | ADR-022 `direct_kernel` (initramfs + cmdline) | Implementation merged (`#1281`) and initial live evidence; unqualified | Remaining qualification gaps: live full-stack `chvctl -> BFF -> CP -> agent -> nwd`, live snapshot/restore, cross-host migration, full `chv-agent` process restart, broader distro/image family coverage. This wave closes the explicit reboot/stop-start boot-set digest and boot-identity reuse gap with a live KVM increment; issue stays open/unqualified. |
| `#1255` | VFIO PCI passthrough (GPU, SR-IOV VF, NVMe) | Design-first backlog | High-risk device assignment/iommu/security design; unstarted. |
| `#1256` | VM performance profiles: pinning, topology, core scheduling, hugepages, NUMA | ADR-055 + slice 1 merged; slices 2-4 open | Slice 1 (topology/core scheduling) merged in `#1284`. Slice 2 hugepage size/capacity requires host hugepage inventory, durable reservations across stopped/starting/running VMs, restore/migration preservation and destination preflight, likely additive CP migration and inventory/proto carriers; too large for a quick pass. |
| `#1257` | virtio-fs host directory shares with supervised virtiofsd | Design-first backlog | Needs threat model, daemon lifecycle, confinement and design. |
| `#1260` | Advanced CH device backends (vhost-user blk/net, vDPA, vfio-user, pmem, vsock hot-add) | Backlog | Product/design prioritization required; not a bounded implementation lane. |
| `#1261` | Confidential VMs with AMD SEV-SNP and IGVM | ADR backlog | New confidential-computing architecture/attestation design. |
| `#1262` | Tracking post-v53 Cloud Hypervisor features for next VMM re-qualification | Tracking backlog | Dependency/re-qualification tracking item. |

## 2. Prioritized "fast/easy/high-value" sequence

Because no remaining issue is an unblocked small code fix, the plan optimizes
for the smallest truthful increment that closes a named acceptance gap.

| Priority | Lane | Issue(s) | Why selected / dependency | Scope |
|---|---|---|---|---|
| P0 (this wave) | Live boot-identity reuse evidence increment | `#1253` | Cheapest remaining qualification gap; existing code already persists config/sidecar; closes explicit restart/reboot identity-reuse requirement with real KVM/CH v53.0 instead of reimplementing merged code. | Ignored live harness at `6db401bb`; compare persisted config/sidecar bytes, boot-set digest, payload, cmdline, platform across reboot and stop/start; update evidence only. Done in this wave; issue remains open. |
| P1 | Online disk-resize lab qualification | `#1203` | Code already merged behind default-off gate; closes acceptance gate with lab run; high user value. | Nested-KVM host plus guest filesystem growth evidence; only then consider capability enablement. Not this wave. |
| P2 | Live mTLS migration qualification | `#1246` | Highest security-value unqualified lane; bounded by existing ADR-056 and merged implementation. | Nested-KVM migration with packet capture, mismatched-CA handshake, source-running/resumable check, both `tcp:` paths. Heavier lab setup; not docs-only. |
| P3 | Remaining `#1253` qualification gaps | `#1253` | Needs full stack and snapshot/migration/host coverage beyond adapter harness. | Full-stack `chvctl -> BFF -> CP -> agent -> nwd`, snapshot/restore, cross-host migration, full agent process restart, broader distro/image family. |
| P4 | Maintainer decision checkpoints | `#974`, `#1208`, `#1213` | Coding is intentionally blocked; unblocking requires explicit product/architecture decisions. | Record decisions, then create bounded implementation plans only for chosen options. |
| P5 | Hugepage slice 2 design/decomposition | `#1256` | Valuable but cross-layer and likely migration/proto carrier work. | Design host inventory, durable reservations, restore/migration preservation, destination preflight before any implementation PR. |
| P6 | Larger design-first/epic lanes | `#1204`, `#1255`, `#1257`, `#1261`, E-series, `#1050`, `#1051`, `#1024`, `#1028` | Too large, high risk, decision-blocked, or explicitly post-stable. | Keep out of fast-spicy waves until prerequisites are decided. |

**2026-12-31 scope note (approved and effective 2026-12-31):** the
[approved issue #1399 Core `local_precopy` limitation and Q1/W1.3 scope
disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
(approved by maintainer `senolcolak`,
[decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078))
records Core-managed pause-first `local_precopy` as out of current
Core-managed qualification scope and tracks `local_precopy` `tcp:` separately
as unqualified/blocked with no encrypted-migration claim, not a shared-storage
prerequisite; the authoritative ADR-056 §11 / cluster spec §14 item 6 /
contract §3.5/§11 item 6 amendments are recorded in the 2026-12-31 docs PR.
`#1246` closure no longer requires the separate `local_precopy` evidence under
this accepted limitation but remains open/unqualified until its other gates
pass; open follow-up #1416 tracks the `receiver_url` CLI/BFF carrier. The
`#1246` row and P2 lane above are preserved as historical/current-acceptance
text as of their date; this note does not rewrite historical evidence.

## 3. Selected lane: `#1253` boot-identity reuse evidence

### Problem and existing state

The initial `#1253` live run (`docs/evidence/adr-022-direct-kernel-1253.md`)
proved unmodified Ubuntu cloud-image direct-kernel boot, cloud-init/user-data,
networking, basic lifecycle, and firmware regression, but explicitly did not
re-read and assert the boot-set digest / persisted boot identity after reboot
or stop/start. The issue comment and ADR-022 §14 qualification list both name
this identity-reuse proof as a gap.

The runtime already persists `vm-config.json` and the v1 boot-identity sidecar
`vm-boot-identity.json`; `read_boot_identity()` validates the sidecar and
`ProcessCloudHypervisorAdapter` replays/validates persisted config during
respawn. No production code change was needed for this increment.

### Execution scope

- Branch: `evidence/1253-boot-identity-reuse` from `origin/main@6db401bb`.
- Temporary ignored release integration harness under
  `crates/chv-agent-runtime-ch/tests/` (removed before commit; archived under
  `/tmp/opencode/qual-1253-identity` per prior evidence convention).
- Fresh sparse guest disk from the preserved pristine Ubuntu image; same
  extracted Ubuntu `6.8.0-147-generic` kernel/initramfs and managed boot-set
  manifest digest as the original run.
- Real KVM with pinned `/usr/local/bin/cloud-hypervisor` v53.0.
- Assertions: at create, initial boot, reboot, graceful stop, and stop/start
  respawn, compare raw `vm-config.json` bytes, raw `vm-boot-identity.json`
  bytes, parsed/validated `PersistedVmBootIdentity`, direct-kernel boot-set
  digest, cmdline, payload kernel/initramfs/cmdline paths, and platform
  UUID/serial; wait for fresh `Linux version` kernel banners after boot,
  reboot, and respawn.

### Deliverables

1. Live evidence addendum in `docs/evidence/adr-022-direct-kernel-1253.md`
   with exact commit, artifacts, command, markers, hashes, assertions, and
   explicit non-claims. `#1253` remains open and **CODE-SUPPORTED,
   UNQUALIFIED**.
2. This analysis/plan document.
3. No migration, no proto, no `gen/rust/`, no production code, no lockfile or
   `CHANGELOG.md` changes.

### Non-claims

- The increment does not re-run the NIC/cloud-init userspace marker or the
  firmware regression leg on `6db401bb`; it proves direct-kernel boot to fresh
  kernel banners plus exact persisted boot-identity/digest reuse across
  reboot and stop/start respawn.
- It does not prove full-stack control-plane/BFF/agent integration, live
  snapshot/restore, cross-host migration, or a full `chv-agent` process
  restart.
- It does not change direct-kernel's support level; the remaining gaps keep
  `#1253` unqualified.

## 4. Validation for this wave

- Live harness: release build, ignored test passed (`1 passed`, `0 failed`,
  `61.25s`).
- Docs link checks (`make docs-check` / `scripts/check-docs-links.py`) and
  adr-check where applicable.
- Independent read-only review of the documentation diff; fix all findings and
  re-review until `NO FINDINGS`.
- Commit signed with `Refs #1253` (no closing keyword).

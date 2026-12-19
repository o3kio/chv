# CHV Cluster 1.0 Program Brief — 3–5 Hosts with Live Migration

**Status:** Planning brief (internal, authoritative for this program)
**Date:** 2026-12-08
**Target:** post-`v0.4.0`; program version `cluster-1.0`
**Audience:** architects, implementers, LLM coding agents, reviewers

> This brief fixes the decisions the ADRs, specs, contracts, and epics must
> share. If a downstream document disagrees, the brief wins until a maintainer
> changes it. The canonical annex
> [`2026-12-08-cluster-canonical-decisions.md`](2026-12-08-cluster-canonical-decisions.md)
> (D-CL1…D-CL13) is newer and normative for the topics it covers; it wins over
> this brief and every cluster ADR/spec/contract/epic on any conflict. Do not
> silently widen scope.
>
> **This brief does not supersede ratified decisions.** ADR-029 (multi-host
> dispatch), ADR-028 (Volvisor storage authority), ADR-021 (tenant fabric),
> ADR-004 (storage datapath), and ADR-011 (single control plane) remain in
> force. New ADRs must state whether they **extend**, **amend**, or
> **supersede** each one. The interim shared-storage decision in D4 is an
> explicit, time-boxed amendment to ADR-004 and an explicit deviation from
> ADR-028's end-state, with a sunset clause.

---

## 1. Goal

Make CHV a supported **3–5 host cluster** for **Linux-first** SMB workloads
with:

1. **Live migration** as a first-class operation.
2. **Shared storage** as the live-migration substrate.
3. **VLAN-aware cluster networking** (access-mode VLAN per network).
4. **Control-plane availability** via active-passive SQLite replication and
   manual fenced recovery (ADR-051/E14), sequenced after live migration (E09)
   and backup/restore (E11); the former HA-lite host-fencing/VM-restart
   direction is superseded.
5. **Backup/restore** with tested restore validation.
6. **Rolling host upgrades** using live migration to evacuate.
7. **Cluster observability and qualification evidence** at 3 and 5 hosts.

The business target is the baseline SMB profile in
[`docs/analysis/2026-12-08-smb-vmware-exit-chv-assessment.md`](../analysis/2026-12-08-smb-vmware-exit-chv-assessment.md):
3–5 hosts, ~40–100 Linux VMs, existing VLAN-segmented LAN, NFS NAS, RTO 4 h,
RPO 24 h. **Windows production support, AD/SSO/MFA, and Ceph/iSCSI-first
storage are adjacent tracks, not part of this program's critical path** (see
§4).

---

## 2. Technical baseline already in the tree

This program is smaller than the assessment's gap list suggests, because three
load-bearing pieces already exist. Each downstream document must build on
them rather than reinvent them.

| Piece | Evidence | What it gives us | What is missing |
|---|---|---|---|
| Cloud Hypervisor send/receive migration | `crates/chv-agent-runtime-ch/src/process.rs:5312` (`send_migration`) and `:5379` (`receive_migration`); `crates/chv-agent-core/src/migration.rs:891` | Memory/CPU/device-state migration is implemented and exercised by the pause-first path | The disk phase forces the pause; there is no shared-storage mode that skips disk transfer |
| Migration orchestration and rollback | `docs/specs/component/live-migration-spec.md`; `crates/chv-controlplane-service/src/migration.rs` | Phases, progress, atomic placement commit, destination resume, reaper, rollback guards | Live gate (#656) rejects `pause_first=false`; preflight lacks CPU/network/disk-mode checks |
| Local file backend on a directory | `crates/chv-stord-backends/src/local.rs` (`LocalFileBackend`, class `local-file`) | qcow2/raw lifecycle on any filesystem path, including an NFS mount | No `nfs` class, no mount validation, no single-writer lease, no capacity/health for NFS |
| Multi-host design | ADR-029; `docs/plans/2026-11-02-multihost-and-volvisor-transition.md` P1/P2 | Ratified transport, identity, endpoint, packaging, console-routing decisions | Zero P1/P2 code |

**Consequence:** the program executes the ratified P1/P2 phases first, then adds
a shared-storage substrate, then unlocks the existing memory migration as a
true live migration. It does **not** re-implement Cloud Hypervisor migration
and it does **not** re-litigate ADR-029.

### 2.1 Hard technical constraints discovered in the tree

These constraints are non-negotiable and must appear in the specs:

1. **qcow2 image locking blocks two-host opens.** The process builder sets
   `image_type` but never sets `_disable_image_lock`
   (`crates/chv-agent-runtime-ch/src/process.rs:1888-1903`). Cloud Hypervisor
   locks qcow2 images, so a destination cannot open the same qcow2 while the
   source holds it. **Migratable volumes MUST be `raw` on the shared class in
   v1.** qcow2 remains for non-migratable local/legacy volumes.
2. **Cloud Hypervisor live migration requires shared memory.** The VM must be
   created with `memory.shared=true` (or hugepages). The setting already
   exists (`crates/chv-agent-runtime-ch/src/process.rs:1946`,
   `crates/chv-controlplane-store/src/hypervisor_settings.rs:11`) but is not
   enforced for migratable VMs. Cluster-created VMs default it on; preflight
   refuses a non-shared VM.
3. **Destination disk path must be identical.** The destination VM is created
   before `receive-migration`, so the same NFS export must be mounted at the
   same path on every host. Preflight validates this.
4. **CPU compatibility is not checked.** Cloud Hypervisor cannot migrate across
   incompatible CPU models/features. v1 requires a homogeneous CPU baseline
   (or explicit `--cpu` masking) and refuses migration when the destination
   lacks required features. This is a preflight gate, not a hope.
5. **Cloud Hypervisor memory migration is plaintext TCP.** Shared migration
   requires an isolated `role = migration` network or an operator-provided
   WireGuard/IPsec tunnel. The control plane refuses an unisolated migration
   network unconditionally; there is no `transport.security` toggle (D-CL7).
6. **The existing pause-first path stays.** It remains the fallback for
   non-migratable VMs (local disk, NAT, overlay, passthrough, non-shared
   memory). Removing it would regress today's behavior.

---

## 3. Why this shape

The assessment established that the hard blockers are architectural, not
configuration:

- Multi-host dispatch is a local Unix socket (`UnixStream::connect`); the
  agent has no TCP gRPC listener. ADR-029 is accepted but unimplemented.
- Live migration is pause-first only; concurrent-write block migration is
  #394 and is not claimed.
- Shared storage is not a supported profile; NFS is a non-goal in ADR-004;
  iSCSI/Ceph are unqualified and `destroy()` refuses.
- VLAN tagging was absent at assessment time; E03 has since landed access-mode
  VLAN networking (one `vlan_id` on a declared uplink, no 802.1Q trunking or
  VLAN-aware filtering). Tenant firewall is still IPv4-only.
- There is no automatic HA or implemented control-plane replication (ADR-051
  is design-only), no tenant backup/restore (hard-fenced), and no rolling
  upgrade.

The program deliberately chooses the **easiest defensible path**:

- **Shared storage + memory-only live migration** instead of block-level dirty
  tracking. This avoids the #394 hard problem entirely for v1.
- **NFS-first** as an **interim `legacy-stord` class**, because `LocalFileBackend`
  already does qcow2/raw on a directory and NFS is the common SMB NAS protocol.
  This is an explicit, time-boxed amendment to ADR-004 and does not move
  storage authority away from Volvisor's end-state.
- **Raw disks on NFS** because qcow2 image locking makes two-host opens fail.
  Sparse raw files preserve thin allocation at the filesystem level.
- **Operator-provided NFS mount** instead of provider-managed mounts. No new
  privilege or mount lifecycle in v1.
- **Access-mode VLAN per network** instead of trunked VM NICs / VLAN-aware
  bridge filtering. Covers normal server VLANs; trunking is deferred.
- **External DHCP/DNS for cluster networks** instead of per-host dnsmasq.
  Multiple dnsmasq instances on one L2 would conflict; this is a correctness
  requirement, not a preference.
- **Single active control plane** with autonomous nodes and one passive,
  non-serving SQLite replica instead of automatic control-plane HA (ADR-051).
  Avoids a consensus/database rewrite; promotion is manual and fenced.
- **Active-passive replication after live migration and backup/restore**
  (E14, depends on E09 and E11) because durable peer acknowledgement,
  bundle/key custody, and split-brain refusal are the riskiest parts. E11 is
  sequencing plus key-separation/contract coordination: E14 does not call the
  tenant-backup engine or reuse its tables/routes. The former HA-lite
  host-failover direction is superseded.

---

## 4. Target architecture (fixed decisions)

### D1 — Multi-host transport (execute ADR-029; do not re-decide)

Implement **ADR-029 exactly** and the ratified P1/P2 work packages in
`docs/plans/2026-11-02-multihost-and-volvisor-transition.md`:

- `chv-agent` opt-in TCP gRPC listener on **9443/tcp**, mandatory mTLS.
- Split identities: `node-client` (agent→CP) and `node-server` (CP→agent),
  both `CN=<node_id>`; dedicated control-plane client CA trusted by agents.
- Per-node agent tokens replace the shared bearer token for remote dispatch.
- Endpoint is **learned** from inventory (`advertise_addr`), not derived from
  the node id.
- `deployment.topology = multi-host` fails startup if required listeners,
  certificates, SANs, or addresses are missing.
- Unix socket remains the default and supported for same-host installs.
- Console tokens are CP-signed asymmetric tokens with `aud=node:<id>`.
- Node-only packaging (`chv-node` must not depend on `chv-controlplane`).

**This program depends on P1 and P2. It does not create a second transport.**

### D2 — Cluster control plane

- **One active `chv-controlplane` per cluster** and one SQLite writer (ADR-011
  as amended by ADR-051). No leader election and no active-active/multi-writer
  SQLite.
- One **passive, non-serving replica** on a second host when eligible (ADR-051):
  verified encrypted snapshot bundles (DB + `/etc/chv/encryption.key` + CA/CP
  certs + cluster identity) plus checkpoint-safe commit-ordered stream artifacts
  with durable peer acknowledgement. The passive host never serves control-plane
  traffic or opens SQLite writable.
- Nodes keep running VMs and preserve local runtime state during a CP outage;
  new creates, migrations, and destructive topology mutations are denied
  (ADR-006 partition policy).
- S3 upload of verified encrypted bundles is disabled by default and optional
  in v1; it can be made mandatory later by enabling `required = true` without
  format change (RustFS reference; when the default flips is deferred).
- Recovery is **manual, fenced promotion** (`adopt --new-instance`, new
  `cp_instance_id`, `cluster_epoch + 1`, signed trust distribution); no
  automatic failover.
- WebUI sync indicator reports `in_sync` only from a fresh durable peer ack,
  with lag/error/peer context and a separate S3 state.

### D3 — Live migration v1 (shared storage, memory-only)

- **Shared-storage, memory-only live migration.** The disk stays on the NFS
  export; only memory/CPU/device state moves. The existing
  `send_migration`/`receive_migration` calls are reused.
- Reuse the existing orchestrator phases, progress reporting, atomic placement
  commit, destination resume, and reaper. Add a **shared-storage mode** that
  skips `PreCopyDisk`/`ConvergingDisk` and goes straight to
  `MemoryMigration`.
- **Blackout target:** ≤ 1 s at switchover; **acceptable:** ≤ 5 s. The
  pre-copy phase runs while the VM is live.
- **Supported for migration in v1:** bridged and access-mode VLAN networks;
  raw disks on the `nfs` class; `memory.shared=true`; homogeneous CPU
  baseline. **Not supported in v1:** NAT, overlay/VXLAN, SR-IOV/passthrough,
  local-disk VMs, qcow2 shared disks, VMs with local seed ISOs. Preflight
  rejects them with a typed error before journaling.
- **Migration network:** dedicated management/migration network, isolated and
  firewalled. Plaintext Cloud Hypervisor memory migration is documented;
  v1 requires an isolated L2/L3 segment or an operator-provided
  WireGuard/IPsec tunnel.
- **Failure model:** destination preflight before source pause; definitive
  cutover point; rollback to source on pre-cutover failure; no automatic
  rollback after cutover; reaper and operator recovery for ambiguous states.
- Pause-first remains the fallback for non-migratable VMs.

### D4 — Shared storage (interim NFS class)

**Decision:** add a first-class `nfs` backend class served by
`legacy-stord`'s `LocalFileBackend` directory mechanics, qualified for
live-migration disks.

**Why interim:** ADR-028 selects Volvisor as the storage authority and stord
is slated for retirement. Volvisor has no NFS/shared-filesystem provider and
is not implemented in this tree. Serializing the entire cluster program
behind an unimplemented prototype would not be the easiest path. Therefore:

- `storage_owner` remains `legacy-stord` for `nfs` volumes (D-VS2 vocabulary
  is unchanged: `legacy-stord | volvisor`).
- `nfs` is a **new legacy-stord class**, alongside `local`, `lvm`, `iscsi`,
  `ceph`.
- The ADR **amends ADR-004** to remove "NFS-backed tenant disks" from the
  blanket non-goal list and replace it with a qualified, constrained class.
- The ADR **records a deviation from ADR-028's end-state** and a sunset
  clause: when Volvisor advertises an equivalent shared-filesystem provider
  and P7 flips ownership, `nfs` volumes are migrated and the stord class is
  retired. Until then, the class is explicitly interim and must be labeled as
  such in the support matrix.
- [ADR-049](../specs/adr/049-storage-class-roadmap.md) is the consolidated
  per-class lifetime/ownership record. It retains this trigger and extends it
  with proposed migration-path and successor-evidence conditions, adds a
  **proposed 2027-12-31 calendar backstop**, and defines the required
  (proposed, unimplemented) offline migration-off path and the Volvisor P3/P4
  start gate. It does not change D4's class semantics or claim a qualified
  successor.

**Class requirements:**

- NFS v4.1 minimum (v3 documented fallback only where v4.1 is unavailable);
  operator-provided mount at the **same absolute path** on every host.
- Mount validation: must be a mountpoint, `fstype` in `nfs/nfs4`, reachable,
  read-write, and the same export identity on all hosts.
- Consistent `chv` UID/GID across hosts (or documented `anonuid`/`all_squash`
  posture); no root-squash surprises.
- **Single-writer lease:** a lock/epoch record per volume; a host must acquire
  the lease before attach and release it on detach. Two hosts may never write
  the same volume.
- **Raw images only for migratable volumes.** qcow2 is refused on the `nfs`
  class for migratable VMs because Cloud Hypervisor image locking prevents a
  two-host open.
- `hard` mount with bounded `timeo`/`retrans` (no `soft` mounts for volume
  exports); `fsync`/`fdatasync` semantics documented; NFS locking and `nolock`
  posture explicit. There is no NFS `cache=none` mount option — cache coherence
  comes from Cloud Hypervisor `direct=true` (O_DIRECT) on migratable raw disks.
- Capacity/health reporting per export; preflight refuses a volume on a
  degraded/unmounted export.
- All VM disks, including cloud-init seed disks, live on NFS for migratable
  VMs; the seed ISO is stored on NFS or regenerated on the destination.
- Existing local volumes migrate to NFS via an offline copy tool (documented
  downtime); no online local→shared conversion in v1.
- Ceph RBD and iSCSI remain unqualified; their `destroy()` gaps must not be
  used as a shortcut.

### D5 — Cluster networking

- Add `vlan_id` to the network model (1–4094; nullable for untagged).
- **Access-mode VLAN per network:** one VLAN per CHV network; `chv-nwd`
  creates a VLAN subinterface on the configured uplink and a bridge; the VM
  tap is untagged on that bridge.
- **Trunked VM NICs and VLAN-aware bridge filtering are deferred.** A VM
  that needs a trunk is out of scope for v1.
- **External DHCP/DNS is required for cluster networks.** CHV's dnsmasq
  remains available for single-host/lab, but must not run on multiple hosts
  for the same L2. The spec must define how this is enforced and how the UI
  warns.
- **No NAT for migratable VMs.** Bridged VLAN networks only.
- IPv4 first; IPv6 tenant networking remains deferred.
- GARP after cutover; destination network/tap pre-created and validated.
- MTU must match end-to-end; jumbo frames are validated, not assumed.

### D6 — Control-plane availability (active-passive SQLite replication)

- **Replacement HA direction:** ADR-051 supersedes the former HA-lite
  host-fencing/VM-restart direction (ADR-034/E12). CHV does not propose
  automatic VM restart or BMC-based host failover in this program.
- **Sole writer:** the active control-plane SQLite database remains the only
  writer/source. One passive peer on a second host receives encrypted artifacts
  and durably acknowledges `(generation, position)`; it never serves API/gRPC or
  accepts writes.
- **Default peer:** if a second eligible host exists it is selected
  deterministically and used by default; no eligible host reports `local_only`.
  Configured-peer unavailability reports `degraded` without silent switching.
- **Verified snapshots:** periodic verified bundles (15 min/96 baseline)
  contain DB, credential-encryption key, CA/CP certs, and cluster identity,
  client-side encrypted with a separate recovery key (operator/offline custody
  default; a passive-peer copy is opt-in only). S3 upload is optional in v1;
  it can later be made mandatory via `required = true` without format change
  (when the default flips is deferred).
- **Failure policy:** gaps/checksum/generation failures fail closed to
  persisted `restore_required`; retention never deletes unacknowledged material;
  CP restart resets status to `syncing`. Promotion is manual/fenced with epoch
  increment, new instance id, signed trust payload applied and durably acked
  by every enrolled, non-removed agent before serving; no automatic election or
  quorum promotion. Membership quorum (D-CL4) is not replication quorum.

### D7 — Backup/restore

- **Crash-consistent pause → snapshot → resume** for v1; app-consistent
  hooks are a later extension.
- Raw disk snapshots on NFS (reflink or full copy), exported to an NFS/S3
  target; checksum and metadata recorded; restore creates a new volume/VM,
  never overwrites the source in place.
- Full backups in v1; incremental/CBT is deferred.
- Restore validation is mandatory: a backup is not "done" until a test
  restore passes.
- Encryption in transit and at rest for the backup target; key management
  documented.
- RPO = schedule interval; RTO = restore time; both must be measured.

### D8 — Rolling upgrade

- Drain a host via live migration, upgrade packages, reboot, rejoin,
  uncordon. One host at a time.
- Control-plane upgrade with VMs running (management-plane outage only).
- **N-1 compatibility** between CP and agents during the window; version
  handshake and compatibility matrix are mandatory.
- **No downgrade** in v1. Rollback is restore-from-backup plus package
  reinstall; DB migrations must be forward-compatible with N-1 agents.
- A failed host upgrade blocks the rollout; no "skip and continue".

### D9 — Scope boundaries

**In scope:** multi-host transport (ADR-029 P1/P2), cluster membership,
placement, maintenance mode, NFS storage class, VLAN access-mode networking,
live migration (shared storage), rolling upgrade, backup/restore,
active-passive control-plane SQLite replication and fenced recovery (E14),
observability, qualification at 3 and 5 hosts, packaging split.

**Out of scope for this program:** Windows production qualification,
AD/LDAP/OIDC/MFA, Ceph/iSCSI-first storage, VXLAN overlay, trunked VM NICs,
local-storage live migration (block migration), automatic control-plane
failover/leader election/active-active SQLite, superseded HA-lite host
fencing/VM restart, multi-site DR, Kubernetes/CNI, GPU/PCI passthrough, nested
virtualization claims, ARM.

These are **adjacent tracks**. They remain production gates for the baseline
SMB if required, but they must not be smuggled into this program's epics.

---

## 5. Adjacent tracks (must be scheduled before SMB go-live, not in this program)

| Track | Why it matters | Suggested sequencing |
|---|---|---|
| Windows guest qualification | Baseline SMB has ~30% Windows; no virtio-win/guest tools/graphical console | Start after live migration proves the cluster; separate ADR/spec |
| AD/LDAP/OIDC + MFA | SMB identity and privileged access | Parallel to HA; separate ADR/spec |
| Ceph/iSCSI storage | Sites without NFS or needing block semantics | After NFS is qualified; reuse provider interface |
| VXLAN/overlay networking | Cross-subnet/multi-site L2 | After VLAN and live migration; ADR-021 already exists |
| Automatic control-plane failover | CP is a management SPOF | Explicitly rejected by ADR-051; active-passive manual-fenced replication (E14) is in scope |
| Local-storage live migration | Sites without shared storage | Only if NFS is impossible; #394 hard problem |

The program tracker must show these as **blocked/adjacent**, not silently
included.

---

## 6. Work breakdown and sequencing (easiest first)

### Wave 0 — Foundations (1–2 weeks)

- Multi-host KVM qualification harness (3 and 5 nodes; nested KVM allowed
  for CI, bare metal preferred for evidence).
- Feature flags and config schema: `cluster.enabled`,
  `migration.live.enabled`, `storage.nfs.enabled`, `network.vlan.enabled`,
  `control_plane_replication.enabled`, `backup.enabled` (and, once E14
  implements the new gate, superseded `ha.enabled` retained only as a
  refusal/no-op compatibility gate); default off. Until E14 lands,
  `[control_plane_replication]` is design-only and the current binary still
  fences `ha.enabled` as documented in ADR-050.
- API/proto versioning plan and compatibility matrix.
- Cluster inventory/capacity data model (CPU, memory, storage classes,
  networks, labels, anti-affinity).
- Packaging split (ADR-029 P2.1): `chv-node` must not hard-depend on
  `chv-controlplane`.
- Observability baseline: cluster/node/migration/storage/network metrics.

### Wave 1 — Ratified multi-host transport (P1: 5–7 weeks)

Execute ADR-029 P1 WPs P1.1–P1.10 exactly as written in the transition plan.
This is the critical path and has its own acceptance gate (Gate P1).

### Wave 2 — Node lifecycle and operability (P2: 4–5 weeks)

Execute P2.1–P2.8 (packaging, install roles, console routing, explicit
placement, drain semantics, node removal, health surfacing). Gate P2 requires
a three-node fleet installed from packages.

### Wave 3 — Easy, independent wins (2–4 weeks, parallel with Waves 1–2)

1. **VLAN-aware networking** (schema, API, CLI, UI, `chv-nwd`, validation,
   migration preflight).
2. **Snapshot/clone in core-managed mode** (Core executor support, BFF,
   CLI/UI, local backends) — prerequisite for backup.
3. **Cluster inventory/placement primitives** (capacity, labels, storage
   classes, anti-affinity data model; no scheduler yet).
4. **Observability** (cluster health, migration metrics, storage/network
   health, alerts).

### Wave 4 — Shared storage (4–6 weeks, can start after Wave 0)

5. **NFS class** (mount validation, `nfs` class, raw volume lifecycle,
   capacity/health, single-writer lease, preflight).
6. **Volume migration local→NFS** (offline copy, checksum, rollback).

### Wave 5 — Live migration and rolling upgrade (6–10 weeks; needs Waves 1–4)

7. **Live migration v1** (shared-storage mode, preflight, network/tap
   pre-create, GARP, rollback, API/CLI/UI, SLO).
8. **Rolling upgrade / host evacuation** (drain via live migration,
   CP upgrade, N-1 compatibility, failure handling).

### Wave 6 — Backup/restore (6–10 weeks; needs Wave 3 snapshots + Wave 4 NFS)

9. **Backup/restore** (pause-snapshot-resume, raw disk, export to NFS/S3,
   retention, restore validation, encryption).

### Wave 7 — Control-plane replication and recovery (8–12 weeks; needs E01/E02, E09 live migration in Wave 5, and E11 backup in Wave 6)

10. **Active-passive CP replication (E14)** (verified snapshot bundles,
    checkpoint-safe stream with durable peer ack, optional S3, manual fenced
    promotion, sync status/WebUI indicator).
11. **Superseded HA-lite/E12** retained for history only; do not implement.

### Wave 8 — Hardening and qualification (ongoing)

12. **Scale/performance/chaos/security/field qualification** (3 and 5
    hosts, 40–100 VMs, soak, failure injection, evidence, support matrix).

**Dependency summary:**

```
Wave 0 -> Wave 1 (P1) -> Wave 2 (P2)
Wave 0 -> Wave 3 (VLAN, snapshots, inventory, observability)  [parallel]
Wave 0 -> Wave 4 (NFS)                                        [parallel]
Wave 1 + Wave 2 + Wave 4 -> Wave 5 (live migration -> rolling upgrade)
Wave 3 + Wave 4 -> Wave 6 (backup)
Wave 1 + Wave 2 + Wave 4 + Wave 5 (E09) + Wave 6 (E11) -> Wave 7 (CP replication E14)
All -> Wave 8 (qualification)
```

The ordering is deliberately **not** "hardest first": VLAN, snapshots,
inventory, and observability land before live migration; NFS lands before
live migration; live migration lands before control-plane replication.

---

## 7. Deliverables and file ownership

### ADRs (Subagent A)

- `docs/specs/adr/030-cluster-topology-and-control-plane-availability.md`
- `docs/specs/adr/051-active-passive-control-plane-replication.md`
- `docs/specs/adr/031-shared-storage-migration-substrate.md`
- `docs/specs/adr/032-cluster-network-vlan-model.md`
- `docs/specs/adr/033-live-migration-shared-storage.md`
- `docs/specs/adr/034-ha-fencing-and-failure-recovery.md` (superseded by ADR-051)
- `docs/specs/adr/035-rolling-upgrade-and-cluster-compatibility.md`
- `docs/specs/adr/036-backup-and-restore-architecture.md`
- `docs/specs/adr/049-storage-class-roadmap.md` (cross-program storage
  lifetime/sunset record; links D4's interim class to the Volvisor transition)

### Specifications (Subagent B)

- `docs/specs/cluster/cluster-control-plane-spec.md`
- `docs/specs/cluster/nfs-shared-storage-spec.md`
- `docs/specs/cluster/live-migration-cluster-spec.md`
- `docs/specs/cluster/cluster-network-vlan-spec.md`
- `docs/specs/cluster/control-plane-replication-spec.md`
- `docs/specs/cluster/ha-failover-spec.md` (superseded)
- `docs/specs/cluster/rolling-upgrade-spec.md`
- `docs/specs/cluster/backup-restore-spec.md`
- `docs/specs/cluster/cluster-qualification-spec.md`

### Contracts and epic drafts (Subagent C)

- `docs/specs/contracts/chv-cluster-api-v1.md`
- `docs/specs/contracts/chv-live-migration-v1.md`
- `docs/specs/contracts/chv-cluster-storage-profile-v1.md`
- `docs/specs/contracts/chv-network-model-v1.md`
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md`
- `docs/specs/contracts/chv-control-plane-replication-v1.md`
- `docs/specs/contracts/chv-ha-policy-v1.md` (superseded)
- `docs/specs/contracts/chv-backup-restore-v1.md`
- `docs/plans/epics/cluster-1.0/*.md` (issue bodies, not live issues)

### Program plan (main agent)

- `docs/plans/2026-12-08-chv-cluster-live-migration-program.md`
- GitHub epic issues created only after independent review.

---

## 8. Cross-document conventions

- Every ADR: Status `Proposed`; Date; Context; Decision; Consequences
  (positive/negative/risks); Alternatives; Implementation plan;
  Qualification gates; Related documents; explicit **extends/amends/
  supersedes** statement.
- Every spec: Purpose; Owner; Scope; Non-goals; Terminology; Architecture;
  State machines; API/proto; Data model; Failure modes; Security;
  Observability; Performance/SLO; Rollback; Qualification; Open questions.
- Every contract: Version; Status; Consumers; Normative terms; Wire/API
  shape; Error codes; Idempotency; Compatibility; Security; Examples.
- Use RFC 2119 keywords only where normative.
- Link, do not duplicate: ADR-029 owns transport; ADR-012 owns disk migration;
  ADR-004 owns storage datapath; ADR-021 owns overlay; ADR-028 owns Volvisor
  direction; ADR-011 owns single-active-writer posture as amended by ADR-051.
- New ADRs must state explicitly whether they **extend**, **amend**, or
  **supersede** an existing ADR. None may silently contradict one.
- Never claim a capability above its evidence tier. Use the repo's tier
  vocabulary.
- Do not invent code paths or file names. If a claim needs code evidence,
  cite an existing file/line or mark it as proposed.

---

## 9. Qualification and definition of done

A capability is not done when code merges. It is done when:

1. The contract and spec are updated.
2. Unit/integration tests pass at the package level.
3. The 3-node and 5-node KVM lanes pass the relevant scenario.
4. Failure injection passes (node kill, network partition, storage
   disconnect, CP restart, migration cancel/failure).
5. Observability proves the SLO (metrics, alerts, logs).
6. Rollback/restore is tested.
7. Evidence is recorded under `docs/evidence/cluster-1.0/`.
8. A separate reviewer (human or review agent) signs off.
9. The support matrix and release notes are updated.

**Live migration DoD:** 100 consecutive migrations at 3 hosts and 5 hosts,
under CPU/memory/network/disk load, with zero data-integrity failures,
zero lost VMs, blackout p99 ≤ 5 s (target ≤ 1 s), and a tested rollback for
pre-cutover failures.

**CP replication DoD:** enable a two-host active-passive pair; peer durably
acknowledges current committed replication; verified bundles (DB + key + certs
+ identity) replicate by default; optional S3 works against RustFS and
`required=true` gates without format change; manual fenced promotion restores
within RTO with epoch/trust enforcement and no VM recreation; peer failure and
checksum/gap fail closed; WebUI shows truthful states.

**Backup DoD:** 30-day retention, 10 restore drills, checksum verification,
documented RPO/RTO, encrypted target, and a restore that boots and passes
application health checks.

---

## 10. LLM development protocol

Development will be done by LLM agents. The protocol is mandatory:

- **One epic per implementation session.** Do not mix epics in a PR.
- **Read the ADR/spec/contract first.** If the code disagrees with the
  contract, stop and update the contract in a separate PR.
- **Small PRs:** one vertical slice, tests included. No drive-by refactors.
- **Test-first where feasible:** unit tests, integration tests, and a
  qualification scenario for every behavior change.
- **Validation ladder:** `cargo check -p <pkg>`, `cargo test -p <pkg>`,
  `cargo clippy -p <pkg> --all-targets -- -D warnings`, then the workspace
  checks and UI build before declaring done.
- **No hand-editing generated proto.** Change `proto/`, run
  `cargo build --workspace`.
- **Feature flags default off.** Multi-host, live migration,
  control-plane replication, NFS, VLAN, and backup must be independently
  enableable and fail closed.
- **Separate reviewer.** The implementing agent must not be the only
  reviewer. Use a review agent/session with no write access.
- **Evidence file per milestone.** Store commands, versions, host count,
  pass/fail, and artifacts under `docs/evidence/cluster-1.0/`.
- **High-risk disclosure.** Data-loss paths, isolation, mTLS/authz,
  lifecycle authority, migrations, and privilege grants require the
  PR-disclosure and linked evidence required by `CONTRIBUTING.md`.
- **No capability claims without gates.** A green unit test is not a
  qualified capability.

---

## 11. Open questions to resolve during drafting

1. NFS version: v4.1 minimum vs v4.0 vs v3 fallback? (Recommend v4.1
   minimum, v3 documented fallback.)
2. NFS mount ownership: operator-managed vs systemd mount unit? (v1:
   operator-managed; document validation.)
3. Migration transport security: isolated network vs mandatory WireGuard?
   **Resolved (D-CL7):** an exclusive migration VLAN or an operator tunnel is
   mandatory; isolation is unconditional and there is no toggle.
4. Memory sharing: force `shared=true` for all cluster VMs, or only
   migratable VMs? (Recommend per-VM `migratable` flag, default true for
   cluster-created VMs.)
5. Control-plane snapshot/WAL capture mechanism: checkpoint-safe WAL reader
   with retained segments vs commit-ordered change log? (Resolved in principle
   by ADR-051; E14 selects and crash-tests behind the store boundary.)
6. Backup target: NFS and S3 in v1, or NFS only? (Recommend NFS first; S3
   behind the same interface.)
7. Snapshot consistency: pause vs guest fs-freeze? (v1 pause; document
   crash-consistency.)
8. CP upgrade order: CP first, then agents, or agents first? (Recommend CP
   first with N-1 compatibility; test both.)
9. Volume identity on NFS: provider ID vs path? (Recommend provider ID with
   a stable path mapping.)
10. Whether `chv-node` package split is in Wave 0 or Wave 2. (Recommend Wave
    0; multi-host installs must not require a control plane on every node.)
11. Raw vs qcow2 for non-migratable NFS volumes. (Recommend qcow2 allowed
    only when `migratable=false`, raw required when `migratable=true`.)
12. CPU baseline policy: homogeneous hardware only, or explicit CPU model
    masking. (Recommend homogeneous baseline v1; masking as a documented
    advanced option.)

---

## 12. What "make no mistake" means here

- Do not claim live migration works on local storage in v1.
- Do not claim qcow2 volumes are live-migratable.
- Do not claim automatic host/VM failover or HA-lite; ADR-051 supersedes it.
- Do not claim VLAN trunking; only access-mode VLANs.
- Do not claim automatic control-plane failover or CP HA; active-passive replication is design-only until E14/E13 evidence passes.
- Do not claim Windows/AD support.
- Do not let multiple DHCP servers share an L2.
- Do not forget the cloud-init seed disk and console state during migration.
- Do not forget shared memory/hugepages and CPU compatibility for Cloud
  Hypervisor migration.
- Do not forget NFS UID/locking and single-writer leases.
- Do not forget node-only packaging (no control plane on every host).
- Do not forget API versioning and N-1 compatibility.
- Do not sequence control-plane replication before live migration and shared storage.
- Do not contradict ADR-028 silently; state the interim deviation and its
  sunset.
- Do not contradict ADR-004 silently; amend it explicitly.
- Do not create GitHub issues before the ADRs/specs/contracts are reviewed.

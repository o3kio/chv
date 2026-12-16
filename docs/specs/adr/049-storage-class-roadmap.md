# ADR-049 — Storage Class Roadmap and Interim NFS Sunset

## Status

**Proposed — 2026-12-15.** Decision record for
[issue #1058](https://github.com/o3kio/chv/issues/1058).

This record consolidates the storage-class lifetime, ownership, and retirement
policy that was previously split across ADR-004, ADR-028, ADR-031, the
multi-host/Volvisor transition plan, and the cluster-1.0 brief. It is a
roadmap, not qualification evidence: it does not promote any class, does not
change a support-matrix evidence tier, and does not claim that a Volvisor
provider, a migration tool, or a removal has shipped.

Relationship to existing decisions:

- **Extends** [ADR-004](004-storage-datapath.md): the host-side datapath and
  the rejection of a mandatory storage VM/NBD remain unchanged. This ADR adds
  the per-class lifetime and successor policy.
- **Extends** [ADR-028](028-volvisor-storage-orchestration.md): Volvisor remains
  the storage lifecycle/provider authority and its qualification gates remain
  binding. This ADR sequences the classes and the start of integration work;
  it does not weaken ADR-028.
- **Extends** [ADR-031](031-shared-storage-migration-substrate.md): the interim
  `nfs` class semantics are unchanged. This ADR inherits ADR-031 §6's
  capability, qualification, and P7 ownership-flip condition from a
  proposed/unratified ADR; that trigger is not a ratified commitment. This ADR
  retains it and **extends and tightens it with proposed conditions** in
  §3.1: a qualified checksum-verified offline migration path and a successor
  support-matrix tier that supports the claim. It also adds the per-class
  lifetime table, a calendar backstop, the required migration-off path, and
  the rule that the `nfs` name is not carried forward as a Volvisor alias.
- **Uses** the ratified D-VS2 ownership vocabulary (`legacy-stord` |
  `volvisor`), D-VS4's no-class-translation rule, and the cluster program's
  D4/P7 sequencing. It **supersedes no ADR** and creates no third owner.

For the sunset policy, the ratified/accepted inputs are D-VS2, D-VS4, and
ADR-028's qualification gates. The capability trigger is inherited from
ADR-031 §6 and the cluster storage-profile contract and qualification
documents, which remain proposed/unratified. The 2027-12-31 backstop is
**proposed pending maintainer ratification**.

Where this record states an existing decision, the cited source is
authoritative. Where it adds a date, a sunset condition, or a sequencing
constraint, that addition is a **proposal** and is marked as such. The support
matrix remains the per-artifact evidence statement; this ADR is the
forward-looking policy.

## Context

Three storage directions coexist:

1. `chv-stord` is the only shipped storage effector. Local file and LVM are
   the qualified single-host path. iSCSI and Ceph adapters exist but are
   unqualified and their `destroy()` implementations refuse loudly.
2. [ADR-028](028-volvisor-storage-orchestration.md) selects Volvisor as the
   end-state authority. Volvisor is a prototype, has no runtime integration in
   this tree, and its classes are enabled only after per-class qualification.
3. cluster-1.0 adds an interim `nfs` class under `legacy-stord` so that
   shared-storage live migration does not wait for an unimplemented Volvisor
   shared-filesystem provider (brief D4, ADR-031).

Without one roadmap, each class can acquire a different implied lifetime and
the interim class can become permanent by inertia. The decisions below bound
that risk without claiming capabilities that have not passed their gates.

### Evidence baseline (2026-12-15)

The current published per-artifact matrix is
[`v0.4.0-rc.18`](../../release/v0.4.0-rc.18-support-matrix.md); no rc.19 or rc.20
matrix exists. Its storage statements are the baseline for this record. The
table is artifact-scoped: it records what rc.18 shipped, and later E07 work is
identified separately rather than transferred into rc.18 evidence:

| Class | Current owner | Published evidence tier and boundary |
|---|---|---|
| `local` (raw/qcow2 files) | `legacy-stord` | **[QUALIFIED — KVM-VERIFIED]** for the rc.18 single-host, VM-integrated path; not multi-host or field qualification. |
| `lvm` | `legacy-stord` | **[QUALIFIED — KVM-VERIFIED]** for the rc.18 single-host, VM-integrated path; not multi-host or field qualification. |
| `nfs` | `legacy-stord` | **[CODE-SUPPORTED, UNQUALIFIED]**, interim. In the published rc.18 artifact, a real-export two-node lane ran in legacy authority mode and the core-managed default refused `AttachVolume`/`DetachVolume`. Post-rc.18 [E07](../../evidence/cluster-1.0/E07-nfs-class.md#three-host-nested-kvm-nfs-lane-2026-12-12) work wires Core-managed attach/detach and exercises it in a CP-plus-two-agent lane; that lane is lab-only (no guest boot, no cross-host attach), not rc.18 evidence or qualification. No three-hypervisor-node or five-node NFS lane exists. |
| `iscsi` | `legacy-stord` | **[CODE-SUPPORTED, UNQUALIFIED]**. Adapter code exists; `destroy()` refuses rather than reclaiming nothing (`crates/chv-stord-backends/src/iscsi.rs:719-732`). Not a supported tenant class. |
| `ceph` | `legacy-stord` | **[CODE-SUPPORTED, UNQUALIFIED]**. Adapter code exists; `destroy()` refuses rather than reclaiming nothing (`crates/chv-stord-backends/src/ceph.rs:487-500`). Not a supported tenant class. |
| Volvisor classes | `volvisor` | **[DESIGN-ONLY]**. ADR-028 selects the authority; runtime integration is pending and no Volvisor-backed class is production-supported. |

[`docs/release/status.yaml`](../../release/status.yaml) is the
machine-readable release-status source of truth; the
[`docs/release/current-status.md`](../../release/current-status.md) page carries
the human evidence narrative. A newer artifact does not inherit rc.18's
evidence, and this ADR does not transfer evidence between candidates.

## Decision

D-VS2/D-VS4 and ADR-028's qualification gates are the ratified/accepted
inputs. ADR-031, the storage-profile contract, and the qualification documents
that supply the capability trigger remain proposed/unratified. The per-class
lifetime table, the additional sunset conditions, the calendar backstop, and
the cluster-1.0 start gates are **proposals** made by this record;
2027-12-31 is pending maintainer ratification, and none of these statements
claims that a gate has passed.

### 1. Ownership and lifetime rules that apply to every class

1. **One volume, one owner.** `storage_owner` is explicit and is never inferred
   from the class name (D-VS2). Volvisor and `chv-stord` MUST NOT both mutate a
   volume. Ownership changes only through an explicit, operator-authorized,
   offline procedure; automatic adoption is forbidden.
2. **No silent class translation.** Legacy `local`, `lvm`, `iscsi`, `ceph`, and
   `nfs` continue to mean `legacy-stord`. A Volvisor class name is a new
   identity, not a rename (D-VS4). Migration is a data copy into a newly
   created target volume, never an in-place relabel.
3. **Evidence tier and support lifetime are separate.** A class can be
   supported on the current owner while its successor is still design-only.
   Conversely, code that exists without qualification is not a supported
   class.
4. **P7 is the retirement boundary for `legacy-stord`.** P7.1 changes the
   new-install default to Volvisor-owned `native-local` only where the
   capability handshake passes. The general P7.1 default-flip gate
   additionally requires the Gate P4 read-authentication re-pin. Until that
   re-pin lands, only single-tenant lab/qualification enablement is allowed;
   multi-tenant default enablement is blocked. P7.1 does not migrate existing
   volumes and does not qualify them. Gate P7 requires that no shipped
   configuration creates a new stord-owned volume, that remaining legacy rows
   are enumerated with an owner and retirement date, and that P7.4 removes
   stord only when that inventory is empty or explicitly waived.
5. **A P7.1 default flip does not silently retire a cluster-required class
   (proposed reconciliation).** A cluster profile may explicitly select `nfs`
   while it remains within its lifetime below. Gate P7 as a whole cannot be
   declared complete while the active `nfs` class still creates stord-owned
   volumes.

### 2. Per-class support lifetime, owner, and successor

| Class | Support lifetime and owner | Successor and migration path |
|---|---|---|
| **`local`** | Remains a supported `legacy-stord` class for existing volumes through the P7 migration window. P7.1 changes the default for new installs where the Volvisor handshake passes; the general default-flip gate additionally requires the Gate P4 read-authentication re-pin. Until that re-pin lands, only single-tenant lab/qualification enablement is allowed and multi-tenant default enablement is blocked. Gate P7 stops new stord-owned volumes; P7.4 removes stord after the legacy inventory is empty or explicitly waived. | No automatic successor and no `local` → `native-local` mapping. The operator chooses a qualified target class and performs an offline re-create/copy. Volvisor `native-local` is LVM/block-backed, so a `local` qcow2 volume requires a new raw target volume; no qcow2 or in-place conversion is promised. A file-capable Volvisor class would need its own provider decision and qualification. |
| **`lvm`** | Same P7 boundary as `local`, including the Gate P4 read-authentication re-pin and the single-tenant limitation: supported on `legacy-stord` until the P7 migration window closes for that volume, then only an explicitly enumerated legacy row until P7.4 removal or a documented waiver. | Volvisor `native-local` is the intended successor **after** Gate P4 and the ADR-028 qualification gates pass. Migration is offline re-create plus data copy under an operator-authorized ownership change; there is no auto-adoption of an existing LV. |
| **`nfs`** | **Interim.** `legacy-stord` is the owner for the volume's lifetime; there is no Volvisor-owned `nfs` alias. New-volume creation stops when the §3.1 trigger (ADR-031 §6 as extended by this ADR's proposed migration-path and successor-evidence conditions) is met and the first release lists the qualified successor. If the trigger is unmet on the proposed **2027-12-31** backstop (pending maintainer ratification), the first release cut after that date MUST refuse new `nfs` creation unless this ADR has first been amended with a new date and reasons. Existing volumes keep the then-current evidence tier and exclusions until copied off; the stord class is removed at P7.4 after the inventory is empty or explicitly waived. | A Volvisor-advertised shared-filesystem class only after it passes its own qualification; otherwise a supported `local`/`lvm` target. The required exit is the **proposed** stopped-VM, checksum-verified offline copy in §3.2; no supported NFS-off copy path exists today. The source is retained until the operator confirms the target boots. |
| **`iscsi`** | **Kept frozen, not qualified, removed with stord.** The adapter may remain in the tree for build/test compatibility but is not a supported tenant class and receives no new feature work. It MUST NOT be used as a cluster-1.0 substrate or as a shortcut around the `nfs` lease. Removal occurs with stord at P7.4 if not removed earlier by a dedicated, reviewed code change. | No Volvisor iSCSI provider is selected or promised by ADR-028. Exit requires an offline copy to a supported `local`/`lvm` class or a qualified Volvisor class; the interim unqualified `nfs` class is not a supported evacuation target, and no copy-off tool is claimed. A future iSCSI provider requires a new decision and qualification. |
| **`ceph`** | **Kept frozen, not qualified, removed with stord.** Same rule as `iscsi`: no new stord Ceph work and no qualification campaign in cluster-1.0. Removal occurs with stord at P7.4 if not removed earlier by a dedicated, reviewed code change. | Volvisor `ceph-rbd` is the strategic candidate, but only after the ADR-028 sequence qualifies native-local first and then Ceph with its own auth, failure-domain, durability, and recovery evidence. Migration requires offline re-create/copy; the stord adapter's incomplete `destroy()` is not a migration tool and no RBD adoption is claimed. |

The word **kept** above is deliberately narrow: it describes source-tree
retention, not a support commitment. The iSCSI and Ceph adapters MUST remain
fail-closed and MUST NOT be listed as supported classes while their
`destroy()` paths refuse.

### 3. Interim `nfs` sunset

#### 3.1 Concrete trigger and calendar backstop

The **sunset trigger** starts with the condition fixed by ADR-031 §6 and the
cluster storage-profile contract: the Volvisor shared-filesystem capability,
its qualification, and the P7 ownership flip. Those source documents are
proposed/unratified, so the inherited trigger is a proposal, not a ratified
commitment. This ADR **extends and tightens** it with proposed migration-path
and successor-evidence conditions. All of the following MUST be true:

1. the CHV-pinned Volvisor revision advertises a shared-filesystem provider
   through the capability handshake;
2. that exact provider passes its own ADR-028 qualification, including
   multi-host attachment/fencing, flush/FUA, failure injection, capacity and
   health truthfulness, and the cluster three-hypervisor-node/five-node gates
   for the claims being made;
3. **(proposed addition)** a qualified, checksum-verified offline migration
   path exists from `nfs` to that provider, including rollback and source
   retention; and
4. the transition plan's P7 ownership flip applies to the `nfs` inventory
   (the ownership condition retained from ADR-031), **and (proposed addition)**
   the support matrix lists the successor at an evidence tier that supports
   the claim.

Conditions 1–2 restate ADR-031's capability and qualification requirements;
condition 3 and the support-matrix clause in condition 4 are proposed
additions made by this ADR, not existing guarantees.

When the trigger is met, the first release that lists the qualified successor
**deprecates `nfs` and stops new `nfs` volume creation**. Existing `nfs`
volumes keep their then-current evidence tier and exclusions until migrated.
The stord class is then retired with the rest of stord at P7.4 once the
inventory is empty or explicitly waived.

**Proposed calendar backstop: 2027-12-31, pending maintainer ratification.**
If the trigger has not been met by that date, the first release cut after it
MUST refuse new `nfs` volume creation unless this ADR has first been amended
with a new date and the reasons. Existing volumes keep the evidence tier and
exclusions of the then-current support matrix; they are never auto-deleted or
forcibly migrated. This is a decision/freeze checkpoint, not an automatic
data-motion event.

The date is a conservative planning proposal pending maintainer ratification,
not a delivery commitment. The cluster program plan estimates a 30–40
working-week critical path including E13/M8 qualification and soak, and
explicitly declines to promise a date before program milestone M1 passes.
The proposed date sits beyond that planning range and leaves time for an
offline migration window. If M1 or the program slips, the remedy is to amend this ADR
before the backstop, not to let the class become silently permanent.

#### 3.2 Migration path off `nfs`

The **required** path off `nfs` is a **proposed offline, operator-visible
copy**. No supported NFS-off copy path exists today; the steps below are
requirements for the tool and its qualification, not a claim that the tool has
shipped:

1. stop the VM; every disk, including any cloud-init seed disk, is in scope;
2. preflight the target class, capacity, and (for a shared target) its lease
   and mount/export identity;
3. create a new target volume and acquire its write authority before copying;
4. copy with `fsync`, verify size and a cryptographic digest, and refuse the
   switch on mismatch;
5. switch the VM's volume references in one control-plane transaction, then
   let the operator boot and verify the target;
6. retain the source until that verification and until an explicit operator
   cleanup. A failure before the switch removes only the temporary target;
   rollback after the switch is a reverse reference change while the source
   still exists.

No online local↔NFS conversion, no in-place owner flip, no automatic adoption,
and no zero-downtime claim is permitted. The target MAY be the qualified
Volvisor shared-filesystem class, or a supported `local`/`lvm` class when the
program needs to retire the export before a Volvisor successor exists. E08 is
a **proposed** local→`nfs` copy epic and E07 supplies class/lease mechanics;
neither provides a supported `nfs`-off path today. A reverse or
provider-specific copy is new work and must pass its own evidence gate before
it is advertised.

The `nfs` class name retires with the class. It is **not** reused as an alias
for a Volvisor provider; this resolves the NFS spec's open naming question in
favor of an explicit provider-advertised name.

### 4. Gate for starting Volvisor integration relative to cluster-1.0

Volvisor integration MUST NOT be on the cluster-1.0 critical path and MUST NOT
change the E07–E13 qualification surface. Milestone references
[M1](../../plans/2026-12-08-chv-cluster-live-migration-program.md#m1--remote-management-end-of-e01e02-adr-029-gate-p1p2),
[M4](../../plans/2026-12-08-chv-cluster-live-migration-program.md#m4--live-migration-end-of-e09),
and
[M8](../../plans/2026-12-08-chv-cluster-live-migration-program.md#m8--qualification-end-of-e13)
below are program milestones from the cluster-1.0 live-migration program plan,
not the `M1`/`M4` scenario IDs in the
[cluster qualification spec](../cluster/cluster-qualification-spec.md#7-scenario-matrix).
The following gates apply:

| Stage | Start gate | What is allowed before the next gate |
|---|---|---|
| **P3 — `VolumeBackend` seam, client, shadow mode** | cluster-1.0 **E01 / transition-plan Gate P1 (ADR-029 P1)** (remote dispatch) has passed. As the transition plan already permits, P3 may run alongside E02/P2 and P5 on a separate branch/lab; it MUST NOT alter the E07–E13 evidence lanes. No tenant-visible class before **M1**. | Router/adapter work, contract tests against the exact pin, ownership negative tests, and a shadow `volvisord` that creates and attaches **no** tenant volume. No tenant-visible Volvisor class. |
| **P4 — native-local lifecycle** | P3 gate passed **and** cluster-1.0 **M4** (shared-storage live migration) passed. This is a proposed conservative sequencing constraint so that two storage authorities are not being qualified on the same cluster lanes. | Isolated single-tenant lab/qualification work only, exactly as transition-plan Gate P4 permits. No multi-tenant enablement and no default flip. |
| **Tenant enablement and P7 default flip** | The general P7.1 new-install default flip requires cluster-1.0 **M8** qualification complete, transition-plan **P6** failure campaign complete, the exact class's ADR-028 qualification complete, the support matrix updated from that evidence, **and the Gate P4 read-authentication re-pin**. Until that re-pin lands, only isolated single-tenant lab/qualification enablement is allowed; multi-tenant default enablement is blocked. | Only the classes and operations the connected Volvisor instance advertises and the matrix lists. Everything else fails closed. |

The gate is about **starting** integration, not about weakening its exit
criteria. A green P3/P4 unit or lab result is not a production-support claim,
and P7's default flip is not a prerequisite for cluster-1.0.

## Consequences

### Positive

- Operators get one answer for which classes survive, who owns them, and how
  they leave them.
- The interim NFS class has both a capability trigger and a calendar decision
  point, so it cannot become permanent by silence.
- iSCSI and Ceph stop consuming qualification effort without an explicit
  decision; Ceph effort goes to the ADR-028 Volvisor path instead.
- Volvisor work can begin in bounded stages without destabilizing the
  cluster-1.0 evidence lanes.

### Negative and risks

- Two storage authorities coexist until P7 completes. The owner column and
  negative tests are the safety boundary, not an operational convenience.
- `local` file storage has no named Volvisor successor in the current pin.
  Operators may need an explicit offline move to LVM-backed `native-local` or
  must wait for a separately qualified file-capable provider.
- The proposed 2027-12-31 backstop may arrive before a Volvisor
  shared-filesystem provider. If ratified and not amended, new `nfs` creation
  freezes at the first release cut after that date;
  existing volumes are not auto-deleted and keep the then-current
  support-matrix exclusions, but the cluster's shared-storage growth path is
  constrained.
- Keeping unqualified iSCSI/Ceph source in-tree still carries maintenance and
  review cost. The mitigation is the freeze plus removal with stord, not an
  unqualified support claim.
- An offline copy is a downtime operation and can be large. It must report the
  measured window and must never delete the source automatically.

## Alternatives considered

| Alternative | Why not chosen |
|---|---|
| Qualify the stord iSCSI/Ceph adapters for cluster-1.0 | Multiplies the class × owner × migration matrix and contradicts ADR-028's instruction not to grow parallel Ceph/LVM authorities. Their `destroy()` refusal makes them unsafe to present as a shortcut. |
| Delete the iSCSI/Ceph adapters in this documentation change | A docs decision cannot remove code or prove that no user depends on the fail-closed behavior. Removal belongs in a dedicated code change; P7.4 is the latest boundary. |
| Wait for a Volvisor shared-filesystem provider instead of interim NFS | Leaves cluster-1.0 without its migration substrate behind an unimplemented provider. ADR-031 already rejected this. |
| Give `nfs` no calendar backstop | The existing trigger is necessary but can be indefinitely deferred. The backstop forces a recorded decision while leaving existing data intact. |
| Start Volvisor P3/P4 on the cluster-1.0 critical path | Risks the E07–E13 evidence lanes and creates two authorities before the cluster substrate is proven. M1/M4/M8 gates bound that risk. |
| Treat `nfs` as a permanent alias for a future Volvisor provider | Hides an ownership and provider change behind a familiar name, contrary to D-VS4's no-translation rule. |

## Qualification and evidence rules

1. This ADR changes no maturity tier and no release claim. The support matrix
   is updated only with the lifetime/sunset policy; its evidence rows remain
   capped by their cited lanes.
2. Each successor class requires its own exact-SHA, real-host, failure-injection
   evidence under ADR-028 and the cluster qualification spec. A merged adapter,
   a capability advertisement, or a lab run is not qualification.
3. Any PR that implements an adapter removal, an ownership migration, or a
   copy/switch path is a high-risk storage change and MUST carry the
   data-loss/isolation disclosure and linked verification evidence required by
   `CONTRIBUTING.md`.
4. Support-matrix lifetime text MUST be updated when a gate in this ADR fires.
   The matrix MUST NOT describe `nfs` as strategic, multi-export, or
   Volvisor-backed, and MUST NOT describe iSCSI/Ceph as qualified.

## Related documents

- [ADR-004 — Storage Datapath Model](004-storage-datapath.md)
- [ADR-028 — Volvisor Storage Orchestration](028-volvisor-storage-orchestration.md)
- [ADR-031 — Shared-Storage Migration Substrate](031-shared-storage-migration-substrate.md)
- [Multi-host and Volvisor transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)
  (D-VS2/D-VS4, P3/P4/P6/P7)
- [cluster-1.0 program brief](../../plans/2026-12-08-chv-cluster-program-brief.md)
  (D4, D9, Waves 4–8)
- [cluster-1.0 canonical decisions](../../plans/2026-12-08-cluster-canonical-decisions.md)
  (D-CL1 lease authority, D-CL11 upgrade bootstrap)
- [E07 — NFS class](../../plans/epics/cluster-1.0/E07-nfs-class.md),
  [E08 — offline volume migration](../../plans/epics/cluster-1.0/E08-volume-migration.md),
  [E09 — live migration](../../plans/epics/cluster-1.0/E09-live-migration.md)
- [CHV volume backend contract v1](../contracts/chv-volume-backend-v1.md)
- [CHV cluster storage profile v1](../contracts/chv-cluster-storage-profile-v1.md)
- [NFS shared storage spec](../cluster/nfs-shared-storage-spec.md)
- [Issue #379 — storage-class dispatch](../../design/issue-379-storage-class-dispatch.md)
  (§8: iSCSI/Ceph unqualified)
- [rc.18 support matrix](../../release/v0.4.0-rc.18-support-matrix.md) and
  [release status](../../release/current-status.md)

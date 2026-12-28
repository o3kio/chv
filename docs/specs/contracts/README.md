# CHV contracts index

Contracts are the versioned, implementable boundary between CHV components.
An ADR records the decision; a contract records the wire/DB/API shape that must
not drift between the control plane, agents, storage, network, and clients.

**Precedence.** For cluster-1.0, the canonical decision annex
[`docs/plans/2026-12-08-cluster-canonical-decisions.md`](../../plans/2026-12-08-cluster-canonical-decisions.md)
(D-CL1…D-CL13) wins over any conflicting ADR, spec, contract, or epic until
both are corrected together. Ratified ADR-029 (multi-host mTLS), ADR-011
(single active control plane, amended by ADR-051 for one passive non-serving
replica), ADR-028 (Volvisor authority), ADR-004 (storage datapath), and
ADR-021 (fabric) remain binding.

## Status

| Status | Meaning |
|---|---|
| Ratified | Implemented or accepted and binding. |
| Proposed | Drafted for the `cluster-1.0` program; implementation epics consume it, but no capability is claimed until E13 qualification evidence. |
| Draft | Design-only contract; not yet implemented or qualified. |
| Superseded | Kept for history; do not implement. |

## Existing contracts

| Contract | Status | Owner / notes |
|---|---|---|
| [`cellhv-compatibility-claims-v1.md`](cellhv-compatibility-claims-v1.md) | Ratified | Compatibility claims for the CellHV/libvirt surface. |
| [`cellhv-libvirt-compatibility-profile-v1.md`](cellhv-libvirt-compatibility-profile-v1.md) | Ratified | libvirt compatibility profile. |
| [`cellhv-o3k-core-client-contract-v1.md`](cellhv-o3k-core-client-contract-v1.md) | Ratified | o3k Core client boundary. |
| [`chv-monitor-agent-security-plugins-v1.md`](chv-monitor-agent-security-plugins-v1.md) | Ratified | Monitor-agent plugin security. |
| [`chv-monitoring-ingestion-v1.md`](chv-monitoring-ingestion-v1.md) | Ratified | Monitoring ingestion. |
| [`chv-monitoring-metrics-v1.md`](chv-monitoring-metrics-v1.md) | Ratified | Monitoring metric dictionary. |
| [`chv-monitoring-query-alerts-v1.md`](chv-monitoring-query-alerts-v1.md) | Ratified | Monitoring query/alert API. |
| [`chv-monitoring-vsock-v1.md`](chv-monitoring-vsock-v1.md) | Ratified | Monitoring vsock relay. |
| [`chv-vm-boot-contract-v1.md`](chv-vm-boot-contract-v1.md) | Ratified | VM boot contract. |
| [`chv-volume-backend-v1.md`](chv-volume-backend-v1.md) | Ratified (amended) | Volume backend; the `nfs` class amendment and E11 snapshot ownership are recorded in §3.3 and §9. |
| [`chv-graphical-console-v1.md`](chv-graphical-console-v1.md) | Draft | Graphical console WebSocket proxy (VNC/RDP); design only, not implemented or qualified. |

## cluster-1.0 contracts

All are **Proposed** for cluster-1.0 (older contracts 2026-12-08;
`chv-control-plane-replication-v1` 2026-12-18). Implement in the owning epic;
do not claim the capability before E13.

| Contract | Authority | Consuming epic |
|---|---|---|
| [`chv-cluster-api-v1.md`](chv-cluster-api-v1.md) | ADR-030, ADR-029 | E01, E02, E05 |
| [`chv-network-model-v1.md`](chv-network-model-v1.md) | ADR-032 | E03 |
| [`chv-cluster-storage-profile-v1.md`](chv-cluster-storage-profile-v1.md) | ADR-031, ADR-004 amendment | E07, E08 |
| [`chv-live-migration-v1.md`](chv-live-migration-v1.md) | ADR-033, ADR-031 (lease/ownership invariants; ADR-034 superseded) | E09 |
| [`chv-cluster-compatibility-matrix-v1.md`](chv-cluster-compatibility-matrix-v1.md) | ADR-035 | E10 |
| [`chv-backup-restore-v1.md`](chv-backup-restore-v1.md) | ADR-036 | E11 |
| [`chv-control-plane-replication-v1.md`](chv-control-plane-replication-v1.md) | ADR-051, ADR-011/ADR-030 amendments | E14 |
| [`chv-ha-policy-v1.md`](chv-ha-policy-v1.md) | **Superseded** by ADR-051 (historical ADR-034) | E12 (superseded) |

## ADR 030–036, ADR-051, and ADR-057 cross-reference

| ADR | Spec | Contract(s) | Epic |
|---|---|---|---|
| [030 — Cluster topology and CP availability](../adr/030-cluster-topology-and-control-plane-availability.md) | [`cluster-control-plane-spec.md`](../cluster/cluster-control-plane-spec.md) | [`chv-cluster-api-v1.md`](chv-cluster-api-v1.md) | E01, E02, E05, E14 |
| [051 — Active-passive control-plane replication](../adr/051-active-passive-control-plane-replication.md) | [`control-plane-replication-spec.md`](../cluster/control-plane-replication-spec.md) | [`chv-control-plane-replication-v1.md`](chv-control-plane-replication-v1.md) | E14 |
| [031 — Shared-storage migration substrate](../adr/031-shared-storage-migration-substrate.md) | [`nfs-shared-storage-spec.md`](../cluster/nfs-shared-storage-spec.md) | [`chv-cluster-storage-profile-v1.md`](chv-cluster-storage-profile-v1.md) | E07, E08 |
| [032 — Cluster network VLAN model](../adr/032-cluster-network-vlan-model.md) | [`cluster-network-vlan-spec.md`](../cluster/cluster-network-vlan-spec.md) | [`chv-network-model-v1.md`](chv-network-model-v1.md) | E03 |
| [033 — Live migration over shared storage](../adr/033-live-migration-shared-storage.md) | [`live-migration-cluster-spec.md`](../cluster/live-migration-cluster-spec.md) | [`chv-live-migration-v1.md`](chv-live-migration-v1.md) | E09 |
| [034 — HA fencing and failure recovery](../adr/034-ha-fencing-and-failure-recovery.md) (superseded by ADR-051) | [`ha-failover-spec.md`](../cluster/ha-failover-spec.md) (superseded) | [`chv-ha-policy-v1.md`](chv-ha-policy-v1.md) (superseded) | E12 (superseded) |
| [035 — Rolling upgrade and cluster compatibility](../adr/035-rolling-upgrade-and-cluster-compatibility.md) | [`rolling-upgrade-spec.md`](../cluster/rolling-upgrade-spec.md) | [`chv-cluster-compatibility-matrix-v1.md`](chv-cluster-compatibility-matrix-v1.md) | E10 |
| [036 — Backup and restore architecture](../adr/036-backup-and-restore-architecture.md) | [`backup-restore-spec.md`](../cluster/backup-restore-spec.md) | [`chv-backup-restore-v1.md`](chv-backup-restore-v1.md) | E11 |
| [057 — Graphical console proxy](../adr/057-graphical-console-proxy.md) | [`graphical-console-spec.md`](../component/graphical-console-spec.md) | [`chv-graphical-console-v1.md`](chv-graphical-console-v1.md) | — (Draft) |

Qualification and claim boundaries are in
[`cluster-qualification-spec.md`](../cluster/cluster-qualification-spec.md) and
[`docs/evidence/cluster-1.0/INDEX.md`](../../evidence/cluster-1.0/INDEX.md).

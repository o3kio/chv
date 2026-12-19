# ADR-011 — Single-Node Control Plane with SQLite

## Status
Accepted — amended by [ADR-051](051-active-passive-control-plane-replication.md) (2026-12-18).

ADR-051 narrows the "no replication" and "no multi-instance deployment"
language below: the control plane remains one active SQLite writer with no
leader election and no active-active/multi-writer deployment, but one passive,
non-serving replica on a second host is permitted for recovery. The replica
never serves control-plane traffic or accepts writes without an explicit fenced
promotion.

## Date
2026-05-07

## Context
CHV targets sovereign edge environments with small cluster sizes of approximately 20 nodes. Operational simplicity is a primary goal: single binary, single database file, minimal dependencies.

The system already implements partition autonomy (ADR-006): agents preserve runtime state during control-plane outage and VMs continue running. HA control planes introduce consensus complexity (leader election, split-brain, quorum) that is disproportionate for the target scale.

SQLite is already configured with WAL mode, Synchronous=Normal, foreign_keys=ON, busy_timeout=5s, max 16 connections, acquire_timeout=5s. Pre-migration backup already exists: copies DB to `/var/lib/chv/backups/{db}.{timestamp}.bak`, retaining the last 10 backups.

## Decision
- One control-plane process per cluster, managing up to approximately 20 nodes (soft target, not enforced at enrollment)
- SQLite in WAL mode as the sole persistence layer (single-writer model)
- No active-active/HA control plane: no leader election and no second serving
  or writing instance. (As amended by ADR-051, one passive, non-serving SQLite
  replica on a second host is permitted for recovery.)
- The control plane is SPOF for management operations only (create VM, migrate, delete, resource changes)
- Running workloads are unaffected by control-plane outage (partition autonomy, ADR-006)
- Agents cache desired state locally (NodeCache with vm_fragments, volume_fragments, network_fragments as JSON on disk) and continue executing cached intent during outage
- Agents queue messages for the control plane during outage and flush them in order after reconnection
- DR strategy: verified periodic snapshot bundles plus optional S3 and/or the
  ADR-051 active-passive peer replica; restore/promotion is manual and fenced
  (stop/fence the old CP, verify/restore DB + key + certs + cluster identity,
  `adopt --new-instance`, distribute trust update, restart, agents reconnect).
  The former pre-migration copies remain a separate upgrade safeguard.
- Scale-out: if more than approximately 20 nodes are needed, deploy a second independent control plane as a separate failure domain (not a second writer for the same cluster)

## Consequences
Pros:
- Zero distributed systems complexity (no Raft, no Paxos, no etcd dependency)
- Single file backup and restore (SQLite is a single file)
- Deterministic behavior (no split-brain, no quorum loss scenarios within the active writer)
- Minimal resource footprint on the management node
- Already implemented and tested

Cons:
- Control-plane outage blocks ALL management operations (no automatic redundancy)
- Single-writer model limits concurrent API throughput (acceptable at 20-node scale)
- Manual promotion: operator must fence the old CP and promote the passive replica or verified backup to a new host if the management node fails
- Recovery lag: RPO is the newest durable peer acknowledgement or verified snapshot, not zero (ADR-051)

## Guardrails
- Enrollment MUST NOT hard-reject nodes beyond the 20-node target (soft limit only)
- Agent NodeCache MUST persist to disk so it survives an agent restart during partition
- Verified control-plane snapshots/replication are governed by ADR-051; the
  passive replica MUST NOT serve control-plane traffic or open SQLite writable
- Control-plane startup MUST validate SQLite integrity before accepting connections
- Agent reconnection MUST flush all queued messages in order after control-plane recovery

## Related ADRs
- **ADR-051** (active-passive control-plane replication): amends this ADR with one passive non-serving replica, verified snapshot bundles, and fenced manual promotion
- **ADR-006** (partition-policy): defines agent autonomy during control-plane outage
- **ADR-003** (node-state-machine): defines node states that continue during partition
- **ADR-012** (disk-migration): relies on the control plane being available for migration orchestration
- **ADR-013** (network-overlay): relies on the control plane for VTEP registry coordination

---
title: "E01 — Ratified multi-host transport (ADR-029 P1)"
labels:
  - p1
  - pre-production
program: cluster-1.0
wave: 1
depends_on:
  - E00
---

## 1. Summary

Implement the ratified multi-host transport: mTLS agent identity, endpoint
advertisement, enrollment, certificate rotation and revocation, the pooled
per-node client, and the `9443/tcp` listener posture. This is ADR-029 P1 and
the critical path for every cluster capability.

## 2. Goal

A control plane and a node complete an authenticated, mutually verified gRPC
handshake over the network; identity is derived from certificates, endpoint
changes are fenced, and a revoked node cannot reconnect.

## 3. Scope

- mTLS for CP→agent and agent→CP with per-node identities.
- Enrollment with single-use bootstrap tokens and a node CA.
- Certificate rotation and a revocation denylist.
- Endpoint learning from authenticated inventory, and the endpoint-generation
  fence.
- Pooled clients keyed by `(node_id, endpoint_generation)`.
- `deployment.topology` enforcement at listener level.

## 4. Non-goals

- No cluster scheduling, drain, or placement semantics (E02/E05).
- No storage, migration, VLAN, or HA behaviour, including no control-plane
  replication or passive-receiver implementation (ADR-051/E14 is separate).
- No control-plane HA or automatic failover; ADR-011 stands as amended by
  ADR-051 (one passive, non-serving replica is permitted, not delivered here).
- No second identity mechanism, token format, or crypto suite.

## 5. Dependencies

- E00 (feature flags, packaging split, topology validation).

## 6. Design

> execute ADR-029 P1.1–P1.10; do not redesign.

Where the ADR and the code disagree, stop and fix the contract or ADR in a
separate PR; do not "improve" the protocol inside this epic.

The transport is request/response gRPC over mTLS. The CP dials
`<advertise_addr>:9443` with the node's server identity pinned to `node_id`;
the agent dials the CP with its client identity. Enrollment is the only
unauthenticated-then-authenticated transition and is token-gated.

Rotation issues both identities and bumps `agent_endpoint_generation`; the
pool evicts the old channel by generation, never by hostname.

### Files and crates

- `crates/chv-controlplane-service/src/enrollment.rs`
- `crates/chv-controlplane-service/src/node_client.rs`
- `crates/chv-controlplane-service/src/node_client_pool.rs`
- `crates/chv-agent-core/src/agent_server.rs`
- `proto/controlplane/control-plane-node.proto` (`EnrollmentService`,
  `NodeInventory`, `ServiceVersions`)
- `cmd/chv-controlplane/src/bootstrap.rs`, `cmd/chv-agent/src/main.rs`
- `scripts/install.sh`, `packaging/nfpm/chv-node.yaml`
- `proposed: crates/chv-controlplane-service/src/pki.rs` (only if ADR-029 puts
  issuance outside `enrollment.rs`)

## 7. Work breakdown

1. P1.1–P1.3: identity material, enrollment RPC, node CA, bootstrap tokens.
2. P1.4–P1.6: mTLS listeners on both sides, endpoint advertisement, topology
   enforcement.
3. P1.7–P1.8: rotation, revocation, denylist enforcement at handshake.
4. P1.9: pooled client + generation fence + circuit breaker.
5. P1.10: refusal and audit wiring; evidence capture.
6. One epic per session: this epic is one PR series, no drive-by refactors.

## 8. Error handling

| Code | Condition | Mapping |
|---|---|---|
| `ENROLLMENT_TOKEN_INVALID` | Unknown, expired, or consumed token | `AccessDenied`, 403 |
| `ENROLLMENT_TOKEN_REUSED` | Consumed token presented by a different identity | `PermissionDenied`, 403 |
| `NODE_IDENTITY_MISMATCH` | Certificate CN/SAN does not match `node_id` | `Unauthenticated`, 401 |
| `CERTIFICATE_REVOKED` | Serial present in the denylist | `Unauthenticated`, 401 |
| `NODE_ENDPOINT_INVALID` | Advertised address is loopback, link-local, or multicast | `InvalidArgument`, 400 |
| `TOPOLOGY_MISMATCH` | `multi-host` with a unix-only or missing listener | `FailedPrecondition`, 409 |

All are terminal for the attempt; only transport-level `UNAVAILABLE` is
retried, with bounded backoff. Refusals are audited, never retried by a reaper.

**Token outcomes (implemented 2026-12-12):** the store records the consuming
node identity with the atomic one-time consumption
(`bootstrap_tokens.consumed_by_node_id`, migration
`0090_bootstrap_token_consumer.sql`). Enrollment maps an unknown or expired
token, and a token replayed by the identity that consumed it, to
`ENROLLMENT_TOKEN_INVALID`; a consumed token presented by a *different* bound
identity maps to `ENROLLMENT_TOKEN_REUSED` and logs the recorded consumer.
Both are `PermissionDenied` (gRPC `PERMISSION_DENIED`, HTTP 403 — the 403
`AccessDenied` class; gRPC has no separate `ACCESS_DENIED` code). Tokens
consumed before migration 0090 carry no identity and cannot prove a different
presenter, so they stay INVALID. These outcomes were implemented after the
E01 transport evidence capture; the transport evidence doc records that
history.

## 9. Tests and evidence

- Unit: token single-use, CN/SAN validation, generation-keyed pool eviction,
  denylist lookup.
- Integration: enroll → inventory → rotate → revoke, including a revoked
  reconnect attempt; CP restart mid-session.
- 3-node lane: install from packages, enroll three nodes, kill and restart
  one, assert it reconnects with a new endpoint generation.
- 5-node lane: enrollment at 5 nodes and a partition that isolates one node;
  no cross-node identity confusion.
- Evidence (proposed): `docs/evidence/cluster-1.0/E01-transport.md` with handshake
  transcripts (certificate serials redacted), rotation/revocation logs, and
  the partition result.

## 10. Risks and rollback

- Risk: tightening mTLS breaks existing unix-socket installs. Mitigation:
  keep `agent_transport=unix` as an explicit same-host path; test both.
- Risk: a rotation races an in-flight RPC. Mitigation: generation fence plus
  bounded retry; the old channel is drained, not killed mid-call.
- Rollback: reverting listener enforcement restores the previous posture but
  MUST be accompanied by a support note; it is not a silent downgrade.

## 11. References

- `docs/specs/adr/029-multi-host-dispatch.md` (P1.1–P1.10, I1–I7)
- `docs/plans/2026-11-02-multihost-and-volvisor-transition.md` (P1, Gate P1)
- `docs/specs/cluster/cluster-control-plane-spec.md`
- `docs/specs/contracts/chv-cluster-api-v1.md` (§3.4, §8)
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (§3.1)
- Proto: `proto/controlplane/control-plane-node.proto`

**No capability claim.** Passing E01 proves transport, not cluster operation:
no UI or doc may claim multi-host scheduling, migration, HA, or control-plane
replication on this
evidence alone.

# `chv-nwd` Component Spec

## Purpose
`chv-nwd` is the host-side network control service for tenant connectivity and policy.

## MVP-1 functions
- bridge creation and verification
- Linux namespace lifecycle
- tap/veth wiring
- routing rules
- NAT rules
- DHCP service
- DNS service
- firewall rule application
- basic public exposure / LB functions

## Non-goals
- no network VM in MVP-1
- no eBPF VXLAN datapath; kernel VXLAN owns encapsulation/decapsulation
- no distributed overlay control plane
- no full flow-state replication guarantee during upgrades

## Responsibilities
- converge topology from desired state
- attach and detach VM NICs. Core-managed attachment operations use the
  VM's attachment identity as the nwd port identity (`nic_id`) and carry the
  network id, MAC/IP addressing, and any durable L2/firewall fields, so
  multiple NICs on one network stay distinct. Attach/replace is stopped-VM
  only in B1 step 1. nwd serializes NIC attach/detach/delete/policy/overlay/
  DHCP+DNS scope operations per network under the same per-network
  `network_op_lock` with lock ordering `network_op_lock` -> `fabric_ops` ->
  `policy_persist`/executor/DHCP/nft locks. `ensure_network_topology`,
  `update_overlay`, `delete_network_topology`, policy saves, attach/detach,
  and both scope RPCs hold that lock across topology read, desired-policy
  record/journal, executor apply, and delete/ensure coordination, so concurrent
  attach/overlay/delete cannot observe a half-applied topology, resurrect a
  policy journal entry, or race policy re-scope. `refresh_policy_scope`
  snapshots both firewall and NAT halves atomically under the caller-held
  `network_op_lock` and applies both without re-reading or releasing;
  `policy_version` is caller bookkeeping (content hash / `policy-N` / `v1`)
  rather than a comparable global sequence. Direct `AttachVmNic` validates any
  non-empty MAC/IP/replace-MAC with the shared canonical MAC/IPv4 helpers
  before topology/tap/DHCP mutation and fails typed `InvalidArgument`; empty
  MAC/IP remain legacy no-ops. `AttachVmNic` is transactional per call: it
  records whether the tap was newly created or reused (returned as
  `tap_created`), snapshots prior tap master/MTU/up state and the DHCP hosts
  file, and on tap setup, DHCP write, or mandatory post-attach eBPF
  policy/ingress/policy-guard refresh failure deletes only a newly created tap
  (never a pre-existing tap), restores prior reused-tap state, and reverts the
  DHCP reservation. Reused-tap restoration re-reads `ip link` detail before
  every conditional master/MTU/up restore action so a change to one attribute
  (for example enslaving a master resetting MTU/up) cannot be skipped from a
  stale snapshot. If compensation itself fails the RPC returns one typed error
  preserving the original failure code and appending
  `; rollback also failed: <rollback>` so both causes are reported and the
  attach remains failed. Attach/replace policy refresh is sequential and
  network-scoped (firewall then NAT): if firewall apply succeeds and NAT
  refresh fails, attach fails closed and rolls back the NIC/DHCP state while
  the successful network-scoped firewall policy update intentionally persists
  (it is not reverted by attach rollback). Invalid DHCP host fields (including
  `,`, CR, or LF in MAC/IP values) fail typed `InvalidArgument` before
  rewriting, while empty MAC/IP remain no-ops. The agent orchestrates
  replacement as create-new-port then detach-old-port with reverse compensation
  through `DetachVmNic`/`AttachVmNic` rather than a single nwd multi-port
  transaction; it distinguishes pre-nwd failures from post-mutation failures,
  attempts every applicable compensation, and on a compensating failure returns
  a typed combined rollback error preserving original and rollback causes
  rather than claiming rollback completed. Detach validates encoded
  `<attachment_id>::<network_ref>` port network against `req.network_id` and
  rejects malformed encoded values before locking/executor, and validates
  VM/network/non-empty MAC canonically against resolved attachment metadata
  when available, failing typed `InvalidArgument`; legacy bare/MAC ids without
  `::` and genuine already-gone detach remain accepted/idempotent.
- release a VM NIC's DHCP reservation when its tap is detached (#792):
  `DetachVmNicRequest.vm_mac` names the reservation to drop from
  `dnsmasq-<network>.hosts`. All DHCP hosts-file and shared config mutations
  (attach/replace upsert, detach removal, DHCP/DNS scope ensure/update, and
  whole-network teardown) serialize per network under an in-process async mutex
  plus an OS exclusive lock file (`.dnsmasq-<network_id>.lock`) in the state
  directory, rewrite atomically with temp/fsync/rename plus directory fsync,
  and reload a running dnsmasq with `SIGHUP`. `ensure_dhcp_scope` and
  `ensure_dns_scope` share the same per-network guard, runtime directory, and
  shared `dnsmasq-<network>.conf`; each rewrite preserves the other's lines
  (DHCP scope keeps DNS `port=53`/`server=`/`address=/` and MTU option, DNS
  scope keeps DHCP lines). `ensure_dhcp_scope` stages config and initial hosts
  and `ensure_dns_scope` stages config, restoring exact prior bytes or removing
  newly created files on any failed write or dnsmasq start; executor
  `start_dnsmasq` uses the same staged atomic path. Rollback failures preserve
  the original typed error and append `; rollback also failed: <rollback>`.
  Detach removes the tap first and then the reservation; a hosts rewrite error
  fails the RPC with the tap already gone, and retry is safe. An empty `vm_mac`,
  a missing hosts file, or an already-removed MAC is a successful no-op, so
  duplicate detaches are safe. Whole-network teardown keeps its separate
  `remove_hosts` path, using the same serialization. nwd's local network-id
  validators (topology journal/policy/exposure store, DHCP/DNS scope, executor
  sanitization) delegate to the canonical `chv_common::validate_safe_id`
  contract so they share the same `.`/`..`/colon/length bounds as Core, agent,
  and control plane.
- **Online NIC attach (ADR-053; O2c default-off implementation):** the
  running-VM add/attach path reuses the same transactional `AttachVmNic`
  port/tap/DHCP/policy semantics, canonical `<attachment_id>::<network_ref>`
  identity, per-network `network_op_lock` serialization, `tap_created`
  ownership, and compensation rules described above. O2c implements this path
  only behind a default-false internal gate; no live capability token is
  advertised and no nested-KVM or guest-network qualification is claimed. The
  additive nwd `DetachVmNicRequest.preserve_tap = 6` field lets runtime
  rollback of a proven-not-applied `add_net` restore rolled-back reused-tap
  state and revert the DHCP reservation without deleting a pre-existing tap;
  legacy detach (`preserve_tap = false`) is unchanged. If transactional
  rollback evidence (the per-process retained attach outcome) is unavailable,
  `preserve_tap = true` fails closed with a typed `FAILED_PRECONDITION` error
  naming `NETWORK_ATTACHMENT_ROLLBACK_UNAVAILABLE`; it never deletes the
  pre-existing tap, blind-removes the DHCP reservation, or removes attachment
  metadata. Live detach/replace remain stopped-only; old agents that ignore
  `AttachNetworkRequest.online` must fail closed on their stopped-only path
  for a running VM, and legacy
  non-Core attach refuses `online=true` in-band before side effects. After nwd
  succeeds, the Core runtime owns the live VMM `add_net` presentation, device
  observation, atomic `vm-config.json` convergence, and partial/ambiguous
  handling; nwd must not treat a live NIC attach as a reason to delete/recreate
  a pre-existing tap or alter another network's ports.
- expose policy application through a typed local API
- preserve topology where possible across daemon restart
- publish health and namespace state
- publish Prometheus metrics on the dedicated `metrics_bind` listener
  (loopback default `127.0.0.1:9102`, unauthenticated; issue #657)

## Traffic policy
- east-west traffic stays local when safe
- routed/NAT/public exposure flows are managed through `chv-nwd` functions

## Service model
- one `chv-nwd` per node in MVP-1
- upgrade mode: drain and replace

## Recovery model
- prefer deterministic reconstruction from desired state plus local cache
- allow brief active-flow disturbance if exact flow preservation is not implemented

## Multi-node Overlay Status

`chv-nwd` owns kernel VXLAN interface lifecycle and explicit FDB management for multi-node L2 overlays. eBPF scope is policy enforcement, rate limiting, and counters at TC hooks; it must not be treated as the overlay datapath. Control-plane VNI/VTEP coordination is still required for new joins, migrations, and FDB updates.

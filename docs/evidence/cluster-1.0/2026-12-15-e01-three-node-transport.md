# E01 three-node transport lane — snapshot.10 (2026-12-15)

Status: **three-node nested-KVM transport lane executed on the package-installed
lab; every behaviour in §1–§6 observed. Lab evidence only — no qualification
claim.**

Environment: this repository's nested-virt lab, three L2 nodes on one host.
This is lab evidence, not production or KVM-hardware qualification, and the
tenant data plane remains policy-gated (the guest boots and its console is
captured; no reachability/DHCP/DNS/IP claim is made). "KVM" below means
`Hypervisor detected: KVM` inside the nested guest.

| Node | Address | Role |
|------|---------|------|
| node1 | 192.168.122.11 | agent (+ guests) — rotation, partition, reboot |
| node2 | 192.168.122.12 | control plane / BFF (sqlite `/var/lib/chv/controlplane.db`) |
| node3 | 192.168.122.13 | agent (+ guests) — endpoint change, revocation, re-enrollment |

Packages `0.4.0~snapshot.10.20261215.ge3302e15` on all three nodes (build and
install are recorded in
[`2026-12-15-snapshot10-1064-1065-verification.md`](2026-12-15-snapshot10-1064-1065-verification.md)).
Agents are core-managed, transport is unicast TCP mTLS on `:9443`
(`[agent.grpc] advertise_addr` + `port`), and the deployment is `multi-host`
(`auto` never dials the unix socket here).

## Baseline (2026-12-15 ~06:46 UTC)

| Node | `agent_endpoint_generation` | client serial | server serial | previous serial |
|---|---|---|---|---|
| node1 | 8 | `0a36cef4` | `74df555d` | `9008ca34` |
| node3 | 7 | `34edb560` | `fd60cb10` | `7c9f296c` |

Both `TenantReady` / `healthy` / `schedulable=true`, no VMs, no
`cloud-hypervisor` processes (the volume/VM baseline is the one recorded in
the snapshot.10 refresh doc). Core-managed identity lives in
`/var/lib/chv/agent/identity/g<ms>-<hash>/`; the live NodeCache is
`/var/lib/chv/cache/agent-cache.json`.

Safety artifacts for the revoke/re-enroll leg (root-only, `0600`):
`/root/controlplane-pre-e01-revoke-2026-12-15.db` (sqlite `.backup` on node2)
and `/root/agent-identity-pre-e01-revoke-2026-12-15.tar.gz` on node3
(`/var/lib/chv/agent/identity`, `/var/lib/chv/cache`, `/etc/chv`).

## 1. Certificate rotation (node1)

Rotation is interval-driven, so it was forced by ageing the recorded rotation
time instead of waiting 12 h: `chv-agent` stopped, `agent-cache.json`
`last_certificate_rotation_unix_ms` set to `1`, agent started. No other field
was changed.

```text
Dec 15 06:47:54 node1 chv-agent[210735]: 2026-12-15T06:47:54.102607Z  INFO chv_agent: published a complete rotated identity generation generation=g1797317274083-16d816e8e4ae
```

| Observation | Result |
|---|---|
| cache `last_certificate_rotation_unix_ms` after rotation | `1797317274091` (2026-12-15T06:47:54.091Z) |
| new generation on disk | `identity/g1797317274083-16d816e8e4ae/` |
| on-disk leaf serials | client `3439366230656337`, server `3534646232396266` (ASCII-hex of `496b0ec7` / `54db29bf`) |
| CP `nodes` row | generation `8 → 9`, client `0a36cef4 → 496b0ec7`, server `74df555d → 54db29bf`, previous `0a36cef4` |
| `node_certificate_issued_serials` | both new serials issued at `2026-12-15T06:47:54Z` (node1 total 18 rows) |
| generation pruning | `identity/` keeps the new generation plus `g1797295885328-b2bc16751668` as `previous` (its leaves are `0a36cef4`/`74df555d`, the CP's `previous_certificate_serial`); the generation behind `9008ca34` is gone |
| `chvctl node list` after the publish | `node1 TenantReady healthy schedulable=true` |
| no restart after the publish | rotation committed in-process: the listener reloaded the validated config on its next tick and the CP saw the new serials without a further restart |

Dispatch under the rotated identity: `chvctl vm create lab-e01-rot2 --node node1
--image e01-target-only --disk-size-gb 4` was accepted `06:48:51.161Z` and
`succeeded` at `06:49:28.265Z` (37.104 s; VMM spawn `06:49:13.030Z`). The
`console.log` was 50,419 bytes with one fresh `Linux version` banner and no
`BOOT_DID_NOT_EXECUTE`.

The first attempt of that dispatch used `--disk-size-gb 2` and was refused in
12 ms (`06:48:13.164 → .176`) with `INVALID_REQUEST`:

```text
open_volume: invalid argument: size_bytes — requested size_bytes 2147483648 is
smaller than the materialized seed image 3758096384 bytes
(/var/lib/chv/images/noble-lab.raw); refusing to materialize more than the
recorded capacity
```

That is the seed-image sizing guard (stord/#953;
[`chv-vm-boot-contract-v1.md` §8.1](../../specs/contracts/chv-vm-boot-contract-v1.md#81-seed-image-sizing))
refusing the undersized request on the rotated path; the VM was deleted and the
intent re-issued at the seed-image size (4 GiB).

## 2. Endpoint-generation eviction (node3)

`[agent.grpc] bind`/`port` changed `9443 → 9444`, `chv-agent` restarted.

| Observation | Result |
|---|---|
| listener | `LISTEN 0.0.0.0:9444` owned by the new `chv-agent` pid |
| CP `nodes` row | `agent_grpc_port 9444`, `agent_endpoint_generation 7 → 8`, `last_seen_at 06:50:35Z` |
| dispatch | `vm create lab-e01-ep --node node3 --disk-size-gb 4` accepted `06:50:39.140Z`, `succeeded` `06:51:08.751Z` (29.611 s) against `:9444` |
| revert to `9443` | `agent_grpc_port 9443`, `agent_endpoint_generation 8 → 9`, `last_seen_at 06:51:53Z` |

Both generations were unique and monotonic; the old endpoint was not retained
as a fallback and dispatch followed the advertised port each time.

## 3. Control-plane restart mid-session

`systemctl restart chv-controlplane` on node2 at `06:51:59Z`; BFF health `200`
after 3 s; both agents stayed up (no restart, no re-enrollment).

| Node | generation before | generation after | `last_seen_at` |
|---|---|---|---|
| node1 | 9 | 9 | `06:52:24Z` |
| node3 | 9 | 9 | `06:52:28Z` |

A second restart at `06:53Z` reproduced the same result (both `healthy`,
generations unchanged, `last_seen_at 06:53:33–34Z`). No agent journal line
recorded an enrollment or identity change across either restart.

**Degraded episode during this step (lab-state, not a transport defect).**
Immediately after the first restart node3 reported `Degraded`/`degraded`/
`schedulable=false`:

```text
disk pressure detected: available space below threshold
disk_available_bytes=3527507968 threshold_bytes=5368709120
state transition from=TenantReady to=Degraded
```

The node held six retained 3.5 GiB VM runtime directories from earlier lanes
(the #974 artifact-retention behaviour: a delete leaves the runtime directory
in place), so `/` was 90 % full and below the 5 GiB health threshold. The same
window also carried the #1070 symptom
(`dropping permanently undeliverable pending control-plane message …
VmStateReport … vm 2f44be0b… not found`) for an orphaned runtime record. After
removing the stale directories (no VM was running: `chvctl vm list` was empty
and there was no `cloud-hypervisor` process) the node returned to
`TenantReady`/`healthy` and the CP projection agreed. No CP or agent restart
was needed for the recovery, and the transport view was correct throughout.

## 4. One-node partition (node1)

Three runs of `iptables -I OUTPUT 1 -d 192.168.122.12 -p tcp --dport 8443
-j DROP` on node1, sampling `chvctl node list --output json` on the CP
(`placement.derived_health` / `evidence_age_seconds`):

| Run | t (offset after drop) | `health` | `state` | `schedulable` | derived | age |
|---|---|---|---|---|---|---|
| 1 | +5 s | healthy | TenantReady | true | healthy | 7 s |
| 1 | +15 s | degraded | TenantReady | false | suspect | 17 s |
| 1 | +31 s | unreachable | TenantReady | false | unreachable | 33 s |
| 2 | +20 s | degraded | TenantReady | false | suspect | 23 s |
| 3 | +40 s | unreachable | TenantReady | false | unreachable | 46 s |

Recovery after the rule was removed (`r+` = seconds after the drop was lifted):

| Run | lift | first sample after lift | healthy again |
|---|---|---|---|
| 1 | `06:54:52Z` | r+10: unreachable (age 44 s) | `06:55:38Z` (~46 s) |
| 2 | `06:56:17Z` | r+5: degraded/suspect (age 29 s) | r+10 (age 3 s) |
| 3 | `06:57:50Z` | r+5/r+10: unreachable (ages 52 s / 57 s) | r+20 (age 3 s) |

So the projection degrades to `suspect` roughly 10–15 s after contact stops,
to `unreachable` by ~30–40 s, and clears `schedulable` from the first
non-healthy derived state. Recovery is driven by the next successful report:
it was 10 s after a 20 s partition and 20 s after a 40 s one, but 46 s in run 1
once the node had been unreachable for over 30 s. The evidence age and the
derived label always moved together, and `schedulable` never returned before
the derived label did. The node's
own `state` stayed `TenantReady` throughout — the partition is a control-plane
view, not an agent state change. No `dropping permanently undeliverable`
message was logged for node1 during or after any of the three partitions, so
the #1065 drop path was not triggered by these short partitions.

## 5. Node reboot (node1)

`systemctl reboot`; SSH back after 23 s.

| Check | Result |
|---|---|
| units | `chv-agent`, `chv-stord`, `chv-nwd` all `active` |
| runtime dirs | `/run/chv/stord` and `/run/chv/nwd` `chv:chv 775`, `/run/netns root:chv 770` |
| listener | `agent gRPC TCP listener bound (mTLS required; client certificate CN enforced) listener=0.0.0.0:9443` at `06:59:10.637Z` |
| identity | no new generation, no enrollment line; CP serial `496b0ec7` and generation 9 unchanged |
| CP rows | one row per node (no duplicate), both `healthy`, `schedulable=true` |
| core journal | `operations` table intact at 50 rows; the newest rows are still the pre-reboot lane operations (newest `delete_vm` `06:49:57.158Z`) — the restart neither replayed nor duplicated one |

The agent recovered its managed identity from `/var/lib/chv/agent/identity`
and re-bound the same advertised endpoint; the CP did not need to re-enroll it.

## 6. Revocation and re-enrollment (node3)

### 6.1 Revocation

`chvctl node revoke-certificate node3 --reason "E01 3-node lab revocation
evidence"` at `06:59:51Z` denylisted the whole lineage (14 serials):

```text
Revoked certificate serial(s) 34edb560, fd60cb10, 7c9f296c, c94f55a2,
e7e9d0f0, 85edfcab, f49c7669, a4b8d9ed, 35c0f10b, b9705aee, 9ff91255,
21fd6410, 8a717f30, ca75700f for node node3. The node must re-enroll with a
fresh bootstrap token before it can authenticate or rotate again.
```

| Observation | Result |
|---|---|
| `node_certificate_revocations` | 14 rows for node3, `revoked_by=admin`, reason recorded |
| lineage arithmetic | 14 serials had been issued to node3 before the revoke and all 14 were denied; `node_certificate_issued_serials` now holds 16 rows, the extra pair being the later re-enrollment (the denylist stays at 14) |
| `chvctl node list` at +8 s | `node3 healthy TenantReady schedulable=false identity_revoked=true` (health is the last report; placement is already excluded) |
| agent journal | `failed to flush pending control-plane messages on tick … error=gRPC Unauthenticated: peer certificate is revoked` at `06:59:58.434Z` and every tick after |
| dispatch | `vm create --node node3` → `HTTP 404 NODE_NOT_FOUND` in <1 s: placement already excludes the node, so no dial was attempted |

The revocation was not bypassed on the established channel: the agent kept
failing per-RPC on every tick, and the CP never re-admitted the old leaf. The
dispatch refusal observed here came from placement (`NODE_NOT_FOUND`) rather
than the `resolve_node_endpoint` `NODE_IDENTITY_REVOKED` path; the latter is
unit-tested but was not the observed refusal in this lane (§7).

### 6.2 Re-enrollment with a fresh one-time token

Lab interventions, recorded because the installed role leaves no CLI verb for
this: a bootstrap token was minted through the localhost-only route
(`POST http://127.0.0.1:8080/internal/bootstrap-token`, one-time use), a
bootstrap client pair was minted on node2 with
[`scripts/gen-node-bootstrap-cert.sh`](../../../scripts/gen-node-bootstrap-cert.sh)
against the *current* `/etc/chv/pki/node-ca.{crt,key}`, and node3's local
`agent/identity` + `cache/agent-cache.json` were moved aside (never deleted) so
the agent re-enrolled instead of adopting the revoked generation.

Two procedural failures, both expected contracts rather than defects:

1. Token installed `0600 root:root` → `failed to read bootstrap token
   error=Permission denied`. The agent reads it as the `chv` service user;
   `root:chv 0640` is the installer's contract and worked.
2. The archived bootstrap pair from the 2026-12-12 lab setup was signed by a
   node CA the CP no longer trusts → TLS `received fatal alert: DecryptError`
   on every attempt until the pair was re-minted from the current node CA.

Successful enrollment at `07:01:36Z`:

```text
Dec 15 07:01:36 node3 chv-agent[103679]: 2026-12-15T07:01:36.782540Z  WARN chv_agent::identity: enrollment identity layout is unusable error=identity read client certificate at /var/lib/chv/agent/agent.crt failed: No such file or directory (os error 2)
Dec 15 07:01:36 node3 chv-agent[103679]: 2026-12-15T07:01:36.831450Z  INFO chv_agent: enrollment complete node_id=node3 generation=g1797318096823-e817ba7fd316
Dec 15 07:01:36 node3 chv-agent[103679]: 2026-12-15T07:01:36.873104Z  INFO chv_agent: agent gRPC TCP listener configured bind=0.0.0.0:9443 advertise_addr=192.168.122.13 port=9443 allowed_client_identity=chv-controlplane-client
Dec 15 07:01:36 node3 chv-agent[103679]: 2026-12-15T07:01:36.873796Z  INFO chv_agent_core::agent_server: agent gRPC TCP listener bound (mTLS required; client certificate CN enforced) listener=0.0.0.0:9443 transport="tcp" tls="mutual" allowed_client_identity=chv-controlplane-client
```

| Observation | Result |
|---|---|
| CP `nodes` row | generation `9 → 10`, client `34edb560 → f630f700`, server `fd60cb10 → 756c00f3`, previous cleared |
| `node_certificate_issued_serials` | new pair issued `2026-12-15T07:01:36Z`; node3 total 16 rows (append-only lineage retained) |
| denylist | 14 pre-revocation serials still denied; neither new serial appears |
| token | unused one-time tokens `1 → 0` (consumed); token file and bootstrap pair removed from node3 afterwards |
| `chvctl node list` | `node3 healthy TenantReady schedulable=true identity_revoked=false` |
| dispatch | `vm create lab-e01-reenroll --node node3 --disk-size-gb 4` accepted `07:02:14.199Z`, `succeeded` `07:02:42.031Z` (27.832 s), `console.log` 44,250 bytes / one `Linux version` banner, `BOOT_DID_NOT_EXECUTE` absent; deleted afterwards |

The new identity is a fresh enrollment generation (not a rotation), the
pre-revocation lineage stays denied, and the node is dispatchable again on the
original `:9443` endpoint.

## 7. Not run / limits

- Nested KVM on one host; no bare-metal, KVM-hardware, performance or
  shared-storage claim. E13 owns qualification.
- Three nodes, not five; the 5-node partition lane and the switch/ACL-layer
  partition (E03/E13) were not exercised. The drop rule was a host firewall.
- Rotation was forced by ageing the cache instead of waiting the 12 h
  interval; rotation under guest load is E10.
- No true `NODE_IDENTITY_REVOKED` dispatch refusal was observed (placement
  excluded the node first, producing `NODE_NOT_FOUND`); that path stays
  unit-tested only in this lane.
- Guest boot proves the kernel banner and console only; no data-plane
  (DHCP/DNS/reachability) claim. The pre-existing residuals this lane saw are
  unchanged: #974 runtime-directory retention after a delete, the #1070 stale
  runtime record / per-tick warning, and the #1071 cloud-init schema warning.
- The `core-managed` NodeCache archive `/var/lib/chv/agent/node-cache-v1.archive`
  still records the 2026-12-12 cutover state on both nodes. That is by design:
  it is the exact migration-source bytes verified against the migration marker
  (`cellhv-core-startup`), not a live rotation record — live identity state is
  the compatibility projection plus the Core store. Recorded here so a stale
  archive timestamp is not mistaken for a rotation defect later.

## 8. Commands used (condensed)

```bash
# baseline
sudo sqlite3 -header -column /var/lib/chv/controlplane.db \
  "select node_id,agent_endpoint_generation,certificate_serial,server_certificate_serial,previous_certificate_serial from nodes where removed_at is null;"
chvctl node list

# safety (node2 / node3)
sudo sqlite3 /var/lib/chv/controlplane.db ".backup /root/controlplane-pre-e01-revoke-2026-12-15.db"
sudo tar -czf /root/agent-identity-pre-e01-revoke-2026-12-15.tar.gz /var/lib/chv/agent/identity /var/lib/chv/cache /etc/chv

# rotation (node1)
sudo systemctl stop chv-agent
sudo python3 -c 'import json;p="/var/lib/chv/cache/agent-cache.json";d=json.load(open(p));d["last_certificate_rotation_unix_ms"]=1;json.dump(d,open(p,"w"))'
sudo chown chv:chv /var/lib/chv/cache/agent-cache.json && sudo chmod 600 /var/lib/chv/cache/agent-cache.json
sudo systemctl start chv-agent
sudo journalctl -u chv-agent --since "-20s" | grep "rotated identity"

# endpoint generation (node3): edit [agent.grpc] bind/port, then
sudo systemctl restart chv-agent

# control-plane restart (node2)
sudo systemctl restart chv-controlplane

# partition (node1)
sudo iptables -I OUTPUT 1 -d 192.168.122.12 -p tcp --dport 8443 -j DROP
sudo iptables -D OUTPUT -d 192.168.122.12/32 -p tcp -m tcp --dport 8443 -j DROP

# node reboot (node1)
sudo systemctl reboot

# revocation + re-enrollment (node2 / node3)
chvctl node revoke-certificate node3 --reason "E01 3-node lab revocation evidence"
curl -s -X POST http://127.0.0.1:8080/internal/bootstrap-token -H 'Content-Type: application/json' \
  --data '{"token":"<32-byte hex>","description":"e01-3node-reenroll-node3","one_time_use":true}'
sudo bash gen-node-bootstrap-cert.sh /etc/chv/pki node3 /root/e01-bootstrap   # script copied from scripts/ on node2
# node3: install token root:chv 0640 and the pair, move identity/cache aside, restart
sudo systemctl restart chv-agent
```

## 9. Result

Every E01 three-node scenario in this lane was observed as described on the
package-installed lab at `e3302e15`: rotation with generation/serial advance
and dispatch under the new identity, endpoint-generation eviction with dispatch
following the new port, CP restart without re-enrollment, a partition that
degrades then recovers the placement view, a node reboot that keeps its managed
identity, and a revocation that denies the whole lineage until a re-enrollment
with a fresh one-time token. The one path this lane did not reach — a
dispatch-level `NODE_IDENTITY_REVOKED` refusal — is called out in §7. No new
defect was filed from this lane; the observed residuals
(#974 retention, #1070 orphan record, #1071 cloud-init warning) are already
tracked. No qualification claim is made.

Final lab state: node1 has no residual `iptables` rule (only the `ACCEPT`
policy), node3's `/etc/chv/agent.toml` is byte-identical to the pre-lane backup,
no bootstrap token or bootstrap pair remains on node3, both nodes are
`TenantReady`/`healthy`/`schedulable`, `chvctl vm list` is empty and node3's `/`
is back to 43 % used.

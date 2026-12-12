# E01 — multi-host transport

**Status:** 5-node nested-KVM lane executed; 3-node lane is the first three of
the same five nodes. **Nested KVM, not bare metal**, so this is not
`MULTI-HOST-VERIFIED` and makes no qualification claim (E13 owns that). The
historical `f891a79f` capture below is retained; a **final-head re-capture at
`06746ece`** is recorded in its own section and supersedes the
contract-test-only status for the behaviours it exercises.
**Program:** `cluster-1.0`
**Epic:** [E01](../../plans/epics/cluster-1.0/E01-multi-host-transport.md)
**Capability claim:** none. Live migration and shared storage are E07/E09.

## Environment

| Field | Value |
|---|---|
| Source | Historical capture: `feat/e01-transport` at commit `f891a79f`. Final-head re-capture: `fix/e01-enrollment-generation` at commit `06746ece` (clean, pushed PR head), §[Final-head re-capture](#final-head-re-capture--06746ece) |
| Binaries | debug `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`; the historical rows used `f891a79f`, the final-head section used `06746ece` (`CARGO_PROFILE_DEV_DEBUG=0`) |
| Host | Linux KVM host, nested `svm` exposed to the guests |
| Control plane | host `192.168.122.1:8443` (mTLS), HTTP `127.0.0.1:8088`, metrics `127.0.0.1:9113`, SQLite |
| Nodes | `chv-c` `192.168.122.13`, `chv-d` `.14`, `chv-e` `.15`, `chv-f` `.16`, `chv-g` `.17` — 1 vCPU, 1 GiB each, cloud image, Ubuntu |
| PKI | three CAs from [`scripts/gen-multi-host-pki.sh`](../../../scripts/gen-multi-host-pki.sh); one bootstrap client credential per node from [`scripts/gen-node-bootstrap-cert.sh`](../../../scripts/gen-node-bootstrap-cert.sh) |
| Topology | `deployment.topology = "multi-host"`, `[agent_transport].mode = "tcp"`, agents bound `0.0.0.0:9443` (or `:9444` for the endpoint-change case) |
| Not used | NFS/shared storage, VXLAN, Cloud Hypervisor guests — E01 exercises enrollment and dispatch only |

The five guests are independent kernels under nested KVM. This is a real
network path (separate virtual NICs on `virbr0`), not five processes on one
kernel, but it is still a lab, not qualified hardware.

## 1. Enrollment and inventory

Control-plane PKI/config used (secrets elided):

```toml
deployment.topology = "multi-host"
[tls]
server_cert_path = "/tmp/opencode/e01/out/cp-server.crt"
server_key_path  = "/tmp/opencode/e01/out/cp-server.key"
client_ca_path   = "/tmp/opencode/e01/out/node-ca.crt"   # verifies node client certs
ca_cert_path     = "/tmp/opencode/e01/out/node-ca.crt"
ca_key_path      = "/tmp/opencode/e01/out/node-ca.key"
[agent_transport]
mode = "tcp"
[agent_transport.tls]
client_cert_path = "/tmp/opencode/e01/out/cp-client.crt"
client_key_path  = "/tmp/opencode/e01/out/cp-client.key"
ca_cert_path     = "/tmp/opencode/e01/out/node-ca.crt"
```

Per node:

```bash
scripts/gen-node-bootstrap-cert.sh /tmp/opencode/e01/out "$NODE" /tmp/opencode/e01/out/nodes
# install agent.toml (control_plane_addr, control_plane_ca_cert_path,
# tls_cert_path/tls_key_path = bootstrap pair, [agent.grpc] advertise_addr/port)
# insert the one-time token hash into bootstrap_tokens, install it as /etc/chv/bootstrap.token
systemctl enable --now chv-agent
```

Captured after all five enrolled (`2026-12-10T13:39:07Z`):

```
node_id  agent_transport  endpoint             agent_endpoint_generation  certificate_serial  server_certificate_serial
chv-c    tcp              192.168.122.13:9443  2                          ac770735            f6410904
chv-d    tcp              192.168.122.14:9443  1                          11d89d67            c4f2d1bf
chv-e    tcp              192.168.122.15:9443  1                          34d48af1            b02fbb35
chv-f    tcp              192.168.122.16:9443  1                          0a0597b6            e3297ac2
chv-g    tcp              192.168.122.17:9443  1                          87375bad            df6af607
```

`chvctl node list` (BFF `POST /v1/nodes`) reported all five
`TenantReady`, `Healthy`, `schedulable=true`, with CPU/memory consumed from the
reported inventory (`1 vCPU`, `960.5 MiB`). `chv-c` shows generation `2`
because its first enrollment attempt predated the lab's `runtime_dir` fix and
was re-enrolled once; the four later nodes start at `1`.

**3-node lane:** the `chv-c`/`chv-d`/`chv-e` rows are the 3-node lane; the
remaining rows extend the identical scenario to five nodes.

**Implemented behaviour (this branch).** Enrollment binds the inventory's
asserted `node_id` to the mTLS peer before it consumes the one-time token: a
bootstrap credential for another node id is `PermissionDenied`, writes nothing,
and leaves the token usable. Both ingest paths reject an explicit `unix`
advertisement under `deployment.topology = multi-host` before writing the node
or inventory row, and every endpoint-validation failure uses the
`NODE_ENDPOINT_INVALID: ` prefix.

Enrollment now publishes the issued client/server/CA set as a complete
validated generation through the same staging → validate → rename → pointer
commit path as rotation, with `enrollment.json` (node id, issued client/server
serials, enrollment id, timestamp) inside the generation. A fresh enrollment
supersedes any older generation atomically; the old generation only survives as
`identity/previous`. A durable `identity/.enrollment-in-progress` marker is
written before publishing. For enrollment, the marker plus a complete generation
whose `enrollment.json` matches it is the commit evidence: a crash between the
pointer commit and the cache save finalizes the committed generation at startup.
A crash between the generation rename and the pointer replace leaves a complete
pointerless generation; startup adopts it only when its enrollment id **and**
node id match the marker, repoints `identity/current` at it before saving the
cache and clearing the marker, and retries on failure. A generation with a
mismatched or missing enrollment id/node id is never adopted. Pointerless
selection is enrollment-only: ordinary startup (enrollment recovery, rotation,
and listener assembly) considers only `current`, `previous`, and the legacy
cache/flat layout, so a generation that finalization refused can never be
admitted by a later ordinary restart.
A markerless pre-existing generation never finalizes: deleting only the cache
still forces re-enrollment. The residual window is between receiving the issued
response and writing the marker; nothing local records that enrollment was in
flight, so recovery is a fresh bootstrap token.

These are contract tests, not lab re-runs:

- `cargo test -p chv-controlplane-service enroll_node_binds_asserted_node_id`
- `cargo test -p chv-controlplane-service multi_host_inventory_rejects_a_unix_advertisement_before_writes`
  and `single_host_inventory_still_accepts_a_unix_advertisement`
- `cargo test -p chv-controlplane-service reported_endpoint_tests`
- `cargo test -p chv-agent re_enrollment_publishes_a_generation_that_outranks_the_old_identity`
  (old generation + cache → cache cleared + fresh issued identity → two restarts
  resolve the new client/server serials) and
  `cache_only_delete_without_a_marker_does_not_finalize_an_old_generation`.
- `cargo test -p chv-agent crash_after_the_response_before_the_marker_leaves_a_normal_enrollment`,
  `crash_after_marker_before_generation_commit_does_not_finalize`,
  `crash_after_generation_rename_before_pointer_is_finalized_and_repoints_current`
  (complete orphaned generation adopted, `identity/current` repointed, cache
  complete, marker cleared, second restart stays on it),
  `cache_save_failure_is_reported_and_finalized_at_startup`, and
  `cache_saved_before_marker_clear_finalizes_idempotently` — the enrollment
  crash windows. `enrollment_finalize_refuses_a_pointerless_generation_with_a_different_node_id`
  and `enrollment_finalize_refuses_a_pointerless_generation_without_enrollment_metadata`
  prove an orphaned generation is never adopted without a matching enrollment
  and node id, and that the complete startup sequence leaves a refused
  generation supplying neither enrollment-client paths nor listener identity
  (cache paths stay empty and `resolve_identity` returns `None`).
- `cargo test -p chv-agent recovery_refuses_a_current_generation_for_a_different_node_id`
  proves ordinary recovery also refuses a pointer-committed certificate whose
  subject CN does not name the configured/cached node id.

## 2. Certificate rotation

Both node identities rotate in one `RotateNodeCertificate` call. To exercise it
without waiting 12 h, the node's `last_certificate_rotation_unix_ms` was aged
and the agent restarted (the restart only forced the rotation tick; the rotation
itself does not require one):

```bash
# on the node
python3 - <<'PY'
import json
p = "/var/lib/chv/agent/cache.json"
d = json.load(open(p))
d["last_certificate_rotation_unix_ms"] = 1
json.dump(d, open(p, "w"))
PY
systemctl restart chv-agent
```

Captured for `chv-g` (`2026-12-10T13:56:14Z` → `13:56:41Z`):

```
before  CP: certificate_serial=a8e2cb83 server_certificate_serial=f334dd87
        node: client_serial=6138653263623833 server_serial=6633333464643837
              mtime=2026-12-10 13:39:43 +0000
after   CP: certificate_serial=ec6aa02b server_certificate_serial=e0ab57de
        node: client_serial=6563366161303262 server_serial=6530616235376465
              mtime=2026-12-10 13:56:15 +0000
```

The node serial hex is the ASCII of the CP's serial (`65 63 36 ...` =
`ec6aa02b`), so the two views name the same certificate. This lab capture
predates the in-process reload below; the rotation wrote new material and the
following agent start served it.

**Implemented behaviour (this branch).** The agent binds the TCP socket once and
keeps it for the process lifetime. A rotation is now an atomic generation
commit, not five sequential overwrites: the agent writes the complete candidate
set into a private staging directory, fsyncs every file and the directory,
validates the client rustls config and the node-server pair through the same
`TcpListenerConfig` parser the listener uses, renames staging to a new
generation under `{runtime_dir}/identity/`, fsyncs the parent, records the
previous generation as last-known-good, and only then atomically replaces
`identity/current`. For a rotation — and for switching the identity the running
listener serves — that pointer replace is the single commit point. A failure
at any of the five writes (or validation, rename, or pointer write) leaves the
live generation and the cached paths byte-identical; a partial generation is
never selected. The cache is rewritten only after the pointer commit. The
committed pointer is authoritative: if the cache save fails, the agent keeps
serving the new generation and the next startup repairs the cache from
`identity/current` (with a warning), rather than rolling the pointer back and
making the running listener disagree with the durable identity. On startup the
agent resolves `current` → `previous` → newest valid generation → a valid legacy
flat cache identity, rewrites the cache when the resolved paths differ (including
a `generation: None` fallback), and never infers enrollment from those files. A
crash after the pointer commit but before the cache save therefore recovers the
new generation, and a damaged current generation falls back to the last known
good. Older generations are pruned only after the cache is durable; pruning
keeps `current` and `previous` and fsyncs the identity directory after removals.

A rotation whose response was lost after the control plane committed leaves the
agent serving the previous certificate while the store records the new serial.
The control plane accepts proof from the **immediately previous** issued serial
(`nodes.previous_certificate_serial`, one predecessor only) while the
compare-and-swap still runs against the current serial. That recovery authority
is single-use and time-bounded: a predecessor proof is accepted only while
`previous_certificate_proof_expires_at` is in the future (24 h — two 12 h
rotation intervals — recorded by the rotation that displaced it), and a
successful predecessor rotation **consumes** the predecessor and promotes the
displaced current credential to be the next predecessor. A superseded serial
therefore cannot be replayed, cannot keep minting fresh identities, and cannot
lock the live current credential out of rotation; once the window closes only
the current serial can rotate. Re-enrollment clears the predecessor and its
window, and a revoked presented serial is refused.
Only after the commit does the live TCP serve loop clone the bound socket and
present the new node-server serial; a malformed replacement is logged and the
previous identity keeps serving (the committed generation then applies on the
next restart). The same successful compare-and-swap also advances
`agent_endpoint_generation`, so the control plane's pooled client cannot reuse
the pre-rotation channel (ADR-029 §4/I7).

Automatic rotation applies only to the managed enrolled identity. An explicit
`[agent.grpc].cert_path`/`key_path` pair is refused at startup: the control
plane could neither rotate nor revoke a certificate it never issued, and the
listener would bypass the default dual revocation. The lab capture above
predates the generation layout (it read the old flat cache paths); it is not a
re-capture.

Regression tests:

- `cargo test -p chv-agent rotation_write_failure_at_every_file_leaves_files_cache_and_restart_identity_untouched`
  (fault injected at each staged write; files, cache, and a simulated restart's
  listener identity unchanged),
  `crash_after_pointer_commit_before_cache_save_recovers_the_new_generation`,
  `cache_save_failure_after_pointer_commit_keeps_the_new_generation` (the new
  generation stays authoritative and startup agrees),
  `publish_failure_before_commit_keeps_the_old_identity_and_the_next_rotation_succeeds`,
  `damaged_current_generation_falls_back_to_the_previous_one`,
  `rotation_publishes_a_complete_generation_and_never_overwrites_live_files`,
  `recover_identity_layout_persists_a_generation_none_fallback`,
  `prune_keeps_current_and_previous_and_removes_staging_and_discard`,
  and `explicit_listener_identity_override_is_refused_before_binding`.

- `cargo test -p chv-agent-core agent_server::tests::tcp_listener_reload_presents_the_rotated_serial_without_restart`
  (cert A → cert B on one live listener; malformed replacement rejected while A
  keeps serving).
- `cargo test -p chv-controlplane-store test_rotation_bumps_agent_endpoint_generation_for_pool_fencing`
  and `test_stale_rotation_does_not_bump_agent_endpoint_generation`;
  `test_rotation_by_the_previous_serial_consumes_it_and_promotes_the_current`,
  `test_rotation_refuses_a_previous_serial_after_the_recovery_window`,
  `test_rotation_refuses_a_previous_serial_without_a_window`,
  `test_rotation_rejects_a_previous_serial_that_is_not_the_predecessor`,
  `test_rotation_refuses_a_revoked_previous_serial`, and
  `test_re_enrollment_clears_the_previous_serial_fallback` pin the single-use,
  time-bounded predecessor; `cargo test -p chv-controlplane-service rotation_changes_the_pool_key_the_next_dispatch_resolves`
  proves the next `resolve_node_endpoint` call returns the bumped pool key, and
  `test_rotate_certificate_accepts_the_immediately_previous_serial` /
  `test_superseded_predecessor_is_single_use_and_cannot_lock_out_the_current_credential` /
  `test_rotate_certificate_rejects_a_previous_serial_after_the_recovery_window`
  pin the service-side proof rules, including the round-1 scenario.

## 3. Revocation and refused reconnect

Revocation is enforced at five points. The lab transcript below exercised the
RPC boundary; the dispatch, presented-leaf, placement, and list behaviour are
covered by the targeted tests named at the end of this section.

- **Denylist at the RPC boundary.** `node_certificate_revocations` is consulted
  for every steady-state node RPC from the serial of the *presented leaf*. A
  denied serial is refused per request (`peer certificate is revoked`), so an
  already-established TLS channel does not bypass it. Enrollment is the
  deliberate exception: it keeps the peer-identity binding but skips the
  denylist so a contained node can present a fresh one-time token. Enrollment
  therefore makes no claim that the old leaf serial is acceptable — the token
  is the authentication factor, and the presented identity is bound to the
  asserted inventory node id (see [`multi-host-pki.md`](../../runbooks/multi-host-pki.md) §5).
- **Default BFF revocation contains the whole lineage.**
  `POST /v1/nodes/revoke-certificate` without `certificate_serial` denylists
  every serial the node has ever been issued in one transaction: the current
  node-client and node-server serials, the bounded predecessor pair, and every
  superseded generation recorded in `node_certificate_issued_serials`
  (migration 0078, written by enrollment and every successful rotation,
  deduplicated, append-only, never deleted by re-enrollment). An explicit
  `certificate_serial` keeps single-serial semantics, so an operator can retire
  a stale/previous leaf without taking down the current identity. One audit
  event is emitted per newly denied serial; a retry emits none.
  `nodes` alone is not sufficient because it records only the active serial and
  one predecessor: a node that rotated repeatedly still holds older, unexpired
  leaves. Admission does not pin a presented leaf to the recorded serial (only
  the denylist is checked), so containment must deny the history — otherwise a
  stolen pre-predecessor leaf authenticates until expiry.
- **Dispatch refuses before dialling.** `resolve_node_endpoint` reads the live
  row's current client/server serials against the denylist and returns
  `NODE_IDENTITY_REVOKED:` (re-enrollment with a fresh bootstrap token is
  required) instead of dialling a contained node. Every production CP→agent
  path resolves through this function.
- **Placement and inventory.** A node whose current serial is denylisted is
  excluded from placement candidates entirely, and the node list/detail
  response carries `identity_revoked: true` with `schedulable: false`. The BFF
  no longer caches list response bodies (only `get_node` was already uncached):
  every list read rebuilds the health/placement/revocation projection from the
  current rows, clock, and denylist, and both revocation return paths
  invalidate `nodes:`/`overview`. The next read therefore observes a committed
  revocation and a crossed D-CL3 boundary immediately, with no
  refresh-interval-sized cached `Healthy`/`schedulable: true` window.
- **Presented leaf at connect and on every pooled reuse.** A TCP dispatch now
  builds its own rustls client connector (`node_client::connect_tcp`) instead
  of tonic's `ClientTlsConfig`. After the handshake it parses the leaf the
  agent actually presented (same serial canonicalization as the RPC
  interceptor) and refuses a denylisted serial with `NODE_IDENTITY_REVOKED:`;
  an unreadable denylist also fails closed. The captured serial is stored with
  the pooled channel and re-checked on **every** cache hit, so a channel opened
  before a revocation is evicted and cannot be reused. A TCP pool without a
  revocation repository refuses to connect at all.
- **No strict serial-equality pinning (decision).** The control plane checks
  the presented leaf against the denylist but does not require it to equal the
  node's recorded `server_certificate_serial`. A superseded-but-never-revoked
  leaf therefore remains usable until it expires. Containment
  (`revoke_node_identities`, the BFF default) revokes **every serial ever
  issued to the node**, which is what makes the denylist check sufficient in
  the refusal path; strict pinning is deliberately not claimed here. The
  history is retained indefinitely (in every case longer than the ~90-day
  certificate lifetime); 0078 backfills only the current and predecessor
  serials an upgraded install still records, so serials displaced by two or
  more rotations before the upgrade remain a named residual exposure until
  they expire.

Lab transcript from the earlier commit (it revoked the client serial
explicitly; the current default would also denylist the server serial):

`chvctl node revoke-certificate chv-f --reason "E01 lane revocation evidence"`
denylisted `0a0597b6` (`node_certificate_revocations`, revoked_by `admin`). The
agent was restarted against its still-valid TLS session:

```
chv_agent_core::control_plane: ... error=control plane unavailable:
  code: 'The request does not have valid authentication credentials',
  message: "peer certificate is revoked"
chv_controlplane_service::peer_identity: rejecting request: peer certificate
  serial is revoked peer_node_id=chv-f certificate_serial=0a0597b6
audit: interceptor denial audit row recorded ... status=401 reason="revoked"
```

Every steady-state RPC was refused for the life of the test. Re-enrolling with a
fresh bootstrap token produced a new serial (`57a7ba41`) and the node returned
to `TenantReady`; the old denylist row remains. This path is exactly the
`Skip` exemption described above: the enrollment call is admitted on its token,
not on the revoked leaf.

Contract tests for the code in this branch (not lab re-runs):

- `cargo test -p chv-controlplane-store test_revoke_node_identities_revokes_both_and_is_idempotent`
  — one call denylists both current serials and a retry reports `already_revoked`;
  `test_default_revocation_denies_every_historical_generation_once` proves two
  rotations' superseded serials are denied (current, predecessor, then history
  order), deduplicated, that the history is not mutated, and that a retry is
  idempotent;
  `test_enrollment_and_rotations_record_every_issued_serial` and
  `test_re_enrollment_preserves_the_previous_identity_history` pin append-only
  enrollment/rotation history across a new lineage;
  `test_migration_backfills_current_and_previous_serials_for_containment` builds
  the pre-0078 schema, inserts a node with active and predecessor serials,
  applies the full migrator (including 0078), re-runs it to prove the second
  pass is a no-op, and proves the four serials are backfilled once and are then
  deniable.
- `cargo test -p chv-controlplane-store revoked_identity_is_not_a_placement_target`
  — a revoked current client or server serial removes the node from candidates.
- `cargo test -p chv-controlplane-service revoked_current_identity_is_refused_before_dialling`
  covers the `NODE_IDENTITY_REVOKED` dispatch refusal for either current serial.
- `cargo test -p chv-controlplane-service node_client::tests::tcp_dispatch_refuses_a_server_san_match_with_the_wrong_cn`
  is qualification gate 3: a node-CA-signed `serverAuth` leaf with the dialled
  node's DNS SAN and a different subject CN is refused as
  `NODE_IDENTITY_MISMATCH` (not SAN and not the denylist);
  `tcp_dispatch_refuses_a_server_certificate_without_a_cn` covers the absent-CN
  fail-closed case and `tcp_dispatch_pins_the_node_identity_and_presents_the_client_cert`
  is the accepted path.
- `cargo test -p chv-controlplane-service node_client_pool::tests::a_denylisted_node_server_leaf_is_refused_at_connect`
  and `a_pooled_channel_is_evicted_and_refused_after_its_serial_is_denylisted`
  — the presented leaf is checked at connect and the pooled channel is evicted
  and refused after a later revocation; `a_live_node_server_leaf_connects_and_pools`
  covers the accepted path and reuse; `an_unreadable_denylist_fails_the_connect_closed`
  and `tcp_endpoint_without_a_revocation_repository_is_refused` cover the
  fail-closed configuration cases.
- `cargo test -p chv-controlplane-service dispatch_tls::tests` — control-plane
  startup parses the node CA, builds the client config (key/cert match), and
  requires the exact subject CN `chv-controlplane-client` with EKU `clientAuth`;
  mismatched key, wrong CN, a matching DNS SAN with a different CN, missing EKU,
  non-CA and unreadable-path cases are refused.
- `cargo test -p chv-agent agent_refuses_the_node_ca_as_client_ca_even_reencoded`
  and `agent_refuses_an_unparseable_client_ca_as_fatal`
  (`agent_accepts_a_distinct_client_ca` is the accepted case) — the agent
  refuses the enrolled node CA as `[agent.grpc].client_ca_path`, comparing DER
  so a re-encoded PEM is still caught.
- `cargo test -p chv-controlplane-service peer_identity::tests::superseded_client_leaf_is_accepted_before_default_revocation_and_denied_after`
  and `node_client::tests::superseded_server_leaf_is_accepted_before_default_revocation_and_denied_after`
  — after two rotations, a client/server serial that is neither current nor
  predecessor is accepted by the steady-state interceptor / presented-leaf
  check before containment and refused after the default revocation. These are
  the HIGH identity-containment proof; they use the real store history, not a
  synthetic denylist.
- The BFF router is exercised from the control-plane crate:
  `cargo test -p chv-controlplane-service revoke_certificate_default_denylists_all_identities_and_audits_each_new_serial`
  (history containment, one audit event per newly denied serial, idempotent
  retry), `revoke_certificate_default_includes_superseded_generations`
  (two rotations, six serials in current/predecessor/history order),
  `revoke_certificate_explicit_serial_keeps_the_other_identity_live`
  (single-serial semantics), and
  `node_list_flags_a_revoked_identity_as_unschedulable`
  (`identity_revoked` and forced `schedulable: false`).
  `node_list_reflects_a_revocation_immediately_and_invalidates_cached_views`
  warms the list/overview cache, revokes, and proves the next list read flips
  `identity_revoked` to `true`, `schedulable`/`placement.schedulable` to
  `false`, invalidates both cache prefixes, and stays idempotent on retry.
  `node_list_reruns_the_health_projection_after_a_d_cl3_boundary` ages the
  heartbeat past 15 s and 30 s and proves the next reads render
  `suspect`/`unreachable`, never a cached `healthy`.

## 4. Endpoint-generation eviction

`chv-g` was moved from port `9443` to `9444` (`[agent.grpc] bind`/`port`),
restarted, and the CP converged on the next 30 s inventory report:

```
before  192.168.122.17|9443|1
after   192.168.122.17|9444|2      (exactly +1)
node    LISTEN 0 128 0.0.0.0:9444
        listener configured ... port=9444
```

The generation is the pool key (`(node_id, endpoint_generation)`); the changed
advertisement evicts the old channel. Installing a newer generation for a node
now removes every other generation for that node, so exactly one channel (and
the same node-keyed breaker) remains; a late stale connect removes itself
instead of displacing the newer entry. The generation did **not** bump on a
plain reboot with an unchanged advertisement (`chv-e` stayed at `1`), which is
the intended fence: only re-enrollment, an address/port change, or an applied
certificate rotation moves it. The rotation bump is covered by
`test_rotation_bumps_agent_endpoint_generation_for_pool_fencing` (exactly +1)
and `test_stale_rotation_does_not_bump_agent_endpoint_generation` in
`chv-controlplane-store`. Unit coverage for pool eviction lives in E01.4:
`cargo test -p chv-controlplane-service node_client_pool::tests::installing_a_newer_generation_leaves_exactly_one_entry_for_the_node`
and `stale_generation_is_discarded_in_favour_of_the_newer_one`.

## 5. Control-plane restart mid-session

The CP was killed and restarted while all five agents stayed up:

```
13:42:17  CP list: all five TenantReady/Healthy
13:42:21  chv-controlplane starting (version 0.4.0, commit f891a79f)
13:42:35  starting gRPC server with TLS addr=192.168.122.1:8443
13:42:35  chv-c: connected to control plane; connectivity restored
13:43:22  all five TenantReady/Healthy, last_seen within 3 s
```

Endpoint generations survived the restart unchanged. No agent re-enrolled and
no duplicates appeared.

## 6. One-node partition (5-node lane)

`chv-e` was cut off from `192.168.122.1:8443` at the node (`iptables` OUTPUT
drop for that TCP port only; the agent was not restarted). Operator-visible
state came from `POST /v1/nodes` (`health`, `placement.derived_health`,
`schedulable`, `placement.evidence_age_seconds`):

```
13:54:46  t+5s   agent_health=Healthy derived=healthy     schedulable=True  evidence_age=6s  cluster[healthy=5]
13:54:56  t+15s  agent_health=Healthy derived=suspect     schedulable=False evidence_age=16s cluster[healthy=4 suspect=1]
13:55:11  t+30s  agent_health=Healthy derived=unreachable schedulable=False evidence_age=31s cluster[healthy=4 unreachable=1]
13:55:31  partition lifted
13:55:42  r+10s  agent_health=Healthy derived=healthy     schedulable=True  evidence_age=3s  cluster[healthy=5]
```

This is the D-CL3 timeline with strict `>` boundaries: suspect between 15 s and
30 s, unreachable after 30 s. The other four nodes never flipped, and `chv-e`
recovered without re-enrollment, so there was no cross-node identity confusion.
The `POST /v1/nodes` list is rebuilt on every request from the receipt clock, so
a later read cannot serve a response body cached before the boundary; the
15 s/30 s transitions are visible on the first read after they are crossed.

**Contract gap fixed on this branch:** the top-level `health` field previously
projected the agent's last *declared* `health_status`, so an unreachable node
kept rendering `Healthy`. It now returns `contract_health(derive_node_health(…))`
— `healthy|degraded|unreachable|unknown` — while `placement.derived_health`
keeps the metric vocabulary (`healthy|suspect|unreachable|unknown`). The WebUI
nodes list therefore stops counting a partitioned node as healthy. Regression
tests: `cargo test -p chv-webui-bff --test vm_placement`
(`node_list_health_is_derived_not_the_last_agent_declaration`,
`fresh_agent_warning_renders_degraded`).

## 7. Node reboot

`chv-e` was hard-rebooted twice. The first boot exposed a packaging defect:
`/run/chv` is recreated root-owned, the unprivileged agent could not create
`/run/chv/stord`, `/run/chv/nwd`, or `/run/netns`, both sidecars failed with
`EACCES`, and the node stayed `Failed`. Fixed on this branch in
`packaging/systemd/chv-agent.service` (and the mirrored copy in
`docs/examples/systemd/`) with a root `ExecStartPre=+/usr/bin/install -d`
that recreates the sidecar directories. After reinstalling the unit, a second
hard reboot produced:

```
up 0 minutes
active
drwxrwxr-x chv chv /run/chv/nwd
drwxrwxr-x chv chv /run/chv/stord
drwxrwxr-x chv chv /run/netns
chv-e  Healthy  TenantReady  last_seen 2026-12-10T13:51:11Z
```

That capture also showed the first fix was too broad: it created `/run/netns`
as `chv:chv 0775`, while the shipped tmpfiles entry pins the anchor at
`root:chv 0770` and the `install.sh` qual leg asserts
`CHECK /run/netns 770 root:chv` **after** the units are up. A root-owned
mount-namespace anchor must not become service-user-owned on every boot.
Corrected on this branch by splitting the directive: `/run/chv/stord` and
`/run/chv/nwd` stay `chv:chv 0775`, and `/run/netns` keeps its own
`-m 0770 -o root -g chv` line. The invariant is now guarded offline in
`tests/scripts/qual-harness-invariants.sh` (runs in CI) and on a real host by
the qual leg's `/run/netns 770 root:chv` assertion. Not re-captured on the lab:
the node contract (`Healthy`, `TenantReady`) is unchanged by the ownership fix.

## Final-head re-capture — `06746ece`

The historical capture above used `f891a79f`. This section re-ran the affected
lane steps against the clean pushed tree at `06746ece`, the ancestor the
reviewed head `99682390` builds on. The only later change is the evidence file
itself, so this is evidence for the `06746ece` code, not literally for the
reviewed head's file content. It is the same **nested-KVM** five-node lab, so it
remains not `MULTI-HOST-VERIFIED` and makes no bare-metal or 3/5-node
qualification claim.

| Field | Value |
|---|---|
| Source | `fix/e01-enrollment-generation` at `06746ece`, clean worktree, unpushed re-capture |
| Binaries | debug `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd` built with `CARGO_PROFILE_DEV_DEBUG=0`; all report `0.4.0 (commit 06746ece, build 2026-12-10, channel stable)` |
| Control plane | restarted from the `06746ece` tree; `192.168.122.1:8443` mTLS, BFF `127.0.0.1:8088` |
| Nodes | the same `chv-c`…`chv-g` guests, `.13`…`.17` |
| Capture window | `2026-12-10T19:47Z`–`20:14Z` |
| Scope | no workspace test suite was run in this pass; the contract tests named above remain the code-level proof |

| Re-captured step | Result |
|---|---|
| CP restart on `06746ece`; dispatch client identity validated; migrations 75–78 | **Pass** |
| Five agents upgraded in place, no re-enrollment | **Pass** |
| `CreateVm` + second RPC on one pooled channel | **Pass** (dispatch/pooling only; placeholder image) |
| In-process rotation with a stable PID, `current`/`previous` generations | **Pass** |
| Explicit `[agent.grpc]` `cert_path`/`key_path` refused | **Pass** |
| Default revocation, immediate BFF freshness, full issued-serial denylist, refused re-dial | **Pass**, with the pre-0078 history residual below |
| `chv-f` re-enrollment with new client/server serials | **Pass** (fresh material; supersede path still contract-test evidence) |
| CP `SIGKILL` and restart with five agents up | **Pass** |

### R1. CP startup, identity validation, migrations

The CP started from `/root/chv-e01-fix` and logged the exact dispatch client
subject requirement:

```
validated the [agent_transport.tls] dispatch client identity
  common_name=Some("chv-controlplane-client")
  dns_sans=["chv-controlplane-client"]
```

`_sqlx_migrations` shows 75 (`node transport endpoints`), 76 (`node server
certificate`), 77 (`node previous certificate serials`), and 78 (`node
certificate issued serials`) applied. The 0078 backfill recorded exactly the
active client/server pair per node. The predecessor columns were empty on this
lab, so no older generation could be backfilled — the same residual boundary
the contract tests pin.

### R2. In-place agent upgrade without re-enrollment

All five agents were stopped, replaced with the `06746ece` binaries, and
started again. Every node returned `TenantReady`/`Healthy`/`schedulable=true`
with its serials and `agent_endpoint_generation` unchanged:

```
chv-c  gen 4  ede8b45b/d775e675      chv-d  gen 1  0cf5d353/d40e30b5
chv-e  gen 1  1885856f/a4489884      chv-f  gen 3  4ee6bdd6/f311ae8d
chv-g  gen 1  7e2057c6/ff705f2c
```

The five presented node-server leaves decoded to `d775e675`, `d40e30b5`,
`a4489884`, `f311ae8d`, `ff705f2c`, matching the CP rows. The pre-upgrade
legacy flat layout was retained (`cache.json` still held the flat paths and
`identity/` was absent), which is the intended compatibility path; no agent
enrolled again.

### R3. Dispatch and pooled-channel reuse

A `CreateVm` for `e01-h-c` on `chv-e` succeeded, then a `DeleteVm` of the same
VM succeeded over the **same** TCP 5-tuple:

```
after CreateVm and after DeleteVm:
ESTAB 192.168.122.1:60354 -> 192.168.122.15:9443
      users:(("chv-controlplan",pid=471707,fd=47))
```

Both operations reached `Succeeded` in 2–3 s. The image was an 8 MiB
placeholder created only to pass the CP-side `image_ref` existence gate; it was
not installed on the node and the VM was deleted immediately, so this proves
dispatch and channel reuse, not guest boot from a real image.

### R4. In-process rotation at a stable PID

`chv-g`'s rotation clock was aged and the agent restarted once to force the
rotation tick (editing `cache.json` under a running agent is overwritten). The
identity swap itself then happened in-process, with the PID unchanged:

```
20:05:04  served=ff705f2c  CP=7e2057c6/ff705f2c  gen=1  pid=6946
20:05:10  served=76304950  CP=22b1dbc8/76304950  gen=2  pid=6946
```

A second forced tick (again one restart, then an in-process swap) advanced the
generation again and recorded the predecessor:

```
20:08:31  served=76304950  CP=22b1dbc8/76304950  gen=2  pid=9339
20:08:37  served=ea28a135  CP=346ac1d7/ea28a135  gen=3  pid=9339
          current=g1796933314158-cd374580cb13
          previous=g1796933107129-43105d2c2234
```

`current` decoded to `346ac1d7`/`ea28a135` and `previous` to
`22b1dbc8`/`76304950`. The agent logged `published a complete rotated identity
generation`, `listener reloaded its node-server identity`, and `drained the
previous node-server identity`. The PID was constant across each swap, which is
the stable-process claim; only the served identity and the CP generation moved.

### R5. Explicit listener identity override refused

On `chv-d`, adding `cert_path`/`key_path` under `[agent.grpc]` and restarting
made the unit exit immediately:

```
Error: ExplicitListenerIdentityOverride
Main process exited, code=exited, status=1/FAILURE
```

This is the startup refusal that prevents an operator-supplied pair from
bypassing managed rotation and default dual revocation. Restoring the file via
`mv` changed its ownership/mode (`PermissionDenied` on the next start), so the
lab corrected it to `root:chv 0640` before the final restart. That second
failure was a lab procedure error, not a product path.

### R6. Revocation, BFF freshness, full denylist, refused re-dial

`POST /v1/nodes/revoke-certificate` for `chv-f` without a serial revoked the
whole recorded lineage in one call:

```
newly_revoked_serials = ["4ee6bdd6","f311ae8d"]
```

The very next `POST /v1/nodes` read, in the same second, reported:

```
chv-f state=TenantReady health=healthy schedulable=False
      identity_revoked=True placement.schedulable=False
```

so there was no cached `Healthy`/`schedulable: true` window. The union of
`node_certificate_issued_serials` and `node_certificate_revocations` had
`issued_not_denied = 0`: every issued serial on record was denied, including
the legacy `02ea3005`/`9bebaff8`/`6cda1e36`/`ace9c0e2` rows that predate 0078.
That pre-0078 history is present here only because it was written during the
earlier lane; a fresh upgrade still backfills only the current/predecessor
pair, so serials displaced by two or more rotations before the upgrade remain
the named residual exposure.

The pooled channel to `chv-f` stayed open after the revoke and was not reused:
a `DeleteVm` targeted at the revoked node failed **before dialling** with
`NODE_IDENTITY_REVOKED`, and the 5-tuple was unchanged before and after. The
agent's own reconnects were rejected at the peer-identity interceptor:

```
rejecting request: peer certificate serial is revoked
  peer_node_id=chv-f certificate_serial=4ee6bdd6
```

### R7. `chv-f` re-enrollment

After wiping the old flat material and installing a fresh one-time token,
`chv-f` enrolled without operator-supplied certificates:

```
before  4ee6bdd6/f311ae8d  gen 3
after   0fc13664/06a74774  gen 4
```

The agent published a new generation (`identity/current` →
`g1796933587101-d069d1ceeb2a`), served `06a74774` at the TLS listener, and
retained it across an immediate agent restart. The old serials `4ee6bdd6` and
`f311ae8d` remain denied; the new pair is not. The BFF returned
`identity_revoked=false`, `schedulable=true`, `TenantReady`.

Because the old material was removed first, this lane proves fresh
re-enrollment after containment, not the atomic *supersede* of an existing
generation. That supersede/`identity/previous` path remains covered by the
contract tests above.

### R8. CP `SIGKILL` with agents up

The CP was killed with `SIGKILL` (old PID `471707`) and restarted from the
`06746ece` tree as PID `539780`. It served HTTP again after 11 s; all five
agents reconnected between 20:13:51Z and 20:13:54Z:

```
chv-c: connected to control plane; connectivity restored
...
all five TenantReady/healthy/schedulable=true
```

`chv-f` alone was briefly `degraded`/`schedulable=false` at 20:13:52Z and was
healthy again at 20:13:56Z; this was its reconnect window, not a re-enrollment.
Endpoint generations and serials were unchanged, node rows were still
`5 / 5` distinct ids, and no agent re-enrolled.

### Lab incidents (not product findings)

- The first `CreateVm` attempt failed because the CP-side `image_ref` path did
  not exist and `chv-d` had no free vCPU (an orphan lab VM held its only
  vCPU). It was retried on `chv-e` with the placeholder above.
- During the first CP start, SQLite returned code 522 `disk I/O error` after
  the lab DB backup flow left the CP holding deleted `-wal`/`-shm` file
  descriptors. The CP was restarted; `integrity_check` returned `ok`, the WAL
  then grew normally, and a read-write CLI query did not reproduce the
  deletion. This was an operator-side sidecar artifact, not linked to the
  `06746ece` code path.

## Review-fix round (this branch)

The final-head capture above predates the review-fix round. The fixes in this
round are proven by unit and contract tests only; the nested-KVM lab was **not**
re-run, so the capture remains evidence for `06746ece`, not for these changes.
Multi-host deployment remains unqualified: nothing here is a
`MULTI-HOST-VERIFIED` claim.

| Fix | Behaviour | Tests |
|---|---|---|
| **B1** — CP node-server CN | After the mTLS handshake the control plane parses the presented node-server leaf with the canonical peer-identity helpers and requires its subject `CN` to equal the expected node id byte-exactly (ADR-029 I3). A correct DNS SAN with a wrong or absent CN is refused as `NODE_IDENTITY_MISMATCH`, distinct from the `NODE_IDENTITY_REVOKED` denylist refusal | `tcp_dispatch_refuses_a_server_san_match_with_the_wrong_cn` (gate 3), `tcp_dispatch_refuses_a_server_certificate_without_a_cn`, plus the accepted dial |
| **B3** — predecessor rotation authority | A predecessor proof is single-use and accepted only inside a 24 h window recorded when the displacing rotation committed. Using it consumes the predecessor and promotes the displaced current credential, so it cannot be replayed and cannot lock the live credential out; after the window only the current serial rotates. Migration `0079` adds the expiry column; existing predecessors fail closed | store consume/promote, replay, expired/missing window and re-enrollment tests; service lost-response, full B3 scenario and closed-window tests |
| Identity recovery scope | Ordinary startup considers only `current`/`previous` (plus the legacy cache/flat layout); pointerless adoption stays exclusive to marker-gated enrollment finalization | `chv-agent` identity tests, including the refused-generation startup sequence |
| Recovered-certificate binding | A recovered client (and, for mTLS, server) certificate must name the configured/cached node id via subject `CN`; a certificate for another node is refused | `recovery_refuses_a_current_generation_for_a_different_node_id` |
| Removal revocation | `RemoveNode`/`tombstone_node` revokes current and predecessor client/server serials plus every serial in `node_certificate_issued_serials` in the tombstone transaction | `tombstone_node_revokes_current_previous_and_issued_history_serials` |
| Removal remediation | Whole-lineage `revoke_node_identities` now accepts an already-tombstoned node (unknown ids stay `NotFound`) | `test_revoke_node_identities_not_found_for_missing_node_and_remediates_a_tombstone` |
| Removed-node reports | Volume and network state reports call `ensure_reporting_node`, so a removed node's late reports are refused like VM/node reports | `removed_node_rejects_its_old_identity_and_volume_network_reports` |
| CA-bundle separation | Both CA-separation checks parse **every** certificate in both bundles, so ordering cannot hide the node CA; errors name the offending path | bundle-position regressions for `control_plane_ca_cert_path` and `client_ca_path` |
| Exact client CN | The agent listener compares the presented subject `CN` byte-exactly (no trim) | `rejects_a_padded_common_name` |

The removal regression enrolls, rotates once, removes the node, then proves the
predecessor client/server serials and the live snapshot deny the old client
certificate and that volume/network reports return the typed `NotFound`.

### Descoped in this PR

- **Round-1 N1 (pre-existing, non-blocking):** the epic's distinct
  `ENROLLMENT_TOKEN_INVALID` / `ENROLLMENT_TOKEN_REUSED` outcomes are not
  implemented. The service collapses invalid, expired, and already-used tokens
  into a single `Unauthorized("invalid bootstrap token")`, which maps to gRPC
  `UNAUTHENTICATED`; the store records no consuming identity, so the "consumed
  token presented by a different identity" distinction is not available. This
  predates the E01 transport diff and is explicitly descoped there rather than
  implemented here. It remains an unmet row in the epic's completeness picture,
  not a transport claim.

**Addendum (2026-12-12):** the descoped token outcomes are now implemented.
Migration `0090_bootstrap_token_consumer.sql` adds a nullable
`bootstrap_tokens.consumed_by_node_id`, recorded in the same atomic
one-time-consume `UPDATE`. Enrollment returns
`ENROLLMENT_TOKEN_INVALID` for an unknown or expired token (and for the
consuming identity replaying its own token) and `ENROLLMENT_TOKEN_REUSED` for a
consumed token presented by a different identity bound to its mTLS peer; both
are `PermissionDenied` (403, previously `UNAUTHENTICATED`), and the reuse path
logs the recorded consumer. Pre-0090 rows and reusable tokens are unaffected.
This addendum is unit/integration evidence only: the five-node lane above was
captured before the change, and no lab or qualification lane has exercised the
refusal paths. A later lane enrolling through the valid path does not exercise
them.

## 8. Role-installer `--wipe` re-enrollment on the nested lab (2026-12-12)

This lane exercises the E01/W1 role installer shipped in the release tarball
on the existing three-node lab (CP on node2, agents on node1/node3). It is
nested-KVM lab evidence for the installer and enrollment path only: it is not
a package-installed lane, not a fresh-host lane, and not qualification.

**Defect found and fixed.** The first run of the documented
`install.sh --role=node ... --wipe` on hosts that were already enrolled failed.
`--wipe` removed the Core authority state but left
`/var/lib/chv/agent/identity` (the managed generation) and `agent/vms`. The new
agent recovered the retired generation and its old `chv-node-ca`, enrollment
failed closed with `DecryptError`, and the leftover VM directory produced
`ArchiveMismatch`. Recovery required manually moving both aside. PR
[#931](https://github.com/o3kio/chv/pull/931) removes `agent/identity` with the
identity-bound authority state and `agent/vms` plus legacy `agent/*.img` with
the workload state that `--wipe` already destroys.

**Re-run after the fix.** Artifact built from `d59828e4` (tarball SHA-256
`7d9c1b05…`, `install.sh` `85cbe648…`); the control plane was left at its
previous install. Fresh one-time tokens were minted and offline-inserted for
node1 and node3, then the exact documented node-role command with `--wipe` ran
on both hosts with **no manual state deletion**:

- node1 identity `g1797077684706-1ace57f96c96` →
  `g1797078406804-8f026696a05e`; its `e01-dispatch` VMM (PID 44480) was
  terminated and `agent/vms` emptied.
- node3 identity `g1797077811026-eb492eee10d7` →
  `g1797078442742-eef99ae86545`.
- Both agents logged `enrollment complete`; no `DecryptError` or
  `ArchiveMismatch`; both tokens were consumed (12:26:46Z and 12:27:22Z).
- Final `chvctl node list`: node1 and node3 `TenantReady`, healthy,
  schedulable, `0.4.0`. node2 stayed control-plane-only.

The same artifact still printed `Version: 0.3.0` because the release keeps
`chv-controlplane` under `bin/` while the renamed-directory probe looked only
at the root. The probe now reads the shipped `bin/chv-controlplane` first; on
the rebuilt artifact (`a5c4feb8`, SHA-256 `9d5c21cd…`) it returns `0.4.0`. The
full install banner was not re-run after that final commit.

Raw run log and transcripts were captured under
`/tmp/opencode/e01-role-lane/wipe-rerun.md` and are not committed. This lane
does not prove a fresh-host install, guest boot, or data-plane behaviour.

## Not run

| Item | Owner |
|---|---|
| Bare-metal 3-node / 5-node qualification | E13 |
| Partition that also breaks the CP↔BFF path; network-layer isolation with a switch/ACL | E03/E13 |
| 40–100 VM scale, soak, chaos | E13 |
| NFS shared storage and live migration | E07, E09 |
| Certificate rotation under load (in-flight RPC race) | E10 |
| Workspace/contract test suite in the final-head pass | CI (the suite named per section above was not re-run here) |
| Guest boot from a real image (the final-head dispatch used a placeholder absent on the node) | E02/E13 |
| Re-enrollment supersede over an existing managed generation (final-head wiped old material first) | E01 follow-up |

## Follow-ups

- E01.5b `connect_with_tls` fix: a configured trust anchor now always builds
  TLS; a half-configured client identity is refused instead of silently
  dialling without a certificate.
- WebUI tone mapping: `degraded` currently renders with the `failed` tone
  (`normalizeTone`); the BFF value is correct, the presentation choice is a
  separate UI polish item.

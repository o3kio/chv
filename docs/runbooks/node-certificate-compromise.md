# Node Certificate Compromise and Revocation

**Severity:** SEV-1 (suspected key compromise) or SEV-2 (planned credential retirement)
**Scope:** control-plane gRPC mTLS node certificates (`/etc/chv/certs/` on a node)
**Applies to:** single-host and multi-node deployments running the control plane
with TLS/mTLS enabled

This runbook covers:

1. [Revoking a node certificate](#1-revoke-the-certificate)
2. [Verifying the revocation took effect](#2-verify-revocation)
3. [Recovering a healthy node after rotation](#3-rotation-recovery-healthy-node)
4. [Re-enrolling a compromised or revoked node](#4-re-enroll-a-compromised-node)
5. [What revocation does and does not do](#5-what-revocation-does-and-does-not-do)
6. [Rollback and failure modes](#6-rollback-and-failure-modes)

---

## Background

CHV v1 has no CRL or OCSP responder. Node certificates are short-lived
(issued with a ~90-day lifetime; agents rotate every 12 hours) and the
control plane keeps a durable **denylist keyed by certificate serial**
(`node_certificate_revocations`) plus a durable **issued-serial history**
(`node_certificate_issued_serials`). Every steady-state production mTLS request
is checked against an in-memory snapshot of the denylist by the gRPC
peer-identity interceptor before the handler runs. The token-authenticated
`EnrollNode` recovery path is the sole exception (see *Recovery exemption*
below).

The history table records every serial issued by enrollment or a successful
rotation, for both the node-client and node-server identity. `nodes` keeps only
the active serial and one rotation predecessor, so the history is what lets
containment deny an older generation whose key was stolen before this fix.
Rows are retained indefinitely today, and in every case longer than the
certificate lifetime: the retention rule is **at least 90 days, never pruned
while a certificate could still authenticate**. There is no automatic pruning
code.

Revocation is therefore two independent guarantees:

- **Authentication:** the revoked leaf certificate is rejected with
  `UNAUTHENTICATED` on every node-facing gRPC method.
- **Rotation:** the store's compare-and-swap refuses to exchange the revoked
  serial for a new certificate, even if the stored `nodes.certificate_serial`
  still equals it. A thief cannot rotate the stolen credential into a fresh
  one.

The snapshot refreshes every **5 seconds** by default
(`CHV_REVOCATION_REFRESH_SECS`, 1–300). Revocation of *rotation* is immediate
(database-enforced); authentication changes take at most one refresh interval.
There is no operator-triggered immediate reload.

> `CHV_ALLOW_INSECURE=1` (dev-only builds with the `dev` Cargo feature)
> bypasses mTLS peer identity **and revocation entirely**. Never use it in
> production. Production builds reject the flag at startup.

**Recovery exemption.** The enrollment service uses an identity-only
interceptor: it still requires and parses the mTLS leaf certificate, but it
does not consult the denylist for `EnrollNode`. That is deliberate — a node
whose certificate is revoked must be able to re-enroll with a **high-entropy,
one-time, admin-issued bootstrap token**. The token is the authentication
factor for enrollment; the old certificate merely satisfies the TLS client-
authentication layer. Revocation is never bypassed for steady-state RPCs, and
`RotateNodeCertificate` re-checks the serial at the handler.

---

## 1. Revoke the certificate

Run on the control-plane host as an admin. `chvctl` must be logged in with an
admin token.

```bash
# Contain the node: deny every serial ever issued to it — current
# client/server, the recorded predecessor, and every superseded rotation
# generation still inside its validity window.
chvctl node revoke-certificate <NODE_ID> \
  --reason "suspected host compromise: incident INC-1234"

# Revoke a specific (e.g. previous/stale) serial explicitly.
chvctl node revoke-certificate <NODE_ID> \
  --certificate-serial <SERIAL> \
  --reason "stolen backup of agent-client.crt"
```

> **The `--certificate-serial` value is the canonical DB serial, not the
> `openssl` display.** CHV stores an 8-character lowercase hex string in
> `nodes.certificate_serial` (e.g. `0a3f7b2c`). The DER integer contains the
> **ASCII bytes** of that string, so `openssl x509 -noout -serial` renders
> `serial=3061336637623263` (HEX of `0a3f7b2c`) — a *different, longer* value
> encoding. Passing the openssl value is rejected with a 400 rather than
> creating a denylist row that matches no certificate. Read
> `nodes.certificate_serial` (or omit `--certificate-serial` to use the node's
> active serial).

Equivalent API call:

```bash
curl -sS -X POST http://127.0.0.1:8080/v1/nodes/revoke-certificate \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "node_id": "<NODE_ID>",
    "certificate_serial": "<SERIAL>",
    "reason": "suspected host compromise: incident INC-1234"
  }'
```

Omitting `certificate_serial` contains the **whole lineage**, not just the
active pair: the control plane reads `node_certificate_issued_serials` (every
serial written by enrollment or a successful rotation), adds the current and
predecessor columns, deduplicates, and denylists the set in one transaction.
An explicit `certificate_serial` keeps single-serial semantics so an operator
can retire a stale leaf without taking down the node's current identity. It
retires the node's active per-node agent credential atomically in the same
store transaction **only** when the serial equals the node's current client or
server serial; revoking a previous/stale or nonexistent serial adds only the
denylist row and leaves the healthy active credential untouched. A serial
already revoked for a different node is a conflict (rolled back), an unknown or
removed node is not found, and an idempotent retry of a current serial still
retires any lingering active credential.

The endpoint is **admin-only**, **idempotent**, and records one `Audit` event
per newly denied serial, naming the serial, reason, actor, and timestamp. A
repeat call returns `"already_revoked": true`, keeps the original
reason/time/actor, and emits no additional audit events.

Get the active serial and the recorded lineage if you need to inspect them:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT node_id, certificate_serial, previous_certificate_serial,
          server_certificate_serial, previous_server_certificate_serial
     FROM nodes WHERE node_id = '<NODE_ID>';"

sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT serial, kind, issued_at FROM node_certificate_issued_serials
    WHERE node_id = '<NODE_ID>' ORDER BY issued_at, rowid;"
```

> **Do not write to the live database.** Use the CLI/API. Manual writes require
> stopping the control plane first (see `docs/OPERATIONS.md` → *Live Database
> Access*).

---

## 2. Verify revocation

### 2.1 Confirm the rows exist

For default containment, compare the node's issuance history with the
denylist — every historical serial should have a row:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT h.serial, h.kind, r.node_id, r.reason, r.revoked_at, r.revoked_by
     FROM node_certificate_issued_serials h
     LEFT JOIN node_certificate_revocations r
       ON r.certificate_serial = h.serial
    WHERE h.node_id = '<NODE_ID>'
    ORDER BY h.issued_at, h.rowid;"
```

For an explicit-serial revocation, confirm that one row:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT certificate_serial, node_id, reason, revoked_at, revoked_by
     FROM node_certificate_revocations
    WHERE certificate_serial = '<SERIAL>';"
```

Exception: if `<SERIAL>` was the node's current client or server serial, its
per-node agent credential was retired in the same transaction — check that no
active row remains for that node:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT credential_id, node_id, audience, epoch, revoked_at, revoked_reason
     FROM node_agent_credentials WHERE node_id = '<NODE_ID>' AND revoked_at IS NULL;"
```

An empty result for a current-serial revocation confirms containment. For a
stale/previous/nonexistent serial, the node's current active credential row
must remain active (unless already revoked) because the healthy identity was
not targeted.

### 2.2 Confirm the peer is rejected

From a host that still has the revoked certificate (or a copy of it), call any
node-facing RPC:

```bash
grpcurl \
  -cacert /etc/chv/certs/ca.crt \
  -cert /etc/chv/certs/agent-client.crt \
  -key /etc/chv/certs/agent-client.key \
  <CONTROL_PLANE_HOST>:8443 \
  chv.controlplane.node.v1.EnrollmentService/RotateNodeCertificate \
  -d '{"node_id":"<NODE_ID>","meta":{"operation_id":"verify-revocation"}}'
```

Expected:

```text
ERROR:
  Code: Unauthenticated
  Message: peer certificate is revoked
```

A still-valid certificate for another node must continue to work — revocation is
per-serial, not fleet-wide.

### 2.3 Observe telemetry

- Metric `chv_revoked_peer_rejected_total` increments.
- Metric `chv_node_certificate_revocations_active` equals the number of rows.
- Metric `chv_revocation_snapshot_reload_total{result="ok"}` increments every
  refresh interval. `result="error"` means the last reload failed and the
  previous snapshot is still enforced — investigate the store immediately.
- Metric `chv_revocation_snapshot_shrink_total` must normally stay flat. A
  step down in `chv_node_certificate_revocations_active` (snapshot shrinkage)
  can mean a database restore or a manual delete resurrected revoked serials.
  **Alarm on any unexpected drop**; compare the table against incident records
  before assuming the drop is legitimate.
- Control-plane logs contain
  `rejecting request: peer certificate serial is revoked` with the node id and
  serial.
- The first rejection per 60s window per `(service, reason, peer)` now
  writes a durable `audit_log` row: `action=interceptor_denied`,
  `outcome=denied`, `status_code=401`, `path=<gRPC service>`, with the reason
  (and serial) in `metadata`. The peer key is the certificate serial when
  usable, otherwise the source IP (so the service is part of the dedupe
  key). Repeated attempts within the window are suppressed into
  `chv_grpc_denial_audit_suppressed_total`, while still incrementing
  `chv_revoked_peer_rejected_total`.

### 2.4 Confirm rotation is burned

```bash
grpcurl ... EnrollmentService/RotateNodeCertificate \
  -d '{"node_id":"<NODE_ID>","meta":{"operation_id":"verify-rotation-burn"}}'
```

Expected: `Unauthenticated: peer certificate is revoked`. (The enrollment
service's interceptor is identity-only so enrollment can recover, but its
`RotateNodeCertificate` handler re-checks the denylist and rejects before any
key material is minted.)

---

## 3. Rotation recovery (healthy node)

Use this path when a node is healthy but its credential is due for normal
rotation (the agent rotates automatically every 12 hours) or an operator wants a
fresh credential **without** suspecting compromise.

### 3.1 Normal rotation

- **Normal rotation requires no operator action.** `chv-agent` checks the
  certificate age and calls `RotateNodeCertificate` when due. The control plane
  requires proof of possession: the presented mTLS leaf serial must equal the
  node's recorded `nodes.certificate_serial` **or the immediately previous
  issued serial** (`nodes.previous_certificate_serial`) while its recovery
  window (`nodes.previous_certificate_proof_expires_at`, 24 h) is open. The
  compare-and-swap still runs against the current serial; the previous serial
  only admits the proof, so a rotation whose response was lost can be retried
  with the certificate the agent is still serving. A predecessor proof is
  single-use: the successful rotation consumes it and promotes the credential it
  displaced, so the same superseded serial cannot mint again and cannot lock the
  live credential out of rotation. Anything older, expired, or revoked is
  rejected with `PermissionDenied` and no key material is minted.
- **The per-node agent credential rotates in the same commit (#1054).** A
  successful `RotateNodeCertificate` also mints a fresh opaque credential bound
  to the node id/audience, revokes the previous active credential epoch, and
  returns the new secret once. The agent persists it as `node-credential.json`
  (`0600`) in the new identity generation and switches its live authentication
  state immediately; the old credential stops authenticating and the control
  plane evicts only that node's pooled channel. Other nodes' certificates and
  credentials are unaffected.
- **A revoked serial never recovers by rotation.** Revocation deliberately burns
  that serial. Re-enrollment is the only path back to service.

### 3.2 Recovering an interrupted rotation

If rotation was interrupted (agent restarted mid-flight, or the control plane
lost the response), the agent retries on the next cycle. Because the control
plane accepts proof from the immediately previous serial while its recovery
window is open, a lost response recovers automatically: the agent presents the
certificate it still serves, the control plane matches it to
`nodes.previous_certificate_serial`, and the CAS advances from the current
serial. The predecessor is then consumed and the displaced current credential
becomes the next predecessor, so a replay of the superseded serial does not
mint again and the legitimate current holder is not locked out. The trade-off
is deliberate: if a *second* response is lost after the predecessor was
consumed, the agent still serves the superseded certificate, which is no longer
recovery proof — re-enroll that node. One failed delivery is recoverable; a
consumed serial is never reusable authority.

The committed `identity/current` generation is authoritative. If the agent
committed a rotation but could not save its cache, it keeps serving the new
generation, logs a warning, and the next startup rewrites the cache from the
pointer. Do not "fix" this by deleting the generation or editing the cache.
`node-credential.json` must remain a regular mode-`0600` file owned by the
agent's effective UID inside that generation; a missing or invalid recorded
credential fails startup/rotation closed instead of downgrading to the legacy
token. If the live auth-state refresh after a committed rotation fails, the
agent fails closed and exits for supervisor restart rather than continuing to
accept the superseded credential.

Because the per-node credential rotates atomically with the certificate, a lost
rotation response can leave the control plane holding a newer credential epoch
than the agent's current generation. Control-plane → agent dispatch for that
node fails closed (`UNAUTHENTICATED` / credential-mismatch) until the agent's
rotation retry succeeds and commits the delivered response; certificate
rotation itself remains recoverable through the predecessor proof above. The
retry issues another fresh credential epoch, so do not copy credential files
between generations or nodes to work around the gap.

If the agent still fails with `presented certificate serial does not match`:

1. Compare `nodes.certificate_serial` (and
   `nodes.previous_certificate_serial`) with the **canonical textual serial** of
   the certificate the agent actually serves after a restart — not the
   `openssl` HEX rendering:
   - Canonical value: the 8-character lowercase hex string in
     `nodes.certificate_serial` (e.g. `0a3f7b2c`).
   - For that same certificate, `openssl x509 -noout -serial -in
     /etc/chv/certs/agent-client.crt` prints `serial=3061336637623263` — the
     HEX encoding of the ASCII bytes `0a3f7b2c`, not the canonical value.
     Do not paste the openssl value into `--certificate-serial`; it is a
     different encoding and will be rejected. Read the DB value directly.
   - Confirm the path the agent serves: read `certificate_path` in
     `/var/lib/chv/cache/agent-cache.json` (it points inside
     `identity/<generation>/`) and check that generation's `current` pointer —
     not a stale flat `agent.crt` left from an older layout.
2. If the node holds a serial older than the single recorded predecessor, it
   must re-enroll ([step 4](#4-re-enroll-a-compromised-node)). Do **not** delete
   or edit the serial in the database to force a rotation. The durable
   issuance history does not widen the rotation-proof window: it exists so
   compromise containment can deny every issued leaf, not so any older leaf can
   rotate. A response lost *across* the upgrade that introduced
   `previous_certificate_serial` has no recorded predecessor (the column starts
   `NULL` for existing rows), so it recovers through this re-enrollment path,
   not by retrying the old serial.
3. Never roll `identity/current` back by hand. The pointer is the commit point;
   a manual rollback makes the running listener, the cache, and the control
   plane disagree.

---

## 4. Re-enroll a compromised node

Do this after containment (host rebuilt/restored from trusted media, malware
removed, credentials rotated). The revoked certificate cannot authenticate to
steady-state RPCs, but the enrollment service uses an identity-only interceptor:
it still requires a client certificate at the TLS layer (the revoked leaf is
normally sufficient), while authentication for `EnrollNode` is the **one-time
bootstrap token** — high-entropy, generated by an admin, consumed atomically,
and independent of the old certificate. Possession of a revoked certificate
alone cannot enroll.

If the revoked certificate and key are gone entirely, the node cannot complete
the production mTLS handshake. Restore the certificate/key from trusted backup
before re-enrolling, or use the deployment's bootstrap credential mechanism;
production does not accept unauthenticated TLS clients.

1. **Keep the node isolated** until you have rebuilt/verified it. Revocation
   blocks control-plane access; it does not stop the host from running local
   workloads or reaching the network.

2. **Mint a one-time bootstrap token** on the control-plane host:

   ```bash
   TOKEN=$(openssl rand -hex 32)
   curl -sS -X POST http://127.0.0.1:8080/internal/bootstrap-token \
     -H "Content-Type: application/json" \
     -d "{\"token\":\"$TOKEN\",\"description\":\"re-enroll <NODE_ID> after INC-1234\",\"one_time_use\":true}"
   ```

3. **Install the token on the node** and clear stale enrollment state:

   ```bash
   sudo install -m 640 -o root -g chv /dev/stdin /etc/chv/bootstrap.token <<< "$TOKEN"
   # Remove the whole managed identity directory, not just the cache: the
   # generation pointer is authoritative and a valid generation carries its own
   # enrollment metadata. Leaving it behind can make the node finalize the old
   # identity instead of enrolling the newly issued one.
   sudo rm -rf /var/lib/chv/identity
   sudo rm -f /var/lib/chv/cache/agent-cache.json
   sudo systemctl restart chv-agent
   ```

   The agent consumes the token, receives a **new certificate with a new
   serial** and a **fresh per-node agent credential** (returned once, persisted
   as `node-credential.json` mode `0600` in the new generation), publishes that
   generation (atomically superseding any older one), and records it.
   Re-enrollment appends the new client/server serials to the issuance history
   and never deletes serials from the old lineage; those remain containment
   targets. The old serial stays in the denylist and the old credential lineage
   remains revoked; no operator action removes either. Multi-host refuses
   startup without the persisted credential.

   If only the cache was deleted and a valid generation remains, the agent
   deliberately does **not** finalize from that markerless generation: it
   re-attempts enrollment and fails on the consumed token. That is why the
   identity directory is removed as well.

4. **Verify the new identity** — including what the agent actually serves after
   a restart:

   ```bash
   # New serial is recorded (a rotation also records one predecessor):
   sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
     "SELECT node_id, certificate_serial, previous_certificate_serial
        FROM nodes WHERE node_id = '<NODE_ID>';"

   # New serial is NOT in the denylist:
   sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
     "SELECT COUNT(*) FROM node_certificate_revocations
       WHERE certificate_serial = '<NEW_SERIAL>';"

   # New per-node credential epoch is active and old epochs are revoked
   # (metadata only; the secret is encrypted at rest and never selected here):
   sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
     "SELECT credential_id, audience, epoch, issued_at, revoked_at, revoked_reason
        FROM node_agent_credentials WHERE node_id = '<NODE_ID>' ORDER BY epoch;"

   # The served generation's paths, then the serial of the certificate the
   # agent actually serves (compare its canonical text with the DB value):
   cache=/var/lib/chv/cache/agent-cache.json
   python3 -c 'import json,sys; c=json.load(open(sys.argv[1])); print(c["certificate_path"]); print(c["server_certificate_path"])' "$cache"
   openssl x509 -noout -serial -in "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["certificate_path"])' "$cache")"
   ```

   Remember the `openssl` HEX-vs-canonical encoding note in §3.2. Re-read the
   cache after the restart (not before it) so you confirm the generation the
   agent will actually serve. Confirm the generation's `node-credential.json`
   exists as a regular mode-0600 file and matches the new active epoch; do not
   print its secret or copy it elsewhere.

5. **Confirm normal reporting resumes** (`chv-agent` logs show successful
   inventory/telemetry; the node is `Unknown`→`Ready` in the UI).

6. **Rotate any other secrets** that lived on the compromised host: WireGuard
   fabric private keys, storage credentials, SSH host/user keys, API tokens.
   Revoking the node certificate does not rotate those.

---

## 5. What revocation does and does not do

**Does:**

- Default containment rejects **every serial ever issued to the node** — both
  current identities, the recorded predecessor, and every superseded rotation
  generation recorded in `node_certificate_issued_serials` — at the gRPC
  peer-identity interceptor with `UNAUTHENTICATED` on steady-state production
  mTLS node RPCs (inventory, telemetry, reconcile, lifecycle, monitoring
  ingest).
- Rejects any revoked serial on `RotateNodeCertificate` at the handler
  (`UNAUTHENTICATED: peer certificate is revoked`).
- Allows `EnrollNode` to proceed **only** with a valid one-time bootstrap token;
  the revoked certificate satisfies TLS client authentication but is not the
  enrollment factor.
- Prevents that serial from being rotated into a new certificate.
- Whole-node containment retires that node's active per-node agent credential
  rows in the same store transaction as the denylist inserts. Explicit-serial
  revocation retires them in the same transaction only when the serial equals
  the node's current client or server serial; a stale/previous/nonexistent
  serial leaves the healthy active credential intact (denylist-only).
  Responses return `revoked_credential_ids` and audit event details record
  `revoked_node_credential_ids` (never the secret); other nodes' credentials
  and pooled channels are unaffected. A node whose credential was revoked
  never falls back to the legacy shared token.
- Persists across control-plane restarts (table-backed, loaded before the gRPC
  listener starts).
- Fail-closed: if the denylist cannot be loaded at startup in production mode,
  the control plane **refuses to start**. A failed refresh keeps the
  last-known-good snapshot; it never clears it.
- Audited (durable `events` row + `audit` tracing target) and idempotent.

**Does not:**

- Stop the host from running, reaching the network, or accessing data it already
  has. Containment is a host/network action.
- Revoke the WireGuard fabric key, SSH keys, or application credentials.
- Withdraw a certificate from a third-party system that trusts the same CA.
- Purge the denylist row. `expires_at` is optional pruning metadata only — a row
  whose `expires_at` has passed still denies the serial.
- Attribute traffic to a physical host. Until the stolen serial is identified
  and revoked, the attacker can act as that certificate's node id (peer
  identity pins requests to the cert's CN/SAN, not to a machine); audit records
  will say `node-a` even if the request came from an attacker's host. Treat
  actions by that node id as untrusted during an incident.
- Protect a deployment running `CHV_ALLOW_INSECURE=1` (dev only).

**Residual — serials issued before the history table existed.** Migration
`0078_node_certificate_issued_serials.sql` backfills only what an upgraded
install still records: the active client/server serials and the single
predecessor pair from 0077. If a host rotated two or more times before upgrading
to a build with 0078, serials older than that predecessor are not recoverable
from `nodes`; they are absent from the history and default containment cannot
deny them. They still expire with their ~90-day certificate lifetime. Until
then, treat a pre-0078 host with multiple rotations as having an unknown older
exposure: rotate/re-enroll it (a fresh identity is recorded) and, if the CA is
shared with third-party trust, treat those unknown serials as untrusted. New
issuances are all recorded, so the gap closes at the migration boundary.

**Residual design risk — 32-bit serials.** CHV serials come from
`chv_common::gen_short_id()` (4 random bytes, 8 hex chars) and
`nodes.certificate_serial` has no UNIQUE constraint, so a newly minted serial
can collide with another node's *active* serial. Minting already regenerates on
collision with a **revoked** serial (bounded 8 attempts), but it cannot detect
this active-serial case. If it happens, the denylist — keyed only by serial —
would revoke both nodes, and rotation proof-of-possession becomes ambiguous.
The collision probability per issuance is roughly `N / 2³²` for `N` active
serials (~1 in 4.3 billion for a single one), so this is a follow-up, not a
blocker: add a UNIQUE constraint (or widen serials) once the fleet/rotation
volume justifies it. If you suspect
a collision, compare `node_id` values for the serial in
`node_certificate_revocations` and `nodes` before revoking.

---

## 6. Rollback and failure modes

**There is no "un-revoke" operation.** Revocation is deliberately one-way; a
false positive is recovered by re-enrolling the node (step 4), not by deleting
the row. If you believe a row is wrong, capture evidence first, then re-enroll.

| Symptom | Meaning | Action |
|---|---|---|
| All node RPCs fail after upgrade | Control plane refused to start | Check logs for `cannot load node certificate revocation snapshot`. Fix store/DB; do not start with unknown state. |
| `chv_revocation_snapshot_reload_total{result="error"}` | Store hiccup during refresh | Last-known-good snapshot still enforced. Restore store health; revocations already loaded stay active. New revocations may be delayed. |
| `chv_revocation_snapshot_shrink_total` increments / active gauge drops | Denylist lost rows (restore, manual delete, wrong DB) | Treat as potential resurrection of revoked certs. Diff `node_certificate_revocations` against incident records and re-revoke every missing serial immediately. |
| Database restored / disaster recovery | Restored DB may predate recent revocations | After **any** restore, diff `node_certificate_revocations` against incident records (and audit events) and re-revoke missing serials before returning the control plane to service. The snapshot gauge and shrink metric are the alarms; a silent drop is not proof of safety. |
| Node rejected immediately after revoke | Expected | Re-enroll (step 4). |
| Node rejected but no denylist row | Another cause (expired cert, CN/SAN mismatch, missing serial) | Check control-plane logs for `peer mTLS certificate required` vs `peer certificate is revoked`. |
| Rotation returns `presented certificate serial does not match` | Agent holds a serial older than the single recorded predecessor | See §3.2; re-enroll if it cannot present the current or immediately previous serial. |
| Rotation returns `peer certificate is revoked` | Expected for a burned serial | Re-enroll. |

### Migration / rollback of the feature itself

- Migration `0067_node_certificate_revocations.sql` adds a new table and two
  indexes; it does not alter existing tables. Rollback of the binary leaves the
  table in place (inert). Do not drop it while an incident is live.
- Migration `0078_node_certificate_issued_serials.sql` adds the append-only
  issuance-history table and backfills the current and predecessor serials of
  every existing node. It does not alter `nodes` or the denylist. Rollback of
  the binary leaves it in place (inert, and harmless: new binary versions keep
  appending). Do not drop it while an incident is live — dropping it discards
  the only durable list of superseded serials, which would let an unexpired
  older leaf authenticate again. Retention is **at least 90 days and currently
  indefinite**; no code prunes this table. Any future pruner must not remove a
  serial while its certificate can still authenticate.
- Migration `0100_node_agent_credentials.sql` adds the per-node credential
  table and its unique partial active-row index. It does not alter existing
  tables; rollback of the binary leaves the table in place (inert). Do not drop
  it or delete rows to force legacy fallback — the control plane treats a node
  with credential history and no active row as revoked (fail-closed). If the
  credential-encryption key is lost or rotated, dispatch fails closed for
  nodes with active credential rows until each node is reissued by certificate
  rotation or re-enrollment under the active key (see
  `agent-auth-and-secret-rotation.md` §6).
- Refresh interval: set `CHV_REVOCATION_REFRESH_SECS` (1–300) in the control
  plane's environment file and restart. Lowering it shortens the revocation
  propagation window; it does not affect rotation, which is database-enforced.
  There is no operator-triggered immediate reload, so authentication changes
  take up to one interval.
- Dev/test: `CHV_ALLOW_INSECURE=1` with a `dev`-feature build bypasses
  revocation. Production builds reject that configuration at startup.

---

## See also

- [`docs/OPERATIONS.md`](../OPERATIONS.md) — live database access, certificate
  backup, enrollment troubleshooting
- [`docs/specs/adr/029-multi-host-dispatch.md`](../specs/adr/029-multi-host-dispatch.md)
  — node identity, certificate requirements, and the v1 revocation story

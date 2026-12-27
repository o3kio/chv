# Runbook: Control Plane Disaster Recovery

**Severity:** SEV-1 (complete control plane outage)  
**Automation Level:** Manual, fenced recovery
**Estimated Time:** 30–60 minutes (depending on artifact availability and verification)
**Status:** Current implementation is manual. [ADR-051](../specs/adr/051-active-passive-control-plane-replication.md)
and [E14](../plans/epics/cluster-1.0/E14-control-plane-replication.md) are
**design-only**: verified periodic bundles, passive-peer replication, S3
upload, `chv-controlplane snapshot verify`, `chv-controlplane adopt
--new-instance`, and `chvctl sync status` do **not** exist in the current
binary. Use the current manual path below until those commands and their
qualification evidence land.

> **Scope.** This runbook recovers the control-plane SQLite database,
> credential-encryption key, and PKI material. It is separate from tenant
> VM/volume backup (ADR-036/E11), which remains hard-fenced (`501
> NOT_IMPLEMENTED`). Never query `/v1/backups/**` for control-plane backups;
> those routes belong to the fenced tenant surface.

## Prerequisites

- Access to the failed host or its disks, plus one of:
  - a verified ADR-051 snapshot bundle and its **separate recovery key**
    (once E14 ships). Default custody is operator/offline plus the active
    host's runtime copy; the passive peer does **not** hold the recovery key
    unless an explicit opt-in profile with compensating controls was chosen;
    or
  - a verified/stopped offline backup of the SQLite database **and** the
    matching `/etc/chv/encryption.key`, plus CA/control-plane
    certificate/key material (covering `/etc/chv/certs/` and, for multi-host,
    `/etc/chv/pki/`); or
  - the existing pre-migration raw DB backup under `/var/lib/chv/backups/`
    (`controlplane.db.<YYYYMMDDHHMMSS>.bak`, last 10) **plus** the matching
    key and PKI material copied separately.
- Current manual recovery requires a verified/stopped SQLite database, the
  matching `/etc/chv/encryption.key`, and PKI material. The ADR-051/E14
  design adds `cluster_identity`/`cluster_epoch`/`cp_instance_id` and agent
  trust-enforcement schema as implementation prerequisites; none of that
  schema exists in this release.
- The old control-plane host is **stopped and network/power fenced**, with the
  time, operator, and method recorded. There is no automatic failover; do not
  start a second active control plane while the old one can still serve.
- A replacement host meeting CHV control-plane requirements, with the same
  CHV version (or a newer version whose migrations accept the restored schema).
- Local or `chvctl` access to the replacement host.

Do **not** use a cold copy of `controlplane.db` unless it was produced from a
stopped database or a verified snapshot. Never delete the live database to
"recover" a migration mismatch. Never restore a passive replica as active
without the fenced promotion procedure in ADR-051 §5 (once implemented).

---

## 1. Assess the Scope of Failure

### Scenario A — Control-Plane Host Failed (VMs still running on nodes)

- VMs and guest networking continue; management mutations, migrations, and
  scheduling are unavailable (ADR-006).
- **Recovery target:** verify/fence the old host, restore the newest verified
  DB + key + PKI on a replacement host, start it, and confirm agents reconnect
  without VM recreation.

### Scenario B — Control Plane Database Corrupted

- The control plane fails startup integrity check or SQLite operations return
  corruption errors.
- **Recovery target:** stop the control plane, preserve the corrupt file,
  attempt safe recovery into a new file, or restore a verified backup.

### Scenario C — Certificate Authority (CA) Compromised or Lost

- mTLS between control plane and agents breaks or trust must be rotated.
- **Recovery target:** restore the matching CA/key from the verified backup;
  if the CA key is unrecoverable/compromised, generate a new CA and re-enroll
  nodes (nodes must not be silently trusted across a new CA).

---

## 2. Scenario A — Rebuild/Restore the Control Plane

### 2a. Fence the old control plane

Before restoring anything that could serve:

```bash
# On the old host, if reachable:
sudo systemctl stop chv-controlplane

# Network/power fence the old host using your infrastructure (BMC, switch
# port, hypervisor power-off). Record the operator, time, and method in the
# incident record. Do not proceed until the old host cannot serve.
```

No automatic detection or failover exists. Two active control-plane processes
writing the same SQLite database (including a restored copy) is the failure
this step prevents.

### 2b. Prepare the replacement host

Install the same CHV version (or newer) on the replacement host:

```bash
# Debian/Ubuntu example
sudo dpkg -i chv-controlplane_<version>_amd64.deb

# Or from the release tarball
tar xzf chv-<version>-linux-amd64.tar.gz
sudo ./install.sh
```

With the default/all-in-one role, `install.sh` (or `./scripts/install.sh`)
installs the full stack. Multi-host layouts use the supported
`--role=all-in-one|control-plane|node` flags with their required TLS and
bootstrap arguments; see [Multi-Host Role
Install](../DEPLOYMENT.md#multi-host-role-install-cluster-10-e01) and
[Multi-host PKI](multi-host-pki.md#3-control-plane-configuration).
Keep the restored data on local disk; do not place SQLite on NFS.

### 2c. Restore the database and recovery material

#### Design path (ADR-051/E14 — not implemented today)

When E14 ships and has passed its qualification gates, use the verified
bundle path:

```bash
# PROPOSED COMMANDS — verify availability with --help before use.
# 1. Verify bundle manifest/checksums/decryptability/integrity without
#    touching active paths:
sudo chv-controlplane snapshot verify \
  --bundle /path/to/verified-bundle \
  --recovery-key-file /path/to/backup-recovery.key

# 2. Offline restore and fenced promotion. The recovery key is separate from
#    /etc/chv/encryption.key and never travels inside the bundle or S3.
#    --fence-confirmed records that the old CP is stopped/fenced.
sudo chv-controlplane adopt --new-instance \
  --config /etc/chv/controlplane.toml \
  --from-bundle /path/to/verified-bundle \
  --recovery-key-file /path/to/backup-recovery.key \
  --fence-confirmed \
  --trust-update-out /tmp/chv-cp-trust-update.json
```

The bundle restores DB + matching `/etc/chv/encryption.key` + configured
CA/CP certificates/keys (`/etc/chv/certs/` and/or `/etc/chv/pki/`) +
`cluster_identity`. Today the current manual path has no `cluster_identity`,
`cluster_epoch`, `cp_instance_id`, or agent trust-enforcement schema; adding
that schema and the signed trust-update/ack flow is an E14 implementation
prerequisite before any of these commands can ship. The bundle does **not**
contain host `controlplane.toml` or agent-local `node-credential.json`;
provide a valid config and restore/copy agent credentials only under the
restored key. `adopt --new-instance` is required to increment
`cluster_epoch` and mint a new `cp_instance_id`; an unpromoted restored
DB/passive replica MUST NOT serve.

The trust update must be signed by the operator-held Ed25519 trust key whose
public half was pinned on each agent at enrollment (proposed
`/etc/chv/trust-signing.pub`); the private key stays offline and is never
stored in the bundle, CP DB, S3, or passive peer. Distribute, apply, and
collect a durable ack from every enrolled, non-removed agent **before**
starting the new control plane:

```bash
# 3. Sign the adopt trust payload with the offline operator trust key:
sudo chvctl trust sign --key-file /path/to/operator-trust.key \
  --in /tmp/chv-cp-trust-update.json --out /tmp/chv-cp-trust-update.signed.json

# 4. On each enrolled, non-removed agent, apply the signed update; the agent
#    verifies signature/cluster_id/epoch, fsyncs the trust set + minimum epoch,
#    and writes a durable node-signed ack:
sudo chv-agent trust apply --file /tmp/chv-cp-trust-update.signed.json \
  --ack-out /path/to/trust-ack-<node_id>.json

# 5. Back on the replacement host, import all acks before starting:
sudo chv-controlplane adopt --record-trust-acks \
  --config /etc/chv/controlplane.toml --ack-dir /path/to/acks
```

An offline/unreachable agent blocks start until it applies the signed update
locally/offline and produces an ack, or is already explicitly tombstoned/removed
in the restored DB. Excluding a live agent is refused
(`CP_PROMOTION_TRUST_INCOMPLETE`). Do not start with a partial trust set.

#### Current manual path (works today; fewer guarantees)

The existing pre-migration backup is a raw DB copy made after a best-effort
`wal_checkpoint(TRUNCATE)` and does **not** include the key or PKI. It is a
safeguard, not a complete DR bundle.

```bash
# On the old host (or mounted old disk), locate backups. The filename shape
# is controlplane.db.<YYYYMMDDHHMMSS>.bak under /var/lib/chv/backups/.
ls -lt /var/lib/chv/backups/

# Verify a candidate copy is a readable SQLite DB before copying it:
sqlite3 /var/lib/chv/backups/controlplane.db.<timestamp>.bak \
  "PRAGMA integrity_check;"
# Expected: ok. If not, choose another backup or a verified external copy.

# On the replacement host:
sudo systemctl stop chv-controlplane
sudo install -d -m 0755 /var/lib/chv
sudo install -m 0640 -o chv -g chv \
  /path/to/verified-controlplane.db /var/lib/chv/controlplane.db

# Do not copy/merge live -wal/-shm sidecars. If restoring from a stopped
# source or verified snapshot, ensure no stale sidecars remain beside the
# restored database (stop the CP first; preserve the old files for forensics).
```

**Credential encryption key.** `/etc/chv/encryption.key` (64 hex chars, mode
`0600`, owned by the service user) encrypts stored S3/NetBox credentials and
per-node `node_agent_credentials`. A restored DB without the matching key
leaves stored credentials unreadable and control-plane → agent dispatch
fails closed (`cannot resolve the per-node agent credential … fail-closed`).
There is no supported re-entry path for fenced tenant-backup S3 credentials
(`backup_jobs`/`/v1/backups/**` remain `501 NOT_IMPLEMENTED`); treat that
ciphertext under a missing key as unrecoverable and keep the key with the DB
backup. General control-plane-stored S3/NetBox credentials (not the fenced
tenant-backup surface) may be re-entered after a deliberate fresh-key
recovery, as described below.

- Copy the **matching** key from the backup set to `/etc/chv/encryption.key`
  (`chown chv:chv`, mode `0600`) together with
  `/etc/chv/encryption.env` if present. Never print the key to logs/shell
  history.
- If the original key is lost, mint a fresh key and reissue/re-enroll node
  credentials under it (see §2e). Do not delete credential rows to force a
  legacy fallback.

**JWT fallback removed (#336).** The control plane no longer falls back to
`CHV_JWT_SECRET` when no dedicated credential-encryption key is configured.
That fallback made routine JWT-secret rotation silently invalidate every
stored S3/NetBox credential. A deployment with no usable key
(`[secrets] credential_encryption`/`credential_encryption_file`,
`CHV_ENCRYPTION_KEY_FILE`, or deprecated `CHV_ENCRYPTION_KEY`) now fails
closed: startup logs that credential writes are rejected, and existing `enc:`
rows cannot be decrypted. Startup logs the selected key source at INFO
(dedicated key) or WARN when using the deprecated `CHV_ENCRYPTION_KEY`; a
set-but-whitespace-only key still fails closed.

**Migrating pre-#336 ciphertext off the JWT fallback.** If the old host
encrypted its credentials under the JWT signing secret (its startup log showed
the `SECURITY WARNING: ... CHV_JWT_SECRET fallback` line), set the new
dedicated key to that same `CHV_JWT_SECRET` value to keep existing ciphertexts
readable. On the host being recovered, export the old `CHV_JWT_SECRET` in the
root shell first; never paste it into shell history:

```bash
sudo sh -c 'umask 077; test -n "$CHV_JWT_SECRET" && printf "%s\n" "$CHV_JWT_SECRET" > /etc/chv/encryption.key'
sudo chown chv:chv /etc/chv/encryption.key
sudo chmod 0600 /etc/chv/encryption.key
sudo sh -c 'umask 077; printf "CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key\n" > /etc/chv/encryption.env'
sudo chmod 0600 /etc/chv/encryption.env
sudo systemctl restart chv-controlplane
```

After that the encryption key no longer follows `CHV_JWT_SECRET`, so the JWT
secret can be rotated freely. Alternatively, mint a fresh key as described in
§2e and re-enter the S3/NetBox credentials once.

### 2d. Restore certificates (PKI)

Restore the PKI material from the same recovery point as the database.
`chv-controlplane` runs as `User=chv Group=chv`, so the directory and private
keys used by the service are `root:chv` (`0750`/`0640`) and must not be
recursively `chown`ed to `root:root`. Restore only the files present on this
host. Multi-host role hosts still use `/etc/chv/certs/edge.{crt,key}` for the
TLS edge when TLS is enabled; only the single-host `ca.*`, `server.*`, and
`agent-client.*` files live under `/etc/chv/certs` on an all-in-one install
(and are absent on a multi-host-only host). On a plaintext multi-host host
without an edge, omit `/etc/chv/certs` entirely.

```bash
# Single-host layout (/etc/chv/certs, from scripts/install.sh or
# scripts/quick-install.sh):
#   ca.crt/ca.key, server.crt/server.key,
#   agent-client.crt/agent-client.key, edge.crt/edge.key.
# Multi-host layout (/etc/chv/pki, scripts/gen-multi-host-pki.sh, see
# multi-host-pki.md):
#   node-ca.crt/key, cp-server-ca.crt/key, cp-client-ca.crt/key,
#   cp-server.crt/key, cp-client.crt/key, and (ADR-056) migration-ca.crt/key.
# Restore the directory that matches the effective controlplane.toml paths.
# /etc/chv/certs is needed by all-in-one single-host files and/or the TLS edge
# pair on a multi-host role host:
sudo install -d -m 0750 -o root -g chv /etc/chv/certs
sudo chown root:chv /etc/chv/certs
sudo chmod 0750 /etc/chv/certs
# Single-host-only files (omit this group on a multi-host-only host; chv must
# read the CA, server, and agent-client material):
sudo chown root:chv /etc/chv/certs/ca.crt /etc/chv/certs/ca.key \
  /etc/chv/certs/server.crt /etc/chv/certs/server.key \
  /etc/chv/certs/agent-client.crt /etc/chv/certs/agent-client.key
sudo chmod 0644 /etc/chv/certs/ca.crt \
  /etc/chv/certs/server.crt /etc/chv/certs/agent-client.crt
sudo chmod 0640 /etc/chv/certs/ca.key \
  /etc/chv/certs/server.key /etc/chv/certs/agent-client.key
# TLS edge pair on any host with TLS enabled (single-host or multi-host role
# control plane): edge.crt is 0644 root:root. edge.key is 0600 root:root when
# nginx terminates TLS, or 0640 root:chv when the chv-controlplane binary
# [http_tls] listener reads it (quick-install/binary layout).
sudo chown root:root /etc/chv/certs/edge.crt
sudo chmod 0644 /etc/chv/certs/edge.crt
sudo chown root:root /etc/chv/certs/edge.key
sudo chmod 0600 /etc/chv/certs/edge.key
# For a binary [http_tls] listener instead of nginx, use these for edge.key:
#   sudo chown root:chv /etc/chv/certs/edge.key
#   sudo chmod 0640 /etc/chv/certs/edge.key
# For /etc/chv/pki (multi-host):
sudo install -d -m 0750 -o root -g chv /etc/chv/pki
sudo chown root:chv /etc/chv/pki
sudo chmod 0750 /etc/chv/pki
sudo chown root:chv /etc/chv/pki/*.key /etc/chv/pki/*.crt
sudo chmod 0640 /etc/chv/pki/*.key
sudo chmod 0644 /etc/chv/pki/*.crt
```

Losing the CA key means every node must re-enroll. Do not copy the control
plane's TLS key material, `node-ca.key`, or `migration-ca.key` to worker nodes. The ADR-051/E14
design adds cluster identity/epoch/instance metadata as an implementation
prerequisite; that schema does not exist in this release (see the design path
in §2c).

### 2e. Verify configuration and key/cert consistency

```bash
cat /etc/chv/controlplane.toml
# Ensure listen/advertise addresses and TLS paths match this host and layout.
# Ensure database path is /var/lib/chv/controlplane.db.
# Ensure JWT/session secret is set (or supplied via environment/config).

# Check key file shape/permissions without printing it:
sudo stat -c '%a %U:%G' /etc/chv/encryption.key
sudo sh -c 'test "$(tr -d "[:space:]" < /etc/chv/encryption.key | wc -c)" -eq 64' \
  && echo "key file has 64 hex characters"
sudo cat /etc/chv/encryption.env   # pointer only; no secret
```

If the original key is unrecoverable, install a new key and plan to reissue
credentials:

```bash
sudo sh -c 'umask 077; printf "%s\n" "$(openssl rand -hex 32)" > /etc/chv/encryption.key'
sudo chown chv:chv /etc/chv/encryption.key
sudo chmod 0600 /etc/chv/encryption.key
sudo sh -c 'umask 077; printf "CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key\n" > /etc/chv/encryption.env'
sudo chmod 0600 /etc/chv/encryption.env
```

After restarting with a new key, re-enter S3/NetBox credentials where
supported (guest-backup S3 re-entry remains fenced) and reissue per-node agent
credentials under the active key. Old active `node_agent_credentials` rows
cannot be decrypted, so control-plane → agent dispatch fails closed until each
affected node gets a fresh credential. Trigger each node's certificate rotation
(`RotateNodeCertificate`, normally automatic every 12 h) or re-enroll it with a
fresh one-time bootstrap token. Rotation is preferred: it atomically mints the
fresh credential within the same transaction that rotates the node certificate
serials, revokes the prior active epoch (`revoked_reason = "rotated"`), returns
the new secret once, and the agent persists it in the new identity generation
and switches live auth immediately; it restores dispatch without replacing the
node identity. Re-enrollment issues a fresh credential while replacing the node
identity. Confirm each node has one active epoch (metadata only; never prints
the secret):

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT credential_id, node_id, audience, epoch, issued_at, revoked_at, revoked_reason
     FROM node_agent_credentials WHERE node_id = '<NODE_ID>' ORDER BY epoch;"
```

Prior rows remain as revoked/undecryptable metadata. Never delete rows to force
a legacy fallback, never hand-edit `node-credential.json`, and never copy
credential files between nodes or generations. See
[`agent-auth-and-secret-rotation.md`](agent-auth-and-secret-rotation.md#migrating-from-the-legacy-shared-jwt_secret)
(per-node credential step 5) and
[`Verifying`](agent-auth-and-secret-rotation.md#verifying) for exact rotation,
refresh, and metadata-verification behavior. Keep the old key if some nodes
were reissued under it, or reissue them again under the final key.

### 2f. Start the control plane and verify

On the design path, start only after every enrolled, non-removed agent's trust
ack has been recorded (§2c). Starting earlier is refused; an unpromoted or
partially trusted instance must not serve.

```bash
sudo systemctl start chv-controlplane
sudo systemctl status chv-controlplane

# Loopback health (single-host) or the configured TLS edge:
curl -s http://127.0.0.1:8080/health | jq
# Multi-host role host: use --cacert /etc/chv/pki/cp-server-ca.crt and the
# configured HTTPS endpoint.
```

The existing startup checks validate SQLite integrity and fail closed. If the
binary's migration version is older than the restored DB, install the matching
newer binary; do **not** delete the database.

### 2g. Reconnect agents

- If the CA and node certificates are unchanged, agents reconnect on their
  own; verify no re-enrollment storm and no VM recreation.
- If the agent cannot reach the new CP address, update the address in
  `/etc/chv/agent.toml` and restart `chv-agent`; do not change `node_id`.
- If the CA changed or a node credential was reissued, follow the enrollment
  procedure (agent-driven; there is no `chvctl agent enroll`). Mint a one-time
  bootstrap token from the control plane and place it at the agent's
  `bootstrap_token_path`, then start the agent. See
  [`full-site-recovery.md`](full-site-recovery.md) §3c for the package shape.
- After a DB restore, diff `node_certificate_revocations` against incident
  records and re-revoke any missing serials.

### 2h. Verify VM states

```bash
chvctl vm list
chvctl node list
```

VMs that were `Running` should still be running on their nodes; the control
plane reconciles observed state. Recovery must not restart or recreate VMs.

---

## 3. Scenario B — Database Corruption Recovery

### 3a. Stop the control plane

```bash
sudo systemctl stop chv-controlplane
```

### 3b. Preserve the corrupt database

```bash
sudo cp /var/lib/chv/controlplane.db \
  /var/lib/chv/controlplane.db.corrupt.$(date +%s)
sudo cp -a /var/lib/chv/controlplane.db-wal /var/lib/chv/controlplane.db-shm \
  /var/lib/chv/corrupt-sidecars.$(date +%s)/ 2>/dev/null || true
```

### 3c. Attempt SQLite recovery into a new file

```bash
sqlite3 /var/lib/chv/controlplane.db ".recover" \
  | sqlite3 /var/lib/chv/controlplane.db.recovered
sqlite3 /var/lib/chv/controlplane.db.recovered "PRAGMA integrity_check;"
# Only if integrity_check returns ok (CP was stopped in §3a):
sudo install -m 0640 -o chv -g chv \
  /var/lib/chv/controlplane.db.recovered /var/lib/chv/controlplane.db
```

If `integrity_check` is not `ok`, do not replace the active file; restore from
the newest verified backup/bundle per §2c.

### 3d. Restore from backup if recovery fails

Follow §2c–§2f. Keep the corrupt file for analysis. Never delete the live DB
in place as a "fix".

---

## 4. Scenario C — CA Compromise or Loss

### 4a. Restore the matching CA (preferred)

If a verified bundle/cert backup contains the original CA key, restore the
CA/control-plane certs per §2d. This preserves existing agent trust; still
verify nodes reconnect and follow incident rotation procedures if the key was
exposed.

### 4b. Rotate the CA if lost or compromised

Use CHV's supported PKI generation/rotation tooling where available
(`scripts/gen-multi-host-pki.sh` for multi-host; see
[`multi-host-pki.md`](multi-host-pki.md)) or follow the certificate procedures
for your installation. Do not hand-generate a CA using ad-hoc `openssl` if the
deployment's trust model requires dedicated node/CP/migration CAs (multi-host
uses four independent CAs: node CA, CP server CA, CP client CA, and the ADR-056
migration CA; the migration CA key stays on the control plane).

1. Generate the new CA(s) and control-plane server/client certificates on the
   control-plane host.
2. Distribute the new trust anchor(s) to agents:
   - single-host: `/etc/chv/certs/ca.crt`;
   - multi-host: `control_plane_ca_cert_path` (`cp-server-ca.crt`) and
     `[agent.grpc].client_ca_path` (`cp-client-ca.crt`) as applicable; agent
     migration leaves/CA arrive through re-enrollment or rotation rather than
     manual copies.
3. Restart the control plane and agents.
4. Re-enroll every node whose identity cannot be reissued under the new trust
   chain (agent-driven bootstrap token procedure). Certificate revocation
   alone is not a data-plane fence.

Losing the CA key without a backup means every node must re-enroll; record
that cost in the incident.

---

## 5. Post-Recovery Validation Checklist

```bash
# 1. API health
curl -s http://127.0.0.1:8080/health | jq

# 2. All agents connected / no re-enrollment storm
chvctl node list | jq '.nodes[] | {node_id, status, last_seen_at}'

# 3. All VMs visible and not recreated
chvctl vm list | jq '.vms[] | {vm_id, name, status, node_id}'

# 4. Credential key and certificates present with correct modes/ownership
sudo stat -c '%a %U:%G' /etc/chv/encryption.key
sudo stat -c '%a %U:%G %n' /etc/chv/certs /etc/chv/certs/* 2>/dev/null
sudo find /etc/chv/pki -maxdepth 1 \( -name '*.key' -o -name '*.crt' \) \
  -printf '%m %u:%g %p\n' 2>/dev/null
# chv must be able to read the single-host CA, server, and agent-client
# material when present (edge.key stays root-only for nginx). Skip this block
# on multi-host-only hosts.
if [ -e /etc/chv/certs/ca.crt ]; then
  sudo -u chv sh -c 'for f in ca.crt ca.key server.crt server.key agent-client.crt agent-client.key; do test -r "/etc/chv/certs/$f" || exit 1; done' \
    && echo "chv can read /etc/chv/certs TLS/CA material"
fi
# On multi-host hosts chv must be able to read /etc/chv/pki key material.
if [ -d /etc/chv/pki ]; then
  sudo -u chv sh -c 'for f in /etc/chv/pki/*.key; do [ -e "$f" ] || continue; test -r "$f" || { echo "unreadable: $f" >&2; exit 1; }; done' \
    && echo "chv can read /etc/chv/pki key material"
fi

# 5. Test a non-destructive operation and confirm failure counts are flat
chvctl vm get <TEST_VM_ID>
curl -s "http://127.0.0.1:8080/v1/operations?status=Failed" \
  -H "Authorization: Bearer $TOKEN" | jq '.operations | length'
```

- Do **not** check `/v1/backups/schedules`; tenant backup is hard-fenced and
  that route returns `501 NOT_IMPLEMENTED`.
- Once ADR-051/E14 ships, check `chvctl sync status` (or the WebUI indicator)
  and confirm peer/S3 states are truthful; a fresh CP restart must show
  `syncing` until a durable peer ack. Until then, no replication status
  endpoint or indicator exists.
- Verify no VM was restarted, no duplicate operations were emitted, and agents
  flush queued messages in order.

---

## Troubleshooting

| Symptom | Diagnostic | Resolution |
|---------|-----------|------------|
| Control plane won't start after DB restore | Migration version mismatch (binary older than restored schema) | Install the matching CHV binary version; apply only forward migrations; never delete the live DB or its sidecars to "fix" startup |
| Agents show `certificate verify failed` | CA/trust-anchor mismatch or wrong PKI layout | Restore the matching CA certs (`/etc/chv/certs/` or `/etc/chv/pki/`), verify `controlplane.toml`/`agent.toml` paths, restart agents |
| VMs show `Unknown` state | Agent hasn't heartbeated yet | Wait; check agent connectivity and logs; do not recreate VMs |
| `chvctl` returns `connection refused` | Control plane not listening | Check `controlplane.toml` bind addresses and firewall |
| S3/NetBox credentials fail after DB restore | Restored ciphertext doesn't match `/etc/chv/encryption.key` (or pre-#336 ciphertext used the removed `CHV_JWT_SECRET` fallback) | Restore the matching key and restart; for pre-#336 fallback ciphertext, set the key to the old `CHV_JWT_SECRET` value first; if unrecoverable, install a usable key and re-enter/reissue credentials (fail-closed) |
| Node dispatch fails with `cannot resolve the per-node agent credential … fail-closed` | Restored `node_agent_credentials` ciphertext doesn't match the key | Restore matching key, or rotate/re-enroll nodes under the active key; never fall back to legacy shared token or delete rows |
| SQLite `database is locked` | Another process holds the lock (often restored old host also running) | Fence/stop the old host; identify the process with `fuser /var/lib/chv/controlplane.db`; do not run two active CPs |
| `/v1/backups/schedules` returns `501` | Expected tenant backup fence | Ignore for CP DR; CP snapshots are separate (ADR-051/E14, not yet implemented) |
| Restored DB has active credentials under a different key | Mixed old/new key epochs | Keep the key that wrote each active credential or reissue each node under the final key |

## What Happens Under the Hood

1. The control plane is stateful; the SQLite DB is the source of truth for all
   management metadata.
2. Agents keep local VM runtime state and reconcile with the control plane on
   reconnect; a CP outage does not stop running VMs or guest networking.
3. Certificates are pinned to the cluster trust chain; changing the CA
   requires re-enrollment.
4. Pre-migration backups exist only as a pre-upgrade safeguard; periodic
   verified snapshots, peer replication, optional S3 upload, and fenced
   `adopt --new-instance` promotion are proposed in ADR-051/E14 and are not
   implemented yet.

## Related Runbooks

- [Full Site Recovery](full-site-recovery.md) — when hypervisors and storage
  are also lost
- [Backup Artifact Restore](backup-artifact-restore.md) — for recovering VMs
  from externally produced disk artifacts (not CP state)
- [Multi-host PKI](multi-host-pki.md) — trust model and CA layout
- [Node Certificate Compromise](node-certificate-compromise.md) — revocation
  and re-enrollment

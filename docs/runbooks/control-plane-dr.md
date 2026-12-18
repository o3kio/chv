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
> credential-encryption key, PKI material, and cluster identity. It is
> separate from tenant VM/volume backup (ADR-036/E11), which remains
> hard-fenced (`501 NOT_IMPLEMENTED`). Never query `/v1/backups/**` for
> control-plane backups; those routes belong to the fenced tenant surface.

## Prerequisites

- Access to the failed host or its disks, plus one of:
  - a verified ADR-051 snapshot bundle and its **separate recovery key**
    (once E14 ships). Default custody is operator/offline plus the active
    host's runtime copy; the passive peer does **not** hold the recovery key
    unless an explicit opt-in profile with compensating controls was chosen;
    or
  - a stopped/offline backup of the SQLite database **and** the matching
    `/etc/chv/encryption.key`, CA/control-plane certificate/key material
    (covering `/etc/chv/certs/` and, for multi-host, `/etc/chv/pki/`), and
    `cluster_identity` (`/etc/chv/cluster_id` and the DB record); or
  - the existing pre-migration raw DB backup under `/var/lib/chv/backups/`
    (`controlplane.db.<YYYYMMDDHHMMSS>.bak`, last 10) **plus** the matching
    key and PKI material copied separately.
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
  DB + key + PKI + cluster identity on a replacement host, start it, and
  confirm agents reconnect without VM recreation.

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

No automatic detection or failover exists. Two active writers for one
`cluster_id` is the failure this step prevents.

### 2b. Prepare the replacement host

Install the same CHV version (or newer) on the replacement host:

```bash
# Debian/Ubuntu example
sudo dpkg -i chv-controlplane_<version>_amd64.deb

# Or from the release tarball
tar xzf chv-<version>-linux-amd64.tar.gz
sudo ./install.sh
```

`install.sh` installs the full stack; it has no component-selection flag.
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
`cluster_identity`. It does **not** contain host `controlplane.toml` or
agent-local `node-credential.json`; provide a valid config and restore/copy
agent credentials only under the restored key. `adopt --new-instance` is
required to increment `cluster_epoch` and mint a new `cp_instance_id`; an
unpromoted restored DB/passive replica MUST NOT serve.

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

### 2d. Restore certificates and cluster identity

Restore the PKI material from the same recovery point as the database.

```bash
# Single-host layout:
#   /etc/chv/certs/ca.crt, ca.key, controlplane.crt/key (edge/server),
#   plus any agent enrollment CA material.
# Multi-host layout (scripts/gen-multi-host-pki.sh, see multi-host-pki.md):
#   /etc/chv/pki/node-ca.crt/key, cp-server-ca.crt/key, cp-client-ca.crt/key,
#   cp-server.crt/key, cp-client.crt/key, etc.
# Restore the directory that matches the effective controlplane.toml paths.
sudo install -d -m 0750 /etc/chv/certs   # and/or /etc/chv/pki
# Copy restored files, then enforce ownership/modes:
sudo chown -R root:root /etc/chv/certs/
sudo chmod 600 /etc/chv/certs/*.key
# For /etc/chv/pki (multi-host):
sudo chown root:chv /etc/chv/pki
sudo chmod 0750 /etc/chv/pki
sudo chown root:chv /etc/chv/pki/*.key /etc/chv/pki/*.crt
sudo chmod 0640 /etc/chv/pki/*.key
sudo chmod 0644 /etc/chv/pki/*.crt

# Restore /etc/chv/cluster_id if the deployment has it; the DB also carries
# cluster_identity. Verify they agree (same cluster_id).
```

Losing the CA key means every node must re-enroll. Do not copy the control
plane's TLS key material or `node-ca.key` to worker nodes.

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
supported and rotate/re-enroll each affected node so a fresh
`node_agent_credentials` row is minted under the active key. Keep the old key
if some nodes were reissued under it, or reissue them again under the final
key; never delete rows to force legacy fallback.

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
deployment's trust model requires dedicated node/CP CAs (multi-host uses
three CAs: node CA, CP server CA, CP client CA).

1. Generate the new CA(s) and control-plane server/client certificates on the
   control-plane host.
2. Distribute the new trust anchor(s) to agents:
   - single-host: `/etc/chv/certs/ca.crt`;
   - multi-host: `control_plane_ca_cert_path` (`cp-server-ca.crt`) and
     `[agent.grpc].client_ca_path` (`cp-client-ca.crt`) as applicable.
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

# 4. Credential key and certificates present with correct modes
sudo stat -c '%a %U:%G' /etc/chv/encryption.key
sudo find /etc/chv/certs /etc/chv/pki -maxdepth 1 -name '*.key' -printf '%m %u:%g %p\n' 2>/dev/null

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
| S3/NetBox credentials fail after DB restore | Restored ciphertext doesn't match `/etc/chv/encryption.key` | Restore the matching key and restart; if unrecoverable, install a usable key and re-enter/reissue credentials (fail-closed) |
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

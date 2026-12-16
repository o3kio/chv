# Runbook: Control Plane Disaster Recovery

**Severity:** SEV-1 (complete control plane outage)  
**Automation Level:** Partially automated (DB auto-backup) + manual steps  
**Estimated Time:** 15–30 minutes  
**Prerequisites:**
- Access to backup artifacts: SQLite DB backups, certificate backups, and VM backup artifacts
- A fresh or spare host meeting CHV control-plane requirements
- Same CHV version (or newer) installed on the replacement host
- DNS or load balancer updated to point to the replacement host

---

## 1. Assess the Scope of Failure

### Scenario A: Control-Plane Host Failed (VMs still running on hypervisor nodes)
- VMs continue running but cannot be managed
- No API, no UI, no scheduling
- **Recovery target:** Rebuild control plane, re-enroll agents

### Scenario B: Control Plane Database Corrupted
- Control plane starts but API returns errors
- SQLite corruption or disk full
- **Recovery target:** Restore DB from latest backup

### Scenario C: Certificate Authority (CA) Compromised or Lost
- mTLS between control plane and agents breaks
- Agents cannot reconnect
- **Recovery target:** Rotate certificates, re-enroll agents

---

## 2. Scenario A: Rebuild the Control-Plane Host

### 2a. Prepare the Replacement Host

Install the CHV control plane on the new host:

```bash
# Install from package (Debian/Ubuntu)
dpkg -i chv-controlplane_<version>_amd64.deb

# Or from release tarball
tar xzf chv-<version>-linux-amd64.tar.gz
sudo ./install.sh
```

`install.sh` installs the full stack. It has no component selection.

### 2b. Restore the Database

CHV automatically backs up the DB before migrations:

```bash
# List available auto-backups on the old host (mount the old disk if needed)
ls -lt /var/lib/chv/backups/

# Copy the latest backup to the new host
scp old-host:/var/lib/chv/backups/controlplane-*.db.bak /tmp/

# Or use your external backup:
# scp backup-server:/backups/chv-YYYYMMDD-HHMMSS.db /tmp/

# Stop the control plane before restoring
sudo systemctl stop chv-controlplane

# Restore the database
sudo cp /tmp/controlplane-*.db.bak /var/lib/chv/controlplane.db
sudo chown chv:chv /var/lib/chv/controlplane.db
sudo chmod 640 /var/lib/chv/controlplane.db
```

### 2c. Restore Certificates

```bash
# Extract certificate backup
sudo tar xzf /backup/chv-certs-YYYYMMDD.tar.gz -C /

# Ensure correct ownership
sudo chown -R root:root /etc/chv/certs/
sudo chmod 600 /etc/chv/certs/*.key
```

### 2d. Verify Configuration

```bash
# Check the control-plane config
cat /etc/chv/controlplane.toml

# Ensure listen addresses match the new host's IPs
# Ensure database path is correct
# Ensure JWT secret is set (or CHV_JWT_SECRET env var)

# Ensure the dedicated credential encryption key file is present
sudo stat -c '%a %U:%G' /etc/chv/encryption.key   # must be 600 chv:chv
sudo sh -c 'test "$(tr -d "[:space:]" < /etc/chv/encryption.key | wc -c)" -eq 64' \
  && echo "key file has 64 hex characters"        # never print the key itself
sudo cat /etc/chv/encryption.env                  # CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key
```

**Credential encryption key.** S3 backup credentials and NetBox API tokens are
encrypted at rest (AES-256-GCM) with a dedicated key in
`/etc/chv/encryption.key` (64 hex characters, mode `0600`, owned by the
service user). `chv-controlplane.service` loads
`CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key` from the
`/etc/chv/encryption.env` compatibility shim via `EnvironmentFile`. Both
install surfaces (`install.sh` and the package postinst) mint the key file
automatically and never regenerate it on upgrade; on a host that still has the
pre-#336 `CHV_ENCRYPTION_KEY=...` env file they migrate that value verbatim
into the key file. On a replacement host the key file is **not** part of the DB
restore — copy it from the old host (or your secret backup) together with the
database, because a restored DB without the matching key has unreadable
credentials. The same key encrypts per-node agent credentials in
`node_agent_credentials`; without it, control-plane → agent dispatch fails
closed (`cannot resolve the per-node agent credential … fail-closed`) for every
node with an active credential row and never falls back to the shared legacy
token. If the key is lost, mint a fresh one and re-enter/reissue the
credentials:

```bash
sudo sh -c 'umask 077; printf "%s\n" "$(openssl rand -hex 32)" > /etc/chv/encryption.key'
sudo chown chv:chv /etc/chv/encryption.key
sudo chmod 0600 /etc/chv/encryption.key
sudo sh -c 'umask 077; printf "CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key\n" > /etc/chv/encryption.env'
sudo chmod 0600 /etc/chv/encryption.env
sudo systemctl restart chv-controlplane
```

After the control plane restarts with the new key, re-enter S3/NetBox
credentials (guest-backup S3 re-entry remains fenced) and reissue per-node
agent credentials under the active key by rotating each node's certificate
(`RotateNodeCertificate`, normally automatic every 12 h) or re-enrolling it
with a fresh bootstrap token. Rotation atomically replaces the active
credential and restores dispatch without replacing the node identity; confirm
each node has one active `node_agent_credentials` epoch (metadata query in
[`agent-auth-and-secret-rotation.md`](agent-auth-and-secret-rotation.md) §5),
and never delete rows to force a legacy fallback. If a node was already
reissued under a newer key, keep the key that wrote its active credential or
reissue it again under the final key.

**JWT fallback removed (#336).** The control plane no longer falls back to
`CHV_JWT_SECRET` when no dedicated key is configured. That fallback made
routine JWT-secret rotation silently invalidate every stored S3 credential. A
deployment with neither `CHV_ENCRYPTION_KEY_FILE` nor `CHV_ENCRYPTION_KEY` now
fails closed: startup logs that credential writes are rejected, and existing
`enc:` rows cannot be decrypted. At startup, `chv-controlplane` logs the
selected key source at INFO (dedicated key, including an explicit
`[secrets] credential_encryption`/`credential_encryption_file`) or a WARN when
using the deprecated `CHV_ENCRYPTION_KEY` environment variable. A
set-but-whitespace-only key still fails closed.

**Migrating from the old JWT fallback.** If the old host encrypted its
credentials under the JWT signing secret (its startup log showed the
`SECURITY WARNING: ... CHV_JWT_SECRET fallback` line), set the new dedicated
key to that same `CHV_JWT_SECRET` value to keep existing ciphertexts readable:

```bash
# On the old host, with the old JWT signing secret available in the root
# shell (export CHV_JWT_SECRET first; never paste it into shell history),
# copy it into the key file.
sudo sh -c 'umask 077; test -n "$CHV_JWT_SECRET" && printf "%s\n" "$CHV_JWT_SECRET" > /etc/chv/encryption.key'
sudo chown chv:chv /etc/chv/encryption.key
sudo chmod 0600 /etc/chv/encryption.key
sudo sh -c 'umask 077; printf "CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key\n" > /etc/chv/encryption.env'
sudo systemctl restart chv-controlplane
```

After that the encryption key no longer follows `CHV_JWT_SECRET`, so the JWT
secret can be rotated freely. Alternatively, mint a fresh key as above and
re-enter the S3/NetBox credentials once.

### 2e. Start Control Plane

```bash
sudo systemctl start chv-controlplane
sudo systemctl status chv-controlplane

# Verify API health
curl -s http://localhost:8080/health | jq
```

### 2f. Re-enroll Agents

Agents will attempt to reconnect but may fail if the control plane's gRPC listener address changed.

```bash
# On each hypervisor node:
sudo systemctl restart chv-agent

# Check agent logs for connection success
sudo journalctl -u chv-agent -n 100 | grep -i "connected\|certificate\|error"
```

If agents cannot connect due to certificate issues:

```bash
# Generate new bootstrap token on control plane
TOKEN=$(openssl rand -hex 32)
echo "$TOKEN" | sudo tee /etc/chv/bootstrap.token.new
sudo chmod 600 /etc/chv/bootstrap.token.new

# On the agent node, re-enroll
sudo chvctl agent enroll --token "$TOKEN" --server https://new-cp.example.com:443
```

### 2g. Verify VM States

```bash
# List all VMs — they should show their last known state
chvctl vm list

# VMs that were Running should still be running on their nodes
# The control plane will reconcile state on next agent heartbeat
```

---

## 3. Scenario B: Database Corruption Recovery

### 3a. Stop Control Plane

```bash
sudo systemctl stop chv-controlplane
```

### 3b. Attempt SQLite Repair

```bash
# Backup the corrupted DB first
sudo cp /var/lib/chv/controlplane.db /var/lib/chv/controlplane.db.corrupt.$(date +%s)

# Try SQLite's built-in repair
sqlite3 /var/lib/chv/controlplane.db ".recover" | sqlite3 /var/lib/chv/controlplane.db.recovered

# If recovered file looks valid, replace
sudo mv /var/lib/chv/controlplane.db.recovered /var/lib/chv/controlplane.db
sudo chown chv:chv /var/lib/chv/controlplane.db
```

### 3c. If Repair Fails, Restore from Backup

Follow steps 2b (restore DB) and 2e (start control plane) from Scenario A.

---

## 4. Scenario C: Certificate Rotation

### 4a. Generate New CA and Certificates

```bash
# Use CHV's built-in cert generation (if available)
# Or manually with openssl

# Generate new CA
sudo openssl req -x509 -newkey rsa:4096 -keyout /etc/chv/certs/ca.key \
  -out /etc/chv/certs/ca.crt -days 3650 -nodes \
  -subj "/CN=chv-ca/O=CloudHypervisor"

# Generate new control plane cert
sudo openssl req -newkey rsa:4096 -keyout /etc/chv/certs/controlplane.key \
  -out /etc/chv/certs/controlplane.csr -nodes \
  -subj "/CN=new-cp.example.com/O=CloudHypervisor"
sudo openssl x509 -req -in /etc/chv/certs/controlplane.csr \
  -CA /etc/chv/certs/ca.crt -CAkey /etc/chv/certs/ca.key \
  -CAcreateserial -out /etc/chv/certs/controlplane.crt -days 365

# Generate new agent cert (per agent node)
# Agents will re-generate their own certs on re-enrollment
```

### 4b. Distribute New CA

```bash
# Copy the new CA to all agent nodes
for host in agent-1 agent-2 agent-3; do
  scp /etc/chv/certs/ca.crt "$host:/tmp/chv-ca.crt"
  ssh "$host" "sudo cp /tmp/chv-ca.crt /etc/chv/certs/ca.crt && sudo systemctl restart chv-agent"
done
```

### 4c. Re-enroll All Agents

Follow step 2f from Scenario A for each agent.

---

## 5. Post-Recovery Validation Checklist

```bash
# 1. API health
curl -s http://localhost:8080/health | jq

# 2. All agents connected
chvctl node list | jq '.nodes[] | {node_id, status, last_seen_at}'

# 3. All VMs visible
chvctl vm list | wc -l

# 4. Backup schedules still configured
#    (the `chvctl backup` group was removed — #372; use the API)
curl -s http://localhost:8080/v1/backups/schedules -H "Authorization: Bearer $TOKEN" | jq '.items[] | {schedule_id, vm_id, enabled}'

# 5. Test a non-destructive operation
chvctl vm get <TEST_VM_ID>

# 6. Verify backup worker is running
sudo systemctl status chv-controlplane | grep -i backup

# 7. Check for any failed operations after recovery
curl -s "http://localhost:8080/v1/operations?status=Failed" \
  -H "Authorization: Bearer $TOKEN" | jq '.operations | length'
```

---

## Troubleshooting

| Symptom | Diagnostic | Resolution |
|---------|-----------|------------|
| Control plane won't start after DB restore | Migration version mismatch | `rm /var/lib/chv/controlplane.db` and re-initialize (data loss) or apply pending migrations manually |
| Agents show `certificate verify failed` | CA mismatch | Re-distribute CA cert and restart agents |
| VMs show `Unknown` state | Agent hasn't heartbeated yet | Wait 30s; check agent connectivity |
| Backup schedules missing | Restored from old DB | Recreate schedules via API or UI |
| `chvctl` returns `connection refused` | Control plane not listening | Check `controlplane.toml` bind addresses; check firewall |
| S3 backups fail with auth errors after a DB restore | Restored credentials don't match the encryption key: the DB was encrypted with a different `/etc/chv/encryption.key`, or on the old host under the removed `CHV_JWT_SECRET` fallback | Restore the matching `/etc/chv/encryption.key` and restart `chv-controlplane`; if the original key is unrecoverable, re-enter the S3/NetBox credentials (fail-closed `AuthFailed`, never silently corrupted). For pre-#336 fallback ciphertext, set the key to the old `CHV_JWT_SECRET` value first |
| Node dispatch fails with `cannot resolve the per-node agent credential … fail-closed` / `cannot decrypt node agent credential` after a DB restore | Restored `node_agent_credentials` ciphertext does not match `/etc/chv/encryption.key` | Restore the matching key with the DB and restart; otherwise install a usable key and rotate or re-enroll each affected node to reissue its credential under the active key (never fall back to `agent_auth_token` or delete rows) |
| SQLite `database is locked` | Another process holds the lock | `fuser /var/lib/chv/controlplane.db`; kill stale processes |

## What Happens Under the Hood

1. CHV control plane is stateful — the SQLite DB is the source of truth for all metadata
2. Agents maintain local state (VM runtimes) and reconcile with the control plane on heartbeat
3. Certificates are pinned — rotating the CA requires re-enrollment of all agents
4. The backup worker is an in-process task — it resumes automatically when the control plane starts

## Related Runbooks

- [Full Site Recovery](full-site-recovery.md) — When hypervisors are also lost
- [Backup Artifact Restore](backup-artifact-restore.md) — For recovering individual VMs from shipped backups

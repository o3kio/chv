# W1.3/Q1 migration memory-stream TLS qualification evidence — 2027-01-01 (`1efaf7d0`)

**Date:** 2027-01-01
**Verdict:** **Live Q1 gate evidence PASS for the exercised narrowed
Core-managed shared-storage scope; W1.3/Q1 is NOT QUALIFIED; D1 STOP/PENDING.**
The fresh `1efaf7d0` isolated Q1 lab completed the exercised live gate matrix
(shared-storage migration with packet captures/plaintext scans, pre-send
cancel, destination pre-send failure/cleanup/retry, isolation preflight
refusal, mismatched-CA refusal, rotation/advertise ordering, orphan sweep,
cleanup-pending/reaper convergence, D-CL7 direct-CH TLS migration with
wrong-CA/boundary/seccomp/guest-continuity proof) plus deterministic
unix/preflight/peer/seccomp tests, exact-candidate host-side security
regression, and a fresh advisory snapshot. However the claim is **not
qualified**: G2 independent high-risk review, G3 maintainer/security approval,
and D1 qualification decision are absent, and listed live items remain NOT
EXECUTED or out of narrowed scope. Per the stop rule, Cloud Hypervisor remains
pinned to **v53.0**
(`sha256 448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`)
with visible advisory exposure; no pin move, advisory closure, capability
enablement, `#1262` row adoption, or `#1246` closure is claimed. The
[`#1246` v53.0 advisory-discharge plan](../plans/2026-12-29-1246-v53-advisory-discharge-plan.md)
remains in force.

**Issue / claim:** `#1246` (Q1/W1.3) and tracking issue `#1262`, under the
[claim approval and qualification plan](../plans/2026-12-30-claim-approval-and-qualification-plan.md)
and approved narrowed 2026-12-31 `#1399` disposition. Evidence branch base:
`origin/main@05995285ecefbfeb53fe988477cadd8cdfeb4a80` (merge of `#1426`;
`#1396` closed 2027-01-01T18:27:24Z within its own scope).

**Tested product baseline:** `origin/main@1efaf7d0af019b02097bb7281252e716d3b6f686`,
tree `0066d92e54b2f821db77d264b808b28d3544a7cb` (`#1425`; includes product
fixes through `#1404`/`#1412`/`#1415`/`#1418`/`#1419`/`#1421`/`#1422`/`#1423`/`#1425`).

**Candidate Cloud Hypervisor:** custom patched v54.2
`sha256 987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`;
`ch-remote` `sha256 474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`;
upstream v54.2 tarball `8d2c3621...` plus only
`vmm/src/seccomp_filters.rs` patch `f5e387e9...` (adds
`SYS_restart_syscall` to migration rule sets). It is **not** an upstream
release artifact. Independent provenance review is **NO FINDINGS** on
source/patch/artifact integrity (`attempts/05-candidate-provenance-review/`);
documentation residuals are carried in S17 and below.

**Raw evidence root (preserved outside repository):**
`/tmp/opencode/qual-w13-q1-1efaf7d0-20270101/` — **990 manifest-covered
files**, ~2.6 GiB, including `README.md`, `attempts/`, `scripts/` (campaign
scripts and `scripts/lab-harness/`), `final-host-guard.txt`, PCAPs and
security-regression disk images. Top-level manifest `SHA256SUMS` (990 entries,
excluding itself and `SHA256SUMS.sha256`) SHA256:
`73c47e280a47252143f5ac530387969ada86d44d61c077954d2172f65134302f`
(recorded in `SHA256SUMS.sha256`); `sha256sum -c SHA256SUMS` and
`sha256sum -c SHA256SUMS.sha256` passed. **42 per-attempt manifests** under
`attempts/` were checked and verified. No raw secrets/private keys are in the
root: raw ephemeral lab credential outputs were copied to the root-only
quarantine `/tmp/opencode/lab-q1-20270101/secrets/q1-archive-secret-quarantine-20270101/`
(root and subdirectories mode 700, files mode 600), and the corresponding
attempt files are redacted copies
(`attempts/SECRET-QUARANTINE-AND-REDACTION.md`). The root is a secret-free
archive of redacted attempt evidence, not a byte-identical copy of raw lab
outputs where redacted. Raw configs/secrets and lab VM qcow2 images remain
outside this archive.

**Scope:** repository changes are this evidence document only. This campaign
made no production code, config default, proto, migration, capability token,
TLS/mTLS, seccomp, Cloud Hypervisor pin, advisory status, release status,
`#1262` row, or issue-closure change. Lab DB/config/runtime were not patched
to force a pass; every failed/partial attempt and prior evidence root remains
preserved.

## 1. Truth, safety, and stop decision

- **Not qualified / stop rule holds.** G0 is a draft, G1 has all exercised
  live/deterministic gates plus archive provenance but requires approver
  dispositions for unexecuted items, G2 independent high-risk review is
  pending (only candidate provenance is NO FINDINGS), G3 maintainer/security
  approval was not requested/granted, and D1 is not passed. Any missing/absent
  approval stops the conditional atomic pin move: v53.0 and the
  advisory-discharge plan remain in force.
- **No boundary weakening:** locked release `1efaf7d0` binaries were installed
  and verified on all Q1 nodes (`attempts/00-context/`); Cloud Hypervisor ran
  production-default seccomp (`Seccomp: 2`, `Seccomp_filters: 1`,
  `NoNewPrivs: 1` where captured), no `--seccomp false/log/errno`, no
  plaintext migration fallback, no new node `:8444`/port, and no `jwt.secret`
  or private-key redistribution. The host pin remained v53.0 before/after.
- **Authority fences preserved:** Q1 used Core-managed orchestration for
  `tcp:` shared-storage legs and direct Cloud Hypervisor only for the S15
  D-CL7 TLS/wrong-CA/boundary leg; no host-side qualification workaround, no
  legacy plaintext migration, and no DB/config patch was used to fabricate
  pass states. Stord disk-migration mTLS remained its separate unchanged
  `chv-stord` trust domain.
- **Default-off gates stayed off/unadvertised:** `online-volume-resize`,
  `online-volume-attach`, `online-nic-attach`, `boot-order-ordering`,
  `iso-media-attach`, `cpu-allocation`, live-compute tokens/flags,
  managed console/boot-log relay, and legacy direct console. Q1 capabilities
  stayed the existing production set plus the already-implemented
  `live-migration.memory-stream-tls`; no capability token was enabled.
- **Preserved failures/incidents:** every failed harness/attempt directory is
  preserved with addenda where applicable; the external concurrent-session
  lab stop is preserved as an incident; the post-S9 accidental VM deletion is
  disclosed; S15 failed attempt 21 and analyzer adaptation history are
  preserved; Q1 secret-bearing raw logs were quarantined and redacted before
  archive freeze. No failed attempt is cited as success.

## 2. Environment, baseline, and artifacts

| Item | Value |
|---|---|
| Host | `dev`, Ubuntu 24.04 x86_64, kernel `6.8.0-155-generic`, `/dev/kvm`; host pin `/usr/bin/cloud-hypervisor` and `/usr/local/bin/cloud-hypervisor` v53.0 `448af3d4...` unchanged |
| Q1 lab | Isolated 3-node nested-KVM lab `/tmp/opencode/lab-q1-20270101/` (fresh lab for Q1; do not confuse with other concurrent lab roots): node1 `192.168.125.11`/`192.168.126.11`/`10.78.0.11`; node2 `192.168.125.12`/`192.168.126.12`/`10.78.0.12` (CP only); node3 `192.168.125.13`/`192.168.126.13`/`10.78.0.13` (NFS export + tenant node); node kernels `6.8.0-147-generic`; all `/dev/kvm` |
| Stack binaries (`0.4.0 (commit 1efaf7d0, build 2027-01-01, channel stable)`) | Exact canonical `1efaf7d0` tarball verified on all nodes (`attempts/00-context/node*-tarball-verify.txt`): `chv-agent 8808a942...`, `chv-stord bfcde4b0...`, `chv-nwd 5f9ad69d...`, `chv-controlplane 50289479...`, `chvctl e23c18d2...`, `chv-node-join e72592ff...`; installed `/usr/bin/chv-*` hashes matched |
| Host pin / candidate | Host pin v53.0 `448af3d4...`; candidate patched v54.2 `987a2323...` at `/opt/chv-qual/v54.2/cloud-hypervisor` on node1/node3 selected via agent `chv_binary_path`; `ch-remote 474a0805...`; host/candidate hashes verified before and after (`final-host-guard.txt`, `attempts/06-q1-multihost-stage/candidate-host-hashes.txt`) |
| Firmware | Pinned firmware `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`; node2 initially missed it due unmodified `1efaf7d0` role-installer control-plane branch (preserved `05a`); copied from node3 in `05b`, provenance file written, CP restarted and registered `boot_firmware_artifacts` itself; no DB row manually inserted and no binary/config edit |
| Services at final guard (`final-host-guard.txt`, `2027-01-01T20:38:22Z`) | node1: `chv-agent`/`chv-stord`/`chv-nwd`/`q1-bond0` active, CP inactive; node2: `chv-controlplane` active, agent/stord/nwd inactive; node3: `chv-agent`/`chv-stord`/`chv-nwd`/`q1-bond0` active, CP inactive; node1/3 Core DB integrity `ok`; node2 CP/agent/monitoring DB integrity `ok`; non-CP-node CP-DB probe error in shared guard script is expected harness behavior and interpreted separately; node1 ~12 GiB and node3 ~5.3 GiB free at cleanup |
| Q1 identity/mTLS | ADR-056 dedicated migration CA `9d8b385705d6aac3081c074abdf2341ac22ef5b3e24432fa365249d63902f5ff`; agent-local issued migration cert/key generations under `/var/lib/chv/agent/identity/<generation>/`; CP stores public metadata/history only; no `/etc/chv/migration/identity`; stord disk-migration mTLS on `10.78.0.11:50052`/`10.78.0.13:50052` with separate `O=CHV, CN=chv-stord-ca` trust domain and clean no-client-cert TLSv1.3 refusal (`attempts/06-q1-multihost-stage/stord-no-client-cert-probe-r3.txt`) |
| Shared storage / network | Node3 export `/srv/chv-export` mounted `/mnt/chv-shared` (`chv:chv 0700`, NFS4) on node1/node3; cross-node chv write/read/remove passed; `q1-mig-120` network `0d6d90f4c06cb992541ca8f2c4506149`, CIDR `10.90.120.0/24`, VLAN 120, uplink `bond0`, migratable; CP `[migration] network_cidr="10.78.0.0/24"`, live migration enabled; nodes advertise `nfs`, `vlan-access`, `vlan-uplink:bond0`, `vlan-uplink:bond0:mtu=1500`; lab `q1-bond0` dummy-backed bond is lab setup only |
| Q1 prestate/host guards | `attempts/07-live-q1-matrix/00-host-guard-prestate.txt`; per-attempt guards `00`/`27`; final root `final-host-guard.txt` (`2027-01-01T20:38:22Z`); Q1 node prestate `attempts/00-context/q1-node-prestate.txt` |

## 3. Executed Q1 live matrix results

All migrations below used the exact `1efaf7d0` release binaries and candidate
patched v54.2 unless noted; no default/config/DB patch was used. Failed
predecessors are preserved in sibling directories.

### 3.1 Fresh lab / enrollment / initial failures

- Fresh Q1 CP initialized on node2 with migration/storage/network config;
  pre-change `/etc/chv/controlplane.toml` backup stored root-only
  (`/root/controlplane.toml.pre-q1-network-20270101.bak`, mode 600). CP
  migration CA log fingerprint `9d8b385705d6aac3081c074abdf2341ac22ef5b3e24432`.
- Fresh stord material r2 (dedicated CA + per-node server/client certs/SAN/EKU)
  installed on node1/node3; invalid r1 material quarantined under lab secrets
  and dispositioned in `attempts/06-q1-multihost-stage/stord-material-r1-invalid-san-disposition.txt`.
  Cross-host mTLS probe passed; earlier non-proof `openssl` probes preserved;
  clean no-client-cert refusal captured in `stord-no-client-cert-probe-r3.txt`.
- Fresh enrollment with `[migration] advertise_address` issued ADR-056
  migration identities (`g1798830189160-fc87300bf935` node1,
  `g1798830195599-4591e5806d48` node3) via bootstrap-token re-enrollment of
  existing node rows; certificates/keys verified in
  `node1-identity-verify.txt` / `node3-identity-verify.txt`; only node1/node3
  agent nodes enrolled. CP DB seed/credential rows were redacted for archive
  (`06/cp-db-node-rows-after-enroll.txt`).
- Network `q1-mig-120` created. First VM create `05a` failed HTTP 422
  `BOOT_ARTIFACT_UNAVAILABLE` before any VM/volume/migration row because node2
  installer omitted pinned firmware. `05b` remediation (firmware copy from
  node3, provenance, CP restart, CP self-registration) unblocked fresh VM
  create. This is disclosed as a Q1 lab-environment provisioning defect in
  unmodified `1efaf7d0`; no product binary/DB/config was edited.
- Fresh Q1 shared VM `qual-w13-q1-shm2` created in `06-vm-create-node1`:
  `vm_id=accec2466215114e6d4b1e0cbda2d06f`, volume
  `7574d138e40761271e758c7d2e753fbb`, lease 1, NFS raw 8 GiB, VLAN 120 NIC,
  firmware boot, `hv_memory_shared=1`, canary `W13_Q1_1EFAF7D0_SHM2`, guest
  `boot_id=48f2f944-fc5d-46e8-a3b1-03c500390f90`.

### 3.2 Core-managed shared-storage migration (`08-shared-success-node1-node3`, PASS)

- Migration task/migration:
  `MigrateVm-3880ec548f1a38c94cb65eadb21605f5` /
  `mig-MigrateVm-3880ec548f1a38c94cb65eadb21605f5`; CP phase `Completed`
  at `2027-01-01T19:15:15Z` (`cp-db-state.txt`, `poll-migrations.json`).
- VM moved node1 -> node3 (`Running`, `placement_generation=2`); same guest
  `boot_id=48f2f944-fc5d-46e8-a3b1-03c500390f90` and canary heartbeats before/
  after (`pre-heartbeat.txt`, `post-heartbeat.txt`, `post-vm-get.json`).
- Core lease moved to node3 epoch 2 `held`; NFS witness file shows node3
  epoch 2 `held`. Witness `expires_unix_ms` may be in the past because CP
  renewal refreshes CP/cached agent hint every 10 s while stord refreshes the
  witness at open/promotion; the witness remains `state=held` and is not an
  authority source. This expected forensic behavior is disclosed and was not
  patched/normalized.
- Destination CH pid `12199` was candidate `987a2323...` with
  `Seccomp: 2`, `Seccomp_filters: 1` (`post-ch-seccomp.txt`). Node1 and node3
  Core DB integrity `ok` (`src-core-db.txt`, `dst-core-db.txt`).
- Six interface captures: node1 migration0 608,614,693 B / 420,238 packets /
  **0 kernel drops** / 35,630 client->server TLS records (574,143,188 record
  bytes) / 18 server->client records (1,949 B) / 0 invalid / 0 unparsed
  remaining; node3 migration0 557,143,247 B / 55,761 packets / **2,304 kernel
  drops** / 1,139 client->server TLS records (18,565,074 record bytes) / 15
  server->client records (1,835 B) / 0 invalid / conservative unresolved gap
  bytes 533,985,738 and 15,206 unparsed remaining. The node3 analysis is the
  conservative analyzer output and does not claim a lossless capture; drops
  and gaps are disclosed, not hidden. TLS 1.3 negotiation in both captures:
  ClientHello `supported_versions=['0304']`, ciphers `1302,1301,1303`;
  ServerHello `0304`/cipher `1302`.
- Raw plaintext scans across all six captures (`plaintext-scan-all.json`) used
  9 patterns (`boot_id_field`, `canary_field`, `canary_full`, `canary_prefix`,
  `canary_short`, `guest_boot_id`, `guest_hostname`, `guest_script`,
  `heartbeat_event`). Migration0 and mgmt0 scans had **0 hits** for all 9
  patterns, and no capture had any canary, heartbeat, `guest_boot_id`, or
  `guest_script` hit. Both node1 and node3 storage0 scans had
  `guest_hostname=6` (NFS port 2049) and `boot_id_field=1` (port 737),
  consistent with NFS export/path metadata; those nonzero hits are disclosed,
  not suppressed. The separate S15 `22` scan used 10 patterns including
  `marker_field` and `systemd_unit` and had 0 hits across its six captures.
  This is raw packet payload scanning, not decryption; TLS record framing is
  validated above.

### 3.3 Isolation preflight refusal (`09c-cp-preflight-refusal-isolation`, PASS)

- Temporary node1 `/etc/chv/agent.toml` `[migration] advertise_address`
  changed `10.78.0.11` -> `10.79.0.11` (outside `10.78.0.0/24`), endpoint
  observed, then exact config restored from root-quarantined backup with
  verified hash.
- Refusal: HTTP 409 `MIGRATION_NETWORK_UNISOLATED` before journaling; no
  migration row created; fresh VM state/continuity unaffected
  (`response.json`, `post-refusal-*`, `restore-verification.txt`).
- Failed harness attempts `09a`/`09b` are preserved unmodified.

### 3.4 Live mismatched-CA refusal (`10b-mismatched-ca-refusal`, PASS)

- Local node1 migration TLS generation material was temporarily replaced with
  a fresh self-consistent wrong-CA set (wrong CA DER sha `f56063ff...`) without
  service restart while CP remained authoritative on its issued metadata
  (original CA DER `9d8b3857...`). After refusal, exact original bytes were
  restored and CA convergence verified (`original_ca_reported_restored=1`).
- Refusal: HTTP 409 `MIGRATION_TLS_TRUST_MISMATCH`; VM
  `accec2466215114e6d4b1e0cbda2d06f` stayed node3/running (`source=node3`,
  wrong-material `destination=node1`) with unchanged heartbeats and the same
  guest `boot_id=48f2f944-fc5d-46e8-a3b1-03c500390f90`; no migration attempted.
  44-entry `SHA256SUMS` verified.
- `ADDENDUM` / `pgrep-selfmatch-reobservation.txt` documents that an
  unanchored remote `pgrep -f` matched its own command line
  (`wrong_material_node1_candidate_pid=21019` in pre-call capture); anchored
  re-observation confirmed node1 had no Cloud Hypervisor process and only
  node3 pid `12199` ran candidate CH. Failed `10a` is preserved.

### 3.5 Pre-send cancel (`12-s6-cancel-presend`, PASS)

- Fresh VM `29dea5b1fd5e46209c67ca04336f9fab`; cancel watcher triggered
  pre-send via CP lifecycle cancel (`run.txt` 19:30:11Z, watcher done
  19:30:14Z).
- Result: migration/task `RolledBack` with `MIGRATION_CANCELLED`,
  `core_cancel_state=confirmed`, `cleanup_pending=0`; no destination
  handoff/authority movement; VM stayed Running on node1; no cleanup residue
  (`cancel-watcher.jsonl`, `post-cp.txt`, `post-processes-tls.txt`,
  `post-src-heartbeat.txt`).

### 3.6 Destination pre-send failure, cleanup, and retry (`13-s7-destination-presend-failure`, PASS)

- Destination node3 `chv-nwd` stopped before attempt 1 (`nwd_stopped_utc`
  19:30:40Z), causing destination pre-send failure; restored at 19:30:50Z;
  retry to same destination at 19:30:54Z completed.
- Attempt 1 failed with `MIGRATION_DEST_UNREACHABLE` /
  `RUNTIME_UNAVAILABLE` (destination migration refused; no receiver endpoint);
  staging tombstone cleaned (`attempt1-*`, `attempt1-post-dst-core-records-supplement.txt`);
  VM stayed node1.
- Retry completed CP `Completed` at `2027-01-01T19:31:03Z`; VM node3 Running;
  destination CH pid `17605` candidate default seccomp; same guest boot_id and
  canary heartbeats (`attempt2-*`, `supplement-continuity-records.txt`).

### 3.7 Orphan sweep and cleanup-pending/reaper convergence (`14b`, `16b`/`16c`, PASS)

- **S12 startup orphan sweep (`14b-s12-orphan-sweep-node1-fixed`):** planted
  orphan snapshot, live-VM-referenced snapshot for VM `29dea5...`, and
  ambiguous/unknown-role snapshot under `chv:chv 0700` fixture dirs; agent
  restart startup sweep logs show orphan removed (`removed=1`) while live VM
  and ambiguous snapshots retained:
  `orphan_removed=PASS`, `live_vm_snapshot_retained=PASS`,
  `ambiguous_snapshot_retained=PASS`. Failed predecessor `14` (root-owned
  fixture dirs) preserved. `14b` original manifest is preserved as
  `SHA256SUMS.original`; `ADDENDUM-manifest-race.md` explains the same-second
  `run.txt` finalization race; regenerated 15-entry `SHA256SUMS` verifies and
  includes original+addendum.
- **S12 cleanup-pending/reaper (`16b`/`16c` combined PASS):** fresh VM
  `qual-w13-q1-s12` (`vm_id=0c16ced02465b67bfd3d1bd1f7ccc826`, volume
  `966c2ba44c0462c22daa1beaa3a965f1`, lease 3, guest
  `boot_id=f8db4a59-b4c2-4504-b832-4d6af248bb5c`, canary
  `QUAL_CANARY=W13_Q1_1EFAF7D0_S12`). CP OUTPUT REJECT to
  `192.168.125.13:9443` blocked destination cleanup; migration stayed
  `NeedsAttention`/`core_cleanup_pending=1`. CP restart preserved that state
  (`after-cp-restart-pending-*`). Reaper could not converge while destination
  blocked; after firewall unblock, reaper cleared Core cleanup pending after
  durable proof (`cleared Core cleanup pending after durable proof` in
  `convergence-reaper-logs.txt`), live prepared handoffs 0, lease returned to
  node1 epoch 1 `held`, then fresh retry
  `mig-MigrateVm-67385dadc874d68edc7cfc395e0025aa` migrated VM to node3 (CP
  completed ~19:39Z; `attempt2-wait.txt` completed 19:39:35Z). After state:
  VM node3, lease node3 epoch 3 `held`, destination CH pid `19928` candidate
  default seccomp, same guest boot_id/canary and uptime continuity, node1/3
  Core DB integrity `ok`; binaries unchanged (`post-state.txt`,
  `after-attempt2-*`). Failed attempts `16` and `16b` are preserved with
  addenda; `16c` original manifest is preserved as `SHA256SUMS.original` plus
  `ADDENDUM-manifest-race.md`; regenerated 39-entry `SHA256SUMS` verifies.

### 3.8 S9 live rotation/advertise ordering (`19-s9-rotation-advertise-node1`, PASS)

- Fresh S9 VM `qual-w13-q1-s9`
  (`vm_id=c3aa3316ee5842c82f6f4868871764a5`, volume
  `4502b9c8bfa62888827945c5179ac957`, lease 4, node1, guest
  `boot_id=aca1e953-7091-4781-9c5a-f1fcbf0bbc7b`, canary
  `W13_Q1_1EFAF7D0_S9`) created in `18b-vm-create-s9`; candidate CH pid 2100
  default seccomp.
- Live CP-mediated rotation/advertise in `19` (19:56:39Z–19:58:24Z):
  - Part A agent restart rotation: node1 generation
    `g1798830189160-fc87300bf935` -> `g1798833410997-65793ec66053`; new
    generation published from CP metadata, previous/old generation retained,
    CA unchanged, new client/server serials/keys materialized, issued history
    append-only, modes `700 chv:chv`, pem private-key log count 0; running VM
    pid 2100 default seccomp and same heartbeats.
  - Part B advertise alias `10.78.0.21`: first refusal log then convergence
    generation `g1798833431449-fb2e9cea3837` with SAN `10.78.0.21`.
  - Part C restore advertise `10.78.0.11`: first refusal log then convergence
    generation `g1798833468587-b0c7860bd5e3` with SAN `10.78.0.11`.
  - Config restored exact original hash
    `c33984abe3d73864c97198a64ebeb0bea50e9f309dbb611c21c031d73e8338e7`,
    owner/mode `640 root:chv`, temporary alias removed, services active;
    issued history grew by 3 rotations; 52-entry `SHA256SUMS` verified.
- **Post-S9 accidental deletion addendum:** after S9 PASS capture, the
  operator mistakenly ran
  `chvctl --yes vm delete c3aa3316ee5842c82f6f4868871764a5` at 19:58:36Z.
  CP accepted `DeleteVm` operation `91d18fed7963f3fad4509316ab9fd0b7`
  (`Succeeded` 19:58:37Z), node1 stopped the VM, and the lease was released
  with `release_reason=vm_delete`; CP retained stale VM/lease rows and they
  were not patched/masked. This is an operator error after the S9 assertions,
  not S9 evidence, not a product defect claim, and not VM-continuity evidence.
- Preserved failed predecessor `17` was invalidated by the external lab stop
  (section 4); `20` records failed archival (`tar -S` error, empty archive
  preserved) and removal of the deleted VM's export image to recover node3
  disk, with no DB/config edit.

### 3.9 S15 D-CL7 direct-CH TLS migration (`22-s15-dcl7-direct-ch-r2`, PASS)

- Scope: direct Cloud Hypervisor v54.2 TLS migration evidence, including
  wrong-CA refusal, boundary probes, seccomp, guest continuity, PCAP/plaintext
  scans, cleanup; **not** Core-managed orchestration and not a pin/advisory
  claim.
- Fresh guest `qual-q1-s15b-dcl7` booted from fresh raw/seed/result assets
  (seed ISO sha `a44ed939...`, vm_config sha `09e76b3a...`); fresh TLS
  CA/client/server/wrong-CA material generated at 20:16:11Z; only public
  certificates copied into `public/`; private keys stayed quarantined under lab
  secrets.
- Source direct CH pid `11159` node1 candidate `987a2323...`, default seccomp
  (`Seccomp: 2`, `Seccomp_filters: 1`, `NoNewPrivs: 1`); guest ready at poll
  83 (20:20:03Z), `boot_id=ebd883ab-5338-472a-9048-18ce8bfe9020`, canary
  `CHVQ1_S15_DCL7_R2_CANARY_8F3B6D1A9C4E7B2D5A0F8C3E6B1D9A4F`, ready canary
  sha256 preserved.
- **Wrong-CA refusal leg:** destination CH pid `18609` node3 used wrong-CA
  server material on `10.78.0.13:49189`; source `send-migration
  destination_url=tcp:10.78.0.13:49189,tls_dir=...` returned HTTP 204/rc 0 at
  20:20:07Z; asynchronous refusal at 20:20:08Z: destination log/API
  `received fatal alert: UnknownCA`, source `invalid peer certificate:
  UnknownIssuer`. Source remained `Running` with pid 11159 alive; same guest
  boot id, heartbeats seq 7 -> 10; all 6 wrong-CA assertions PASS.
- **Boundary/isolation:** before receiver start mgmt `192.168.125.13:49188`,
  storage `192.168.126.13:49188`, migration `10.78.0.13:49188` all
  refused/unreachable; while listening only `10.78.0.13:49188` was bound;
  mgmt/storage same port still refused/unreachable.
- **Valid TLS leg:** destination CH pid `19258` node3 candidate default
  seccomp listened `10.78.0.13:49188`; captures started 20:20:21Z; source send
  rc 0; source exited poll 1 while destination reached `Running` at 20:20:25Z;
  guest continuity same boot_id, same guest pid 982, same canary
  marker/size/SHA256, heartbeats seq 1..21; destination candidate
  `987a2323...` with `Seccomp: 2`, `Seccomp_filters: 1`, `NoNewPrivs: 1`; local
  result raw sha256 `7258db9c38bb39b18e6728a2f914e59946c0603dbfd7f2778d2190ca6b3cd65f`
  matches transfer copy.
- **Captures/TLS/plaintext:** six captures copied; mgmt0/storage0 on both nodes
  are 24-byte empty headers (`704e5e5b...`) for `tcp port 49188`; migration0
  unfiltered captures:
  - node1 migration0: 850,876,389 B, 591,256 packets, 1,935 kernel drops;
    gap-aware client->server coverage 802,391,220 unique captured bytes of
    804,847,852-byte stream span, 3 gaps / 2,456,632 gap bytes, 13,252
    resync-skipped bytes, **49,508 TLS records** / 802,370,546 record bytes,
    7,422 trailing partial bytes, **0 invalid**; server->client 2,125 B / 21
    records / 0 invalid; ClientHello `supported_versions=0304`, ciphers
    `1302/1301/1303`; ServerHello `0304`/cipher `1302`; no alerts/plaintext.
  - node3 migration0: 655,181,673 B, 98,081 packets, 23,227 kernel drops;
    647,136,950 unique captured bytes of same stream span, 756 gaps /
    157,710,902 gap bytes, 6,174,442 resync-skipped bytes, **39,188 TLS
    records** / 634,862,866 record bytes, 6,099,642 trailing partial bytes,
    **0 invalid**; all 757 runs resynchronized; server->client 2,125 B / 21
    records / 0 invalid; same TLS1.3 negotiation.
  - Raw plaintext scan (10 patterns across all six captures) **0 hits**;
    wrong-CA leg occurred before capture start and is **not** in PCAPs (proof
    is logs/API/state `11*`). Captures are not lossless wire captures; drops
    and gaps are disclosed.
  - Preserved analyzer adaptation: initial slow node1 run timed out at 600 s
    (0-byte output preserved), node3 slow completed; conservative fast outputs
    preserved; canonical gap-aware analyzer
    `scripts/analyze_pcap_s15_q1_runs.py` produced canonical
    `analysis-node*-migration0.json`. No raw pcap was modified/deleted.
- **Cleanup verification (`28-post-cleanup-verification.txt`, 20:34:47Z):** no
  anchored candidate CH processes or `/tmp/q1-s15b*` residue on node1/node3;
  services active; binaries unchanged; node3 export restored to `.chv`, three
  existing volume images and `lab-guest.qcow2` (6.3G used/5.3G free); node2 CP
  active with controlplane/agent/monitoring DB integrity `ok`. 102-entry
  `SHA256SUMS` verified.
- **Preserved failed attempt `21`:** completed guest boot and dest creation but
  failed before migration because `receiver_url=tcp://10.78.0.13:49315` was
  invalid syntax (CH expects `tcp:<host>:<port>`); no transfer/captures;
  `ADDENDUM.md`/`failure-evidence.txt`/32-entry manifest preserved. Its
  per-attempt manifest excludes 9 generated `assets/`/`public/` files; the Q1
  root manifest covers all 41 files.

## 4. Preserved failures, incident, and lab recovery

- **External lab stop incident** (`incident-20270101T1940Z-external-lab-stop/`):
  a concurrent clean-lab session at ~19:40:32Z stopped Q1 node PIDs
  `3013025/3013028/3013033` and tunnel PID `3052002`, deleting all
  `br-q1-*`/`tap-q1-*`. Host/journal record preserved; qcow2 `qemu-img check`
  OK; pre-stop serial/stdout logs archived under lab `logs/`. Q1 bridges/taps
  and nodes relaunched at 19:48:19Z (PIDs `3141938/3141941/3141947`); Q1
  services active; CP DB integrity `ok`; the three old nested VMs on node3 did
  not survive the reboot; stale CP rows/leases were not patched. Concurrent
  session stop record copied into incident dir.
- **Failed attempt `17`:** started 19:40:38Z, timed out on SSH because the stop
  occurred at 19:40:32Z; no Q1 config/cache/identity/DB/firewall/VM mutation;
  preserved with `ADDENDUM.md`; not qualification. Replacement S9 ran as `19`.
- **Failed attempt `18a`:** after recovery, node1/node3 `chv-agent` private
  mount namespace still showed ext4 for `/mnt/chv-shared`, so create was
  refused HTTP 409 `PLACEMENT_UNSATISFIABLE` before any VM/volume/lease/op row;
  restarting agents (no config/DB/binary change) restored NFS4/nfs
  advertisement; preserved with `ADDENDUM.md`; fresh VM created in `18b`.
- **Failed firmware create `05a`** and remediation `05b`; **failed harness
  attempts** `09a`, `09b`, `10a`, `14`, `16`, `16b`; **failed archive/cleanup**
  `20`; **failed S15 `21`**. All are preserved and never cited as success.
- **Manifest-race repair:** `14b`/`16c` original manifests preserved as
  `SHA256SUMS.original`; `ADDENDUM-manifest-race.md` in each; regenerated
  manifests verify including originals/addenda. `21` scope note disclosed
  above. Q1 root `SHA256SUMS`/`SHA256SUMS.sha256` freeze verified.

## 5. Deterministic, security, advisory, and residual records

- **Deterministic unix/preflight/peer matrix (`attempts/04-...`, 11/11 PASS):**
  exact `1efaf7d0` nextest filters (`--retries 0`) cover unix unchanged
  dispatch/TLS-material skipping and historical bodies, new CP refusal before
  journaling for missing capability/legacy `stream_security=0`/material/window/
  trust/revocation (`MIGRATION_TLS_UNSUPPORTED`, `MIGRATION_TLS_TRUST_MISMATCH`,
  etc.), mandatory TCP TLS injection never plaintext, production-default
  seccomp shape (`04/10`), and config field validation. `results.tsv` sha
  `5eeaad722b70d8fcecdf1e6150102bd811688b15c3c1b38e69c4d870701ad0e2`,
  `summary.txt` sha `96568dc0d94aaab7700ea415ea94417bb5b1991d0922c72fb34b0e7cdaf6f00c`.
  Source refs captured in `attempts/08-s10-peer-compatibility/source-references.txt`.
- **S10 old/new peer compatibility:** deterministic contract PASS only; live
  mixed-version N-1 peer deployment (new CP/old agent or old CP/new agent),
  rollout upgrade, and in-flight upgrade drain were **NOT EXECUTED**. No live
  heterogenous-peer, old-CP/new-agent identity, or live rotation-during-in-flight
  migration claim is made; S9 live rotation ran with a running VM, not an
  in-flight migration. Approver disposition requested (`attempts/08-...`).
- **S13 `unix:` unchanged:** six deterministic regression citations PASS
  (`attempts/09-s13-unix-regression/`); live Core-managed `unix:` CLI/BFF is
  blocked by open `#1416` (no supported `receiver_url` carrier) and **NOT
  EXECUTED**; prior r4 unix evidence is historical only and not transferred.
- **Exact-candidate security regression (`attempts/03-security-regression-1efaf7d0/`):**
  r3 full host-side regression executed 18:35:42Z–18:36:00Z in private
  mount/net/pid namespace; wrapper rc=0; preserved harness failures r1
  (`SUN_LEN`) and r2 (relative backing path) under `preserved/`; crafted QCOW2
  header-mapping A/B: candidate rejects with EIO and sets qcow2 corrupt flag
  byte `0x4f` (image hash changed) while host pin v53.0 shows empty log/image
  unchanged; backing-file default-off fail-closed via
  `MaxNestingDepthExceeded` (canary untouched); raw CH posture seccomp=2/
  filters=1/no_new_privs=1/all_threads_hardened/tcp_listeners_for_pid=0/
  serial socket 0700; live disk locking exclusive lock (`EAGAIN`) observed
  while `qemu-img info` returned rc=0 (disclosed, not hidden). 85-entry
  `SHA256SUMS` verified. This is host-side security evidence only; no advisory
  closure claim.
- **Fresh advisory/CVE snapshot (`attempts/01-advisories/`, 2027-01-01T18:29:22Z):**
  5 advisories, 20 releases, latest v55.0. Two high advisories affect host pin
  v53.0 (`GHSA-v7p5-939x-236r`/CVE-2026-149223 `<= v54.1` and
  `GHSA-3r3x-6hgg-2m38`/virtio-pmem UAF `<= v54.0`); three others outside
  v53.0/v54.2 ranges. Candidate custom patched v54.2 is outside recorded
  vulnerable ranges **per this snapshot only**; **no advisory closure or
  CVE-fix qualification is claimed**, because it is a custom patched build and
  future advisories/ranges may differ. Security/data-protection approver
  acceptance pending (`attempts/11-s18-advisory-security-review/`).
- **S17 r4 historical archive residuals (`attempts/10-s17-r4-archive-residuals/`):**
  12-row matrix maps each disclosed r4 gap (missing top-level manifest/scripts/
  overlays/final host guard/prestate/root tls-local/non-root markers/serial
  results/serial E3 residual/M4.5 race/TLS analyzer reassembly gap/stale ADR
  §12 wording) to Q1 replacement/position and proposed approver disposition.
  r4 archive was not modified; no r4 evidence was transferred; approver
  acceptance of rows remains pending. Q1 root has its own 990-entry manifest,
  scripts/lab harness, host-guard pair, and marker outputs.
- **S21 Lane 0 NOT EXECUTED dispositions (`attempts/13-s21-lane0-dispositions/`):**
  live `#1396` malformed/mismatched/self/non-staging tombstone refusal, live
  source Start/Reboot/Resume refusal, and legacy non-VLAN acceptance remain
  **NOT EXECUTED** with deterministic coverage recorded in merged `#1396`
  evidence where applicable; no live claim. `#1396` itself was closed
  separately via `#1426` on fresh `1efaf7d0` evidence; `#1416` remains open
  for the unix CLI/BFF `receiver_url` gap.
- **Candidate provenance review (`attempts/05-...`):** NO FINDINGS on
  source/patch/artifact integrity; docs residuals: minor r4 README wording,
  stale `ADR-056` §12 assumption 7 wording still narrating v53.0/v54.2 context;
  final docs keep current pin/candidate status truthful without editing
  authoritative ADR before approval. Custom-build status stated plainly.
- **Host guard / cleanup:** `final-host-guard.txt` (`2027-01-01T20:38:22Z`)
  and per-attempt guards show Q1 services active (except CP-only node2),
  binaries/candidate/pin unchanged, Q1 networks present, DB integrity `ok`.
  Non-CP-node CP-DB probe error is expected harness behavior; node2 CP DB was
  checked separately (`ok`). Stale CP VM/lease rows remain (`accec...`,
  `29dea...`, `0c16...`, `c3aa...`); they were not patched/masked.
- **Secret quarantine/redaction:** eight raw output files containing ephemeral
  lab admin password outputs, one-time token hashes, or encrypted credential
  ciphertexts were copied to the root-only lab quarantine and redacted in the
  archive with `<REDACTED_SECRET>`, `<REDACTED_TOKEN_HASH>`,
  `<REDACTED_SECRET_CIPHERTEXT>` markers; exact secret-string scan over
  `attempts/` returned 0 hits; no unredacted/non-placeholder
  `secret_ciphertext` values remain (the field name is retained with
  `<REDACTED_SECRET_CIPHERTEXT>` placeholder values); no private-key files,
  `.key`/`.token` files, or secret-bearing config backups exist in the Q1
  root. Full record: `attempts/SECRET-QUARANTINE-AND-REDACTION.md`.

## 6. Approval state and requested decisions

The claim approval record draft is `attempts/12-s19-claim-approval-record/`.
**No approval is granted by this document.**

| Gate | Status |
|---|---|
| G0 — Claim request | Draft prepared (scope/exclusions/baseline/evidence/risks/rollback); approval not given |
| G1 — Evidence qualification | All exercised live/deterministic gates and archive manifest complete with failures preserved; **pending independent review/document merge and approver dispositions** for unexecuted items/residuals |
| G2 — Technical/security review | **PENDING** full independent high-risk review (candidate provenance only is NO FINDINGS) |
| G3 — Maintainer approval | **NOT REQUESTED/GRANTED**; request `zoorpha`/maintainer only after G1/G2 and independent review (precedent `#1419`, `#1421`, `#1425`) |
| D1 — Q1 decision | **NOT PASSED / NO DECISION**; stop rule holds, v53.0 remains pinned with advisory exposure |

Decisions requested before any qualification/pin/closure:
1. Accept or reject the custom patched v54.2 candidate provenance/security
   evidence (or choose an alternative upstream tuple); accept ADR-056 §12/r4
   wording residual handling in S17.
2. Explicitly disposition unexecuted live items: mixed-version peer
   compatibility (S10 deterministic only), live rotation during in-flight
   migration (deterministic contract plus running-VM S9 only), live `unix:`
   CLI/BFF (`#1416` blocked; deterministic regression only), and `#1396`
   malformed/mismatched/self/non-staging tombstone refusal (deterministic only;
   S21).
3. Accept/disposition r4 archive residuals (S17 12 rows), witness expiry/stale
   `source_reminders` semantics, and Lane 0 NOT EXECUTED non-claims.
4. Decide whether W1.3/Q1 claim/closure and conditional atomic Cloud Hypervisor
   pin/advisory change are approved. If not all gates and approvals pass,
   STOP and keep v53.0 + advisory-discharge plan; no partial pin move, partial
   closure, or evidence transfer.

No evidence doc/PR changes product code, default-off gates, proto, migration,
seccomp/TLS semantics, CH pin, or release status. This document records
evidence and non-claims only; `#1246`/`#1262` remain open.

## 7. Explicit non-claims and stop rule

- **W1.3/Q1 is not qualified.** Live exercised gates passed within their
  recorded scopes, but G2/G3/D1 and approver dispositions are missing; Cloud
  Hypervisor remains pinned to v53.0 with advisory exposure and the `#1246`
  v53.0 advisory-discharge plan remains in force. No advisory closure, CVE-fix
  qualification, capability enablement, `#1262` row adoption, or issue closure
  is claimed.
- **Out of narrowed scope/blocked:** Core-managed pause-first `local_precopy`
  (`tcp:`) remains unqualified/blocked per approved 2026-12-31 `#1399`;
  end-to-end `unix:` CLI/BFF is blocked by open `#1416`; serial console is
  excluded; default-off gates stayed off/unadvertised; no `:8444`/new port,
  no `jwt.secret`/private-key redistribution.
- **No unexecuted live claims:** no live mixed-version peer/upgrade drain, no
  live rotation during an in-flight migration, no live `unix:` CLI/BFF, no
  live `#1396` negative tombstone refusal, no legacy non-VLAN acceptance, no
  serial qualification.
- **Evidence limits disclosed:** Q1 PCAPs have kernel drops/sequence gaps
  (08 node3 2,304 drops; S15 node1 1,935 drops/3 gaps, node3 23,227 drops/756
  gaps); wrong-CA leg not captured; mgmt/storage S15 captures empty; witness
  expiry expected/non-authoritative; analyzer adaptations preserved; Q1 archive
  is redacted/quarantined-secret-free, not raw byte-identical; S15 `21` manifest
  excludes generated assets/public (covered by root manifest); Q1 lab was
  affected by a concurrent-session stop incident and post-S9 operator deletion
  with stale CP rows left unpatched.
- **Stop rule:** if any required gate is missing, fails, or lacks approver
  disposition, stop and retain pinned v53.0 with the advisory-discharge plan;
  record failure truthfully without patch-to-pass or partial closure.

## 8. High-risk disclosure and linked verification evidence

Per `CONTRIBUTING.md` high-risk rule, this change is docs/evidence only (no
production code/data-loss/isolation/mTLS/authz/lifecycle/privilege/pin change),
but the qualification subject touches high-risk surfaces and the evidence
package therefore discloses and links verification:

- **mTLS/authz and migration trust domain:** ADR-056 dedicated migration CA,
  CP-issued public metadata/generation/SAN/EKU/CA fingerprint, agent-local
  private keys, separate unchanged stord trust domain; fresh live success `08`,
  isolation `09c`, mismatched-CA `10b`, rotation `19`, S15 wrong-CA/valid/
  boundary `22`, deterministic `04`; no key/secret weakened or distributed.
- **Authority/lease/cleanup fences:** Core migration tasks, lease/witness
  transitions, cancel `12`, destination failure/cleanup/retry `13`, orphan
  sweep `14b`, cleanup-pending/reaper `16b`/`16c`, stale rows/leases disclosed
  and not patched; deterministic refusal/journal tests `04`.
- **Sandbox/seccomp:** production-default seccomp on source/dest CH (`08` pid
  12199, `13` pid 17605, `16c` pid 19928, `22` pids 11159/19258; `Seccomp: 2`,
  `Seccomp_filters: 1`, `NoNewPrivs: 1`); deterministic `04/10` and host-side
  r3 security regression `03`; no `--seccomp` weakening.
- **Pin/advisory exposure:** host pin v53.0 `448af3d4...` unchanged; candidate
  patched v54.2 `987a2323...` provenance NO FINDINGS; fresh advisory snapshot
  `01`; no advisory closure/pin move claimed; conditional change only if all
  gates/approvals pass.
- **Verification evidence:** raw root
  `/tmp/opencode/qual-w13-q1-1efaf7d0-20270101/` 990-entry `SHA256SUMS`
  (`73c47e280a47252143f5ac530387969ada86d44d61c077954d2172f65134302f`),
  42 verified per-attempt manifests, `final-host-guard.txt`, preserved
  failures/incidents/redaction record, and deterministic/security/advisory
  artifacts listed above. No lab DB/config/runtime patch was used to force a
  pass; every failed attempt remains preserved; no evidence from r4/prior
  candidates was transferred.

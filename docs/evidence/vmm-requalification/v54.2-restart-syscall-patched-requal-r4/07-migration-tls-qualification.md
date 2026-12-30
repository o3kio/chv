# D6-(b) Leg 07 — Production-default live migration TLS qualification, root + non-root (r4)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-30 (root scenarios 09:13:21–09:15:31 UTC; non-root scenarios 09:21:30–09:24:04 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`, `ch-remote` sha256 `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`
> Baseline stack: clean fixed baseline `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8`
> Mode: production-default seccomp (`QUAL1246_DEFAULT_SECCOMP=1`; no `--seccomp` weakening, no plaintext fallback)

## Verdict

**PASS at adapter/runtime tier** for all six scenario runs on the first
attempt: root and non-root (`uid 997`, `chv`) × shared-storage TCP migration,
`local_precopy` TCP migration, and `unix:` unchanged. All runs captured
packets (except `unix:`) and exercised the migration TLS materialization,
refusal, rotation, cleanup/orphan-sweep, and CH send/receive paths under
production-default seccomp.

**This is not full L1 production-default TLS qualification:** the live harness
was adapter/runtime-level inside an isolated lab namespace, not full
`chvctl → BFF → control plane → agent → stord/nwd` orchestration. It did not
run a live CP preflight-before-journaling/`migration_intent` flow or
CP-orchestrated rotation/CSR/advertise ordering (those are covered by
automated Rust tests, not by this live run), and it did not run a dedicated
D-CL7 cross-host migration over a real cross-host network (the TCP runs used
loopback inside a private netns; D-CL7 configuration remains enforced in
code/tests). No pin move, advisory closure, or #1246 closure is claimed.

## 1. Harness, isolation, and pin safety

- All six runs executed inside private mount+net+pid namespaces
  (`unshare --mount --private ...`) with loopback TCP and the candidate
  bind-mounted namespace-locally.
- Root harness `c9d045e9031c93c493239b3fe042c40e0fdc95781332e10674db7dccbbaf137e`
  (test binary `f7ae649dfaeb13cf8d70c1976d08c630393ebf521f8cd391305353ea29bea456`);
  non-root harness `f178b026ea84c2ffa98fd67ec7f0e62e49f2989e76f9bb305cc1f1186c306df4`
  (test binary `cb9032b79fba72e6bbf10949723d2fceab17f33314b4ad3feb1e1825aa987e82`).
  Launchers: `tls-launch.sh` `d49880e5...`, `tls-inner.sh` `3b097a82...`,
  `tls-nonroot-launch.sh` `b23d3417...`, `tls-nonroot-inner.sh` `add75a41...`.
- Both meta records include `QUAL1246_DEFAULT_SECCOMP=1`; logs record
  `QUAL1246_CH_MODE seccomp=default reason=production-baseline`. Severity scan
  of all six TLS logs found no `Probable seccomp`, `SIGSYS`, `--seccomp`, or
  syscall-219 denial events.
- Non-root run: harness executed as uid 997 (`chv`, supplementary capabilities
  `net_raw`, `sys_admin` for tap/namespace setup) and the Cloud Hypervisor
  child launched via `setpriv --inh-caps=-all --ambient-caps=-all` (zero
  capabilities). Because host `/dev/null` is `0644 root:root`, the non-root
  launch bind-mounted an owned `0666` `/dev/null` into the private mount
  namespace only. Material directories were `0700` and files `0600`, owned by
  uid 0 (root run) or uid 997 (non-root run).
- Material snapshots confirmed directory mode `700`, files mode `600`, uid
  matching the runtime user, and public cert/CA sha256s recorded per role;
  private keys are recorded as `<private-key-not-recorded>`.
- Host pin outside namespaces remained v53.0
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`
  before/after all public TLS guards. Inside the namespaces the candidate
  digest was `987a2323...` (`host_pin_after` in meta is the namespace host pin
  snapshot). Outside-namespace per-leg host guards for `tls-shared`,
  `tls-nonroot-shared`, `tls-nonroot-local`, `tls-nonroot-unix` had zero
  normalized diff. **Root `tls-local` has no archived host-guard pair**
  (`tls-local-host-*` absent); this gap is disclosed, not hidden.
- **Archive gaps:** root marker files exist as subsets
  (`archive/tls-shared-markers.txt` 20 lines sha `7c5cf1dc...`,
  `tls-local-markers.txt` 17 lines sha `68908978...`, `tls-unix-markers.txt`
  9 lines sha `cfc02741...`); full marker sets are in the logs (57/51/10
  `QUAL1246_` lines respectively). Non-root markers exist only in the logs;
  no separate archived non-root marker files exist. The r4 archive has no
  top-level `SHA256SUMS`, no `campaign-scripts/`, and no final campaign host
  guard.

## 2. Scenario results

| Scenario | rc / wall time | Migration result | Canary/guest continuity |
|---|---|---|---|
| Root shared TCP | rc=0, 30.77 s (09:13:21–09:13:54) | send/recv ok, `QUAL1246_SHARED_MIGRATION_MS 2343`; destination Running; source socket gone after migration | pre/post seq 2, image sha `2c4578a6...` unchanged, same boot id/pid, guest RSS ~277 MB |
| Root local `local_precopy` TCP | rc=0, 44.59 s (09:14:03–09:14:51) | paused-first disk copy sha `d9e696d8...` source==destination; send/recv ok, `QUAL1246_LOCAL_MIGRATION_MS 1669`; destination Paused→Running | pre/post dst seq 3, sha `2c4578a6...` unchanged, same boot/pid |
| Root `unix:` | rc=0, 31.55 s (09:14:57–09:15:31) | send/recv ok, `QUAL1246_UNIX_MIGRATION_MS 899`; destination Running | seq 2, sha `b1789d5a...` unchanged, same boot/pid |
| Non-root shared TCP | rc=0, 39.93 s (09:21:30–09:22:12) | send/recv ok, `QUAL1246_SHARED_MIGRATION_MS 2402`; destination Running | seq 2, sha `2c4578a6...` unchanged, same boot/pid |
| Non-root local `local_precopy` TCP | rc=0, 45.86 s (09:22:30–09:23:18) | paused-first disk copy sha `9e961057...` source==destination; send/recv ok, `QUAL1246_LOCAL_MIGRATION_MS 1829`; destination Paused→Running | seq 4, sha `2c4578a6...` unchanged, same boot/pid |
| Non-root `unix:` | rc=0, 27.48 s (09:23:34–09:24:04) | send/recv ok, `QUAL1246_UNIX_MIGRATION_MS 826`; destination Running | seq 2, sha `b1789d5a...` unchanged, same boot/pid |

Root local disk-copy destination result sha `d9e696d8...`, root local
destination result sha `17e92afd...` (log `src_shared_result_max_seq=2`);
non-root local disk-copy sha `9e961057...`, non-root destination result sha
`65f3a416...` (log `src_shared_result_max_seq=3`). All root/non-root runs
reported clean
source/destination cleanup (`source_exists=false`, `dest_exists=false`; shared
also `new_exists=false`) and `QUAL1246_SHARED_DONE` / `_LOCAL_DONE` /
`_UNIX_DONE`.

## 3. Packet capture and plaintext proof

The TCP scenarios used `tcpdump` inside the private namespace and were
analyzed with a TLS-stream analyzer and a raw-payload scanner
(`scan_pcap_raw.py` sha256 `cd8e904a...`). TLS 1.3 cipher suite `1302`
(`TLS_AES_256_GCM_SHA384`, record version `0304`) was negotiated on the
shared/local connections.

| Run | PCAP | PCAP analysis sha256 | Raw scan sha256 | Packets / payload bytes | TLS records (example connection) | Canary / prefix hits | Truncated / non-IPv4 |
|---|---|---|---|---|---|---|---|
| Root shared | `tls-shared_shared-migration.pcap` sha `d595e331...` (748,988,791 B) | `tls-shared_pcap-analysis.json` `a177d536...` | `tls-shared_raw-scan.json` `9b5706d6...` | 31,603 pkts / 746,397,225 payload B | listener port 49188: client ports 46232 (12/8), 46236 (542/11), 46244 (461/11) records | **0 / 0** | 0 / 0 |
| Root local | `tls-local_local-migration.pcap` sha `94294bb5...` (768,725,991 B) | `tls-local_pcap-analysis.json` `59cdb01d...` | `tls-local_raw-scan.json` `16d769fd...` | 26,814 pkts / 766,527,151 payload B | mismatch port 49189: 3/3 records, 0 gaps; success port 49190: 18,164/20 records | **0 / 0** | 0 / 0 |
| Non-root shared | `tls-nonroot-shared_shared-migration.pcap` sha `24acf20b...` (783,024,872 B) | `tls-nonroot-shared_pcap-analysis.json` `bc1cf3d3...` | `tls-nonroot-shared_raw-scan.json` `d933b8da...` | 29,202 pkts / 780,630,140 payload B | listener port 49188: client ports 53604 (8/12), 53616 (11/124), 53620 (11/76) records | **0 / 0** | 0 / 0 |
| Non-root local | `tls-nonroot-local_local-migration.pcap` sha `84230acd...` (762,270,829 B) | `tls-nonroot-local_pcap-analysis.json` `556d4998...` | `tls-nonroot-local_raw-scan.json` `f343c662...` | 21,331 pkts / 760,521,559 payload B | mismatch port 49189: 3/3 records; success port 49190: 46,398 records | **0 / 0** | 0 / 0 |

Analyzer limitation (disclosed): stream-reassembly gap counters are nonzero on
high-volume shared/local connections (e.g. root shared transfer connections
337,480,484 / 392,597,487 gap bytes; root local success 468,826,643; non-root
shared 408,909,961 / 368,544,852; non-root local 0 gaps) because of analyzer
drop handling. The raw-payload scan accounts every captured payload byte with
`truncated_packets=0`, `non_ipv4_tcp=0`, and reports zero canary hits and zero
plaintext prefix hits across all four captures; the small mismatch
connections are fully reassembled with zero gaps and contain TLS records only.

## 4. Refusal, rotation, cleanup, and mismatch matrix

Root and non-root runs produced the same matrix (marker excerpts in the logs):

### Material and configuration refusals (before transfer)

- Source refusals: `missing_tls_dir_live`, `missing_tls_dir_pre_socket_lookup`,
  `malformed_pem`, `extra_or_wrong_role_file`, `wrong_file_mode`,
  `unix_with_tls_dir`, `unsupported_scheme`; destination refusals
  `dest_missing_tls_dir`, `dest_missing_tls_dir_pre_socket_lookup`. VM state
  remained Running/Created, counters/conservation okay, no observable HTTP
  mutation (`QUAL1246_REFUSAL_NO_HTTP` bytes unchanged structurally).
- Expanded material refusal codes: `MIGRATION_TLS_MATERIAL_EXPIRED` (expired),
  `MIGRATION_TLS_MATERIAL_MISSING` (missing), `MIGRATION_TLS_MATERIAL_INVALID`
  (malformed), `MIGRATION_TLS_TRUST_MISMATCH` (wrong CA and wrong IP SAN).
  Expired role probe returned `MigrationSourceResumed` with source Running
  before/after and counters okay.
- No plaintext fallback: missing/malformed/expired/untrusted material fails
  closed; no `unix:` behavior change (`unix:` succeeds normally and still
  refuses `tls_dir`).

### In-flight rotation and orphan sweep

- Rotation during in-flight transfer (exercised in the shared TCP scenario;
  local/unix logs did not contain rotation markers):
  `QUAL1246_ROTATION_INFLIGHT frozen_role=destination`
  (`send_finished_before_freeze=false`, `send_finished_mid_rotation=false`):
  root `pid=53`, non-root `pid=54`. `QUAL1246_ROTATION_SNAPSHOT
  pinned_unchanged=true old_identity_dir_exists=false new_still_present=true`,
  new snapshot public digest present (rotated client cert), and the in-flight
  transfer still completed successfully to the destination.
- Orphan sweep (root and non-root shared TCP logs only):
  `QUAL1246_ORPHAN_SWEEP removed=1 orphan_exists=false active_exists=true
  live_exists=true ambiguous_symlink_retained=true` — orphan removed,
  active/live retained, ambiguous symlink retained.

### Mismatched-CA handshake failure (`local_precopy`)

- Mismatch leg (root/non-root): source preflight/cutover failed with
  `Precondition code=MIGRATION_TLS_HANDSHAKE_FAILED ... role=source
  stage=tls_handshake ... classification=unknown_ca`; destination returned
  `MigrationTlsHandshakeFailed ... classification=tls_error` with
  `UnknownCA` alert. Source VM remained `Running` with counters okay and the
  guest canary sequence advanced (root seq 2, non-root seq 3, sha same);
  destination never reached Running (`state=None`) and its VM directory
  remained (`vm_dir_exists=true`); attributable source/destination logs each
  had exactly one filtered TLS-handshake error line.
- Subsequent valid `local_precopy` transfer succeeded for both root/non-root
  with disk copy sha identical and destination Running (canary root seq 3,
  non-root seq 4, same sha).

## 5. ADR-056 §11/§12 scope mapping and explicit non-claims

**Covered at adapter/runtime tier by this live run:** TCP shared-storage TLS
success with canary and packet capture showing TLS records and zero plaintext
hits; TCP `local_precopy` TLS success as a separate pause-first disk+memory
leg with canary/packet capture; preflight refusal matrix (missing, malformed,
expired, invalid, wrong role file/mode, `unix:` with TLS dir, unsupported
scheme, trust mismatch/wrong CA/SAN); mismatched-CA handshake failure with
source Running/resumable and attributable logs; rotation during in-flight
transfer; `unix:` unchanged; non-root/permission checks; orphan sweep; default
seccomp with no SIGSYS; cleanup.

**Not provided by this live run (full L1 gap):** full
`chvctl → BFF → control plane → agent → stord/nwd` orchestration; live
CP preflight-before-journaling/`migration_intent` flow (covered by automated
tests, not live); CP-orchestrated rotation/CSR/advertise ordering (covered by
automated tests, not live); dedicated D-CL7 cross-host migration over a real
inter-host TCP path (loopback netns used here; D-CL7 enforcement remains in
code/tests). These gaps are why the pin stays v53.0, the advisory-discharge
plan remains in force, and `#1246` remains open.

## 6. Artifacts and hashes

Logs and metas under `/tmp/opencode/qual-1246-wave11-r4/`:

- root shared: `logs/tls-shared_tls.log` (`1afe137c...`),
  `logs/tls-shared_tls-meta.txt` (`778e4b72...`);
- root local: `logs/tls-local_precopy_tls.log` (`37d2f5be...`),
  `logs/tls-local_precopy_tls-meta.txt` (`092bb5b9...`);
- root unix: `logs/tls-unix_unchanged.log` (`498b9b46...`),
  `logs/tls-unix_unchanged-meta.txt` (`27cbdbdf...`);
- non-root shared: `logs/tls-nonroot-shared_tls.log` (`60cebe39...`),
  `logs/tls-nonroot-shared_tls-meta.txt` (`9eb08d65...`);
- non-root local: `logs/tls-nonroot-local_precopy_tls.log` (`f1edc12f...`),
  `logs/tls-nonroot-local_precopy_tls-meta.txt` (`56ec5b50...`);
- non-root unix: `logs/tls-nonroot-unix_unchanged.log` (`670023c9...`),
  `logs/tls-nonroot-unix_unchanged-meta.txt` (`132f8a58...`).

Archived under `archive/`: `tls-shared_tls-artifacts/`,
`tls-local_precopy_tls-artifacts/`, `tls-unix_unchanged-artifacts/`,
`tls-nonroot-shared_tls-artifacts/`,
`tls-nonroot-local_precopy_tls-artifacts/`,
`tls-nonroot-unix_unchanged-artifacts/`, the PCAP analyses and raw-scan JSONs
above, root marker subset files and host guards; public TLS host guards:
`tls-shared-host-before/after` (`e2067da2...`/`7bd72439...`),
`tls-nonroot-shared` (`e09b5680...`/`6845f0f8...`),
`tls-nonroot-local` (`194782a8...`/`dd1f6d91...`),
`tls-nonroot-unix` (`3f7eaebc...`/`d9531699...`). Root local host guard is
absent (disclosed). Raw campaign and harness scripts remain in
`/tmp/opencode/qual-1246-wave11-r4/` (not archived under
`archive/campaign-scripts/`).

## Explicit non-claims

- No Cloud Hypervisor pin move; host pin remains v53.0.
- No full L1 production-default TLS qualification, no full-stack
  CP/BFF/agent/stord/nwd orchestration claim, no live CP
  preflight-before-journaling/`migration_intent` or CP-orchestrated
  rotation/CSR/advertise ordering claim, and no dedicated D-CL7 cross-host
  migration claim.
- No advisory closure, CVE-fix qualification, or #1246 closure.
- No production code, config, pin, token, seccomp weakening, or plaintext
  fallback change; `--seccomp false/log/errno` was never used.
- No claim that the missing root `tls-local` host-guard pair,
  `archive/SHA256SUMS`, campaign-script archive, final host guard, or separate
  non-root marker files exist.
- No `#1262` feature adoption or independent `#1262` code lane.

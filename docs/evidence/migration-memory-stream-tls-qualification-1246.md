# Issue #1246: ADR-056 native migration TLS live qualification (Wave 6 L2)

**Date:** 2026-12-27
**Verdict:** **NOT QUALIFIED / BLOCKED.** Live nested-KVM qualification on
pinned Cloud Hypervisor v53.0 exposed a blocking product defect: with Cloud
Hypervisor's production-default seccomp policy, the `migration-worker` thread
is killed on syscall 2 (`open`) while loading the per-migration TLS files.
ADR-056 §12 assumption 7 is false for the pinned binary as launched by the
production `ProcessCloudHypervisorAdapter` (which does not disable seccomp).
The source VMM exited with `SIGSYS` before sending any TLS handshake payload,
and the destination receive failed with `MigrationTlsHandshakeFailed`.

Diagnostic runs with the real Cloud Hypervisor v53.0 binary wrapped with
`--seccomp false` then exercised the intended TLS data path end to end:
adapter-level `shared_storage_memory`-style migration, manual pause-first
`local_precopy`-style disk+memory migration, mismatched-CA handshake failure,
in-flight generation rotation/prune, cleanup/orphan sweep, and same-node
`unix:` migration. Those diagnostic runs produced TLS 1.3 records, preserved
the guest canary, and found no plaintext canary in captured TCP payloads, but
they are **not production-default qualification** and do not close #1246.

**Issue:** #1246 (Wave 6 lane L2; ADR-056 live qualification)
**Base commit under live test:** `6db401bb69c9bead0e38d9f1636099436046283d`
(docs/evidence-only branch `evidence/1246-migration-tls-qual`; no production
code changes)
**Authority:** [ADR-056](../specs/adr/056-migration-memory-stream-tls.md),
[implementation evidence](migration-memory-stream-tls-1246.md)
**Scope:** Wave 6 lane L2 (ADR-056 native migration TLS live qualification)

## 1. Scope disclosure and blocking finding

### 1.1 Blocking defect: default seccomp kills TLS migration worker

The live harness first ran the shared-storage TLS migration with both
`ProcessCloudHypervisorAdapter` instances using `/usr/local/bin/cloud-hypervisor`
directly, i.e. the same launch shape production uses (`--no-shutdown
--api-socket <path>`; Cloud Hypervisor's `--seccomp` default is `true`).
During the migration, the source VMM was killed by seccomp with signal 31
(`SIGSYS`) on thread `migration-worker`, syscall 2 (`open`, x86_64
`arch: 0xc000003e`). The adapter returned:

```text
Internal { reason: "send-migration VMM for vm q1246shared exited with signal: 31 (SIGSYS) (core dumped); the transfer did not complete" }
```

Source Cloud Hypervisor stderr (archived in
`/tmp/opencode/qual-1246/archive-default-seccomp-shared/src-channel.stderr.log`):

```text
==== Possible seccomp violation ====
Syscall number: 2 (arch: 0xc000003e, tid: 2665033, thread: migration-worker)
Try running with `strace -ff` to identify the cause and open an issue: https://github.com/cloud-hypervisor/cloud-hypervisor/issues/new
```

The destination receive failed before completing the handshake:

```text
MigrationTlsHandshakeFailed vm_id=q1246shared classification=tls_error ... diagnostic=["Error from API","Error receiving migration","Failed to receive migratable component snapshot","Failed to accept TLS migration connection","Error setting up a TLS-encrypted connection","Rustls protocol IO error","unexpected end of file"]
```

The capture saved only 6 TCP control packets (532-byte pcap, 0 payload bytes,
no TLS records or ClientHello; see §6.1), consistent with the VMM being killed
while loading the TLS files, before sending a TLS handshake. This is
a genuine product-blocking incompatibility with the pinned binary and ADR-056
§12 assumption 7 ("CH VMM seccomp filters allow reading the migration TLS files
under the agent runtime directory"). It was not worked around in production
code; subsequent live runs used a diagnostic wrapper adding `--seccomp false`
to the real CH binary and are labelled accordingly.

### 1.2 Adapter-level scope and non-claims

Both TCP scenarios used the production `ProcessCloudHypervisorAdapter` against
real Cloud Hypervisor v53.0 with `/dev/kvm` available, real rcgen-generated
ECDSA P-256 PKCS#8 keys/certs (CA, client and server roles), IP SAN
`127.0.0.1`, and production materialization/cleanup/orphan-sweep functions.
No full `chvctl -> BFF -> CP -> agent -> stord/nwd` orchestration was run:
failure/rotation/refusal side effects were exercised at the adapter/runtime
boundaries, and CP preflight-before-journaling is proven by automated tests
labelled separately in §7. The `local_precopy` leg is adapter-level: the
harness paused the source, copied the raw root/result disks at the pause point
into destination-private files, bound those files over the shared visible paths
in the destination CH's mount namespace, then ran a `tcp:` memory migration
with TLS and resumed the destination from `Paused` to `Running`. It did not
claim stord disk-transfer or CP orchestration qualification.

This document does **not** claim: production-default encrypted-migration
qualification, D-CL7 network-isolation proof, E09 qualification, support-table
qualification, cross-host two-node behavior, or any change to `unix:`.

## 2. Environment and artifacts

Relative artifact paths in this table are under workdir
`/tmp/opencode/qual-1246` unless shown as absolute.

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, x86_64, 32 CPUs, `/dev/kvm` present |
| Host kernel | `6.8.0-155-generic` |
| CHV commit under live test | `6db401bb69c9bead0e38d9f1636099436046283d` |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor`, `cloud-hypervisor v53.0` (`Migration Protocol Versions: 0`), sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest base image | `/tmp/opencode/qual-1259/root-pristine.raw`, 3,758,096,384 bytes sparse (3,661,408 blocks), sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`; sparse copy per scenario |
| Build / target | `cargo test --release` with `CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target`; test binary `/tmp/opencode/qual-1246/target/release/deps/qual_live_1246_tmp-5ccaf29a16423ba8`, sha256 `f65efe45d4dbffe456cd9bf85d34348e9606ea6f3859003c2bb4dc2f290d73a5` |
| Temporary harness | `crates/chv-agent-core/tests/qual_live_1246_tmp.rs` (removed before commit), archived at `/tmp/opencode/qual-1246/qual_live_1246_tmp_final.rs`, sha256 `ec779a50d94044508667c2ecd7aafa882eb5af8ba8efeef3efe1c34e895c0ec6` |
| Live logs | `shared-diag-run.log` sha256 `a93c1fc5214b6ac19c0d9556ce192769984f81780f00dc86005683e45a54e487`; `local-diag-run.log` sha256 `ef94b0a5d223055f48b0860e197ab832b94641b528ad5cf4c2753cee12ce5afa`; `unix-run.log` sha256 `17abcd43d5360510a6d18c3ad75f20b2369dc9f8ee1d023b7fa5afb597b0bfb3` |
| Default-seccomp failure log | `archive-default-seccomp-shared/shared-run.log`, sha256 `28063a8ed4e3e98a1b95f7e8dc80189ab7e4cf486efd1f6689d94c70db9c0355`; `archive-default-seccomp-shared/src-channel.stderr.log` sha256 `a6466ed5fa76917a04a47496ff2ff942204545fa3de19efac759be615c407972`; `archive-default-seccomp-shared/dst-channel.stderr.log` sha256 `e1aeb51880902e3d8870baa8a961d9d7b36a91d1a1f7a0b2d879dca6f31b2c11` |
| Captures | `shared/shared-migration.pcap` 1,082,675,329 bytes, sha256 `3f8b6b14ddd24e56c8f81749b548c66453b640daae0c84d693bee15f842921ed`; `local/local-migration.pcap` 1,079,301,642 bytes, sha256 `767b369051eac7a2567f8a2d566ff29008e2f6f75681967539b09b7a79f013a5`; `archive-default-seccomp-shared/shared-migration.pcap` 532 bytes, sha256 `dbaed9ca3f977831d63dbd2bf70c5e0dc0e9d1fb7555dc86256898b72918eb0e` |
| Capture analysis | `/tmp/opencode/qual-1246/analyze_pcap.py`; results `shared-pcap-analysis.json` sha256 `41a9cef19467222d063353e1f8da9c8af791c2908a2f6d450662704f6634be35`, `local-pcap-analysis.json` sha256 `d720b4803245d8e2bc056268980dc056ab5b8ba35e59591b989241d138069d8d`, `archive-default-seccomp-shared/default-pcap-analysis.json` sha256 `bce5bff2bd63e91917df8a993005beead18d74f8257b921c73b563d00143499c` |
| Workdir | `/tmp/opencode/qual-1246` (preserved logs/artifacts; no committed dependency; private keys were not copied into the repo or logs) |

Public certificate hashes/fingerprints observed (private-key SHA-256 values
were deliberately not recorded; logs contain `<private-key-not-recorded>`):

| Material | Public hash / fingerprint (SHA-256) |
|----------|-------------------------------------|
| Shared CA1 certificate DER fingerprint | `ea562d3d9dc2f8334f8dd3e315b63bc8450e5bace06b4a138447ca94cad250a4` |
| Shared source generation A snapshot public digest | `ca-cert.pem:fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1;client-cert.pem:73c961681d4d12c801158453e765e421fda3ca9de0617a778d53c8207909711d` |
| Shared destination snapshot public digest | `ca-cert.pem:fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1;server-cert.pem:88c39051a4451c1e234db18b5e0331b722b7c1cc1bf02c16f65f9048d75f9ce3` |
| Shared generation B source snapshot public digest (rotation) | `ca-cert.pem:fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1;client-cert.pem:a6b87ea80d735be1e5a59a3b119be1636add3dfc356488a6b7d5ecc214765399` |
| Local CA1 certificate DER fingerprint | `b4dbbfcb640fae83ee2b8c0d7fd17ee62cea73279c86633c883b002f2ab46961` |
| Local CA2 certificate DER fingerprint (mismatch) | `c735a4a888c9febe2209075e12e765bea9e85fa1181a02eefc0a59852f6c0b4c` |
| Local mismatch source snapshot public digest | `ca-cert.pem:19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd;client-cert.pem:97d8a142a8a33caf66f0ac0ccac665d8bf10e111444d2e52dfca8fd47f8f81db` |
| Local mismatch destination snapshot public digest | `ca-cert.pem:7a78c0fea60288384857cd7d8352c89ff502008be56d774588ff690eadf94ac2;server-cert.pem:72d222cba29e1d8b3328e5a33fc0d85a6ea45462b4b95a8798abe3b736ba3e41` |
| Local success source snapshot public digest | `ca-cert.pem:19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd;client-cert.pem:97d8a142a8a33caf66f0ac0ccac665d8bf10e111444d2e52dfca8fd47f8f81db` |
| Local success destination snapshot public digest | `ca-cert.pem:19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd;server-cert.pem:255124823f106afd74d4a02ab134506931806bc49c277afceecbe4fef4485bdb` |

All 27 generated identity/role certificates checked with `openssl x509` used
ECDSA P-256 (`prime256v1`, `ecdsa-with-SHA256`): 9 CA certificates with
`CA:TRUE` critical, 9 client leaves with EKU `TLS Web Client Authentication`
and DNS SAN `node-a` or `node-b`, and 9 server leaves with EKU
`TLS Web Server Authentication`, DNS SAN `node-a` or `node-b`, and IP SAN
`127.0.0.1` (normal source client leaf DNS `node-a`; normal destination server
leaf DNS `node-b`, IP `127.0.0.1`). Valid generated private keys were PKCS#8
PEM (`BEGIN PRIVATE KEY` header; the malformed fixture was intentionally
invalid). Private-key file hashes were deliberately not recorded.

## 3. Topology, guest workload, and canary

- **Host topology:** single host with nested `/dev/kvm`; two Cloud Hypervisor
  v53.0 VMM processes on the same host with separate agent runtime roots,
  communicating over loopback `127.0.0.1` (`tcp:127.0.0.1:49188` for shared;
  `tcp:127.0.0.1:49189` for mismatch-CA; `tcp:127.0.0.1:49190` for local
  success), all ports inside `49152–49200`. This is not a cross-host/network
  topology; tcpdump on `lo` captures the frames at a point where plaintext
  guest memory would be visible without TLS.
- **VM shape:** `qual1246shared` / `qual1246local` / `qual1246unix`, 2 vCPUs,
  1024 MiB RAM (`memory.shared=true`), firmware boot, raw root disk and raw result
  disk, serial/console off, no NIC; cloud-init ran a guest Python service.
- **Guest canary:** the guest allocates and repeatedly fills a 256 MiB buffer
  (128 MiB for the short `unix:` regression) with marker
  `CHV1246_MIGRATION_CANARY_7B5E2D4A9C1F8E3B6D0A4C7F9E2B5D8A`, records
  `boot_id`/guest `pid`/buffer size/SHA-256/RSS and a per-second heartbeat
  (`seq`, `ts_ns`, `sha256`, `rss_kb`) as JSON records on `/dev/vdb`. The
  post-migration check waits for a new heartbeat timestamped after the run
  began and verifies SHA-256, `boot_id`, and guest `pid` match the pre-migration
  records. The marker is therefore resident in guest memory (guest RSS
  277,352 KiB / ~271 MiB for the 256 MiB buffer), providing a meaningful canary
  search target in captured migration payload.

## 4. Live results

### 4.1 Shared-storage-style `tcp:` migration (diagnostic `--seccomp false`)

**Run command** (after building the temporary harness):
```bash
cd /tmp/opencode/chv-1246-qual
CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target \
  timeout 900 cargo test --release -p chv-agent-core \
  --test qual_live_1246_tmp -- --ignored --nocapture qual_live_1246_shared_tls \
  2>&1 | tee /tmp/opencode/qual-1246/shared-diag-run.log
```

Key observed markers (full log preserved):
```text
QUAL1246_CA1_SHA256 ea562d3d9dc2f8334f8dd3e315b63bc8450e5bace06b4a138447ca94cad250a4
QUAL1246_CERT_SERIALS src_genA_client=genA-client dst_server=dst-server src_genB_client=genB-client
QUAL1246_CH_DIAGNOSTIC_MODE seccomp=disabled reason=production-default-seccomp-SIGSYS-open wrapper=/tmp/opencode/qual-1246/shared/ch-bin/cloud-hypervisor
QUAL1246_SHARED_READY boot_ms=23862 boot_id=31a684a9-87c3-4b30-b736-46de63f47f7a pid=999 size=268435456 sha256=2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed rss_kb=277352
QUAL1246_SHARED_SOURCE_STATE state=Running
QUAL1246_SHARED_DEST_STANDBY_STATE state=Some("Created")
QUAL1246_REFUSAL_NO_HTTP src_stderr_bytes_before=145 after_structural=145
QUAL1246_EXPIRED_ROLE_PROBE result_ok=false error=Some("MigrationSourceResumed { vm_id: \"q1246shared\" }") before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_EXPIRED_ROLE_PROBE_STDERR before=145 after_structural=145 after_probe=342
QUAL1246_SHARED_REFUSALS_DONE latest_seq=1
QUAL1246_MAT_REFUSAL expired code=MIGRATION_TLS_MATERIAL_EXPIRED
QUAL1246_MAT_REFUSAL missing code=MIGRATION_TLS_MATERIAL_MISSING
QUAL1246_MAT_REFUSAL malformed code=MIGRATION_TLS_MATERIAL_INVALID
QUAL1246_MAT_REFUSAL wrong_ca code=MIGRATION_TLS_TRUST_MISMATCH
QUAL1246_MAT_REFUSAL wrong_ip_san code=MIGRATION_TLS_TRUST_MISMATCH
QUAL1246_SNAPSHOT_PUBLIC_DIGEST source ca-cert.pem:fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1;client-cert.pem:73c961681d4d12c801158453e765e421fda3ca9de0617a778d53c8207909711d;
QUAL1246_SNAPSHOT_PUBLIC_DIGEST destination ca-cert.pem:fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1;server-cert.pem:88c39051a4451c1e234db18b5e0331b722b7c1cc1bf02c16f65f9048d75f9ce3;
QUAL1246_RECEIVER_READY url=tcp:127.0.0.1:49188
QUAL1246_TCPDUMP_START label=shared pid=2665486 filter=tcp port 49188 path=/tmp/opencode/qual-1246/shared/shared-migration.pcap
QUAL1246_ROTATION_INFLIGHT frozen_role=destination pid=2665471 send_finished_before_freeze=false
QUAL1246_ROTATION_SNAPSHOT pinned_unchanged=true old_identity_dir_exists=false new_snapshot_public_digest=ca-cert.pem:fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1;client-cert.pem:a6b87ea80d735be1e5a59a3b119be1636add3dfc356488a6b7d5ecc214765399; new_still_present=true send_finished_mid_rotation=false old_identity_cert_sha=73c961681d4d12c801158453e765e421fda3ca9de0617a778d53c8207909711d
QUAL1246_TCPDUMP_STOP label=shared status=exit status: 0 path=/tmp/opencode/qual-1246/shared/shared-migration.pcap bytes=Some(1082675329) packets_line=Some("45157 packets captured")
QUAL1246_SHARED_SEND_RESULT ok=true err=None
QUAL1246_SHARED_RECV_RESULT ok=true err=None
QUAL1246_SHARED_MIGRATION_MS 3286
QUAL1246_SHARED_SOURCE_AFTER info_ok=false info=Err(Io { path: "/tmp/opencode/qual-1246/shared/runtime-src/vms/q1246shared/vm.sock", source: Os { code: 2, kind: NotFound, message: "No such file or directory" } })
QUAL1246_SHARED_DEST_AFTER state=Running
QUAL1246_SHARED_CANARY post_seq=2 post_sha256=2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed pre_sha256=2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed same_sha=true boot_same=true pid_same=true guest_rss_kb=277480
QUAL1246_CLEANUP source_exists=false new_exists=false dest_exists=false
QUAL1246_ORPHAN_SWEEP removed=1 orphan_exists=false active_exists=true live_exists=true ambiguous_symlink_retained=true
QUAL1246_SHARED_DONE
```

- Both source and destination adapters launched the real CH binary through a
  `cloud-hypervisor` wrapper that adds only `--seccomp false` for this
  diagnostic run. Shared raw root/result disks were visible to both VMMs.
- Preflight/refusal matrix ran live on the source and destination adapters
  while the source guest was `Running` and the destination standby was
  `Created`; see §5.
- Rotation during an in-flight transfer: with `connections=2`, the harness
  waited until the sender had established a TCP connection, then sent
  `SIGSTOP` to the destination CH PID, materialized a new generation-B source
  snapshot (new client cert serial `genB-client`), pruned generation A's
  identity directory, verified the pinned migration snapshot's public digest
  was unchanged and the new snapshot was present, and sent `SIGCONT`. The
  transfer then completed. This is live adapter/identity-layout rotation, not
  the CP rotation RPC. The capture showed **3** TCP connections on port 49188
  for `connections=2` (one 81,973-byte payload flow and two ~537.6–541.3 MB
  payload flows), all carrying TLS records.
- Result: send and receive returned `Ok`, migration duration 3,286 ms
  (descriptive single run, includes the temporary destination freeze);
  destination reached `Running`; source `vm_info` returned NotFound because
  the source CH exited on successful migration. Post-migration canary
  heartbeat matched pre-migration SHA-256/boot_id/guest pid. Production
  cleanup removed both source snapshots (old and new) and the destination
  snapshot; live orphan sweep removed exactly the synthetic orphan, retained
  active/live snapshots and an ambiguous symlink, and reported exact counts;
  see §6.

### 4.2 Local `local_precopy` adapter simulation (diagnostic `--seccomp false`)

**Run command:**
```bash
cd /tmp/opencode/chv-1246-qual
CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target \
  timeout 1200 cargo test --release -p chv-agent-core \
  --test qual_live_1246_tmp -- --ignored --nocapture qual_live_1246_local_precopy_tls \
  2>&1 | tee /tmp/opencode/qual-1246/local-diag-run.log
```

Key observed markers:
```text
QUAL1246_CH_DIAGNOSTIC_MODE seccomp=disabled reason=production-default-seccomp-SIGSYS-open src_wrapper=/tmp/opencode/qual-1246/local/src-bin/cloud-hypervisor dst_wrapper=/tmp/opencode/qual-1246/local/dst-bin/cloud-hypervisor
QUAL1246_LOCAL_CA1_SHA256 b4dbbfcb640fae83ee2b8c0d7fd17ee62cea73279c86633c883b002f2ab46961
QUAL1246_LOCAL_CA2_SHA256 c735a4a888c9febe2209075e12e765bea9e85fa1181a02eefc0a59852f6c0b4c
QUAL1246_LOCAL_READY boot_ms=23791 boot_id=b8956887-7b60-491e-ae34-ba4aa7e2ed37 pid=995 size=268435456 sha256=2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed rss_kb=277424
QUAL1246_SNAPSHOT_PUBLIC_DIGEST mismatch_source ca-cert.pem:19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd;client-cert.pem:97d8a142a8a33caf66f0ac0ccac665d8bf10e111444d2e52dfca8fd47f8f81db;
QUAL1246_SNAPSHOT_PUBLIC_DIGEST mismatch_destination ca-cert.pem:7a78c0fea60288384857cd7d8352c89ff502008be56d774588ff690eadf94ac2;server-cert.pem:72d222cba29e1d8b3328e5a33fc0d85a6ea45462b4b95a8798abe3b736ba3e41;
QUAL1246_MISMATCH_SRC_PRE_STDERR_FILTERED lines=0
QUAL1246_MISMATCH_DST_PRE_STDERR_FILTERED lines=0
QUAL1246_TCPDUMP_START label=local pid=2666001 filter=tcp port 49189 or tcp port 49190 path=/tmp/opencode/qual-1246/local/local-migration.pcap
QUAL1246_RECEIVER_READY url=tcp:127.0.0.1:49189
QUAL1246_MISMATCH_SEND_MS 202 result_ok=false error=Some("Precondition code=MIGRATION_TLS_HANDSHAKE_FAILED reason=TLS handshake failed before cutover for vm q1246local (migration_id=mig-local-mismatch operation_id=qual-mismatch-send role=source stage=tls_handshake peer=tcp:127.0.0.1:49189 classification=unknown_ca); source-running proof observed via vm.counters")
QUAL1246_MISMATCH_RECV_RESULT ok=false error=Some("MigrationTlsHandshakeFailed vm_id=q1246local classification=tls_error reason=role=destination stage=tls_handshake peer=tcp:127.0.0.1:49189 migration_id=mig-local-mismatch operation_id=qual-recv classification=tls_error diagnostic=[\"Error from API\",\"Error receiving migration\",\"Failed to receive migratable component snapshot\",\"Failed to accept TLS migration connection\",\"Error setting up a TLS-encrypted connection\",\"Rustls protocol IO error\",\"received fatal alert: UnknownCA\"]")
QUAL1246_MISMATCH_SOURCE_AFTER state=Running counters_ok=true
QUAL1246_MISMATCH_GUEST_ALIVE seq=3 sha_same=true pid=995
QUAL1246_MISMATCH_SRC_POST_STDERR_FILTERED lines=1
QUAL1246_MISMATCH_SRC_POST_STDERR_LINE cloud-hypervisor:  25.368862s: <vmm> ERROR:vmm/src/lib.rs:2035 -- Migration failed: Failed to send migratable component snapshot: Error creating TLS migration stream: Error setting up a TLS-encrypted connection: Rustls protocol IO error: invalid peer certificate: UnknownIssuer
QUAL1246_MISMATCH_DST_POST_STDERR_FILTERED lines=0
QUAL1246_MISMATCH_DEST_STATE_AFTER_FAIL state=Some("Created")
QUAL1246_MISMATCH_DEST_CLEANUP vm_dir_exists=true
QUAL1246_LOCAL_PAUSED state=Paused ms=1
QUAL1246_LOCAL_DISK_COPY_MS 2137 dst_result_sha=a8156431467848d43064a0fe7d7f9c0eab53174a075f4f748e0d0c5ea9e66a79 src_result_sha=a8156431467848d43064a0fe7d7f9c0eab53174a075f4f748e0d0c5ea9e66a79
QUAL1246_SNAPSHOT_PUBLIC_DIGEST local_source ca-cert.pem:19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd;client-cert.pem:97d8a142a8a33caf66f0ac0ccac665d8bf10e111444d2e52dfca8fd47f8f81db;
QUAL1246_SNAPSHOT_PUBLIC_DIGEST local_destination ca-cert.pem:19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd;server-cert.pem:255124823f106afd74d4a02ab134506931806bc49c277afceecbe4fef4485bdb;
QUAL1246_RECEIVER_READY url=tcp:127.0.0.1:49190
QUAL1246_TCPDUMP_STOP label=local status=exit status: 0 path=/tmp/opencode/qual-1246/local/local-migration.pcap bytes=Some(1079301642) packets_line=Some("49195 packets captured")
QUAL1246_LOCAL_SEND_RESULT ok=true error=None
QUAL1246_LOCAL_RECV_RESULT ok=true error=None
QUAL1246_LOCAL_MIGRATION_MS 2548
QUAL1246_LOCAL_SOURCE_AFTER info_ok=false state=Err(Io { path: "/tmp/opencode/qual-1246/local/runtime-src/vms/q1246local/vm.sock", source: Os { code: 2, kind: NotFound, message: "No such file or directory" } })
QUAL1246_LOCAL_DEST_AFTER_RECV state=Paused
QUAL1246_LOCAL_DEST_AFTER state=Running
QUAL1246_LOCAL_CANARY post_dst_seq=4 post_dst_sha256=2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed pre_sha256=2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed same_sha=true boot_same=true pid_same=true guest_rss_kb=277552 src_shared_result_max_seq=3 dst_result_sha=e463142040967261ac84e42e4ee568f4e359c7457a30e02fa8d413aae6a93472
QUAL1246_LOCAL_CLEANUP src_exists=false dst_exists=false
QUAL1246_LOCAL_DONE
```

- **Mismatched-CA handshake failure (port 49189):** source used CA1 material
  and destination used certified material from a different CA2; both source and
  destination adapters used real CH with `--seccomp false`. The source failed
  in 202 ms with typed/attributable `MIGRATION_TLS_HANDSHAKE_FAILED ... stage=tls_handshake peer=tcp:127.0.0.1:49189 classification=unknown_ca; source-running proof observed via vm.counters`.
  Source `vm_info` stayed `Running`, `vm_counters` stayed available, and a new
  guest heartbeat (`seq` increased, same canary SHA-256, same guest pid)
  confirmed the source guest kept running/resumable. Destination returned
  `MigrationTlsHandshakeFailed ... classification=tls_error ... diagnostic=[..., "Rustls protocol IO error", "received fatal alert: UnknownCA"]`
  and remained standby `Created`, not claiming success. Source CH stderr
  contained the attributable line:
  `Migration failed: Failed to send migratable component snapshot: Error creating TLS migration stream: Error setting up a TLS-encrypted connection: Rustls protocol IO error: invalid peer certificate: UnknownIssuer`.
  Destination CH stderr itself had no new diagnostic line; the attributable
  `UnknownCA` came from the CH HTTP API error body surfaced by the adapter.
  The harness then explicitly stopped/deleted the failed destination standby
  and cleaned both TLS snapshots with production cleanup functions (adapter-
  level cleanup, not CP worker cleanup; runtime worker-owned cleanup is covered
  by automated tests).
- **Pause-first disk+memory migration (port 49190):** after the mismatch leg,
  the harness paused the source (`1 ms` observation), copied raw root/result
  disks at the pause point (2,137 ms), configured destination-private disks
  via an `unshare --mount` wrapper that bind-mounts those files over the shared
  visible paths, materialized matching-CA P-256 snapshots, started a new
  destination standby/receiver, and ran `send_migration`/`receive_migration`
  with `tls_dir`. Both returned `Ok` in 2,548 ms (descriptive). Destination
  `vm_info` after receive was `Paused`; adapter `resume_vm` moved it to
  `Running`. Post-migration canary heartbeat on the destination result disk
  (`seq` advanced, same SHA-256/boot_id/guest pid, RSS reported) confirmed guest
  memory canary integrity. This is an adapter-level simulation of pause-first
  `local_precopy`; no stord disk migration or CP orchestration was exercised.

### 4.3 Same-node `unix:` unchanged (production default seccomp)

**Run command:**
```bash
cd /tmp/opencode/chv-1246-qual
CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target \
  timeout 900 cargo test --release -p chv-agent-core \
  --test qual_live_1246_tmp -- --ignored --nocapture qual_live_1246_unix_unchanged \
  2>&1 | tee /tmp/opencode/qual-1246/unix-run.log
```

Key observed markers:
```text
QUAL1246_UNIX_READY boot_ms=24557 boot_id=7397aca3-e48b-4b86-89b4-9640f4941ee4 pid=998 sha256=b1789d5ad9110482409e186048312ca8a8e97e57c39828297abc41c6503dd9dd
QUAL1246_REFUSAL unix_with_tls_dir code=MIGRATION_TLS_MATERIAL_INVALID expected=MIGRATION_TLS_MATERIAL_INVALID reason=unix migration for role source must not carry tls_dir (Cloud Hypervisor rejects tls_dir with unix:)
QUAL1246_REFUSAL_STATE unix_with_tls_dir before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_RECEIVER_READY url=unix:/tmp/opencode/qual-1246/unix/mig.sock
QUAL1246_UNIX_SEND_RESULT ok=true error=None
QUAL1246_UNIX_RECV_RESULT ok=true error=None
QUAL1246_UNIX_MIGRATION_MS 605
QUAL1246_UNIX_DEST_AFTER state=Running
QUAL1246_UNIX_CANARY post_seq=2 same_sha=true boot_same=true pid_same=true
QUAL1246_UNIX_DONE
```

This scenario used the real CH binary with production-default seccomp (no
wrapper). The source adapter refused `unix:` plus `tls_dir` before HTTP with
`MIGRATION_TLS_MATERIAL_INVALID` while the VM stayed `Running` and counters
remained available; the ordinary `unix:` migration then succeeded in 605 ms,
destination reached `Running`, the canary matched, and no `migration-tls`
directory was created under the source runtime. Same-host adapter-level scope.

## 5. Preflight, refusal, and materialization evidence

### 5.1 Live adapter pre-HTTP refusals

In the shared run, all of these returned their typed precondition codes with
the source VM staying `Running` (or destination standby staying `Created`),
counters intact, and no CH stderr growth through the structural refusals
(`QUAL1246_REFUSAL_NO_HTTP src_stderr_bytes_before=145 after_structural=145`):

- source: missing `tls_dir` (present VM and pre-socket-lookup variant),
  malformed PEM, extra/wrong role file, wrong file mode, `unix:` with `tls_dir`,
  unsupported URL scheme;
- destination: missing `tls_dir` (present standby and pre-socket-lookup
  variant).

Excerpt:
```text
QUAL1246_REFUSAL missing_tls_dir_live code=MIGRATION_TLS_MATERIAL_MISSING expected=MIGRATION_TLS_MATERIAL_MISSING reason=tcp migration for role source requires an agent-materialized tls_dir (ADR-056); plaintext tcp fallback is forbidden
QUAL1246_REFUSAL_STATE missing_tls_dir_live before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_REFUSAL missing_tls_dir_pre_socket_lookup code=MIGRATION_TLS_MATERIAL_MISSING expected=MIGRATION_TLS_MATERIAL_MISSING reason=tcp migration for role source requires an agent-materialized tls_dir (ADR-056); plaintext tcp fallback is forbidden
QUAL1246_REFUSAL_STATE missing_tls_dir_pre_socket_lookup before=None after=None counters_ok=false
QUAL1246_REFUSAL malformed_pem code=MIGRATION_TLS_MATERIAL_INVALID expected=MIGRATION_TLS_MATERIAL_INVALID reason=migration TLS file /tmp/opencode/qual-1246/shared/invalid-tls/ca-cert.pem does not contain a certificate PEM block
QUAL1246_REFUSAL_STATE malformed_pem before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_REFUSAL extra_or_wrong_role_file code=MIGRATION_TLS_MATERIAL_INVALID expected=MIGRATION_TLS_MATERIAL_INVALID reason=migration tls_dir /tmp/opencode/qual-1246/shared/extra-file-tls must contain exactly {"ca-cert.pem", "client-cert.pem", "client-key.pem"}, found {"ca-cert.pem", "client-cert.pem", "client-key.pem", "server-cert.pem"}
QUAL1246_REFUSAL_STATE extra_or_wrong_role_file before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_REFUSAL wrong_file_mode code=MIGRATION_TLS_MATERIAL_INVALID expected=MIGRATION_TLS_MATERIAL_INVALID reason=migration TLS file /tmp/opencode/qual-1246/shared/wrong-mode-tls/ca-cert.pem must have mode 0600 (found 0644)
QUAL1246_REFUSAL_STATE wrong_file_mode before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_REFUSAL unix_with_tls_dir code=MIGRATION_TLS_MATERIAL_INVALID expected=MIGRATION_TLS_MATERIAL_INVALID reason=unix migration for role source must not carry tls_dir (Cloud Hypervisor rejects tls_dir with unix:)
QUAL1246_REFUSAL_STATE unix_with_tls_dir before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_REFUSAL unsupported_scheme code=MIGRATION_TLS_UNSUPPORTED expected=MIGRATION_TLS_UNSUPPORTED reason=unsupported migration URL scheme for role source: ADR-056 supports only tcp: with TLS and same-node unix:
QUAL1246_REFUSAL_STATE unsupported_scheme before=Some("Running") after=Some("Running") counters_ok=true
QUAL1246_RECV_REFUSAL dest_missing_tls_dir code=MIGRATION_TLS_MATERIAL_MISSING expected=MIGRATION_TLS_MATERIAL_MISSING reason=tcp migration for role destination requires an agent-materialized tls_dir (ADR-056); plaintext tcp fallback is forbidden
QUAL1246_RECV_REFUSAL_STATE dest_missing_tls_dir before=Some("Created") after=Some("Created")
QUAL1246_RECV_REFUSAL dest_missing_tls_dir_pre_socket_lookup code=MIGRATION_TLS_MATERIAL_MISSING expected=MIGRATION_TLS_MATERIAL_MISSING reason=tcp migration for role destination requires an agent-materialized tls_dir (ADR-056); plaintext tcp fallback is forbidden
QUAL1246_RECV_REFUSAL_STATE dest_missing_tls_dir_pre_socket_lookup before=None after=None
QUAL1246_REFUSAL_NO_HTTP src_stderr_bytes_before=145 after_structural=145
```

**Expired-material adapter boundary observed:** a hand-crafted structurally
valid role directory containing an expired client cert/key and CA passed the
adapter's structural `validate_materialized_tls_dir` check (which deliberately
does not parse certificates/expiry) and reached CH HTTP. With no receiver
listening on the probe port, CH returned ECONNREFUSED and the adapter returned
`MigrationSourceResumed`; source stayed `Running` and counters remained
available. This is recorded as an **adapter-level observation/gap** (whether
the adapter must independently reject structurally valid expired snapshots is
a design decision); production materialization/CP/runtime layers do refuse
expired material, proven live for materialization and by automated tests for
CP/runtime below.

### 5.2 Live production materialization refusals

Host-side production `materialize_migration_tls` calls (live, root runtime
filesystem) returned:
```text
QUAL1246_MAT_REFUSAL expired code=MIGRATION_TLS_MATERIAL_EXPIRED
QUAL1246_MAT_REFUSAL missing code=MIGRATION_TLS_MATERIAL_MISSING
QUAL1246_MAT_REFUSAL malformed code=MIGRATION_TLS_MATERIAL_INVALID
QUAL1246_MAT_REFUSAL wrong_ca code=MIGRATION_TLS_TRUST_MISMATCH
QUAL1246_MAT_REFUSAL wrong_ip_san code=MIGRATION_TLS_TRUST_MISMATCH
```

### 5.3 CP orchestration preflight-before-journaling (automated, not live)

No live CP/agent stack was run. Automated tests cover both `shared` and
`local_precopy` Tcp paths, typed refusal codes, no migration row/journal/
`migration_intent`/standby side effects, VM untouched, and capability/
material/window/trust/revocation/generation/tampering cases; see §7 for the
commands/results actually run in this lane. Those results are automated
evidence only and do not substitute for live CP orchestration evidence.

## 6. Packet-capture analysis and confinement/cleanup

### 6.1 Capture metadata and TLS findings

Capture command form: `/usr/bin/tcpdump -i lo -n -s 0 -U -w <pcap> "<filter>"`
started before send and stopped with `SIGINT` after transfer completion (plus
1 s drain wait); no packets dropped by kernel. `analyze_pcap.py` reassembled
both TCP directions per connection, parsed every TLS record header/body,
counted TLS content types and handshake types, extracted ClientHello/
ServerHello metadata, and searched all reassembled plaintext payload bytes for
the full canary marker and its prefix. Results:

**Shared capture (`shared/shared-migration.pcap`, port 49188):**
1,082,675,329 bytes; 45,157 packets captured (`90,314` received by filter, `0`
dropped by kernel); 0 truncated packets; 0 non-IPv4/TCP frames; 1,078,972,371
total payload bytes; canary hits `0`, prefix hits `0`. The parser orders the
two endpoints lexicographically (`a` = endpoint with the lower-numbered port,
`b` = the other endpoint; direction labels below are derived from actual
packet direction).

| Connection | Direction | Data packets | Payload bytes | TLS records | TLS record types | Handshake/version |
|------------|-----------|--------------|---------------|-------------|------------------|-------------------|
| `49188<->51288` | a->b (server->client) | 6 | 1,058 | 8 | 6 app_data, 1 CCS, 1 handshake | ServerHello TLS 1.3 (`selected_version=0304`), cipher `1302` |
| `49188<->51288` | b->a (client->server) | 9 | 81,973 | 13 | 11 app_data, 1 CCS, 1 handshake | ClientHello offers TLS 1.3 `0304`, suites `1302/1301/1303`, no SNI |
| `49188<->51292` | a->b | 11 | 1,246 | 13 | 11 app_data, 1 CCS, 1 handshake | ServerHello `0304`/`1302` |
| `49188<->51292` | b->a | 15,294 | 541,293,732 | 33,490 | 33,488 app_data, 1 CCS, 1 handshake | ClientHello offers TLS 1.3 `0304`, suites `1302/1301/1303`, no SNI |
| `49188<->51300` | a->b | 10 | 1,209 | 12 | 10 app_data, 1 CCS, 1 handshake | ServerHello `0304`/`1302` |
| `49188<->51300` | b->a | 14,893 | 537,593,153 | 32,788 | 32,786 app_data, 1 CCS, 1 handshake | ClientHello offers TLS 1.3 `0304`, suites `1302/1301/1303`, no SNI |

**Local capture (`local/local-migration.pcap`, ports 49189 and 49190):**
1,079,301,642 bytes; 49,195 packets captured (`98,390` received by filter, `0`
dropped by kernel); 0 truncated packets; 0 non-IPv4/TCP frames; 1,075,267,596
total payload bytes; canary hits `0`, prefix hits `0`.

| Connection | Direction | Data packets | Payload bytes | TLS records | TLS record types | Handshake/version |
|------------|-----------|--------------|---------------|-------------|------------------|-------------------|
| `49189<->43030` (mismatch) | client->server | 2 | 228 | 3 | 1 app_data, 1 CCS, 1 handshake | ClientHello offers TLS 1.3 `0304`, suites `1302/1301/1303`, no SNI |
| `49189<->43030` (mismatch) | server->client | 1 | 739 | 3 | 1 app_data, 1 CCS, 1 handshake | ServerHello `0304`/`1302`; connection closed without migration data |
| `49190<->55542` (success) | server->client (a->b) | 7 | 1,112 | 9 | 7 app_data, 1 CCS, 1 handshake | ServerHello 1.3 `0304`/`1302` |
| `49190<->55542` (success) | client->server (b->a) | 32,778 | 1,075,265,517 | 65,551 | 65,549 app_data, 1 CCS, 1 handshake | ClientHello offers TLS 1.3 `0304`, suites `1302/1301/1303`, no SNI |

**Default-seccomp failure capture (`archive-default-seccomp-shared/shared-migration.pcap`):**
532 bytes; 6 packets captured (`12` received by filter, `0` dropped); 0 payload
bytes; only TCP SYN/SYN-ACK/ACK/FIN control packets (three packets each way),
no TLS records and no ClientHello.

- All captured payload bytes parsed as valid TLS records with zero unparsed
  bytes, zero invalid records, zero reassembly gaps/duplicates. Every
  connection began with a TLS ClientHello offering TLS 1.3
  (`supported_versions=0304`, legacy `0303`, cipher suites
  `1302/1301/1303`, empty SNI for IP-literal destination) and received a TLS 1.3
  ServerHello selecting `0304` / `1302` (TLS_AES_256_GCM_SHA384). No TLS
  `alert` content-type record was visible in the successful captures; in the
  mismatch capture the rejection reason is encrypted/unavailable at record-level
  and was obtained from CH stderr/API diagnostics.
- **Plaintext canary search: 0 hits** for the full marker and 0 hits for
  `CHV1246_MIGRATION_CANARY` in both shared and local captures (total payload
  > 1 GiB per run). Note: without TLS session keys we did not decrypt
  application data; the confidentiality observation rests on observed TLS 1.3
  handshake/record framing and absence of plaintext canary bytes in all
  captured payloads, with a resident guest-memory canary verified before/after.
- The local mismatch-CA connection on port 49189 carried only 967 bytes
  (228 client-to-server, 739 server-to-client; 3 TLS records each way) before
  close, consistent with failure during handshake before any memory transfer;
  port 49190 then carried the successful 1,075,266,629-byte local migration.
- Topology limitation: captures are on loopback on one host, not through an
  operator tunnel or remote segment; they still show the migration port stream
  at a point where plaintext would be visible, and all captured payloads are
  TLS-framed. No plaintext control run was attempted (ADR-056 forbids plaintext
  `tcp:` fallback).

### 6.2 Confinement, cleanup, and orphan sweep

Live snapshot summaries from production materialization:
```text
QUAL1246_SNAPSHOT source dir=/tmp/opencode/qual-1246/shared/runtime-src/migration-tls/q1246shared/mig-shared-1/source mode=700 uid=0 nlink=2
QUAL1246_SNAPSHOT_FILE source name=ca-cert.pem mode=600 uid=0 nlink=1 bytes=558 sha256=fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1
QUAL1246_SNAPSHOT_FILE source name=client-cert.pem mode=600 uid=0 nlink=1 bytes=518 sha256=73c961681d4d12c801158453e765e421fda3ca9de0617a778d53c8207909711d
QUAL1246_SNAPSHOT_FILE source name=client-key.pem mode=600 uid=0 nlink=1 bytes=241 sha256=<private-key-not-recorded>
QUAL1246_SNAPSHOT destination dir=/tmp/opencode/qual-1246/shared/runtime-dst/migration-tls/q1246shared/mig-shared-1/destination mode=700 uid=0 nlink=2
QUAL1246_SNAPSHOT_FILE destination name=ca-cert.pem mode=600 uid=0 nlink=1 bytes=558 sha256=fc002d11fe17f4f363c9ba418557ae7c85aa99e7649ddbb53849ca8c7741f2c1
QUAL1246_SNAPSHOT_FILE destination name=server-cert.pem mode=600 uid=0 nlink=1 bytes=526 sha256=88c39051a4451c1e234db18b5e0331b722b7c1cc1bf02c16f65f9048d75f9ce3
QUAL1246_SNAPSHOT_FILE destination name=server-key.pem mode=600 uid=0 nlink=1 bytes=241 sha256=<private-key-not-recorded>
QUAL1246_SNAPSHOT mismatch_source dir=/tmp/opencode/qual-1246/local/runtime-src/migration-tls/q1246local/mig-local-mismatch/source mode=700 uid=0 nlink=2
QUAL1246_SNAPSHOT_FILE mismatch_source name=ca-cert.pem mode=600 uid=0 nlink=1 bytes=574 sha256=19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd
QUAL1246_SNAPSHOT_FILE mismatch_source name=client-cert.pem mode=600 uid=0 nlink=1 bytes=534 sha256=97d8a142a8a33caf66f0ac0ccac665d8bf10e111444d2e52dfca8fd47f8f81db
QUAL1246_SNAPSHOT_FILE mismatch_source name=client-key.pem mode=600 uid=0 nlink=1 bytes=241 sha256=<private-key-not-recorded>
QUAL1246_SNAPSHOT mismatch_destination dir=/tmp/opencode/qual-1246/local/runtime-dst/migration-tls/q1246local/mig-local-mismatch/destination mode=700 uid=0 nlink=2
QUAL1246_SNAPSHOT_FILE mismatch_destination name=ca-cert.pem mode=600 uid=0 nlink=1 bytes=570 sha256=7a78c0fea60288384857cd7d8352c89ff502008be56d774588ff690eadf94ac2
QUAL1246_SNAPSHOT_FILE mismatch_destination name=server-cert.pem mode=600 uid=0 nlink=1 bytes=542 sha256=72d222cba29e1d8b3328e5a33fc0d85a6ea45462b4b95a8798abe3b736ba3e41
QUAL1246_SNAPSHOT_FILE mismatch_destination name=server-key.pem mode=600 uid=0 nlink=1 bytes=241 sha256=<private-key-not-recorded>
QUAL1246_SNAPSHOT local_source dir=/tmp/opencode/qual-1246/local/runtime-src/migration-tls/q1246local/mig-local-1/source mode=700 uid=0 nlink=2
QUAL1246_SNAPSHOT_FILE local_source name=ca-cert.pem mode=600 uid=0 nlink=1 bytes=574 sha256=19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd
QUAL1246_SNAPSHOT_FILE local_source name=client-cert.pem mode=600 uid=0 nlink=1 bytes=534 sha256=97d8a142a8a33caf66f0ac0ccac665d8bf10e111444d2e52dfca8fd47f8f81db
QUAL1246_SNAPSHOT_FILE local_source name=client-key.pem mode=600 uid=0 nlink=1 bytes=241 sha256=<private-key-not-recorded>
QUAL1246_SNAPSHOT local_destination dir=/tmp/opencode/qual-1246/local/runtime-dst/migration-tls/q1246local/mig-local-1/destination mode=700 uid=0 nlink=2
QUAL1246_SNAPSHOT_FILE local_destination name=ca-cert.pem mode=600 uid=0 nlink=1 bytes=574 sha256=19d7b74fb075d7db7168550f1061ac0a03aefff226959773d4eb77db13948cdd
QUAL1246_SNAPSHOT_FILE local_destination name=server-cert.pem mode=600 uid=0 nlink=1 bytes=542 sha256=255124823f106afd74d4a02ab134506931806bc49c277afceecbe4fef4485bdb
QUAL1246_SNAPSHOT_FILE local_destination name=server-key.pem mode=600 uid=0 nlink=1 bytes=241 sha256=<private-key-not-recorded>
QUAL1246_CLEANUP source_exists=false new_exists=false dest_exists=false
QUAL1246_ORPHAN_SWEEP removed=1 orphan_exists=false active_exists=true live_exists=true ambiguous_symlink_retained=true
QUAL1246_MISMATCH_DEST_CLEANUP vm_dir_exists=true
QUAL1246_LOCAL_CLEANUP src_exists=false dst_exists=false
```

- Snapshot role directories were mode `0700`, uid 0, `nlink=2`; files were
  regular mode `0600`, uid 0, `nlink=1`; public cert/CA SHA-256 values were
  recorded and private-key hashes were not recorded. Cleanup via production
  `cleanup_materialized_migration_tls` removed source old/new and destination
  snapshots (asserted non-existent). The live orphan sweep
  (`sweep_orphaned_migration_tls`) removed exactly 1 synthetic orphan, kept
  active/live transfer snapshots and retained an ambiguous symlink entry;
  cleanup removed the remaining synthetic snapshots afterward.
- Under diagnostic `--seccomp false`, the root CH VMM traversed `0700` dirs and
  read `0600` files successfully (migrations completed). Under production
  default seccomp, it died on `open` before reading them (§1.1). Non-root
  VMM-user traversal was not exercised live; production materialization
  permission/ownership/symlink/hardlink/traversal tests are automated below.
- Adapter `delete_vm` after the failed mismatch standby returned `Ok`; the VM
  runtime directory itself remains by design (the adapter removes its socket/
  pid/config artifacts; storage/authority owns the directory), while TLS
  snapshots were explicitly cleaned by the harness. Automated runtime tests
  cover worker-owned destination snapshot cleanup/park semantics.

## 7. Automated tests run in this lane (not live evidence)

Commands used the same release target (`CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target`):
```bash
cargo test --release -p chv-agent-core migration_tls_material::tests::
cargo test --release -p chv-agent-runtime-ch --test migration_core_runtime_test \
  -- --test-threads=1 --exact source_dispatch_tls_refusal_matrix_is_typed_and_effect_free \
  destination_dispatch_tls_refusal_matrix_is_typed_and_effect_free \
  migration_without_tls_materializer_fails_closed_on_both_roles \
  source_dispatch_recheck_refuses_removed_or_changed_material_before_intent \
  destination_dispatch_recheck_refuses_changed_material_before_standby \
  source_inflight_multi_connection_snapshot_is_isolated_from_new_generation \
  source_tls_handshake_failure_rolls_back_durably_and_stays_resumable \
  source_tls_handshake_persistence_failure_keeps_fence_and_is_replay_safe \
  destination_tls_config_validation_failure_refuses_typed_before_receiver_ready \
  destination_tls_handshake_failure_cleans_snapshot_after_worker_but_parks_record \
  expired_material_after_preflight_refuses_without_resume_or_retry
cargo test --release -p chv-agent-runtime-ch --lib migration_tls_
cargo test --release -p chv-controlplane-service --lib -- --test-threads=1 \
  tests::test_lifecycle_migrate_vm_refuses_tls_preflight_before_journaling \
  tests::test_lifecycle_migrate_vm_tcp_without_migration_ca_refuses_missing_material \
  tests::test_lifecycle_migrate_vm_unix_local_precopy_skips_migration_tls_material \
  migration_tls::tests::preflight_refusal_matrix_covers_capability_material_window_trust_and_revocation \
  migration_tls::tests::preflight_fails_closed_when_reported_metadata_differs_from_issued_record \
  migration_tls::tests::preflight_supports_prior_still_valid_generation_but_rejects_revoked_or_unissued \
  migration_tls::tests::preflight_requires_non_empty_safe_agent_generation
```

Observed results (full log `/tmp/opencode/qual-1246/automated-tests.log`, sha256
`31cd65b3ac8b44a37de8de07c9bb6661e273f7ee2ff1e49f7829cb24c1a0fe02`):
```text
migration_tls_material::tests:: — test result: ok. 15 passed; 0 failed; 0 ignored; 1078 filtered out; finished in 0.18s
migration_core_runtime_test (11 selected exact tests) — test result: ok. 11 passed; 0 failed; 0 ignored; 72 filtered out; finished in 0.72s
chv-agent-runtime-ch --lib migration_tls_ — test result: ok. 5 passed; 0 failed; 0 ignored; 534 filtered out; finished in 0.62s
chv-controlplane-service --lib (7 selected tests) — test result: ok. 7 passed; 0 failed; 0 ignored; 1683 filtered out; finished in 3.35s
```

These tests are automated unit/integration evidence only. They do not prove
live CH behavior or CP orchestration, do not close the live gaps below, and are
not a substitute for production-default qualification.

## 8. ADR-056 §11/§12 pass-fail-gap summary

| Item | Live observation (label) | Result / gap |
|------|--------------------------|--------------|
| CH v53 default-seccomp TLS file access (§12.7) | default launch; SIGSYS syscall 2 `open` on `migration-worker`, source VMM killed, receive EOF failure | **FAIL / BLOCKER**; production-default qualification impossible until fixed/re-qualified |
| Shared `tcp:` TLS success, canary, capture | adapter-level, diagnostic `--seccomp false`, loopback, P-256, 3 TLS connections, 0 plaintext canary hits | **PASS only diagnostic**; NOT production-default; no CP orchestration |
| Local `local_precopy` `tcp:` TLS success, canary, capture | adapter-level pause-first + manual disk copy/mount namespace, diagnostic `--seccomp false`, port 49190, 0 plaintext canary hits | **PASS only diagnostic**; NOT production-default/CP/stord |
| Adapter pre-HTTP refusal matrix | live source/dest structural/missing/malformed/mode/extra/role/unix/scheme refusals; VM untouched | **PASS live diagnostic/default-safe adapter checks**; expired structural snapshot reaches CH HTTP (`MigrationSourceResumed`) — **gap/observation** |
| CP preflight before journaling/intent (both modes, complete matrix) | automated only; no live CP | **Not live-qualified**; automated tests pass (§7) |
| Host materialization refusal (expired/missing/malformed/wrong CA/wrong IP SAN) | live root host-side production calls return typed codes | **PASS live (materialization only)** |
| Mismatched-CA handshake failure | live diagnostic `--seccomp false`; typed source `unknown_ca`, dest `UnknownCA`, source Running/counters/guest heartbeat, dest Created then deleted | **PASS only diagnostic**; destination worker cleanup/CP park automated only; dest stderr not attributable (HTTP API was) |
| Generation rotation in-flight | live diagnostic `--seccomp false`; destination SIGSTOP, gen B snapshot + gen A prune, pinned digest unchanged, send completes after CONT; 3 TLS flows | **PASS adapter/identity-layout simulation**; not CP rotation RPC; CP prior/revoked tests automated |
| Cleanup/confinement/orphan | live root `0700`/`0600` snapshots, production cleanup, sweep removed 1 orphan retaining active/live/ambiguous | **PASS live (root, `--seccomp false` CH access)**; non-root VMM user and default seccomp fail/untested; automated permission/symlink/hardlink/traversal tests pass |
| `unix:` unchanged / `unix:`+tls_dir refused | live with production-default seccomp; migration Ok, canary intact, no `migration-tls`; refusal typed | **PASS live same-host adapter-level** |
| Multi-connection TLS (`connections=2`) | live diagnostic; 3 TCP connections all TLS 1.3 handshakes/records | **PASS only diagnostic**; no fault/late-connection bypass path tested |
| §12.1 CH `tls_dir` file/config-vs-TLS error stages | role files accepted live under seccomp off; CHV rejects extra/missing/unix before CH; CH's own extra-file/missing-file/config-validation behavior not separately live-probed | **Partial**; CH config-validation exact status/stage and CH extra-file behavior gap |
| §12.2 IPv4 literal vs IP SAN | live success with `tcp:127.0.0.1` and IP SAN `127.0.0.1`; wrong IP SAN refused at host materialization | **Partial**; live CH rejection of wrong/missing IP SAN not separately run |
| §12.3 ECDSA P-256 PKCS#8/PEM chain acceptance | live P-256 CA/client/server rcgen material accepted under `--seccomp false`; mismatch CA rejected; constraints/EKU materialization automated | **Partial**; live wrong-EKU/constraint handshake rejection not separately run |
| §12.4 mismatch handshake stage/source restoration/destination diagnostics | live diagnostic; source stage/classification and Running/counters/guest proof; destination typed error/state Created; CH stderr/API diagnostics inspected without secrets | **PASS only diagnostic**; destination stderr had no line (API body did); no production-default proof |
| §12.5 all connections TLS / late paths | `connections=2` 3 TLS connections in capture; no plaintext | **Partial**; fault/data late-connection path coverage gap |
| §12.6 material retention through connections/worker termination | rotation/prune live completion with pinned snapshot; cleanup after return; runtime worker cleanup automated | **Partial**; exact CH read timing per connection not instrumented |
| §12.7 seccomp + VMM user 0700/0600 traversal | **default FAIL**; root + `--seccomp false` pass; non-root untested | **FAIL / BLOCKER** |
| §12.8 advertise_address issuance/rotation ordering | automated CP tests only | **Not live-qualified** |
| §12.9 rcgen CSR agent/CP interop | harness directly minted certs (P-256), not production CSR RPC; automated CP/agent tests | **Not live-qualified** |
| §12.10 upgrade/compat and `unix:` unaffected | `unix:` live pass; old/new peer compatibility automated only | **Partial / automated gap** |

## 9. High-risk disclosure

This lane concerns high-risk surfaces under `CONTRIBUTING.md` ("High-risk
changes"):

- **mTLS / authentication boundary:** dedicated migration CA, per-migration
  `0700`/`0600` snapshots, role cert/key files, TLS 1.3 handshake, CA mismatch
  rejection, and material lifecycle. Live diagnostics surfaced a blocking
  seccomp defect and are not production qualification.
- **VM lifecycle / migration data path:** real CH v53 `send-migration`/
  `receive-migration` over loopback `tcp:`, pause-first local simulation,
  destination resume, and source/destination state transitions. No production
  code was changed to make evidence pass; no encrypted-migration or support
  claim is made.
- **Privilege/permission model:** root host-side materialization/cleanup tested
  live; non-root VMM-user behavior remains unproven.
- **Isolation:** no D-CL7 isolation/downgrade proof was performed; loopback
  capture does not prove network isolation.

## 10. Remaining gaps / why #1246 stays open

1. **Required production code/integration fix: CH v53 default-seccomp TLS
   file access** (blocker). ADR-056 §12 requires fixing the implementation
   when its assumptions are false: the production
   `ProcessCloudHypervisorAdapter` launch shape must allow the
   `migration-worker` to open the migration TLS files under production-default
   seccomp (or the launch/seccomp policy must be corrected without weakening
   unrelated isolation). The diagnostic `--seccomp false` evidence above is
   diagnostic only and does not qualify production behavior; after the
   production fix, re-run production-default live qualification. #1246 stays
   open.
2. Live CP-orchestrated qualification (agent + CP preflight/journal/no-intent
   side effects, runtime dispatch recheck, actual CP rotation RPC, CSR issuance
   and advertise-address rotation ordering, upgrade compatibility) is not
   performed; only automated tests cover it.
3. Live local_precopy with actual stord disk transfer / CP orchestration is
   not performed; only the manual disk-copy mount-namespace adapter simulation
   is recorded.
4. Adapter structural validation does not reject expired snapshots; decide
   whether to strengthen adapter revalidation or document reliance on
   materialization/runtime tests, then re-check.
5. Live CH-side config-validation error stage, CH extra-file behavior, wrong/
   missing IP SAN handshake rejection, wrong EKU/chain-constraint handshake
   rejection, fault/late-connection TLS coverage, and non-root VMM access
   remain unqualified gaps.
6. D-CL7 isolation proof, E09 qualification, and support-table changes remain
   out of scope.

## 11. Reproduction and archived artifacts

Live runs (temporary harness archived outside repo; removed before commit):
```bash
cd /tmp/opencode/chv-1246-qual
CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target \
  cargo test --release -p chv-agent-core --test qual_live_1246_tmp --no-run
# Default-seccomp baseline (expected to fail on pinned CH v53.0):
QUAL1246_DEFAULT_SECCOMP=1 CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target \
  timeout 300 cargo test --release -p chv-agent-core \
  --test qual_live_1246_tmp -- --ignored --nocapture qual_live_1246_shared_tls
for scen in qual_live_1246_shared_tls qual_live_1246_local_precopy_tls qual_live_1246_unix_unchanged; do
  CARGO_TARGET_DIR=/tmp/opencode/qual-1246/target \
    timeout 1200 cargo test --release -p chv-agent-core \
    --test qual_live_1246_tmp -- --ignored --nocapture "$scen"
done
python3 /tmp/opencode/qual-1246/analyze_pcap.py \
  /tmp/opencode/qual-1246/shared/shared-migration.pcap > /tmp/opencode/qual-1246/shared-pcap-analysis.json
python3 /tmp/opencode/qual-1246/analyze_pcap.py \
  /tmp/opencode/qual-1246/local/local-migration.pcap > /tmp/opencode/qual-1246/local-pcap-analysis.json
```
Captures and logs were preserved under `/tmp/opencode/qual-1246/` using the
relative paths listed in §2: `shared/` and `local/` workdirs and captures,
tcpdump stderr, analysis JSON, `shared-diag-run.log`/`local-diag-run.log`/
`unix-run.log`, `archive-default-seccomp-shared/` failure logs/capture/analysis,
harness copy, and `automated-tests.log`. No private keys or PEM blocks are
committed or included here; snapshot logs
record `<private-key-not-recorded>` for key files.

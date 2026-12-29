# D6-(b) Leg 04 — M4.6 scoped-migration re-qualification on patched Cloud Hypervisor v54.2 (r2)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (19:38:53–19:41:00 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323...`; stack built from clean baseline `59c4cd754003fd25b2c86e135587504847b32352`

## Verdict

**PASS** (`leg_rc=0`): **146 PASS / 0 FAIL / 0 WARN**, deploy and teardown
`errors=0 warnings=0`. The full two-stord mTLS migration matrix (positive Leg P
and negative/failure legs N1–N9) passed with fail-closed behavior throughout.
This leg covers the stord-layer migration contract with the CHV stack built
from clean `59c4cd75`; it does **not** boot a VM for migration and does **not**
substitute for the unrun L1c production-default live TLS migration
qualification.

## 1. Provenance and pin safety

- Pre-run namespace identity: candidate `cloud-hypervisor v54.2.0`
  `987a2323...`, `ch-remote v54.2.0` `474a0805...`, stack `chv-stord`
  `71080a96...`, `CANDIDATE_SHA` `55a4659c...`; firmware `dc2fc8f0...`;
  guest image `b1c9e511...`.
- The script also asserted `candidate identity: migration-relevant crates
  identical at 59c4cd75 and HEAD`.
- Execution command (private mount+net+pid namespace):

  ```bash
  unshare --mount --propagation private --net --pid --fork --mount-proc \
    /tmp/opencode/qual-1246-l1b-r2/launch.sh \
    bash /tmp/opencode/qual-1246-l1b-r2/m46-inner.sh
  ```

  Inner script sha256 `ffbd21b1...`; wrapper `92d6a092...`; launch
  `a66ea60c...`. It ran `./deploy.sh --binary-dir /var/lib/chv-qual/bin
  --exec ./m4.6-migration.sh`.
- Host pin remained v53.0 `448af3d4...` before/after; host guard diff only
  `captured_utc`; `namespace_processes_remaining=0`,
  `isolated_mounts_referenced=0`, worktree status 0.

## 2. Offline accommodation (grpcurl verified cache + curl shim)

Inside the isolated netns there is no network, so the script's official
grpcurl v1.9.3 download could not succeed over the network. No committed
script was changed. A pre-downloaded
`grpcurl_1.9.3_linux_x86_64.tar.gz` matching the checked-in
`scripts/integration/qual/assets/grpcurl_1.9.3_checksums.txt` (sha256
`a926b62a85787ccf73ef8736b3ae554f1242e39d92bb8767a79d6dd23b11d1d5`) was
staged in the private root `grpcurl-cache/`, and a namespace-local `curl`
shim (sha256 `84c503ec...`; served only the verified cache file) was placed on
`PATH`. The log records `grpcurl v1.9.3 checksum verified against the
checked-in release checksums` and `grpcurl v1.9.3`. Provisioning details are
in `archive/05-m46-migration-artifacts/m4.6-artifacts/grpcurl-provisioning.txt`.

## 3. Matrix results (146 PASS / 0 FAIL / 0 WARN)

Deploy/stack-up passed with real mTLS, core-managed authority, bootstrap
enrollment, node `TenantReady`/healthy, network `default`, image
`ubuntu-noble`, `CHV_ALLOW_INSECURE` not set (`errors=0 warnings=0`).

| Leg | Scope | Result |
|---|---|---|
| P | SRC + DST standalone stords → 4 GiB patterned volume seeded → mTLS migration → verified destination | PASS: SRC migration mTLS enabled/validated at startup and source-only; DST receiver listener bound on `127.0.0.1:51052` with mandatory client auth and CP migration authorization (not insecure bypass); deployed stord stayed migration-disabled. OpenVolume `m46vol1` seeded 4,294,967,296 B; TriggerDiskMigration accepted (`dm-m46vol1-5bb2f051`); phases BULK_COPY → PAUSED_FINAL_SYNC; `needs_vm_pause=true`; dirty rounds converged at 0 quiescent blocks; Resume accepted; COMPLETED with destination digest verified; sha256 source == destination `20bd7b90efc389217a1763fdcf19590dfef834cee6f860e215505f6c15de84b1`; byte-compare bit-identical over 4,294,967,296 B |
| N1 | missing TLS config / half-configured disabled stords | PASS: deployed stord refuses synchronously at TriggerDiskMigration naming the mTLS requirement; client and receiver configs with fields set while `enabled=false` exit at startup rc=1 naming cause |
| N2 | SRC trusts unrelated CA | PASS: synchronous transport-level mTLS failure (`failed to connect to peer with mTLS: transport error`), no receiving volume created, clean SIGTERM |
| N3 | dest_server_name mismatch against SAN | PASS: synchronous TLS handshake refusal, no receiving volume, clean stop |
| N4 | SRC client identity from unrelated CA | PASS: DST rejects handshake (`transport error`), no receiving volume, clean stop |
| N7 | SRC client leaf is expired | PASS: preconditions verified with `checkend` and clientAuth EKU; handshake-time rejection, fail-closed, no receiving volume |
| N5 | certificate/key mismatch (client half + server half) | PASS: stord refuses to start rc=1 with cause for both halves |
| N6 | malformed cert/key/CA and empty CA bundle | PASS: stord refuses to start rc=1 naming cause for malformed client cert/key/CA, and empty server-half CA bundle |
| N8 | `http://` dest endpoint force-upgraded | PASS: upgraded to https before dial; plaintext listener received the upgraded dial; mTLS dial failed synchronously (no plaintext fallback) |
| N9 | SIGKILL DST during BULK_COPY → task Failed → restart (#1057 recovers partial) → retry → COMPLETED | PASS: destination journal/partial existed before kill; interrupted task FAILED with non-empty error (`failed to send BlockChunk: channel closed`); restarted DST re-bound receiver, cleared destination journal, destroyed/removed interrupted partial receiving volume; retry reached PAUSED_FINAL_SYNC then COMPLETED with digest match `20bd7b90efc38921...` and byte-identical destination |

Close-out passed: `CloseVolume` accepted for `m46vol1`, `m46vol9`, `m46n8`;
SRC/DST stords stopped cleanly; no scenario stord processes or sessions
remained; destination port `51052` and plaintext-listener port `51053` freed;
deployed stack stord untouched; scenario resource dir removed
(`/var/lib/chv-qual/deployments/chv-qual-oIrTVY/m46`). Teardown verified no
new host links/namespaces/nft tables/dnsmasq/cloud-hypervisor processes and
removed test dir.

Digest records archived in
`archive/05-m46-migration-artifacts/m4.6-artifacts/digests.txt`.

## 4. Scope limits and non-claims

- M4.6 proves the stord-layer migration contract with the candidate and clean
  stack; no VM was booted for this leg and no production-default live TLS
  migration qualification was executed.
- No claim of full campaign pass, pin move, advisory closure, L1c
  qualification, or #1246 closure.

## Artifacts

`logs/05-m46-migration.log` (sha256 `af5c1aae...`),
`logs/05-m46-migration-meta.txt` (sha256 `cbbe916a...`),
`archive/05-m46-migration-artifacts/` (log, meta, host guards,
`m4.6-artifacts/` including `digests.txt`,
`failed-migrations.jsonl`, `grpcurl-provisioning.txt`, per-leg stord logs and
`leg-p-resume.json`).

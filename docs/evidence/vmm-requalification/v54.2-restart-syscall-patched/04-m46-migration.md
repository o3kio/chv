# D6-(b) Leg 04 — M4.6 scoped-migration re-qualification on patched Cloud Hypervisor v54.2

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (16:53:50–16:55:55 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` `987a2323...`; stack from clean `ffc0af7500458be21794724a5811161d3574c986`

## Verdict

**PASS** (`leg_rc=0`): **146 PASS / 0 FAIL / 0 WARN**, `errors=0`. The full
two-stord mTLS migration matrix (positive Leg P and negative/failure legs
N1–N9) passed with fail-closed behavior throughout. This leg covers the stord
layer migration contract with the CHV stack built from clean `ffc0af75`; it
does **not** boot a VM for migration and does **not** substitute for the
unrun L1c production-default live TLS migration qualification.

## 1. Provenance and pin safety

- Pre-run namespace identity: candidate `cloud-hypervisor v54.2.0`
  `987a2323...`, `ch-remote v54.2.0` `474a0805...`, stack `chv-stord`
  `b37404e7...`, `CANDIDATE_SHA` `319c721e...`; firmware `dc2fc8f0...`;
  guest image `b1c9e511...`.
- Command (private mount+net+pid namespace):
  `unshare --mount --propagation private --net --pid --fork --mount-proc
  /tmp/opencode/qual-1246-l1b/launch.sh bash /tmp/opencode/qual-1246-l1b/m46-inner.sh`,
  running `./deploy.sh --binary-dir /var/lib/chv-qual/bin --exec ./m4.6-migration.sh`.
- Host pin remained v53.0 `448af3d4...` before/after; host guard diff only
  `captured_utc`; no namespace processes/mounts remained; worktree status 0.

## 2. Offline accommodation (grpcurl verified cache + curl shim)

Inside the isolated netns there is no network, so the script's official
grpcurl v1.9.3 download could not succeed. No script was changed. Instead a
pre-downloaded `grpcurl_1.9.3_linux_x86_64.tar.gz` matching the checked-in
`scripts/integration/qual/assets/grpcurl_1.9.3_checksums.txt` (sha256
`a926b62a85787ccf73ef8736b3ae554f1242e39d92bb8767a79d6dd23b11d1d5`) was staged
in the private root `grpcurl-cache/`, and a namespace-local `curl` shim
(sha256 `84c503ec...`; served only the verified cache file) was placed on PATH.
The log records `[QUAL][PASS] grpcurl v1.9.3 checksum verified against the
checked-in release checksums` and `grpcurl v1.9.3`. Provisioning details are in
`archive/05-m46-migration-artifacts/m4.6-artifacts/grpcurl-provisioning.txt`.

## 3. Matrix results (146 PASS / 0 FAIL / 0 WARN)

Deploy/stack-up passed with real mTLS, core-managed authority, bootstrap
enrollment, node `TenantReady`/healthy, network `default`, image
`ubuntu-noble`, `CHV_ALLOW_INSECURE` not set (`errors=0 warnings=0`).

| Leg | Scope | Result |
|---|---|---|
| P | SRC + DST standalone stords → 4 GiB patterned volume seeded → mTLS migration → verified destination | PASS: SRC/DST mTLS enabled and validated at startup; DST requires CP authorizations (not insecure bypass); receiver listener `51052`; BULK_COPY → PAUSED_FINAL_SYNC (`needs_vm_pause=true`), dirty rounds converged at 0 quiescent blocks, Resume accepted, COMPLETED with destination digest verified; sha256 source == destination `6bf1e5e5a1c5d64ccbeb11c5a77c0e6b7468033e74aed9e558cb12991981f8ef`; byte-compare bit-identical over 4,294,967,296 B |
| N1 | missing TLS config / half-configured disabled stords | PASS: deployed stord fails closed at TriggerDiskMigration naming mTLS requirement; disabled client/receiver configs exit at startup rc=1 naming cause |
| N2 | SRC trusts unrelated CA | PASS: synchronous transport-level mTLS failure, no receiving volume created, clean SIGTERM |
| N3 | dest_server_name mismatch against SAN | PASS: synchronous TLS handshake refusal, no receiving volume, clean stop |
| N4 | SRC client identity from unrelated CA | PASS: DST rejects handshake (`operation was canceled`), no receiving volume |
| N7 | SRC client leaf is expired (precondition verified with `checkend`) | PASS: handshake-time rejection; precondition expired leaf carries clientAuth EKU; fail-closed, log preserved |
| N5 | certificate/key mismatch (client half + server half) | PASS: stord refuses to start; fail-closed startup error names cause |
| N6 | malformed cert/key/CA and empty CA bundle | PASS: stord refuses to start on malformed/empty bundles; fail-closed startup error names cause |
| N8 | `http://` dest endpoint force-upgraded | PASS: upgraded to https before dial, plaintext listener received the upgraded dial, mTLS dial failed synchronously (no plaintext fallback) |
| N9 | SIGKILL DST during BULK_COPY → task Failed → restart (#1057 recovers partial) → retry → COMPLETED | PASS: interrupted task FAILED with non-empty error; restarted DST re-bound receiver, cleared journal, destroyed interrupted receiving volume/partial; retry COMPLETED with digest match `6bf1e5e5a1c5d64c...` and byte-identical destination |

Close-out passed with sessions closed, SRC/DST stords stopped cleanly, no
scenario stord processes or sessions remain, ports `51052`/`51053` freed,
deployed stack stord untouched, scenario resource dir removed. Teardown
verified no new host links/namespaces/nft tables/dnsmasq and removed test dir.

## 4. Scope limits and non-claims

- M4.6 proves the stord-layer migration contract with the candidate and clean
  stack; no VM was booted for this leg and no production-default live TLS
  migration qualification was executed.
- No claim of advisory closure, L1c qualification, or #1246 closure; the
  campaign stopped at M4.4.

## Artifacts

`logs/05-m46-migration.log`, `logs/05-m46-migration-meta.txt`,
`archive/05-m46-migration-artifacts/` (log, artifacts incl. `digests.txt`,
`failed-migrations.jsonl`, per-leg stord logs, host guards).

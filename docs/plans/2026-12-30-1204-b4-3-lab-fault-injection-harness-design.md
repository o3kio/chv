# B4.3 lab-only fault-injection harness design (#1204 QP-5)

**Status:** design specification only (2026-12-30). This document implements
nothing, performs no host mutation, boots no guest, and is not an execution
authorization. The harness described here requires a separate reviewed
implementation, exclusive lab coordination, explicit maintainer approval, and
a pinned lab-only artifact hash before any S7/S8 execution. It does **not**
qualify B4.3, enable B4.4, add a production fault seam, or change any
default-off gate/token/capability/advertisement.

**Parent plan:** [`2026-12-30-1204-b4-3-qualification-prep.md`](2026-12-30-1204-b4-3-qualification-prep.md)
§2.1 (QP-5), §2.3 (stop conditions), §3.2 (S7/S8), and §5.4 (evidence
convention). **Non-lab prerequisites:** [`2026-12-30-1204-b4-3-nonlab-prerequisites.md`](2026-12-30-1204-b4-3-nonlab-prerequisites.md).

## 1. Goal and safety invariants

The harness must create truthful, repeatable live fault evidence for:

1. **post-send timeout / lost reply** after the candidate agent sends
   `PUT /api/v1/vm.resize` and Cloud Hypervisor applies a resize, without the
   agent receiving the response (`VMM_RESIZE_OUTCOME_UNKNOWN`);
2. **controlled agent kill** after Cloud Hypervisor has applied the resize but
   before the candidate persists/readbacks config or records durable
   `verified` progress;
3. **post-VMM config-write ambiguity** (optional sub-case) where the VMM
   applied the target but persisted config rewrite/readback fails
   (`LIVE_COMPUTE_CONFIG_AMBIGUOUS`).

Hard invariants:

- **Never patch the candidate binary, its config, its DB, or its runtime
  library environment** (no `LD_PRELOAD`, no binary rewrite, no debug flag, no
  `--seccomp false`/`log`/`errno`, no hidden metadata injection).
- **Never mutate the host outside the disposable qualification deployment root
  and the harness's own temp/control files.** Only the exact disposable VM and
  agent instance under test may be affected.
- **Never convert a failure to pass.** A refused, unavailable, ambiguous, or
  partially injected attempt is recorded as `FAIL`/`BLOCKER` with the full
  preserved tree; it is never retried over or edited to look successful.
- **The harness is lab-only and non-default.** No harness code, switch, env
  variable, socket interposer, or fault hook is compiled into or wired into
  production binaries/packages.
- **Guest-online proof is separate.** Harness evidence proves protocol
  ambiguity/refusal behavior only; S2/S3/S4 guest online commands remain
  required for any guest-online claim.
- **Stop before unsafe host pressure.** S7 host-pressure work is not part of
  this proxy/kill design; if a reviewed bounded-pressure helper with explicit
  safety floor is not separately approved, S7 pressure sub-rows are `BLOCKER`.
  Never cross the declared `MemAvailable` floor to force a rejection.

## 2. Reviewed seam: per-VM Cloud Hypervisor API socket interposer

### 2.1 Seam selection

The candidate agent reaches the disposable VM's Cloud Hypervisor API over the
per-VM Unix domain socket `<vm_dir>/vm.sock` (CH is launched with
`--api-socket <vm_dir>/vm.sock`). The fault harness therefore operates at
that **external socket boundary**, not inside the candidate:

1. After the S1 baseline VM is created/booted and quiescent, the harness
   confirms the exact VM runtime directory, CH PID/start-time, and socket path
   from the deployment record and `/proc/<pid>/cmdline`.
2. The harness renames the live bound socket path
   `<vm_dir>/vm.sock` to `<vm_dir>/vm.sock.chv-real` and starts the reviewed
   root-owned interposer bound at the original `<vm_dir>/vm.sock` path. On
   Linux, connecting to the renamed bound Unix socket path reaches the same
   CH listener; the interposer connects to the renamed path and relays bytes
   transparently by default.
3. The interposer is a standalone reviewed harness executable/script (prefer a
   small pinned compiled helper or stdlib-only script with no external network
   dependencies) with hash recorded in `provenance/harness.sha256`. It asserts
   it is running in the qualification deploy root and refuses any other path,
   socket inode, or non-disposable root.
4. On teardown or stop, the interposer is stopped, `<vm_dir>/vm.sock` is
   removed/replaced by the original leftover path as safely possible, and the
   original bound path name `<vm_dir>/vm.sock.chv-real` is restored only through
   the reviewed teardown; stop state is preserved in the attempt log.

The interposer must pass through all normal traffic byte-for-byte (including
`GET /api/v1/vm.info`, lifecycle, and watchdog probes) unless a single
one-shot rule is armed for the exact target VM and method/path. It logs only
bounded metadata/hashes (not unbounded bodies or secrets).

### 2.2 Armed fault modes

The interposer is armed by a root-owned one-shot control file written by the
harness before the operation, containing at minimum:

```json
{
  "schema_version": 1,
  "run_id": "<UTC-required>",
  "attempt": "attempt-01",
  "candidate_commit": "<40/64-hex>",
  "candidate_tree": "<hex>",
  "vm_id": "<disposable-vm>",
  "socket_path": "<absolute-vm_dir>/vm.sock",
  "method": "PUT",
  "path": "/api/v1/vm.resize",
  "mode": "drop-after-forward | timeout-after-forward | kill-after-apply",
  "max_matches": 1,
  "timeout_ms": 35000,
  "expected_request_sha256": "<optional exact body hash>",
  "harness_sha256": "<pinned harness digest>",
  "expires_utc": "<UTC>"
}
```

Rules:

- Only one rule may be armed per attempt; unknown fields/modes, expired
  control data, non-root owner, writable ancestors, or a `socket_path` outside
  the disposable deploy root cause refusal before transport mutation.
- Every request not matching the exact method/path/VM passes through normally.
- The injected request must be the first matching `PUT /api/v1/vm.resize` for
  that armed attempt; a second match is a stop condition (never re-inject or
  silently pass).

#### Mode A — `drop-after-forward` (lost reply)

1. Interposer reads the complete request from the candidate agent, records its
   SHA-256/byte count and timestamp, and opens/uses the connection to
   `<vm_dir>/vm.sock.chv-real`.
2. It forwards the exact request bytes to Cloud Hypervisor and waits for the
   full CH HTTP response (headers + body).
3. It records the CH response status/hash, **does not send the response** to the
   agent, and closes the agent connection immediately.
4. Expected candidate behavior: durable progress `send`, then `ambiguous` with
   `VMM_RESIZE_OUTCOME_UNKNOWN` (or the exact reviewed code), result
   `ambiguous`; no resend, no VM restart, no persisted-config lie. Host
   `vm.info` shows the applied dimension while persisted config remains old.

#### Mode B — `timeout-after-forward` (bounded timeout, no reply)

1. Same forwarding/waiting as Mode A; instead of closing immediately, the
   interposer holds the CH response without sending it for `timeout_ms` greater
   than the candidate's 30 s CH API read bound (documented bound in the
   candidate; if the bound changes, re-pin `timeout_ms` during review).
2. The candidate read times out and records the same post-send ambiguity
   classification; the interposer then drops the response/connection and
   records the observed close/timeout timestamps.
3. If the candidate has no bounded timeout at the pinned candidate (a defect),
   stop and record `FAIL`; never add an artificial production timeout in this
   slice or hold the lab indefinitely.

#### Mode C — `kill-after-apply` (controlled agent kill in the post-apply/pre-verified window)

1. Interposer forwards the matching `PUT /api/v1/vm.resize` to CH and reads
   CH's 2xx response, proving CH accepted the apply.
2. Before delivering that response to the agent, the interposer writes a
   root-owned marker/notification file (and pauses only this bridged
   connection) so the harness knows the exact pre-response/post-CH-apply
   window.
3. Harness independently verifies:
   - CH `vm.info` now reports the target dimension (and reservation unchanged);
   - durable events/DB show `send` but not `verified` or terminal `converged`;
   - persisted VM config still has the pre-update value/readback.
4. Harness resolves the exact agent PID from the deployment ownership record,
   verifies `/proc/<pid>/exe` hash and `/proc/<pid>/cmdline`/start-time match
   the disposable agent (refuse if not unique or unexpected), and sends
   **SIGKILL only to that agent PID**. It records PID/start-time/boot-id,
   signal, and exit observation. It never kills CH, nginx, CP, or unrelated
   processes.
5. The harness confirms CH PID/start-time is unchanged (no CH restart/respawn)
   and guest is not rebooted; then it performs the reviewed explicit agent
   restart procedure for the same disposable deployment/DB and verifies
   recovery inspects `vm.info`/progress and persists the confirmed live pair
   without a duplicate `/vm.resize`. If the candidate requires explicit retry
   instead of automatic recovery, record the exact inspected `ambiguous`
   state and approved retry result; never claim convergence from host `vm.info`
   alone without durable events/persisted readback.

#### Optional Mode D — config-write ambiguity after VMM apply

Only if separately reviewed with the harness: on a disposable VM dir, use a
lab-only mount namespace/root-owned read-only bind of the VM config write path
(or an equivalent reviewed fail-closed filesystem boundary that does not touch
the host outside the deployment root) to make the post-VMM persisted-config
atomic write/readback fail. Expected behavior is a non-terminal
`LIVE_COMPUTE_CONFIG_AMBIGUOUS`/ambiguous result with CH applied and persisted
config old, followed by inspection and explicit recovery. If a safe mechanism
cannot be reviewed, record the S8 config-ambiguity sub-row `BLOCKER` rather
than mutating host files/DB to fake it. Unmount/teardown must be verified in the
host guard.

## 3. Hashes, provenance, and activation checks

Before arming any fault mode, record and verify all of:

- candidate commit/tree, clean worktree, standard locked release build command,
  SHA-256 of `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `chvctl`,
  `CANDIDATE_SHA`, and the exact QA-enabled build provenance if QP-1 is used;
- Cloud Hypervisor v53.0 binary SHA-256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` and
  firmware `CLOUDHV.fd` size `4194304`, SHA-256
  `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`;
- stock/patched guest image hashes and QP-4 manifest hash (including the
  measured guest block size later captured from the guest);
- SHA-256 of the harness/interposer, its control-file schema, deploy scripts
  (`deploy.sh`, `env-preflight.sh`, `lib.sh`, `host-safety.sh`), and guest
  helpers; and
- host guard before/after (host/kernel, `/dev/kvm`, processes, links/nftables,
  CH/agent PIDs and start-times, deployment-root listings) per the parent plan
  §2.2/§2.3.

Activation refuses on any hash mismatch, non-root-owned/writable harness or
control path, unexpected deployment root, dirty candidate, or inability to
prove exact socket/PID ownership. The candidate binary hash must match the
reviewed build before and after; any change stops the attempt.

## 4. Stop conditions (in addition to parent plan §2.3)

Stop immediately, preserve the attempt tree and all logs, and do not retry
over the failure if:

- harness/interposer/control hash mismatch, non-disposable socket/deploy path,
  or unexpected process/VM target;
- interposer sees traffic to another VM, a second matching resize, malformed
  HTTP, or a mode/rule it cannot apply unambiguously;
- CH PID/start-time changes, CH respawns, guest reboots/panics/OOMs, or
  lifecycle/reboot/watchdog side effects occur beyond the armed rule;
- the feature/process behavior is not observed in the expected order (for
  example no durable `send` before fault, `verified`/`converged` despite
  dropped reply/kill, or persisted config written before the injected fault);
- after the fault, the candidate resends `/vm.resize`, reports success while
  ambiguous/unresolved, deletes/overwrites progress, or treats host `vm.info`
  as guest-online proof;
- cleanup of the socket rename/interposer or optional bind mount is incomplete
  or host guard shows leaked mount/process/link/nftables/deployment residue;
- a secret/credential appears in captured traffic/logs, or the planned
  host-pressure safety floor would be crossed (stop pressure release).

Failed attempts are archived under `attempts/attempt-NN/` with exit code,
failure class, pre/post host guards, and the incomplete fault record; a retry
gets a new attempt/run ID linked to the failed predecessor.

## 5. Required evidence shape

Raw artifacts live outside the repository under the parent plan's archive root
(for example `/tmp/opencode/qual-1204-b43-${RUN_ID}/full-${RUN_ID}/`), with
`SHA256SUMS` covering every payload. Each S7/S8 attempt records:

1. **Provenance manifest:** candidate commit/tree/binary hashes, CH/firmware/
   guest hashes, QP-1 manifest/hash if used, harness/interposer hash, run ID,
   attempt ID, UTC start/end, host identity, and exclusive-lab coordinator/
   window.
2. **Host guards:** `host/pre-run.txt` and `host/after.txt` plus diff, including
   CH/agent PID/start-time, deployment-root listing, mounts, processes,
   links/nftables, and cleanup proof (socket rename restoration).
3. **Armed rule and traffic metadata:** control file hash, mode, target
   VM/socket, exact request method/path/body SHA-256 (and bounded body copy if
   non-secret), CH response status/hash, timestamps, timeout/kill marker, and
   agent/CH logs (secret-redacted).
4. **Durable state sequences:** operation IDs/events (`operation.live_compute.*`)
   with payload hashes and before/after counts; DB read-only dump/hashes;
   `vm-config.json` hashes/content snapshots before/after; CH `vm.info`
   snapshots before/after; CH PID/start-time; guest `nproc`/`/proc/meminfo`/
   memory block states before/after if guest observation is available.
5. **Fault outcome classification:** for each S7/S8 sub-row: `PASS` (expected
   typed ambiguity/refusal + no forbidden side effect + recovery/retry
   converges only after inspection), `REFUSAL` (expected fail-closed with no
   side effect), `FAIL`, or `BLOCKER` (harness/mode/pressure not approved),
   with exact error code/reason and expected vs observed outcome.
6. **Recovery/retry proof:** agent exit/signal record, explicit reviewed
   restart command, inspection result, proof no duplicate `/vm.resize` after
   `send`/`ambiguous`, and final validated `converged` only when both
   dimensions/persisted readback are observed; guest-online claim only with
   guest outputs.
7. **Preserved failures:** incomplete attempt trees kept intact with exit codes;
   no editing/overwriting prior attempts; raw archive path, file hashes, and
   independent verifier notes. Only after a real reviewed run may an evidence
   document be added under `docs/evidence/`; none is added by this design.

## 6. Explicit non-claims

- No harness/interposer exists in this slice; S7/S8 live fault rows remain
  `BLOCKER` until a separately reviewed hashed harness is approved and run.
- The design does not change the candidate's fault behavior, gates, refusal
  codes, tokens, capabilities, routes, or defaults.
- Passing hermetic B4.2 fault tests is not live fault qualification.
- QP-3/QP-6 remain maintainer decisions and unclaimed.

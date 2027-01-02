# Stage C window-host drift guard and ownership marker

This page documents the fail-closed tooling that protects the Stage C rc.23
window host from silent drift and from concurrent lab or qualification runs.
It is **supporting tooling only**: it does not collect qualification evidence,
does not qualify or approve a release, does not change
[`docs/release/status.yaml`](../release/status.yaml), and does not run live
tests by itself.

Baseline facts come from the rc.23 clean-install day-1 record
([`clean-install-day1.md`](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md))
and the day-2 non-qualifying observation
([`day2-status-check.md`](../evidence/production-readiness/v0.4.0-rc23/day2-status-check.md)).
The day-2 observation found a mixed host artifact/schema state (two binaries
at commit `16edcdb4`/build `2026-12-22`, three at `e057da25`/`2026-12-17`, and
control-plane migrations at count/max `104` with latest description
`vm observed power state`). The guard must flag that state as drift. The Cloud
Hypervisor v53.0 sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`
is the pinned static-binary digest in `scripts/install.sh`,
`scripts/quick-install.sh`, and
`scripts/integration/qual/env-preflight.sh` (`CHV_STATIC_SHA256`), corroborated
by the [v53.0 VMM re-qualification record](../evidence/vmm-requalification/v53.0/README.md).

Release status and window temperature are unchanged by this tooling: rc.23 is
a published pre-release, the Stage C window is open with day 1 recorded only,
and rc.23 remains unqualified. A passing `verify`, a claimed marker, or this
tooling does not qualify, approve, enable, warm, or close the release or the
window.

## Baseline

The reviewed baseline is
[`scripts/labs/window-host-rc23-baseline.json`](../../scripts/labs/window-host-rc23-baseline.json)
with schema `chv-window-host-baseline-v1`. The parser is strict: unknown keys,
missing required keys, malformed JSON, duplicate keys, or invalid types fail
closed. The baseline records:

- Candidate `v0.4.0-rc.23`, tag commit
  `e057da25953f80c39783d9d1cd93594e56cc7300` (short `e057da25`), version
  `0.4.0`, build `2026-12-17`, channel `stable`.
- Five binaries (`chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`,
  `chvctl`) and their expected version/commit/build/channel.
- Control-plane `_sqlx_migrations`: count `100`, max version `100`, latest
  description `node agent credentials`.
- Cloud Hypervisor `v53.0` and sha256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`
  (pinned by the installer/quick-install/qualification preflight and recorded
  in the v53.0 VMM re-qualification evidence).
- Host guards: hostname `dev.cos1.cluster.local`, kernel
  `6.8.0-155-generic`, virt `kvm`, `/dev/kvm` character device `10:232`,
  firmware size `4194304` and sha256
  `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`,
  and `chv-controlplane`/`chv-agent`/`chv-stord`/`chv-nwd`/`nginx` all
  `active`/`running` with `NRestarts=0`.

## Commands

The executable stdlib-only tool is
[`scripts/labs/window-host-guard.py`](../../scripts/labs/window-host-guard.py).
`verify` is the default subcommand when none is given.

### Verify

Compare a supplied observation JSON or a fresh read-only live observation
against the baseline:

```bash
# Compare a saved observation (JSON or human-readable report)
python3 -B scripts/labs/window-host-guard.py verify \
  --observation /tmp/opencode/rc23-observation.json

# JSON report for automation
python3 -B scripts/labs/window-host-guard.py verify \
  --baseline scripts/labs/window-host-rc23-baseline.json \
  --observation /tmp/opencode/rc23-observation.json --json

# Read-only live observation of the current host
python3 -B scripts/labs/window-host-guard.py verify

# Explicit default subcommand form
python3 -B scripts/labs/window-host-guard.py --observation /tmp/opencode/rc23-observation.json
```

Exit codes: `0` only when every baseline field matches; `1` with clear
`DRIFT` lines (or `ok: false` in JSON) when any field differs; nonzero with a
plain error and no traceback when inputs are missing, unreadable, malformed, or
schema-invalid.

Observations are validated strictly before comparison: exact required
top-level and nested keys and value types for binaries, migrations, Cloud
Hypervisor, host, KVM device, firmware, and services; unknown keys are
rejected; `captured_at` must be a valid UTC `YYYY-MM-DDTHH:MM:SSZ` timestamp;
and every `error` field must be a string or null. Invalid observations fail
closed nonzero without a traceback. A valid observation with a null field or a
missing known binary/service entry is drift, not a pass. Any non-empty `error`
in a compared section fails that section's checks even when the observed
values otherwise match the baseline.

### Observe

Emit a read-only JSON observation (`chv-window-host-observation-v1`) to
stdout with `schema` and UTC `captured_at`:

```bash
python3 -B scripts/labs/window-host-guard.py observe \
  > /tmp/opencode/rc23-observation.json
```

`observe` performs no file writes and no service/network/database mutations.
It uses bounded subprocess timeouts, opens the control-plane SQLite database
with a `mode=ro` URI, and represents missing commands, files, or query errors
as null fields plus an `error` string rather than crashing. The four daemons
and Cloud Hypervisor are invoked with `--version`. `chvctl` is invoked with
its rich `version` subcommand (`chvctl --server http://127.0.0.1:1 version`),
not clap's short `--version`; the refused loopback server override keeps the
optional server probe read-only, timeout-bounded, and independent of a running
BFF. Only the client line starting `chvctl ` is parsed; a `server:` line (and
any differing server commit/build) is never treated as client identity.

### Claim

Create the host-ownership marker exclusively. `--owner` is required; candidate
metadata comes from the reviewed baseline. The default marker is
`/run/chv/window-host.lock`; `CHV_WINDOW_HOST_MARKER` overrides the default,
and `--marker` overrides both:

```bash
python3 -B scripts/labs/window-host-guard.py claim \
  --owner "operator@example.invalid"

python3 -B scripts/labs/window-host-guard.py claim \
  --marker /tmp/opencode/window-host.lock \
  --owner "operator@example.invalid" --json
```

`claim` validates the marker path and parent components with an fd-relative
no-symlink walk (refusing relative, empty, ambiguous, `//`, `.`/`..`,
trailing-slash, and symlinked components), creates the marker with
`O_CREAT|O_EXCL|O_NOFOLLOW` and mode `0600`, and refuses to overwrite any
existing entry including a symlink. The marker JSON has schema
`chv-window-host-claim-v1` and records candidate, tag commit, owner,
`claimed_at`, hostname, and a release nonce. The command prints the marker path
and release nonce (or JSON with `--json`). `CHV_WINDOW_HOST_MARKER` set to an
empty or invalid path fails closed; leaving it unset uses the default.

### Release

Release the marker only with the matching nonce from the same host:

```bash
python3 -B scripts/labs/window-host-guard.py release \
  --nonce '<release-nonce>'

python3 -B scripts/labs/window-host-guard.py release \
  --marker /tmp/opencode/window-host.lock --nonce '<release-nonce>'
```

`release` validates the marker path, refuses symlinks and non-regular files
(including a directory marker) and any mode other than `0600`, checks strict
JSON schema `chv-window-host-claim-v1`, verifies the recorded hostname matches
the current host and the nonce matches, and re-checks marker identity. It then
atomically renames the marker to a private random temporary name under the
validated parent directory fd, verifies the moved entry's dev/ino matches the
opened and validated claim inode, and unlinks only that verified temporary
entry. A rename failure or dev/ino mismatch fails closed without unlinking the
wrong inode. Missing, malformed, wrong-host, wrong-schema, wrong-nonce,
wrong-mode, or mismatched markers fail closed without successful release.

### Assert lab allowed

```bash
python3 -B scripts/labs/window-host-guard.py assert-lab-allowed
python3 -B scripts/labs/window-host-guard.py check-lab \
  --marker /tmp/opencode/window-host.lock
```

The command uses the same fd-relative, no-symlink component walk as
`claim`/`release`. If the marker path has any `lstat` entry (regular file,
directory, symlink, or dangling symlink), it exits nonzero with a refusal
message stating that the host is reserved for the Stage C window and
lab/qualification runs must use a separate host. Relative, empty, ambiguous
(`//`, `.`/`..`, trailing slash), or symlinked-parent marker paths fail closed
nonzero as invalid marker paths. If the canonical marker entry is absent in a
validated parent path it exits `0`.

## Marker behavior and lab/qualification integration

The host marker is a reservation, not a lock with automatic expiry. Any
entry at the marker path denies lab host access; release is explicit and
nonce-checked so a concurrent runner cannot silently clear someone else's
claim. `CHV_WINDOW_HOST_MARKER` affects all marker commands and all runner
integrations; an invalid or empty override fails closed, while an unset
variable preserves the default `/run/chv/window-host.lock`.

- Qualification harness: [`scripts/integration/qual/lib.sh`](../../scripts/integration/qual/lib.sh)
  defines `qual_refuse_if_window_host()`, which uses
  `${CHV_WINDOW_HOST_MARKER-/run/chv/window-host.lock}` and delegates to the
  guard CLI's `assert-lab-allowed --marker` path walk, refusing via `qual_die`
  on any present entry (including a directory or dangling symlink) or an
  invalid/ambiguous/symlinked-parent marker path.
  `nightly-run.sh`, `deploy.sh`, and `env-preflight.sh` call it near the top,
  before writing or mutating anything. Existing behavior is unchanged when
  the marker is absent.
- Nested lab: [`scripts/labs/nested-lab/nested_lab.py`](../../scripts/labs/nested-lab/nested_lab.py)
  performs an equivalent strict fd-relative, no-symlink `lstat` walk with
  `CHV_WINDOW_HOST_MARKER` defaulting to `/run/chv/window-host.lock` before
  `preflight`, `render`, `provision`, `deprovision`, and `cleanup` run. Any
  marker entry (regular file, directory, symlink, or dangling symlink) and any
  relative, empty, ambiguous, or symlinked-parent marker path refuses before
  writing lab assets or launching anything. The offline-only commands
  (`topology`, `validate-scenarios`, `scenario-plan` / `scenario-dry-run`,
  `init-run-bundle`, `validate-run-record`) do not touch the host and remain
  usable even while the marker is present.
- Persistence guards: offline invariants in
  [`tests/scripts/qual-harness-invariants.sh`](../../tests/scripts/qual-harness-invariants.sh)
  and
  [`tests/scripts/nested-lab-invariants.sh`](../../tests/scripts/nested-lab-invariants.sh)
  keep the helper, guard-CLI delegation, entry-point calls, refusal wording,
  and claimed-host/invalid-path behavior from silently disappearing. Offline
  unit coverage in
  [`tests/test_window_host_guard.py`](../../tests/test_window_host_guard.py)
  pins the baseline facts, strict observation errors/schema/type handling,
  release inode-swap refusal, and nested-lab/qualification marker edge cases.

## Rolling forward to a new candidate or window

Roll forward only through a reviewed baseline change:

1. Install the new exact published candidate on a clean host and record its
   reviewed day-1 baseline facts (five binaries, migrations, Cloud Hypervisor,
   firmware, kernel/KVM, services, candidate/tag commit).
2. Add or update a baseline JSON with schema `chv-window-host-baseline-v1` and
   expected values from that reviewed record, then update the default/claim
   metadata and docs in the same reviewed change.
3. Release and reclaim the host marker for the new window; never edit the
   baseline to match an unexpectedly drifted host or to mask observed drift.
   If the live host does not match the reviewed baseline, record the drift and
   decide explicitly whether to reinstall or move to a successor candidate.

## Explicit non-claims

- The guard and `observe` are **read-only** except for the explicit `claim`
  and `release` marker lifecycle.
- A passing `verify` is not qualification evidence, not a completed Stage C
  day, not a release approval, and does not change release status or window
  temperature; rc.23 remains unqualified while the Stage C window has only
  day 1 recorded.
- The tool does not run live qualification, KVM, VM, network, service, or
  database-mutating operations.
- The marker protects hosts whose lab/qualification entry points honor
  `CHV_WINDOW_HOST_MARKER`; it is not a kernel-level isolation boundary.

# Nested-lab offline scenario plan and evidence-prep notes

**Status: preparation tooling only.** This note documents offline planning,
evidence-shape, and validation usage for the #480 nested-lab harness. No live
lab leg, scenario executor, assertion, qualification, approval, enablement, or
closure is claimed here. The live lab remains unrun; see
[`nested-lab-matrix.md`](nested-lab-matrix.md) and
[`e07-e08-e09-qualification-prep.md`](e07-e08-e09-qualification-prep.md).

Related offline inputs:

- Harness: [`scripts/labs/nested-lab/nested_lab.py`](../../scripts/labs/nested-lab/nested_lab.py)
- Topology: [`scripts/labs/nested-lab/topology.json`](../../scripts/labs/nested-lab/topology.json)
- Declared manifest: [`scripts/labs/nested-lab/scenarios.json`](../../scripts/labs/nested-lab/scenarios.json)
- Manual live prerequisites: [`nested-lab.md`](nested-lab.md),
  [`multi-host-pki.md`](../runbooks/multi-host-pki.md)
- Offline invariants: [`tests/scripts/nested-lab-invariants.sh`](../../tests/scripts/nested-lab-invariants.sh)

## 1. Offline scenario plan / dry-run

`scenario-plan` (alias `scenario-dry-run`) resolves declared scenario IDs for a
profile and prints the planned prerequisites, manifest assertion, forbidden
outcomes, expected evidence/artifacts, stop conditions, global stop
conditions, run-record requirements, and explicit non-claims. It reads only
the local topology/scenario manifest, does not construct host operations, and
does not execute or mutate anything.

```bash
HARNESS=scripts/labs/nested-lab/nested_lab.py

# One or more declared rows for a profile.
python3 -B "$HARNESS" scenario-plan --profile 3-node --scenario NL-E1
python3 -B "$HARNESS" scenario-plan --profile 3-node \
  --scenario NL-M3 --scenario NL-M4 --json
python3 -B "$HARNESS" scenario-plan --profile 3-node --scenario NL-E1,NL-F2

# Every row declared for the selected profile (also the default with no --scenario).
python3 -B "$HARNESS" scenario-plan --profile 5-node --all --json
```

Offline properties and fail-closed behavior:

- Unknown profile, unknown scenario ID, scenario ID not declared for the
  selected profile, duplicate selection, conflicting `--all` plus `--scenario`,
  malformed manifest JSON, duplicate JSON keys, and invalid manifest fields
  exit non-zero (CLI status 2) without host access or execution.
- `3-node` and `5-node` profile filters follow each row's declared `profiles`;
  3-node-only rows such as `NL-M5`, `NL-M6`, `NL-M7`, and `NL-S3` are rejected
  for `5-node`.
- Manifest rows may declare optional `prerequisites`, `expected_evidence`, and
  `stop_conditions` string lists. If omitted in an older v1 manifest, the plan
  derives conservative fallbacks from the row assertion and forbidden
  outcomes; invalid present values fail closed.

Run the offline manifest validation and unit/invariant suites before using plan
output for lab preparation:

```bash
python3 -B "$HARNESS" validate-scenarios
python3 -B -m unittest -q tests/test_nested_lab_harness.py
tests/scripts/nested-lab-invariants.sh
```

## 2. Future evidence directory shape (template only)

When a live run is later authorized and executed, create a dated record under
`docs/evidence/cluster-1.0/` only if maintainers authorize that evidence
refresh. Do not add fabricated evidence or copy this template as a result.
Keep raw artifacts next to the record (or under its declared artifact base)
using relative paths only:

```text
docs/evidence/cluster-1.0/
  2026-12-30-480-<profile>-<lane>.md        # human run record (if authorized)
  <run-id>/
    run-record.json                          # chv-nested-lab-run-record-v1
    artifacts/
      preflight.json
      topology.json
      node-inventory.json
      node-role-enrollment.log
      scenario-<row-id>-commands.log
      scenario-<row-id>-state.json
      scenario-<row-id>-console.log
      refusal-<row-id>.json
      cleanup-deprovision.txt
      cleanup-verify.txt
```

Artifact references in `rows[].artifacts` must be relative paths without `..`
or absolute roots; `validate-run-record --artifact-base` resolves each against
the supplied directory and rejects missing files or symlink escapes.

## 3. Run-record skeleton (placeholders only)

This skeleton is an offline template, **not evidence**. Replace every
placeholder from an actual authorized run; leave rows unrun or list them in
`not_run` rather than inferring a pass. Validation fails closed until
placeholders/statuses/artifacts are real and consistent.

Initialize a fresh bundle directly with the offline initializer instead of
hand-copying the template:

```bash
python3 -B "$HARNESS" init-run-bundle --profile 3-node \
  --commit <7-40 lowercase hex commit> \
  --run-id YYYY-MM-DDTHHMMSSZ-3-node-<shortsha> \
  --bundle-dir <fresh-absolute-bundle-path>
```

`init-run-bundle` loads and validates the scenario manifest (default
`scenarios.json`, or `--manifest`) and requires the selected profile to be
declared before any filesystem mutation. `--bundle-dir` must be absolute,
normalized (no `.` or `..`), contain no symlink components, not already exist
(including as a symlink), and have an existing directory parent. On success it
creates only that fresh directory (`0700`), an empty `artifacts/` directory
(`0700`), and `run-record.json` (`0600`, exclusive create), with no host
access, subprocesses, network, or installed CHV state access. `--json` emits a
deterministic summary with `is_evidence: false` and `mode: offline-skeleton`.

The generated `run-record.json` is a deliberately fail-closed skeleton, **not
evidence**, as an initializer convenience only: `host_facts.nested_kvm` is
`null` with empty kernel/Cloud Hypervisor strings, every `inputs.*` path and
sha256 is empty, `package_versions` is `{}`, `rows` is `[]`, every scenario ID
declared for the selected profile is listed in `not_run` with an empty
`reason`, `non_claims` is `[]`, and `overall_status` is `PENDING`. Because of
those placeholders, `validate-run-record` **must fail** until an actual
authorized run fills every placeholder with observed values, records real
relative artifacts/rows or explicit non-empty `not_run` reasons, adds explicit
non-claims, and sets a valid overall status consistent with failure
preservation. Never copy or submit the unfilled skeleton as a result.

The illustrative record shape is:

```json
{
  "schema": "chv-nested-lab-run-record-v1",
  "run_id": "YYYY-MM-DDTHHMMSSZ-<profile>-<shortsha>",
  "topology_profile": "3-node",
  "commit": "<7-40 lowercase hex commit>",
  "host_facts": {
    "nested_kvm": false,
    "kernel": "<observed kernel string>",
    "cloud_hypervisor": "<observed cloud-hypervisor version>"
  },
  "inputs": {
    "base_image": {"path": "<path>", "sha256": "<64 lowercase hex>"},
    "ch_binary": {"path": "<path>", "sha256": "<64 lowercase hex>"},
    "kernel": {"path": "<path>", "sha256": "<64 lowercase hex>"},
    "initramfs": {"path": "<path>", "sha256": "<64 lowercase hex>"}
  },
  "package_versions": {"<package>": "<version>"},
  "rows": [
    {
      "id": "NL-E1",
      "status": "pass | refusal | fail | blocker",
      "artifacts": ["artifacts/scenario-NL-E1-commands.log"],
      "refusal_code": "<required only for refusal>",
      "failure_reason": "<required only for fail>",
      "linked_issue": "<#N or issue URL required only for blocker>"
    }
  ],
  "not_run": [
    {"id": "<declared NL-* id>", "reason": "<why skipped/out of lane>"}
  ],
  "non_claims": [
    "Explicit statement that this record is not a qualification/approval/release claim."
  ],
  "overall_status": "pass | fail | blocker"
}
```

Record rules enforced offline:

- `run_id` must match `YYYY-MM-DDTHHMMSSZ-{3,5}-node-<shortsha>`, carry a valid
  UTC date/time, and agree with `topology_profile` and `commit`.
- Each row ID must be declared in `scenarios.json` for the selected profile;
  row IDs are unique, and `not_run` IDs never overlap `rows`.
- Row status vocabulary is `pass`, `refusal`, `fail`, `blocker`; `refusal`
  requires `refusal_code`, `fail` requires `failure_reason`, and `blocker`
  requires a `#N`/issue-URL `linked_issue`.
- Artifact paths must be relative, non-empty, without `..`, and not `.`.
- Failure preservation: any `fail` row forces overall `fail`; otherwise any
  `blocker` row forces overall `blocker`; otherwise overall is `pass`.
- JSON files with duplicate object keys are rejected fail closed.

Validate the skeleton shape offline once filled (no host access, no scenario
execution):

```bash
python3 -B "$HARNESS" validate-run-record --record <run-record.json> \
  --artifact-base <artifact-dir>
```

## 4. Offline run-bundle sealing and integrity validation

`seal-run-bundle` and `validate-run-bundle` are strictly offline
artifact-integrity preparation helpers for an existing initialized/written run
bundle. They do not execute scenarios, touch host state, invoke subprocesses or
network, create evidence, or change any qualification, approval, enablement,
closure, release, or issue status. Because they are strictly offline they remain
usable while `CHV_WINDOW_HOST_MARKER` is present (unlike host-interacting
commands). `SHA256SUMS` is local integrity metadata only: it is not evidence,
not a signature/authorization, and makes no qualification claim.

```bash
python3 -B "$HARNESS" seal-run-bundle --bundle-dir <existing-bundle-dir>
python3 -B "$HARNESS" seal-run-bundle --bundle-dir <existing-bundle-dir> --json
python3 -B "$HARNESS" validate-run-bundle --bundle-dir <existing-bundle-dir>
python3 -B "$HARNESS" validate-run-bundle --bundle-dir <existing-bundle-dir> --json
```

Path and bundle-shape rules (all fail closed):

- `--bundle-dir` must be absolute, normalized (no `.` or `..`, no `//`, no
  trailing `/`), contain no symlink components, and exist as a real directory.
  The bundle directory itself must be owned by root or the effective user and
  must not be group/other-writable without the sticky bit, consistent with the
  ancestor-directory check.
- The bundle must contain `run-record.json`, the required `artifacts/`
  directory, and only regular files that are `run-record.json` or unique paths
  referenced by `rows[].artifacts` (plus `SHA256SUMS` when validating).
  Symlinks, special files (including FIFOs), unreferenced files, and
  directories other than the bundle root, `artifacts/`, and referenced
  subdirectories are rejected. Leaf files are opened non-blocking
  (`O_NONBLOCK`) and verified as regular with `fstat` before reading, so
  FIFO/special entries fail closed promptly instead of blocking.
- `run-record.json` is loaded and validated with the existing run-record
  validation at `artifact_base=<bundle-dir>`; an unfilled `init-run-bundle`
  skeleton is still rejected.
- Artifact paths must be relative normalized POSIX paths without empty, `.`, or
  `..` segments, must be valid UTF-8 (lone surrogates/non-UTF-8 references are
  rejected), and must not contain whitespace, control characters, or backslash,
  so `SHA256SUMS` line parsing is unambiguous. `SHA256SUMS` is reserved and
  cannot be used as an artifact path.

`seal-run-bundle` behavior:

- Refuses an existing `<bundle-dir>/SHA256SUMS` (regular file, symlink, or
  directory) without overwriting or mutating it, preserving the bundle files.
- Writes deterministic GNU-style `SHA256SUMS` at the bundle root with entries
  sorted lexicographically by relative path, covering `run-record.json` and
  every unique referenced artifact path. Each line is
  `<64 lowercase hex sha256>  <relative path>\n` (two spaces) and the file
  verifies with `sha256sum -c --strict SHA256SUMS` from the bundle root.
- Creates `SHA256SUMS` exclusively with
  `O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC`, mode `0600`, and removes a partial
  file on write failure. It does not modify `run-record.json` or artifacts.
  The `run-record.json` digest is bound to the exact raw bytes read and
  validated for this operation rather than reopening/re-reading the file.
- `--json` emits the deterministic schema
  `chv-nested-lab-run-bundle-seal-v1`, `mode: offline-seal`, `offline: true`,
  `is_evidence: false`, `executes_scenarios: false`, `host_access: false`,
  bundle path, run id/profile/commit/overall status, `entry_count`,
  `sha256sums_path`, and `sha256sums_sha256` (the digest of `SHA256SUMS`
  itself).

`validate-run-bundle` behavior:

- Enforces the same bundle path and file-shape rules and requires
  `<bundle-dir>/SHA256SUMS` to be a regular non-symlink file.
- Strictly parses exactly one line per expected entry (`run-record.json` plus
  unique referenced artifacts), rejecting blank, malformed, duplicate,
  absolute, `..`, unknown, missing, or extra lines, non-lowercase digests, and
  non-two-space separators.
- Recomputes SHA-256 for every entry and fails closed on any mismatch, missing
  file, symlink, or unreferenced bundle change, and revalidates the run-record
  structure. The `run-record.json` digest is bound to the exact raw bytes read
  and validated for this operation rather than reopening/re-reading the file.
- `--json` emits the deterministic schema
  `chv-nested-lab-run-bundle-validate-v1`, `mode: offline-validate`, the same
  offline/non-evidence fields, and the entry count, `SHA256SUMS` path, and
  digest.

Preserved-file rule and non-claim caveats: sealing or validating a bundle never
modifies `run-record.json`, artifacts, documentation, evidence files, or any
issue/release status, and creates no evidence document. Re-sealing an already
sealed bundle is refused rather than overwriting its `SHA256SUMS`.

## 5. Stop and non-claim checklist

- Stop and preserve logs/state before recording anything beyond `fail` or
  `blocker` if any prerequisite/gate is missing, a forbidden outcome is
  observed, cleanup refuses or finds residue, or a host guard is not already
  satisfied.
- Never broad-sweep host links/processes or force-delete affected paths.
- This prep note adds no live results and makes no capability, qualification,
  approval, enablement, closure, HA, automatic-failover, multi-host support,
  live-migration, blackout-SLO, 5-node-live, or release claim.

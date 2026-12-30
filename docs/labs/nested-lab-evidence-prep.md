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

## 4. Stop and non-claim checklist

- Stop and preserve logs/state before recording anything beyond `fail` or
  `blocker` if any prerequisite/gate is missing, a forbidden outcome is
  observed, cleanup refuses or finds residue, or a host guard is not already
  satisfied.
- Never broad-sweep host links/processes or force-delete affected paths.
- This prep note adds no live results and makes no capability, qualification,
  approval, enablement, closure, HA, automatic-failover, multi-host support,
  live-migration, blackout-SLO, 5-node-live, or release claim.

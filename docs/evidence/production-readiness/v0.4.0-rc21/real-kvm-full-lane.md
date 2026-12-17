# Exact-tag real-KVM full lane (m4.3–m4.8) — v0.4.0-rc.21

**Status:** `FAILED` — the exact-tag full KVM lane failed all six scenarios on
the published `v0.4.0-rc.21` ref. The artifact is **blocked and unqualified**.

## Candidate and release evidence

- **Candidate:** `v0.4.0-rc.21`.
- **Tag object:** `719f716d0445d0232f61bca3b190f3bbe6c85662`.
- **Tag commit:** `6e65a14b5a0b7dc133c93496ee2e665b346a4cd0` — the commit the
  exact-tag lane measured, not a branch head.
- **Published:** `2026-12-17T15:31:45Z`
  ([GitHub release](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.21)).
- **Release workflow:** [run 50080953322](https://github.com/o3kio/chv/actions/runs/50080953322),
  completed successfully.
- **Published tarball SHA-256:**
  `612b88ee63e36bff0577cb54d974531005f8f385e9690acb034d61b0e986513e`;
  signatures and attestations are verified separately in
  [release verification](release-verification.md). Verified provenance does not
  make this artifact viable.

## Tag contents and blocker

The `v0.4.0-rc.20`→`v0.4.0-rc.21` tag diff contains **only** `CHANGELOG.md`
and `scripts/integration/qual/m4.3-lifecycle.sh` (#1098). In particular, rc.21
does **not** contain:

- **#1096**, the Core nodecache migration fix accepting and validating the
  node-local `node_credential_path`; or
- **#1095**, the qualification `deploy.sh` provisioning of the
  credential-encryption key.

Consequently rc.21 has the same **#1054 startup blocker** as rc.20: after
per-node credential enrollment, the Core-managed agent rejects the node-local
`node_credential_path` while importing its cache and cannot start to report
observed state. The rc.21 tag is immutable and must not be moved. A corrected
candidate is required; the rc.21 tag cannot be repaired in place.

## Exact-tag lane

- **Run:** [50093303894](https://github.com/o3kio/chv/actions/runs/50093303894),
  `nightly-kvm-qualification.yml`, `lane=full`, ref `v0.4.0-rc.21`, commit
  `6e65a14b`.
- **Started:** `2026-12-17T15:49:39Z`; **completed:**
  `2026-12-17T16:01:23Z`; **conclusion:** `failure`.
- **Environment:** dedicated isolated Ubuntu 24.04.5 LTS KVM guest VM
  `chv-qual-runner`, kernel `6.8.0-147-generic`, 12 vCPU, 23 GiB RAM,
  `/dev/kvm`, `kvm_amd nested=1`, and an ephemeral GitHub Actions runner. This
  is the CI qualification guest, **not** bare metal or a field host.

## Results

| Scenario | Result | rc | Duration | `TenantReady` gates reached |
|---|---|---:|---:|---:|
| `m4.3-lifecycle` | **fail** | 1 | 75 s | 0 |
| `m4.4-network` | **fail** | 1 | 73 s | 0 |
| `m4.5-storage` | **fail** | 1 | 74 s | 0 |
| `m4.6-migration` | **fail** | 1 | 76 s | 0 |
| `m4.7-faults` | **fail** | 1 | 75 s | 0 |
| `m4.8-perf-soak` | **fail** | 1 | 74 s | 0 |

Every scenario failed at **agent enrollment** because the qualification
control plane had no credential-encryption key: the rc.21 tag lacks #1095.
**Zero `TenantReady` gates were reached** across the lane. These are failed
exact-tag results, not pending results and not qualification evidence.

Evidence artifact digests:

```text
nightly-kvm-full-50093303894         sha256:ae73121405768811a60acd67c9c448417113d374f14c847e787bdfac722d21e7
nightly-kvm-full-50093303894-results sha256:92d305c749916deab0d4f2b6981c66b15a147c9b24cafaa97b5600b30fe54db1
```

## Pre-tag smoke (not exact-tag evidence)

- [Run 50078694554](https://github.com/o3kio/chv/actions/runs/50078694554) —
  `workflow_dispatch` `full` with `scenarios=m4.3-lifecycle` on `6040973a`.
- `6040973a` is a **main tree containing #1094, #1095, #1096, and #1098**. It
  is **not** the rc.21 tag tree. The earlier claim that it was the rc.21 tree
  except for release-branch/documentation changes was false and is withdrawn.
- Result: `m4.3-lifecycle` **pass**, rc `0`, `439 s`. This exercised the
  second-start VMM assertion fix (#1098) on that main tree and was
  authorisation smoke evidence only. It is **not exact-tag evidence**, does not
  cover the rc.21 tag's missing #1095/#1096 changes, and does not make rc.21
  viable.
- Artifact set: `nightly-kvm-full-50078694554` and
  `nightly-kvm-full-50078694554-results`.

## Warnings and failure classification

The lane-wide failure boundary is the missing credential-encryption key (#1095)
and the resulting agent-enrollment failure. No additional warning class, passing
scenario, or `TenantReady` outcome is claimed from this run.

## What this does and does not claim

- This page records only the six failed M4 scenario results on the rc.21
  product tree in the dedicated CI KVM guest, including the exact-tag run on
  the published tag. It claims no passing rc.21 scenario.
- It does **not** claim bare-metal or field evidence; the host is an isolated
  KVM guest using nested virtualization.
- It does not open or complete the rc.21 Stage C window and does not qualify
  `v0.4.0` or the candidate overall. Stage C is **not open**, stable `v0.4.0`
  is **not tagged**, and any future Stage C clean-install/day-1/field record
  must start from a corrected published artifact.
- It does not claim fresh-host install/upgrade/uninstall coverage. That lane is
  [NOT RUN](fresh-host-qualification.md) for rc.21 because this exact-tag lane
  failed and the artifact is blocked.
- It does not claim multi-host operation or any cluster-1.0 capability, and
  does not transfer rc.20 or earlier evidence to rc.21.
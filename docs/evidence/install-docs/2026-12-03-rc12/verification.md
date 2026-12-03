# Install documentation refresh — verification record

- **Date:** 2026-12-03
- **Scope:** `README.md` install section, `docs/install/`, the install
  sections of `docs/DEPLOYMENT.md`, `docs/PACKAGING.md`, and
  `docs/release/current-status.md`
- **Plan:** [Quickstart & installation documentation refresh](../../../plans/2026-12-03-quickstart-installation-docs-refresh.md)
- **Implementation PRs:** [#808](https://github.com/o3kio/chv/pull/808)
  (Phase 0), [#809](https://github.com/o3kio/chv/pull/809) (Phase 1),
  [#810](https://github.com/o3kio/chv/pull/810) (Phase 2), and the
  guardrails PR that adds this record.

This record separates checks run against the documentation in this refresh
from runtime evidence produced earlier by the release qualification lanes. No
new host install was performed for the documentation PRs, and none is claimed
below.

## Static checks run on the documentation PRs

| Check | Command | Result |
|---|---|---|
| Shell syntax of the touched installers | `bash -n scripts/install.sh scripts/quick-install.sh scripts/dev-install.sh` | pass |
| Whitespace/conflict scan | `git diff --check` | pass |
| Repository-relative links and heading anchors | `python3 -B scripts/check-docs-links.py` | pass |
| Markdown table-pipe consistency, fence balance, trailing whitespace | ad-hoc parser over the changed Markdown files | pass (0 findings) |
| Installer/docs truth review | source reads of `scripts/install.sh`, `scripts/quick-install.sh`, `packaging/`, `docs/examples/`, control-plane/BFF routes | pass (findings fixed in the PRs) |

The link/anchor check is now a CI job (`Documentation links`) and a local
target (`make docs-check`). It defaults to the install documentation surface:
`README.md`, `docs/install/`, `docs/DEPLOYMENT.md`, `docs/PACKAGING.md`, and
`docs/release/current-status.md`.

## Runtime evidence reused (not produced by the docs PRs)

The qualified-path and quick-install claims are backed by the published
`v0.4.0-rc.12` qualification runs. The docs link the release-status page
rather than restating the whole campaign.

| Evidence | Result | Source |
|---|---|---|
| Exact-tag real-KVM lane, `v0.4.0-rc.12` | 6/6 pass | [field qualification § deployment](../../production-readiness/v0.4.0/field-qualification/01-deployment.md) and [artifacts/12-rc12-tag-lane](../../production-readiness/v0.4.0/field-qualification/artifacts/12-rc12-tag-lane/summary.md) |
| Fresh-host lane, `v0.4.0-rc.12` (container tier, no `/dev/kvm`) | 4/4 pass | [artifacts/13-rc12-fresh-host-lane](../../production-readiness/v0.4.0/field-qualification/artifacts/13-rc12-fresh-host-lane/summary.md) |
| Field `install.sh --wipe` from the published tarball | `install_rc=0`; node `TenantReady`; schema 71 | [field qualification § rc.12 clean install](../../production-readiness/v0.4.0/field-qualification/01-deployment.md#rc12-clean-install-2026-12-03--live-window) |

The docs keep the tier labels honest: the qualified `install.sh` path is
`[QUALIFIED — KVM-VERIFIED]`, the `quick-install.sh` path is
`[CONTAINER-VERIFIED]`, package install/upgrade/remove mechanics are
`[CI-VERIFIED]`, and the manual TLS/auth/edge configuration in the package
guides is `[CODE-SUPPORTED, UNQUALIFIED]`.

## Claims deliberately not runtime-tested here

| Claim | Status | Why |
|---|---|---|
| Unpinned `install.sh` resolves `0.3.0`, whose control plane serves no Web UI | source-confirmed, not re-run | `releases/latest` still points at `v0.3.0`; the docs pin `0.4.0-rc.12` instead of publishing a known-broken default. A runtime replay is tracked in the plan as follow-up evidence. |
| Unpinned `quick-install.sh` resolves `0.3.0` and fails the `0.4.0` floor | source-confirmed; the same floor is exercised by the fresh-host lane for supported tags | The failure text and floor are in `scripts/quick-install.sh`; the docs show the exact message. |
| `quick-install.sh --dry-run` mutates nothing | not re-run | Would require a disposable host; the flag is documented from the script's own dry-run branch. |
| Manual `.deb`/`.rpm` first start reaches a working stack | package mechanics are CI-tested; manual TLS/auth/edge remains unqualified | The guides label the boundary and do not claim a turnkey package deployment. |

Update this record when a follow-up run closes one of these gaps. Do not
promote a tier or remove a caveat without linking the run that supports it.

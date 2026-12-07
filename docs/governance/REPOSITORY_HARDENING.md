# Repository Hardening Checklist

This checklist covers repository-level protections for the CHV project. Items marked **(file)** are enforced by files in the repo. Items marked **(admin)** require a repository admin to configure in GitHub settings.

> **Status (2026-10-03):** the `protect-main` ruleset is enforced on `main`. The branch-protection controls in section 1 and the CODEOWNERS review requirement (6.2) are active. See [`BRANCH_PROTECTION.md`](./BRANCH_PROTECTION.md) for the ruleset contents and activation evidence. (BRANCH_PROTECTION.md's own status note flips from "staged" to "active" when the activation-record PR merges.)

---

## 1. Access Control

| # | Control | Status | How |
|---|---------|--------|-----|
| 1.1 | Default branch is `main` | ✅ | Already configured |
| 1.2 | Direct pushes to `main` are blocked | ✅ | `protect-main` ruleset requires a pull request |
| 1.3 | PR requires at least 1 approval | ✅ | `protect-main` ruleset (`required_approving_review_count: 1`) |
| 1.4 | CODEOWNERS review is required | ✅ | `protect-main` ruleset requires code-owner review; see `.github/CODEOWNERS` |
| 1.5 | Stale approvals are dismissed on new commits | ✅ | `protect-main` ruleset |
| 1.6 | All conversations must be resolved before merge | ✅ | `protect-main` ruleset |
| 1.7 | Signed commits are required | ✅ | `protect-main` ruleset (`required_signatures`) |
| 1.8 | Administrators are subject to the same rules | ✅ | `protect-main` has no bypass actors, so administrators merge under the same review and status-check rules. `protect-tags` deliberately grants the repository-admin role a bypass for release tag creation (see 3.2 below) |
| 1.9 | Force pushes are blocked on `main` | ✅ | `protect-main` ruleset (`non_fast_forward`) |
| 1.10 | Branch deletion is blocked on `main` | ✅ | `protect-main` ruleset (`deletion`) |

All controls from 1.2 to 1.10 are enforced by the active `protect-main` ruleset (see [`BRANCH_PROTECTION.md`](./BRANCH_PROTECTION.md)).

---

## 2. CI / Workflow Security

| # | Control | Status | How |
|---|---------|--------|-----|
| 2.1 | Workflows have minimal explicit permissions | ✅ | `permissions: contents: read` in all workflows that do not publish; elevated permissions only in publishing jobs |
| 2.2 | `GITHUB_TOKEN` has restricted default permissions | **(admin)** | Settings → Actions → Workflow permissions → Read repository contents and packages |
| 2.3 | Only actions from GitHub-verified creators are allowed | **(admin)** | Settings → Actions → Allow o3kio, and select non-GitHub-verified actions (review monthly) |
| 2.4 | Self-hosted runner labels are restricted | **(admin)** | `integration-kvm.yml` uses `chv-kvm`; ensure only trusted runners advertise this label |
| 2.5 | Workflow `workflow_dispatch` inputs are validated | ✅ | `release.yml` validates version format; `package-nightly.yml` has dry-run mode |

### Workflow permission audit

| Workflow | Workflow-level permissions | Job-level elevation |
|----------|---------------------------|---------------------|
| `ci.yml` | `contents: read` | None |
| `proto.yml` | `contents: read` | None |
| `security.yml` | `contents: read`, `issues: write`, `checks: write` | None |
| `package-pr.yml` | `contents: read` | None |
| `package-nightly.yml` | `contents: read` | `publish-github`: `contents: write`; `publish-repo`: environment-gated |
| `integration-kvm.yml` | `contents: read` | None |
| `release.yml` | `contents: read` | `release`: `contents: write`, `attestations: write`, `id-token: write` (environment-gated); `publish-repo`: environment-gated |

---

## 3. Release / Tag Safety

| # | Control | Status | How |
|---|---------|--------|-----|
| 3.1 | Only tags trigger releases | ✅ | `release.yml` triggers on `push: tags:`; manual `workflow_dispatch` without a version builds without releasing |
| 3.2 | Version tags (`v*`) are protected | ✅ | Active `protect-tags` ruleset restricts creation, update, and deletion of `refs/tags/v*`; its one bypass actor is the repository-admin role (`bypass_mode: always`), which matches release authority. `apply-tag-protection.sh` declares that bypass, so re-applying the ruleset preserves it. Verify with `apply-tag-protection.sh --audit`. |
| 3.3 | Release publishing requires environment approval | ✅ | The `release`/`sign` jobs declare `environment: production`/`rc`, and every release environment (`rc`, `production`, `rc-repo`, `production-repo`) has a required-reviewer `protection_rule` listing both maintainers with `prevent_self_review=false` (verified 2026-12-05; see `docs/release/release-process.md`). |
| 3.4 | Package repo publishing requires separate environment | ✅ | `publish-repo` job uses `production-repo` or `rc-repo` |
| 3.5 | Changelog is required for stable releases | ✅ | `release.yml` validates CHANGELOG.md before building |
| 3.6 | Smoke and lifecycle tests gate publishing | ✅ | `release.yml` package job runs smoke/lifecycle tests before release job starts |
| 3.7 | Artifacts are checksummed and signed | ✅ | `SHA256SUMS` + GPG (configured 2026-12-01) + Cosign (not configured). A stable tag always requires a signature; RCs require one while `CHV_REQUIRE_SIGNING=1`, as it is today. |
| 3.8 | SBOM and provenance attestations are generated | ✅ | `anchore/sbom-action` + `actions/attest-build-provenance` |

---

## 4. Secret Leak Prevention

| # | Control | Status | How |
|---|---------|--------|-----|
| 4.1 | No secrets committed to the repo | ✅ | Regular review; no credential files in source |
| 4.2 | GitHub secret scanning is enabled | **(admin)** | Settings → Security → Secret scanning → Enable |
| 4.3 | Push protection for secrets is enabled | **(admin)** | Settings → Security → Secret scanning → Push protection |
| 4.4 | No `secrets.` values are logged in workflows | ✅ | Reviewed in all workflows |
| 4.5 | Self-hosted runners do not persist state between runs | **(admin)** | KVM runners must clean workspace after each job |

### Pre-commit hook recommendation

Install locally to catch accidents before push:

```bash
# Using detect-secrets (Yelp) or git-secrets (AWS)
pip install detect-secrets
detect-secrets scan > .secrets.baseline
detect-secrets hook --baseline .secrets.baseline
```

Or add to `.pre-commit-config.yaml`:

```yaml
repos:
  - repo: https://github.com/Yelp/detect-secrets
    rev: v1.5.0
    hooks:
      - id: detect-secrets
        args: ['--baseline', '.secrets.baseline']
```

> **Note:** CHV does not currently use `pre-commit`. This is a recommended optional step for contributors.

---

## 5. Dependency / Supply Chain

| # | Control | Status | How |
|---|---------|--------|-----|
| 5.1 | Dependabot is enabled for Cargo, npm, and GitHub Actions | ✅ | `.github/dependabot.yml` |
| 5.2 | Security updates are grouped separately from version updates | ✅ | `cargo-security`, `npm-security`, `actions-security` groups |
| 5.3 | `cargo audit` runs on every PR | ✅ | `.github/workflows/security.yml` runs on every PR — no path filter, because `protect-main` requires its checks |
| 5.4 | `cargo deny` runs on every PR | ✅ | `.github/workflows/security.yml` runs on every PR — no path filter, because `protect-main` requires its checks |
| 5.5 | `cargo deny` is configured (`deny.toml`) | ✅ | At repo root |
| 5.6 | Action versions are pinned to commit SHAs | ✅ | Third-party `uses:` lines pin immutable commit SHAs with the moving tag in a trailing comment (pin policy in `.github/dependabot.yml`) |

### Advisory triage cadence

`security.yml` runs `cargo-audit` and `cargo-deny` on every pull request, on
every push to `main`, and on a **daily 06:00 UTC schedule**. `cargo-audit`
reads the lockfile (`.cargo/audit.toml`); `cargo-deny` runs the
`advisories`, `bans`, `licenses`, and `sources` checks independently
(`deny.toml`) with `--warn unmaintained`. Both must pass. The scheduled run is
what catches a newly disclosed advisory on already-merged code.

| Cadence | Action | Evidence/recording |
|---|---|---|
| **Daily (automated)** | Scheduled `security.yml` run against `main` at 06:00 UTC | Actions run history; workflow `schedule.cron` |
| **Weekly** | Review the scheduled runs; a red scheduled run means a newly disclosed advisory or a gate regression on merged code. File/fix an issue and confirm the next run is green. | Linked issue/PR; the failing Actions run |
| **Monthly** | Reconcile both ignore sets against the tools: `cargo deny check advisories` and `cargo audit` locally. Remove ignores that no longer match; confirm every remaining entry still documents (a), (b), (c). | `deny.toml` / `.cargo/audit.toml` comments; the reconciling PR |
| **Per new advisory** | Decide applicability and mitigation within the severity window in [`SECURITY.md`](../../SECURITY.md): Critical 7 days, High 30 days, Medium 60 days, Low best effort. | Issue with the advisory ID, affected crate/version, and decision |
| **On ignore removal** | Delete the entry and add a dated `Removed YYYY-MM-DD (...)` comment naming the reason and issue/PR. Re-run the gate. Do not leave a stale "just in case" entry. | `deny.toml` / `.cargo/audit.toml`; `unused-ignored-advisory = "deny"` makes staleness fail |

Rules that make this cadence enforceable:

- **Vulnerabilities fail; unmaintained warns.** `deny.toml` denies
  vulnerabilities and yanked versions, and warns on unmaintained crates by
  standing policy so a migration does not block unrelated PRs. An unmaintained
  advisory still needs a monthly decision: migrate, or record why the crate is
  acceptable and when the exception ends.
- **Stale ignores are policy debt.** `unused-ignored-advisory = "deny"` turns
  an ignore that no longer matches the graph into a gate failure. This is why
  the monthly reconciliation is not optional.
- **The two ignore sets are intentionally different.** `cargo-audit` walks the
  raw lockfile with no reachability filtering; `cargo-deny` walks the
  feature-aware graph. A crate can be unreachable in the build graph (no
  `deny.toml` entry) yet present in `Cargo.lock` (an `audit.toml` entry is
  needed). Reconcile each file against its own tool; do not blind-mirror them.
- **Every ignore documents three things:** (a) why the advisory is
  non-applicable to CHV's runtime/threat model, (b) an upstream tracking link
  (or "no upstream fix" with rationale), and (c) the removal condition. The
  convention is stated at the top of `deny.toml`; reviewers enforce it because
  the file format cannot.
- **Record removals, not just additions.** A dated removal comment is the
  audit trail that the exception was retired deliberately rather than dropped
  when it stopped matching.

Escalate a suspected exploitable vulnerability through the private channel in
[`SECURITY.md`](../../SECURITY.md), not a public issue.

---

## 6. CODEOWNERS and Review Governance

| # | Control | Status | How |
|---|---------|--------|-----|
| 6.1 | CODEOWNERS file exists and is valid | ✅ | `.github/CODEOWNERS` |
| 6.2 | CODEOWNERS review requirement is enabled | ✅ | `protect-main` ruleset requires code-owner review |
| 6.3 | CODEOWNERS owners have write access | ✅ | `.github/CODEOWNERS` names `@o3kio/devs` on every path. The team is visible, attached with `push` permission, and contains both active maintainers (checked 2026-12-06). Verification: [`CODEOWNERS_TEAMS.md`](./CODEOWNERS_TEAMS.md) |
| 6.4 | Admin-only paths (`.github/`, `SECURITY.md`, governance records) require review by a code owner | ✅ | `.github/CODEOWNERS` `@o3kio/devs` entries |

### Team inventory

CODEOWNERS enforcement is active with team ownership. The `o3kio` `devs` team
is visible, attached with write (`push`) access, and contains both maintainers
(checked 2026-12-06). The area teams below are intended but **do not exist
now**; do not put one in CODEOWNERS until
[`CODEOWNERS_TEAMS.md`](./CODEOWNERS_TEAMS.md) confirms it is visible and has
write access.

| Team | Purpose | Approximate size |
|------|---------|-----------------|
| `@o3kio/devs` (active code owner) | General maintainers; repository write access | 2 |
| `@o3kio/chv-admins` (planned) | Repository governance, CI, security policy | 2–3 |
| `@o3kio/chv-maintainers` (planned) | Rust backend, control plane, protobuf | 3–5 |
| `@o3kio/chv-frontend` (planned) | SvelteKit UI, backend-for-frontend (BFF) integration | 2–3 |
| `@o3kio/chv-ops` (planned) | Deployment, packaging, install scripts | 2–3 |
| `@o3kio/chv-architecture` (planned) | ADRs, specs, design docs | 2–3 |

---

## 7. Audit and Monitoring

| # | Control | Status | How |
|---|---------|--------|-----|
| 7.1 | Audit log is retained (GitHub Enterprise / Organization) | **(admin)** | Organization-level setting |
| 7.2 | Failed login / access attempts are monitored | **(admin)** | Organization-level security insights |
| 7.3 | Self-hosted runner health is monitored | **(admin)** | Runner admin dashboard; `integration-kvm.yml` uploads logs on failure |

---

## Quick Start for Admins

1. Create the GitHub teams listed above (see
   [`CODEOWNERS_TEAMS.md`](./CODEOWNERS_TEAMS.md) for the required visibility
   and access checks).
2. Branch protection is already enforced (`protect-main`, active since 2026-10-03). Re-apply the ruleset definition with `./scripts/github-setup/apply-branch-protection.sh`.
3. Verify tag protection: run `./scripts/github-setup/apply-tag-protection.sh --audit`. The ruleset is already active; re-apply without `--audit` only to repair drift. The script declares the repository-admin bypass, so re-applying keeps tag cutting working instead of silently stripping it.
4. Enable secret scanning and push protection in repository settings.
5. Restrict default `GITHUB_TOKEN` permissions to read-only.
6. Verify: run `./scripts/github-setup/verify-settings.sh`.

---

## Related Documents

- [`BRANCH_PROTECTION.md`](./BRANCH_PROTECTION.md) — detailed branch/tag protection rules
- [`.github/CODEOWNERS`](../../.github/CODEOWNERS) — code ownership mapping
- [`SECURITY.md`](../../SECURITY.md) — vulnerability reporting and severity classification
- [`docs/release/PIPELINE.md`](../release/PIPELINE.md) — release engineering details

# CODEOWNERS team ownership

> **Status (2026-12-06): MIGRATED.** `.github/CODEOWNERS` names the visible
> `@o3kio/devs` team on every path. The team is attached to `o3kio/chv` with
> write (`push`) permission and contains both active maintainers,
> `@senolcolak` and `@zoorpha`. The individual handles were removed after the
> team permission was verified. The `protect-main` ruleset still requires
> code-owner review.

This document records the verified team state, what changed, how to re-verify
it, and how to roll back. The historical migration plan is preserved at the end
for context.

## Current state (verified 2026-12-06)

```bash
gh api orgs/o3kio/teams --jq '.[] | {slug, name, privacy}'
# {"slug":"devs","name":"devs","privacy":"closed"}

gh api orgs/o3kio/teams/devs/members --jq '.[].login'
# senolcolak
# zoorpha

gh api repos/o3kio/chv/teams --jq '.[] | {slug, permission}'
# {"slug":"devs","permission":"push"}
```

Read the results as follows:

- `devs` is **visible** (`privacy: closed`); secret teams are not valid code
  owners.
- `permission: push` is repository write access — the minimum GitHub requires
  for a team to act as a code owner.
- Team membership matches [`MAINTAINERS.md`](../../MAINTAINERS.md). A team is
  only a routing handle; maintainer status is still defined by that file.
- The organization-level `permission: pull` on the team object is only the
  default for newly added repositories. It is not this repository's access;
  `repos/o3kio/chv/teams` is the authoritative check.

`protect-main` still requires code-owner review:

```bash
RULESET_ID=$(gh api repos/o3kio/chv/rulesets \
  --jq '.[] | select(.name=="protect-main") | .id')
gh api "repos/o3kio/chv/rulesets/${RULESET_ID}" \
  --jq '.rules[] | select(.type=="pull_request") | .parameters.require_code_owner_review'
# true
```

## What changed

| Date | Change |
| ---- | ------ |
| 2026-12-05 | Team `devs` created with `@senolcolak` and `@zoorpha`; not attached to the repository. CODEOWNERS stayed on individual handles. |
| 2026-12-06 | Attached `devs` to `o3kio/chv` with `push` permission and verified the repository team list. |
| 2026-12-06 | Replaced every `@zoorpha @senolcolak` entry in `.github/CODEOWNERS` with `@o3kio/devs`. |

The switch is safe because the team membership is exactly the two active
maintainers. No path lost an effective owner, and no non-maintainer gained
repository write access.

## Re-verification

Run this before changing team membership or CODEOWNERS, and after any team
visibility or permission change:

```bash
gh api orgs/o3kio/teams/devs --jq '{slug, privacy}'
gh api orgs/o3kio/teams/devs/members --jq '.[].login'
gh api repos/o3kio/chv/teams --jq '.[] | {slug, permission}'
```

Required result: `privacy` is `closed`, the member list matches
`MAINTAINERS.md`, and `permission` is `push` or `admin`. Any `404` or missing
team means GitHub is silently ignoring the CODEOWNERS entry.

Review routing is verified by opening a draft pull request that touches an
owned path and checking that the team appears:

```bash
gh pr view <number> --json reviewRequests,reviewDecision
```

If the team does not appear, treat the migration as broken and follow the
rollback below.

Review routing was verified on 2026-12-06: a pull request touching this file
reported `o3kio/devs` in `gh pr view --json reviewRequests`, and `protect-main`
still required code-owner review.

## Adding or removing a maintainer

The team is the single CODEOWNERS owner, so membership changes are the
ownership change:

1. Record the person in [`MAINTAINERS.md`](../../MAINTAINERS.md) first.
2. Add or remove the person in the `devs` team
   (`gh api --method PUT orgs/o3kio/teams/devs/memberships/<username> -f role=member`,
   or the corresponding DELETE).
3. Re-run the verification above and update `MAINTAINERS.md` if its access
   notes change.
4. Do not add a person to the team to express area interest alone; write access
   is repository-wide.

## Rollback

If the team is removed, made secret, loses write access, or stops triggering
code-owner review:

1. Restore `@zoorpha @senolcolak` in `.github/CODEOWNERS` (both are repository
   administrators, so the entries are immediately effective).
2. Re-run the draft-pull-request check.
3. Fix visibility or permission before retrying the team switch.

A rollback is a repository change and passes the same review and CI gates.

## Intended area teams (not created)

Only `devs` exists. The earlier plan proposed splitting review routing by area.
Those teams are **not** created, and this document does not claim otherwise:

| Intended team | Intended scope |
| ------------- | -------------- |
| `@o3kio/chv-admins` | Repository administration, CI, security policy, `.github/`, `SECURITY.md`, governance records |
| `@o3kio/chv-maintainers` | Rust backend, control plane, `cmd/`, `crates/`, `proto/`, `gen/rust/`, `ebpf/`, migrations |
| `@o3kio/chv-frontend` | Web UI and backend-for-frontend integration, `ui/` |
| `@o3kio/chv-ops` | Deployment, install, packaging, release engineering, `deploy/`, `scripts/`, `packaging/`, `docs/install/`, `docs/release/`, `Makefile`, `VERSION` |
| `@o3kio/chv-architecture` | ADRs, component specs, architecture and design documents, `docs/specs/adr/`, `docs/specs/component/`, `docs/ARCHITECTURE.md`, `DESIGN.md` |

Creating those teams is optional. If they are created, each must be visible and
granted write access before its handle appears in CODEOWNERS, and the
verification above must be repeated.

## Historical migration plan

The original staged plan is kept for context:

1. Create visible teams; keep members restricted to `MAINTAINERS.md`.
2. Grant write (`push`) access; teams are repository-wide, not path-scoped.
3. Add team handles alongside the individual handles (Phase A).
4. After verifying review routing, remove the individual handles (Phase B).
5. Re-check `require_code_owner_review` on `protect-main`, open a draft PR, and
   confirm the team appears in `reviewRequests`.

This migration used the existing `devs` team instead of creating five area
teams, and completed Phase A and Phase B in one change because the team
membership is exactly the two existing code owners.

## Related documents

- [`.github/CODEOWNERS`](../../.github/CODEOWNERS) — enforcement file
- [`GOVERNANCE.md`](../../GOVERNANCE.md) — ownership and bus-factor model
- [`MAINTAINERS.md`](../../MAINTAINERS.md) — maintainer membership source of truth
- [`BRANCH_PROTECTION.md`](BRANCH_PROTECTION.md) — `protect-main` ruleset
- [`REPOSITORY_HARDENING.md`](REPOSITORY_HARDENING.md) — hardening checklist

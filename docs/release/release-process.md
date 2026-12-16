# Release Process

This document describes how CHV release candidates and stable releases are built, tested, and published.

## Release types

| Type | Tag format | Example | GitHub Release | Package channel |
|------|------------|---------|----------------|-----------------|
| **Stable** | `vX.Y.Z` | `v<version>` | Full release | `stable` |
| **RC** | `vX.Y.Z-rc.N` | `v<version>-rc.1` | Pre-release | `rc` |

## Frozen release branches

RCs and stable tags are cut from a frozen branch named
`release/<major>.<minor>` (`v0.4.0` → **`release/0.4`**), never from `main`.
This keeps an open 21–30 day Stage C field window valid while cluster-1.0 /
E-epic product work continues on `main`. Only blocker-class fixes and
explicitly classified lane-only cosmetic/docs changes are backported from
`main` to the release branch, and every backport records an explicit decision
on whether it restarts the window. Policy: #1046.

### Cut and maintain the branch

Prepare the candidate on `main` (version bump, changelog, any pre-cut
screenshots), then cut the release branch once from that candidate commit:
the next RC or final candidate, not an arbitrary older commit. For the current
line the cut point is the prepared `v0.4.0-rc.20` candidate commit.

```bash
# Once per minor line (do not tag main first).
./scripts/release/cut-release-branch.sh --from <candidate-commit> --push

# Inspect / verify the frozen branch.
./scripts/release/check-release-branch.sh name v0.4.0-rc.20    # release/0.4
./scripts/release/check-release-branch.sh check \
  --version v0.4.0-rc.20 --head v0.4.0-rc.20
make release-branch-check
```

The cut script derives the branch from `VERSION` at the cut point and refuses
to move an existing release branch to another commit. Do not force-push or
retag the branch; cut a new `rc.N` on the same branch instead. Historical
per-RC branches (`release/v0.4.0-rc.*`) and pre-policy tags are historical,
unguarded, and left as they are; they are not targets of this policy.

### Backport rules and window-restart classes

`main` continues product development without restriction. A change enters
`release/<major>.<minor>` only as a minimal backport (cherry-pick from `main`
or the smallest equivalent fix), never by merging `main` wholesale. Each
backport PR/commit must state the fix class, changed paths, lanes re-run, and
an explicit **Window restart: yes/no** decision with rationale; a backport
without that decision is not mergeable.

| Fix class | Examples | Backport? | Candidate / lanes | Stage C window |
|---|---|---|---|---|
| **Blocker — data loss / integrity** | Clean-install, upgrade, or removal loses/corrupts acknowledged writes, migrations, package/authority state, or identity data | Yes, blocker-only | New `rc.N`; exact-tag real-KVM 6/6 + fresh-host 4/4 on the new tag; update RC support matrix | **Restart** the 21–30 day window from a clean install of the new `rc.N` |
| **Blocker — lifecycle authority / state truth** | VM lifecycle authority (start/stop/delete vs VMM truth), guest boot/NIC/DHCP path, agent/nwd recovery, upgrade/uninstall safety, shipped security blocker | Yes, blocker-only | New `rc.N`; exact-tag real-KVM 6/6 + fresh-host 4/4 on the new tag; update RC support matrix | **Restart** the window from a clean install of the new `rc.N` |
| **Installer / packaging cosmetic** | Help/error copy, progress/log wording, package description/metadata that do not change install/removal/upgrade/runtime semantics | Yes, with explicit decision | New `rc.N`; re-run affected exact-tag lane(s): fresh-host for installer/package, KVM too if any runtime path changed | **Explicit decision:** no restart only when runtime/lifecycle/install behavior is unchanged and the rationale is recorded; otherwise restart |
| **Docs / support matrix / changelog** | `docs/**`, `CHANGELOG.md`, release notes, support matrix | Yes, docs-only | No new RC when applied after the final RC (stable-prep docs-only delta); if a new tag is cut, re-run affected exact-tag lanes | **No restart**; only `docs/**` + `CHANGELOG.md` may differ from the final RC at the stable tag |
| **Everything else** | Features, refactors, dependency/toolchain churn, cluster-1.0 / E-epic work | **No** — stays on `main` for the next release line | None for this line | Does not move the release branch or invalidate the window |

### Exact-tag lanes and support matrix target

Exact-tag qualification and the support matrix target `release/<major>.<minor>`:

- Dispatch the lanes on the **exact tag** from the release branch
  (`gh workflow run ... --ref v<version>-rc.N -f lane=full`). Tags cut under
  this policy carry the release-branch guard in their qualification workflows;
  each run refreshes `origin/release/<major>.<minor>` and fails closed if the
  tag is not contained in it. Scheduled `main` nightly runs are not exact-tag
  evidence.
- Pre-policy tags are historical and **unguarded**: their tagged qualification
  workflows predate the guard and are not rewritten, so dispatching
  `v0.4.0-rc.19` on itself still runs its old unguarded workflow. Such a run
  is not policy-compliant exact-tag evidence and does not constitute a new
  qualification. The current `release.yml` itself fails closed when it checks
  out a pre-policy tag because that tagged tree lacks
  `scripts/release/check-release-branch.sh` (and pre-gate stable trees also
  lack `scripts/check-rc-drift.sh`).
- Write the support matrix on the release branch as
  `docs/release/v<version>-rc.N-support-matrix.md` (for the current line:
  `docs/release/v0.4.0-rc.20-support-matrix.md` on `release/0.4`). It may be
  part of the docs-only stable-prep commit after the final RC.
- Record evidence against the exact tag; never transfer evidence between
  candidates. `main` merges do not invalidate the release branch's window.

### Stable-prep docs-only rule

The final-RC drift boundary still applies, now on the release branch: between
the final qualified `v<version>-rc.N` and the stable tag `v<version>`, only
`docs/**` and `CHANGELOG.md` may differ. Both the final RC and the stable tag
must be contained in `release/<major>.<minor>`. `make check-rc-drift` and
`release.yml` enforce the drift gate and branch containment; there is no skip
flag. After publication, carry the docs/changelog updates back to `main` as a
docs-only change (never merge the release branch wholesale).

## Preparing a release

Everything in this section happens **before** the final release candidate is
cut, on `main` before the frozen release branch is cut (or as a backport on the
release branch when a later `rc.N` is needed). After the final RC tag exists,
only `docs/**` and `CHANGELOG.md` may change — the version bump and source
edits belong inside the candidate, and the final-RC drift gate rejects a
stable-prep tree that touches anything else.

### 1. Version bump

Update the project version before tagging:

```bash
# Bump the patch version
make bump-version BUMP_TYPE=patch

# Or bump the minor version
make bump-version BUMP_TYPE=minor
```

This updates:
- `VERSION` file
- All `Cargo.toml` files
- `ui/package.json` and `ui/package-lock.json`
- The UI sidebar version label
- Version references in `README.md`, `docs/DEPLOYMENT.md`, and `scripts/install.sh`
- `Cargo.lock`

### 2. Update CHANGELOG.md

Add a section for the new version:

```markdown
## [<version>] - YYYY-MM-DD

### Added
- ...

### Fixed
- ...
```

Stable releases **require** a changelog entry. The CI workflow fails if it is missing.

### 3. Schema-bump checklist (architecture model)

If this release adds, removes, or renames a required field on `chv_architecture_validate::model::CHVArchitecture`, update the six embedded starter topology YAMLs in `crates/chv-controlplane-seed/fixtures/` atomically. The seeder fails closed on a fixture that does not parse. A bumped schema with stale fixtures takes the control plane down on first boot.

Run the per-fixture round-trip suite as a release-cut gate:

```bash
cargo test -p chv-controlplane-seed --test fixtures_round_trip
cargo test -p chv-controlplane-seed --test seed_idempotency
```

If `fixtures_round_trip` fails, update each affected starter YAML to satisfy the new schema, re-run, and only then proceed to the commit-and-push step. The starter YAMLs are checked-in source — never hand-edit a generated row in `architecture_topologies` to fix a bumped schema.

### 4. Refresh public screenshots when the UI or supported envelope changed

The public README screenshots in `docs/assets/readme/` are generated by the
checked-in harness in [`scripts/screenshots/`](../../scripts/screenshots/README.md);
never hand-edit a PNG. Refresh them when this release changes a user-visible UI
surface (a route, panel, workflow, or product copy the images show) or the
supported envelope the images depict (single host, Cloud Hypervisor version, and
the backup/restore and network limitations). A release that changes neither does
not need a refresh; the trigger is the release's visible surface, not a blanket
requirement for docs-only or backend-only changes.

Republish with a fixed capture clock so the result is reproducible:

```bash
CHV_SOURCE_DB=/var/lib/chv/controlplane.db \
  CHV_CAPTURE_NOW=<ISO8601Z> \
  scripts/screenshots/run.sh --publish

# Regenerate the social card from the new dashboard capture
node scripts/screenshots/social-preview.mjs
```

Update `docs/assets/readme/PROVENANCE.md` in the same change with the CHV
version, source commit, capture time, any changed limitations, and the new
SHA-256 values; regenerate the social preview card too so it does not keep an
older dashboard. Run
`make docs-check` and inspect every published image for real names, addresses,
tokens, or states this release cannot produce before committing. The harness is
an operator-run local tool against a real control-plane database — it is not
wired into CI or the release workflow — so a stale screenshot does not fail the
build; include `docs/assets/readme/` in the release commit when it changed.

### 5. Commit and push

For the first candidate of a release line, commit the prepared candidate on
`main`, push it, and then cut `release/<major>.<minor>` at that commit using
the frozen-release-branch procedure above. Later candidates are backports on
the release branch; do not tag `main`.

```bash
git add VERSION Cargo.toml ui/package.json CHANGELOG.md
# Also stage the screenshots and provenance when step 4 republished them
git add docs/assets/readme
git commit -m "Release v<version>"
git push origin main
```

## Tagging

Releases are created exclusively from git tags. Pushing a tag triggers `.github/workflows/release.yml`.

### Cut a release candidate

Release candidates are cut from `release/<major>.<minor>`, never `main`. Cut
the branch first if this is the first RC of a minor line (see [Frozen release
branches](#frozen-release-branches)).

```bash
# Switch to the frozen release branch (for v0.4.x: release/0.4).
git fetch origin release/0.4
git switch release/0.4        # or: git switch --create release/0.4 --track origin/release/0.4
git pull --ff-only origin release/0.4

# Verify the revision belongs to the release branch, then create and push the
# annotated, signed RC tag (`protect-main` requires signed commits and the
# field plan requires a verified signed tag).
./scripts/release/check-release-branch.sh check --version v<version>-rc.1
git tag -s -m "CHV v<version>-rc.1" v<version>-rc.1
git push origin v<version>-rc.1
```

For a backport candidate, cherry-pick the approved blocker/cosmetic fix onto
`release/<major>.<minor>` first (with the recorded window-restart decision),
then tag the new `rc.N` from that branch.

The workflow performs the following steps:
1. Verify the checked-out tree is the tag being released
2. Verify the release tag is contained in the derived frozen release branch
3. Build release binaries and UI
4. Build `.deb` and `.rpm` packages
5. Run package smoke and lifecycle tests
6. Sign checksums (required for stable; optional for an RC unless
   `CHV_REQUIRE_SIGNING=1`)
7. Generate SBOM and build provenance attestation
8. Create a GitHub **pre-release** with `make_latest=false`
9. Publish to the RC package repository (if configured)

Qualification lanes are dispatched on this exact tag
(`--ref v<version>-rc.N`), which must be on the release branch; see
[Exact-tag lanes and support matrix target](#exact-tag-lanes-and-support-matrix-target).

### Test the RC

Download the RC artifacts and validate:

```bash
# Download and verify
gh release download v<version>-rc.1
sha256sum -c SHA256SUMS

# Install on a test host (GitHub asset filenames use '.', internal Version uses '~')
sudo dpkg -i chv-controlplane_<version>.rc.1_amd64.deb ...

# Run smoke tests
make package-smoke-deb
```

If issues are found, fix them on `main`, classify the fix against the
backport/window-restart table, and backport it to `release/<major>.<minor>`
only when allowed. Tag the next RC number from the release branch:

```bash
git switch release/0.4
git pull --ff-only origin release/0.4
# cherry-pick the approved backport here if it is not already on the branch
git tag -s -m "CHV v<version>-rc.2" v<version>-rc.2
git push origin v<version>-rc.2
```

### Promote RC to stable

Once the RC is validated, promote it to stable on the frozen release branch
by tagging the same product code without the RC suffix. A stable-prep commit
may add documentation, the support matrix, and the changelog; nothing else.
Prepare it on `release/<major>.<minor>` (branch/PR into the release branch if
review is needed), never from `main`: `main` may have moved during the field
window, and both the branch check and the gate will (correctly) refuse such a
tree.

```bash
# Work on the frozen release branch at/after the final qualified RC.
git fetch --tags origin
git switch release/0.4
git pull --ff-only origin release/0.4

# Stable-prep commit on release/0.4: docs/** and CHANGELOG.md only. Required
# in practice: the dated `[<version>]` changelog section and support matrix
# land here, and the workflow refuses a stable tag without the changelog.
# The gate checks both the candidate and the final RC are on release/0.4.
make check-rc-drift

# Tag the stable-prep commit on the release branch. Never tag the RC commit
# itself: the release workflow requires a `[<version>]` changelog section,
# which only the stable-prep commit carries.
git tag -s -m "CHV v<version>" v<version>
git push origin v<version>
```

> **Do not add product commits between the final RC and the stable tag.** The
> stable release ships the tested RC's product code byte-for-byte; only
> `docs/**` and `CHANGELOG.md` may differ (the release notes date and support
> decision land there). The gate below enforces that boundary and requires the
> stable tag plus its RC base to be contained in `release/<major>.<minor>`.
> After publication, carry the stable-prep docs/changelog commit back to
> `main` as a docs-only change.

**Enforced final-RC drift gate.** The stable tag may add only documentation
and the changelog on top of the final release candidate, so the published
artifact contains exactly the product code that the RC lanes, the
post-publication lane, and the field drills exercised:

```bash
# Same shape as release.yml: default allowlist docs/** and CHANGELOG.md,
# release/<major>.<minor> containment, an rc.N base tag is required, and any
# non-allowlisted path fails.
make check-rc-drift

# Or with explicit refs, for a proposed stable-prep tree before the tag exists.
# (release.yml uses `--head v<version>` after the tag does; the workflow checks
# out that tag, so the two forms test the same commit.)
./scripts/check-rc-drift.sh \
  --base-prefix v<version> \
  --head HEAD \
  --require-release-branch \
  --require-base \
  --strict
```

`release.yml` runs this gate in the build job for every stable tag
(`--release-branch release/X.Y --require-base --strict`), after asserting
that the checked-out tree is the tag being released and that both the tag and
its RC base are contained in the derived release branch, and fails the release
before packaging when the delta contains product or release-engineering paths.
A failure is not bypassed by a flag: cut a new `rc.N` on the release branch,
re-qualify it, and promote that candidate instead. There is no `--force` and
no skip input. The gate runs the script from the tagged tree, so the
stable-prep commit is itself part of the control: review it, and treat any
`.github/` or `scripts/` change there as a blocker (it is drift, and it edits
the gate's own enforcement).

Tags cut before the gate existed (for example `v0.3.0`) do not contain
`scripts/check-rc-drift.sh`, so the build job fails closed rather than
publishing them ungated. A pre-gate release that needs asset repair should be
repaired in place (`gh release upload <tag> <file> --clobber`) or superseded by
a new `rc.N`; a rebuild through the workflow is not supported for those tags.

**Signing gate for `v0.4.0`.** The 2026-11-30 release-engineering change that
computes `require_signing=1` for stable tags is part of the
`v0.4.0-rc.10` tree (rc.9 was disqualified before promotion, and its tree
predates the change); `v0.4.0-rc.11` inherits it, and `v0.4.0-rc.12` (published
2026-12-03 as the stable-base candidate) carried it unchanged. rc.12 was
superseded on 2026-12-04; later candidates inherit the change (from
`v0.4.0-rc.20` onward they are cut from `release/0.4`, not `main`).
The `v0.4.0` tag therefore runs the final candidate's `release.yml`, which
computes `require_signing=1` for the stable tag and fails closed on missing
signatures; it does not depend on the repository variable. The variable
`CHV_REQUIRE_SIGNING=1` is also still set; do not unset it before the tag.

**Signing is configured and proven.** The GPG release key
`CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>`,
fingerprint `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`, is stored in
the `rc` and `production` environments. `v0.4.0-rc.10` is the first signed
release: run
[46471262367](https://github.com/o3kio/chv/actions/runs/46471262367)
published `SHA256SUMS.sig` and
`chv-0.4.0-rc.10-linux-amd64.tar.gz.sha256.sig`, and both verify against the
published public key. That satisfies D6's configured-and-proven requirement.
Cosign signing and package-repository metadata signing remain unconfigured;
neither gates the stable tag. The public key and verification commands are in
[`verify-release-artifacts.md`](verify-release-artifacts.md), and custody is in
[`docs/governance/KEY_ROTATION.md`](../governance/KEY_ROTATION.md).

The base is the **highest** `v<version>-rc.N` tag in version order, so promotion
assumes the final qualified candidate *is* the highest RC. If a later RC is
disqualified, cut and qualify the next `rc.N` (for example `rc.11` after a
failed `rc.10`) instead of promoting around it; the gate has no "choose an
older RC" flag.

```bash
# See what drifted relative to the highest rc.N
./scripts/check-rc-drift.sh --base-prefix v<version>
```

The workflow performs the following steps:
1. Verify the checked-out tree is the tag being released
2. Validate the changelog entry exists
3. Reject a stable tag whose delta from the final RC contains product paths
4. Build release binaries and UI
5. Build `.deb` and `.rpm` packages
6. Run package smoke and lifecycle tests
7. Sign checksums (required for stable; optional for an RC unless
   `CHV_REQUIRE_SIGNING=1`)
8. Generate SBOM and build provenance attestation
9. Create a GitHub **release** with `make_latest=true`
10. Publish to the stable package repository (if configured)

A stable tag cannot skip step 7: `build` forces `require_signing=1` for every
non-prerelease tag, and `release` additionally runs
`scripts/release/verify-signatures.sh` and refuses to create the Release when
the expected signature assets are missing. Without configured signing keys a
stable tag therefore fails by design.

### Latest-release channel

The GitHub `prerelease` flag is not trusted to choose `releases/latest`:
`v0.4.0-rc.16` was published with `prerelease=false` and became the release
served by `releases/latest`. `release.yml` therefore passes `make_latest`
explicitly to `softprops/action-gh-release`: `true` for a stable tag and
`false` for an RC.

After publication, the `release` job runs
`scripts/release/verify-latest-channel.sh`. It first reads
`repos/<owner>/<repo>/releases/tags/<tag>` and requires HTTP 200 for the tag
being published, with `prerelease=true` for an RC and `prerelease=false` for
stable. Only then does it poll `repos/<owner>/<repo>/releases/latest` with
bounded retries (release metadata is eventually consistent) and fail the run
when:

- a stable tag is not the release served by `releases/latest`; or
- an RC tag is served by `releases/latest` (any `-rc.N` tag counts, not just
  the one being published).

For an RC, the "not latest" state must persist for a settle window of
consecutive polls (default 3, configurable with `--settle`) so a single
stale-good response cannot pass before the RC is promoted. Settle polls must
not be back-to-back: `--settle > 1` requires `--delay >= 2` (the default is
5). Zero-delay RC settle polling is rejected in production; the offline test
suite opts in with the test-only
`CHV_VERIFY_LATEST_TEST_ALLOW_ZERO_DELAY=1`, which `release.yml` never sets.
The verifier also rejects `--settle > --attempts` and caps
`--attempts` at 1000, `--delay` at 3600, and `--settle` at 1000, so a bad
configuration cannot make a correct channel unverifiable or create an
unbounded retry loop. When an RC fails, the message distinguishes an observed
latest-channel violation from a settle window that was not reached within the
attempt budget.

A `releases/latest` 404 is treated as "no latest release" only after the
release endpoint returned 200 in the same poll. A 404/401/403 or network
error from the release endpoint fails the assertion after the bounded retries
instead of passing, so a missing, renamed, or unauthorized repository cannot
masquerade as "no latest".

If the assertion fails, do not rewrite the tag or its artifacts. Correct the
release metadata and restore the intended latest release explicitly:

```bash
# The RC must be a prerelease; the stable release must be latest.
gh release edit v<version>-rc.N --prerelease
gh release edit v<version> --latest
```

## Verifying a release

After the release workflow completes, verify the artifacts before announcing:

```bash
# Download the release artifacts
gh release download v<version>

# Verify checksums
sha256sum -c SHA256SUMS

# Verify GitHub attestation
gh attestation verify chv-<version>-linux-amd64.tar.gz --repo o3kio/chv

# Inspect SBOM
jq '.packages | length' sbom.spdx.json

# Verify GPG signature (if configured)
gpg --verify SHA256SUMS.sig SHA256SUMS
```

See [Verify Release Artifacts](verify-release-artifacts.md) for full instructions.

## Rollback and deprecation

### If a stable release is broken

1. **Do not delete the release.** Deleting a release breaks links and confuses users who already downloaded it.
2. **Edit the release notes** to add a prominent warning: `⚠️ This release has a critical issue. Use a newer stable release instead.`
3. **Cut a hotfix release** with the fix: bump the patch version, cut and
   qualify a `v<version>-rc.1` for it, then tag and publish. A patch release
   tagged without an RC fails the final-RC drift gate by design, so the
   candidate has to exist and be qualified first.
4. **Update CHANGELOG.md** to document the issue and the fix.

### Deprecating old releases

GitHub releases are retained indefinitely. To deprecate an old release:

1. Edit the release notes to indicate deprecation.
2. Do not remove artifacts (breaking existing installs).
3. Document the upgrade path in the release notes.

### Downgrade is unsupported

Downgrading from stable to an older stable, or from stable to RC/nightly, is not tested and not recommended. If you must revert:

1. Back up `/var/lib/chv` and `/etc/chv`.
2. Remove the new packages.
3. Install the previous version packages.
4. Restore configs if needed.
5. Restart services.

See [Package Contract](package-contract.md) for the manual rollback procedure.

## Version mapping

### Tag → package version

| Tag | Debian package | RPM package |
|-----|----------------|-------------|
| `vX.Y.Z` | `X.Y.Z` | `X.Y.Z` |
| `vX.Y.Z-rc.1` | `X.Y.Z~rc.1` | `X.Y.Z~rc.1` |

Both formats use `~` for pre-release sorting (`X.Y.Z~rc.1 < X.Y.Z` in
`dpkg` and in RPM's `rpmvercmp` alike). `version.sh --rpm` emits the same
`~` strings as `--deb` for every channel; its former `^` post-release
output for nightly/PR, which would have sorted above stable in RPM, was
removed (#432).

GitHub release-asset filenames are not the internal package version: GitHub
replaces characters outside `[A-Za-z0-9._-]` with `.`, so
`chv-controlplane_0.4.0~rc.1_amd64.deb` is published as
`chv-controlplane_0.4.0.rc.1_amd64.deb`. `scripts/build-packages.sh` emits
that safe filename before checksums are generated, so `SHA256SUMS` and the
quick installer reference the names the release page actually serves; the
installed package's `Version` keeps `~`. Use `gh release download` (or the
sanitized name) rather than constructing a `~` URL by hand.

### Channel precedence

Package managers treat these versions in ascending order (the CI stamps the Debian-derived `~` string on both formats, so the same ordering ships for `.deb` and `.rpm`):

```text
<version>~nightly.20260510.g0872c4a7   (nightly)
<version>~rc.1                         (RC)
<version>                              (stable)
```

Upgrading from nightly → RC → stable is always a forward upgrade on both formats as shipped. See [Nightly Packages](nightly-packages.md) for the version-format details.

## Workflow details

`.github/workflows/release.yml` runs eight jobs (the supply-chain preflight is
two of them). The conditions table in
[PIPELINE.md](PIPELINE.md) is the authoritative summary; the jobs are:

### 1. Quality gate
- Calls `ci.yml` (`workflow_call`, `skip_optional_checks: true`) on the tag
  being released, so the checks that gate merges are the checks that gate
  publication.

### 2. Supply-chain preflight
- `security-audit` (`cargo audit`) and `security-deny` (`cargo deny`) run as
  separate jobs, so one failing cannot mask the other.

### 3. Build
- Verifies the checked-out tree is the tag being released
- Verifies the tag is contained in the frozen `release/<major>.<minor>`
  branch; fails closed when the tagged tree lacks the release-branch helper
  (including pre-policy tags)
- Validates the `CHANGELOG.md` section and, for a stable tag, the final-RC
  drift gate against the same release branch
- Compiles Rust workspace in release mode
- Builds Web UI
- Assembles release tarball (`chv-<VERSION>-linux-amd64.tar.gz`)
- Uploads binaries, UI, and tarball as artifacts

### 4. Package
- Downloads artifacts from the build job
- Installs nfpm and builds `.deb`/`.rpm` packages
- Runs `check-package-files.sh` and `check-safety.sh`
- Runs container smoke tests (`smoke-deb.sh`, `smoke-rpm.sh`)
- Generates `SHA256SUMS`
- Uploads packages as artifacts

### 5. Sign
- Signs `SHA256SUMS` and the tarball checksum sidecar (GPG and/or cosign)
- A stable tag is always fail-closed: `build` computes `require_signing=1`
  for every non-prerelease tag, so a missing or broken signature fails the
  release instead of degrading gracefully. `CHV_REQUIRE_SIGNING=1` extends the
  same behavior to release candidates (it is set)
- GPG release signing is configured since 2026-12-01 and proven on
  `v0.4.0-rc.10`; cosign signing is not configured
- Runs in the `production` environment for a stable tag and `rc` for a
  candidate (see [Required environments](#required-environments))

### 6. Release
- Downloads tarball, packages, and the signature artifact
- Enforces the signature contract with `scripts/release/verify-signatures.sh`
  (stable: both expected signature assets; RC: strict only when required)
- Generates SBOM (`anchore/sbom-action`)
- Generates build provenance attestation (`actions/attest-build-provenance`)
- Extracts release notes from `CHANGELOG.md`
- Creates GitHub Release (or pre-release for RC) with `make_latest` set
  explicitly: `true` for stable, `false` for an RC
- Runs `scripts/release/verify-latest-channel.sh` after publication so a
  stable release that is not `releases/latest`, or an RC that is, fails the
  job instead of passing silently
- Attaches tarball, packages, checksums, signatures, and SBOM

### 7. Publish to package repository (optional)
- Generates apt/yum repository metadata
- Uploads to the configured repository target (S3, rsync, etc.)
- Runs in dry-run mode if no upload credentials are configured

## Dry-run mode

You can test the full release pipeline without publishing:

```bash
# Via GitHub UI: Actions → Release → Run workflow
# Leave the version field empty for a dry-run build.
```

In dry-run mode:
- Binaries, packages, and tarball are built
- Smoke tests run
- No GitHub Release is created
- No repository publishing occurs

With a version supplied, the run checks out **that tag** (never the dispatch
branch), asserts the checked-out commit is the tag, and verifies the tag is
contained in its frozen `release/<major>.<minor>` branch before building.
For an empty-version dry-run, dispatch from `release/<major>.<minor>` rather
than `main` when validating a release candidate. A stable tag older than the
final-RC drift gate fails closed, as described above.

Because the `version` input checks out that tag, dispatching a pre-existing
old tag runs that tag's checked-out tooling, not `main`. Tags cut before
`scripts/release/verify-latest-channel.sh` existed do not contain the
post-publication verifier, so re-dispatching them cannot add this check (and
their older release logic may differ). Repair the existing release's assets
or metadata in place instead of re-dispatching an old tag; when a full
pipeline rerun is required, cut a new tag from a tree that contains the
verifier. Do not change the checkout ref to run current tooling against an
old tag: checking out the tag is a supply-chain boundary.

## Changelog requirement

Stable releases **require** a changelog entry. The workflow looks for a section like:

```markdown
## [<version>] - YYYY-MM-DD

### Added
- ...
```

If the section is missing, the workflow fails before building.

RC releases do not strictly require a changelog entry (they are pre-releases), but having one is recommended.

## Required environments

The workflow uses GitHub Environments for approval gating:

| Release type | Environment | Purpose |
|--------------|-------------|---------|
| Stable | `production` | Gate stable releases behind manual approval |
| RC | `rc` | Gate RC releases behind manual approval (optional) |
| Package repo (stable) | `production-repo` | Gate repository publishing |
| Package repo (RC) | `rc-repo` | Gate RC repository publishing |

All four environments have a required-reviewer protection rule listing both
maintainers (`@zoorpha`, `@senolcolak`) with `prevent_self_review=false`, as of
2026-12-05. Configure or change them in **Settings → Environments**; adding
independent reviewers is deferred (see
[`GOVERNANCE.md`](../../GOVERNANCE.md#release-authority)).

## Required secrets

### GitHub Release (always required)
- `GITHUB_TOKEN` — provided automatically

### Release signing (required for a verifiable stable release)
| Secret / variable | Purpose |
|-------------------|---------|
| `CHV_RELEASE_GPG_KEY` | ASCII-armored GPG key used to sign `SHA256SUMS` and the tarball checksum sidecar |
| `CHV_RELEASE_GPG_PASSPHRASE` | GPG key passphrase |
| `CHV_RELEASE_COSIGN_KEY` | cosign private key (key-based signing) |
| `CHV_RELEASE_COSIGN_PASSWORD` | cosign key password |
| `CHV_REQUIRE_SIGNING` | Repository **variable** (not a secret): set to `1` to make a missing or broken signature fail an RC release. Stable tags are always required regardless of this value |

Without these keys a release candidate fails when `CHV_REQUIRE_SIGNING=1`
(as it is today) and otherwise records a "signing not configured" status and
ships unsigned; a **stable tag fails at `sign` by design**. Thus field-plan
decision D6 requires the signing path to be configured and proven before the
stable tag. **Status 2026-12-01:** the GPG pair
(`CHV_RELEASE_GPG_KEY` + `CHV_RELEASE_GPG_PASSPHRASE`) is set on `rc` and
`production` and proven on `v0.4.0-rc.10`; cosign is not configured. See
[PIPELINE.md](PIPELINE.md#signing-and-trust-artifacts) for the same list in the
pipeline reference.

### Package repository publishing (optional)
| Secret | Purpose |
|--------|---------|
| `CHV_REPO_S3_BUCKET` | S3 bucket for repository hosting |
| `CHV_REPO_AWS_ACCESS_KEY_ID` | AWS credential |
| `CHV_REPO_AWS_SECRET_ACCESS_KEY` | AWS credential |
| `CHV_REPO_RSYNC_TARGET` | rsync destination |
| `CHV_REPO_GPG_KEY` | ASCII-armored GPG signing key |
| `CHV_REPO_GPG_PASSPHRASE` | GPG key passphrase |

If repository secrets are not configured, the `publish-repo` job runs in dry-run mode.

## Local release commands

```bash
# Full local release check (format, lint, test, build, version)
make check

# Build release binaries and UI
make build-release

# Build packages
make package-local

# Run package smoke tests
make package-smoke-deb
make package-smoke-rpm

# Bump version (patch, minor, major)
make bump-version BUMP_TYPE=patch
```

## Artifacts attached to releases

| Artifact | Description |
|----------|-------------|
| `chv-<VERSION>-linux-amd64.tar.gz` | Release tarball with binaries, UI, configs, install script |
| `chv-controlplane_*.deb` / `*.rpm` | Control-plane package |
| `chv-node_*.deb` / `*.rpm` | Node services package |
| `chvctl_*.deb` / `*.rpm` | CLI package |
| `SHA256SUMS` | Checksums for all packages |
| `sbom.spdx.json` | Software Bill of Materials |

## Safety rules

- **Only tags create releases.** Branch pushes never trigger the release workflow.
- **Release tags come from the frozen branch.** `release.yml`, `check-rc-drift`, and the exact-tag lanes verify RC/stable tags are contained in `release/<major>.<minor>`, not `main`; `main` continues product work without invalidating the Stage C window.
- **Changelog required for stable.** Missing changelog = failed build.
- **Smoke tests gate publishing.** If container smoke tests fail, no release is created.
- **Environments gate publishing.** Even if tests pass, a human must approve the release job.
- **No PR releases.** The workflow does not trigger on pull requests.

## References

- [Versioning Policy](versioning-policy.md)
- [Release Pipeline reference](PIPELINE.md) — [Frozen release branches](PIPELINE.md#frozen-release-branches)
- [Package Contract](package-contract.md)
- [Nightly Packages](nightly-packages.md)
- [Local Release Commands](local-release-commands.md)

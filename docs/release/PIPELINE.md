# CHV Release Pipeline — LLM Context Document

**Purpose:** This is the single source of truth for the CHV release engineering pipeline. If you are an LLM agent working on releases, packaging, CI/CD, or versioning, **read this file first** before exploring the repository.

**Last updated:** 2026-12-16
**Version:** 0.1.2  

---

## Frozen release branches

RCs and stable tags are cut from a frozen branch named
`release/<major>.<minor>` (for `v0.4.0`: **`release/0.4`**), never from
`main`. Product work — including cluster-1.0 / E-epic development — continues
on `main` without moving the release branch or invalidating an open Stage C
field window. Only blocker-class fixes and explicitly classified lane-only
cosmetic/docs changes are backported from `main` to the release branch, each
with an explicit window-restart decision. Policy: #1046.

### Branch naming and cut point

- Branch name: `release/<major>.<minor>` derived from `VERSION` / the release
  tag (`v0.4.0` and `v0.4.0-rc.N` both map to `release/0.4`). The old
  per-RC branches (`release/v0.4.0-rc.*`) and pre-policy tags (`v0.3.0`,
  `v0.4.0-rc.19`, …) are historical and are not moved or retagged.
- Cut point: cut the branch **once** from the prepared commit that will
  become the next RC or final candidate (for the current line, the
  `v0.4.0-rc.20` candidate commit with the intended `VERSION` and
  `CHANGELOG.md`). Prepare that candidate on `main`, then cut and push the
  branch; do not tag the candidate on `main` first.
- After the cut, `main` is no longer a release source. Every later `rc.N` and
  the stable tag are built from commits contained in the release branch.

```bash
# Cut release/0.4 at the prepared rc.20 candidate commit and push it once.
./scripts/release/cut-release-branch.sh --from <candidate-commit> --push

# Verify a revision belongs to the frozen branch (used by release.yml).
./scripts/release/check-release-branch.sh name v0.4.0-rc.20   # release/0.4
./scripts/release/check-release-branch.sh check \
  --version v0.4.0-rc.20 --head v0.4.0-rc.20

# Local gates target the release branch too.
make release-branch-check
make check-rc-drift
```

`scripts/release/cut-release-branch.sh` refuses to move an existing branch to
a different commit. Rebuild a candidate by cutting a new `rc.N` on the same
release branch, not by force-pushing the branch.

### Backport policy and window-restart classes

Pushing to `main` never requires a backport and never affects the release
branch. A change may enter `release/<major>.<minor>` only if it is in a
backportable class below. Every backport commit or PR must record the class,
the paths changed, the lanes re-run, and an explicit **Window restart:
yes/no** decision with rationale; a missing decision is not mergeable.

| Fix class | Examples | Backport to release branch? | Candidate / lane action | Stage C window decision |
|---|---|---|---|---|
| **Blocker — data loss / integrity** | Clean-install, upgrade, or removal loses or corrupts acknowledged writes, migrations, package state, or identity/authority data | Yes — blocker only | New `rc.N`; real-KVM 6/6 + fresh-host 4/4 exact-tag lanes on the new tag; update the RC support matrix | **Restart** the 21–30 day window from a clean install of the new `rc.N` |
| **Blocker — lifecycle authority / state truth** | VM lifecycle authority (start/stop/delete vs VMM truth), guest boot/NIC/DHCP path, agent/nwd authority recovery, upgrade/uninstall safety, shipped security blocker | Yes — blocker only | New `rc.N`; real-KVM 6/6 + fresh-host 4/4 exact-tag lanes on the new tag; update the RC support matrix | **Restart** the window from a clean install of the new `rc.N` |
| **Installer / packaging cosmetic** | Help/error copy, progress/log wording, package descriptions/metadata that do not change install, removal, upgrade, or runtime semantics | Yes — with explicit decision | New `rc.N`; re-run the affected exact-tag lane(s): fresh-host for installer/package changes, KVM too if any runtime path changed | **Explicit decision:** no restart only when runtime/lifecycle/install behavior is unchanged and the decision records that rationale; otherwise restart |
| **Docs / support matrix / changelog** | `docs/**`, `CHANGELOG.md`, release notes, `docs/release/v<version>-rc.N-support-matrix.md` | Yes — docs-only | No new RC when applied after the final RC: this is the stable-prep docs-only delta. If a new tag is cut, re-run the affected exact-tag lanes | **No restart**; stable gate allows only `docs/**` + `CHANGELOG.md` after the final RC |
| **Everything else** | Features, refactors, dependency/toolchain churn, cluster-1.0 / E-epic work | **No** — keep on `main` for the next release line | None for this release line | Does not touch the release branch or invalidate the window |

Also keep backports minimal and focused: cherry-pick the fix from `main` onto
`release/<major>.<minor>` (or make the smallest equivalent fix), run the
affected CI/unit tests on the release branch, and note the original main
commit. Never merge `main` wholesale into the release branch.

### Exact-tag lanes and support matrix target

The exact-tag qualification lanes and the support matrix target the release
branch, not `main`:

- Dispatch exact-tag lanes with `--ref v<version>-rc.N` (the tag cut from
  `release/<major>.<minor>`), never the branch head or `main`. Tags cut under
  this policy carry the release-branch guard in their qualification workflows;
  on dispatch the guard refreshes `origin/release/<major>.<minor>` and fails
  closed if the tag is not contained in it.
- Pre-policy tags (`v0.4.0-rc.19`, earlier RCs, and pre-policy stable tags)
  are historical and **unguarded**: their tagged qualification workflows
  predate the release-branch guard and are not rewritten, so dispatching one
  on itself still runs its old unguarded workflow. Do not treat such a run as
  policy-compliant exact-tag evidence or as a new qualification. The current
  `release.yml` itself still fails closed when it checks out a pre-policy tag
  because that tagged tree lacks `scripts/release/check-release-branch.sh`.
- Scheduled `main` nightly lanes remain useful signal but are **not** exact-tag
  qualification evidence.
- Commit the RC support matrix on the release branch as
  `docs/release/v<version>-rc.N-support-matrix.md` (for the current line:
  `docs/release/v0.4.0-rc.20-support-matrix.md` on `release/0.4`). It may
  land after the final RC only as part of the docs-only stable-prep delta.
- Record lane evidence against the exact tag and do not transfer evidence
  between candidates.

### Stable-prep docs-only rule

Preserve the existing final-RC drift boundary **on the release branch**:
between the final qualified `v<version>-rc.N` and the stable tag `v<version>`
only `docs/**` and `CHANGELOG.md` may differ. Stable prep adds the dated
changelog entry, support matrix, and release evidence on the release branch;
it must not touch product or release-engineering paths. `release.yml` requires
the stable tag and its RC base to be contained in `release/<major>.<minor>`
and runs `scripts/check-rc-drift.sh --release-branch release/X.Y
--require-base --strict`; `make check-rc-drift` uses
`--require-release-branch`. When the current `release.yml` checks out a
pre-gate stable tag, the build job fails closed because its tagged tree lacks
the drift gate (or the release-branch helper), rather than re-publishing it
ungated; a pre-policy tag's own historical workflow is not rewritten. After
publication, carry the docs/changelog updates back to `main` as a docs-only
change (never merge the release branch wholesale).

---

## Pipeline Overview

```
┌─────────────┐     ┌─────────────┐     ┌─────────────┐     ┌─────────────┐     ┌─────────────┐
│   Source    │────▶│    Build    │────▶│   Package   │────▶│    Test     │────▶│   Publish   │
│   (git)     │     │   (Rust+UI) │     │  (nFPM)     │     │(smoke/life) │     │(GitHub+repo)│
└─────────────┘     └─────────────┘     └─────────────┘     └─────────────┘     └─────────────┘
       │                   │                   │                   │                   │
       │                   │                   │                   │                   │
   VERSION file      build.rs injects     .deb / .rpm         Docker containers    GitHub Release
   scripts/version.sh  version metadata    systemd units       install/upgrade      + apt/yum repo
                       into binaries       config files        remove/reinstall     (optional)
                                           maintainer scripts
```

**Channels:** `stable` (vX.Y.Z) → `rc` (vX.Y.Z-rc.N) → `nightly` (rolling from main) → `pr` (branch builds)

---

## Source of Truth

| What | File | Format |
|------|------|--------|
| Semantic version | `VERSION` | Plain text, e.g. `X.Y.Z` |
| Per-crate version | `cmd/*/Cargo.toml` | Must match `VERSION` |
| Rust toolchain | `rust-toolchain.toml` | Exact channel pin, e.g. `1.98.1` |
| Changelog | `CHANGELOG.md` | Keep a Changelog format |
| Git tag | `vX.Y.Z` or `vX.Y.Z-rc.N` | Must match `VERSION`; must be cut from the frozen release branch |
| Release branch | `release/<major>.<minor>` (e.g. `release/0.4`) | Frozen source for RC/stable tags; product work stays on `main` |
| Current release/capability status | `docs/release/status.yaml` | Controlled YAML; rendered/checked by `scripts/check-release-status.py` |

**Rule:** All 5 binary crates (`chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `chvctl`) share the same version. CI validates this.

### Rust toolchain (#229)

- **Source of truth:** `rust-toolchain.toml` pins the exact compiler channel.
  rustup resolves it automatically for local development; CI, KVM integration,
  nightly, PR-package, and release workflows install it through the in-repo
  composite action `.github/actions/setup-rust`, which reads the same pin and
  never selects a toolchain on its own.
- **Why:** a floating `stable` let CI behavior change without any repository
  commit (new lints in generated tonic/prost output failing unrelated PRs,
  silently changed compiler behavior in release artifacts). The pin makes the
  compiler input of every artifact reviewable and reproducible.
- **Generated-code policy:** handwritten Rust stays `-D warnings`; the
  generated crates under `gen/rust/*/src/lib.rs` carry only the narrow
  crate-root `#![allow(clippy::result_large_err)]`. Generated files are
  regenerated (`cargo build --workspace`), never hand-patched. A new compiler
  lint can only be addressed by (in order of preference) a generator update, a
  new narrow crate-root allow with review rationale, or a toolchain bump —
  never a global `allow(warnings)`.

**Toolchain-bump procedure:**

1. Open a PR changing **only** the `channel` value in `rust-toolchain.toml`
   (plus, if needed, a narrow generated-code lint adjustment).
2. CI (fmt/check/clippy/test), Security, and package smoke must pass on that
   PR — they run the proposed toolchain.
3. Merge as a reviewable tooling change. Never let a workflow select a
   different toolchain than the pin declares.
4. Cadence: bump deliberately (e.g. with each minor release line), not
   automatically. Coordinate MSRV-sensitive migrations (e.g. tonic major
   bumps, which change generated output) with a toolchain bump so the two
   changes do not fight each other. (The tonic 0.12 → 0.14 upgrade, #235,
   needed no toolchain change: the pinned compiler already exceeded
   tonic 0.14's MSRV.)


---

## File Map (Who Calls Whom)

### Version Derivation
```
VERSION ──▶ scripts/version.sh ──▶ deb: <version>~rc.1
                              ──▶ rpm: <version>~rc.1
                              ──▶ nightly: <version>~nightly.<date>.g<sha>
```
- Called by: `scripts/build-packages.sh`, CI workflows, Makefile
- Environment override: `CHV_PKG_PRERELEASE` (set by CI for RC builds)

### Build
```
Makefile:build-release ──▶ cargo build --workspace --release
                        ──▶ cd ui && npm ci && npm run build
scripts/build-release.sh ──▶ (builds the above, then)
                            scripts/release/assemble-tarball.sh <version>
                            ──▶ dist/chv-<version>-linux-amd64.tar.gz (+ .sha256)
```
- `scripts/release/assemble-tarball.sh` is the single source of truth for the
  tarball layout/naming; `release.yml` calls it with the tag-derived version
  so the published asset lands exactly where `scripts/install.sh` looks:
  `releases/download/v<version>/chv-<version>-linux-amd64.tar.gz` (#440)
- Version metadata injected via `cmd/*/build.rs` (CHV_VERSION, CHV_GIT_SHA, CHV_BUILD_DATE, CHV_RELEASE_CHANNEL)
- Binaries respond to `--version` with: `chvctl <version> (commit <sha>, build <date>, channel stable)`

### Package Generation
```
scripts/build-packages.sh ──▶ nfpm package -f config.yaml -p deb/rpm
   │
   ├── packaging/nfpm/chv-controlplane.yaml  → chv-controlplane_<version>_amd64.deb
   ├── packaging/nfpm/chv-node.yaml          → chv-node_<version>_amd64.deb
   └── packaging/nfpm/chvctl.yaml            → chvctl_<version>_amd64.deb
   └── packaging/scripts/postinstall.sh      → runs on package install
   └── packaging/scripts/preremove.sh        → runs before package removal
   └── packaging/scripts/postremove.sh       → runs after package removal
```
- **Tool:** nFPM v2.41.1 (pinned in CI)
- **Formats:** `.deb` (Debian/Ubuntu) and `.rpm` (RHEL/Rocky/Alma/Fedora)
- **Package `chv-node` has no dependency on `chv-controlplane`** (deb hard-depends `wireguard-tools`, `dnsmasq-base`, `genisoimage`, `qemu-utils`; rpm hard-depends `dnsmasq`, `qemu-img`, and recommends `wireguard-tools`/`genisoimage`)
- Config files marked `config|noreplace` (survive upgrades)
- Services installed but NOT auto-started

### Testing
```
scripts/package/smoke-deb.sh     → installs .deb in clean Debian container, checks binaries
scripts/package/smoke-rpm.sh     → installs .rpm in clean Rocky container, checks binaries
scripts/package/smoke-webui.sh   → builds the converged WebUI container image from the .debs
                                   (proxy-only nginx edge + [webui] enabled + packaged UI tree)
                                   and smoke-tests the single-listener shape end to end (#549)
scripts/package/lifecycle-deb.sh → install → upgrade → remove → reinstall with sentinel files
scripts/package/lifecycle-rpm.sh → same for RPM
```
- Sentinel files in `/var/lib/chv/` and `/etc/chv/` prove data survives operations
- Lifecycle tests require Docker

### CI/CD Workflows

| Workflow | Trigger | What it does | Runner |
|----------|---------|--------------|--------|
| `ci.yml` | push/PR to `main`; `workflow_call` | fmt, check, clippy `--all-targets`, workspace tests via nextest + doctests, UI build/check, Vitest unit tests, mock-BFF Playwright e2e; when called by `release.yml` it receives `skip_optional_checks: true`, so the PR-only coverage floor (≥76%, main baseline 78.97%) and real-BFF Playwright flow are skipped | `ubuntu-latest` |
| `package-pr.yml` | PR to `main`, push to other branches | build, package, smoke deb/rpm/webui | `ubuntu-22.04` (glibc 2.35 pin — oldest smoke target is debian:12/glibc 2.36) |
| `package-nightly.yml` | push to `main`, dispatch | build, package, smoke, lifecycle, publish pre-release | `ubuntu-22.04` (build job; same glibc pin) |
| `security.yml` | push/PR to `main`, daily schedule | `cargo audit`, `cargo deny` (advisories/bans/licenses/sources) | `ubuntu-22.04` |
| `release.yml` | tag `v*` on `release/<major>.<minor>`, dispatch | verifies the tag (and, for stable, its RC base) is contained in the frozen release branch, then quality gate, supply-chain preflight, build, package, sign, GitHub Release, optional repo publish | quality/security `ubuntu-latest`/`ubuntu-22.04`; build `ubuntu-22.04` (glibc pin); package/sign/release jobs `ubuntu-latest` (binaries only run in containers) |
| `integration-kvm.yml` | dispatch, PR label, push `main` | host diagnostics, KVM smoke test, package install | self-hosted `chv-kvm` |
| `nightly-kvm-qualification.yml` | daily 02:00 UTC (m4.7 chaos), Monday 03:00 UTC (m4.3–m4.8), dispatch | real-KVM qualification scenarios; per-scenario logs + evidence artifacts | self-hosted `chv-kvm` |

The `UI unit tests (Vitest)` job runs `npm ci` + `npm run test` in `ui/`.
Making that check *required* for merges is a GitHub ruleset/branch-protection
setting, not repository configuration.

`Rust coverage (ratchet, lines >= 76%)` runs `cargo llvm-cov nextest ...
--profile coverage --fail-under-lines 76 --no-fail-fast` on direct PR/push
runs, publishes the lcov artifact `rust-coverage-lcov` plus a job-summary
table, and fails the job when line coverage drops below 76%. `release.yml`
passes `skip_optional_checks: true`, so the release `workflow_call` skips this
lane. The dedicated `coverage` nextest profile carries `retries = 2` and
`fail-fast = false`; the default profile (used by `Rust checks`) keeps
`retries = 0` so the merge gate does not absorb intermittent failures.
`--no-fail-fast` preserves the full failure blast radius.

The reproducible `main` baseline is **78.97% lines**, measured from the lcov
artifact of run
[41669901088](https://github.com/o3kio/chv/actions/runs/41669901088/job/126035158484).
This is a **floor, not a trend ratchet**: there is no per-PR delta comparison,
so slow drift between baseline refreshes is invisible. Refresh the number from
a `main` artifact and raise it deliberately. A per-PR delta check is a
follow-up (it needs a stable main-baseline service and is intentionally not
added here).

The `Real-BFF E2E` job uses the same `skip_optional_checks` gate, so
`release.yml` skips it while direct PR/push runs execute it. Adding either
check to the `protect-main` ruleset's required checks is an **admin step** —
see [../governance/BRANCH_PROTECTION.md](../governance/BRANCH_PROTECTION.md).

**Workflow dependencies:**
```
ci.yml ──▶ (gates PRs; also called by release.yml via workflow_call)
package-pr.yml ──▶ produces artifacts (7 day retention)
release.yml:
  quality (calls ci.yml) ─┐
  security-audit ─────────┼──▶ build ──▶ package ──▶ sign ──▶ release ──▶ publish-repo
  security-deny ──────────┘
```

**release.yml job conditions (authoritative graph):**

| Job | `needs` | `if` |
|-----|---------|------|
| `quality` | — (reusable `ci.yml`) | always on trigger |
| `security-audit` | — | always on trigger |
| `security-deny` | — | always on trigger |
| `build` | `quality`, `security-audit`, `security-deny` | — |
| `package` | `build` | — |
| `sign` | `build`, `package` | `needs.build.outputs.should_release == 'true'` |
| `release` | `quality`, `security-audit`, `security-deny`, `build`, `package`, `sign` | `needs.build.outputs.should_release == 'true'` |
| `publish-repo` | `build`, `package`, `sign`, `release` | `should_release == 'true'` **and** (`refs/tags/v*` **or** dispatch `version` input) **and** `channel` is `stable` or `rc` |

`sign` and `release` run in the protected `rc` / `production` environments;
`publish-repo` runs in `rc-repo` / `production-repo`. A tag push cannot reach
any publication job unless every quality/security/build/package/sign job
succeeded.

### Signing and Trust Artifacts
```
dist/packages/SHA256SUMS ─────────────▶ release.yml:sign
   ├── SHA256SUMS.sig          (GPG, if CHV_RELEASE_GPG_KEY is configured)
   └── SHA256SUMS.cosign.sig   (Cosign, if CHV_RELEASE_COSIGN_KEY is configured)

dist/chv-<version>-linux-amd64.tar.gz.sha256 ─▶ release.yml:sign
   ├── chv-<version>-linux-amd64.tar.gz.sha256.sig         (GPG)
   └── chv-<version>-linux-amd64.tar.gz.sha256.cosign.sig  (Cosign)
```
- Signing runs in its own `sign` job, **not** in `package`: protected `rc` /
  `production` environment, `contents: read` only, and it downloads only the
  two checksum files (small dedicated artifacts), never binaries or packages.
- The tarball checksum sidecar signature matters because `scripts/install.sh`
  verifies the tarball against `chv-<version>-linux-amd64.tar.gz.sha256`; the
  `.sha256.sig` is the published authenticity asset for that exact file.
- **Graceful default (RC only):** with no signing secrets, an RC's `sign` job
  logs `SIGNING NOT CONFIGURED`, still uploads `SIGNING-STATUS.txt`, and the
  release proceeds unsigned. A stable tag never takes this path.
- **Fail closed:** a **stable tag is always fail-closed** — `build` computes
  `require_signing=1` for every non-prerelease tag, so a missing key fails the
  `sign` job and blocks `release`/`publish-repo`. The repository variable
  `CHV_REQUIRE_SIGNING=1` extends the same behavior to RCs. `release` also runs
  [`scripts/release/verify-signatures.sh`](../../scripts/release/verify-signatures.sh)
  after downloading the signature artifact and refuses to create the GitHub
  Release when the expected signature assets are missing; its behavior and
  the workflow wiring are covered by `tests/test_release_signing.py`.
- **Operational status (2026-12-01):** the GPG pair
  `CHV_RELEASE_GPG_KEY` + `CHV_RELEASE_GPG_PASSPHRASE` is set as
  environment-scoped secrets on the protected `rc` / `production`
  environments and is proven by `v0.4.0-rc.10`. Cosign
  (`CHV_RELEASE_COSIGN_KEY` / `CHV_RELEASE_COSIGN_PASSWORD`) is not
  configured. Without a configured key a stable tag still fails at `sign` by
  design: do not add a bypass to publish an unsigned stable. No keys are
  committed or invented by the pipeline; the public half is
  [`docs/release/CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc).

```
SBOM:
   ├── dist/sbom.spdx.json      (anchore/sbom-action)
   └── dist/sbom.cyclonedx.json (anchore/sbom-action)

Provenance:
   └── GitHub artifact attestation (actions/attest-build-provenance),
       including the tarball `.sha256` sidecar
```
- Signature files are published as release assets when present
- An RC without keys is unsigned, never falsely marked as signed; a stable
  release cannot be published without both signature assets

### Publishing
```
GitHub Release (if should_release == 'true'):
   └── Created by softprops/action-gh-release@v3 with explicit make_latest:
       true for stable, false for RC (the prerelease flag alone does not
       select the latest channel)
   └── Post-publication assertion:
       scripts/release/verify-latest-channel.sh
       ├── release via /releases/tags/{tag} must exist (HTTP 200)
       ├── prerelease=true for RC, prerelease=false for stable
       ├── bounded retries for GitHub API eventual consistency
       ├── stable must be served by releases/latest
       └── no RC may be served by releases/latest; for an RC the
           non-latest state must persist for a settle window (default 3 polls)

Package Repository (optional: explicit tag/dispatch input + stable/rc channel,
                    protected rc-repo/production-repo environment):
   └── scripts/publish/publish-repo.sh
       ├── apt repository (dpkg-scanpackages + GPG-signed Release/InRelease)
       └── yum repository (createrepo_c + GPG-signed repomd.xml)
       └── Upload: S3 sync OR rsync
```
- Repo publish is dry-run by default (no credentials = prints what it would do)

The publish jobs are separate from the GitHub Release, which is created with
explicit `make_latest` and then checked by
`scripts/release/verify-latest-channel.sh`. A `workflow_dispatch` that names
an old `version` checks out that tag's tooling, so tags predating the verifier
cannot run it; repair the existing release in place rather than re-dispatching
an old tag.

---

## Exact Commands (Copy-Paste)

### Local Development

```bash
# Build release binaries and tarball
make build-release

# Build packages (requires nfpm + envsubst)
make package-deb    # or: make package-rpm
make package-local  # both formats

# Run smoke tests (requires Docker)
make package-smoke-deb
make package-smoke-rpm
make package-smoke-webui

# Run lifecycle tests (requires Docker)
make package-lifecycle-deb
make package-lifecycle-rpm

# Verify everything locally
make check-release-local

# Generate and sign checksums
make sign-checksums
```

### Version Management

```bash
# Bump VERSION and all derived version references
# (Cargo.toml files, ui/package.json, sidebar label, README, install script,
#  hosting templates and their root copies)
make bump-version BUMP_TYPE=patch   # or: minor / major

# Derive package versions
./scripts/version.sh --deb        # <version>
./scripts/version.sh --rpm        # <version>
./scripts/version.sh --deb rc 1   # <version>~rc.1
./scripts/version.sh --rpm rc 1   # <version>~rc.1
./scripts/version.sh --deb nightly   # <version>~nightly.<date>.g<sha>
./scripts/version.sh --rpm nightly   # <version>~nightly.<date>.g<sha>
```

`--rpm` and `--deb` produce identical output: both formats use the `~`
pre-release suffix, which sorts below the stable release in `dpkg` and in
RPM's `rpmvercmp` alike (#432).

### Release a New Version

```bash
# 1. Bump version and update CHANGELOG.md on main
make bump-version BUMP_TYPE=patch   # or: minor / major
# 2. Commit the prepared candidate on main

# 3. Cut the frozen release branch once per minor line from that candidate
#    commit (v<version> -> release/<major>.<minor>).
./scripts/release/cut-release-branch.sh --from <candidate-commit> --push
git switch release/0.4

# 4. Tag the RC on the release branch (triggers release.yml). Signed annotated
#    tags: the field plan's go/no-go verifies the signature, and
#    release-process.md uses the same form.
git tag -s -m "CHV v<version>-rc.1" v<version>-rc.1
git push origin v<version>-rc.1

# Stable: never tag main. On the release branch, commit only docs/** and
# CHANGELOG.md after the final qualified RC, then tag stable — see
# release-process.md, "Promote RC to stable".
```

**Stable tags must be promoted from a qualified RC on the frozen release
branch.** Before pushing a stable tag, the only paths allowed between the
final `rc.N` and `HEAD` are `docs/` and `CHANGELOG.md`, so the published
product code is exactly what the rc lanes exercised, and both revisions must
be contained in `release/<major>.<minor>`. `release.yml` enforces this in the
build job (`scripts/check-rc-drift.sh --base-prefix v<version>
--release-branch release/X.Y --require-base --strict`) and fails before
packaging; there is no skip input. Run the same check locally with
`make check-rc-drift` (which passes `--require-release-branch`). If it
reports product drift, cut a new `rc.N` on the release branch and re-qualify
it instead of tagging stable.

---

## Key Decisions and Rationale

| Decision | Why |
|----------|-----|
| **nFPM instead of cargo-deb/cargo-rpm** | Single tool generates both formats; simpler config (YAML); handles maintainer scripts natively |
| **Generic maintainer scripts** | One `postinstall.sh`/`preremove.sh`/`postremove.sh` for all packages instead of per-package scripts. Safer, easier to maintain, no duplication |
| **Services NOT auto-started** | User must configure network/storage first. Prevents broken first-boot states |
| **Config files `config\|noreplace`** | Modified configs survive package upgrades. No silent overwrites |
| **`/var/lib/chv` and `/etc/chv` preserved on remove** | Data safety. Intentional design choice. User can purge manually if needed |
| **No purge script** | Not implemented. Package remove preserves data by design |
| **Self-hosted runner for KVM** | GitHub-hosted runners don't support nested virtualization. KVM tests need bare-metal or dedicated VM |
| **Frozen release branch (#1046)** | Cut `release/<major>.<minor>` from the next RC/final candidate; only blocker-class backports enter it; cluster-1.0/E-epic work continues on `main` without invalidating the Stage C window |
| **Rolling nightly pre-release** | Single `nightly` tag on GitHub that gets overwritten. Avoids clutter. Users pin to specific nightly versions via exact filename |
| **GPG + Cosign dual signing** | GPG for traditional package manager trust; Cosign for modern Sigstore ecosystem |

---

## Troubleshooting

| Symptom | Cause | Fix |
|---------|-------|-----|
| `nfpm: command not found` | nFPM not installed | `go install github.com/goreleaser/nfpm/v2/cmd/nfpm@latest` or download binary |
| `envsubst: command not found` | gettext not installed | `sudo apt-get install gettext-base` |
| Smoke tests fail with "Docker not available" | Docker daemon not running | `sudo systemctl start docker` or run in CI |
| `rpm` command not found (on Debian) | Can't inspect RPM metadata locally | Use CI, or install `rpm` package |
| `systemd-analyze verify` fails locally | Binaries not in `/usr/bin/` during build | Expected in build container; verified in smoke tests instead |
| Release workflow fails at "Create GitHub Release" | Missing `contents: write` permission | Check workflow `permissions` block |
| `Sign artifacts` job shows "SIGNING NOT CONFIGURED" | Secrets not set on an environment | Add `CHV_RELEASE_GPG_KEY` or `CHV_RELEASE_COSIGN_KEY` to the protected `rc`/`production` environment. A stable tag always fails at this job; with `CHV_REQUIRE_SIGNING=1` (set today) an RC fails too |
| `sign` job fails with "CHV_REQUIRE_SIGNING=1" | Required signing enabled but no keys/valid signature (stable tags are always required; RCs only with the variable) | Configure the signing secrets; do not bypass by publishing unsigned |
| `release` job fails at "Enforce the signature contract" | The signature artifact is missing, empty, or renamed | Check the `sign` job output and `SIGNING-STATUS.txt`; the expected assets are `packages/SHA256SUMS[.cosign].sig` and `chv-<version>-linux-amd64.tar.gz.sha256[.cosign].sig` |
| `local: can only be used in a function` | Bash `local` outside function | Fix: remove `local` keyword from top-level code |
| Nightly/RC RPM sorts below the stable release | CI stamps the Debian-derived `~` pre-release string on both formats; `~` sorts before the base version in RPM too | Expected behavior — nightly → RC → stable is a forward upgrade on both formats (`version.sh --rpm` emits the same `~` strings as `--deb`; see versioning-policy §3.1) |

---

## LLM Agent Quick Reference

**If the user asks you to:**
- "Build packages" → run `make package-local` or `make package-deb` / `make package-rpm`
- "Run smoke tests" → run `make package-smoke-deb` and `make package-smoke-rpm` (requires Docker); `make package-smoke-webui` for the converged WebUI container leg
- "Cut an RC" → prepare on `main`, cut/use `release/<major>.<minor>` (`./scripts/release/cut-release-branch.sh --from <candidate> --push` once per line), tag `vX.Y.Z-rc.N` on the release branch (`git tag -s`), push the tag
- "Cut a stable" → do **not** tag `main`: on `release/<major>.<minor>`, promote from the final qualified RC with only `docs/**` and `CHANGELOG.md` differing, and run `make check-rc-drift` — `docs/release/release-process.md`, "Promote RC to stable"
- "Backport a fix to a release candidate" → classify it against the backport/window-restart table; only blocker-class or explicitly decided cosmetic/docs changes enter `release/<major>.<minor>`, never product features
- "Run exact-tag qualification" → dispatch the lane at `--ref v<version>-rc.N` where the tag is on `release/<major>.<minor>`; publish the support matrix on that release branch
- "Fix the install script" → edit `scripts/install.sh` (not the hosting scripts unless explicitly asked)
- "Update version everywhere" → run `make bump-version BUMP_TYPE=<major|minor|patch>`
- "Review release workflow" → read `.github/workflows/release.yml` and `docs/release/PIPELINE.md`
- "Sign artifacts" → check the protected `sign` job; if `CHV_RELEASE_GPG_KEY` / `CHV_RELEASE_COSIGN_KEY` are absent, explain that an RC degrades gracefully while a stable tag fails closed (`require_signing=1`), and that `CHV_REQUIRE_SIGNING=1` extends the strict path to RCs

**Before modifying any packaging or release file:**
1. Read this document (`docs/release/PIPELINE.md`)
2. Read the specific file you're changing
3. Check if the change affects other files in the pipeline (use the File Map above)
4. Run `make check-release-local` after changes

**Files you should NOT modify without explicit user approval:**
- `packaging/scripts/postinstall.sh`, `preremove.sh`, `postremove.sh` (run as root on user machines)
- `.github/workflows/release.yml` environment protection rules
- `scripts/install.sh` when it downloads and executes binaries

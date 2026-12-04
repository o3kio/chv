# README Showcase Refresh — Public-Interest Plan

- **Status:** Accepted — Phases 1–4 complete; PR #813 merged as `7093ebc8`; 30/60/90-day review pending
- **Date:** 2026-12-04
- **Scope:** `README.md`, `docs/assets/readme/`, a reproducible screenshot harness under `scripts/screenshots/`, and a provenance record
- **Out of scope:** product behavior changes, a hosted live demo, a marketing-site redesign, and new claims about supported deployment topologies

## 1. Goal

Make the first screen of the repository answer three questions in under ten
seconds:

1. **What is CHV?** A control plane for Cloud Hypervisor that runs KVM-based
   workloads on your own Linux hosts.
2. **What does it look like?** A real screenshot of the fleet console, not an
   architecture diagram.
3. **How do I try it?** One pinned install command and a link to the qualified
   quickstart.

The README should attract the right audience — platform engineers, SREs, and
infrastructure teams evaluating lightweight virtualization — without turning
into a feature brochure or overstating the project's maturity.

## 2. What the current README gets wrong

| # | Finding | Effect |
|---|---|---|
| 1 | The first viewport is text, a status table, and an ASCII diagram. There is no product image. | A visitor cannot see what CHV is before deciding whether to keep reading. |
| 2 | The value proposition is abstract ("evaluation platform", "patterns beyond traditional hypervisor stacks") and is repeated. | It describes a category, not a concrete workflow. |
| 3 | The status block says `0.4.0`, while `releases/latest` is `v0.3.0` and the candidate is `v0.4.0-rc.12`. The current-status link is present but easy to miss. | A newcomer may install the wrong thing or think stable is further along than it is. |
| 4 | The README is 247 lines and most of it is install/build reference material. | The product story is buried under operator detail; the public reader leaves before the screenshots they came for. |
| 5 | There is no "what you can do today" section, no proof, and no contributor call to action above the fold. | The repository reads like an internal engineering notebook, not a project inviting users. |
| 6 | The architecture diagram is ASCII and does not render cleanly on narrow screens. | The system shape is harder to understand than it needs to be. |
| 7 | Honesty is present ("What this is not"), but it appears before the product tour. | The scope caveats are correct, but they should follow the value, not replace it. |
| 8 | There is no logo/wordmark, badge row, social preview, or external "learn more" path. | Shared links look plain and the project has no visual identity. |

## 3. Design principles

- **Show the product first.** The hero is a real console screenshot, not a
  diagram.
- **One screen, one idea.** Four strong screenshots beat a twelve-image
  gallery that nobody scrolls through.
- **Honest evidence.** Every screenshot comes from the real SvelteKit UI
  talking to the real Rust BFF. Mock-BFF fixtures are fine for layout tests but
  are not acceptable for the public README.
- **No accidental claims.** Do not show a capability the current release does
  not have (multi-host, backup/restore, live migration, healthy network
  observed state) unless the caption explicitly frames it as a demo or a
  roadmap item.
- **Reproducible.** A checked-in harness regenerates the same shots from a
  disposable database on every RC, so the README does not rot.
- **Keep the caveats.** The technical-preview status, single-host envelope,
  and no-backup/restore boundary stay in the README; they move below the
  product tour.

## 4. Target README information architecture

Proposed order, top to bottom:

1. **Header** — wordmark, one-line description, badge row, three text links
   (Quick start · Documentation · Architecture).
2. **Hero screenshot** — dashboard with a small fleet; caption "CHV fleet
   console — demo environment with example data" if the data is synthetic.
3. **Why CHV** — three concrete outcomes, not six abstract themes:
   - run Cloud Hypervisor VMs from one control plane;
   - design and validate topologies before applying them;
   - operate lifecycle, console, storage, and network state from one UI/API.
4. **Product tour** — three short subsections, each with one screenshot:
   - **Fleet and workload lifecycle** (`/` or `/vms`);
   - **Topology designer** (`/architectures` and a starter canvas);
   - **VM detail and serial console** (`/vms/{id}?tab=console`).
5. **How it works** — replace the ASCII diagram with a compact SVG (Web UI →
   control plane/BFF → agent → stord/nwd), plus a link to
   [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md).
6. **Quick start** — prerequisites in one sentence, the pinned
   `INSTALL_CHV_VERSION=0.4.0-rc.12` command, and a link to
   [`docs/install/quickstart.md`](../install/quickstart.md). Keep the
   stable-vs-candidate explanation short and link to
   [`docs/release/current-status.md`](../release/current-status.md).
7. **Scope and status** — a compact table: technical preview, single host,
   Cloud Hypervisor v53.0, no backup/restore, no multi-host/HA/live migration.
8. **Documentation** — eight links maximum, grouped by "Install", "Operate",
   "Design", and "Contribute".
9. **Build from source** — a short section or a link to the development docs;
   do not duplicate the full build reference.
10. **Contributing, security, license** — a short footer with
    [`CONTRIBUTING.md`](../../CONTRIBUTING.md), [`SECURITY.md`](../../SECURITY.md),
    and the license.

The current long install/build material should move to the existing
`docs/install/` and `docs/` pages, not be deleted without a replacement link.

## 5. Screenshot set

| # | Asset | Route | What it proves | Data source | Priority |
|---|---|---|---|---|---|
| 1 | `dashboard-dark.png` | `/` | Fleet health, capacity, active work, recent tasks | Real host preferred; otherwise disposable demo DB | P0 |
| 2 | `architectures-dark.png` | `/architectures` and a starter canvas | Topology design, validation, plan/drift workflow | Real starter topologies seeded by the control plane | P0 |
| 3 | `vm-console-dark.png` | `/vms/{id}?tab=console` | VM lifecycle + real serial console | Real host with a running VM | P0 |
| 4 | `observability-dark.png` | `/observability` | Native monitoring, honest quality/staleness states | Real host with monitoring enabled for several minutes | P1 |
| 5 | `networks-dark.png` | `/networks` | Network lifecycle/exposure | Demo DB only after #794 is fixed; otherwise skip | P2 |
| 6 | `login.png` | `/login` | Brand and identity gate | No data | P2 |

Notes:

- **Do not use `/networks` as a proof screenshot today.** #794 records that
  network observed state is never reported, so the UI stays `Pending` and
  `/overview` reports `0` healthy networks. Showing a green network would be a
  fabricated claim. Capture it only after #794 lands, or show the honest
  `Pending` state with a caption.
- **Check the dashboard counters before publishing.** #799 records that
  core-managed deployments can show `vms_running=0` while the desired state is
  `Running`. If the live host still exhibits that, either fix #799 first, use a
  view that does not foreground the counter, or caption the demo state. Do not
  paper over it with a fixture.
- **The architecture shots are the safest differentiator.** The six starter
  topologies are seeded by the real control plane, so those screenshots need no
  synthetic fleet data.
- **Four images is the v1 target.** Add the observability shot only if the
  data is real; otherwise defer it to v2.

## 6. How the screenshots are produced

### 6.1 Capture sources

**Option A — real qualified host (recommended for the hero, VM, and console).**

Use an all-in-one `install.sh` host with `/dev/kvm`, create two or three
throwaway VMs from cloud images, and capture the real states. This is the most
credible source: the VM rows, console output, and health values are produced by
the actual stack. The cost is that the capture is manual and host-dependent.

**Option B — disposable real-BFF database (recommended for reproducible
regeneration and the architecture shots).**

Extend the existing
[`scripts/integration/real-bff-e2e.sh`](../../scripts/integration/real-bff-e2e.sh)
pattern:

1. build `chv-controlplane` with the `dev` feature;
2. boot it against a disposable SQLite database and the production migration
   set;
3. stop it, seed one admin plus a small, checked-in demo dataset;
4. restart it, serve the built SvelteKit UI, and capture with Playwright;
5. delete the temporary database and process.

The UI and the BFF are real; only the database rows are synthetic. The README
caption says so. This is the path that can run on every RC and is the default
for the architecture screenshots.

**Option C — mock BFF.** Reject for README assets. `ui/tests/e2e/mock-bff.mjs`
exists to test layout and wire shapes, not to represent the product publicly.

**Recommended combination:** use Option A for the hero, VM detail, and console;
use Option B for the architecture shots and for regenerating everything when no
KVM host is available. If Option A is not available for a release, use Option B
for all shots and caption the set as a demo environment.

### 6.2 Harness shape

Add a small, checked-in tool rather than a one-off manual capture:

```text
scripts/screenshots/
├── run.sh                 # copy DB, seed, boot control plane + proxy, capture, clean up
├── capture.mjs            # Playwright capture script
├── proxy.mjs              # loopback HTTP/WebSocket edge for the console route
├── prepare-demo-db.py     # sanitize display names and refresh timestamps
└── README.md              # how to run, what is real, how to refresh
```

The harness reuses the real control-plane binary, the production migration set,
and the real BFF/UI. It copies the source database with SQLite's backup API and
never writes back to it. The demo rows are real rows from a local deployment;
only display names and timestamps are normalized.

### 6.3 Data story and sanitization

Use a single, deliberately boring demo story so the screenshots look
consistent:

- cluster `edge-eu-1`;
- nodes `hv-01`, `hv-02`, `hv-03`;
- VMs `demo-api-01`, `demo-worker-01`, `demo-db-01`;
- networks `demo-private`, `demo-public`;
- IPs from `192.0.2.0/24` and `198.51.100.0/24` (RFC 5737 documentation
  ranges);
- domains under `example.com`;
- no real usernames, email addresses, API tokens, certificates, or customer
  names.

The SQL fixture must insert only rows the BFF actually reads. It must not
invent a capability: if a resource would be `Pending` in the current product,
the fixture should not mark it `Healthy` just to make the screenshot greener.
For Option A, use the same naming convention and remove the demo VMs after the
capture.

### 6.4 Capture settings

- Viewport `1440×900`, `deviceScaleFactor: 2`, then downscale to `1600` px
  wide for the repository.
- `colorScheme: 'dark'`, `reducedMotion: 'reduce'`, `locale: 'en-US'`,
  `timezoneId: 'UTC'`.
- Freeze the clock with Playwright's clock API at a fixed capture time and
  seed the demo rows relative to that time; timestamps then stay stable across
  runs.
- Set `chv-theme=dark` via an init script before the first paint.
- Wait for `document.fonts.ready`, the page's real content marker (for example
  "Fleet Overview"), and network idle. Do not rely on a fixed sleep.
- Inject CSS to disable animations/transitions and hide scrollbars and toasts.
- Capture the viewport, not the full page, for the hero; capture the relevant
  panel for detail shots.
- Save PNG. Use `sharp` from a tool-local `package.json` (not the app's
  dependencies) to downscale and compress to roughly 250–400 KB per image.

### 6.5 Provenance

Add `docs/assets/readme/PROVENANCE.md` recording, for each image:

- source (`real host` or `demo DB`);
- CHV version and git commit;
- capture date and operator;
- the exact command used;
- any redaction or sanitization performed;
- the known limitations visible in the shot (for example, a `Pending` network).

This is the artifact that keeps the README honest after the person who took
the screenshots has moved on.

### 6.6 Asset layout

```text
docs/assets/readme/
├── chv-wordmark.svg
├── dashboard-dark.png
├── vm-detail-dark.png
├── architectures-dark.png
├── vm-console-dark.png
├── observability-dark.png        # only when the data is real
├── architecture-diagram.svg
├── social-preview.png            # 1280x640 GitHub repository card
└── PROVENANCE.md
```

Put the assets under `docs/assets/` deliberately: binary assets there are
inside the stable-prep documentation allowlist, while `README.md` itself is
not. Use Markdown image syntax where possible so
[`scripts/check-docs-links.py`](../../scripts/check-docs-links.py) validates the
path. If a `<picture>` element is used for dark/light variants, extend the
guard to validate `src`/`srcset` or add a small existence test.

## 7. Visual identity and badges

- **Wordmark:** a simple SVG built from the existing favicon palette
  (`#8f5a2a` on `#fffaf3`) plus the CHV letters. No new illustration system.
- **Badges:** CI (`ci.yml`), latest release (including prereleases), and
  license. Do not add vanity star/download badges.
- **Status:** keep a plain-text "Technical Preview" line next to the release
  badge, linked to `docs/release/current-status.md`.
- **Social preview:** create a separate 1280×640 image and set it in the GitHub
  repository settings. This does not render in the README, but it improves
  every shared link.
- **External link tagging:** add `?utm_source=github&utm_medium=readme` to the
  `cellhv.com` link if the site analytics support it. Do not tag internal
  repository links.

## 8. Execution phases

### Phase 0 — decisions (0.5 day)

- Confirm the capture source (real host, demo DB, or hybrid).
- Confirm the theme (dark-first vs light/dark pairs).
- Confirm the screenshot count (four core images, optional observability).
- Confirm whether the README edit may merge before `v0.4.0` is stable.

**Gate:** written decision in this plan or the PR description.

### Phase 1 — capture harness (1–2 days)

- Build `scripts/screenshots/` and the demo seed.
- Capture the architecture shots first; they do not need a synthetic fleet.
- Capture the real-host shots if a host is available.
- Generate `PROVENANCE.md` and the compressed assets.

**Gate:** the harness runs from a clean checkout and produces the same filenames
and dimensions twice in a row.

### Phase 2 — README rewrite (0.5–1 day)

- Apply the information architecture in §4.
- Add the hero, three tour images, wordmark, badges, and SVG diagram.
- Trim duplicated install/build detail and link the canonical docs.
- Keep the status/scope section honest and visible.

**Gate:** a reader can identify the product, see the UI, and find the install
command without scrolling past the first screen.

### Phase 3 — review and validation (0.5 day)

- Run the validation checklist in §9.
- Render the README on GitHub desktop and mobile widths.
- Run the "screenshot truth" review against the current issue list, especially
  #794 and #799.
- Have a second person review the wording for overclaims.

**Gate:** no broken links, no fake claims, no secrets, and no image over the
size budget.

### Phase 4 — publish and measure (2 hours, then ongoing)

- Merge the README/docs change.
- Set the GitHub social preview and confirm the About/topics.
- Record the baseline and the 30/60/90-day metrics.
- Add "refresh README screenshots" to the RC/stable release checklist.

**Phase 4 status (2026-12-04):** Merged as `7093ebc8` (PR #813). The 1280×640
social preview is checked in as `docs/assets/readme/social-preview.png`;
uploading it is still a manual repository setting because GitHub has no API for
it. The About description, homepage (`https://cellhv.com`), and topics already
match the product. The screenshot refresh is now part of
[`docs/release/release-process.md`](../release/release-process.md) §4. The
baseline is recorded in §10; the 30/60/90-day review is still ahead.

## 9. Validation checklist

- [x] `make docs-check` passes; all new relative image paths resolve.
- [x] `git diff --check` passes.
- [x] The README renders on GitHub desktop and a narrow/mobile viewport with no
      horizontal scroll.
- [x] Every image has descriptive alt text; decorative images are marked empty.
- [x] Total image payload is under ~1.5 MB. GitHub strips `loading` from README
      HTML, so lazy-loading is controlled by GitHub, not this repository.
- [x] No secrets, tokens, certificates, real hostnames, real IPs, or personal
      data are visible.
- [x] Every screenshot is either real or labeled as a demo environment.
- [x] No screenshot claims a capability that is not in the current release.
- [x] The install command matches `docs/install/quickstart.md` and the current
      candidate in `docs/release/current-status.md`.
- [x] The README status line cannot be read as "stable 0.4.0 is released".
- [x] `PROVENANCE.md` matches the committed image bytes.

Verified against the merged tree on 2026-12-04: GitHub rendered the README at
1280 px and 390 px with `scrollWidth == innerWidth`, every screenshot and the
diagram have alt text, the image payload is ~646 KiB including the social card
(~486 KiB in the README), and the committed SHA-256 values are recorded in
`PROVENANCE.md`.

## 10. Measurement

Baseline captured on 2026-12-04:

| Metric | Value |
|---|---|
| GitHub stars | 8 |
| Forks | 2 |
| Watchers | 0 |
| 14-day views / unique visitors | 389 / 67 |
| 14-day clones / unique cloners | 5,450 / 456 (automation-heavy; do not overinterpret) |
| Release-asset downloads (cumulative) | 479 (v0.3.0: 120; candidate RCs: 319; nightly: 40) |

Review at 30, 60, and 90 days:

- GitHub views and unique visitors;
- stars, forks, and watchers;
- release-asset downloads for the current candidate/stable;
- referrers (especially `cellhv.com`, Hacker News, Reddit, and search);
- issues/discussions opened by new users;
- a short qualitative test: show the README to 3–5 target users for five
  seconds and ask what CHV is and how to try it.

Do not add invasive tracking to the README. Use GitHub's built-in traffic data
and release download counts.

## 11. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Screenshots go stale after a UI or release change | Checked-in harness; provenance; add refresh to the release checklist. |
| Readers assume demo data is a real customer deployment | Caption the demo set; use neutral names and RFC 5737 IPs; record the source in `PROVENANCE.md`. |
| The screenshots expose known bugs (#794, #799) | Capture after the fixes, choose views that do not foreground the affected counters, or show the honest state with a caption. |
| The README becomes too heavy | Four images, compressed PNGs, lazy loading, and a hard size budget. |
| The README overclaims maturity | Keep the scope/status table; require a second-person wording review. |
| The README change lands in the stable-prep delta | Put assets under `docs/assets/` and schedule the root README edit after the stable tag or with an explicit maintainer exception. |
| The demo fixture drifts from the schema | Reuse the production migrations; run the harness in CI on a schedule or on demand; fail loudly on seed errors. |

## 12. Resolved decisions (2026-12-04)

The maintainer approved the recommendations below and asked for the README
change to proceed.

| Decision | Choice |
|---|---|
| Capture source | **Hybrid.** Real UI + real Rust BFF, backed by a disposable copy of a real local control-plane database. No mock BFF. |
| Theme | **Dark-only** for v1. |
| Screenshot count | **Four:** dashboard, VM detail, topology designer, serial console. Observability is deferred until its data is real. |
| Logo | Simple SVG wordmark built from the favicon palette. |
| Timing | **Prepare and merge now**, as an explicit maintainer exception to the stable-prep schedule. The status block keeps the stable/candidate distinction visible. |
| Hosted demo | Deferred. A read-only public demo is its own security and operations project. |

The single-host envelope is deliberate: the screenshots show one host because
that is what CHV ships today. No second node, healthy network, or backup surface
is fabricated for the demo.

## 13. Recommended next step

Approve the hybrid capture path and the four-image scope. Then Phase 1 can
start with the architecture screenshots (real starter data, no synthetic
fleet), followed by one real-host capture for the dashboard/VM/console. The
README rewrite can be prepared in parallel and merged once the timing decision
in §12 is settled.

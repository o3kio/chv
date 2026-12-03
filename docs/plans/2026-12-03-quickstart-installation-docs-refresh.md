# Quickstart & Installation Documentation Refresh — Analysis and Plan

- **Status:** Phases 0–3 implemented (2026-12-03); runtime follow-ups are
  listed in the Phase 3 disposition
- **Date:** 2026-12-03
- **Scope:** `README.md` install/development sections, `docs/install/`, the install
  sections of `docs/DEPLOYMENT.md`, install-facing parts of `docs/PACKAGING.md`,
  and one canonical release-status page
- **Out of scope:** installer behavior changes beyond the minimum guards listed
  in Phase 0, packaging changes, and rewriting the full deployment reference

### Phase 0 disposition (2026-12-03)

| Finding | Disposition in the Phase 0 PR |
|---|---|
| P0-1/P0-2 unpinned defaults | `README.md` and `docs/DEPLOYMENT.md` now pin `INSTALL_CHV_VERSION=0.4.0-rc.12` and explain why the unpinned form is not usable yet. An `install.sh` version guard is still an open decision. |
| P0-3 README package snippet | Uses `ASSET_VERSION` for RC asset names, no longer starts unconfigured services, and runs `apt-get install -f` so `chv-node`'s `wireguard-tools` dependency is resolved. |
| P0-4 package guides | Added an explicit "layout only / no admin login" warning, stated that the postinst mints only the credential-encryption key, and pointed the UI edge at "Serving the Web UI in package mode" instead of the from-source §11 nginx example. The full package-mode bootstrap remains Phase 2. |
| P0-5 unauthenticated verification | Replaced with the API-only login + bearer token flow; UI password rotation happens first. |
| P0-6 tier conflict | `scripts/quick-install.sh` now says `[CONTAINER-VERIFIED]`, matching `docs/DEPLOYMENT.md` and the rc.12 fresh-host lane. |
| 0.3.0 / no-UI finding | Source-confirmed: unpinned `install.sh` resolves `0.3.0`, whose control plane does not serve static assets, while the current installer writes the post-#447 proxy-only nginx shape. Not runtime-reproduced in this PR; docs pin rc.12 and the runtime check moves to Phase 3 evidence. |
| Bridge/interface guidance | `docs/DEPLOYMENT.md` now states that `INSTALL_CHV_BRIDGE_IFACE` is used only for the legacy `NO_SEED` path, and the examples no longer set it while seeding. |
| Signing statements | `docs/DEPLOYMENT.md` and the `quick-install.sh` comment now reflect that `*.sha256.sig` is published from `v0.4.0-rc.10`, and that `quick-install.sh` still verifies checksums only. |

### Phase 1 disposition (2026-12-03)

| Finding / deliverable | Disposition in the Phase 1 PR |
|---|---|
| Canonical install entry point | New `docs/install/README.md` routes by goal, tier, and compatibility; `README.md` and the docs index link it. |
| Canonical qualified quickstart | New `docs/install/quickstart.md` covers prerequisites, pinned install, first login, verification, the seeded VM, paths, teardown, and troubleshooting. |
| One installer reference | New `docs/install/installer-reference.md` documents both installers' flags, environment variables, trust checks, wipe/preserve behavior, naming, mode differences, and ports. |
| One release-status page | New `docs/release/current-status.md` carries stable/candidate state, rc.12 artifacts and evidence, missing evidence, qualification history, and status-word definitions. |
| Duplicated release state in entry points | `README.md` and `docs/DEPLOYMENT.md` now link `current-status.md` instead of repeating the candidate story; the `DEPLOYMENT.md` quick sections are slimmed and its detailed reference is retained. |
| `from-github-release.md` status and trust | Stale 0.3.0 status block removed; tarball checksum and signature behavior, local-tarball digest, RC asset naming, and the "installer is apt-based" limit are stated. |
| Bootstrap-token validity (the draft said one hour) | Corrected from the code: the normal loopback API seeding path writes no expiry; only the sqlite fallback sets one hour. Both installers seed the token as one-time. |
| Legacy bridge cleanup | Corrected: the seeded path removes CHV's legacy `chvbr0`, persisted config, and NAT rules; `INSTALL_CHV_NO_BRIDGE=1` skips forwarding/NAT and therefore guest egress. |
| Package tier | Package install/upgrade/remove mechanics are `[CI-VERIFIED]`; their manual TLS/auth/edge configuration is `[CODE-SUPPORTED, UNQUALIFIED]`, not a turnkey path. |
| Still open | `install.sh` minimum-version guard (decision 3), full package-mode bootstrap (decision 1), the remaining Phase 2 rewrites, and Phase 3 runtime/link evidence. The quick-install removal path was pulled into Phase 1 because the quickstart links to it. |

### Phase 2 disposition (2026-12-03)

| Finding / deliverable | Disposition in the Phase 2 PR |
|---|---|
| Package guides were layout-only warnings without a full path | `docs/install/debian-ubuntu.md` and `docs/install/rhel-rocky-alma.md` now cover prerequisites, artifact download/verification, install, the manual TLS/auth/bootstrap steps and the first-admin limitation, ordered first start, verification, upgrade, removal, and troubleshooting. |
| No upgrade runbook | New `docs/install/upgrade.md` covers backups, package upgrade, the ordered restart (control plane → stord/nwd → agent), historical transitions, re-run/wipe/quick-install semantics, verification, and rollback limits. |
| No symptom-based troubleshooting page | New `docs/install/troubleshooting.md` maps gateway, uplink, port, UI, login, enrollment, GPG, arm64, VMM pin, re-run, version-floor, `/dev/net/tun`, secret/certificate, and missing-`chvctl` symptoms to checks. |
| Package lifecycle and channel truth | `docs/PACKAGING.md`, `docs/install/uninstall.md`, and `docs/install/channels.md` were corrected for conffile/removal behavior, generated-secret preservation, restart order, signing state, `~` version ordering, and the package dependency split. |
| `jwt_secret` fallback contradiction | Corrected: every installed unit mounts `/etc/chv` read-only, so the shared `/etc/chv/jwt_secret` fallback cannot be written on package, `install.sh`, or `quick-install.sh` hosts. The installers write a matching strong secret at install time; a broken config must set the matching values explicitly. |
| Cross-links and changelog | `README.md`, `docs/DEPLOYMENT.md`, `docs/install/from-github-release.md`, and `CHANGELOG.md` now link the new pages and describe the Phase 2 deliverables. |
| Still open | Phase 3 link/truth checks, runtime evidence for the `0.3.0`/no-WebUI claim, and final consistency review. |

### Phase 3 disposition (2026-12-03)

| Finding / deliverable | Disposition in the Phase 3 PR |
|---|---|
| No automated docs link guard | New `scripts/check-docs-links.py` checks repository-relative targets and GitHub heading anchors across `README.md`, `docs/install/`, `docs/DEPLOYMENT.md`, `docs/PACKAGING.md`, and `docs/release/current-status.md`. It is wired into CI as the `Documentation links` job and into `make docs-check`, with unit tests for missing files, missing anchors, duplicate-heading suffixes, code-fence exclusion, and recursive directory input. |
| No record separating static checks from runtime claims | New [verification record](../evidence/install-docs/2026-12-03-rc12/verification.md) lists the static checks, links the rc.12 real-KVM/fresh-host/field evidence the docs rely on, and names the claims that remain untested. |
| Cross-link sweep | The Phase 1 and Phase 2 pages now route to each other, to `current-status.md`, and to the upgrade/troubleshooting/uninstall/installer-reference pages; the Phase 3 link guard keeps them honest. |
| Runtime evidence | Reused, not re-run: the published rc.12 exact-tag real-KVM lane (6/6), fresh-host lane (4/4), and field `install.sh --wipe` (`install_rc=0`) remain the runtime basis for the tier labels. No new host install was performed for the docs PRs. |
| Still open | `install.sh` minimum-version guard (decision 3), the full package-mode bootstrap decision (decision 1), a runtime replay of the unpinned `install.sh` → `0.3.0`/no-WebUI finding, a `quick-install.sh --dry-run` transcript, and a package-guide first-start replay on a disposable host. These are recorded as untested in the verification record rather than promoted. |

---

## 1. Objective

Give a first-time operator one authoritative, copy-paste-correct path from a
fresh host to a working CHV deployment, and give every other install mode an
honest, tier-labelled page that states what it does **not** do.

The refresh must:

1. Make the **quickstart** (all-in-one, one command) independent of release
   history. It should read the same on rc.12, 0.4.0 stable, and later.
2. Put **release truth in one place**. Quickstart/install pages link to it
   instead of repeating 5–10 lines of rc-by-rc qualification narrative.
3. Make **manual package installation** truthful: packages are not turnkey,
   the UI is opt-in, and TLS/bootstrap/admin seeding are operator steps.
4. Document the **latest shipped behavior**: binary-served WebUI, proxy-only
   nginx, per-purpose secrets, `core-managed` authority, v53.0 VMM pin,
   x86_64-only artifacts, `--wipe` semantics, and channel/asset naming.
5. Ensure every command in the quickstart has been executed on a disposable
   Ubuntu amd64 host and produced the documented result.

**Definition of done:** a new operator on a fresh Ubuntu 24.04 amd64 host can
follow `docs/install/quickstart.md` only, reach the login page, rotate the
admin password, see the local node enrolled, and see the seeded `dev-vm-1` VM —
with no other document open. A package-only operator can follow
`docs/install/debian-ubuntu.md` (or the RHEL equivalent) and either reach the
same state or hit an explicit, linked "this is an advanced path" branch.

---

## 2. Method and sources examined

| Area | Sources |
|---|---|
| User entry points | `README.md`, `docs/install/*.md`, `docs/DEPLOYMENT.md` |
| Installers | `scripts/install.sh` (header, config generation, nginx, seeding, epilogue), `scripts/quick-install.sh` (usage, release resolution, config, uninstall), `scripts/dev-install.sh` |
| Packaging | `packaging/nfpm/*.yaml`, `packaging/scripts/postinstall.sh`, `packaging/systemd/*.service`, `docs/PACKAGING.md`, `docs/release/package-contract.md` |
| Config truth | `docs/examples/{controlplane,agent,stord,nwd}.toml`, `crates/chv-config/src/lib.rs`, `packaging/config/chv.yaml` |
| Release truth | `VERSION`, `CHANGELOG.md` (rc.12), `docs/release/versioning-policy.md`, `docs/release/verify-release-artifacts.md`, `docs/release/v0.4.0-rc.8-{release-notes,support-matrix}.md`, rc.12 field-qualification evidence |
| Cross-checks | `rust-toolchain.toml`, `ui/package.json`, `Makefile`, route/auth code in `crates/chv-webui-bff/src/router.rs` |

---

## 3. Current documentation inventory

| File | Audience / job today | Verdict |
|---|---|---|
| `README.md` §Install | Primary install entry; one-liner + package snippet + guides table | Keep as short router; fix inaccuracies and link the new quickstart |
| `README.md` §Development | Contributor build/test commands | Rename to avoid colliding with product "Quick Start"; fix Makefile table and toolchain wording |
| `docs/DEPLOYMENT.md` §Quick Start | De facto quickstart, but 170+ lines of rc qualification history interleaved with commands | Split: commands → quickstart; history → release status |
| `docs/DEPLOYMENT.md` §Quick Install | Second quickstart (`quick-install.sh`) with long status/limits prose | Move to quickstart as a comparison row; keep disclosed limits on a dedicated page |
| `docs/DEPLOYMENT.md` §Manual Deployment | Build-from-source/reference deployment | Keep, but cross-link and de-duplicate config blocks |
| `docs/install/debian-ubuntu.md` | Manual `.deb` install | Structurally fine; missing the steps that actually make a package install usable |
| `docs/install/rhel-rocky-alma.md` | Manual `.rpm` install | Same as Debian; also needs the "RPM built, not end-to-end qualified" tier |
| `docs/install/from-github-release.md` | Release download + tarball install | Stale status block; "any Linux" claim conflicts with apt-only tarball installer |
| `docs/install/channels.md` | Stable/RC/nightly/PR selection | Good reference; switching commands omit RC asset-name handling |
| `docs/install/uninstall.md` | Package/tarball removal | Strong; lacks a dedicated `quick-install.sh --uninstall` section |
| `docs/install/guest-monitor-agent.md` | Optional in-guest agent | Good; not linked from the install guides |
| `docs/PACKAGING.md` | Package layout/reference | Useful; stale #423/D3 narrative; install steps omit encryption key, bootstrap, UI opt-in |
| `docs/release/*` | Release engineering | Correct, but no single "what should I install today?" page |
| `docs/install/README.md` | — | **Missing**: no landing page/decision tree for the directory |

---

## 4. Facts the refreshed docs must state

These are the latest behaviors the pages currently miss or contradict. Keep
them in the pages named in §7, not duplicated everywhere.

| Area | Fact to encode | Evidence |
|---|---|---|
| Release state | `VERSION` is `0.4.0`; `v0.4.0-rc.12` is the current candidate (published 2026-12-03, Stage C window open, **not qualified**); `0.3.0` is still `releases/latest` | `VERSION`, `CHANGELOG.md` rc.12, rc.12 evidence |
| RC asset naming | A tag `X.Y.Z-rc.N` publishes package filenames as `X.Y.Z.rc.N`; installed `Version` stays `X.Y.Z~rc.N` on both deb and rpm | `docs/release/versioning-policy.md`, `scripts/version.sh` |
| Quick installer floor | `quick-install.sh` requires **v0.4.0 or newer**; unpinned `latest` currently resolves `0.3.0` and **fails closed**. Until 0.4.0 is stable, the documented command must pin an rc | `scripts/quick-install.sh` `QUICK_INSTALL_MIN_VERSION`, `require_supported_release` |
| All-in-one shape | `install.sh`: binary serves the UI (`[webui] enabled`, `/opt/chv/ui`), nginx is a **proxy-only** edge on `:80`, serial console `/ws/` proxied to agent `:8444` | `scripts/install.sh` `install_configs`, `install_nginx` |
| Quick shape | `quick-install.sh`: package layout, `[webui] enabled`, `http_bind = 0.0.0.0:8080`, **no nginx, no TLS**, console does not work | `scripts/quick-install.sh` header/config |
| Ports | `80` edge, `8080` HTTP/BFF, `8443` gRPC, `8444` agent console, `9103` CP metrics, `9901` agent metrics, `9101` stord, `9102` nwd | `docs/DEPLOYMENT.md` ports table (missing 8444), service configs |
| Credentials | Seeded login is `admin`; bootstrap password is `/etc/chv/initial_admin_password` (0600 root); rotation forced on first login and the password-change gate returns `403 PASSWORD_CHANGE_REQUIRED` until done | install scripts, BFF first-login contract |
| Bootstrap token | `/etc/chv/bootstrap.token`, one-time; the API seeding path writes no expiry, the sqlite fallback sets one hour; package-only installs must create it themselves | `scripts/install.sh` epilogue, `docs/DEPLOYMENT.md` §10 |
| VMM pin | Cloud Hypervisor **v53.0** and matching `ch-remote`; other versions replaced unless `INSTALL_CHV_ALLOW_VMM_MISMATCH=1` (off-pin/unqualified) | installer header, rc.8 support matrix |
| Firmware / image | Firmware pinned rust-hypervisor-firmware 0.5.0 (or `/root/CLOUDHV.fd`); base image is Ubuntu noble/current over TLS, optional `INSTALL_CHV_BASE_IMAGE_SHA256` | installer header/`download_base_image` |
| Architecture | Released artifacts are `linux-amd64` only; both installers fail closed on arm64 before installing anything | installer header, distro guides |
| Network seed | Default: installer creates the network through the API; `chv-nwd` owns `br-<id>` and `10.200.0.1`; legacy `chvbr0` only with `INSTALL_CHV_NO_SEED=1`; one gateway owner enforced | `scripts/install.sh` `seed_dev_resources`, `verify_single_gateway_owner` |
| Wipe | `--wipe` destroys DB, `/etc/chv` (including certs), VMs, host network state, and Core authority state; a plain re-run refuses with persistent data | `docs/install/uninstall.md`, rc.8 notes |
| Secrets | Per-purpose `[secrets]` (`user_jwt`, `console_jwt`, `agent_auth_token`, `credential_encryption`) derive from `jwt_secret` when omitted; `production = true` fails closed | `docs/examples/controlplane.toml`, #662 |
| Authority | `authority_mode = "core-managed"` is the default/qualified single-writer authority; `legacy` is compatibility-only | installer config, `docs/specs/ops/mode-feature-matrix.md` |
| Package reality | Packages ship layout only: no certs, no admin user, no bootstrap token, UI `[webui] enabled = false`, services **not** started | `packaging/scripts/postinstall.sh`, `docs/examples/controlplane.toml`, `docs/PACKAGING.md` |
| Support envelope | Ubuntu noble amd64 is the qualified host; `.rpm` is built/lifecycle-tested but not end-to-end exercised on a real host; multi-host, HA, backup/restore, arm64 are unsupported | `docs/release/v0.4.0-rc.8-support-matrix.md`, `DEPLOYMENT-ARCHITECTURE.md` §7 |

---

## 5. Defects and drift found

### P0 — misleading or non-working documented commands

1. **The advertised unpinned `quick-install.sh` command fails today.**
   `docs/DEPLOYMENT.md` shows
   `curl …/quick-install.sh | sudo bash -s` first, then explains that `latest`
   is `0.3.0` and must be pinned. The script resolves `releases/latest`,
   `0.3.0` fails `QUICK_INSTALL_MIN_VERSION = 0.4.0`, and the run aborts.
   The page's first command must not be one that always fails before 0.4.0 is
   stable.
   *Evidence:* `scripts/quick-install.sh` `resolve_release` /
   `require_supported_release`; `docs/DEPLOYMENT.md:296-326`.

2. **The primary `install.sh` one-liner ships a host with no WebUI.**
   Unpinned, it resolves `0.3.0`, but the **current** installer writes the
   post-#447 `[webui]` config and a **proxy-only** nginx edge. Tag `v0.3.0`
   has no static-file serving in the control plane (no `ServeDir`/SPA
   fallback; `[webui]` is ignored as an unknown section) and the current
   installer no longer writes the old nginx-static config. Result: API/agent
   come up, `/` is a 404. Source-confirmed in Phase 0; runtime reproduction is
   **pending** and belongs to the Phase 3 evidence work (no disposable
   KVM/Ubuntu host was used in this PR).
   *Action:* the docs cannot make the unpinned command primary. Either
   (a) pin the documented one-liner to `0.4.0-rc.12` until 0.4.0 stable,
   and/or (b) add a `quick-install`-style floor to `install.sh`. Do not
   publish a quickstart whose default command is known-broken.
   *Evidence:* `scripts/install.sh` `latest` resolution + `install_configs` +
   `install_nginx`; `git grep ServeDir v0.3.0` (none); `CHANGELOG.md` rc.12
   (latest back to `v0.3.0`).

3. **README's package quick install breaks on RC releases and starts
   unconfigured services.** It builds filenames with `${VERSION}` (an RC asset
   is `${ASSET_VERSION}`), then runs `systemctl enable --now` even though
   packages install no certs/secrets/admin. It does warn below the snippet, but
   the snippet is executable and fails.
   *Evidence:* `README.md:138-155` vs `docs/install/debian-ubuntu.md:42-71`.

4. **The distro package guides omit every step that makes a package install
   usable.** They say "generate or provision certs" and "set `jwt_secret`", but
   do not generate the CA/server cert, do not create `/etc/chv/bootstrap.token`,
   do not create the admin row, do not enable `[webui]`, and do not install an
   edge proxy. Following the guide produces services that cannot enroll and no
   UI. `README` admits package installs do not seed admin; the guides do not.
   *Evidence:* `packaging/scripts/postinstall.sh` (no certs/token/admin),
   `docs/examples/controlplane.toml` `[webui] enabled = false`,
   `docs/examples/agent.toml` bootstrap path, `docs/DEPLOYMENT.md` §10/§11.

5. **`docs/DEPLOYMENT.md` verification command is unauthenticated.**
   `curl -s http://127.0.0.1:8080/v1/nodes -X POST …` has no bearer token;
   `/v1/nodes` is behind `viewer_middleware`, so it returns 401.
   *Evidence:* `docs/DEPLOYMENT.md:487-489`,
   `crates/chv-webui-bff/src/router.rs:220,382`.

6. **Tier labels conflict.** `docs/DEPLOYMENT.md` labels the quick path
   `[CONTAINER-VERIFIED]`; `scripts/quick-install.sh --help` labels it
   `[CODE-SUPPORTED, UNQUALIFIED]`. Pick one (evidence-based) and use it
   everywhere.

### P1 — structure and completeness

7. **No quickstart page and no `docs/install/README.md`.** The only router is
   a README table; `docs/DEPLOYMENT.md` is 58 KB and mixes quickstart, reference,
   manual deployment, multi-node notes, and hosting.
8. **Release history is embedded in install instructions.** The same rc.2–rc.12
   narrative appears in `README`, both `DEPLOYMENT` quick sections, the rc.8
   support matrix, and release notes. Every RC cut edits install docs.
9. **No installer reference.** Env vars (`INSTALL_CHV_SKIP_DEPS`,
   `INSTALL_CHV_SKIP_CLOUD_HV`, `INSTALL_CHV_NO_SEED`, `INSTALL_CHV_NO_BRIDGE`,
   `INSTALL_CHV_WIPE`, `INSTALL_CHV_TARBALL_SHA256`, `CHV_RELEASE_GPG_PUBKEY`,
   `INSTALL_CHV_GPG_PUBKEY_FILE`, `INSTALL_CHV_BASE_IMAGE_SHA256`) and
   `quick-install` flags (`--version`, `--tarball`, `--dry-run`, `--force`,
   `--uninstall`, `--purge`) are spread across script headers and prose.
10. **Port table omits `8444`**, the agent console that nginx's `/ws/` proxy
    targets.
11. **OS/architecture tiers are ambiguous.** Distro guides list Ubuntu 22.04
    as minimum; the qualified host is Ubuntu noble amd64. RPMs are built but
    not end-to-end exercised.
12. **No upgrade page.** Forward-only policy, no auto-restart, conffile
    preservation, the rc.6→rc.7 `chvbr0` duplicate-route cleanup, the
    rc.7→rc.8 `chv-nwd`-before-`chv-agent` restart order, and backup advice are
    scattered.
13. **No install troubleshooting page.** Missing: `ens19` does not exist;
    port 80/8080 already in use; gateway single-owner failure; cert/CA errors;
    agent never enrolls; GPG verification failure; arm64 fail-closed; VMM
    mismatch; where the admin password is; `--wipe` refusal.
14. **README Makefile table is wrong.** `make build` is a debug build, not a
    release build; `make test` runs nextest + doctests; several current targets
    are missing.
15. **README says "Rust (stable)"** while `rust-toolchain.toml` pins `1.98.1`.
16. **`docs/PACKAGING.md` still narrates #423 as unresolved/as-interim** and
    contradicts the shipped `[webui]` opt-in; install steps omit
    `encryption.env`, bootstrap token, admin seed, and UI serving.
17. **`channels.md` switching commands** do not apply the RC asset-name
    transformation even though the page explains it earlier.
18. **`from-github-release.md`** says it works on any Linux but the tarball
    installer installs deps with `apt`; its status block stops at 0.3.0 and
    does not point at the current candidate.
19. **`uninstall.md`** does not document `quick-install.sh --uninstall
    [--purge]` as a first-class path (only mentions it in passing).
20. **Guest monitor agent is not linked** from the host install guides.
21. **Release notes stop at rc.8.** There is no rc.9–rc.12 release
    note/support matrix; the new `current-status.md` must carry the current
    candidate facts, or those notes must be written first.
22. **`INSTALL_CHV_BRIDGE_IFACE` was described as the NAT upstream**, and the
    custom-network example set it while seeding was enabled — but the seeded
    path ignores it (MASQUERADE is subnet-wide; the variable is only used for
    the legacy no-seed bridge). Fixed in Phase 0.
23. **`quick-install.sh` said no signature asset is published on current
    releases**, but `SHA256SUMS.sig` and the tarball `.sha256.sig` are
    published from `v0.4.0-rc.10` onward. The installer still verifies
    checksums only; the comment now says so. Fixed in Phase 0.
24. **`uninstall.md` says `--wipe` destroys "all CHV data"**, but the wipe
    code preserves `/var/lib/chv/images`, `/var/lib/chv/hypervisor-fw`, and
    the monitoring DB (`/var/lib/chv/monitoring/monitoring.db`, tracked in
    [#797](https://github.com/o3kio/chv/issues/797)). The page must list what
    survives; whether the wipe should remove that DB is a product decision.
25. **`install.sh` has no `--help`** and silently ignores unknown flags
    (`--help` would proceed with an install). The installer reference must
    warn about this; a usage guard is a possible follow-up.
26. **`install.sh` nginx section heading says it serves the UI**, while the
    implementation is proxy-only. Fix the heading when touching the script.

### P2 — polish

27. Mixed product naming ("CHV", "CellHV Core") and mixed positioning
    ("technical preview" vs "evaluation platform").
28. No doc freshness banner convention or link checker in CI.
29. `README` docs table does not list a quickstart/install landing page.

---

## 6. Target information architecture

```
docs/install/
├── README.md                    # NEW — choose your path, compatibility matrix
├── quickstart.md                # NEW — canonical all-in-one quickstart
├── installer-reference.md       # NEW — env vars, flags, trust/verification
├── debian-ubuntu.md             # rewrite around a working package-mode flow
├── rhel-rocky-alma.md           # rewrite, with RPM qualification tier
├── from-github-release.md       # tarball/offline path, corrected
├── upgrade.md                   # NEW — forward-only upgrade + transitions
├── troubleshooting.md           # NEW — install/bring-up failure table
├── uninstall.md                 # add quick-install and mode-specific paths
├── channels.md                  # add exact RC/nightly switch commands
└── guest-monitor-agent.md       # unchanged content, linked from all guides

docs/release/
└── current-status.md            # NEW — single release-truth page
```

`README.md` becomes the router; `docs/DEPLOYMENT.md` becomes the deep
deployment/manual reference and links into this tree.

---

## 7. Page-by-page specification

### 7.1 `docs/install/README.md` (new)

Purpose: 30-second decision page.

- **Start here** box: "Just want a working lab? → quickstart".
- Decision table:

  | I want… | Use | Tier |
  |---|---|---|
  | One host, fastest working stack | `quickstart.md` → `install.sh` | qualified path (pin rc until 0.4.0 stable) |
  | One host, no nginx, binary-served UI | `quickstart.md` → `quick-install.sh` | tier as reconciled |
  | Manual `.deb` with my own TLS/edge | `debian-ubuntu.md` | advanced |
  | Manual `.rpm` | `rhel-rocky-alma.md` | advanced; RPM not E2E-qualified |
  | Offline/air-gapped | `from-github-release.md` + local tarball | advanced |
  | Monitor guests | `guest-monitor-agent.md` | optional guest package |

- Compatibility matrix: OS, architecture, KVM, VMM pin, artifact format,
  qualification tier.
- "What CHV does not do" (single host only; no HA; no backup/restore;
  no live migration; no arm64).
- Links: release status, installer reference, upgrade, troubleshooting,
  uninstall.

### 7.2 `docs/install/quickstart.md` (new)

The canonical 10–15 minute path. Structure:

1. **What you get** — control plane, binary-served UI on `:80`, four daemons,
   enrolled node, seeded default network, `dev-vm-1` VM.
2. **Supported envelope** — fresh Ubuntu 24.04 amd64 (qualified), with Ubuntu
   22.04 amd64 as a build-supported host; KVM, root,
   x86_64, Cloud Hypervisor v53.0 supplied/pinned by the installer.
3. **Prerequisites checklist**
   - `/dev/kvm` present and accessible
   - root/sudo
   - outbound HTTPS to GitHub, `cloud-images.ubuntu.com`,
     `api.github.com` (or use the local-tarball path)
   - uplink interface name only for the legacy no-seed path (default `ens19`);
     with the default seed, `chv-nwd` owns the gateway and NAT is subnet-wide
   - ports 80/8080/8443/8444/9101–9103/9901 free
   - no existing `chvbr0` or `10.200.0.1/24` owner (link to cleanup)
4. **Install**
   - Primary command: **pinned to the current candidate** until 0.4.0 is
     stable:
     `curl …/scripts/install.sh | sudo INSTALL_CHV_VERSION=0.4.0-rc.12 bash -s`
   - Note that `bash -s` is required (`set -o pipefail`).
   - Optional network overrides table (`INSTALL_CHV_BRIDGE_IFACE/CIDR`,
     `INSTALL_CHV_NO_SEED`).
   - Optional supply-chain pins (`INSTALL_CHV_BASE_IMAGE_SHA256`,
     `CHV_RELEASE_GPG_PUBKEY` / `INSTALL_CHV_GPG_PUBKEY_FILE`).
   - Expected duration and the "CHV All-in-One Installation Complete!" block.
5. **First login**
   - `http://<host-ip>/`
   - `admin` + `sudo cat /etc/chv/initial_admin_password`
   - forced password rotation; what `403 PASSWORD_CHANGE_REQUIRED` means.
6. **Verify** (run as root; all authenticated where needed)
   ```bash
   systemctl status chv-controlplane chv-agent chv-stord chv-nwd nginx
   curl -fsS http://127.0.0.1:8080/health

   # Rotate the bootstrap password in the UI first, then use the new password.
   command -v jq >/dev/null || sudo apt-get install -y jq
   read -rsp 'admin password: ' ADMIN_PW; echo
   TOKEN=$(curl -fsS -X POST http://127.0.0.1:8080/api/v1/auth/login \
     -H 'Content-Type: application/json' \
     -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')" \
     | jq -r .token)
   curl -fsS -X POST http://127.0.0.1:8080/v1/nodes \
     -H "Authorization: Bearer ${TOKEN}" \
     -H 'Content-Type: application/json' -d '{}' | jq .
   ```
   Note: the seeded admin's JWT carries `must_change_password=true`, so
   `/v1/nodes` returns `403 PASSWORD_CHANGE_REQUIRED` until the UI rotation
   completes. (This is the admin session claim, not the one-time node
   enrollment bootstrap token.) Provide the UI path as the primary method.
7. **Create your first VM** — upload/image, network selected, start, open
   console (only through the `:80` edge/`/ws/` proxy).
8. **Where things live** — config, DB, UI, certs, logs (link to reference).
9. **Upgrade / teardown** — links; warn `--wipe` is destructive.
10. **Troubleshooting** — 5-row table with links to `troubleshooting.md`.

Also include a small "choosing `install.sh` vs `quick-install.sh`" table
(nginx/TLS/console/seed/admin differences) — see Appendix A.

### 7.3 `docs/install/installer-reference.md` (new)

Single table for:

- `install.sh` environment variables: version, tarball path/SHA256, GPG key,
  base-image digest, skip deps, skip Cloud Hypervisor, allow VMM mismatch,
  bridge name/iface/CIDR, no-seed, no-bridge, wipe. State default and
  consequence of each, including "off-pin/unqualified".
- `install.sh` CLI flags (`--wipe`, `--fresh`); explicitly note there is no
  `--help`.
- `quick-install.sh` flags (`--version`, `--tarball`, `--dry-run`, `--force`,
  `--uninstall`, `--purge`, `-h/--help`) and env vars.
- Trust model: tarball `.sha256` always verified; detached signature required
  only when a key is configured; checksum-only is explicitly unsigned.
- Version resolution: `latest` = stable release; RC must be pinned; fallback
  behavior when GitHub API is unreachable; quick-install's 0.4.0 floor.
- Asset naming (`X.Y.Z-rc.N` → `X.Y.Z.rc.N`; installed `~rc.N`).
- A "re-run vs `--wipe`" decision table.

### 7.4 `docs/install/debian-ubuntu.md` (rewrite)

Keep the current structure but add the missing working path:

- Supported versions table with **tier** columns:
  - Ubuntu 24.04 amd64 — qualified (KVM-verified) for `install.sh`
  - Ubuntu 22.04 amd64 — supported build target
  - Debian 12 — package build target
  - arm64 — unsupported (fail-closed)
- Prerequisites: root, `/dev/kvm`, Cloud Hypervisor **v53.0** (`ch-remote`
  53.0 is optional and diagnostic only), firmware, base image, free ports.
- Download with `ASSET_VERSION` (keep current correct logic).
- Verify checksums + link to signatures/SBOM/attestations.
- Install packages.
- **Configure for a working deployment** — either:
  - a compact turnkey sequence (CA + server cert, auth secrets,
    `[webui] enabled = true`, bootstrap token, admin seed, edge proxy), or
  - an explicit box: "packages are an advanced building block; follow
    `docs/DEPLOYMENT.md` §6–§10 plus 'Serving the Web UI in package mode',
    or use `quickstart.md` if you want a working stack." The §11 nginx example
    targets the from-source `/opt/chv/ui` layout, not the package
    `/usr/share/chv/ui` tree.
- Start services only after config; include the order
  (`chv-controlplane` → `chv-stord` → `chv-nwd` → `chv-agent`).
- Verify: `chvctl --version`, daemon versions, health, login, node enrolled,
  UI (if enabled).
- Upgrade → link `upgrade.md`.
- Remove → link `uninstall.md`.
- Troubleshooting → link page + local quick hits.

### 7.5 `docs/install/rhel-rocky-alma.md`

Same shape as Debian, plus:

- Explicit tier: RPMs are built and lifecycle-tested in CI but **not
  end-to-end qualified on a real host**.
- `wireguard-tools` is a hard deb dependency and an rpm recommendation.
- SELinux/firewalld notes if currently implicit (check before writing).
- No `apt-get install -f`; use `dnf`.

### 7.6 `docs/install/from-github-release.md`

- Replace the static status block with a one-line "current release" include
  that links `../release/current-status.md`.
- Fix "any Linux": state that `.deb`/`.rpm` are distro-specific and the
  tarball installer is apt-based (Debian/Ubuntu), or document the manual
  tarball layout for other distros.
- Document offline/local tarball install:
  `INSTALL_CHV_TARBALL_PATH`, `INSTALL_CHV_TARBALL_SHA256`.
- Document the tarball contents and where `install.sh` lives.
- Keep the exact asset-name logic.

### 7.7 `docs/install/upgrade.md` (new)

- Supported direction: forward only; downgrade unsupported.
- Package upgrade steps (deb/rpm) and "config preserved, services not
  auto-restarted".
- Data safety: DB migration is forward-only; back up `/var/lib/chv` and
  `/etc/chv` first.
- Historical transition notes that still matter:
  - rc.6 or earlier → remove legacy `chvbr0` and its networkd/ifupdown files.
  - rc.7 → rc.8+ → restart `chv-nwd` before/with `chv-agent` so startup replay
    seeds the journal.
- `install.sh` re-run refusal and `--wipe` alternative.
- Post-upgrade verification checklist.
- Rollback: point to the package-contract manual rollback procedure; state
  that rollback is not qualified.

### 7.8 `docs/install/troubleshooting.md` (new)

Table-first, with exact commands and log names:

| Symptom | Check | Fix |
|---|---|---|
| Install exits: gateway owner | `ip -4 addr show` for `10.200.0.1` | remove legacy `chvbr0`/drop-ins; `--wipe` if expendable |
| `ens19` not found / no NAT | `ip link` | set `INSTALL_CHV_BRIDGE_IFACE` |
| Port 80/8080 in use | `ss -ltnp` | stop conflicting service or change bind |
| UI 404 | `[webui] enabled` and `dir`; nginx `proxy_pass` | re-run installer / enable webui |
| Login page but API 401 | token/password rotation | rotate on first login |
| Agent not enrolled | `journalctl -u chv-agent`, token file | re-run install, check CA/token |
| GPG verification abort | key/fingerprint | provide correct key or omit (checksum-only, unsigned) |
| arm64 abort | `uname -m` | use x86_64 |
| VMM off-pin warning | `cloud-hypervisor --version` | allow mismatch only if intentional |
| Re-run refuses | persistent data | upgrade or `--wipe` (destructive) |

### 7.9 `docs/release/current-status.md` (new)

Single source for:

- current stable (`releases/latest`), current candidate tag, whether the
  candidate is qualified, Stage C window dates and remaining days;
- artifact names for that tag (including RC filename rewriting);
- what evidence exists (exact-tag lanes, fresh-host lanes, post-publication
  lanes) and what does not;
- "what should I install?" recommendation;
- links to release notes, support matrix, verification, field evidence;
- update procedure: this page is the only place that carries rc-by-rc
  narrative; quickstart/install pages link here.

This page replaces the repeated status blocks in `README.md`,
`docs/DEPLOYMENT.md`, and `docs/install/from-github-release.md`.

### 7.10 `README.md`

- Replace the long §Install with:
  - 2-line product/status statement + link to current status.
  - "Install in one command" with the **pinned** current candidate (or the
    stable command once 0.4.0 ships).
  - Three-row mode table linking `docs/install/README.md`.
  - Remove the inline package snippet or make it a non-executable pointer to
    the distro guide.
- Rename §Development → "Build from source" and fix:
  - Rust is pinned by `rust-toolchain.toml` (1.98.1), not "stable".
  - Makefile table: `make build` = debug; `make build-release` = release + UI;
    `make test` = nextest + doctests; `make check` = release-local checks;
    add `make package-local`, `make integration-kvm`.
- Update the docs table to include `docs/install/README.md` and
  `docs/release/current-status.md`.

### 7.11 `docs/DEPLOYMENT.md`

- Keep the title and deep manual path.
- Replace §Quick Start with ~20 lines: what it does, pinned command, link to
  `install/quickstart.md`, and a 3-bullet disclosure (x86_64, VMM pin, no
  multi-host).
- Replace §Quick Install with a short comparison + link to
  `install/quickstart.md` and `install/installer-reference.md`; keep only the
  disclosed limits that belong to the reference.
- Move all rc-by-rc history to `release/current-status.md`.
- Add `8444` to the ports table.
- Fix the verification command to authenticate.
- Fix the "minimum hardware" framing (already labelled unevidenced; keep).
- Point §"Serving the Web UI in package mode" from the package guides.
- Update the document map / See-also links.

### 7.12 `docs/PACKAGING.md`

- Rewrite the #423/#447 note to describe the shipped truth: packages install
  `/usr/share/chv/ui`, `[webui] enabled = false` by default, the binary can
  serve it when enabled, and the example nginx config is proxy-only.
- Add `encryption.env`, bootstrap token, admin seeding, and UI opt-in to the
  post-install steps (or link the new package-mode guide).
- Add `monitoring-migrations` path.
- Recheck the "Known Gaps" list (repository absent; signing depends on
  secrets; no auto-start).
- Cross-link `install/debian-ubuntu.md` and `install/rhel-rocky-alma.md`.

### 7.13 `docs/install/uninstall.md`

- Add a top-level "Choose your uninstall path" table:
  `install.sh --wipe`, `quick-install.sh --uninstall [--purge]`, package
  remove/purge.
- Document what each removes/preserves (users, `/etc/chv`, `/var/lib/chv`,
  `/opt/chv`, `/usr/share/chv`, nginx site, network state, Core state).
- Keep the existing host-network verification section.

### 7.14 Cross-links

- `docs/install/guest-monitor-agent.md` ← linked from all host guides.
- `docs/release/verify-release-artifacts.md` ← linked from every download
  step.
- `docs/OBSERVABILITY.md` ← linked from the ports/metrics section.
- `docs/OPERATIONS.md` ← linked from troubleshooting/upgrade.

---

## 8. Single-source-of-truth rules

1. **Version/qualification truth lives only in `docs/release/current-status.md`.**
   Other pages may state "current candidate" in one line but must link, not
   duplicate the rc narrative.
2. **Commands use variables, not literals:** `VERSION`, `ASSET_VERSION`,
   `BASE_URL`; never hard-code a package filename that omits the RC rewrite.
3. **Tier vocabulary is fixed:** `[QUALIFIED — KVM-VERIFIED]`,
   `[CONTAINER-VERIFIED]`, `[CI-VERIFIED]`, `[CODE-SUPPORTED, UNQUALIFIED]`,
   `[DESIGN-ONLY]`, `[UNSUPPORTED/ABSENT]`. Each install page states the tier
   of the path it documents.
4. **Defaults are sourced from code:** ports/paths/env names are copied from
   the scripts/config and checked by the doc-truth script (§9).
5. **Destructive commands are labelled** with a warning and a backup step.

---

## 9. Validation plan

### 9.1 Cheap checks (every docs PR)

```bash
# Markdown links resolve (repo-relative)
python3 scripts/check-docs-links.py docs/install docs/release README.md

# Installer scripts still parse
bash -n scripts/install.sh scripts/quick-install.sh scripts/dev-install.sh

# Fact assertions: env names, ports, paths, version floors
./scripts/check-docs-install-truth.sh
```

Add the link checker and truth script to CI's docs/lint job (or a new
`docs` job). The truth script should assert at minimum:

- every `INSTALL_CHV_*` / `CHV_RELEASE_*` name in docs exists in `install.sh`
  or `quick-install.sh`;
- every documented port exists in the relevant config/default;
- docs do not present an unpinned `quick-install.sh` command while the floor
  is above the current stable;
- documented `make` targets exist in the `Makefile`.

### 9.2 Runtime verification (release gate for this docs change)

On a disposable **Ubuntu 24.04 amd64 KVM** host (or the existing fresh-host
lane), execute and record:

1. Pinned `install.sh` (rc.12) clean install → login page, password rotation,
   node enrolled, seeded `dev-vm-1` VM, console through `:80`, metrics on
   `:9103`/`:9901`/`:9101`/`:9102`.
2. Unpinned `install.sh` behavior → confirm or refute the 0.3.0/no-UI finding;
   record the actual result.
3. Pinned `quick-install.sh` clean install → `:8080` UI, admin, enrollment,
   no console (expected).
4. Unpinned `quick-install.sh` → assert it fails closed with the documented
   message.
5. Package install (deb) on a fresh host → follow the rewritten guide exactly;
   assert either a working stack or the explicit advanced-path outcome.
6. Package upgrade and `--wipe`/uninstall → data preservation and cleanup
   claims.
7. `quick-install.sh --dry-run` → no host mutation.

Capture transcripts under `docs/evidence/install-docs/<date>-<tag>/` (or link
the existing m4/fresh-host artifacts). Do not claim a command works from
static reading alone.

### 9.3 Content review

- A reviewer who has never installed CHV follows the quickstart on a clean VM
  without opening another doc; log every question as a doc bug.
- Security review of the trust model text (checksum vs signature vs
  attestation).
- Release manager review of `current-status.md` before each RC/stable cut.

---

## 10. Delivery phases

| Phase | Work | Size |
|---|---|---|
| **0 — Truth hotfixes** | Pin the primary quick-install command; fix README package snippet/Makefile/toolchain; fix DEPLOYMENT auth command + 8444; reconcile quick tier label; source-confirm the 0.3.0/no-UI behavior and pin around it | ~0.5–1 day |
| **1 — New IA** | `docs/install/README.md`, `quickstart.md`, `installer-reference.md`; slim `README` and `DEPLOYMENT` quick sections; add `current-status.md` | ~2–3 days |
| **2 — Package + lifecycle** | Rewrite deb/rpm/from-release; add `upgrade.md`, `troubleshooting.md`; update `PACKAGING.md`, `uninstall.md`, `channels.md` | ~2 days |
| **3 — Guardrails** | Link checker, truth script, CI wiring, evidence transcripts, cross-link sweep | ~1 day |

Suggested PR split:

1. **PR A (P0 truth):** README/DEPLOYMENT fixes only, no new pages. Small,
   reviewable, unblocks users immediately.
2. **PR B (quickstart + index + installer reference):** new pages + slimmed
   entry points.
3. **PR C (package/upgrade/troubleshooting):** remaining rewrites.
4. **PR D (automation):** docs checks + evidence.

If 0.4.0 goes stable during the work, update `current-status.md` and flip the
primary commands from the pinned rc to the stable default in one PR; the rest
of the quickstart should not change.

---

## 11. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Release state changes mid-refresh (rc.12 → 0.4.0 stable) | Keep commands in terms of "current candidate/stable" and centralize in `current-status.md`; update one page |
| Product gap: package-only install is not turnkey | Decide if it is a supported path; if not, label it "advanced/reference" and make quickstart the only turnkey path |
| Product gap: default `install.sh` may install 0.3.0 with no UI | Source-confirmed in Phase 0 (not runtime-reproduced yet); docs pin rc.12, and a min-version guard is decision 3. Runtime reproduction belongs in Phase 3 evidence. |
| Docs claims outrun evidence | Tier labels + runtime transcripts; no "works" claim without a recorded run |
| Scope creep into installer redesign | Limit code changes to version/floor guards explicitly listed; everything else gets a doc workaround |
| Verification needs KVM | Use the existing self-hosted `chv-kvm` lane or a disposable VM; container-only runs cover layout, not VM boot |

---

## 12. Decisions needed before implementation

1. **Package path:** decided for now: manual `.deb`/`.rpm` is documented as an
   advanced, non-turnkey path with an explicit warning. Phase 2 still needs to
   decide whether to write a full package-mode bootstrap or keep the warning
   and route everyone to the all-in-one installers.
2. **Current pin:** decided: publish with `0.4.0-rc.12` pinned and a clearly
   marked stable line, so the docs do not depend on the candidate changing.
3. **Installer guard:** open. Add a `quick-install`-style minimum-version guard
   to `install.sh` (code) or keep solving it only in docs (pin)? Recommendation:
   add the guard so an unpinned run cannot silently install an incompatible UI
   shape.
4. **Quick path tier:** resolved: `[CONTAINER-VERIFIED]`, matching
   `docs/DEPLOYMENT.md` and the rc.12 fresh-host lane. The label is now
   consistent in the script, the deployment guide, and the plan.
5. **Canonical location:** open. Is `docs/install/quickstart.md` the permanent
   URL, or will `cellhv.com` host a copy? Keep one canonical and link the other.

---

## 13. Out of scope

- Redesigning the installer UX, adding subcommands, or changing packaging.
- Multi-host, HA, backup/restore, live migration, or arm64 documentation
  beyond the "unsupported" statements.
- Rewriting `docs/DEPLOYMENT-ARCHITECTURE.md` or the ADR set.
- Generating a static docs site (no site generator exists in-repo today).

---

## Appendix A — Install mode comparison (for the quickstart table)

| Property | `install.sh` (qualified) | `quick-install.sh` (lab) | Manual packages |
|---|---|---|---|
| UI served by | control plane `:8080` behind nginx `:80` | control plane `:8080` directly | opt-in `[webui]`, operator edge |
| TLS | self-signed CA/certs generated | generated for gRPC; **no HTTPS edge** | operator-provided |
| Console `/ws/` | yes, nginx → agent `:8444` | **no** | only with an edge |
| Admin seeded | yes, forced rotation | yes, forced rotation | **no** (operator must seed) |
| Bootstrap token | yes, one-time | yes, one-time | **no** (operator must create) |
| Default network + test VM | yes (`dev-vm-1`) | **no** | **no** |
| VMM | v53.0 pinned/replaced | v53.0 pinned/replaced | operator must pre-stage v53.0 (`ch-remote` optional, diagnostic only) |
| Version floor | current artifact | v0.4.0 | current package |
| Re-run | refuses with data; `--wipe` | upgrades in place; `--force` for foreign layouts | package upgrade |
| Tier | qualified path | `[CONTAINER-VERIFIED]` | advanced / non-turnkey |

## Appendix B — Verified reference values

**Ports:** 80 (edge), 8080 (HTTP/BFF), 8443 (gRPC), 8444 (agent console),
9103 (control-plane metrics), 9901 (agent metrics), 9101 (stord), 9102 (nwd).

**Paths:** `/etc/chv/*.toml`, `/etc/chv/certs/`, `/etc/chv/encryption.env`,
`/etc/chv/bootstrap.token`, `/etc/chv/initial_admin_password`,
`/var/lib/chv/controlplane.db`, `/var/lib/chv/agent/core.db`,
`/var/lib/chv/nwd/{topologies,policies,exposures,dhcp}/`,
`/var/lib/chv/monitoring/monitoring.db`, `/run/chv/`, `/opt/chv/ui/`
(installer) or `/usr/share/chv/ui/` (packages),
`/usr/local/share/chv/migrations/` (installer) or
`/usr/share/chv/migrations/` (packages).

**Credentials:** `admin` / `/etc/chv/initial_admin_password`; first login
forces rotation. The bootstrap token is one-time; the API seeding path leaves
its expiry unset, while the sqlite fallback sets one hour.

**Release naming:** tag `v0.4.0-rc.12`; package version `0.4.0~rc.12`; asset
filename version `0.4.0.rc.12`; tarball `chv-0.4.0-rc.12-linux-amd64.tar.gz`.

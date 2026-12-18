# Exact-tag fresh-host lane — v0.4.0-rc.23

**Status:** `PASS` 4/4 on the published `v0.4.0-rc.23` tag
(`e057da25953f80c39783d9d1cd93594e56cc7300`).

- [Run 50313279730](https://github.com/o3kio/chv/actions/runs/50313279730) —
  `workflow_dispatch` on ref `v0.4.0-rc.23`, candidate commit
  `e057da25953f80c39783d9d1cd93594e56cc7300`. It ran from
  `2026-12-18T14:15:40Z` to `14:28:38Z` on the isolated ephemeral self-hosted
  `chv-kvm` runner `chv-kvm-qual-vm-20261218T141521Z`; the job ran from
  `14:15:44Z` to `14:28:38Z` and finished `success`.
- The harness built candidate tarball and `.deb` packages from the tag tree,
  installed and operated the candidate, upgraded from `v0.3.0`, and exercised
  the published quick installer at the pinned tag for `0.4.0-rc.23`.
- **Environment:** clean Ubuntu noble amd64 root filesystem and systemd inside
  a debootstrap + `systemd-nspawn` container on the self-hosted `chv-kvm`
  runner. It shares the **host kernel and network namespace**, has **no
  `/dev/kvm`**, and is **not** a bare-metal or cloud-VM host. VM execution is
  covered by the real-KVM m4.3–m4.8 lane, not here.

## Results

| Leg | Result | rc | Duration | Assertions |
|---|---|---:|---:|---|
| `install-tarball` | pass | 0 | 74 s | candidate `install.sh` rc 0; four units active with zero restarts; encryption key `0600 chv:chv`; admin login + forced rotation; WebUI; node `TenantReady`/`healthy`/schedulable at version `0.4.0`; all four `/metrics` endpoints; credential/WAL persistence across a CP restart; candidate commit reported by every binary; default TLS edge (`:443` HSTS, HTTPS login, `:80` redirect, `wss://` console proxy); uninstall removes units/binaries and listeners while preserving config/data; purge removes config, data, logs, and binaries |
| `install-packages` | pass | 0 | 24 s | `apt-get update` rc 0; `dpkg -i` initial rc 1 (missing deps), `apt-get install -f -y` rc 0, `dpkg --audit` clean; `chv-controlplane`, `chv-node`, `chvctl` `0.4.0`; every binary reports candidate commit `e057da2`; packaged units and conffiles present; `chv`/`chv-stord` users; encryption key contract |
| `upgrade` | pass | 0 | 78 s | `v0.3.0` installed and operated with an identifiable operator account; candidate `install.sh` re-run fails closed on persistent data (`RERUN_GUARD=persistent-data`); candidate `.deb` package upgrade rc 0 with systemd vendor units and no legacy `/etc` shadow; preserved config/keys/operator/admin state; services restart to zero restarts; node `TenantReady` at version `0.4.0`; admin re-login; WebUI; all four `/metrics` endpoints |
| `quick-install` | pass | 0 | 35 s | published quick installer at pinned tag `e057da25` installs `0.4.0-rc.23`; four units active with zero restarts; default binary TLS edge on `:443` (HSTS, Secure HttpOnly SameSite=Strict session cookie, certificate chaining to the CHV CA; no nginx edge, no `:80` redirect, `wss://` console unavailable on the binary path per #447); node enrolled and visible at version `0.4.0` (observed `state: HostReady`, `health: degraded`, `schedulable: false`; the leg asserts enrollment and version visibility, not schedulability); admin login + forced rotation; all four `/metrics` endpoints; CP restart with a new process, rotated credential, and WAL retention; all four binaries report version `0.4.0` and commit `e057da25` |

`LEG_FAILURES=0` and `LEG_RC=0` in every leg; no `WARN` assertion lines. The
quick-install leg's captured node read `state: HostReady`, `health: degraded`,
`schedulable: false`; the leg asserts enrollment and version visibility, not
schedulability. The tarball and upgrade legs recorded
`TenantReady`/`healthy` and schedulable nodes; the package-install leg is a
static packaging contract with services expected down. The deb first-install path is
the documented `dpkg -i` + `apt-get install -f -y` sequence: the initial `dpkg` rc 1 is the expected unresolved-dependency state,
and the lane asserts `dpkg --audit` is clean afterwards. The quick-install leg
installs the published `0.4.0-rc.23` release through the pinned quick installer
and its binaries report build `2026-12-17` (matching the published artifact
verification), while the tag-tree tarball/package build used by the other legs
reports build `2026-12-18`.

## Uploaded artifact verification

Both GitHub artifacts were downloaded through the API and their SHA-256
digests matched GitHub's artifact metadata:

```text
4032196b757c31889756e5645e8da15eedbc194956f3f333f9d2420ae3cf4e22  fresh-host-qualification-50313279730 (artifact 17235765198)
b7fc2d1849e8dd988c1147b59b4a186e0f92c165acdc8d786aaf0eb495214e09  fresh-host-qualification-50313279730-results (artifact 17233589925)
```

The full and results-only `results.tsv` files are identical. The summary
records candidate commit `e057da25953f80c39783d9d1cd93594e56cc7300` and
previous release `v0.3.0`.

## Candidate artifacts

The lane built the tarball and packages from the tag tree. Digests recorded by
the run summary:

```text
candidate_tarball  5161ebf8cda58c81c3cbaad26d465c501c0b02dfcf37dd4a1ff75742a60d6ff7  chv-0.4.0-linux-amd64.tar.gz
previous_tarball   45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d  chv-0.3.0-linux-amd64.tar.gz
023478c93d337ae215e786e543e2b759220dfab2a638d12c928d438a52aa1619  chv-controlplane_0.4.0_amd64.deb
5a8a0c07ba72769f9708186099bddab443bf8a16290107e228628d7df48bc316  chv-monitor-agent_0.4.0_amd64.deb
bf6953fac272ad9651df47cafce22cd2331e6a5659125b9b3ad0fc6057fb9da1  chv-node_0.4.0_amd64.deb
00e1b230694f6921ed17de49a986b996a2cbc3f7e5e5902eafbf4a8d6c0ef0b5  chvctl_0.4.0_amd64.deb
quick_install_script 287fc49dec3e8c925858a16b4fb3dfa7e0acb5ead95aadd32612c7e989477a2a  quick-install-e057da25953f80c39783d9d1cd93594e56cc7300.sh
```

These are the lane's build outputs, not the published release assets. The
published tarball (SHA-256
`6ded8fc5adc69e2bea36edc8775102f7749f1262e34cd468988a90fe311a6266`) is
verified separately in the
[published release verification](release-verification.md).

## What this does and does not claim

- It claims exact-tag fresh-host 4/4 on the rc.23 tag tree in the CI
  container environment, including install, operate, upgrade, package install,
  quick install, uninstall, and purge legs. No result is transferred from
  rc.22 (withheld) or any earlier candidate.
- It does **not** open or complete the rc.23 Stage C window, qualify
  `v0.4.0`, or tag stable `v0.4.0`. Stage C opens only with a clean install of
  the published rc.23 artifact on the qualification/test host after both
  exact-tag lanes pass; it is not opened by this container lane. A separate
  [rc.23 clean install on the nested-KVM test host `dev`](clean-install-day1.md)
  opened the window at `2026-12-18T15:00:19Z` with day 1 recorded; it remains
  open and incomplete, so rc.23 is still unqualified.
- It is not bare-metal or cloud-VM evidence, and it does not run VMs (no
  `/dev/kvm` in the container).
- It does not qualify multi-host, placement, migration, backup/restore, or
  any other cluster-1.0 capability.

# Fresh-host install / upgrade / uninstall lane — v0.4.0-rc.19

**Status:** `PASS` 4/4 at the published `v0.4.0-rc.19` tag commit
(`8d7b3a94f4790c0a48318d865cd76097b45871ca`), executed 2026-12-14.

- **How it was run.** No GitHub self-hosted runner is registered
  (`actions/runners` total is 0), so this is **not** a GitHub Actions run.
  The workflow's own driver, `scripts/integration/qual/fresh-host.sh`, was
  run directly on the test host with the same arguments the
  `fresh-host-qualification.yml` job uses (candidate tarball/packages built
  from the tag tree with `CHV_GIT_SHA=8d7b3a94…`, previous release `v0.3.0`,
  quick-install ref pinned to the tag SHA). The driver is the same one the
  workflow calls; only GitHub's self-hosted runner orchestration is absent.
  The quick-install leg fetched the published quick-install script at the tag
  SHA and installed release `0.4.0-rc.19`. Treat this as local evidence, not a
  CI run.
- **Environment:** Ubuntu 24.04.5 LTS host (the test instance, itself a KVM
  guest with nested virtualization) running a clean Ubuntu noble amd64 root
  filesystem and systemd inside a debootstrap + `systemd-nspawn` container.
  The container shares the **host kernel and network namespace**, has **no
  `/dev/kvm`**, and is **not** a bare-metal or cloud-VM host. VM execution is
  not exercised here; the exact-tag real-KVM m4.3–m4.8 lane is the VM lane, and
  on rc.19 it has **not run**.
- **Published artifact:** `v0.4.0-rc.19` was published at
  `2026-12-14T15:39:30Z` as a GitHub pre-release before the quick-install leg
  ran. The published tarball SHA-256 is
  `91bcf5f0506db0a55ebca7714ba0205381176866464fe44fe014c12239c3b20c`;
  `chv-0.4.0-rc.19-linux-amd64.tar.gz.sha256.sig` and `SHA256SUMS.sig` both
  verify against the release key fingerprint
  `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`
  (`CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>`), and
  every `.deb`/`.rpm` in `SHA256SUMS` matches. The four daemons extracted from
  the tarball report `0.4.0 (commit 8d7b3a94, build 2026-12-14, channel
  stable)`.

## Results

| Leg | Result | rc | Duration | Assertions |
|---|---|---|---|---|
| `install-tarball` | pass | 0 | 67 s | candidate `install.sh` rc 0; four units active with zero restarts; encryption key `0600 chv:chv`; admin login + forced rotation; WebUI; node `TenantReady`/`healthy`/schedulable at version `0.4.0`; all four `/metrics` endpoints; credential/WAL persistence across a CP restart; all four daemons report the candidate commit (`chvctl` is not installed by this leg; #1037); purge removes binaries, units and listeners |
| `install-packages` | pass | 0 | 14 s | `dpkg -i` initial rc 1 (missing deps), `apt-get install -f -y` rc 0, `dpkg --audit` clean; `chv-controlplane`, `chv-node`, `chvctl` `0.4.0`; packaged units and conffiles; `chv`/`chv-stord` users; encryption key contract |
| `upgrade` | pass | 0 | 65 s | `v0.3.0` → rc.19 through the package upgrade path; admin account preserved; node visible at version `0.4.0`; all four `/metrics` endpoints |
| `quick-install` | pass | 0 | 28 s | published quick installer at the tag SHA installs release `0.4.0-rc.19`; four units; node and version; all four `/metrics` endpoints; CP restart with a new process, credential and WAL retention; candidate commit persisted; purge removes binaries, units and listeners |

`LEG_FAILURES=0` and `LEG_RC=0` in every leg; the driver reported
`errors=0 warnings=0`. The deb first-install path is the documented
`dpkg -i` + `apt-get install -f -y` sequence: the initial `dpkg` rc 1 is the
expected unresolved-dependency state, and the lane asserts `dpkg --audit` is
clean afterwards.

**Repeat.** The full lane was run a second time later on 2026-12-14 (after
stopping the host's rc.19 stack so the shared-network port preflight could
pass). It passed 4/4 again with the same `errors=0 warnings=0` shape:
`install-tarball` 99 s, `install-packages` 19 s, `upgrade` 73 s,
`quick-install` 37 s. The second run was also used to check a host anomaly:
the first run overlapped a period in which the host's `/dev/null` was found
replaced by a root-owned regular file (see the day-1 record). The repeat run
did **not** change `/dev/null`; the replacement is not reproducible from this
lane and is not attributed to it.

The per-leg `grep: …-results.txt: No such file or directory` lines in the
driver log are a cosmetic defect in the tag's driver (`run_boot_leg` removes
the container root and then greps the removed transcript instead of the copied
evidence file). They do not affect the result rows or the exit status. It is
filed as **#1038** and is intentionally **not** fixed here: a change to
`scripts/integration/qual/fresh-host.sh` is a non-doc path, and
`scripts/check-rc-drift.sh` allows only `docs/**` and `CHANGELOG.md` after the
final-RC tag, so touching it now would make rc.19 non-promotable.

## Candidate artifacts

The lane built the tarball and packages from the tag tree. Digests recorded by
the driver:

```text
candidate_tarball  9ddf6323fbfbfd584210e40b60ef9f731febd945def6c1a6342aebab28ba1db0  chv-0.4.0-linux-amd64.tar.gz
previous_tarball   45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d  chv-0.3.0-linux-amd64.tar.gz
311a6d287804efd06c91d30f969dc7651140261dd7141727ab847a44c982c7eb   chv-controlplane_0.4.0_amd64.deb
7717af9aa1e1b54ecafaf015ef722afb9b71de4bbec22931bd17e30166cc2836   chv-monitor-agent_0.4.0_amd64.deb
a79b651bc145e0085fd04258a49e3cf07f0995ed93eda70ee016c0935a013564   chv-node_0.4.0_amd64.deb
f73e8a86f3b56e5038a387db3a84b3739aa35263fb838cf16fc067c0983094b5   chvctl_0.4.0_amd64.deb
quick_install_script 6d29c9d8bef9399e431498aed5a30d092877da130dde50bfcd1dd44fc015fbc1  quick-install-8d7b3a94f4790c0a48318d865cd76097b45871ca.sh
```

These are the lane's own build outputs (the driver builds the candidate, as it
does in CI), not the published release assets. The published artifact was
verified separately (above), and the quick-install leg installed the published
rc.19 release.

## What this does not claim

- It does not complete the rc.19 Stage C window or qualify `v0.4.0`.
- It is not a GitHub Actions run, bare-metal evidence, or cloud-VM evidence,
  and it does not run VMs (no `/dev/kvm` in the container).
- It does not qualify multi-host, placement, migration, backup/restore, or
  any other cluster-1.0 capability.
- It does not transfer rc.18 or earlier evidence to rc.19.
- It does not make the qualification tree a trust boundary: the container
  installs and executes candidate artifacts staged under `CHV_QUAL_ROOT`, the
  `chv`-owned `/var/lib/chv` parent tree. That trust-boundary gap is **#1033**
  and is not fixed here.

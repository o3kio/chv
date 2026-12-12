# Fresh-host install / upgrade / uninstall lane — v0.4.0-rc.18

**Status:** `PASS` 4/4 on the published `v0.4.0-rc.18` tag
(`770171215a15106890aa0b05e8127626af4dc18d`).

- [Run 48933597163](https://github.com/o3kio/chv/actions/runs/48933597163) —
  `workflow_dispatch` on ref `v0.4.0-rc.18`, candidate commit
  `77017121`. The harness installed from the candidate tree built at the tag
  and upgraded from `v0.3.0`.
- **Environment:** clean Ubuntu noble amd64 root filesystem and systemd inside
  a debootstrap + `systemd-nspawn` container on the self-hosted `chv-kvm`
  runner. It shares the **host kernel and network namespace**, has **no
  `/dev/kvm`**, and is **not** a bare-metal or cloud-VM host. VM execution is
  covered by the real-KVM m4.3–m4.8 lane, not here.

## Results

| Leg | Result | rc | Duration | Assertions |
|---|---|---|---|---|
| `install-tarball` | pass | 0 | 74 s | candidate `install.sh` rc 0; four units active with zero restarts; encryption key `0600 chv:chv`; admin login + forced rotation; WebUI; node `TenantReady`/`healthy`/schedulable at version `0.4.0`; all four `/metrics` endpoints; credential/WAL persistence across a CP restart; candidate commit reported by every binary; purge removes binaries, units and listeners |
| `install-packages` | pass | 0 | 16 s | `dpkg -i` initial rc 1 (missing deps), `apt-get install -f -y` rc 0, `dpkg --audit` clean; `chv-controlplane`, `chv-node`, `chvctl` `0.4.0`; packaged units and conffiles; `chv`/`chv-stord` users; encryption key contract |
| `upgrade` | pass | 0 | 74 s | `v0.3.0` → rc.18; admin re-login with rotated password; WebUI; node visible at version `0.4.0`; all four `/metrics` endpoints |
| `quick-install` | pass | 0 | 32 s | candidate quick installer at `77017121`; four units; node and version; all four `/metrics` endpoints; CP restart with a new process, credential and WAL retention; all four binaries report `0.4.0` |

`LEG_FAILURES=0` in every leg; no `WARN` assertion lines. The deb first-install
path is the documented `dpkg -i` + `apt-get install -f -y` sequence: the
initial `dpkg` rc 1 is the expected unresolved-dependency state, and the
lane asserts `dpkg --audit` is clean afterwards.

## Candidate artifacts

The lane built the tarball and packages from the tag tree. Digests recorded by
the run summary:

```text
candidate_tarball  4d2d0c62e44125539cf4dd744836b2c4f309235219e7434c32d5f566cdabfc80  chv-0.4.0-linux-amd64.tar.gz
previous_tarball   45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d  chv-0.3.0-linux-amd64.tar.gz
6f86a02b0646c7149d4cf18ede55778ad5616fb01404d9e2f2dcd24aa7f3bee5  chv-controlplane_0.4.0_amd64.deb
fe4863bb3baab1c25bb2aeda5e74e86ec8c44724759a90ecfb7b6743ff275e35  chv-monitor-agent_0.4.0_amd64.deb
8b49cf240166fc2bfbbabe4c4507dd95295920746f1f921b6a26a24836bba751  chv-node_0.4.0_amd64.deb
e578d97f322146df60bf3908402b9539f6617007d081bbb04fb66f53b793f66d  chvctl_0.4.0_amd64.deb
quick_install_script 310cca45c32a5dba5d81397b81e0f4cf2d38ea63dcb6e0b1719e4385ab5062c1  quick-install-770171215a15106890aa0b05e8127626af4dc18d.sh
```

These are the lane's build outputs, not the published release assets. The
published tarball (SHA-256
`c65d5d295f77d1b5e753e975017bb844074d84d2af9944b10d44413f418ce454`) is
verified separately in the
[delete/drift day-1 record](delete-drift-reverification.md).

## What this does not claim

- It does not complete the rc.18 Stage C window or qualify `v0.4.0`.
- It is not bare-metal or cloud-VM evidence, and it does not run VMs (no
  `/dev/kvm` in the container).
- It does not qualify multi-host, placement, migration, backup/restore, or
  any other cluster-1.0 capability.
- It does not transfer rc.17 or earlier evidence to rc.18.

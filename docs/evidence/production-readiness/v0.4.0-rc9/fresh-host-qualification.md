# Fresh-host qualification (#666 + #556) — v0.4.0-rc.9

**Status:** `PASS` — filled from the post-publication run
[46391384862](https://github.com/o3kio/chv/actions/runs/46391384862)
(tag `v0.4.0-rc.9`, 2026-11-30). All four legs are green; the evidence
artifact was downloaded and re-checked against its own `results.tsv`.

**Gate:** [#666](https://github.com/o3kio/chv/issues/666) requires the
documented install → operate → upgrade → uninstall path to be demonstrated on
a fresh host for the candidate. [#556](https://github.com/o3kio/chv/issues/556)
covers the published one-line quick installer.

**Candidate:** `v0.4.0-rc.9` (package version `0.4.0~rc.9`; published asset
version `0.4.0.rc.9`). The source `VERSION` file holds the base `0.4.0`
because `release.yml` takes the `rc.9` prerelease suffix from the tag. The
lane itself builds from the bare `VERSION`, so its local candidate tarball is
`chv-0.4.0-linux-amd64.tar.gz` and `--candidate-version` is `0.4.0`.
**Commit:** `3fc61d751b1ac8b283ad0a0727468b2bdd6ce59e`.
**Tag object:** `edfb0f5bf67f323d257d70d930f5a5a8417376e0` (annotated,
signed by `Zoorpha <aaron@kubedo.com>`; `git tag -v` reports
`ED25519 key SHA256:v903QFOI6qt9Gz5e7DZdZOyVNXUn4tKd/Fafyo0qj28`).

The `install-tarball`, `install-packages`, and `upgrade` legs build candidate
artifacts locally from that commit; the `quick-install` leg fetches
`scripts/quick-install.sh` from the pinned tag commit and installs the
**published** `v0.4.0-rc.9` release assets (the installer reports
`release 0.4.0-rc.9`, and the installed binaries report build commit
`3fc61d75`, channel `stable`, version `0.4.0` — the same `VERSION`-derived
string every RC build reports). The pinned quick-install script
(`09dbe6917a14c6818ddcce7769020af893b2c656a739777c3500472885eee287`) is
byte-identical to `scripts/quick-install.sh` at the tag.

**Runtime lineage:** rc.9 carries the post-rc.8 product delta (#706
audit-outbox adoption, #776 fixes, the Tailwind 3→4 move and dependency
majors), so the rc.2 runtime lane is **not** evidence for it. The fresh-host
lane does not execute VMs and does not add a real-KVM claim; the real-KVM
full lane and the §6.4 pre-window drills are separate evidence. The real-KVM
lane is green on the byte-identical rc.9 product tree via a tag-derived
harness ref ([46403218536](https://github.com/o3kio/chv/actions/runs/46403218536)),
and `m4.4` passes on the literal tag when run alone
([46432615523](https://github.com/o3kio/chv/actions/runs/46432615523)). A
literal-tag *full* lane fails `m4.4` because `m4.3`'s durable nwd journal
precedes it and the tag harness cannot clean it — not because of product
behavior. See [`real-kvm-full-lane.md`](real-kvm-full-lane.md).

---

## 1. Environment (honest label)

A clean Ubuntu noble amd64 root filesystem and systemd inside a debootstrap +
systemd-nspawn container on the self-hosted qualification runner.

- It shares the **host kernel** and the **host network namespace**.
- It has **no `/dev/kvm`**.
- It is **not a bare-metal host and not a cloud VM**.

This is the same container tier used for the rc.1 and rc.5 fresh-host runs, so
the result is comparable across candidates; it is not a substitute for the
field host.

## 2. Legs

Downloaded evidence artifact: `fresh-host-qualification-46391384862`
(job `Fresh-host install/upgrade/uninstall`, 09:31:51–09:41:11 UTC, ~9m20s).

| Leg | Result | Duration | What it exercised |
|---|---|---|---|
| `install-tarball` | pass (`rc=0`, 0 leg failures) | 70 s | published-path tarball install, first boot, four units active, listeners released on purge |
| `install-packages` | pass (`rc=0`, 0 leg failures) | 12 s | `.deb` set install, `encryption.env` is `0600 root:root` with a 64-hex key, packaged units fail closed without certs |
| `upgrade` | pass (`rc=0`, 0 leg failures) | 101 s | `v0.3.0` → candidate upgrade, node visible and reporting, `/metrics` served by all four services |
| `quick-install` | pass (`rc=0`, 0 leg failures) | 32 s | published `v0.4.0-rc.9` via `scripts/quick-install.sh` at the tag: four units active with zero restarts, admin login and password rotation, rotated credential and on-disk WAL survive a control-plane restart, WebUI served |

`results.tsv` (both the artifact copy and the checked-in expectation) records
`install-tarball 70`, `install-packages 12`, `upgrade 101`, `quick-install 32`
seconds, all `pass / rc=0`.

## 3. Artifact digests

From the run's `summary.md` / `candidate-digests.txt`:

```
candidate_tarball  c2c84f7d826e91300615673aabe07287b69c527678e04e199eca3ce65f51d4c4  chv-0.4.0-linux-amd64.tar.gz
previous_tarball   45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d  chv-0.3.0-linux-amd64.tar.gz
7d3bf9e3abdfed181021f2685b016664e2889b4528899c91a5a39a13d67152cb   chv-controlplane_0.4.0_amd64.deb
1bf06ff7b54233cf9e7ebd64252e197d0bdd04a71ea7cfb5f5af2d24f45c448a   chv-monitor-agent_0.4.0_amd64.deb
fdbc16c3397d01786b2323e4d1ecace00a694b098662bdefddea0ecf3ab49560   chv-node_0.4.0_amd64.deb
897d704c0f52c8d6f1f5956adde31c7092409ca8eae0edac515177978bfdd9db   chvctl_0.4.0_amd64.deb
```

The **published** rc.9 assets (tarball `4803e981…`, eight package digests) are
recorded in the field profile's
[artifact identity](../v0.4.0/field-qualification/00-profile-and-host.md#artifact-identity);
the `quick-install` leg installed those published assets, while the local
build above is what the tarball/package/upgrade legs exercised.

## 4. What this does and does not prove

Proved: the documented install, upgrade, operate and uninstall paths work for
this candidate on a clean container filesystem, and the published rc.9 quick
installer works end to end against the published release.

Not proved, and not claimed:

- VM lifecycle, VM networking, storage, or migration behavior (no `/dev/kvm`;
  that is the real-KVM lane's job);
- bare-metal or cloud-VM behavior, kernel-version sensitivity, or hardware
  driver behavior;
- the field window: the §6.4 pre-window drills on `field-host-1` have not run,
  so Stage C remains blocked.

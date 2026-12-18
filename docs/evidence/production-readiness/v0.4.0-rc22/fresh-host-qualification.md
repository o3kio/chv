# Fresh-host install / upgrade / uninstall lane — v0.4.0-rc.22

**Status:** `NOT RUN — WITHHELD` — the exact-tag real-KVM full lane failed on
the published `v0.4.0-rc.22` tag
(`a353b5ea3bc88770bbd4108715fda1decf7b60b7`). This lane is dispatched only
after the exact-tag KVM lane passes, so no rc.22 fresh-host result is claimed
and none may be inferred from another candidate.

## Exact-tag dispatch

- **Workflow:** `.github/workflows/fresh-host-qualification.yml` on ref
  `v0.4.0-rc.22`.
- **Previous release:** `v0.3.0`.
- **Quick-install version:** `v0.4.0-rc.22`.
- **Legs:** tarball install, deb package install, upgrade from `v0.3.0`, and
  quick-install; `skip_upgrade=false`.
- **Environment:** clean Ubuntu noble amd64 root filesystem and systemd inside
  debootstrap + `systemd-nspawn` on the same isolated ephemeral KVM runner VM.
  The container shares the **host kernel and network namespace**, has **no
  `/dev/kvm`**, and is **not bare-metal or field evidence**. VM execution is
  covered by the real-KVM lane, not here.

## Results

**Not run.** Exact-tag real-KVM run
[50099726769](https://github.com/o3kio/chv/actions/runs/50099726769)
completed `failure` with m4.5, m4.6, and m4.7 failed (m4.3, m4.4, and m4.8
passed). There is no rc.22 fresh-host run id, per-leg result, or artifact
digest. A lane that does not run is never reported as passing.

A successor RC must first pass its own exact-tag KVM lane. Only then may the
fresh-host 4/4 lane run serially on the isolated runner against that successor
tag.

## What this will not claim

- It will not complete an rc.22 Stage C window or qualify stable `v0.4.0`.
- It will not be bare-metal or cloud-VM evidence and will not execute VMs.
- It will not qualify multi-host, placement, migration, backup/restore, or any
  other cluster-1.0 capability.
- It will not transfer rc.18/rc.19/rc.20/rc.21 evidence to rc.22 or to a
  successor.
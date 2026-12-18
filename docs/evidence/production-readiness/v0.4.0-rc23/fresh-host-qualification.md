# Exact-tag fresh-host lane — v0.4.0-rc.23

**Status:** `NOT RUN — WITHHELD` as of 2026-12-18. No exact-tag fresh-host
result is claimed for `v0.4.0-rc.23`.

- **Candidate:** `v0.4.0-rc.23`.
- **Immutable tag commit:** `e057da25953f80c39783d9d1cd93594e56cc7300`.
- **Lane:** exact-tag fresh-host 4/4 with `previous_release=v0.3.0` and the
  rc.23 quick-install version.
- **Result:** not run — withheld because the exact-tag real-KVM lane must pass
  first.

Once the [exact-tag real-KVM lane](real-kvm-full-lane.md) passes, this lane
runs serially on the same isolated runner VM. It is a debootstrap +
`systemd-nspawn` container leg without `/dev/kvm`, not bare-metal evidence.
No fresh-host evidence is transferred from rc.22 (withheld after its KVM
failure) or any earlier candidate; publication and artifact verification are
not qualification.

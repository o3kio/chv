# Fresh-host install / upgrade / uninstall lane — v0.4.0-rc.21

**Status:** `NOT RUN` — no rc.21 fresh-host result is claimed. The lane was not
dispatched because the exact-tag real-KVM lane failed 6/6 and rc.21 is blocked
by the missing #1096/#1095 backport.

## Candidate and release evidence

- **Candidate:** `v0.4.0-rc.21`.
- **Tag object:** `719f716d0445d0232f61bca3b190f3bbe6c85662`.
- **Tag commit:** `6e65a14b5a0b7dc133c93496ee2e665b346a4cd0`.
- **Published:** `2026-12-17T15:31:45Z`
  ([GitHub release](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.21)).
- **Release workflow:** [run 50080953322](https://github.com/o3kio/chv/actions/runs/50080953322),
  completed successfully.
- **Published tarball SHA-256:**
  `612b88ee63e36bff0577cb54d974531005f8f385e9690acb034d61b0e986513e`;
  signatures and attestations are verified separately in
  [release verification](release-verification.md). Verified provenance does not
  make this artifact viable.

The published release assets are verified separately from any lane build
outputs. No rc.21 fresh-host lane outputs exist.

## Dispatch and environment

**Not dispatched.** The serial precondition — a successful exact-tag real-KVM
lane on `v0.4.0-rc.21` — was not met: [run
50093303894](https://github.com/o3kio/chv/actions/runs/50093303894) failed all
six scenarios at agent enrollment. There is therefore no rc.21 fresh-host run
ID, start/completion timestamp, leg result, `LEG_FAILURES`, `LEG_RC`, warning
record, or lane artifact digest.

The environment that would have been used, but was **not exercised** by this
lane for rc.21, is a clean Ubuntu noble amd64 root filesystem and systemd
inside a debootstrap + `systemd-nspawn` container on the same dedicated
isolated KVM guest VM as the real-KVM lane (`chv-qual-runner`; Ubuntu
24.04.5 LTS, kernel `6.8.0-147-generic`, 12 vCPU, 23 GiB RAM, ephemeral
GitHub Actions runner). The container shares the **host kernel and network
namespace**, has **no `/dev/kvm`**, and is **not** a bare-metal or cloud-VM
host. It does not execute VMs; VM execution is covered by the
[exact-tag real-KVM lane](real-kvm-full-lane.md), not here. The outer host is
itself a KVM guest, not bare metal or a field host.

## Results

`NOT RUN` — no `install-tarball`, `install-packages`, `upgrade`, or
`quick-install` leg was executed for rc.21, and no leg result or assertion is
claimed.

## Candidate artifacts

None. The lane did not run and produced no candidate artifacts or digests. The
published release assets are verified separately in the release evidence
above, but that verification does not unblock the artifact.

## Notes

rc.21 lacks #1096 (Core nodecache acceptance of `node_credential_path`) and
#1095 (qualification credential-encryption-key provisioning). It retains the
#1054 startup blocker and failed exact-tag KVM 6/6 with zero `TenantReady`
gates. Fresh-host qualification must wait for a corrected published candidate
and a successful exact-tag real-KVM lane on that candidate.

## What this does not claim

- No rc.21 fresh-host install/upgrade/uninstall result, at any tier.
- It does not open or complete the rc.21 Stage C window or qualify `v0.4.0`.
  Stage C is **not open**, stable `v0.4.0` is **not tagged**, and any future
  Stage C clean-install/day-1/field record must start from a corrected
  published artifact.
- It is not bare-metal or cloud-VM evidence, and it does not execute VMs
  (no `/dev/kvm` in the container). The outer KVM guest does not change that
  boundary.
- It does not qualify multi-host, placement, migration, backup/restore, or
  any other cluster-1.0 capability.
- It does not replace the [exact-tag real-KVM lane](real-kvm-full-lane.md),
  and it does not transfer rc.20 or earlier evidence to rc.21.
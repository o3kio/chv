# Exact-tag real-KVM lane — v0.4.0-rc.23

**Status:** `NOT RUN` as of 2026-12-18. No exact-tag real-KVM result is
claimed for `v0.4.0-rc.23`.

- **Candidate:** `v0.4.0-rc.23`.
- **Immutable tag commit:** `e057da25953f80c39783d9d1cd93594e56cc7300`.
- **Lane:** `nightly-kvm-qualification.yml` real-KVM full lane (m4.3–m4.8,
  6/6) dispatched on ref `v0.4.0-rc.23`.
- **Result:** not run. Zero scenarios have a result for this candidate.

The lane must run on the immutable tag. Fresh-host is withheld until this lane
passes. No result is transferred from rc.22 (whose exact-tag real-KVM lane
failed overall, 3/6) or from any earlier candidate. Publication and artifact
verification are not qualification; the [release verification record](release-verification.md)
proves artifact identity and integrity only.

If this lane fails, the defect must be addressed through the release process
without moving the immutable rc.23 tag; a successor RC would be required.

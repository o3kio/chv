# Published release verification — v0.4.0-rc.23

**Status:** `PUBLISHED; ARTIFACT VERIFIED` — the GitHub pre-release and its
asset identity/integrity checks are complete. This record proves published
artifact identity and integrity only; it is not a KVM, fresh-host, or Stage C
qualification result.

## Release identity

- **Release:** [v0.4.0-rc.23](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.23).
- **Published:** `2026-12-18T00:12:11Z`.
- **Channel:** GitHub pre-release (`isDraft=false`, `isPrerelease=true`);
  `releases/latest` remains `v0.3.0`.
- **Tag object:** `b53cf04bbd8827653c128b4f9ded24a4dd4ca71b`.
- **Tag commit:** `e057da25953f80c39783d9d1cd93594e56cc7300`.
- **Release workflow:** [run 50184436905](https://github.com/o3kio/chv/actions/runs/50184436905),
  completed `success`.
- **Stable `v0.4.0`:** not tagged.

The signed annotated tag was checked locally and through the GitHub API: the
annotated tag object resolves to the tag commit above, and GitHub reports the
SSH signature `verified: true` (`verified_at` `2026-12-17T23:49:19Z`).
`v0.4.0-rc.20`, `v0.4.0-rc.21`, and `v0.4.0-rc.22` were not moved;
rc.20/rc.21 remain blocked and rc.22 remains non-qualifying after its
exact-tag real-KVM failure.

## Verification performed

The published assets were downloaded from the GitHub release into a clean
verification directory. All of the following checks passed:

1. `sha256sum -c --strict SHA256SUMS` for the four DEBs and four RPMs. The
   rc.23 `SHA256SUMS` does not list the tarball.
2. `sha256sum -c --strict` for the tarball's individual `.sha256` sidecar,
   which is the checksum manifest for the tarball.
3. GPG verification of `SHA256SUMS.sig` over `SHA256SUMS`, and of the tarball
   `.sha256.sig` over its `.sha256` sidecar. Both reported a good signature
   from key `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`.
4. GitHub build attestations via the REST API for the tarball, its checksum
   sidecar, all four DEBs, and all four RPMs: each digest returned HTTP 200
   with one attestation.
5. Extraction of the release binaries. `chv-controlplane --version`,
   `chv-agent --version`, `chv-nwd --version`, and `chv-stord --version`
   report `0.4.0 (commit e057da25, build 2026-12-17, channel stable)`; the
   `chvctl version` client line reports `chvctl 0.4.0 (commit e057da25, build
   2026-12-17, channel stable)`.

The release signing key fingerprint is
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`. GPG reported the
expected key-not-certified-by-a-trusted-signature warning on the verification
host; this record relies on the pinned fingerprint, not on a local
web-of-trust claim.

## Published digests

The tarball SHA-256 is:

```text
6ded8fc5adc69e2bea36edc8775102f7749f1262e34cd468988a90fe311a6266  chv-0.4.0-rc.23-linux-amd64.tar.gz
```

The tarball `.sha256` sidecar carries the same tarball digest. Its own
attested SHA-256 is
`6f3c43864ecc31afcb3e4b9d40033143b9b34f577faf80d9f57fb9e87d6d03af`.
The complete verified `SHA256SUMS` set is:

```text
0d78eb3301f784716a6d7c32df9f46882fbf4e89b36e95c57326289e9324fa77  chv-controlplane_0.4.0.rc.23_amd64.deb
9093764636ddd68a792cb92f7ca410ce4836e5f1b957553ba4c3325039c8dab3  chv-monitor-agent_0.4.0.rc.23_amd64.deb
2b0efa266826f27f44f20cd20e438fe6eaf93dc471aeed6e14fadfccef0a343e  chv-node_0.4.0.rc.23_amd64.deb
7de950efe1feacadab2077c1bed27323bf7047ac47a0de65ebd604f631691fe6  chvctl_0.4.0.rc.23_amd64.deb
a9ab485b7bad1717b9ea16239cce23c106b64ce40b99c7d88c81a4a5877209f8  chv-controlplane-0.4.0.rc.23-1.x86_64.rpm
38e3977a0d101c584a746de1c4ea16907d78f690a07ffc8ae0b45de4013c5a41  chv-monitor-agent-0.4.0.rc.23-1.x86_64.rpm
6c2477fd188da377cbaa0eaf1a692528626d40b436d85cbe9432b487f0cb1193  chv-node-0.4.0.rc.23-1.x86_64.rpm
1eea4fa5e8b1a7103aa065706548f7192d5379c343b60e78adf5c9db780c5593  chvctl-0.4.0.rc.23-1.x86_64.rpm
```

GitHub attestations verified against these same digests for the tarball,
checksum sidecar, DEBs, and RPMs.

## Evidence boundary

- This verification proves published artifact identity and integrity only.
- It does not prove install, upgrade, uninstall, lifecycle, storage, network,
  migration, fault, or performance behavior.
- The exact-tag [real-KVM full lane](real-kvm-full-lane.md) passed 6/6 (run
  50303508733) and the exact-tag [fresh-host lane](fresh-host-qualification.md)
  passed 4/4 (run 50313279730) on the rc.23 tag commit. Both are recorded
  separately; artifact verification does not replace those lanes. A separate
  clean install of the published tarball on the nested-KVM test host `dev`
  began at `2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and
  opened the rc.23 Stage C window; day 1 is recorded in the
  [day-1 record](clean-install-day1.md). The window is open, not complete, so
  rc.23 is still unqualified.
- The [rc.22 exact-tag real-KVM lane](../v0.4.0-rc22/real-kvm-full-lane.md)
  failed overall (3/6 scenarios passed) and is historical evidence for rc.22
  only. No evidence, qualification, or Stage C window transfers to rc.23.
- No bare-metal, field, multi-host, or Stage C qualification is claimed. The
  rc.23 Stage C window is **open** (day 1 recorded, not complete); it opened
  only from a clean install of the published rc.23 artifact after both
  exact-tag lanes passed.

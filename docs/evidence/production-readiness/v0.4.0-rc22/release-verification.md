# Published release verification — v0.4.0-rc.22

**Status:** `PUBLISHED; ARTIFACT VERIFIED` — the GitHub pre-release and its
asset identity/integrity checks are complete. This is not an install, KVM,
fresh-host, or Stage C qualification result.

## Release identity

- **Release:** [v0.4.0-rc.22](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.22).
- **Published:** `2026-12-17T16:57:58Z`.
- **Channel:** GitHub pre-release (`isDraft=false`, `isPrerelease=true`);
  `releases/latest` remains `v0.3.0`.
- **Tag object:** `97410911c7e303333a77c962cc67983ab4903435`.
- **Tag commit:** `a353b5ea3bc88770bbd4108715fda1decf7b60b7`.
- **Release workflow:** [run 50098931888](https://github.com/o3kio/chv/actions/runs/50098931888).
- **Stable `v0.4.0`:** not tagged.

The signed annotated tag was checked locally and through the GitHub API: the
annotated tag object resolves to the tag commit above, and GitHub reports the
SSH signature `verified: true` (`verified_at` `2026-12-17T16:18:29Z`).
`v0.4.0-rc.20` and `v0.4.0-rc.21` were not moved and remain blocked and
unqualified.

## Verification performed

The published assets were downloaded from the GitHub release into a clean
verification directory. All of the following checks passed:

1. `sha256sum -c --strict SHA256SUMS` for the four DEBs and four RPMs. The
   rc.22 `SHA256SUMS` does not list the tarball.
2. `sha256sum -c --strict` for the tarball's individual `.sha256` sidecar,
   which is the checksum manifest for the tarball.
3. GPG verification of `SHA256SUMS.sig` over `SHA256SUMS`, and of the tarball
   `.sha256.sig` over its `.sha256` sidecar. Both reported a good signature
   from key `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`.
4. `gh attestation verify --repo o3kio/chv` for the tarball, its checksum
   sidecar, all four DEBs, and all four RPMs.
5. Extraction of the release binaries. `chv-controlplane --version` and
   `chv-agent --version` report commit `a353b5ea`; the `chvctl version` client
   line reports `chvctl 0.4.0 (commit a353b5ea, build 2026-12-17, channel
   stable)` when pointed at an unavailable local server so no unrelated running
   control plane is consulted.

The release signing key fingerprint is
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`. GPG reported the
expected key-not-certified-by-a-trusted-signature warning on the verification
host; this record relies on the pinned fingerprint, not on a local
web-of-trust claim.

## Published digests

The tarball SHA-256 is:

```text
b3a8d68a5ecdfee11a227f5362c0b4021f89d4a4723f93f371c2bf4451ea1434  chv-0.4.0-rc.22-linux-amd64.tar.gz
```

The tarball `.sha256` sidecar carries the same tarball digest. Its own
attested SHA-256 is
`65406ac2a1b20567a433ed778122c405d8aaf84839b3fb30788d925b168e73f3`.
The complete verified `SHA256SUMS` set is:

```text
63768aef9c65066688e70e708cb9d6cd67ca4672fb77b80ccd0c2421b9c62762  chv-controlplane_0.4.0.rc.22_amd64.deb
0c20f67dd709d5a02965dfd0e89efc0aff195fa25348641ed5727d6ba2669a11  chv-monitor-agent_0.4.0.rc.22_amd64.deb
32277c543007bd96c1fc24b3d43150a3e5b584f3229e39d6b31951b866408ed7  chv-node_0.4.0.rc.22_amd64.deb
68f1dd5c0140198e67a56dc3a34a6bf4a5b977118bf067962ea09b6e3728db95  chvctl_0.4.0.rc.22_amd64.deb
26959483ecacf4f5464658d7e90fe2b69b368ffd7da506f605c9c59454ddd39f  chv-controlplane-0.4.0.rc.22-1.x86_64.rpm
8b9db17df6d1611c7f1ef41c7ee79387e5409d37f301551b8ac721f6dadc3fae  chv-monitor-agent-0.4.0.rc.22-1.x86_64.rpm
831befa897a648a9846da978823f40decca10c441e4f956c1e2a363ba1d2d726  chv-node-0.4.0.rc.22-1.x86_64.rpm
0d189883fd8120cdd3901384c759b7c805958c7fd10929b87f90143320b35ace  chvctl-0.4.0.rc.22-1.x86_64.rpm
```

GitHub attestations verified against these same digests for the tarball,
checksum sidecar, DEBs, and RPMs.

## Evidence boundary

- This verification proves published artifact identity and integrity only.
- It does not prove install, upgrade, uninstall, lifecycle, storage, network,
  migration, fault, or performance behavior.
- The [exact-tag real-KVM lane](real-kvm-full-lane.md) failed overall (3/6
  scenarios passed) and the [fresh-host lane](fresh-host-qualification.md)
  was withheld. Neither is
  replaced by artifact verification, and rc.22 is non-qualifying.
- No bare-metal, field, multi-host, or Stage C qualification is claimed. Stage
  C is **not open**. It may start only from a clean install of a published
  successor artifact after that successor's exact-tag lanes pass.
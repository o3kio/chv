# Published release verification — v0.4.0-rc.21

**Status:** `VERIFIED` for artifact identity, checksums, signatures, and GitHub
attestations only. This page is not an install, KVM, fresh-host, or Stage C
qualification result.

**Artifact viability:** `BLOCKED`. Verified provenance does not make rc.21
viable. The tag lacks #1096 (Core nodecache acceptance of
`node_credential_path`) and #1095 (qualification credential-encryption-key
provisioning), retains the #1054 startup blocker, and failed the exact-tag
real-KVM lane 6/6. Fresh-host qualification is **not run** because the artifact
is blocked. A corrected published candidate is required.

## Release identity

- **Release:** [v0.4.0-rc.21](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.21).
- **Published:** `2026-12-17T15:31:45Z`.
- **Channel:** GitHub pre-release; `releases/latest` remains `v0.3.0`.
- **Tag object:** `719f716d0445d0232f61bca3b190f3bbe6c85662`.
- **Tag commit:** `6e65a14b5a0b7dc133c93496ee2e665b346a4cd0`.
- **Release workflow:** [run 50080953322](https://github.com/o3kio/chv/actions/runs/50080953322),
  completed successfully.
- **Stable `v0.4.0`:** not tagged.

The signed annotated tag was also checked to resolve to the tag commit above.
`v0.4.0-rc.20` was not moved and remains blocked and unqualified. rc.21 does
not fix that blocker and is itself blocked; neither tag can supply
qualification evidence.

## Verification performed

The published assets were downloaded from the GitHub release into a clean
verification directory. The following checks passed:

1. `sha256sum -c --strict SHA256SUMS` for every listed tarball, DEB, and RPM.
2. `sha256sum -c --strict` for the tarball's individual `.sha256` sidecar.
3. GPG verification of `SHA256SUMS.sig` over `SHA256SUMS`, and of the tarball
   `.sha256.sig` over its `.sha256` sidecar.
4. `gh attestation verify --repo o3kio/chv` (GitHub CLI `2.108.0`) for the
   tarball, its checksum sidecar, all four DEBs, and all four RPMs.
5. Extraction of the release binaries and `chvctl version` reporting commit
   `6e65a14b`.

The release signing key fingerprint is
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`. GPG reported the expected
key-not-certified-by-a-trusted-signature warning on the verification host;
this record relies on the pinned fingerprint, not on a local web-of-trust
claim.

## Published digests

The tarball digest is
`612b88ee63e36bff0577cb54d974531005f8f385e9690acb034d61b0e986513e`.
The complete `SHA256SUMS` set is:

```text
612b88ee63e36bff0577cb54d974531005f8f385e9690acb034d61b0e986513e  chv-0.4.0-rc.21-linux-amd64.tar.gz
8a0939d26d383633832055eb8c7ed9c1985678074aad996a4f1e5fad1d00097b  chv-controlplane_0.4.0.rc.21_amd64.deb
6409ed426bdbfa325450f0af2cfa16c5b0e1abaab0e02955c51c6f50f5f32853  chv-monitor-agent_0.4.0.rc.21_amd64.deb
d5a906c8f5e3692369932b5e63f1eeb1ae14b7334762ff404100dc27769b2430  chv-node_0.4.0.rc.21_amd64.deb
a241c85bcf10cde3f6020c02ecec60aafb493e365fb4a3a0e7fd2c5bbeefe677  chvctl_0.4.0.rc.21_amd64.deb
f4424e3da597bdb8ec920cd0013278a5524a83bcddc04e08df6926a54564ea09  chv-controlplane-0.4.0.rc.21-1.x86_64.rpm
6b9a512fbbb6d57caf08f5654dab13729d944b55fa97b7762db7fc89b2b78356  chv-monitor-agent-0.4.0.rc.21-1.x86_64.rpm
9165cd175db2d46115083e10abded26f5db9c8022f52359b9dc7e60f1ca09e75  chv-node-0.4.0.rc.21-1.x86_64.rpm
9af40bf6a080ad31141af047959262d57e3e1834b31f245a91635cec07878684  chvctl-0.4.0.rc.21-1.x86_64.rpm
```

The release also carries `SHA256SUMS.sig`, the tarball `.sha256` and
`.sha256.sig`, and the SPDX/CycloneDX SBOMs.

## Evidence boundary

- This verification proves published artifact identity and integrity only.
- It does not prove install, upgrade, uninstall, lifecycle, storage, network,
  migration, fault, or performance behavior.
- The [exact-tag real-KVM lane](real-kvm-full-lane.md) failed 6/6 on the
  published tag (run 50093303894); every scenario failed at agent enrollment
  and zero `TenantReady` gates were reached. The
  [fresh-host lane](fresh-host-qualification.md) is **not run** because the
  artifact is blocked.
- No bare-metal, field, multi-host, or Stage C qualification is claimed. Stage
  C is **not open** and must start only from a corrected published artifact.
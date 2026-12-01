# Verify Release Artifacts

This document explains how to verify the authenticity and integrity of CHV release artifacts.

## What you should download

For every release, the following artifacts are attached to the GitHub Release:

| Artifact | Purpose |
|----------|---------|
| `chv-<VERSION>-linux-amd64.tar.gz` | Release tarball with binaries, UI, and install script |
| `chv-controlplane_*.deb` / `*.rpm` | Control-plane package |
| `chv-node_*.deb` / `*.rpm` | Node services package |
| `chvctl_*.deb` / `*.rpm` | CLI package |
| `SHA256SUMS` | SHA-256 checksums for all packages |
| `SHA256SUMS.sig` | GPG detached signature for `SHA256SUMS` (published from `v0.4.0-rc.10`) |
| `SHA256SUMS.cosign.sig` *(if cosign is configured)* | Cosign signature for SHA256SUMS |
| `chv-<VERSION>-linux-amd64.tar.gz.sha256` + `.sha256.sig` | Tarball checksum sidecar and its GPG signature (published from `v0.4.0-rc.10`) |
| `sbom.spdx.json` | Software Bill of Materials (SPDX format) |
| `sbom.cyclonedx.json` | Software Bill of Materials (CycloneDX format) |

> **Note:** GPG signing is configured from `v0.4.0-rc.10` onward. Earlier
> releases, and any release whose `sign` job reports `SIGNING NOT CONFIGURED`,
> are unsigned. Cosign is not configured. If the `.sig` assets are absent you
> can still verify integrity with SHA-256 checksums, but not authenticity.

## 1. Download artifacts

From the [GitHub Releases](https://github.com/o3kio/chv/releases) page, download the artifacts you need. For example:

```bash
VERSION="<version>"
# GitHub rewrites RC asset filenames: X.Y.Z-rc.N -> X.Y.Z.rc.N.
ASSET_VERSION="${VERSION/-rc./.rc.}"
RELEASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"

# Download packages and checksums
curl -sLO "${RELEASE_URL}/chv-controlplane_${ASSET_VERSION}_amd64.deb"
curl -sLO "${RELEASE_URL}/chv-node_${ASSET_VERSION}_amd64.deb"
curl -sLO "${RELEASE_URL}/chvctl_${ASSET_VERSION}_amd64.deb"
curl -sLO "${RELEASE_URL}/SHA256SUMS"

# Download the tarball and its signed checksum sidecar
curl -sLO "${RELEASE_URL}/chv-${VERSION}-linux-amd64.tar.gz"
curl -sLO "${RELEASE_URL}/chv-${VERSION}-linux-amd64.tar.gz.sha256"
curl -sLO "${RELEASE_URL}/chv-${VERSION}-linux-amd64.tar.gz.sha256.sig" || true

# Download signature if available
curl -sLO "${RELEASE_URL}/SHA256SUMS.sig" || true
curl -sLO "${RELEASE_URL}/SHA256SUMS.cosign.sig" || true
```

## 2. Verify SHA-256 checksums

Check that the downloaded files match the checksums:

```bash
sha256sum -c SHA256SUMS
```

Expected output:
```text
chv-controlplane_<version>_amd64.deb: OK
chv-node_<version>_amd64.deb: OK
chvctl_<version>_amd64.deb: OK
```

If any file fails the check, **do not install it**. Re-download from the official release page.

## 3. Verify GPG signatures

Releases from `v0.4.0-rc.10` onward publish `SHA256SUMS.sig` and
`chv-<version>-linux-amd64.tar.gz.sha256.sig`, both signed with the CHV
release key:

| Field | Value |
|-------|-------|
| User ID | `CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>` |
| Fingerprint | `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107` |
| Key ID | `D5AEB88E373E9107` |
| Algorithm | Ed25519 (signing only), created 2026-12-01, no expiry |
| Public key | [`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc) in this repository |

Verify the fingerprint against an independent channel before trusting the
key. Importing the key only from the same release proves the files were
signed together, not who signed them.

```bash
curl -fsSLO https://raw.githubusercontent.com/o3kio/chv/main/docs/release/CHV-RELEASE-KEY.asc
gpg --import CHV-RELEASE-KEY.asc

gpg --verify SHA256SUMS.sig SHA256SUMS
gpg --verify "chv-${VERSION}-linux-amd64.tar.gz.sha256.sig" \
             "chv-${VERSION}-linux-amd64.tar.gz.sha256"
sha256sum -c "chv-${VERSION}-linux-amd64.tar.gz.sha256"
```

Expected output (the `[unknown]` trust line and the two "not certified" warnings
are normal for a freshly imported key; the fingerprint is the identity check):

```text
gpg: Signature made Tue Dec  1 09:15:00 2026 UTC
gpg:                using EDDSA key 0F0F4FC430EE3A2D5D3233A8D5AEB88E373E9107
gpg: Good signature from "CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>" [unknown]
gpg: WARNING: This key is not certified with a trusted signature!
gpg:          There is no indication that the signature belongs to the owner.
Primary key fingerprint: 0F0F 4FC4 30EE 3A2D 5D32  33A8 D5AE B88E 373E 9107
chv-0.4.0-rc.10-linux-amd64.tar.gz: OK
```

`v0.4.0-rc.9` and earlier were published unsigned; the absence of a `.sig`
asset on those tags is expected and does not indicate a corrupted download.
See [`docs/governance/KEY_ROTATION.md`](../governance/KEY_ROTATION.md) for
custody and rotation.

## 4. Verify Cosign signatures (if available)

If `SHA256SUMS.cosign.sig` is present and the project uses Sigstore:

```bash
# Install cosign if needed
# https://docs.sigstore.dev/cosign/system_config/installation/

# Verify the signature (key-based)
cosign verify-blob \
  --key chv-cosign.pub \
  --signature SHA256SUMS.cosign.sig \
  SHA256SUMS
```

> **Note:** The pipeline signs with a cosign key stored in the `CHV_RELEASE_COSIGN_KEY` secret (`scripts/release/sign-checksums.sh`). Verification is therefore key-based and needs the published CHV cosign public key.

> **TODO:** Cosign signing is not yet configured. Once a cosign key is set up, this section will be updated with the key distribution point.

## 5. Verify GitHub artifact attestations

CHV stable and RC releases include build provenance attestations generated by GitHub Actions. You can verify that the artifacts were built by the official CI pipeline.

### Prerequisites

- [GitHub CLI](https://cli.github.com/) (`gh`) version 2.49+
- Logged in to GitHub: `gh auth login`

### Verify an artifact

```bash
# Verify the tarball
gh attestation verify chv-<version>-linux-amd64.tar.gz \
  --repo o3kio/chv

# Verify a package
gh attestation verify chv-controlplane_<version>_amd64.deb \
  --repo o3kio/chv
```

Expected output:
```text
✓ Verification succeeded!

sha256:ABC123... was attested by:
REPO             PREDICATE_TYPE                  WORKFLOW
o3kio/chv  https://slsa.dev/provenance/v1  .github/workflows/release.yml@refs/tags/v<version>
```

This proves the artifact was built from the tagged source by the official release workflow.

## 6. Inspect the SBOM

The Software Bill of Materials (SBOM) lists all dependencies and components included in the release. CHV provides SBOMs in both SPDX and CycloneDX formats.

### View SPDX SBOM

```bash
# Pretty-print the SPDX JSON
jq '.' sbom.spdx.json | less

# Count packages
jq '.packages | length' sbom.spdx.json

# List Rust crates
jq '.packages[] | select(.downloadLocation | contains("crates.io")) | .name' sbom.spdx.json
```

### View CycloneDX SBOM

```bash
# Pretty-print the CycloneDX JSON
jq '.' sbom.cyclonedx.json | less

# List components
jq '.components[].name' sbom.cyclonedx.json
```

### Compare SBOMs

You can compare the SBOM against a known-good baseline or vulnerability database:

```bash
# Using Grype (from Anchore) to scan for vulnerabilities
grype sbom.spdx.json

# Using Trivy to scan the SBOM
trivy sbom --input sbom.spdx.json
```

## 7. What to do if verification fails

| Issue | Action |
|-------|--------|
| SHA256 mismatch | Re-download the artifact. If it still fails, report a security issue. |
| GPG signature invalid | Do not install. The release may be compromised. Report immediately. |
| `gh attestation verify` fails | Ensure you have the latest `gh` CLI. If it still fails, the artifact may not be from the official build. |
| Missing `SHA256SUMS.sig` | Releases before `v0.4.0-rc.10` were unsigned; from rc.10 onward a missing signature means the release did not satisfy its signing gate. Do not treat it as authentic: verify the checksums and the build attestation, then report it. |

## Trust model

CHV uses a layered trust model:

1. **SHA-256 checksums** — always available. Verifies file integrity (not authenticity).
2. **GitHub artifact attestations** — available for stable and RC releases. Verifies the artifact was built by the official CI pipeline from the tagged source.
3. **GPG signatures** — published from `v0.4.0-rc.10` onward (configured 2026-12-01). Verifies the release was signed with the CHV release key.
4. **Cosign signatures** — available once configured. Provides Sigstore-based transparency.

For production use, verify at minimum:
- SHA-256 checksums
- GitHub artifact attestations

CHV publishes GPG signatures for `SHA256SUMS` and the tarball checksum
sidecar. Cosign signatures are supported by the pipeline but are not
configured yet.

## Current gaps

| Capability | Status | Plan |
|------------|--------|------|
| GPG signing key | **Configured 2026-12-01** — fingerprint `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`; first signed release is `v0.4.0-rc.10` | Rotate per [KEY_ROTATION.md](../governance/KEY_ROTATION.md) |
| Cosign signing | Not configured | Set up Sigstore/cosign for keyless or key-based signing |
| Signed package repository metadata | Not configured | Sign apt Release and yum repomd.xml files |
| Public key distribution | **Published** in this repository as [`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc) and in the rc.10 release notes | Also publish the fingerprint on the project website; the repository file is authoritative |

## References

- [Release Process](release-process.md)
- [Versioning Policy](versioning-policy.md)
- [GitHub Attestations Documentation](https://docs.github.com/en/actions/security-guides/using-artifact-attestations-to-establish-provenance-for-builds)
- [Sigstore Cosign](https://docs.sigstore.dev/cosign/overview/)

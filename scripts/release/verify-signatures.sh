#!/bin/bash
# Verify that the signature assets a release promises are actually present.
#
# Pipeline role: release.yml runs this in the `release` job after downloading
# the `release-signatures` artifact and before creating the GitHub Release.
# The `sign` job already fails closed for stable releases
# (CHV_REQUIRE_SIGNING is forced to 1 there); this check is the independent
# second gate so a missing/renamed artifact cannot publish an unsigned
# "stable" release even if the sign job's wiring drifts.
#
# Contract (per docs/release/PIPELINE.md#signing-and-trust-artifacts):
#   dist/chv-<version>-linux-amd64.tar.gz.sha256.sig         (GPG)
#   dist/chv-<version>-linux-amd64.tar.gz.sha256.cosign.sig  (Cosign)
#   dist/packages/SHA256SUMS.sig                             (GPG)
#   dist/packages/SHA256SUMS.cosign.sig                      (Cosign)
# GPG or Cosign satisfies the requirement; both is fine.
#
# Usage:
#   ./scripts/release/verify-signatures.sh --channel <stable|rc> <dist-dir>
#
# Environment:
#   CHV_REQUIRE_SIGNING  "1" = incomplete signature set is fatal. The stable
#                        channel is always fatal regardless of this value.
#
# Exit codes: 0 = signature contract met (or unsigned RC allowed),
#             1 = required signature set incomplete, 2 = usage error.

set -euo pipefail

CHANNEL=""
DIST=""
REQUIRE="${CHV_REQUIRE_SIGNING:-0}"

usage() {
    echo "Usage: $0 --channel <stable|rc> <dist-dir>" >&2
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --channel)
            if [[ $# -lt 2 ]]; then
                usage
                exit 2
            fi
            CHANNEL="$2"
            shift 2
            ;;
        --require)
            REQUIRE=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            echo "Error: unknown option: $1" >&2
            usage
            exit 2
            ;;
        *)
            if [[ -n "$DIST" ]]; then
                echo "Error: only one dist directory may be given" >&2
                usage
                exit 2
            fi
            DIST="$1"
            shift
            ;;
    esac
done

if [[ -z "$CHANNEL" || -z "$DIST" ]]; then
    usage
    exit 2
fi
case "$CHANNEL" in
    stable|rc) ;;
    *)
        echo "Error: --channel must be 'stable' or 'rc', got '$CHANNEL'" >&2
        exit 2
        ;;
esac
if [[ ! -d "$DIST" ]]; then
    echo "Error: dist directory not found: $DIST" >&2
    exit 2
fi

# Stable releases must never publish unsigned. This is enforced here as well
# as in the `sign` job so that a mis-set repository variable cannot downgrade
# a stable release to "graceful degradation".
if [[ "$CHANNEL" == "stable" ]]; then
    REQUIRE=1
fi

shopt -s nullglob
sidecar_sigs=("$DIST"/*.sha256.sig "$DIST"/*.sha256.cosign.sig)
package_sigs=("$DIST"/packages/SHA256SUMS.sig "$DIST"/packages/SHA256SUMS.cosign.sig)
shopt -u nullglob

# A zero-byte signature is not a signature.
present_sidecar=()
for f in "${sidecar_sigs[@]}"; do
    [[ -s "$f" ]] && present_sidecar+=("$f")
done
present_packages=()
for f in "${package_sigs[@]}"; do
    [[ -s "$f" ]] && present_packages+=("$f")
done

missing=()
if [[ ${#present_sidecar[@]} -eq 0 ]]; then
    missing+=("tarball checksum sidecar signature (*.sha256[.cosign].sig)")
fi
if [[ ${#present_packages[@]} -eq 0 ]]; then
    missing+=("package checksum signature (packages/SHA256SUMS[.cosign].sig)")
fi

if [[ ${#missing[@]} -gt 0 ]]; then
    echo "Signature set incomplete for channel '${CHANNEL}':" >&2
    printf '  missing: %s\n' "${missing[@]}" >&2
    if [[ "$REQUIRE" == "1" ]]; then
        echo "Error: refusing to publish without the required signatures." >&2
        echo "Configure CHV_RELEASE_GPG_KEY or CHV_RELEASE_COSIGN_KEY (see docs/release/PIPELINE.md#signing-and-trust-artifacts)." >&2
        exit 1
    fi
    echo "Continuing unsigned: the 'rc' channel allows graceful degradation while CHV_REQUIRE_SIGNING is not 1." >&2
    exit 0
fi

echo "Signature set present for channel '${CHANNEL}':"
printf '  %s\n' "${present_sidecar[@]}" "${present_packages[@]}"

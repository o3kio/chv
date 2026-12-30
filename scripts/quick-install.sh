#!/bin/bash
# CHV Quick Install — the one-command lab installer (issue #482)
#
# Usage (designed to be curl-pipe-bash'd from raw.githubusercontent.com):
#   # pin the current candidate until 0.4.0 is stable:
#   curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s -- --version 0.4.0-rc.12
#   curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s   # latest stable (post-0.4.0)
#   sudo ./scripts/quick-install.sh --uninstall          # remove software, keep data
#   sudo ./scripts/quick-install.sh --uninstall --purge  # remove everything
#   ./scripts/quick-install.sh --dry-run                 # resolve+verify assets only
#
# What this is:
#   A single command that turns a fresh Linux host into a working CHV lab:
#   control plane with the WebUI served by the binary itself (#447 D3 shape
#   — [webui] enabled, NO nginx), plus the local agent enrolled against it
#   (chv-agent + chv-stord + chv-nwd), systemd units, and config under
#   /etc/chv.
#
# Minimum supported release: v0.4.0. Earlier releases predate this serving
# shape (their control plane does not serve the WebUI and has no dedicated
# metrics listener), so the script refuses them instead of installing a
# host that comes up without a UI. During the v0.4.0-rc.N window the
# default 'latest stable' is v0.3.0, so pin the pre-release explicitly.
#
# What this is NOT:
#   The qualified deployment path. scripts/install.sh stays the production
#   installer (nginx edge, m4.x qualification legs). This script shares its
#   conventions (user/group names, /etc/chv layout, systemd unit shapes,
#   chown discipline) but rides the #447 package-serving shape instead.
#
#   Deployment status: [CONTAINER-VERIFIED] — the rc.12 fresh-host lane ran
#   this installer on a clean Ubuntu noble container (quick-install leg
#   passed); see docs/DEPLOYMENT.md "Quick Install (single command)" and
#   docs/evidence/production-readiness/v0.4.0/field-qualification/artifacts/13-rc12-fresh-host-lane/summary.md.
#
# Artifact source: tagged GitHub releases of o3kio/chv only (the publish
# pipeline .github/workflows/release.yml maintains). No nightly default.
# Asset naming matches what that pipeline actually publishes:
#   - tarball: chv-<version>-linux-<arch>.tar.gz (+ .sha256 sidecar)
#   - deb:     chv-controlplane_<version>_amd64.deb, chv-node_..., chvctl_...
#   - rpm:     chv-controlplane-<version>-1.x86_64.rpm, chv-node_..., chvctl_...
#   - SHA256SUMS covering the .deb/.rpm set
# RC releases map <X.Y.Z>-rc.N to package version <X.Y.Z>~rc.N (scripts/version.sh).
#
# Platform support: Linux amd64 + arm64. NOTE: the release pipeline
# currently publishes linux-amd64 assets only; on an arm64 host this script
# resolves the arm64 asset names and fails closed with an explanation if the
# release does not carry them (it does not today). The script is arm64-ready
# the day the pipeline publishes arm64 assets.
#
# Environment variables (house names shared with scripts/install.sh where the
# semantics are identical):
#   INSTALL_CHV_VERSION       - version to install, no leading 'v' (default: latest stable)
#   GITHUB_REPO               - override the source repository (default: o3kio/chv)
#   INSTALL_CHV_SKIP_DEPS     - "1" to skip dependency installation
#   INSTALL_CHV_SKIP_CLOUD_HV - "1" to skip the Cloud Hypervisor download
#   INSTALL_CHV_ALLOW_VMM_MISMATCH - "1" to keep a host cloud-hypervisor /
#                                ch-remote whose major.minor differs from the
#                                qualified pin (v53.0) instead of replacing it
#                                with the pinned, digest-verified static
#                                binaries. OFF-PIN and UNQUALIFIED.
#   INSTALL_CHV_PLAINTEXT_HTTP - "1" to explicitly opt out of the default TLS
#                                Web UI/API listener and serve plaintext HTTP
#                                on :8080 instead. Logged loudly; disables TLS,
#                                HSTS, and Secure cookies. Default: 0 (HTTPS on
#                                :443 with the binary serving TLS directly and
#                                [http_tls] configured in controlplane.toml).
#   INSTALL_CHV_TLS_CERT       - Path to an operator-supplied PEM certificate
#                                chain for the Web UI/API listener (readable
#                                regular file, must cover the host names/IP the
#                                operator uses to reach the host). Requires
#                                INSTALL_CHV_TLS_KEY. When unset, quick-install
#                                generates a host-facing certificate signed by
#                                the CHV CA (SAN localhost, 127.0.0.1, hostname,
#                                local IP) at /etc/chv/certs/edge.crt.
#   INSTALL_CHV_TLS_KEY        - Path to the matching PEM private key (readable
#                                regular file, must not be world-readable).
#                                Copied to /etc/chv/certs/edge.key with mode
#                                0640 root:chv; key material is never logged.
#
# Disclosed judgments (full list in docs/DEPLOYMENT.md and the PR body):
#   - Packages (.deb/.rpm) are preferred when the distro family matches; the
#     release tarball is the fallback for any other Linux. Both legs produce
#     the same on-disk layout and the same generated config.
#   - http_bind is 0.0.0.0:443 (not install.sh's 127.0.0.1): with no nginx
#     edge, the binary's own listener is the only front door. TLS is enabled by
#     default via [http_tls] in controlplane.toml (D7): the binary serves
#     HTTPS/WSS with a CHV-CA-signed (or operator-supplied) certificate and
#     CHV_COOKIE_SECURE=1 in /etc/chv/webui.env. The WebUI static assets are
#     unauthenticated by design (login page); every API route keeps its auth.
#     INSTALL_CHV_PLAINTEXT_HTTP=1 explicitly opts out to the legacy plaintext
#     :8080 listener (logged loudly, unqualified/insecure).
#   - The BFF serves the same-origin /ws/vms/... console WebSocket route on the
#     binary's existing HTTP(S) listener, but the managed relay stays gated off
#     until hardened console-ticket signing keys are manually provisioned and
#     the owning agent advertises console.rpc-v1. This installer does not
#     generate or configure those signing keys: operators must set
#     [secrets] console_ticket_signing_key_path on the control plane (CP-only
#     Ed25519 PKCS#8 private key) and console_ticket_verify_key_path on each
#     agent (public key only), per docs/OPERATIONS.md. It installs no nginx
#     edge; legacy direct mode requires explicit default-off
#     console_legacy_direct_enabled = true opt-in and is discouraged. The node
#     console_bind remains 127.0.0.1:8444 and must never be exposed. See
#     docs/DEPLOYMENT.md.
#   - Idempotency: a re-run upgrades artifacts in place. Existing config
#     under /etc/chv, certs, the database, and the bootstrap/admin secrets
#     are never overwritten. A pre-existing install.sh (qualified) layout is
#     refused unless --force.
#   - Uninstall: --uninstall removes software and preserves /etc/chv +
#     /var/lib/chv; --uninstall --purge also removes data and config.

set -euo pipefail

# -----------------------------------------------------------------------------
# Configuration (paths are env-overridable so the sandbox tests can redirect
# them; on a real host the defaults match install.sh and the package layout)
# -----------------------------------------------------------------------------
INSTALL_CHV_VERSION="${INSTALL_CHV_VERSION:-latest}"
GITHUB_REPO="${GITHUB_REPO:-o3kio/chv}"
INSTALL_CHV_SKIP_DEPS="${INSTALL_CHV_SKIP_DEPS:-0}"
INSTALL_CHV_SKIP_CLOUD_HV="${INSTALL_CHV_SKIP_CLOUD_HV:-0}"
INSTALL_CHV_PLAINTEXT_HTTP="${INSTALL_CHV_PLAINTEXT_HTTP:-0}"
INSTALL_CHV_TLS_CERT="${INSTALL_CHV_TLS_CERT:-}"
INSTALL_CHV_TLS_KEY="${INSTALL_CHV_TLS_KEY:-}"

CHV_USER="chv"
CHV_CONFIG_DIR="${CHV_CONFIG_DIR:-/etc/chv}"
CHV_DATA_DIR="${CHV_DATA_DIR:-/var/lib/chv}"
CHV_LOG_DIR="${CHV_LOG_DIR:-/var/log/chv}"
CHV_RUN_DIR="${CHV_RUN_DIR:-/run/chv}"
# Package layout (what the .deb/.rpm ships and what the packaged systemd
# units expect: ReadOnlyPaths=... /usr/share/chv). install.sh uses
# /opt/chv/ui + /usr/local/share/chv/migrations for its own tree; the quick
# path uses the package layout in BOTH legs so one config shape serves both.
CHV_UI_DIR="${CHV_UI_DIR:-/usr/share/chv/ui}"
CHV_MIGRATIONS_DIR="${CHV_MIGRATIONS_DIR:-/usr/share/chv/migrations}"
# Package layout: the chv-controlplane .deb/.rpm ships the monitoring store
# migrations at this path (packaging/nfpm/chv-controlplane.yaml). The tarball
# leg copies its monitoring-migrations/ tree to the same location (#668).
CHV_MONITORING_MIGRATIONS_DIR="${CHV_MONITORING_MIGRATIONS_DIR:-/usr/share/chv/monitoring-migrations}"
CHV_DB_PATH="${CHV_DB_PATH:-${CHV_DATA_DIR}/controlplane.db}"
CHV_HOST_ETC="${CHV_HOST_ETC:-/etc}"

# CLI flags (parsed in main)
ARG_VERSION=""
ARG_UNINSTALL="0"
ARG_PURGE="0"
ARG_FORCE="0"
ARG_DRYRUN="0"
ARG_TARBALL="0"

# Populated during the run
CHV_ARCH=""
DEB_ARCH=""          # dpkg architecture (amd64/arm64)
RPM_ARCH=""          # rpm architecture (x86_64/aarch64)
PKG_KIND=""          # deb | rpm | tarball
VERSION=""           # resolved version, no leading 'v' (e.g. 0.4.0, 0.4.0-rc.1)
PKG_VERSION=""       # package version (RC maps -rc.N -> ~rc.N)
ASSET_VERSION=""     # GitHub-safe filename version ('~' -> '.'; matches release assets)
WORK_DIR=""
FRESH_INSTALL="1"
JWT_SECRET=""
BOOTSTRAP_TOKEN=""
CHV_NODE_ID=""

# -----------------------------------------------------------------------------
# Helpers
# -----------------------------------------------------------------------------
info() { echo "[INFO] $*"; }
warn() { echo "[WARN] $*" >&2; }
fatal() { echo "[ERROR] $*" >&2; exit 1; }
cmd_exists() { command -v "$1" &>/dev/null; }

# chv_unit_active_state UNIT — print `busy` or `idle`, and return non-zero when
# the query itself failed. Never report a unit as idle without a successful
# read: this gates replacement of the running binaries (#1036/#1042).
chv_unit_active_state() {
    local unit="$1" state
    if ! state="$(systemctl show -p ActiveState --value "$unit" 2>/dev/null)"; then
        return 1
    fi
    case "$state" in
        active | activating | deactivating | reloading | refreshing | maintenance)
            printf 'busy\n'
            ;;
        inactive | failed)
            printf 'idle\n'
            ;;
        *)
            return 1
            ;;
    esac
}

cleanup() {
    if [ -n "${WORK_DIR:-}" ] && [ -d "$WORK_DIR" ]; then
        rm -rf "$WORK_DIR"
    fi
}

usage() {
    cat <<'USAGE'
CHV Quick Install — one-command lab installer (issue #482)

Usage:
  # pin the current candidate until 0.4.0 is stable:
  curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s -- --version 0.4.0-rc.12
  curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh | sudo bash -s  # latest stable (post-0.4.0)
  sudo ./scripts/quick-install.sh --uninstall           # remove software, keep data
  sudo ./scripts/quick-install.sh --uninstall --purge   # remove everything
  ./scripts/quick-install.sh --dry-run                  # resolve + verify assets only

Flags:
  --version <v>   install a specific tagged release (no leading 'v'; RCs OK)
  --tarball       force the tarball artifact leg (skip .deb/.rpm detection)
  --dry-run       resolve the release, download and verify checksums, change nothing
  --uninstall     stop and remove CHV software (preserves /etc/chv and /var/lib/chv)
  --purge         with --uninstall: also remove data and configuration
  --force         proceed even when a qualified install.sh deployment is detected
  -h, --help      show this help

Environment:
  INSTALL_CHV_VERSION        version to install (default: latest stable)
  GITHUB_REPO                source repository (default: o3kio/chv)
  INSTALL_CHV_SKIP_DEPS      "1" to skip dependency installation
  INSTALL_CHV_SKIP_CLOUD_HV  "1" to skip the Cloud Hypervisor download
  INSTALL_CHV_ALLOW_VMM_MISMATCH
                             "1" to keep an off-pin host cloud-hypervisor /
                             ch-remote (OFF-PIN and UNQUALIFIED)
  INSTALL_CHV_PLAINTEXT_HTTP "1" to explicitly opt out of default HTTPS (:443)
                             and serve plaintext HTTP on :8080 (insecure)
  INSTALL_CHV_TLS_CERT       operator-supplied PEM certificate for the Web UI
                             API listener (requires INSTALL_CHV_TLS_KEY)
  INSTALL_CHV_TLS_KEY        matching PEM private key (not world-readable)

Deployment status: [CONTAINER-VERIFIED] — the rc.12 fresh-host lane ran this
installer on a clean Ubuntu noble container (quick-install leg passed). The
qualified production path remains scripts/install.sh. See
docs/DEPLOYMENT.md "Quick Install (single command)" and
docs/evidence/production-readiness/v0.4.0/field-qualification/artifacts/13-rc12-fresh-host-lane/summary.md.
USAGE
}

# -----------------------------------------------------------------------------
# Platform detection
# -----------------------------------------------------------------------------
detect_arch() {
    local arch
    arch=$(uname -m)
    case "$arch" in
        x86_64)
            CHV_ARCH="amd64"
            DEB_ARCH="amd64"
            RPM_ARCH="x86_64"
            ;;
        aarch64|arm64)
            CHV_ARCH="arm64"
            DEB_ARCH="arm64"
            RPM_ARCH="aarch64"
            ;;
        *)
            fatal "Unsupported architecture: ${arch}. Only x86_64 (amd64) and aarch64 (arm64) are supported."
            ;;
    esac
    info "Detected architecture: ${arch} (asset suffix: ${CHV_ARCH})"
}

# Decide the artifact leg: .deb on Debian-family, .rpm on RH-family, tarball
# otherwise. Judgment, disclosed: packages are preferred where the distro
# matches because the package manager owns upgrades and dependency
# resolution (libssl3/openssl-libs) and the postinst creates the users and
# directories with the same conventions this script would; the tarball is
# the universal fallback. The tradeoff vs always-tarball is two artifact
# legs — bounded here by having both legs converge on the identical
# post-install flow (same layout, same generated config, same units).
detect_distro() {
    local id="" id_like=""
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
        id="${ID:-}"
        id_like="${ID_LIKE:-}"
    fi

    if [ "$ARG_TARBALL" = "1" ]; then
        PKG_KIND="tarball"
        info "Forcing tarball artifact leg (--tarball)."
        return
    fi

    case " ${id} ${id_like} " in
        *" debian "*|*" ubuntu "*)
            if cmd_exists apt-get && cmd_exists dpkg; then
                PKG_KIND="deb"
                return
            fi
            ;;
        *" rhel "*|*" fedora "*|*" centos "*|*" rocky "*|*" almalinux "*|*" amzn "*)
            if cmd_exists dnf || cmd_exists yum; then
                if cmd_exists rpm; then
                    PKG_KIND="rpm"
                    return
                fi
            fi
            ;;
    esac

    PKG_KIND="tarball"
    warn "Distro '${id:-unknown}' has no matching package format (or the package"
    warn "manager is missing) — falling back to the release tarball."
}

# -----------------------------------------------------------------------------
# Release resolution (GitHub API; no jq dependency — grep/sed parsing like
# scripts/install.sh)
# -----------------------------------------------------------------------------
github_api_get() {
    # $1: API path (e.g. releases/latest). Prints body; non-200 is fatal.
    local path="$1" body code
    body=$(mktemp)
    # -L: follow the redirect left behind by a repository/org rename (e.g.
    # kubedoio/chv -> o3kio/chv returns 301 with an HTML/JSON body, which
    # would otherwise be parsed as a failed API response).
    code=$(curl -sSL -o "$body" -w '%{http_code}' \
        -H 'Accept: application/vnd.github+json' \
        "https://api.github.com/repos/${GITHUB_REPO}/${path}" 2>/dev/null) || code="000"
    if [ "$code" != "200" ]; then
        rm -f "$body"
        if [ "$code" = "404" ]; then
            fatal "GitHub API returned 404 for ${path}.
No release matches in ${GITHUB_REPO}. The quick installer installs tagged,
versioned releases only — the 'nightly' pre-release channel is deliberately
not supported. Check available releases at:
  https://github.com/${GITHUB_REPO}/releases"
        fi
        fatal "GitHub API request failed (HTTP ${code}) for ${path}."
    fi
    cat "$body"
    rm -f "$body"
}

# GitHub release assets replace characters outside [A-Za-z0-9._-] with '.'.
# build-packages.sh emits that safe filename while the package's internal
# Version keeps '~' for correct dpkg/rpm ordering, so this is the name to
# look for on the release, not PKG_VERSION.
package_asset_version() {
    printf '%s' "$1" | tr -c 'A-Za-z0-9._-' '.'
}

resolve_release() {
    local pin="${ARG_VERSION:-${INSTALL_CHV_VERSION}}"
    pin="${pin#v}"
    if [ "$pin" = "nightly" ]; then
        fatal "Refusing to install the 'nightly' pre-release channel.
The quick installer installs tagged, versioned releases only (no nightly
default, no nightly pin). Use a pinned stable/RC version, e.g. --version 0.4.0-rc.1."
    fi

    local api_path release_json
    if [ "$pin" = "latest" ]; then
        api_path="releases/latest"
    else
        api_path="releases/tags/v${pin}"
    fi

    info "Resolving release (${api_path}) from ${GITHUB_REPO}..."
    release_json=$(github_api_get "$api_path")

    # Tag name without the leading 'v' (e.g. v0.3.0 -> 0.3.0).
    VERSION=$(printf '%s' "$release_json" | grep '"tag_name":' | head -n1 \
        | sed -E 's/.*"tag_name": *"v?([^"]+)".*/\1/')
    if [ -z "$VERSION" ]; then
        fatal "Could not parse tag_name from the GitHub API response."
    fi

    # Package version: RC releases map <X.Y.Z>-rc.N to <X.Y.Z>~rc.N
    # (scripts/version.sh: '~' sorts below the stable release on both
    # Debian and RPM). Everything else is used verbatim.
    if [[ "$VERSION" =~ ^([0-9]+\.[0-9]+\.[0-9]+)-rc\.[0-9]+$ ]]; then
        PKG_VERSION="${BASH_REMATCH[1]}~rc.${VERSION##*-rc.}"
    else
        PKG_VERSION="$VERSION"
    fi

    # Published release assets carry the GitHub-safe filename version:
    # GitHub replaces characters outside [A-Za-z0-9._-] with '.', and
    # build-packages.sh emits that form, so a `~rc.N` package is published
    # as `.rc.N` while its internal Version keeps `~rc.N`.
    ASSET_VERSION="$(package_asset_version "$PKG_VERSION")"

    # Asset names actually published on this release, taken from the
    # browser_download_url values (one per asset; the filename is the last
    # path segment). This is the reality check: we never assume an asset
    # exists, we verify it against this list (arm64 today fails here).
    RELEASE_ASSETS=$(printf '%s' "$release_json" | grep -o '"browser_download_url": *"[^"]*"' \
        | sed 's|.*/||; s/"$//')

    require_supported_release

    info "Resolved release: v${VERSION} (package version: ${PKG_VERSION}; asset version: ${ASSET_VERSION})"
}

# The quick path configures the #447 D3 serving shape: the control plane
# serves the static WebUI itself and exposes its own dedicated metrics
# listener. Releases before v0.4.0 have neither, so installing one here
# leaves a 404 UI on :8080 (and no :9103 listener). Refuse rather than
# produce a half-working install. Prereleases of the minimum (v0.4.0-rc.N)
# carry the shape and are accepted.
QUICK_INSTALL_MIN_VERSION="0.4.0"

release_supported() {
    local v="${1#v}" major minor min_major min_minor
    v="${v%%-*}"                     # 0.4.0-rc.1 -> 0.4.0
    case "$v" in
        [0-9]*.[0-9]*) ;;
        *) return 1 ;;
    esac
    major="${v%%.*}"
    minor="${v#*.}"
    minor="${minor%%.*}"
    min_major="${QUICK_INSTALL_MIN_VERSION%%.*}"
    min_minor="${QUICK_INSTALL_MIN_VERSION#*.}"
    min_minor="${min_minor%%.*}"
    case "${major}${minor}" in
        *[!0-9]*) return 1 ;;
    esac
    [ "$major" -gt "$min_major" ] && return 0
    [ "$major" -eq "$min_major" ] && [ "$minor" -ge "$min_minor" ]
}

require_supported_release() {
    release_supported "$VERSION" && return 0
    fatal "CHV quick install requires v${QUICK_INSTALL_MIN_VERSION} or newer (resolved v${VERSION}).
v${VERSION} predates the package-serving shape this path installs: its
control plane does not serve the WebUI and has no dedicated metrics
listener, so the install would come up with a 404 UI.
Use the qualified installer (scripts/install.sh) for v${VERSION}, or pin a
supported release, e.g. the current pre-release:
  sudo bash -s -- --version 0.4.0-rc.1"
}

asset_exists() {
    # $1: exact asset filename. RELEASE_ASSETS is newline-separated names.
    printf '%s\n' "$RELEASE_ASSETS" | grep -qxF "$1"
}

require_asset() {
    local name="$1"
    if ! asset_exists "$name"; then
        if [ "$CHV_ARCH" = "arm64" ]; then
            fatal "Release v${VERSION} does not carry the arm64 asset '${name}'.
The current release pipeline (.github/workflows/release.yml) builds
linux-amd64 assets only. arm64 hosts cannot be quick-installed until the
pipeline publishes arm64 assets — this is a pipeline gap, not a host
problem. Track: https://github.com/${GITHUB_REPO}/issues"
        fi
        fatal "Release v${VERSION} does not carry the expected asset '${name}'.
This quick installer's asset naming no longer matches what the release
pipeline publishes — refusing rather than guessing. See:
  https://github.com/${GITHUB_REPO}/releases/tag/v${VERSION}"
    fi
}

# Names of the artifacts this host needs, per the detected leg.
expected_assets() {
    case "$PKG_KIND" in
        deb)
            printf '%s\n' \
                "chv-controlplane_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                "chv-node_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                "chvctl_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                "SHA256SUMS"
            ;;
        rpm)
            printf '%s\n' \
                "chv-controlplane-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                "chv-node-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                "chvctl-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                "SHA256SUMS"
            ;;
        tarball)
            printf '%s\n' \
                "chv-${VERSION}-linux-${CHV_ARCH}.tar.gz" \
                "chv-${VERSION}-linux-${CHV_ARCH}.tar.gz.sha256"
            ;;
    esac
}

download_and_verify() {
    WORK_DIR=$(mktemp -d /tmp/chv-quick-install.XXXXXX)

    local assets name
    assets=$(expected_assets)
    while IFS= read -r name; do
        require_asset "$name"
    done <<< "$assets"

    info "Downloading release artifacts to ${WORK_DIR}..."
    while IFS= read -r name; do
        local url="https://github.com/${GITHUB_REPO}/releases/download/v${VERSION}/${name}"
        if ! curl -fsSL --retry 3 --retry-delay 5 "$url" -o "${WORK_DIR}/${name}"; then
            fatal "Failed to download ${url}"
        fi
    done <<< "$assets"

    # Checksum verification, fail closed on any mismatch or missing entry.
    # - packages: the release's SHA256SUMS (covers exactly the three package
    #   files installed here; the release pipeline publishes one version)
    # - tarball: the .tar.gz.sha256 sidecar
    # Releases from v0.4.0-rc.10 onward publish SHA256SUMS.sig and the
    # tarball .sha256.sig, but this installer does not verify either: it
    # checks checksums over GitHub TLS only. Signature verification stays
    # with the operator (see docs/release/verify-release-artifacts.md).
    info "Verifying checksums..."
    case "$PKG_KIND" in
        deb|rpm)
            # Exact per-name field matching (awk '$2 == n'), never a regex:
            # '.' in a pattern matches any character, so matching must be
            # unambiguous. Fail-closed: exactly three entries required.
            local name count
            : > "${WORK_DIR}/local-SHA256SUMS"
            while IFS= read -r name; do
                [ "$name" = "SHA256SUMS" ] && continue
                awk -v n="$name" '$2 == n' "${WORK_DIR}/SHA256SUMS" \
                    >> "${WORK_DIR}/local-SHA256SUMS"
            done < <(expected_assets)
            count=$(grep -c . "${WORK_DIR}/local-SHA256SUMS" || true)
            if [ "$count" -ne 3 ]; then
                fatal "SHA256SUMS on release v${VERSION} does not list exactly the three expected packages (found ${count} matching entries). Refusing to install unverified packages."
            fi
            if ! (cd "$WORK_DIR" && sha256sum -c --strict local-SHA256SUMS); then
                fatal "Checksum mismatch against the release's SHA256SUMS — aborting."
            fi
            ;;
        tarball)
            local tb="chv-${VERSION}-linux-${CHV_ARCH}.tar.gz"
            if ! (cd "$WORK_DIR" && sha256sum -c --strict "${tb}.sha256"); then
                fatal "Checksum mismatch against the tarball's .sha256 sidecar — aborting."
            fi
            ;;
    esac
    info "Checksums verified."
}

# -----------------------------------------------------------------------------
# Existing-install guards (idempotency stance)
# -----------------------------------------------------------------------------
check_existing_install() {
    # Freshness rule, disclosed:
    #  - no /etc/chv/controlplane.toml, no database -> fresh install
    #  - config carries the quick-install marker   -> upgrade (config preserved)
    #  - config exists WITHOUT the marker and a control-plane database is
    #    present                                  -> a deployment this script
    #    did not configure (packages deployed by hand, or install.sh) —
    #    refuse unless --force
    #  - config absent but a database IS present  -> a partial or hand-managed
    #    state — refuse unless --force (fresh config would mint a new
    #    jwt_secret against a live database, invalidating existing sessions
    #    and agent tokens)
    #  - config exists WITHOUT the marker and NO database (e.g. the example
    #    conffile the .deb/.rpm ships with a placeholder jwt_secret) —
    #    take over and generate real config (the conffile is replaced
    #    deliberately; dpkg/rpm keep our version on later package upgrades)
    local cp_conf="${CHV_CONFIG_DIR}/controlplane.toml"

    if [ -f "$cp_conf" ] && grep -q 'Generated by scripts/quick-install.sh' "$cp_conf"; then
        FRESH_INSTALL="0"
        info "Existing quick-install configuration found — upgrading in place"
        info "(config, certs, secrets, and data under ${CHV_DATA_DIR} are preserved)."
    elif [ -f "$cp_conf" ] && [ -f "${CHV_DB_PATH}" ]; then
        if [ "$ARG_FORCE" != "1" ]; then
            fatal "An existing CHV deployment is present (${cp_conf} plus ${CHV_DB_PATH})
that this script did not configure (deployed via packages or install.sh).
Refusing to overwrite its configuration. To manage this host use the path
that configured it (scripts/install.sh or the package workflow), or re-run
with --force to keep the existing config and upgrade the software in place."
        fi
        FRESH_INSTALL="0"
        warn "--force: preserving the existing configuration and upgrading software only."
    elif [ ! -f "$cp_conf" ] && [ -f "${CHV_DB_PATH}" ]; then
        if [ "$ARG_FORCE" != "1" ]; then
            fatal "A control-plane database exists (${CHV_DB_PATH}) without a ${cp_conf} —
a partial or hand-managed deployment. Generating fresh configuration would
mint a new jwt_secret against that live database and invalidate existing
sessions and agent tokens. Re-run with --force to take the deployment over
(fresh config will be generated against the existing database)."
        fi
        warn "--force: generating fresh config against an existing database"
        warn "(a new jwt_secret invalidates existing sessions and agent tokens)."
    elif [ -f "$cp_conf" ]; then
        warn "Replacing an unconfigured ${cp_conf}"
        warn "(no database present — this is the example conffile the package ships,"
        warn "or a hand-written config that was never deployed)."
    fi

    # Refuse a mixed-layout hazard: an install.sh (qualified) deployment uses
    # /opt/chv/ui and /usr/local/share/chv/migrations and an nginx edge.
    # Re-pointing it at the package layout silently would strand its config.
    local layout_conflict=""
    if [ -d /opt/chv/ui ] && [ -n "$(ls -A /opt/chv/ui 2>/dev/null)" ]; then
        layout_conflict="/opt/chv/ui is populated (install.sh layout)"
    elif [ -L /etc/nginx/sites-enabled/chv ] || [ -f /etc/nginx/sites-enabled/chv ]; then
        layout_conflict="an nginx chv site is enabled (install.sh edge)"
    fi

    if [ -n "$layout_conflict" ]; then
        if [ "$ARG_FORCE" != "1" ]; then
            fatal "A qualified scripts/install.sh deployment appears to be present (${layout_conflict}).
The quick installer uses the package layout (/usr/share/chv/ui, no nginx) and
will not silently convert a qualified install. To manage this host, use
scripts/install.sh (the qualified path). To proceed anyway, re-run with --force
(you are taking over the deployment; the old nginx edge and /opt/chv tree are
left in place but unused)."
        fi
        warn "--force given: proceeding on top of an existing install.sh"
        warn "layout (${layout_conflict}). The nginx edge and /opt/chv tree are not removed."
    fi
}

# -----------------------------------------------------------------------------
# Dependencies
# -----------------------------------------------------------------------------
install_dependencies() {
    if [ "$INSTALL_CHV_SKIP_DEPS" = "1" ]; then
        info "Skipping dependency installation (INSTALL_CHV_SKIP_DEPS=1)"
        return
    fi

    # Needed by this script itself: curl (already used), openssl (certs,
    # secrets), sqlite3 (admin seeding, token fallback, enrollment check),
    # and a bcrypt provider for the admin password (apache2-utils /
    # httpd-tools ship htpasswd).
    case "$PKG_KIND" in
        deb)
            info "Installing dependencies (apt)..."
            export DEBIAN_FRONTEND=noninteractive
            apt-get update -qq
            apt-get install -y -qq curl openssl sqlite3 apache2-utils
            ;;
        rpm)
            info "Installing dependencies (dnf/yum)..."
            if cmd_exists dnf; then
                dnf install -y curl openssl sqlite httpd-tools
            else
                yum install -y curl openssl sqlite httpd-tools
            fi
            ;;
        tarball)
            # Unknown distro: no package manager to lean on. Verify the
            # hard requirements and fail closed with guidance if missing.
            local missing=""
            for bin in curl openssl sqlite3 sha256sum tar systemctl; do
                if ! cmd_exists "$bin"; then
                    missing="${missing} ${bin}"
                fi
            done
            if [ -n "$missing" ]; then
                fatal "Required commands not found on this host:${missing}.
The tarball fallback has no package manager to install them with. Install
them with your distro's tools and re-run (or set INSTALL_CHV_SKIP_DEPS=1
once they are present)."
            fi
            info "Tarball fallback: all required commands present."
            ;;
    esac
}

# -----------------------------------------------------------------------------
# Artifact installation
# -----------------------------------------------------------------------------
install_artifacts() {
    case "$PKG_KIND" in
        deb)
            info "Installing .deb packages (dpkg-owned upgrades)..."
            if ! (cd "$WORK_DIR" && apt-get install -y --allow-downgrades \
                    "./chv-controlplane_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                    "./chv-node_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                    "./chvctl_${ASSET_VERSION}_${DEB_ARCH}.deb"); then
                # No usable apt (offline mirror, broken lists): plain dpkg.
                # Dependency resolution (libssl3) is then the host's job;
                # dpkg fails loudly if it is missing.
                warn "apt-get local install failed; falling back to dpkg -i."
                (cd "$WORK_DIR" && dpkg -i \
                    "chv-controlplane_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                    "chv-node_${ASSET_VERSION}_${DEB_ARCH}.deb" \
                    "chvctl_${ASSET_VERSION}_${DEB_ARCH}.deb")
            fi
            ;;
        rpm)
            info "Installing .rpm packages..."
            (cd "$WORK_DIR"
             if cmd_exists dnf; then
                 dnf install -y \
                    "./chv-controlplane-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                    "./chv-node-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                    "./chvctl-${ASSET_VERSION}-1.${RPM_ARCH}.rpm"
             elif cmd_exists yum; then
                 yum install -y \
                    "./chv-controlplane-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                    "./chv-node-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                    "./chvctl-${ASSET_VERSION}-1.${RPM_ARCH}.rpm"
             else
                 rpm -Uvh \
                    "chv-controlplane-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                    "chv-node-${ASSET_VERSION}-1.${RPM_ARCH}.rpm" \
                    "chvctl-${ASSET_VERSION}-1.${RPM_ARCH}.rpm"
             fi)
            ;;
        tarball)
            install_artifacts_tarball
            ;;
    esac
}

# Tarball leg: reproduce the .deb's on-disk contract by hand (same files,
# same paths, same ownership as the package + its postinst). The packaged
# systemd units are installed verbatim from the tarball — the single source
# of truth install.sh also uses (packaging/systemd/, mirrored into the
# release tarball's systemd/).
# -----------------------------------------------------------------------------
# systemd unit layout (#1078)
# -----------------------------------------------------------------------------
# The tarball leg must not write /etc/systemd/system: those copies outrank the
# package-owned vendor units forever. Install to the vendor dir and remove
# only pristine legacy /etc copies; operator-modified units are preserved.
QUICK_SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
CHV_TMPFILES_DIR="${CHV_TMPFILES_DIR:-/usr/lib/tmpfiles.d}"
CHV_SYSTEMD_ETC_DIR="${CHV_SYSTEMD_ETC_DIR:-${CHV_HOST_ETC}/systemd/system}"
export CHV_SYSTEMD_ETC_DIR CHV_TMPFILES_DIR
CHV_SYSTEMD_UNIT_LAYOUT_LIB=""

chv_load_systemd_unit_layout() {
    local search_dir="${1:-}" candidate
    [ -n "$CHV_SYSTEMD_UNIT_LAYOUT_LIB" ] && return 0
    for candidate in \
        "${search_dir:+${search_dir}/lib/systemd-unit-layout.sh}" \
        "${QUICK_SCRIPT_DIR}/lib/systemd-unit-layout.sh" \
        "${QUICK_SCRIPT_DIR}/../packaging/scripts/lib/systemd-unit-layout.sh" \
        "${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}/systemd-unit-layout.sh"
    do
        [ -n "$candidate" ] || continue
        if [ -f "$candidate" ]; then
            CHV_SYSTEMD_UNIT_LAYOUT_LIB="$candidate"
            # shellcheck source=/dev/null
            . "$candidate"
            return 0
        fi
    done
    return 1
}

# Fallback for release tarballs that predate the helper: keep the fixed
# vendor layout and remove only /etc copies byte-identical to the canonical
# units being installed.
# Fallback package-ownership check for an old tarball with no helper. Mirrors
# the helper's usrmerge handling so package-managed vendor units are not
# overwritten just because the release predates the shared library.
chv_path_owned_by_package_fallback() {
    local path="$1" candidate alt="" real=""
    case "$path" in
        /usr/lib/*) alt="/lib/${path#/usr/lib/}" ;;
        /lib/*) alt="/usr/lib/${path#/lib/}" ;;
        /usr/lib64/*) alt="/lib64/${path#/usr/lib64/}" ;;
        /lib64/*) alt="/usr/lib64/${path#/lib64/}" ;;
    esac
    if command -v readlink >/dev/null 2>&1; then
        real="$(readlink -f "$path" 2>/dev/null || true)"
    fi
    for candidate in "$path" "$alt" "$real"; do
        [ -n "$candidate" ] || continue
        if command -v dpkg-query >/dev/null 2>&1 \
            && dpkg-query -S "$candidate" >/dev/null 2>&1; then
            return 0
        fi
        if command -v rpm >/dev/null 2>&1 \
            && rpm -qf "$candidate" >/dev/null 2>&1; then
            return 0
        fi
    done
    return 1
}

chv_install_units_vendor_fallback() {
    local src="$1" unit vendor state vendor_path
    vendor="${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
    state="${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
    case "$state" in
        ""|/)
            warn "refusing to use unsafe state directory '${state}'"
            return 1
            ;;
    esac
    mkdir -p "$vendor" "$state" || return 1
    for unit in chv-controlplane chv-agent chv-stord chv-nwd; do
        [ -f "${src}/${unit}.service" ] || return 1
        install -m 0644 "${src}/${unit}.service" "${state}/${unit}.service" || return 1
        vendor_path="${vendor}/${unit}.service"
        if [ -L "$vendor_path" ]; then
            warn "${vendor_path} is a symlink; leaving it in place"
            continue
        fi
        if [ -e "$vendor_path" ] \
            && chv_path_owned_by_package_fallback "$vendor_path"; then
            info "leaving package-owned ${vendor_path} in place"
            continue
        fi
        install -m 0644 "${src}/${unit}.service" "$vendor_path" || return 1
    done
    return 0
}

chv_remove_legacy_etc_units_fallback() {
    local src="$1" unit etc path
    etc="${CHV_SYSTEMD_ETC_DIR:-/etc/systemd/system}"
    for unit in chv-controlplane chv-agent chv-stord chv-nwd; do
        path="${etc}/${unit}.service"
        [ -f "$path" ] || continue
        [ ! -L "$path" ] || continue
        if chv_path_owned_by_package_fallback "$path"; then
            warn "${path} is package-owned; leaving it in place"
            continue
        fi
        if [ -f "${src}/${unit}.service" ] && cmp -s "$path" "${src}/${unit}.service"; then
            rm -f "$path"
        else
            warn "${path} is not a pristine CHV unit; preserving the local unit (it overrides the packaged unit)"
        fi
    done
    return 0
}

chv_remove_state_dir_fallback() {
    local state="${1:-}"
    case "$state" in
        ""|/)
            warn "refusing to remove unsafe state directory '${state}'"
            return 0
            ;;
    esac
    rm -rf -- "$state" 2>/dev/null \
        || warn "could not remove ${state}"
}

install_tarball_systemd_units() {
    local extract_dir="$1"
    info "Installing systemd units (packaged units, verbatim)..."
    if chv_load_systemd_unit_layout "$extract_dir"; then
        chv_install_tarball_units "${extract_dir}/systemd" "$CHV_SYSTEMD_UNIT_LAYOUT_LIB" \
            || fatal "failed to install canonical systemd units into ${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
        chv_remove_legacy_etc_units || true
    else
        warn "systemd unit layout helper not found in the release; using the non-shadowing vendor layout"
        chv_install_units_vendor_fallback "${extract_dir}/systemd" \
            || fatal "failed to install canonical systemd units into ${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
        chv_remove_legacy_etc_units_fallback "${extract_dir}/systemd"
    fi
    mkdir -p "$CHV_TMPFILES_DIR"
    install -m 0644 "${extract_dir}/tmpfiles/chv-node.conf" "${CHV_TMPFILES_DIR}/chv-node.conf"
    if ! systemd-tmpfiles --create "${CHV_TMPFILES_DIR}/chv-node.conf" >/dev/null 2>&1; then
        fatal "systemd-tmpfiles --create failed for chv-node.conf; the chv-nwd unit cannot start without /run/netns."
    fi
    if command -v systemctl >/dev/null 2>&1; then
        systemctl daemon-reload
    fi
}

install_artifacts_tarball() {
    info "Installing from release tarball..."
    local extract_dir="${WORK_DIR}/chv-${VERSION}-linux-${CHV_ARCH}"
    tar -xzf "${WORK_DIR}/chv-${VERSION}-linux-${CHV_ARCH}.tar.gz" -C "$WORK_DIR"

    for f in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
        if [ ! -f "${extract_dir}/bin/${f}" ]; then
            fatal "Tarball is missing bin/${f} — refusing to half-install."
        fi
    done
    for f in chv-controlplane chv-agent chv-stord chv-nwd; do
        if [ ! -f "${extract_dir}/systemd/${f}.service" ]; then
            fatal "Tarball is missing systemd/${f}.service — refusing to half-install."
        fi
    done
    if [ ! -f "${extract_dir}/tmpfiles/chv-node.conf" ]; then
        fatal "Tarball is missing tmpfiles/chv-node.conf — the chv-nwd unit cannot start without /run/netns."
    fi

    # Users, groups, and directories — mirrors packaging/scripts/postinstall.sh
    # (the shape-independent conventions install.sh shares too).
    info "Setting up users and directories (tarball leg)..."
    if ! getent group "$CHV_USER" >/dev/null 2>&1; then groupadd -r "$CHV_USER"; fi
    if ! getent passwd "$CHV_USER" >/dev/null 2>&1; then
        useradd -r -g "$CHV_USER" -d "$CHV_DATA_DIR" -s /usr/sbin/nologin "$CHV_USER"
    fi
    if ! getent group chv-stord >/dev/null 2>&1; then groupadd -r chv-stord; fi
    if ! getent passwd chv-stord >/dev/null 2>&1; then
        useradd -r -g chv-stord -d "$CHV_DATA_DIR" -s /usr/sbin/nologin chv-stord
    fi
    if getent group kvm >/dev/null 2>&1; then
        if ! id -nG "$CHV_USER" | tr ' ' '\n' | grep -qx kvm; then
            usermod -aG kvm "$CHV_USER"
        fi
    fi
    if getent group disk >/dev/null 2>&1; then
        if ! id -nG chv-stord | tr ' ' '\n' | grep -qx disk; then
            usermod -aG disk chv-stord
        fi
    fi
    if ! id -nG chv-stord | tr ' ' '\n' | grep -qx "$CHV_USER"; then
        usermod -aG "$CHV_USER" chv-stord
    fi
    if ! id -nG "$CHV_USER" | tr ' ' '\n' | grep -qx chv-stord; then
        usermod -aG chv-stord "$CHV_USER"
    fi

    mkdir -p "$CHV_DATA_DIR" "$CHV_LOG_DIR" "$CHV_RUN_DIR"
    chown "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR" "$CHV_LOG_DIR" "$CHV_RUN_DIR" || true
    install -d -m 0700 -o "$CHV_USER" -g "$CHV_USER" \
        "${CHV_DATA_DIR}/agent" "${CHV_DATA_DIR}/cache" "${CHV_RUN_DIR}/core"
    install -d -m 0775 -o "$CHV_USER" -g "$CHV_USER" "${CHV_RUN_DIR}/agent"
    install -d -m 0770 -o "$CHV_USER" -g chv-stord \
        "${CHV_DATA_DIR}/storage/localdisk" "${CHV_DATA_DIR}/storage/lvm"
    install -d -m 0755 -o "$CHV_USER" -g "$CHV_USER" "${CHV_RUN_DIR}/stord"

    info "Installing binaries, Web UI assets, and migrations..."
    install -m 0755 "${extract_dir}/bin/chv-controlplane" /usr/bin/
    install -m 0755 "${extract_dir}/bin/chv-agent" /usr/bin/
    install -m 0755 "${extract_dir}/bin/chv-stord" /usr/bin/
    install -m 0755 "${extract_dir}/bin/chv-nwd" /usr/bin/
    install -m 0755 "${extract_dir}/bin/chvctl" /usr/bin/
    if [ -f "${extract_dir}/bin/chv-node-join" ]; then
        install -m 0755 "${extract_dir}/bin/chv-node-join" /usr/bin/
    fi

    rm -rf "${CHV_UI_DIR:?}"
    mkdir -p "$CHV_UI_DIR"
    cp -r "${extract_dir}/ui/"* "$CHV_UI_DIR/"
    chown -R "$CHV_USER:$CHV_USER" "$CHV_UI_DIR"

    mkdir -p "$CHV_MIGRATIONS_DIR"
    cp -r "${extract_dir}/migrations/"* "$CHV_MIGRATIONS_DIR/"
    chown -R "$CHV_USER:$CHV_USER" "$CHV_MIGRATIONS_DIR"

    # Monitoring store migrations (ADR-027, #602/#668). The packaged layout is
    # /usr/share/chv/monitoring-migrations; the tarball carries the same tree
    # as monitoring-migrations/. Older releases may not have it, which only
    # degrades monitoring — never abort an otherwise good install.
    mkdir -p "$CHV_MONITORING_MIGRATIONS_DIR"
    if [ -d "${extract_dir}/monitoring-migrations" ]; then
        cp -r "${extract_dir}/monitoring-migrations/"* "$CHV_MONITORING_MIGRATIONS_DIR/"
        chown -R "$CHV_USER:$CHV_USER" "$CHV_MONITORING_MIGRATIONS_DIR"
    else
        warn "Release tarball carries no monitoring-migrations/; monitoring store stays degraded."
    fi

    install_tarball_systemd_units "$extract_dir"
}

# -----------------------------------------------------------------------------
# Cross-leg runtime contract
# -----------------------------------------------------------------------------
# A package postinst creates the service users, but not every supported
# release grants the group membership this path relies on (v0.3.0's did not),
# and the quick installer must be correct for the release it installs.
# chv-stord.service runs as chv and reads /etc/chv/stord.toml, which this
# installer writes root:chv-stord 0640, so chv must be in the chv-stord
# group (install.sh does the same). The package ships the tmpfiles entry that
# creates /run/netns; systemd-tmpfiles applies it at boot, but the quick path
# starts units immediately, so apply it here for both legs.
ensure_runtime_contract() {
    if getent passwd "$CHV_USER" >/dev/null 2>&1 \
        && getent group chv-stord >/dev/null 2>&1; then
        if ! id -nG "$CHV_USER" | tr ' ' '\n' | grep -qx chv-stord; then
            usermod -aG chv-stord "$CHV_USER"
        fi
    fi
    local tmpfiles=/usr/lib/tmpfiles.d/chv-node.conf
    if [ -f "$tmpfiles" ]; then
        systemd-tmpfiles --create "$tmpfiles" \
            || fatal "systemd-tmpfiles --create failed for ${tmpfiles}; the chv-nwd unit cannot start without /run/netns."
    fi
}

# -----------------------------------------------------------------------------
# Cloud Hypervisor edk2 UEFI firmware (#1002)
# -----------------------------------------------------------------------------
# Same pin and contract as scripts/install.sh: firmware boot is the supported
# profile, the artifact is size+digest verified, and an existing mismatch
# (including the legacy 134536-byte rust-hypervisor-firmware file) is replaced
# atomically or the install fails closed. Release, asset, size and digest move
# together.
FIRMWARE_RELEASE="ch-97eeb7b09"
FIRMWARE_ASSET="CLOUDHV.fd"
FIRMWARE_SIZE=4194304
FIRMWARE_SHA256="dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624"
FIRMWARE_URL="https://github.com/cloud-hypervisor/edk2/releases/download/${FIRMWARE_RELEASE}/${FIRMWARE_ASSET}"
FIRMWARE_PATH="${CHV_DATA_DIR}/hypervisor-fw"

## Descriptor-based keep path. Open the candidate once and verify type, size
## and digest through the held descriptor. A file is kept only when it already
## has the exact service metadata (`chv:chv 0644`), so this path performs no
## privileged chown/chmod at all: a matching but wrongly-owned/moded file is
## returned as "not kept" and the caller reinstalls through the exclusive
## writer, which normalises the new inode. A pathname swapped before/during the
## check fails the type, size, digest or metadata test; the post-close inode
## check rejects a swap after it. Symlinks are never kept.
firmware_keep_if_matching() {
    local path="$1" fd actual_size actual_sha ino now want_uid want_gid
    [ ! -L "$path" ] || return 1
    [ -f "$path" ] || return 1
    if ! exec {fd}<"$path"; then
        return 1
    fi
    if [ "$(stat -Lc '%F' "/proc/self/fd/$fd" 2>/dev/null)" != "regular file" ]; then
        exec {fd}<&-
        return 1
    fi
    if ! actual_size=$(stat -Lc '%s' "/proc/self/fd/$fd" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if [ "$actual_size" -ne "$FIRMWARE_SIZE" ]; then
        exec {fd}<&-
        return 1
    fi
    if ! actual_sha=$(sha256sum "/proc/self/fd/$fd" 2>/dev/null | awk '{print $1}'); then
        exec {fd}<&-
        return 1
    fi
    if [ "$actual_sha" != "$FIRMWARE_SHA256" ]; then
        exec {fd}<&-
        return 1
    fi
    if ! ino=$(stat -Lc '%d:%i' "/proc/self/fd/$fd" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    # Metadata gate only; no chown/chmod from this pathname.
    if ! want_uid=$(id -u "$CHV_USER" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if ! want_gid=$(id -g "$CHV_USER" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if [ "$(stat -Lc '%u:%g:%a' "/proc/self/fd/$fd" 2>/dev/null)" != "${want_uid}:${want_gid}:644" ]; then
        exec {fd}<&-
        return 1
    fi
    exec {fd}<&-
    # If the pathname was swapped while we held the file, do not claim a keep;
    # the caller reinstalls through the exclusive-descriptor writer.
    [ ! -L "$path" ] && [ -f "$path" ] || return 1
    if ! now=$(stat -c '%d:%i' "$path" 2>/dev/null); then
        return 1
    fi
    [ "$now" = "$ino" ] || return 1
    return 0
}

# -----------------------------------------------------------------------------
# Cloud Hypervisor (shape-independent from install.sh: qualified-pin digests,
# D6 option (b), #448 campaign — docs/evidence/vmm-requalification/v53.0/)
# -----------------------------------------------------------------------------
install_cloud_hypervisor() {
    if [ "$INSTALL_CHV_SKIP_CLOUD_HV" = "1" ]; then
        info "Skipping Cloud Hypervisor installation (INSTALL_CHV_SKIP_CLOUD_HV=1)"
        return
    fi
    if [ "$CHV_ARCH" != "amd64" ]; then
        # Unreachable today (arm64 aborts at asset resolution), kept for the
        # day the pipeline publishes arm64 assets: the pinned static
        # artifacts below are the x86_64 ones.
        warn "Cloud Hypervisor install is only wired for amd64; skipping (VMs will not run until a VMM is installed)."
        return
    fi

    local chv_version="53.0"
    local chv_sha256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"
    local chv_remote_sha256="13f32ba952e6791fd901f2279be2055fbacc64005f96c42a8e90d58860df84a7"

    # Version gate, same policy as scripts/install.sh: a host binary is
    # accepted only when its major.minor matches the qualified pin. Anything
    # else is replaced with the pinned, digest-verified static build — the
    # old "any version counts as installed" early return silently kept hosts
    # on the v43 branch the qualification campaign moved away from.
    local chv_pin_ok=0
    # Gate the binary the agent will actually exec (`chv_binary_path` is
    # /usr/bin/cloud-hypervisor), falling back to PATH only until that link
    # exists. Checking PATH alone would accept a pinned /usr/local/bin copy
    # while leaving a stale /usr/bin binary for the agent to run.
    local chv_bin=""
    if [ -x /usr/bin/cloud-hypervisor ]; then
        chv_bin="/usr/bin/cloud-hypervisor"
    elif cmd_exists cloud-hypervisor; then
        chv_bin="$(command -v cloud-hypervisor)"
        # A relative PATH entry makes `command -v` return a relative path;
        # normalize it so the /usr/bin link never depends on the installer's
        # working directory.
        case "$chv_bin" in
            /*) ;;
            *) chv_bin="$(cd "$(dirname "$chv_bin")" && pwd)/$(basename "$chv_bin")" ;;
        esac
    fi
    if [ -n "$chv_bin" ]; then
        local found_raw found_mm
        found_raw="$("$chv_bin" --version 2>/dev/null || true)"
        # Parse major.minor from e.g. "cloud-hypervisor v43.0.0".
        found_mm="$(printf '%s' "$found_raw" | grep -oE '[0-9]+\.[0-9]+' | head -n1 || true)"

        if [ "$found_mm" = "$chv_version" ]; then
            info "Cloud Hypervisor already installed at the qualified pin (${found_raw}); keeping it."
            if [ "$chv_bin" != "/usr/bin/cloud-hypervisor" ]; then
                ln -sf "$chv_bin" /usr/bin/cloud-hypervisor
            fi
            chv_pin_ok=1
        elif [ "${INSTALL_CHV_ALLOW_VMM_MISMATCH:-0}" = "1" ]; then
            warn "INSTALL_CHV_ALLOW_VMM_MISMATCH=1: keeping the host Cloud Hypervisor."
            warn "  found:    ${found_raw:-unparseable}"
            warn "  required: v${chv_version} (qualified pin)"
            warn "This install is OFF-PIN and UNQUALIFIED: VMs will run on a VMM the"
            warn "qualification campaign did not cover. Re-run without this override"
            warn "(and without INSTALL_CHV_SKIP_CLOUD_HV) to install the pinned binary."
            if [ "$chv_bin" != "/usr/bin/cloud-hypervisor" ]; then
                ln -sf "$chv_bin" /usr/bin/cloud-hypervisor
            fi
            chv_pin_ok=1
        else
            warn "Cloud Hypervisor version mismatch: found ${found_raw:-unparseable},"
            warn "but the qualified pin is v${chv_version}. Replacing the host binary"
            warn "with the pinned, digest-verified static build."
            warn "To keep the host binary instead (off-pin, unqualified), re-run with"
            warn "INSTALL_CHV_ALLOW_VMM_MISMATCH=1."
        fi
    fi

    if [ "$chv_pin_ok" = "0" ]; then
        info "Downloading Cloud Hypervisor v${chv_version}..."
        local chv_tmp
        chv_tmp=$(mktemp)
        if ! curl -fsSL "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v${chv_version}/cloud-hypervisor-static" \
            -o "$chv_tmp"; then
            rm -f "$chv_tmp"
            fatal "Failed to download Cloud Hypervisor v${chv_version}."
        fi
        if ! echo "${chv_sha256}  ${chv_tmp}" | sha256sum -c - >/dev/null 2>&1; then
            rm -f "$chv_tmp"
            fatal "Cloud Hypervisor v${chv_version} digest mismatch (expected ${chv_sha256}); aborting install."
        fi
        install -m 0755 "$chv_tmp" /usr/local/bin/cloud-hypervisor
        rm -f "$chv_tmp"
        ln -sf /usr/local/bin/cloud-hypervisor /usr/bin/cloud-hypervisor
        info "Cloud Hypervisor installed: $(cloud-hypervisor --version)"
    fi

    # ch-remote is version-coupled to cloud-hypervisor; keep the same gate so a
    # stale host client is not left paired with the pinned VMM.
    local remote_pin_ok=0
    if cmd_exists ch-remote; then
        local remote_raw remote_mm
        remote_raw="$(ch-remote --version 2>/dev/null || true)"
        remote_mm="$(printf '%s' "$remote_raw" | grep -oE '[0-9]+\.[0-9]+' | head -n1 || true)"
        if [ "$remote_mm" = "$chv_version" ]; then
            info "ch-remote already installed at the qualified pin (${remote_raw}); keeping it."
            remote_pin_ok=1
        elif [ "${INSTALL_CHV_ALLOW_VMM_MISMATCH:-0}" = "1" ]; then
            warn "INSTALL_CHV_ALLOW_VMM_MISMATCH=1: keeping the host ch-remote (off-pin, unqualified)."
            remote_pin_ok=1
        else
            warn "ch-remote version mismatch: found ${remote_raw:-unparseable},"
            warn "but the qualified pin is v${chv_version}. Replacing it with the"
            warn "pinned, digest-verified static build."
        fi
    fi

    if [ "$remote_pin_ok" = "0" ]; then
        info "Downloading ch-remote v${chv_version}..."
        local remote_tmp
        remote_tmp=$(mktemp)
        if ! curl -fsSL "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v${chv_version}/ch-remote-static" \
            -o "$remote_tmp"; then
            rm -f "$remote_tmp"
            fatal "Failed to download ch-remote v${chv_version}."
        fi
        if ! echo "${chv_remote_sha256}  ${remote_tmp}" | sha256sum -c - >/dev/null 2>&1; then
            rm -f "$remote_tmp"
            fatal "ch-remote v${chv_version} digest mismatch (expected ${chv_remote_sha256}); aborting install."
        fi
        install -m 0755 "$remote_tmp" /usr/local/bin/ch-remote
        rm -f "$remote_tmp"
        info "ch-remote installed: $(ch-remote --version 2>/dev/null || echo v${chv_version})"
    fi
}

# -----------------------------------------------------------------------------
# Firmware provisioning (#1002)
# -----------------------------------------------------------------------------
## A destination that exists but is not a regular file (directory, symlink to
## a directory, broken symlink, device) must be refused. A symlink to a
## regular file is accepted and replaced as a link by firmware_atomic_install.
firmware_reject_non_regular_destination() {
    local path="$1"
    if { [ -e "$path" ] || [ -L "$path" ]; } && [ ! -f "$path" ]; then
        fatal "Firmware destination ${path} exists but is not a regular file; refusing to replace it. Remove it or point it at a regular file."
    fi
}

## Descriptor-based atomic install. CHV_DATA_DIR is owned and writable by the
## chv service user, so no path-based staging (mktemp directory, `$dest.new.$$`)
## is safe: the user can rename a root-owned path away and substitute a symlink.
## Instead unlink $dest, create it with an exclusive (O_EXCL via noclobber)
## descriptor, write the source through that descriptor, and verify/chown/chmod
## through /proc/self/fd so only the open inode is touched. expected_size and
## expected_sha (optional) are checked through the held descriptor before any
## privileged metadata operation; failure messages print only the expected
## value, never content read back from an attacker-swappable pathname. After
## closing, fail closed unless $dest is still the same regular non-symlink
## inode. remove_src=1 deletes a caller-owned download temp after it is valid.
firmware_atomic_install() {
    local src="$1" dest="$2" remove_src="${3:-0}"
    local expected_size="${4:-}" expected_sha="${5:-}"
    local fd ino now actual had_noclobber

    if { [ -e "$dest" ] || [ -L "$dest" ]; } && [ ! -f "$dest" ]; then
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        fatal "Firmware destination ${dest} exists but is not a regular file; refusing to replace it. Remove it or point it at a regular file."
    fi

    if [ -e "$dest" ] || [ -L "$dest" ]; then
        if ! rm -f -- "$dest"; then
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Failed to remove the existing firmware at ${dest}; aborting install."
        fi
    fi

    case $- in
        *C*) had_noclobber=1 ;;
        *) had_noclobber=0; set -C ;;
    esac
    if ! exec {fd}>"$dest"; then
        [ "$had_noclobber" = "1" ] || set +C
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        fatal "Failed to create ${dest} exclusively (a file or symlink appeared); aborting install."
    fi
    [ "$had_noclobber" = "1" ] || set +C

    if ! cat -- "$src" >&"$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        fatal "Failed to write firmware to ${dest}; aborting install."
    fi

    # Verify through the held descriptor: the destination pathname can already
    # point somewhere else (a root-only victim), so never stat/hash it here.
    if [ -n "$expected_size" ]; then
        if ! actual=$(stat -Lc '%s' "/proc/self/fd/$fd"); then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Failed to stat the firmware written to ${dest}; aborting install."
        fi
        if [ "$actual" -ne "$expected_size" ]; then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Firmware written to ${dest} does not match the expected ${expected_size}-byte artifact; aborting install."
        fi
    fi
    if [ -n "$expected_sha" ]; then
        if ! actual=$(sha256sum "/proc/self/fd/$fd" | awk '{print $1}'); then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Failed to digest the firmware written to ${dest}; aborting install."
        fi
        if [ "$actual" != "$expected_sha" ]; then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Firmware written to ${dest} does not match the expected sha256 ${expected_sha}; aborting install."
        fi
    fi
    if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi

    if ! ino=$(stat -Lc '%d:%i' "/proc/self/fd/$fd"); then
        exec {fd}>&-
        rm -f -- "$dest"
        fatal "Failed to stat the open firmware file for ${dest}; aborting install."
    fi
    if ! chown "${CHV_USER}:${CHV_USER}" "/proc/self/fd/$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        fatal "Failed to set firmware ownership ${CHV_USER}:${CHV_USER} on ${dest}; aborting install."
    fi
    if ! chmod 0644 "/proc/self/fd/$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        fatal "Failed to set firmware mode 0644 on ${dest}; aborting install."
    fi
    exec {fd}>&-

    # Only the inode identity is compared; with the content already verified
    # through the descriptor, do not reopen the pathname for size/digest.
    if [ -L "$dest" ] || [ ! -f "$dest" ]; then
        rm -f -- "$dest"
        fatal "Firmware destination ${dest} was replaced during install; aborting."
    fi
    if ! now=$(stat -c '%d:%i' "$dest" 2>/dev/null); then
        rm -f -- "$dest"
        fatal "Firmware destination ${dest} disappeared during install; aborting."
    fi
    if [ "$now" != "$ino" ]; then
        fatal "Firmware destination ${dest} changed identity during install; aborting (inspect it manually)."
    fi
}

install_firmware() {
    if [ "$CHV_ARCH" != "amd64" ]; then
        # The pin is the x86_64 CLOUDHV.fd asset. Do not install a wrong-arch
        # artifact; the release pipeline has no arm64 CHV assets today either.
        warn "quick-install provisioned firmware only for amd64 (${FIRMWARE_ASSET} ${FIRMWARE_RELEASE}); skipping on ${CHV_ARCH}."
        warn "It does not install a native firmware for this architecture; install a verified native firmware at ${FIRMWARE_PATH} manually."
        return
    fi

    info "Checking for Cloud Hypervisor edk2 UEFI firmware..."

    # A directory, symlink to a directory, broken symlink, device or socket is
    # not a usable firmware file. Refuse instead of unlinking/replacing it; a
    # symlink to a regular file is replaced as a link by the exclusive write.
    firmware_reject_non_regular_destination "$FIRMWARE_PATH"

    local replace_mismatch=0
    if [ -f "$FIRMWARE_PATH" ]; then
        if firmware_keep_if_matching "$FIRMWARE_PATH"; then
            info "Firmware at ${FIRMWARE_PATH} matches the pinned ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}); keeping it (${CHV_USER}:${CHV_USER} 0644)."
            return
        fi
        replace_mismatch=1
        warn "Firmware at ${FIRMWARE_PATH} is not the pinned ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) with ${CHV_USER}:${CHV_USER} 0644."
        warn "Expected ${FIRMWARE_SIZE} bytes with sha256 ${FIRMWARE_SHA256};"
        warn "replacing it with the verified pinned artifact."
    fi

    info "Downloading Cloud Hypervisor edk2 UEFI firmware ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) ..."
    info "URL: ${FIRMWARE_URL}"

    local fw_tmp
    fw_tmp=$(mktemp)
    if ! curl -fsSL --retry 3 --retry-delay 5 "$FIRMWARE_URL" -o "$fw_tmp"; then
        rm -f "$fw_tmp"
        if [ "$replace_mismatch" = "1" ]; then
            fatal "Failed to download the pinned firmware from ${FIRMWARE_URL}; the existing firmware at ${FIRMWARE_PATH} is not the pinned ${FIRMWARE_RELEASE} artifact and was left untouched. Fix network access and re-run."
        fi
        warn "Failed to download firmware from ${FIRMWARE_URL}"
        warn "No firmware will be present at ${FIRMWARE_PATH}: firmware-boot VMs will fail to start."
        return
    fi

    local fw_bytes
    if ! fw_bytes=$(stat -c%s "$fw_tmp"); then
        rm -f "$fw_tmp"
        fatal "Failed to stat the firmware download at ${fw_tmp}; aborting install."
    fi
    if [ "$fw_bytes" -ne "$FIRMWARE_SIZE" ]; then
        rm -f "$fw_tmp"
        fatal "Firmware ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) size mismatch: expected ${FIRMWARE_SIZE} bytes, got ${fw_bytes}; aborting install."
    fi
    local fw_sha
    if ! fw_sha=$(sha256sum "$fw_tmp" | awk '{print $1}'); then
        rm -f "$fw_tmp"
        fatal "Failed to digest the firmware download at ${fw_tmp}; aborting install."
    fi
    if [ "$fw_sha" != "$FIRMWARE_SHA256" ]; then
        rm -f "$fw_tmp"
        fatal "Firmware ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) digest mismatch (expected ${FIRMWARE_SHA256}, got ${fw_sha}); aborting install."
    fi

    # Exclusive descriptor write: expected size and digest are verified through
    # the held descriptor, and the download temp is removed after the content
    # is valid. The destination pathname is never reopened for size/digest (it
    # is chv-writable and could point at a root-only file).
    firmware_atomic_install "$fw_tmp" "$FIRMWARE_PATH" 1 "$FIRMWARE_SIZE" "$FIRMWARE_SHA256"

    if [ "$replace_mismatch" = "1" ]; then
        info "Mismatched firmware replaced with the verified pin (${FIRMWARE_SIZE} bytes) -> ${FIRMWARE_PATH}"
    else
        info "Firmware downloaded and verified (${FIRMWARE_SIZE} bytes) -> ${FIRMWARE_PATH}"
    fi
}

# -----------------------------------------------------------------------------
# Node identity
# -----------------------------------------------------------------------------
# EnrollNode binds the inventory's asserted node_id to the mTLS peer identity.
# The enrollment client certificate must therefore carry CN/SAN = the node id,
# not the old shared CN=chv-agent. Resolve this before cert minting and reuse
# the id already recorded by an existing install so an upgrade stays the same
# node.
#
# Node ids are embedded in the certificate subject and DNS SAN. Accept the
# same contract as scripts/gen-node-bootstrap-cert.sh so a hand-minted
# bootstrap credential and an installer-minted one cannot disagree. The id
# must also fit one DNS SAN (<= 253 bytes).
valid_node_id() {
    local node_id="$1"
    [ -n "$node_id" ] && [ "${#node_id}" -le 253 ] || return 1
    [[ "$node_id" =~ ^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$ ]]
}

resolve_node_id() {
    local recorded=""
    if [ -n "$CHV_NODE_ID" ]; then
        valid_node_id "$CHV_NODE_ID" \
            || fatal "invalid node id '${CHV_NODE_ID}': expected 1-253 characters matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?"
        return 0
    fi

    if [ -f "${CHV_CONFIG_DIR}/agent.toml" ]; then
        recorded="$(sed -n 's/^[[:space:]]*node_id[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
            "${CHV_CONFIG_DIR}/agent.toml" | head -n1)"
    fi
    if [ -z "$recorded" ] && [ -f "${CHV_CONFIG_DIR}/node-id" ]; then
        recorded="$(head -n1 "${CHV_CONFIG_DIR}/node-id" | tr -d '[:space:]')"
    fi

    if [ -n "$recorded" ]; then
        CHV_NODE_ID="$recorded"
    else
        CHV_NODE_ID=$(uuidgen 2>/dev/null || cat /proc/sys/kernel/random/uuid 2>/dev/null || openssl rand -hex 16)
    fi
    [ -n "$CHV_NODE_ID" ] || fatal "could not determine or generate a node id"
    valid_node_id "$CHV_NODE_ID" \
        || fatal "invalid recorded node id '${CHV_NODE_ID}': expected 1-253 characters matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?; fix ${CHV_CONFIG_DIR}/node-id or agent.toml"
    info "Node ID: ${CHV_NODE_ID}"

    # Persist before cert minting; --uninstall --purge removes /etc/chv and
    # starts a fresh identity.
    mkdir -p "${CHV_CONFIG_DIR}"
    printf '%s\n' "$CHV_NODE_ID" > "${CHV_CONFIG_DIR}/node-id"
    chmod 0644 "${CHV_CONFIG_DIR}/node-id"
    chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/node-id" 2>/dev/null || true
}

# Print the identity the control plane will derive from a certificate: the
# first DNS SAN, falling back to the Subject CN. This mirrors node_id_from_cert()
# in crates/chv-controlplane-service/src/peer_identity.rs. Do not use
# `openssl x509 -checkhost`: on OpenSSL 3.0.13 it prints "does NOT match
# certificate" but still exits 0.
agent_client_cert_effective_node_id() {
    local cert="$1" identity=""
    identity="$(openssl x509 -in "$cert" -noout -ext subjectAltName 2>/dev/null \
        | tr ',' '\n' \
        | sed -n 's/^[[:space:]]*DNS:[[:space:]]*//p' \
        | head -n1)"
    if [ -z "$identity" ]; then
        identity="$(openssl x509 -in "$cert" -noout -subject -nameopt RFC2253 2>/dev/null \
            | sed 's/^subject=//' \
            | tr ',' '\n' \
            | sed -n 's/^CN=//p' \
            | head -n1)"
    fi
    [ -n "$identity" ] || return 1
    printf '%s\n' "$identity"
}

# True when the existing enrollment client cert names this node.
agent_client_cert_matches_node_id() {
    local cert="$1" node_id="$2" actual=""
    [ -s "$cert" ] || return 1
    actual="$(agent_client_cert_effective_node_id "$cert")" || return 1
    [ "$actual" = "$node_id" ]
}

# True when an existing bootstrap pair can be reused: it authenticates as this
# node, the private key belongs to the certificate, the certificate is inside
# its validity window, and (when available) it chains to the installed CA.
agent_client_cert_pair_reusable() {
    local cert="$1" key="$2" ca="$3" node_id="$4"
    local cert_pub="" key_pub="" cert_digest="" key_digest=""
    [ -s "$cert" ] && [ -s "$key" ] || return 1
    agent_client_cert_matches_node_id "$cert" "$node_id" || return 1
    openssl x509 -in "$cert" -noout -checkend 0 >/dev/null 2>&1 || return 1
    cert_pub="$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null)" || return 1
    key_pub="$(openssl pkey -in "$key" -pubout 2>/dev/null)" || return 1
    [ -n "$cert_pub" ] && [ -n "$key_pub" ] || return 1
    cert_digest="$(printf '%s\n' "$cert_pub" | openssl dgst -sha256 2>/dev/null)" || return 1
    key_digest="$(printf '%s\n' "$key_pub" | openssl dgst -sha256 2>/dev/null)" || return 1
    [ "$cert_digest" = "$key_digest" ] || return 1
    if [ -n "$ca" ]; then
        [ -s "$ca" ] || return 1
        openssl verify -CAfile "$ca" "$cert" >/dev/null 2>&1 || return 1
    fi
}

# -----------------------------------------------------------------------------
# Web UI/API TLS default (D7): the binary serves HTTPS/WSS by default
# -----------------------------------------------------------------------------
# quick_config_has_http_tls — true when the installed controlplane.toml has an
# active [http_tls] table (TLS listener). Commented examples do not count.
quick_config_has_http_tls() {
    [ -f "${CHV_CONFIG_DIR}/controlplane.toml" ] \
        && grep -Eq '^[[:space:]]*\[http_tls\][[:space:]]*(#.*)?$' "${CHV_CONFIG_DIR}/controlplane.toml"
}

# quick_edge_tls_enabled — effective TLS default for this install. Fresh
# installs follow INSTALL_CHV_PLAINTEXT_HTTP (default: TLS); existing installs
# keep the TLS/plaintext shape already present in their preserved config.
quick_edge_tls_enabled() {
    if [ "${FRESH_INSTALL:-1}" = "1" ]; then
        [ "${INSTALL_CHV_PLAINTEXT_HTTP:-0}" != "1" ]
    else
        quick_config_has_http_tls
    fi
}

# quick_edge_cert_san — host-facing SAN set for the binary TLS listener.
quick_edge_cert_san_value() {
    local san="DNS:localhost,IP:127.0.0.1" host local_ip
    host="$(hostname -s 2>/dev/null || hostname 2>/dev/null || true)"
    if [ -n "$host" ] && [ "$host" != "localhost" ] \
        && [[ "$host" =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]]; then
        san="${san},DNS:${host}"
    fi
    local_ip="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
    if [ -n "$local_ip" ] && [ "$local_ip" != "127.0.0.1" ] \
        && [[ "$local_ip" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]]; then
        san="${san},IP:${local_ip}"
    fi
    printf '%s' "$san"
}

quick_edge_cert_key_match() {
    local cert="$1" key="$2" cert_pub key_pub
    cert_pub="$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null \
        | openssl pkey -pubin -outform DER 2>/dev/null | sha256sum | awk '{print $1}')"
    key_pub="$(openssl pkey -in "$key" -pubout -outform DER 2>/dev/null \
        | sha256sum | awk '{print $1}')"
    [ -n "$cert_pub" ] && [ "$cert_pub" = "$key_pub" ]
}

# quick_edge_cert_time_valid CERT — unexpired and already valid.
quick_edge_cert_time_valid() {
    local cert="$1" start start_ts now
    openssl x509 -in "$cert" -noout -checkend 0 >/dev/null 2>&1 || return 1
    start="$(openssl x509 -in "$cert" -noout -startdate 2>/dev/null | sed 's/^notBefore=//')"
    [ -n "$start" ] || return 1
    start_ts="$(date -d "$start" +%s 2>/dev/null)" || return 1
    now="$(date +%s 2>/dev/null)" || return 1
    [ "$start_ts" -le "$now" ]
}

# validate_supplied_edge_tls — fail closed on operator-supplied cert/key.
# Never logs key/cert material.
validate_supplied_edge_tls() {
    local cert="$INSTALL_CHV_TLS_CERT" key="$INSTALL_CHV_TLS_KEY" key_mode
    command -v openssl >/dev/null 2>&1 \
        || fatal "openssl is required to validate INSTALL_CHV_TLS_CERT/INSTALL_CHV_TLS_KEY; install openssl and re-run"
    if [ -z "$cert" ] || [ -z "$key" ]; then
        fatal "INSTALL_CHV_TLS_CERT and INSTALL_CHV_TLS_KEY must be supplied together"
    fi
    if [ ! -f "$cert" ] || [ ! -r "$cert" ]; then
        fatal "INSTALL_CHV_TLS_CERT must be a readable regular file: ${cert}"
    fi
    if [ ! -f "$key" ] || [ ! -r "$key" ]; then
        fatal "INSTALL_CHV_TLS_KEY must be a readable regular file: ${key}"
    fi
    key_mode="$(stat -L -c '%a' "$key" 2>/dev/null || true)"
    case "$key_mode" in
        ''|*[!0-7]*) fatal "could not determine the mode of INSTALL_CHV_TLS_KEY: ${key}" ;;
        *) ;;
    esac
    if [ $(( 8#$key_mode & 0004 )) -ne 0 ]; then
        fatal "INSTALL_CHV_TLS_KEY must not be world-readable (mode ${key_mode}): ${key}"
    fi
    openssl x509 -in "$cert" -noout >/dev/null 2>&1 \
        || fatal "INSTALL_CHV_TLS_CERT is not a valid PEM certificate: ${cert}"
    openssl pkey -in "$key" -noout >/dev/null 2>&1 \
        || fatal "INSTALL_CHV_TLS_KEY is not a valid PEM private key: ${key}"
    quick_edge_cert_time_valid "$cert" \
        || fatal "INSTALL_CHV_TLS_CERT is expired or not yet valid: ${cert}"
    if ! quick_edge_cert_key_match "$cert" "$key"; then
        fatal "INSTALL_CHV_TLS_CERT and INSTALL_CHV_TLS_KEY do not match"
    fi
}

# ensure_edge_cert — /etc/chv/certs/edge.{crt,key} for the binary TLS listener.
# Operator material is validated then copied to restricted installer-managed
# paths (cert 0644 root, key 0640 root:chv). Otherwise reuse a valid managed
# pair or mint one signed by the CHV CA with host-facing SANs.
ensure_edge_cert() {
    quick_edge_tls_enabled || return 0

    local cert_dir="${CHV_CONFIG_DIR}/certs"
    local cert="${cert_dir}/edge.crt"
    local key="${cert_dir}/edge.key"

    mkdir -p "$cert_dir"
    chmod 750 "$cert_dir"
    chown root:"$CHV_USER" "$cert_dir" 2>/dev/null || true

    if [ -n "$INSTALL_CHV_TLS_CERT" ] || [ -n "$INSTALL_CHV_TLS_KEY" ]; then
        validate_supplied_edge_tls
        local tmp_crt="${cert}.new.$$" tmp_key="${key}.new.$$"
        (umask 027; install -m 0640 -o root -g "$CHV_USER" "$INSTALL_CHV_TLS_KEY" "$tmp_key") \
            || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to copy INSTALL_CHV_TLS_KEY to ${key}"; }
        install -m 0644 -o root -g root "$INSTALL_CHV_TLS_CERT" "$tmp_crt" \
            || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to copy INSTALL_CHV_TLS_CERT to ${cert}"; }
        mv -f "$tmp_crt" "$cert" || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to install ${cert}"; }
        mv -f "$tmp_key" "$key" || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to install ${key}"; }
        chmod 0644 "$cert"
        chmod 0640 "$key"
        chown root:root "$cert" 2>/dev/null || true
        chown root:"$CHV_USER" "$key" 2>/dev/null || true
        info "Installed operator-supplied Web UI TLS certificate at ${cert} (key ${key}, mode 0640 root:${CHV_USER})."
        return 0
    fi

    if [ -s "$cert" ] && [ -s "$key" ] \
        && openssl x509 -in "$cert" -noout >/dev/null 2>&1 \
        && openssl pkey -in "$key" -noout >/dev/null 2>&1 \
        && quick_edge_cert_time_valid "$cert" \
        && quick_edge_cert_key_match "$cert" "$key"; then
        chmod 0644 "$cert"
        chmod 0640 "$key"
        chown root:root "$cert" 2>/dev/null || true
        chown root:"$CHV_USER" "$key" 2>/dev/null || true
        info "Preserving existing Web UI TLS certificate at ${cert}."
        return 0
    fi

    info "Generating Web UI TLS certificate for the binary listener..."
    local san ext_dir
    san="$(quick_edge_cert_san_value)"
    ext_dir="$(mktemp -d "${TMPDIR:-/tmp}/chv-edge-cert.XXXXXX")" \
        || fatal "could not create a temporary directory for edge certificate generation"
    printf 'subjectAltName=%s\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' \
        "$san" > "${ext_dir}/edge.ext"

    if ! (umask 077; openssl genrsa -out "${ext_dir}/edge.key" 2048 2>/dev/null); then
        rm -rf "$ext_dir"
        fatal "failed to generate the Web UI TLS private key"
    fi

    openssl req -new -key "${ext_dir}/edge.key" \
        -out "${ext_dir}/edge.csr" -subj "/O=CHV/CN=chv-edge" 2>/dev/null
    if ! openssl x509 -req -in "${ext_dir}/edge.csr" \
        -CA "${cert_dir}/ca.crt" -CAkey "${cert_dir}/ca.key" \
        -CAserial "${ext_dir}/edge.srl" -CAcreateserial \
        -out "${ext_dir}/edge.crt" -days 825 -sha256 \
        -extfile "${ext_dir}/edge.ext" 2>/dev/null; then
        rm -rf "$ext_dir"
        fatal "failed to sign the Web UI TLS certificate with the CHV CA"
    fi

    install -m 0644 -o root -g root "${ext_dir}/edge.crt" "$cert" \
        || { rm -rf "$ext_dir"; fatal "failed to install ${cert}"; }
    (umask 027; install -m 0640 -o root -g "$CHV_USER" "${ext_dir}/edge.key" "$key") \
        || { rm -rf "$ext_dir"; fatal "failed to install ${key}"; }
    rm -rf "$ext_dir"
    chmod 0644 "$cert"
    chmod 0640 "$key"
    chown root:root "$cert" 2>/dev/null || true
    chown root:"$CHV_USER" "$key" 2>/dev/null || true
    info "Generated Web UI TLS certificate at ${cert} (SAN: ${san})."
}

# -----------------------------------------------------------------------------
# TLS certificates (same shapes as scripts/install.sh generate_certs)
# -----------------------------------------------------------------------------
generate_certs() {
    info "Generating TLS certificates..."

    # Real extfiles, not `-extfile <(...)`: if the installer re-execs through
    # sudo, descriptors >=3 are closed and openssl cannot read the substitution.
    local ext_dir
    ext_dir="$(mktemp -d "${TMPDIR:-/tmp}/chv-certs.XXXXXX")" \
        || fatal "could not create a temporary directory for certificate extensions"
    printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' \
        > "${ext_dir}/server.ext"
    printf 'keyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectAltName=DNS:%s\n' \
        "$CHV_NODE_ID" > "${ext_dir}/agent.ext"

    mkdir -p "${CHV_CONFIG_DIR}/certs"
    chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/certs"
    chmod 750 "${CHV_CONFIG_DIR}/certs"

    if [ ! -f "${CHV_CONFIG_DIR}/certs/ca.key" ]; then
        openssl genrsa -out "${CHV_CONFIG_DIR}/certs/ca.key" 4096 2>/dev/null
        openssl req -x509 -new -nodes -key "${CHV_CONFIG_DIR}/certs/ca.key" \
            -sha256 -days 3650 -out "${CHV_CONFIG_DIR}/certs/ca.crt" \
            -subj "/O=CHV/CN=chv-ca" \
            -addext "basicConstraints=critical,CA:TRUE" \
            -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
        chmod 640 "${CHV_CONFIG_DIR}/certs/ca.key"
        chmod 644 "${CHV_CONFIG_DIR}/certs/ca.crt"
        chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/certs/ca.key" "${CHV_CONFIG_DIR}/certs/ca.crt"
    fi

    if [ ! -f "${CHV_CONFIG_DIR}/certs/server.key" ]; then
        openssl genrsa -out "${CHV_CONFIG_DIR}/certs/server.key" 2048 2>/dev/null
        openssl req -new -key "${CHV_CONFIG_DIR}/certs/server.key" \
            -out "${CHV_CONFIG_DIR}/certs/server.csr" \
            -subj "/O=CHV/CN=chv-controlplane" 2>/dev/null
        openssl x509 -req -in "${CHV_CONFIG_DIR}/certs/server.csr" \
            -CA "${CHV_CONFIG_DIR}/certs/ca.crt" -CAkey "${CHV_CONFIG_DIR}/certs/ca.key" \
            -CAcreateserial -out "${CHV_CONFIG_DIR}/certs/server.crt" \
            -days 825 -sha256 \
            -extfile "${ext_dir}/server.ext" 2>/dev/null
        rm -f "${CHV_CONFIG_DIR}/certs/server.csr"
        chmod 640 "${CHV_CONFIG_DIR}/certs/server.key"
        chmod 644 "${CHV_CONFIG_DIR}/certs/server.crt"
        chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/certs/server.key" "${CHV_CONFIG_DIR}/certs/server.crt"
    fi

    # Agent client certificate (for mTLS to the control plane). The bootstrap
    # credential must name the node id the inventory asserts; replace an old
    # CN=chv-agent cert on upgrade instead of leaving enrollment to fail at
    # the peer/inventory binding check.
    local agent_crt="${CHV_CONFIG_DIR}/certs/agent-client.crt"
    local agent_key="${CHV_CONFIG_DIR}/certs/agent-client.key"
    if ! agent_client_cert_pair_reusable \
        "$agent_crt" "$agent_key" "${CHV_CONFIG_DIR}/certs/ca.crt" "$CHV_NODE_ID"; then
        rm -f "$agent_crt" "$agent_key" "${CHV_CONFIG_DIR}/certs/agent-client.csr"
        openssl genrsa -out "$agent_key" 2048 2>/dev/null
        openssl req -new -key "$agent_key" \
            -out "${CHV_CONFIG_DIR}/certs/agent-client.csr" \
            -subj "/O=CHV/CN=${CHV_NODE_ID}" 2>/dev/null
        openssl x509 -req -in "${CHV_CONFIG_DIR}/certs/agent-client.csr" \
            -CA "${CHV_CONFIG_DIR}/certs/ca.crt" -CAkey "${CHV_CONFIG_DIR}/certs/ca.key" \
            -CAcreateserial -out "$agent_crt" \
            -days 825 -sha256 \
            -extfile "${ext_dir}/agent.ext" 2>/dev/null
        rm -f "${CHV_CONFIG_DIR}/certs/agent-client.csr"
        chmod 640 "$agent_key"
        chmod 644 "$agent_crt"
        chown root:"$CHV_USER" "$agent_key" "$agent_crt"
    fi
    rm -rf "$ext_dir"

    # Host-facing Web UI/API listener certificate (D7).
    if quick_edge_tls_enabled; then
        ensure_edge_cert
    fi
}

# quick_controlplane_port — port of the control plane HTTP/TLS listener from
# controlplane.toml (falling back to the effective default for this mode).
quick_controlplane_port() {
    local bind="" port=""
    if [ -f "${CHV_CONFIG_DIR}/controlplane.toml" ]; then
        bind="$(sed -n 's/^[[:space:]]*http_bind[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
            "${CHV_CONFIG_DIR}/controlplane.toml" 2>/dev/null | head -n1)"
    fi
    if [ -n "$bind" ]; then
        port="${bind##*:}"
    fi
    if [ -z "$port" ]; then
        if quick_edge_tls_enabled; then port=443; else port=8080; fi
    fi
    printf '%s' "$port"
}

# quick_controlplane_tls_host — URL host used for internal loopback checks.
# Prefer 127.0.0.1 when the certificate covers it (generated certs always do);
# otherwise use the first DNS/IP SAN so an operator-supplied public-CA cert
# verifies while curl still connects to loopback via --connect-to.
quick_controlplane_tls_host() {
    local leaf="${CHV_CONFIG_DIR}/certs/edge.crt" san host
    [ -s "$leaf" ] || { printf '127.0.0.1'; return 0; }
    san="$(openssl x509 -in "$leaf" -noout -ext subjectAltName 2>/dev/null || true)"
    if printf '%s' "$san" | grep -q 'IP Address:127\.0\.0\.1'; then
        printf '127.0.0.1'
        return 0
    fi
    host="$(printf '%s\n' "$san" | tr ',' '\n' \
        | sed -n 's/.*DNS:\([^,[:space:]]*\).*/\1/p' | head -n1)"
    if [ -n "$host" ]; then printf '%s' "$host"; return 0; fi
    host="$(printf '%s\n' "$san" | tr ',' '\n' \
        | sed -n 's/.*IP Address:\([^,[:space:]]*\).*/\1/p' | head -n1)"
    case "$host" in
        *:*) host="" ;;
    esac
    if [ -n "$host" ]; then printf '%s' "$host"; return 0; fi
    printf '127.0.0.1'
}

# quick_controlplane_url PATH — loopback URL for internal health/bootstrap
# checks (HTTPS under the default TLS listener, HTTP under explicit opt-out).
quick_controlplane_url() {
    local scheme=http host=127.0.0.1
    if quick_edge_tls_enabled; then
        scheme=https
        host="$(quick_controlplane_tls_host)"
    fi
    if [ "$host" = "127.0.0.1" ]; then
        printf '%s://127.0.0.1:%s%s' "$scheme" "$(quick_controlplane_port)" "$1"
    else
        printf '%s://%s:%s%s' "$scheme" "$host" "$(quick_controlplane_port)" "$1"
    fi
}

# quick_controlplane_curl ARGS... — curl against the control-plane listener.
# Under TLS the CHV CA is passed with --cacert (never -k): generated edge
# certs verify against /etc/chv/certs/ca.crt, self-signed operator certs are
# pinned directly, and public-CA operator certs use the system trust store.
# If the cert does not cover 127.0.0.1, connect to loopback while preserving
# the cert hostname in URL/SNI verification.
quick_controlplane_curl() {
    local -a args=(curl)
    if quick_edge_tls_enabled; then
        local ca="${CHV_CONFIG_DIR}/certs/ca.crt"
        local leaf="${CHV_CONFIG_DIR}/certs/edge.crt"
        local host
        host="$(quick_controlplane_tls_host)"
        if [ "$host" != "127.0.0.1" ]; then
            args+=(--connect-to "::127.0.0.1:$(quick_controlplane_port)")
        fi
        if [ -s "$ca" ] && [ -s "$leaf" ] \
            && openssl verify -CAfile "$ca" "$leaf" >/dev/null 2>&1; then
            args+=(--cacert "$ca")
        elif [ -s "$leaf" ]; then
            local subj issu
            subj="$(openssl x509 -in "$leaf" -noout -subject -nameopt RFC2253 2>/dev/null | sed 's/^subject=//')"
            issu="$(openssl x509 -in "$leaf" -noout -issuer -nameopt RFC2253 2>/dev/null | sed 's/^issuer=//')"
            if [ -n "$subj" ] && [ "$subj" = "$issu" ]; then
                args+=(--cacert "$leaf")
            fi
        fi
    fi
    args+=("$@")
    "${args[@]}"
}

# -----------------------------------------------------------------------------
# Configuration files (fresh installs only — a re-run never rewrites config;
# same key shapes as scripts/install.sh install_configs, package-layout paths)
# -----------------------------------------------------------------------------
write_configs() {
    info "Writing configuration files..."

    # Resolved and persisted before cert minting by main(); keep it stable.
    resolve_node_id

    JWT_SECRET=$(openssl rand -base64 32 | tr -d '=+/')

    local http_bind="0.0.0.0:8080"
    local tls_block=""
    if quick_edge_tls_enabled; then
        http_bind="0.0.0.0:443"
        tls_block="$(cat <<TLSEOF

# D7 default: the binary terminates TLS itself. The certificate is the
# host-facing edge certificate (CHV-CA-signed with localhost/127.0.0.1/
# hostname/local-IP SANs, or operator-supplied via INSTALL_CHV_TLS_CERT/KEY).
[http_tls]
server_cert_path = "${CHV_CONFIG_DIR}/certs/edge.crt"
server_key_path = "${CHV_CONFIG_DIR}/certs/edge.key"
TLSEOF
)"
    fi

    cat > "${CHV_CONFIG_DIR}/controlplane.toml" <<EOF
# Generated by scripts/quick-install.sh (CHV quick install, issue #482).
grpc_bind = "127.0.0.1:8443"
# Quick-path judgment: the binary serves the WebUI itself (#447) with no
# nginx edge, so its HTTP listener is the front door and must bind all
# interfaces. TLS is enabled by default (D7): [http_tls] below terminates
# HTTPS/WSS on :443; INSTALL_CHV_PLAINTEXT_HTTP=1 is the explicit, logged
# opt-out to plaintext :8080. Static assets are unauthenticated (login page);
# every API route keeps its auth.
http_bind = "${http_bind}"
# Dedicated Prometheus listener (unauthenticated, loopback). The HTTP listener
# above is the public edge; metrics stay off it and need no admin JWT.
metrics_bind = "127.0.0.1:9103"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "${JWT_SECRET}"
${tls_block}

[database]
url = "sqlite://${CHV_DB_PATH}"
migrations_dir = "${CHV_MIGRATIONS_DIR}"
max_connections = 4
min_connections = 1
acquire_timeout_secs = 5

# Native monitoring history (ADR-027). Disposable telemetry in a separate
# SQLite database: a missing/corrupt store degrades monitoring only, never VM
# lifecycle. Paths match the packaged layout on both the .deb/.rpm and tarball
# legs (#668).
[monitoring]
enabled = true
database_url = "sqlite://${CHV_DATA_DIR}/monitoring/monitoring.db"
migrations_dir = "${CHV_MONITORING_MIGRATIONS_DIR}"

[tls]
ca_cert_path = "${CHV_CONFIG_DIR}/certs/ca.crt"
ca_key_path = "${CHV_CONFIG_DIR}/certs/ca.key"
server_cert_path = "${CHV_CONFIG_DIR}/certs/server.crt"
server_key_path = "${CHV_CONFIG_DIR}/certs/server.key"
client_ca_path = "${CHV_CONFIG_DIR}/certs/ca.crt"

# Web UI static serving (#447, D3 target): the control plane serves the
# UI itself from its HTTP listener. This is the quick path's only UI
# surface — there is no nginx on this path.
[webui]
enabled = true
dir = "${CHV_UI_DIR}"
EOF
    chmod 640 "${CHV_CONFIG_DIR}/controlplane.toml"
    chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/controlplane.toml"

    cat > "${CHV_CONFIG_DIR}/agent.toml" <<EOF
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "${CHV_DATA_DIR}/agent"
log_level = "info"
control_plane_addr = "https://127.0.0.1:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "${CHV_DATA_DIR}/cache/agent-cache.json"
authority_mode = "core-managed"
core_store_path = "${CHV_DATA_DIR}/agent/core.db"
core_api_socket_path = "${CHV_RUN_DIR}/core/core-v1.sock"
core_archive_path = "${CHV_DATA_DIR}/agent/node-cache-v1.archive"
node_id = "${CHV_NODE_ID}"
metrics_bind = "127.0.0.1:9901"
storage_base_dir = "${CHV_DATA_DIR}/storage"
bootstrap_token_path = "${CHV_CONFIG_DIR}/bootstrap.token"
tls_cert_path = "/run/chv/agent/agent.crt"
tls_key_path = "/run/chv/agent/agent.key"
ca_cert_path = "${CHV_CONFIG_DIR}/certs/ca.crt"
console_bind = "127.0.0.1:8444"
jwt_secret = "${JWT_SECRET}"

# #376: preserve stord's path confinement across agent-supervisor
# respawns — mirrors stord.toml's path_allowlist below.
stord_path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]

# #385: respawn config fidelity — a respawned stord execs the operator's
# stord.toml below instead of a lossy generated config.
stord_config_path = "${CHV_CONFIG_DIR}/stord.toml"

# #504: nwd respawn config fidelity — same pass-through for nwd.
nwd_config_path = "${CHV_CONFIG_DIR}/nwd.toml"
EOF
    chmod 640 "${CHV_CONFIG_DIR}/agent.toml"
    chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/agent.toml"

    cat > "${CHV_CONFIG_DIR}/stord.toml" <<EOF
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "${CHV_DATA_DIR}/storage/localdisk"
log_level = "info"
# Dedicated Prometheus listener (unauthenticated, loopback).
metrics_bind = "127.0.0.1:9101"
path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]
device_allowlist = ["/dev/dm-*", "/dev/mapper/*"]
EOF
    chmod 640 "${CHV_CONFIG_DIR}/stord.toml"
    chown root:chv-stord "${CHV_CONFIG_DIR}/stord.toml"

    cat > "${CHV_CONFIG_DIR}/nwd.toml" <<EOF
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"
# Dedicated Prometheus listener (unauthenticated, loopback).
metrics_bind = "127.0.0.1:9102"
# Bridge topology is configured at runtime via gRPC topology specs from
# the control plane, not in this config file.
EOF
    chmod 640 "${CHV_CONFIG_DIR}/nwd.toml"
    chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/nwd.toml"
}

# -----------------------------------------------------------------------------
# Credential encryption key (#335 / #336 / report finding H-7) — same contract
# as install.sh and the package postinst: a 0600 key file plus a pointer-only
# env compatibility shim. Mint once, NEVER regenerate; migrate a legacy
# CHV_ENCRYPTION_KEY=... env file by copying the value verbatim.
# -----------------------------------------------------------------------------

# Install a freshly minted key without clobbering a concurrent install: write a
# complete temp file (0600) and hard-link it into place. link(2) fails with
# EEXIST if another installer won the race, so the loser reads the winner's
# complete key instead of replacing it with a different one.
_chv_install_key_exclusive() {
    local key_file="$1" key="$2" tmp dir
    dir="${key_file%/*}"
    [ "$dir" != "$key_file" ] || dir="."
    # Sweep stale temps from an install killed between mktemp and link. Only
    # old files are removed so a concurrent live install's temp is untouched.
    find "$dir" -maxdepth 1 -type f -name 'encryption.key.tmp.*' -mmin +60 \
        -delete 2>/dev/null || true
    if ! tmp="$(mktemp "${key_file}.tmp.XXXXXX" 2>/dev/null)"; then
        fatal "failed to create a temporary credential encryption key file next to ${key_file}"
    fi
    if ! (
        umask 077
        printf '%s\n' "$key" > "$tmp"
    ); then
        rm -f "$tmp"
        fatal "failed to write the credential encryption key"
    fi
    if ln "$tmp" "$key_file" 2>/dev/null; then
        rm -f "$tmp"
        return 0
    fi
    rm -f "$tmp"
    if grep -qE '^[[:space:]]*[0-9a-fA-F]{64}[[:space:]]*$' "$key_file" 2>/dev/null; then
        info "Preserving credential encryption key file created by a concurrent install."
        return 0
    fi
    fatal "failed to install the credential encryption key at ${key_file} without overwriting an existing file; re-run the installer"
}

create_encryption_env() {
    local key_file="${CHV_CONFIG_DIR}/encryption.key"
    local env_file="${CHV_CONFIG_DIR}/encryption.env"
    if [ -f "$key_file" ]; then
        if grep -qE '^[[:space:]]*[0-9a-fA-F]{64}[[:space:]]*$' "$key_file"; then
            info "Preserving existing credential encryption key file."
        else
            warn "Existing ${key_file} is empty or malformed;"
            warn "S3 credentials will be rejected (fail-closed) until it is fixed."
        fi
    elif [ -f "$env_file" ]; then
        local legacy_key
        legacy_key="$(sed -n 's/^CHV_ENCRYPTION_KEY=\([0-9a-fA-F]\{64\}\)$/\1/p' \
            "$env_file" 2>/dev/null | head -n 1)"
        if [ -n "$legacy_key" ]; then
            info "Migrating existing credential encryption key to ${key_file}..."
            _chv_install_key_exclusive "$key_file" "$legacy_key"
        else
            warn "Existing ${env_file} is empty or malformed;"
            warn "S3 credentials will be rejected (fail-closed) until it is fixed."
            chmod 0600 "$env_file" 2>/dev/null || true
            return 0
        fi
    elif [ -n "${CHV_ENCRYPTION_KEY:-}" ]; then
        # Do not mint when an environment key is present but malformed: that
        # would silently re-key credentials encrypted under the original key.
        # The value is not copied to a key file; the daemon may still derive a
        # cipher from it (or reject credential writes), so old ciphertext stays
        # unreadable unless this is the key that wrote it.
        if ! printf '%s' "$CHV_ENCRYPTION_KEY" | grep -qE '^[0-9a-fA-F]{64}$'; then
            warn "CHV_ENCRYPTION_KEY is set but is not a 64-hex-char key;"
            warn "refusing to mint a new key, and the value is not written to"
            warn "${key_file}. The daemon may keep using the environment value"
            warn "(or reject credential writes), and stored credentials stay unreadable"
            warn "unless this is the key they were encrypted with. Supply the correct"
            warn "64-hex key, or unset CHV_ENCRYPTION_KEY for a genuinely new install."
            return 0
        fi
        info "Importing credential encryption key from CHV_ENCRYPTION_KEY..."
        _chv_install_key_exclusive "$key_file" "$CHV_ENCRYPTION_KEY"
    else
        info "Generating credential encryption key..."
        local key
        key=$(openssl rand -hex 32 2>/dev/null || true)
        if ! printf '%s' "$key" | grep -qE '^[0-9a-f]{64}$'; then
            fatal "failed to generate the credential encryption key (openssl rand -hex 32); refusing to write an empty key — S3 credentials would be rejected with no warning"
        fi
        _chv_install_key_exclusive "$key_file" "$key"
    fi
    chmod 0600 "$key_file"
    chown "$CHV_USER:$CHV_USER" "$key_file" 2>/dev/null || true
    (
        umask 077
        printf 'CHV_ENCRYPTION_KEY_FILE=%s\n' "$key_file" > "$env_file"
    )
    chmod 0600 "$env_file"
}

# configure_webui_env — /etc/chv/webui.env is loaded by the optional
# EnvironmentFile in chv-controlplane.service. Under TLS it pins
# CHV_COOKIE_SECURE=1 so session/hint cookies carry Secure; when the effective
# config is plaintext HTTP the installer-managed file is removed so cookies
# are not forced Secure over HTTP.
configure_webui_env() {
    local env_file="${CHV_CONFIG_DIR}/webui.env"
    if quick_edge_tls_enabled; then
        if ! { [ -f "$env_file" ] && grep -qx 'CHV_COOKIE_SECURE=1' "$env_file"; }; then
            (
                umask 027
                printf 'CHV_COOKIE_SECURE=1\n' > "$env_file"
            )
        fi
        chmod 0640 "$env_file"
        chown root:"$CHV_USER" "$env_file" 2>/dev/null || true
    else
        rm -f "$env_file"
    fi
}

# Run sqlite3 as the CHV service user — install.sh's proven shape for
# touching the live WAL database. A root-run sqlite3 leaves root-owned
# -wal/-shm files behind, and the controlplane (running as chv) then fails
# on them; the chown-repair-afterwards alternative is silently skippable
# on a data-integrity path. sudo -u first (install.sh's exact idiom);
# runuser (util-linux, present wherever systemctl is) when sudo is not
# installed.
chv_sqlite() {
    if cmd_exists sudo; then
        sudo -u "$CHV_USER" sqlite3 "$@"
    else
        runuser -u "$CHV_USER" -- sqlite3 "$@"
    fi
}

# Run sqlite3 against the control-plane database with chv-controlplane
# stopped, then bring the service back up.
#
# The sqlite3 CLI checkpoints and unlinks controlplane.db-wal/-shm when it is
# the last connection to close. When the control plane is already running, its
# pooled connections keep the now-unlinked WAL inode: every write the API
# acknowledges after that point is lost when the process exits. That is the
# clean-install defect in v0.3.0/v0.4.0-rc.1/rc.2 (#722), and the quick
# installer kept the same shape through v0.4.0-rc.3 because it seeds the admin
# after start_services.
#
# A second writer is only safe while the service is not running. Restarting
# afterwards reopens the database on the current path, so subsequent API
# writes land in a live WAL again.
chv_sqlite_offline() {
    local was_active=0 rc=0 attempt=1
    if systemctl is-active --quiet chv-controlplane 2>/dev/null; then
        was_active=1
        if ! systemctl stop chv-controlplane >/dev/null 2>&1; then
            warn "Failed to stop chv-controlplane before an offline database write."
            return 1
        fi
    fi

    chv_sqlite "$@" || rc=$?

    if [ "$was_active" -eq 1 ]; then
        if ! systemctl start chv-controlplane >/dev/null 2>&1; then
            warn "Failed to restart chv-controlplane after an offline database write."
            rc=1
        elif cmd_exists curl; then
            while [ $attempt -le 30 ]; do
                quick_controlplane_curl -sf "$(quick_controlplane_url /health)" &>/dev/null && break
                sleep 1
                attempt=$((attempt + 1))
            done
            if [ $attempt -gt 30 ]; then
                warn "chv-controlplane did not become healthy after an offline database write."
                rc=1
            fi
        fi
    fi

    return "$rc"
}

# Verify (and if necessary repair) ownership of the control-plane database and
# its WAL/SHM sidecars. Root-owned sidecars make the service fail; never leave
# them behind (#669).
ensure_chv_db_ownership() {
    local db_file owner
    for db_file in "$CHV_DB_PATH" "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm"; do
        [ -e "$db_file" ] || continue
        chown "$CHV_USER:$CHV_USER" "$db_file" 2>/dev/null || true
        owner="$(stat -c '%U' "$db_file" 2>/dev/null || echo unknown)"
        if [ "$owner" != "$CHV_USER" ]; then
            fatal "Database file ${db_file} is owned by '${owner}', not '${CHV_USER}'; refusing to continue with a root-owned SQLite WAL artifact."
        fi
    done
}

# -----------------------------------------------------------------------------
# Bootstrap token (fresh installs only; the file is the agent's enrollment
# secret, the control plane learns its hash via the loopback-only
# /internal/bootstrap-token route — #547 first-run flow)
# -----------------------------------------------------------------------------
create_bootstrap_token() {
    info "Creating bootstrap token..."
    BOOTSTRAP_TOKEN=$(openssl rand -hex 32)
    printf '%s' "$BOOTSTRAP_TOKEN" > "${CHV_CONFIG_DIR}/bootstrap.token"
    chmod 640 "${CHV_CONFIG_DIR}/bootstrap.token"
    chown root:"$CHV_USER" "${CHV_CONFIG_DIR}/bootstrap.token"
}

seed_bootstrap_token() {
    info "Seeding bootstrap token via the control plane API..."
    local seed_response
    # Pipe the one-time token body on stdin: never put it in curl's argv.
    seed_response=$(printf '{"token": "%s", "description": "CHV quick install", "one_time_use": true}' \
        "$BOOTSTRAP_TOKEN" \
        | quick_controlplane_curl -sf -X POST "$(quick_controlplane_url /internal/bootstrap-token)" \
            -H "Content-Type: application/json" \
            --data-binary @- 2>/dev/null) || true

    if echo "$seed_response" | grep -q '"status":"ok"'; then
        info "Bootstrap token seeded via API successfully."
        return
    fi

    # Fallback for controlplane builds without the /internal/bootstrap-token
    # route (it landed in v0.2.0; a pinned older release hits this). Same
    # shape as install.sh's fallback: sqlite3 insert of the sha256 hash RUN
    # AS THE CHV USER (see chv_sqlite — the live WAL database must never be
    # written as root), then restart. Disclosed residual, inherited from
    # install.sh's shape: if the insert fails under set -e, the controlplane
    # is left stopped between the stop above and the restart below — it
    # fails loudly (never half-installs silently), and only pre-v0.2.0 pins
    # can reach this branch.
    warn "API seeding failed (response: ${seed_response:-empty}), falling back to sqlite3 CLI..."
    if ! cmd_exists sqlite3; then
        fatal "sqlite3 is required to seed the bootstrap token. Install sqlite3 and re-run."
    fi
    systemctl stop chv-controlplane
    sleep 1

    local token_hash expires
    token_hash=$(printf '%s' "$BOOTSTRAP_TOKEN" | sha256sum | awk '{print $1}')
    expires=$(date -u -d "+1 hour" '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null \
              || date -u -v+1H '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null \
              || echo "")
    # Interpolated SQL (not install.sh's `?` + extra-args idiom — the
    # sqlite3 CLI does not bind extra arguments to placeholders and rejects
    # that shape; see the PR body's drift flag). Injection-safe by
    # construction, verified fail-closed: token_hash is sha256sum output,
    # expires is a fixed-format timestamp or empty.
    if ! printf '%s' "$token_hash" | grep -qE '^[0-9a-f]{64}$'; then
        fatal "bootstrap token hash is malformed (expected 64 hex chars); refusing to seed."
    fi
    chv_sqlite "${CHV_DB_PATH}" \
        "INSERT OR REPLACE INTO bootstrap_tokens
         (token_hash, description, one_time_use, used_at, expires_at, created_at, updated_at)
         VALUES ('${token_hash}', 'CHV quick install', 1, NULL,
                 NULLIF('${expires}', ''),
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                 strftime('%Y-%m-%dT%H:%M:%SZ','now'));"
    local seeded
    seeded=$(chv_sqlite "${CHV_DB_PATH}" \
        "SELECT COUNT(*) FROM bootstrap_tokens WHERE token_hash='${token_hash}';" 2>/dev/null || echo "0")
    if [ "${seeded}" -lt 1 ] 2>/dev/null; then
        fatal "Failed to seed bootstrap token in ${CHV_DB_PATH}."
    fi

    info "Restarting control plane..."
    systemctl start chv-controlplane
    wait_for_controlplane_health
}

# -----------------------------------------------------------------------------
# Bootstrap admin user (fresh installs only; same contract as install.sh
# seed_admin_user: random password, bcrypt cost 12, must_change_password=1,
# plaintext printed once and stored 0600 root-only)
# -----------------------------------------------------------------------------
seed_admin_user() {
    local pw_file="${CHV_CONFIG_DIR}/initial_admin_password"

    info "Seeding bootstrap admin user..."

    if ! cmd_exists sqlite3; then
        fatal "sqlite3 not available — cannot seed admin user. Install the sqlite3 package and re-run."
    fi

    # Idempotency guard: if the admin user already exists, do nothing. Both
    # the read and the write run as the service user with the control plane
    # stopped (chv_sqlite_offline), so SQLite never leaves root-owned WAL
    # sidecars (#669) and never unlinks the WAL the running service still has
    # open (#722).
    #
    # Do not discard the helper's exit status. If the read cannot run, or the
    # service does not come back afterwards, fail loudly instead of carrying
    # on with the control plane down and reporting a successful install.
    local admin_count=""
    if [ -f "${CHV_DB_PATH}" ]; then
        if ! admin_count="$(chv_sqlite_offline "${CHV_DB_PATH}" "SELECT COUNT(*) FROM users WHERE username = 'admin';")"; then
            fatal "Failed to read the admin row from ${CHV_DB_PATH} (control plane did not come back cleanly)."
        fi
        if [ "$admin_count" = "1" ]; then
            info "Admin user already exists — skipping seed."
            return 0
        fi
    fi

    local plaintext_pw
    plaintext_pw=$(openssl rand -base64 18 | tr -d '\n' | tr '+/' '-_')
    if [ -z "$plaintext_pw" ]; then
        fatal "Failed to generate random password (openssl rand failed)."
    fi

    local hashed_pw=""
    if python3 -c 'import bcrypt' 2>/dev/null; then
        hashed_pw=$(printf '%s\n' "$plaintext_pw" | python3 -c '
import bcrypt, sys
pw = sys.stdin.buffer.readline().rstrip(b"\n")
print(bcrypt.hashpw(pw, bcrypt.gensalt(rounds=12)).decode("utf-8"))
')
    elif cmd_exists htpasswd; then
        # htpasswd emits '$2y$' which bcrypt verifiers accept identically to '$2b$'.
        # Password goes over stdin (-i), never the process argv.
        hashed_pw=$(printf '%s\n' "$plaintext_pw" | htpasswd -niBC 12 admin | sed 's/^admin://')
    else
        fatal "Neither python3-bcrypt nor htpasswd available — cannot bcrypt the admin password. Install one of: 'pip3 install bcrypt' or 'apt install apache2-utils' (Debian/Ubuntu) / 'dnf install httpd-tools' (RHEL/Fedora), then re-run."
    fi

    if [ -z "$hashed_pw" ]; then
        fatal "Bcrypt produced empty hash — refusing to seed admin user."
    fi

    local admin_user_id="00000000-0000-0000-0000-000000000001"

    if ! chv_sqlite_offline "${CHV_DB_PATH}" <<SQL
INSERT INTO users (user_id, username, password_hash, role, display_name, must_change_password, created_at, updated_at)
VALUES ('${admin_user_id}', 'admin', '${hashed_pw}', 'admin', 'Administrator', 1,
        strftime('%Y-%m-%dT%H:%M:%SZ','now'),
        strftime('%Y-%m-%dT%H:%M:%SZ','now'));
SQL
    then
        fatal "Failed to insert bootstrap admin row into ${CHV_DB_PATH}."
    fi
    ensure_chv_db_ownership

    install -m 0600 -o root -g root /dev/null "$pw_file"
    printf '%s\n' "$plaintext_pw" > "$pw_file"
    chmod 0600 "$pw_file"

    cat <<BANNER

================================================================================
  CHV Bootstrap Admin Credentials
================================================================================
  Username:      admin
  Password:      ${plaintext_pw}
  Stored at:     ${pw_file} (mode 0600, root only)
  Rotation:      Required on first login (must_change_password=1).

  RECORD THIS PASSWORD NOW. It will not be displayed again.
================================================================================

BANNER
}

# -----------------------------------------------------------------------------
# Service start / enrollment
# -----------------------------------------------------------------------------
wait_for_controlplane_health() {
    info "Waiting for control plane to apply database migrations (up to 60s)..."
    local attempt=1
    while [ $attempt -le 60 ]; do
        if quick_controlplane_curl -sf "$(quick_controlplane_url /health)" &>/dev/null; then
            info "Control plane API is up (migrations applied)."
            return 0
        fi
        sleep 1
        attempt=$((attempt + 1))
    done
    fatal "Control plane did not become healthy within 60s. Check: journalctl -u chv-controlplane -n 50"
}

# Wait for the external stord/nwd sockets before starting the agent. The
# agent's supervisor spawns its own stord/nwd when theirs is not listening
# yet; those duplicates then fail to bind the metrics ports. On a fresh
# install the admin seeding delay hides the gap. On a re-run the restart and
# the agent start are adjacent, so the race is reachable. A timeout is a
# warning, not a fatal: the units are up and the agent retries.
wait_for_daemon_sockets() {
    local attempt=1
    while [ "$attempt" -le 30 ]; do
        if [ -S /run/chv/stord/api.sock ] && [ -S /run/chv/nwd/api.sock ]; then
            return 0
        fi
        sleep 1
        attempt=$((attempt + 1))
    done
    warn "stord/nwd sockets did not appear within 30s; starting the agent anyway."
}

# True when the agent cache records a completed enrollment and the durable
# certificate, key, and CA it references are present. A non-fresh run must
# preserve this identity: the documented upgrade path is "re-run this
# script", and the one-time bootstrap token was consumed by the first
# enrollment, so deleting the cache would leave the agent unable to
# re-enroll (it would keep the pre-enrollment bootstrap certificate and
# every publish would be rejected). Only a missing/incomplete cache or
# missing certs trigger a fresh token below.
agent_identity_usable() {
    local cache="${CHV_DATA_DIR}/cache/agent-cache.json"
    local cert key ca
    [ -s "$cache" ] || return 1
    grep -Eq '"enrollment_complete"[[:space:]]*:[[:space:]]*true' "$cache" || return 1
    cert=$(sed -n 's/.*"certificate_path"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$cache")
    key=$(sed -n 's/.*"private_key_path"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$cache")
    ca=$(sed -n 's/.*"ca_path"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$cache")
    [ -n "$cert" ] && [ -f "$cert" ] || return 1
    [ -n "$key" ] && [ -f "$key" ] || return 1
    [ -n "$ca" ] && [ -f "$ca" ] || return 1
}

start_services() {
    info "Enabling and starting CHV services..."

    # Monitoring store parent (ADR-027): the control plane runs as ${CHV_USER}
    # and must be able to create/write monitoring.db plus its WAL sidecars.
    # This is required for both package and tarball legs (#668).
    install -d -m 0750 -o "$CHV_USER" -g "$CHV_USER" "${CHV_DATA_DIR}/monitoring"

    systemctl enable chv-controlplane
    if [ "$FRESH_INSTALL" = "1" ]; then
        systemctl start chv-controlplane
    else
        systemctl restart chv-controlplane 2>/dev/null || systemctl start chv-controlplane
    fi
    wait_for_controlplane_health

    if [ "$FRESH_INSTALL" = "1" ]; then
        seed_bootstrap_token
        # A fresh install mints a new node_id, JWT secret, and bootstrap
        # token. Drop any legacy cache so the agent cannot resume an
        # identity that belongs to the replaced configuration.
        rm -f "${CHV_DATA_DIR}/cache/agent-cache.json"
    elif agent_identity_usable; then
        info "Existing install: enrolled agent identity preserved (config and token unchanged)."
    else
        # The cached identity is absent, incomplete, or its durable certs are
        # gone. Starting the agent with that cache would either make it exit
        # on missing TLS credentials or re-enroll with the one-time token the
        # first enrollment already consumed. Clear it and mint a fresh token
        # so the documented "re-run this script" upgrade path re-enrolls.
        info "Existing install: no usable enrolled agent identity; re-enrolling."
        rm -f "${CHV_DATA_DIR}/cache/agent-cache.json"
        create_bootstrap_token
        seed_bootstrap_token
    fi

    # Storage ownership contract (matches the .deb postinst, #323):
    # storage dirs chv:chv-stord 0770.
    if [ -d "${CHV_DATA_DIR}/storage" ]; then
        chown -R "$CHV_USER:chv-stord" "${CHV_DATA_DIR}/storage" 2>/dev/null || true
        chmod 770 "${CHV_DATA_DIR}/storage" "${CHV_DATA_DIR}/storage/localdisk" "${CHV_DATA_DIR}/storage/lvm" 2>/dev/null || true
    fi
    mkdir -p "${CHV_DATA_DIR}/agent/vms" 2>/dev/null || true
    chown "$CHV_USER:$CHV_USER" "${CHV_DATA_DIR}/agent" 2>/dev/null || true
    chown -R "$CHV_USER:chv-stord" "${CHV_DATA_DIR}/agent/vms" 2>/dev/null || true
    chmod 700 "${CHV_DATA_DIR}/agent" 2>/dev/null || true
    chmod 775 "${CHV_DATA_DIR}/agent/vms" 2>/dev/null || true

    systemctl enable chv-stord chv-nwd chv-agent
    if [ "$FRESH_INSTALL" = "1" ]; then
        systemctl start chv-stord chv-nwd
        wait_for_daemon_sockets
    fi
    # A re-run restarts the agent in start_agent. Since rc.6, the agent's
    # RuntimeDirectory is chv/agent, so that stop no longer removes
    # /run/chv; the ordering is kept so the new process reads the certs
    # staged below and the supervisor never races a missing socket.

    if [ ! -e /dev/kvm ]; then
        warn "/dev/kvm is not present (no KVM, or a container without device passthrough)."
        warn "The agent will enroll, but VMs cannot run on this host."
    fi
}

# Start the local agent only after the bootstrap admin is seeded.
#
# The agent makes a single enrollment attempt at startup and does not retry
# it (cmd/chv-agent/src/main.rs). seed_admin_user runs direct SQLite writes
# with the control plane stopped (chv_sqlite_offline, #722). If the agent is
# already running, that stop lands inside its enrollment window: the RPC
# fails with a transport error, the agent keeps its pre-enrollment
# certificate plus the configured node id, and every subsequent publish is
# rejected as an impersonation attempt. The install then completes with no
# enrolled node — the rc.4 quick-install defect.
# scripts/install.sh avoids the same window with a fixed 5 s grace; starting
# the agent after the offline writes removes the race instead of narrowing
# it.
start_agent() {
    if [ "$FRESH_INSTALL" = "1" ]; then
        info "Starting the local agent..."
    else
        info "Restarting the local agent..."
        # Stop first so the new process reads the certs staged below. Since
        # rc.6, RuntimeDirectory is chv/agent, so this stop no longer
        # removes /run/chv; the stord/nwd restart is kept so their sockets
        # exist before the agent's supervisor looks for them (and is
        # harmless when they already survive).
        systemctl stop chv-agent 2>/dev/null || true
        systemctl restart chv-stord chv-nwd 2>/dev/null \
            || systemctl start chv-stord chv-nwd
        wait_for_daemon_sockets
    fi

    # Pre-place the agent client cert so mTLS works on the first attempt.
    # /run is tmpfs, so this also restores the certs after a reboot.
    mkdir -p /run/chv/agent
    cp "${CHV_CONFIG_DIR}/certs/agent-client.crt" /run/chv/agent/agent.crt
    cp "${CHV_CONFIG_DIR}/certs/agent-client.key" /run/chv/agent/agent.key
    cp "${CHV_CONFIG_DIR}/certs/ca.crt" /run/chv/agent/ca.crt
    chown "$CHV_USER":"$CHV_USER" /run/chv/agent/agent.crt /run/chv/agent/agent.key /run/chv/agent/ca.crt
    chmod 640 /run/chv/agent/agent.key

    systemctl start chv-agent
}

# Best-effort bounded wait for the local agent's enrollment. Read-only
# sqlite polling avoids the admin-auth/must_change_password dance install.sh
# needs for its API-based TenantReady wait. A timeout is a LOUD warning, not
# a fatal: the install itself is complete and the state is observable.
#
# Query a snapshot copy, never the live database: a second sqlite3 process
# opening the live WAL while the control plane serves can checkpoint/unlink
# it (#722). The copy is best-effort and may occasionally be torn; a failed
# read just counts as "not enrolled yet" and is retried.
wait_for_enrollment() {
    if ! cmd_exists sqlite3 || [ ! -f "${CHV_DB_PATH}" ]; then
        info "Enrollment check skipped (sqlite3 or database not available)."
        return 0
    fi
    info "Waiting for the local agent to enroll (up to 90s)..."
    local attempt=1 enrolled copy
    while [ $attempt -le 90 ]; do
        copy="$(mktemp -d /tmp/chv-quick-db.XXXXXX 2>/dev/null || true)"
        enrolled=0
        if [ -n "${copy:-}" ]; then
            cp -a "${CHV_DB_PATH}" "${copy}/controlplane.db" 2>/dev/null || true
            cp -a "${CHV_DB_PATH}-wal" "${copy}/controlplane.db-wal" 2>/dev/null || true
            cp -a "${CHV_DB_PATH}-shm" "${copy}/controlplane.db-shm" 2>/dev/null || true
            enrolled=$(sqlite3 -cmd '.timeout 5000' "${copy}/controlplane.db" \
                "SELECT COUNT(*) FROM nodes WHERE enrolled_at IS NOT NULL;" 2>/dev/null || echo "0")
            rm -rf "$copy"
        fi
        if [ "${enrolled}" -ge 1 ] 2>/dev/null; then
            info "Local agent enrolled."
            return 0
        fi
        sleep 1
        attempt=$((attempt + 1))
    done
    warn "The local agent did not enroll within 90s. The install is complete,"
    warn "but enrollment is still pending — check:"
    warn "  journalctl -u chv-agent -n 50"
    warn "  journalctl -u chv-controlplane -n 50"
    return 0
}

get_local_ip() {
    hostname -I 2>/dev/null | awk '{print $1}' || echo "127.0.0.1"
}

print_success() {
    local local_ip
    local_ip=$(get_local_ip)

    cat <<EOF

===============================================
  CHV Quick Install Complete (v${VERSION})
===============================================

  Web UI:         $(if quick_edge_tls_enabled; then printf 'https'; else printf 'http'; fi)://${local_ip}:$(quick_controlplane_port)/
                  (served by the control plane binary itself — no nginx;
                   $(if quick_edge_tls_enabled; then printf 'TLS on :443 via [http_tls] (CHV-CA or operator cert at %s/certs/edge.crt;\n                   HSTS + Secure cookies enabled)' "$CHV_CONFIG_DIR"; else printf 'PLAINTEXT HTTP on :8080 via INSTALL_CHV_PLAINTEXT_HTTP=1 — INSECURE'; fi)

  Admin login:    admin / (see ${CHV_CONFIG_DIR}/initial_admin_password)
                  The bootstrap password is in that file (mode 0600, root),
                  printed once above, and must be rotated on first login.

  Bootstrap token (agent enrollment): ${CHV_CONFIG_DIR}/bootstrap.token

  Services:
    systemctl status chv-controlplane chv-agent chv-stord chv-nwd

  Logs:
    journalctl -u chv-controlplane -f
    journalctl -u chv-agent -f

  NOTE — serial console: the BFF serves /ws/vms/... same-origin, but the
  managed relay stays disabled until hardened console-ticket signing keys are
  manually provisioned and the owning agent advertises console.rpc-v1. This
  installer does NOT generate or configure those keys and installs no nginx
  edge: create a CP-only Ed25519 private key and set
  [secrets] console_ticket_signing_key_path in controlplane.toml, copy the
  matching public key to each agent and set console_ticket_verify_key_path in
  agent.toml, then restart both services (see docs/OPERATIONS.md "Console and
  boot-log ticket signing keys"). Keep console_bind on loopback
  127.0.0.1:8444 and never expose :8444. Legacy direct mode requires explicit
  default-off console_legacy_direct_enabled = true opt-in and is discouraged.
  See docs/DEPLOYMENT.md for the managed-console prerequisites.

  NOTE — qualification: this path is [CONTAINER-VERIFIED] (the rc.12
  fresh-host lane passed the quick-install leg; the default TLS edge is
  asserted by the fresh-host qualification lane).
  The qualified production deployment path remains scripts/install.sh
  (see docs/DEPLOYMENT.md).

  Upgrade:    re-run this script (config and data are preserved).
  Uninstall:  sudo scripts/quick-install.sh --uninstall          (keeps data)
              sudo scripts/quick-install.sh --uninstall --purge  (removes all)
              (when curl-piping: append -- --uninstall to the bash -s call)

===============================================

EOF
}

# -----------------------------------------------------------------------------
# Uninstall (software removed, data preserved by default — mirrors
# docs/install/uninstall.md; --purge also removes data and config)
# -----------------------------------------------------------------------------
# VMMs are children of chv-agent but outlive it by design (the unit uses
# KillMode=process so a restart adopts them). Uninstall is final: stop any
# CHV-owned cloud-hypervisor too, or removal leaves orphaned guests, tap
# interfaces and nftables state behind. Match the truncated comm
# (TASK_COMM_LEN) plus the CHV VM api-socket path so an unrelated
# cloud-hypervisor on the host is never signalled. The path is the
# chv-config state-dir default (/var/lib/chv/agent/vms/); a custom
# CHV_DATA_DIR would need this matcher updated in lockstep.
terminate_chv_vmms() {
    local pids remaining attempt
    mapfile -t pids < <(ps -eo pid=,comm=,args= | awk '
        ($2 == "cloud-hyperviso" || $2 == "cloud-hypervisor") &&
        $0 ~ /\/var\/lib\/chv\/agent\/vms\// { print $1 }' | sort -u)
    if [ "${#pids[@]}" -eq 0 ]; then
        return 0
    fi
    warn "Terminating ${#pids[@]} running VM process(es) before removal: ${pids[*]}"
    kill -TERM "${pids[@]}" 2>/dev/null || true
    for attempt in {1..10}; do
        # `|| true`: ps/awk can fail transiently and this script runs with
        # `set -euo pipefail`; a failed probe must mean "nothing listed",
        # not abort the uninstall before the force-kill fallback.
        remaining=$(ps -eo pid=,comm=,args= 2>/dev/null | awk '
            ($2 == "cloud-hyperviso" || $2 == "cloud-hypervisor") &&
            $0 ~ /\/var\/lib\/chv\/agent\/vms\// { print $1 }' || true)
        if [ -z "$remaining" ]; then
            return 0
        fi
        sleep 1
    done
    # Word-split on purpose: the list is PIDs only.
    warn "Forcing VM processes to exit: ${remaining//$'\n'/ }"
    kill -KILL $remaining 2>/dev/null || true
}

# CHV-owned host network state does not live under /var/lib/chv: nwd
# materializes a bridge, a netns and an nft table per network (plus tap
# slaves). Uninstall never asks nwd to tear those down, so without this they
# outlive even `--uninstall --purge` (field-plan section 6.9: network residue
# that survives documented cleanup is blocker-class). Derive ids from the
# deployment database when readable AND from CHV-owned nft tables / netns
# names, so a network whose row is gone is still cleaned. Best-effort.
chv_bridge_name_for_network() {
    local id="$1"
    if [ "$id" = "default" ]; then
        printf 'chvbr0'
        return 0
    fi
    local candidate="br-${id}"
    if [ "${#candidate}" -le 15 ]; then
        printf '%s' "$candidate"
        return 0
    fi
    # Same FNV-1a name as chv_common::bridge_name_for_network: the kernel
    # device name is capped at 15 chars, so long ids keep an 8-char prefix and
    # a 4-hex hash.
    local h=$((0x811c9dc5)) prefix="${id:0:8}" i=0 b
    while [ "$i" -lt "${#id}" ]; do
        b=$(printf '%d' "'${id:$i:1}")
        h=$(( ((h * 0x01000193) & 0xffffffff) ^ b ))
        i=$((i + 1))
    done
    printf 'br-%s%04x' "$prefix" "$((h & 0xffff))"
}

chv_network_ids() {
    {
        if cmd_exists sqlite3 && [ -f "${CHV_DB_PATH}" ]; then
            # Read as the service user: a root sqlite3 open can leave
            # root-owned -wal/-shm sidecars that the chv user then cannot use
            # (issue #669). Fall back to plain sqlite3 only when the user or
            # sudo/runuser is gone (nothing will restart as chv then).
            if id -u "$CHV_USER" >/dev/null 2>&1 \
                && { cmd_exists runuser || cmd_exists sudo; }; then
                chv_sqlite "${CHV_DB_PATH}" \
                    "SELECT network_id FROM network_desired_state;" 2>/dev/null || true
                chv_sqlite "${CHV_DB_PATH}" \
                    "SELECT network_id FROM networks;" 2>/dev/null || true
            else
                sqlite3 "${CHV_DB_PATH}" \
                    "SELECT network_id FROM network_desired_state;" 2>/dev/null || true
                sqlite3 "${CHV_DB_PATH}" \
                    "SELECT network_id FROM networks;" 2>/dev/null || true
                # A root sqlite3 open can leave root-owned WAL sidecars.
                chown "$CHV_USER:$CHV_USER" \
                    "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm" 2>/dev/null || true
            fi
        fi
        if cmd_exists nft; then
            nft list tables 2>/dev/null \
                | sed -n 's/^table inet chv-\([A-Za-z0-9_.-][A-Za-z0-9_.-]*\)$/\1/p' || true
        fi
        if cmd_exists ip; then
            # A netns name alone is weaker evidence than a CHV nft table or
            # database row, so only the literal `default` network and legacy
            # hex ids are treated as ours from this source; custom ids come
            # from the two sources above. This keeps an unrelated `ns-<name>`
            # from being deleted.
            ip netns list 2>/dev/null \
                | awk '{print $1}' \
                | sed -n 's/^ns-\([0-9a-f][0-9a-f]*\|default\)$/\1/p' || true
        fi
    } | awk '/^[A-Za-z0-9_.-]+$/' | sort -u || true
}

chv_network_cidr() {
    # Best-effort recovery of a network's CIDR from the control-plane
    # database. It lets removal delete the current `! -d <cidr>` NAT form
    # when the bridge is already gone and no surviving rule names it.
    local net_id="$1" net_cidr=""
    if cmd_exists sqlite3 && [ -f "${CHV_DB_PATH}" ]; then
        if id -u "$CHV_USER" >/dev/null 2>&1 \
            && { cmd_exists runuser || cmd_exists sudo; }; then
            net_cidr="$(chv_sqlite "${CHV_DB_PATH}" \
                "SELECT cidr FROM network_desired_state WHERE network_id = '$net_id';" 2>/dev/null || true)"
        else
            net_cidr="$(sqlite3 "${CHV_DB_PATH}" \
                "SELECT cidr FROM network_desired_state WHERE network_id = '$net_id';" 2>/dev/null || true)"
            chown "$CHV_USER:$CHV_USER" \
                "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm" 2>/dev/null || true
        fi
    fi
    printf '%s\n' "$net_cidr" \
        | awk 'NF { print $1; exit }' \
        | grep -E '^[0-9a-fA-F:.]+/[0-9]{1,3}$' || true
}

# Remove one CHV bridge plus the host state that would recreate or outlive it:
# its CHV tap slaves, the exact CHV MASQUERADE rules (live and persisted), and
# the networkd/ifupdown drop-in. Never touches other slaves or other bridges:
# the uplink enslaved to chvbr0 must survive, and the persisted-rule match is
# exact.
remove_chv_bridge_and_nat() {
    local bridge="$1" hint="${2:-}" cidr cidrs tap f rules_file
    rules_file="${CHV_IPTABLES_RULES_V4:-${CHV_HOST_ETC}/iptables/rules.v4}"
    if cmd_exists ip; then
        # The kernel route carries the network CIDR without re-deriving it
        # from the address/prefix. `|| true`: ip exits 1 when the bridge is
        # already gone, and these scripts run with pipefail.
        cidr="$(ip -o -4 route show dev "$bridge" proto kernel scope link 2>/dev/null \
            | awk '{print $1; exit}' || true)"
        for tap in $(ip -o link show master "$bridge" 2>/dev/null \
            | awk -F': ' '{print $2}' | cut -d@ -f1 \
            | grep '^tap-[0-9a-f]\{8\}$' || true); do
            ip link del dev "$tap" 2>/dev/null || true
        done
        ip link set dev "$bridge" down 2>/dev/null || true
        ip link del dev "$bridge" 2>/dev/null || true
    fi

    # The bridge may already be gone (residue from a failed install/removal)
    # while its NAT rules survive. Collect every CIDR from a rule that still
    # names this bridge: knowing one CIDR also exposes the historical
    # `! -d <cidr>` form. A database hint covers a host whose only surviving
    # rule is the current `! -d` form, which does not name the bridge.
    cidrs="$(
        {
            if cmd_exists iptables; then
                iptables -t nat -S POSTROUTING 2>/dev/null \
                    | awk -v b="! -o $bridge " 'index($0, b) {
                        for (i = 1; i < NF; i++) if ($i == "-s") { print $(i + 1); break }
                    }' || true
            fi
            if [ -f "$rules_file" ]; then
                awk -v b="! -o $bridge " 'index($0, b) {
                    for (i = 1; i < NF; i++) if ($i == "-s") { print $(i + 1); break }
                }' "$rules_file" || true
            fi
            # Union, not a precedence chain: a stale `! -o` rule must not hide
            # the route or the database hint for the current `! -d` form.
            if [ -n "${cidr:-}" ]; then
                printf '%s\n' "$cidr"
            fi
            if [ -n "$hint" ]; then
                printf '%s\n' "$hint"
            fi
        } | sort -u || true
    )"

    for cidr in $cidrs; do
        if cmd_exists iptables; then
            while iptables -t nat -C POSTROUTING -s "$cidr" ! -d "$cidr" -j MASQUERADE 2>/dev/null; do
                iptables -t nat -D POSTROUTING -s "$cidr" ! -d "$cidr" -j MASQUERADE 2>/dev/null || break
            done
            while iptables -t nat -C POSTROUTING -s "$cidr" ! -o "$bridge" -j MASQUERADE 2>/dev/null; do
                iptables -t nat -D POSTROUTING -s "$cidr" ! -o "$bridge" -j MASQUERADE 2>/dev/null || break
            done
        fi

        if [ -f "$rules_file" ]; then
            awk -v d="-A POSTROUTING -s $cidr ! -d $cidr -j MASQUERADE" \
                -v o="-A POSTROUTING -s $cidr ! -o $bridge -j MASQUERADE" \
                '$0 != d && $0 != o' "$rules_file" \
                > "${rules_file}.chv-clean" \
                && mv "${rules_file}.chv-clean" "$rules_file" \
                || rm -f "${rules_file}.chv-clean"
        fi
    done

    # Persistent bridge configuration: install.sh writes a networkd netdev/
    # network pair (plus an uplink Bridge= drop-in) or an ifupdown stanza.
    # Leaving these would recreate the bridge at the next boot.
    rm -f "${CHV_HOST_ETC}/systemd/network/10-${bridge}.netdev" \
          "${CHV_HOST_ETC}/systemd/network/11-${bridge}.network" 2>/dev/null || true
    for f in "${CHV_HOST_ETC}"/systemd/network/12-*.network; do
        [ -f "$f" ] || continue
        if grep -Fqx "Bridge=${bridge}" "$f" 2>/dev/null; then
            rm -f "$f" 2>/dev/null || true
        fi
    done
    if [ "$bridge" = "chvbr0" ]; then
        rm -f "${CHV_HOST_ETC}/network/interfaces.d/chvbr0" 2>/dev/null || true
    fi
}

delete_chv_network_state() {
    local id bridge table baseline_bridge baseline_cidr
    while IFS= read -r id; do
        [ -n "$id" ] || continue
        case "$id" in
            ''|*[!A-Za-z0-9_.-]*) continue ;;
        esac
        bridge="$(chv_bridge_name_for_network "$id")"
        remove_chv_bridge_and_nat "$bridge" "$(chv_network_cidr "$id")"
        if cmd_exists ip; then
            ip netns del "ns-$id" 2>/dev/null || true
        fi
        if cmd_exists nft; then
            nft delete table inet "chv-$id" 2>/dev/null || true
        fi
    done < <(chv_network_ids)

    # The baseline bridge can predate any network row, so it has no id to
    # derive from. Delete the configured name and the historical default; the
    # uplink stays up.
    baseline_bridge="${INSTALL_CHV_BRIDGE_NAME:-chvbr0}"
    baseline_cidr="$(chv_network_cidr default)"
    remove_chv_bridge_and_nat "$baseline_bridge" "$baseline_cidr"
    if [ "$baseline_bridge" != "chvbr0" ]; then
        remove_chv_bridge_and_nat chvbr0 "$baseline_cidr"
    fi
    rm -f "${CHV_HOST_ETC}/sysctl.d/99-chv-forward.conf" 2>/dev/null || true
    if cmd_exists netfilter-persistent; then
        netfilter-persistent save 2>/dev/null || true
    fi

    # Sweep any CHV-owned table whose id could not be derived above.
    if cmd_exists nft; then
        nft list tables 2>/dev/null \
            | sed -n 's/^table inet \(chv-[A-Za-z0-9_.-][A-Za-z0-9_.-]*\)$/\1/p' \
            | while IFS= read -r table; do
                nft delete table inet "$table" 2>/dev/null || true
            done || true
    fi
}

uninstall() {
    info "Stopping and disabling CHV services..."
    local svc
    # Stop the agent before terminating VMMs: while it is running it would
    # observe the kills and try to reconcile the VMs back. Storage and network
    # stay up until the VMMs are gone so removal never severs a live guest
    # first.
    for svc in chv-controlplane chv-agent; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done
    terminate_chv_vmms
    for svc in chv-stord chv-nwd; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done

    # nwd is down: remove the bridges, netns, taps and nft tables it created.
    delete_chv_network_state

    local removed_via_pkg="0"
    if cmd_exists dpkg && dpkg -s chv-controlplane >/dev/null 2>&1; then
        info "Removing .deb packages (dpkg -r preserves /etc/chv and /var/lib/chv)..."
        dpkg -r chv-node chv-controlplane chvctl 2>/dev/null && removed_via_pkg="1"
    elif cmd_exists rpm && rpm -q chv-controlplane >/dev/null 2>&1; then
        info "Removing .rpm packages (rpm -e preserves /etc/chv and /var/lib/chv)..."
        rpm -e chv-node chv-controlplane chvctl 2>/dev/null && removed_via_pkg="1"
    fi
    if [ "$removed_via_pkg" != "1" ]; then
        info "No installed CHV package detected (tarball leg or already removed)."
    fi

    # Remove files directly as well — covers the tarball leg and any file
    # the package removal above failed to take (it is belt-and-braces, not
    # a silent fallback: package-manager failures above already warned).
    info "Removing binaries, units, and shared trees..."
    rm -f /usr/bin/chv-controlplane /usr/bin/chv-agent \
          /usr/bin/chv-stord /usr/bin/chv-nwd /usr/bin/chvctl /usr/bin/chv-node-join
    # Remove tarball-owned vendor units and pristine legacy /etc copies.
    # Operator-modified /etc units are local configuration and survive.
    if chv_load_systemd_unit_layout; then
        chv_remove_tarball_units || true
        chv_remove_legacy_etc_units || true
    else
        local unit unit_path
        for unit in chv-controlplane chv-agent chv-stord chv-nwd; do
            unit_path="${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}/${unit}.service"
            [ -f "$unit_path" ] || continue
            [ ! -L "$unit_path" ] || continue
            if chv_path_owned_by_package_fallback "$unit_path"; then
                warn "${unit_path} is package-owned; leaving it in place"
                continue
            fi
            rm -f "$unit_path"
        done
        chv_remove_state_dir_fallback \
            "${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
        warn "systemd unit layout helper unavailable; leaving legacy /etc/systemd/system/chv-*.service units untouched"
    fi
    rm -f "${CHV_TMPFILES_DIR}/chv-node.conf"
    rm -rf /usr/share/chv
    # scripts/install.sh (the qualified layout) additionally owns the UI
    # tree, the migrations directory, and an nginx site. Removing only the
    # package trees would leave a stale enabled site pointing at a deleted
    # backend.
    rm -rf /opt/chv /usr/local/share/chv/migrations
    rm -f /etc/nginx/sites-available/chv /etc/nginx/sites-enabled/chv \
          /etc/nginx/conf.d/chv-websocket-map.conf \
          /etc/nginx/conf.d/chv-console-backends.conf
    if cmd_exists systemctl && systemctl is-active --quiet nginx 2>/dev/null; then
        systemctl reload nginx 2>/dev/null || true
    fi
    if command -v systemctl >/dev/null 2>&1; then
        systemctl daemon-reload
    fi
    # A stopped agent that had to be SIGKILLed (or crashed) stays in systemd's
    # in-memory "failed" set after its unit file is removed; clear it so a
    # documented complete removal leaves no CHV unit state behind.
    systemctl reset-failed chv-controlplane chv-agent chv-stord chv-nwd \
        2>/dev/null || true

    if [ "$ARG_PURGE" = "1" ]; then
        info "Purging data and configuration..."
        rm -rf "$CHV_CONFIG_DIR" "$CHV_DATA_DIR" "$CHV_LOG_DIR" "$CHV_RUN_DIR"
        # The chv / chv-stord users are deliberately retained (matches
        # docs/install/uninstall.md; reclaiming them is the operator's call:
        #   userdel chv; groupdel chv; userdel chv-stord; groupdel chv-stord)
        info "Users chv and chv-stord retained (remove manually if desired)."
    else
        info "Preserved (use --uninstall --purge to remove):"
        info "  ${CHV_CONFIG_DIR} (config, certs, secrets)"
        info "  ${CHV_DATA_DIR} (database, volumes, agent state)"
        info "  ${CHV_LOG_DIR}"
    fi
    info "Uninstall complete."
}

# -----------------------------------------------------------------------------
# Main
# -----------------------------------------------------------------------------
main() {
    if [ -z "${BASH_VERSION:-}" ]; then
        fatal "This installer requires bash. Re-run with: ... | sudo bash -s"
    fi

    # Parse CLI flags
    while [ $# -gt 0 ]; do
        case "$1" in
            --version)
                [ $# -ge 2 ] || fatal "--version requires an argument (e.g. --version 0.4.0-rc.1)"
                ARG_VERSION="$2"
                shift 2
                ;;
            --version=*)
                ARG_VERSION="${1#*=}"
                shift
                ;;
            --uninstall) ARG_UNINSTALL="1"; shift ;;
            --purge) ARG_PURGE="1"; shift ;;
            --force) ARG_FORCE="1"; shift ;;
            --dry-run) ARG_DRYRUN="1"; shift ;;
            --tarball) ARG_TARBALL="1"; shift ;;
            --wipe|--fresh)
                fatal "--wipe/--fresh are install.sh flags; the quick installer has no wipe. Use: --uninstall --purge, then re-run."
                ;;
            -h|--help) usage; exit 0 ;;
            *) fatal "Unknown argument: $1 (see --help)" ;;
        esac
    done

    if [ "$ARG_DRYRUN" != "1" ]; then
        if [ "$(id -u)" -ne 0 ]; then
            fatal "This installer must be run as root. Try: curl -fsSL <url> | sudo bash -s"
        fi
        if ! cmd_exists systemctl; then
            fatal "systemctl not found — this installer requires a systemd host."
        fi
    fi
    if ! cmd_exists curl; then
        fatal "curl is required (install it, then re-run)."
    fi

    trap cleanup EXIT

    detect_arch

    if [ "$ARG_UNINSTALL" = "1" ]; then
        if [ "$ARG_DRYRUN" = "1" ]; then
            fatal "--dry-run cannot be combined with --uninstall."
        fi
        if [ "$ARG_PURGE" = "1" ]; then
            warn "--purge: ALL CHV data and configuration will be deleted."
        fi
        uninstall
        return 0
    fi

    detect_distro
    resolve_release
    download_and_verify

    if [ "$ARG_DRYRUN" = "1" ]; then
        info "Dry run: artifacts resolved and verified. Plan:"
        info "  version:      v${VERSION} (package version ${PKG_VERSION}; asset version ${ASSET_VERSION})"
        info "  platform:     ${CHV_ARCH} via ${PKG_KIND} leg"
        info "  assets:       $(expected_assets | tr '\n' ' ')"
        info "  layout:       binaries /usr/bin/chv-*, UI ${CHV_UI_DIR},"
        info "                migrations ${CHV_MIGRATIONS_DIR}, config ${CHV_CONFIG_DIR}"
        info "No changes were made to this host."
        return 0
    fi

    check_existing_install
    # Validate operator-supplied edge TLS material BEFORE stopping services or
    # replacing packages; a bad cert/key must fail closed without a partial run.
    if quick_edge_tls_enabled \
        && { [ -n "$INSTALL_CHV_TLS_CERT" ] || [ -n "$INSTALL_CHV_TLS_KEY" ]; }; then
        validate_supplied_edge_tls
    fi
    install_dependencies
    # Same-build contract (#1036/#1042): `BOOT_DID_NOT_EXECUTE` is only safe
    # when the control plane and agent are the same build. Package managers do
    # not stop services on upgrade, so any active unit must be stopped before
    # the binaries are replaced; start_services/start_agent restart them in the
    # documented order afterwards. The active state is queried per unit and a
    # failed query aborts: a probe error must never be read as "nothing runs".
    # This also covers the --force live-database/partial-deployment path, where
    # FRESH_INSTALL=1 but the old units may still be running.
    chv_units_busy=false
    for chv_unit in chv-agent chv-stord chv-nwd chv-controlplane; do
        chv_unit_state="$(chv_unit_active_state "$chv_unit")" \
            || fatal "cannot determine whether ${chv_unit} is running; refusing to replace binaries and risk a mixed-build window. Stop the CHV services and re-run."
        [ "$chv_unit_state" = "busy" ] && chv_units_busy=true
    done
    if [ "$chv_units_busy" = true ]; then
        info "Stopping CHV services before replacing the build (same-build contract)..."
        systemctl stop chv-agent chv-stord chv-nwd chv-controlplane 2>/dev/null || true
        for chv_unit in chv-agent chv-stord chv-nwd chv-controlplane; do
            chv_unit_state="$(chv_unit_active_state "$chv_unit")" \
                || fatal "cannot determine whether ${chv_unit} stopped; refusing to replace binaries. Stop the CHV services and re-run."
            [ "$chv_unit_state" = "busy" ] \
                && fatal "${chv_unit} is still active after stop; refusing to replace the binaries and create a mixed-build window. Stop it and re-run."
        done
    fi
    unset chv_unit chv_unit_state chv_units_busy
    install_artifacts
    ensure_runtime_contract
    install_cloud_hypervisor
    install_firmware
    # Resolve/persist the node id before minting the enrollment client cert:
    # its CN/SAN must equal the node id the inventory asserts.
    resolve_node_id
    if [ "$FRESH_INSTALL" = "1" ] && [ "$INSTALL_CHV_PLAINTEXT_HTTP" = "1" ]; then
        warn "INSECURE: INSTALL_CHV_PLAINTEXT_HTTP=1 — the Web UI/API will be served over plaintext HTTP on :8080; TLS, HSTS, and Secure cookies are disabled."
    fi
    generate_certs
    if [ "$FRESH_INSTALL" = "1" ]; then
        write_configs
        create_encryption_env
        configure_webui_env
        create_bootstrap_token
    else
        info "Existing configuration preserved — not rewriting ${CHV_CONFIG_DIR}/*.toml."
        create_encryption_env
        configure_webui_env
    fi

    if [ "$FRESH_INSTALL" = "1" ]; then
        start_services
        seed_admin_user || fatal "Failed to seed bootstrap admin user."
        start_agent
        wait_for_enrollment
    else
        start_services
        start_agent
        wait_for_enrollment
    fi

    print_success
}

# Allow sourcing for sandbox tests without executing the install.
#
# B1 guard idiom: stdin execution (curl … | sudo bash -s, the documented
# one-liner) leaves BASH_SOURCE empty and $0 = "bash"; a file execution has
# BASH_SOURCE[0] == $0; a sourcing has BASH_SOURCE[0] != $0. All three are
# handled — and the empty-array deref must be ${BASH_SOURCE[0]:-} because
# the bare form is unset under stdin and trips `set -u` before main runs.
if [ -z "${BASH_SOURCE[0]:-}" ] || [ "${BASH_SOURCE[0]:-}" = "$0" ]; then
    main "$@"
fi

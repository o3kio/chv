#!/usr/bin/env bash
# env-preflight.sh — provision and verify the qualification environment
# (prompt 04, M4.1).
#
# Idempotent: safe to re-run. Downloads are cached under CHV_QUAL_ROOT.
#
# Verifies / provides:
#   - root + /dev/kvm
#   - cloud-hypervisor v53.0 (pinned) at /usr/bin/cloud-hypervisor
#   - Cloud Hypervisor edk2 UEFI firmware ch-97eeb7b09 (pinned, x86_64)
#     under CHV_QUAL_ROOT, re-verified and replaced when it differs
#   - Ubuntu noble cloud image (qcow2) under CHV_QUAL_ROOT
#   - host tools: openssl, curl, python3, htpasswd (apache2-utils), jq
#   - records component digests for the evidence doc
#   - with --stage-binaries: builds the workspace in release mode and stages
#     the four daemons + chvctl into CHV_QUAL_ROOT/bin (records the repo SHA;
#     keep the checkout on the qualification candidate while doing so)
#
# Environment:
#   CHV_QUAL_ROOT   persistent root (default: /var/lib/chv-qual; must not be
#                   under a chv-writable ancestor)
#   CHV_VERSION     pinned cloud-hypervisor version (default: v53.0)
#   GUEST_IMAGE     guest seed filename (default: noble-server-cloudimg-amd64.img)
#   GUEST_SHA256    optional pinned digest for the guest seed. Guest images are
#                   not digest-pinned by default; when set, a mismatch is fatal,
#                   and the computed digest is recorded in the preflight log.

set -euo pipefail

STAGE_BINARIES=false
for arg in "$@"; do
    case "$arg" in
        --stage-binaries) STAGE_BINARIES=true ;;
        *) qual_die "unknown argument: $arg (usage: env-preflight.sh [--stage-binaries])" ;;
    esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

qual_refuse_if_window_host

CHV_QUAL_ROOT="${CHV_QUAL_ROOT:-/var/lib/chv-qual}"
CHV_VERSION="${CHV_VERSION:-v53.0}"
GUEST_IMAGE="${GUEST_IMAGE:-noble-server-cloudimg-amd64.img}"
GUEST_SHA256="${GUEST_SHA256:-}"

CHV_URL="https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/${CHV_VERSION}/cloud-hypervisor-static"
# Cloud Hypervisor v53.0 static-binary digest; same qualified pin as
# scripts/install.sh (docs/evidence/vmm-requalification/v53.0/). The binary is
# verified in a root-only temp before it is installed under root-owned
# /usr/bin, so the qualification cache is never used as a root source (an
# operator can still point CHV_QUAL_ROOT at a writable tree).
CHV_STATIC_SHA256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"
# Cloud Hypervisor edk2 UEFI firmware pin (#1002). The qualification lanes
# are x86_64, so only the CLOUDHV.fd asset is pinned here. Size and digest
# move with the release tag; both are verified before any artifact is used.
FW_RELEASE="ch-97eeb7b09"
FW_ASSET="CLOUDHV.fd"
FW_SIZE=4194304
FW_SHA256="dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624"
FW_URL="https://github.com/cloud-hypervisor/edk2/releases/download/${FW_RELEASE}/${FW_ASSET}"
GUEST_URL="https://cloud-images.ubuntu.com/noble/current/${GUEST_IMAGE}"

IMAGES_DIR="${CHV_QUAL_ROOT}/images"

echo "[QUAL] env-preflight starting (root=${CHV_QUAL_ROOT})"

# ---------------------------------------------------------------------------
# 1. Root + KVM
# ---------------------------------------------------------------------------
[ "$(id -u)" -eq 0 ] || qual_die "must run as root (qualification needs /dev/kvm, taps, nft)"
# Issue #1033: the qual root and every ancestor must be root-owned and free of
# chv/group/other write. Refuse the historical /var/lib/chv/qual default
# explicitly instead of creating root-run artifacts inside the chv runtime
# tree (chv could swap a staged daemon before deploy.sh executed it as root).
qual_check_path "$CHV_QUAL_ROOT" "CHV_QUAL_ROOT"
qual_ensure_root_dir "$CHV_QUAL_ROOT" "qualification root"
qual_ensure_root_dir "${CHV_QUAL_ROOT}/images" "qualification images dir"
qual_ensure_root_dir "${CHV_QUAL_ROOT}/bin" "qualification bin dir"
if [ -e /dev/kvm ]; then
    qual_pass "/dev/kvm present"
else
    qual_die "/dev/kvm missing — cannot qualify on this host"
fi

# ---------------------------------------------------------------------------
# 2. Host tools (apt-based; recorded in evidence)
# ---------------------------------------------------------------------------
# tool:package pairs (the htpasswd binary ships in apache2-utils).
# dnsmasq + genisoimage are product-declared runtime deps (install.sh
# installs them; nwd spawns DHCP-only dnsmasq instances and the agent
# builds the cloud-init NoCloud seed ISO with genisoimage). Without them
# the candidate degrades WARN-ONLY to a network-less guest (M4.4 finding
# N3) — the preflight must ensure them so the guest-path legs can run.
TOOL_PACKAGES=(
    "openssl:openssl"
    "curl:curl"
    "python3:python3"
    "htpasswd:apache2-utils"
    "jq:jq"
    "dnsmasq:dnsmasq"
    "genisoimage:genisoimage"
    # patch-guest-image.sh converts the stock cloud image into the bootable
    # qualification image; the nightly driver always calls it (#659).
    "qemu-img:qemu-utils"
)
MISSING_PACKAGES=""
for tp in "${TOOL_PACKAGES[@]}"; do
    tool="${tp%%:*}"
    pkg="${tp##*:}"
    command -v "$tool" >/dev/null 2>&1 || MISSING_PACKAGES="${MISSING_PACKAGES} ${pkg}"
done
if [ -n "${MISSING_PACKAGES}" ]; then
    qual_info "installing missing tool packages:${MISSING_PACKAGES}"
    # shellcheck disable=SC2086
    apt-get update -qq && apt-get install -y -qq ${MISSING_PACKAGES} >/dev/null
fi
for tp in "${TOOL_PACKAGES[@]}"; do
    command -v "${tp%%:*}" >/dev/null 2>&1 || qual_die "required tool missing after install: ${tp%%:*} (package ${tp##*:})"
done
qual_pass "host tools present (openssl, curl, python3, htpasswd, jq, dnsmasq, genisoimage, qemu-img)"

# The dnsmasq package's systemd unit must NOT run as a host DNS resolver:
# with its stock (all-comments) config it binds :53 broadly and forwards
# to whatever /etc/resolv.conf points at (here: systemd-resolved's
# 127.0.0.53 — a loop). CHV only needs the BINARY; nwd spawns its own
# DHCP-only instances (port=0) with configs under /run/chv/nwd. Stop and
# mask the unit so it cannot interfere (disposable qualification host —
# recorded in the evidence, not a general recommendation).
if command -v systemctl >/dev/null 2>&1 && systemctl is-active dnsmasq >/dev/null 2>&1; then
    systemctl stop dnsmasq >/dev/null 2>&1 || true
    systemctl mask dnsmasq >/dev/null 2>&1 || true
    qual_info "stopped+masked the system dnsmasq unit (host DNS stays on systemd-resolved)"
fi

# ---------------------------------------------------------------------------
# 3. cloud-hypervisor (pinned)
# ---------------------------------------------------------------------------

# Download to a root-only 0600 temp, verify the pinned static digest, then
# install under root-owned /usr/bin. The qualification cache is never a root
# source (or a file copied into /usr/bin): a writable override tree could
# otherwise swap it for root code execution or disclose a root-only file.
qual_install_cloud_hypervisor() {
    local tmp chv_sha
    tmp="$(mktemp /tmp/chv-qual-ch.XXXXXXXX)"
    if ! curl -fsSL --retry 3 -o "$tmp" "$CHV_URL"; then
        rm -f -- "$tmp"
        qual_die "failed to download cloud-hypervisor ${CHV_VERSION}; refusing to install an unverified binary"
    fi
    if ! chv_sha="$(sha256_of "$tmp")"; then
        rm -f -- "$tmp"
        qual_die "failed to digest the cloud-hypervisor download"
    fi
    if [ "$chv_sha" != "$CHV_STATIC_SHA256" ]; then
        rm -f -- "$tmp"
        qual_die "cloud-hypervisor ${CHV_VERSION} digest mismatch: expected ${CHV_STATIC_SHA256}"
    fi
    if ! install -m 0755 "$tmp" /usr/bin/cloud-hypervisor; then
        rm -f -- "$tmp"
        qual_die "failed to install cloud-hypervisor to /usr/bin/cloud-hypervisor"
    fi
    rm -f -- "$tmp"
}

if [ ! -x /usr/bin/cloud-hypervisor ]; then
    qual_info "downloading cloud-hypervisor ${CHV_VERSION} ..."
    qual_install_cloud_hypervisor
fi

CHV_INSTALLED="$(/usr/bin/cloud-hypervisor --version 2>/dev/null | head -1 || true)"
case "$CHV_INSTALLED" in
    *"$CHV_VERSION"*) qual_pass "cloud-hypervisor pinned version: ${CHV_INSTALLED}" ;;
    *)
        qual_info "installed cloud-hypervisor is '${CHV_INSTALLED}' — reinstalling pinned ${CHV_VERSION}"
        qual_install_cloud_hypervisor
        CHV_INSTALLED="$(/usr/bin/cloud-hypervisor --version 2>/dev/null | head -1)"
        case "$CHV_INSTALLED" in
            *"$CHV_VERSION"*) qual_pass "cloud-hypervisor pinned version: ${CHV_INSTALLED}" ;;
            *) qual_die "cloud-hypervisor version mismatch after install: ${CHV_INSTALLED}" ;;
        esac
        ;;
esac
qual_info "cloud-hypervisor sha256: $(sha256_of /usr/bin/cloud-hypervisor)"

# ---------------------------------------------------------------------------
# 4. Cloud Hypervisor edk2 UEFI firmware (pinned, upgrade-safe)
# ---------------------------------------------------------------------------
# Truncate the root-only mktemp in place so the fallback download reuses the
# same 0600 root-owned inode instead of recreating it under root's umask.
qual_reset_fw_tmp() {
    local dest="$1"
    if ! truncate -s 0 -- "$dest"; then
        qual_die "failed to reset the root-only firmware temp; refusing to continue"
    fi
}

# An upgraded runner may still carry the legacy rust-hypervisor-firmware
# 0.5.0 artifact (134536 bytes), which reports Running but does not boot the
# stock cloud image (#1002). The cache path defaults to a root-owned tree but
# remains overridable, so the open and read happen in a timeout-bounded child:
# a pathname stat followed by an open
# is racy, and a racing symlink-to-FIFO with no writer would otherwise block
# root indefinitely. The child checks the opened descriptor type and writes at
# most FW_SIZE+1 bytes to the root-only temp. The parent verifies exact
# size/digest on that temp. On failure the temp is truncated in place, never
# unlinked: the fallback curl must reuse the mktemp 0600 root-owned inode
# instead of recreating the path under root's umask. Reopening the cache
# pathname after the check would copy a root-only victim, and mismatch messages
# print only expected values.
# Returns 0 when staged, 1 when the cache is absent, 2 when it is unusable.
qual_stage_cached_firmware() {
    local src="$1" dest="$2" actual_size actual_sha
    if [ ! -e "$src" ] && [ ! -L "$src" ]; then
        return 1
    fi
    # Fast-path reject for the common non-regular case; the child below is the
    # race-safe part.
    if [ "$(stat -Lc '%F' "$src" 2>/dev/null)" != "regular file" ]; then
        qual_reset_fw_tmp "$dest"
        return 2
    fi
    if ! timeout "${QUAL_FW_OPEN_TIMEOUT:-10}" bash -c '
        set -eu
        exec {fd}<"$1" || exit 3
        [ "$(stat -Lc "%F" "/proc/self/fd/$fd" 2>/dev/null)" = "regular file" ] || exit 3
        exec head -c "$2" "/proc/self/fd/$fd"
    ' _ "$src" "$((FW_SIZE + 1))" > "$dest" 2>/dev/null; then
        qual_reset_fw_tmp "$dest"
        return 2
    fi
    if ! actual_size=$(stat -c%s "$dest" 2>/dev/null); then
        qual_reset_fw_tmp "$dest"
        return 2
    fi
    if [ "$actual_size" -ne "$FW_SIZE" ]; then
        qual_reset_fw_tmp "$dest"
        return 2
    fi
    if ! actual_sha=$(sha256sum "$dest" 2>/dev/null | awk '{print $1}'); then
        qual_reset_fw_tmp "$dest"
        return 2
    fi
    if [ "$actual_sha" != "$FW_SHA256" ]; then
        qual_reset_fw_tmp "$dest"
        return 2
    fi
    return 0
}

# Descriptor-based atomic write for root-owned qualification artifacts.
# The qual root is now outside /var/lib/chv, but an operator can still point
# CHV_QUAL_ROOT at a tree with a writable ancestor, so a predictable `.part`
# path or an `install` copy can be swapped/raced. Unlink the destination,
# create it with an exclusive descriptor (noclobber => O_EXCL), write through
# the descriptor, verify expected size/digest through the held descriptor,
# chmod through /proc/self/fd, then compare the destination inode. Failure
# messages print only expected values, never content read from a swappable
# pathname. remove_src=1 deletes a caller-owned download temp after it is
# valid.
qual_atomic_install() {
    local src="$1" dest="$2" remove_src="${3:-0}"
    local expected_size="${4:-}" expected_sha="${5:-}"
    local fd ino now actual had_noclobber

    if { [ -e "$dest" ] || [ -L "$dest" ]; } && [ ! -f "$dest" ]; then
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        qual_die "artifact destination ${dest} is not a regular file; refusing to replace it"
    fi
    if [ -e "$dest" ] || [ -L "$dest" ]; then
        if ! rm -f -- "$dest"; then
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            qual_die "failed to remove existing artifact at ${dest}"
        fi
    fi

    case $- in
        *C*) had_noclobber=1 ;;
        *) had_noclobber=0; set -C ;;
    esac
    if ! exec {fd}>"$dest"; then
        [ "$had_noclobber" = 1 ] || set +C
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        qual_die "failed to create ${dest} exclusively (a file or symlink appeared)"
    fi
    [ "$had_noclobber" = "1" ] || set +C

    if ! cat -- "$src" >&"$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        qual_die "failed to write artifact to ${dest}"
    fi

    if [ -n "$expected_size" ]; then
        if ! actual=$(stat -Lc '%s' "/proc/self/fd/$fd"); then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            qual_die "failed to stat the artifact written to ${dest}"
        fi
        if [ "$actual" -ne "$expected_size" ]; then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            qual_die "artifact written to ${dest} does not match the expected ${expected_size}-byte artifact"
        fi
    fi
    if [ -n "$expected_sha" ]; then
        if ! actual=$(sha256sum "/proc/self/fd/$fd" | awk '{print $1}'); then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            qual_die "failed to digest the artifact written to ${dest}"
        fi
        if [ "$actual" != "$expected_sha" ]; then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            qual_die "artifact written to ${dest} does not match the expected sha256 ${expected_sha}"
        fi
    fi
    if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi

    if ! ino=$(stat -Lc '%d:%i' "/proc/self/fd/$fd"); then
        exec {fd}>&-
        rm -f -- "$dest"
        qual_die "failed to stat the open artifact file for ${dest}"
    fi
    if ! chmod 0644 "/proc/self/fd/$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        qual_die "failed to set artifact mode 0644 on ${dest}"
    fi
    exec {fd}>&-

    if [ -L "$dest" ] || [ ! -f "$dest" ]; then
        rm -f -- "$dest"
        qual_die "artifact destination ${dest} was replaced during install"
    fi
    if ! now=$(stat -c '%d:%i' "$dest" 2>/dev/null); then
        rm -f -- "$dest"
        qual_die "artifact destination ${dest} disappeared during install"
    fi
    if [ "$now" != "$ino" ]; then
        qual_die "artifact destination ${dest} changed identity during install (inspect it manually)"
    fi
}

FW_PATH="${CHV_QUAL_ROOT}/hypervisor-fw"
if [ "$(uname -m)" != "x86_64" ]; then
    qual_die "the qualification firmware pin (${FW_ASSET} ${FW_RELEASE}) is x86_64-only"
fi
# One root-only 0600 temp feeds both installs. The qual cache is now under a
# root-owned tree, but the read still happens in a timeout-bounded child and
# the copy is verified in FW_TMP so a future operator override (or a pre-fix
# tree) cannot turn the cache pathname into a root source: a swap to
# /etc/shadow after the check would otherwise be copied to a chv-readable
# path. On a cache failure the mktemp inode is truncated in place, never
# unlinked, so the pinned download below reuses the same 0600 root-owned file
# instead of recreating it under root's umask. Mismatch messages print only
# expected values.
FW_TMP="$(mktemp /tmp/chv-qual-fw.XXXXXXXX)"
GUEST_TMP_DIR=""
trap 'rm -f -- "${FW_TMP:-}"; [ -z "${GUEST_TMP_DIR:-}" ] || rm -rf -- "${GUEST_TMP_DIR}"' EXIT
if qual_stage_cached_firmware "$FW_PATH" "$FW_TMP"; then
    qual_info "cached firmware matches pinned ${FW_RELEASE}; staged a root-only verified copy"
else
    cache_rc=$?
    if [ "$cache_rc" -eq 2 ]; then
        qual_warn "could not use the cached firmware at ${FW_PATH} as the pinned ${FW_RELEASE} (${FW_ASSET}); downloading the pin"
    fi
    qual_info "downloading Cloud Hypervisor edk2 UEFI firmware ${FW_RELEASE} (${FW_ASSET}) ..."
    # curl opens O_TRUNC, so this reuses the existing 0600 root-owned inode.
    if ! curl -fsSL --retry 3 -o "$FW_TMP" "$FW_URL"; then
        qual_die "failed to download pinned firmware ${FW_URL}; refusing to continue with an unverified artifact"
    fi
fi
if ! FW_BYTES="$(stat -c%s "$FW_TMP")"; then
    qual_die "failed to stat the firmware temp at ${FW_TMP}"
fi
if [ "$FW_BYTES" -ne "$FW_SIZE" ]; then
    qual_die "firmware size mismatch: expected ${FW_SIZE} bytes"
fi
if ! FW_SHA="$(sha256_of "$FW_TMP")"; then
    qual_die "failed to digest the firmware temp at ${FW_TMP}"
fi
if [ "$FW_SHA" != "$FW_SHA256" ]; then
    qual_die "firmware digest mismatch: expected ${FW_SHA256}"
fi
qual_pass "firmware temp verified (${FW_RELEASE}, ${FW_ASSET}, size ${FW_SIZE}, sha256 ${FW_SHA256})"

mkdir -p /var/lib/chv
# Both installs are content-verified through the writer's held descriptor. The
# cache is a convenience for the next run, never a root source, and neither
# installed pathname is re-hashed after the write (the production runtime path
# is chv-writable and could point at a root-only file).
qual_atomic_install "$FW_TMP" "$FW_PATH" 0 "$FW_SIZE" "$FW_SHA256"
qual_atomic_install "$FW_TMP" /var/lib/chv/hypervisor-fw 1 "$FW_SIZE" "$FW_SHA256"
qual_pass "firmware cache updated from the verified temp (${FW_PATH})"
qual_pass "installed verified firmware to /var/lib/chv/hypervisor-fw (sha256 ${FW_SHA256})"

# ---------------------------------------------------------------------------
# 5. Guest seed image (Ubuntu noble cloud image)
# ---------------------------------------------------------------------------
# Guest images are not digest-pinned by default (Ubuntu publishes sidecars, but
# the lane follows `current/`). GUEST_SHA256 optionally pins one; either way the
# computed digest is recorded. The download never uses a predictable `.part`
# path under the qual tree: curl writes into a root-only
# mktemp -d (0700), the digest is verified there, and the verified temp is
# installed through the exclusive-descriptor writer. The downloaded pathname is
# never reopened as a root source after verification.
GUEST_PATH="${IMAGES_DIR}/${GUEST_IMAGE}"
if [ -L "$GUEST_PATH" ]; then
    qual_die "guest seed image ${GUEST_PATH} is a symlink; refusing to use it"
fi
if [ -s "$GUEST_PATH" ]; then
    qual_assert_root_owned_file "$GUEST_PATH" "existing guest seed image"
    if ! GUEST_SHA="$(sha256_of "$GUEST_PATH")"; then
        qual_die "failed to digest the existing guest seed image ${GUEST_PATH}"
    fi
    if [ -n "$GUEST_SHA256" ] && [ "$GUEST_SHA" != "$GUEST_SHA256" ]; then
        qual_die "existing guest seed image digest mismatch: expected ${GUEST_SHA256}"
    fi
    qual_info "existing guest seed digest (sha256 ${GUEST_SHA})"
else
    qual_info "downloading Ubuntu noble cloud image (~600 MiB) ..."
    GUEST_TMP_DIR="$(mktemp -d /tmp/chv-qual-guest.XXXXXXXX)"
    chmod 0700 "$GUEST_TMP_DIR"
    GUEST_TMP="${GUEST_TMP_DIR}/download"
    if ! curl -fsSL --retry 3 -o "$GUEST_TMP" "$GUEST_URL"; then
        qual_die "failed to download guest seed image ${GUEST_URL}"
    fi
    if ! GUEST_SHA="$(sha256_of "$GUEST_TMP")"; then
        qual_die "failed to digest the guest seed download"
    fi
    if [ -n "$GUEST_SHA256" ] && [ "$GUEST_SHA" != "$GUEST_SHA256" ]; then
        qual_die "guest seed image digest mismatch: expected ${GUEST_SHA256} (computed ${GUEST_SHA})"
    fi
    qual_atomic_install "$GUEST_TMP" "$GUEST_PATH" 1 "" "$GUEST_SHA"
    rm -rf -- "$GUEST_TMP_DIR"
    GUEST_TMP_DIR=""
    qual_assert_root_owned_file "$GUEST_PATH" "guest seed image"
    qual_info "downloaded guest seed digest (sha256 ${GUEST_SHA})"
fi
qual_pass "guest seed image present: ${GUEST_PATH} ($(du -h "$GUEST_PATH" | cut -f1), sha256 ${GUEST_SHA})"

# ---------------------------------------------------------------------------
# 6. Candidate binaries (optional --stage-binaries)
# ---------------------------------------------------------------------------
if [ "$STAGE_BINARIES" = true ]; then
    cd "${REPO_ROOT}" || qual_die "cannot cd to repo root ${REPO_ROOT}"
    REPO_SHA="$(git rev-parse HEAD)"
    REPO_DIRTY="$(git status --porcelain | wc -l | tr -d ' ')"
    if [ "$REPO_DIRTY" != "0" ]; then
        qual_die "repo is dirty (${REPO_DIRTY} modified paths) — qualification binaries must be built from a clean checkout of the candidate SHA"
    fi
    # Issue #1033: the build output and staged binary directory are executed by
    # root later (deploy.sh), so they must be root-owned and not writable by
    # chv, its groups, or anyone else. A pre-existing symlink or foreign-owned
    # bin/target is refused rather than adopted.
    qual_ensure_root_dir "${CHV_QUAL_ROOT}/target" "qualification target dir"
    qual_ensure_root_dir "${CHV_QUAL_ROOT}/bin" "qualification bin dir"
    qual_info "building release binaries from ${REPO_SHA} ..."
    # Isolated target dir: never pollutes target/ and is gitignored (target-*).
    cargo build --release --target-dir "${CHV_QUAL_ROOT}/target" -p chv-controlplane -p chv-agent -p chv-stord -p chv-nwd -p chvctl
    for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
        install -m 0755 -o root -g root "${CHV_QUAL_ROOT}/target/release/${b}" "${CHV_QUAL_ROOT}/bin/${b}"
    done
    qual_write_root_file "${CHV_QUAL_ROOT}/bin/CANDIDATE_SHA" "$REPO_SHA"
    qual_pass "candidate binaries staged from ${REPO_SHA} into ${CHV_QUAL_ROOT}/bin"
    for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do
        qual_assert_root_owned_file "${CHV_QUAL_ROOT}/bin/${b}" "staged candidate ${b}"
        qual_info "  ${b}: $("${CHV_QUAL_ROOT}/bin/${b}" --version 2>/dev/null | head -1)"
    done
fi

# ---------------------------------------------------------------------------
# 7. Resource headroom (recorded honestly — 4 vCPU / 7.8 GiB host)
# ---------------------------------------------------------------------------
qual_info "host: $(nproc) vCPU, $(free -h | awk '/Mem:/ {print $2}') RAM, $(df -h / | awk 'NR==2 {print $4}') free disk"
qual_info "kernel: $(uname -r)"

qual_summary "env-preflight"

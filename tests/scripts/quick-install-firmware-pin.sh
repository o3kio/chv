#!/bin/bash
# Firmware pin and upgrade contract for scripts/quick-install.sh (#1002).
#
# quick-install.sh is a supported install path, so it must provision the same
# Cloud Hypervisor edk2 UEFI pin as scripts/install.sh: size+digest verified,
# a match kept only when it already has chv:chv 0644 (no privileged
# normalisation), a mismatch replaced atomically, and a failed replacement
# aborting the install. quick-install.sh supports sourcing,
# so the real install_firmware() runs here with a stubbed curl and no network.
#
# The bind-mount EBUSY case cannot be staged in unprivileged CI; it shares the
# mv -fT failure branch with the directory/symlink cases and the explicit
# staged-file cleanup.
#
# Usage: ./tests/scripts/quick-install-firmware-pin.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
QUICK="${REPO_ROOT}/scripts/quick-install.sh"

failures=0
FAIL() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

# quick-install.sh gates main() on BASH_SOURCE vs $0, so sourcing only defines
# functions and the pin. Source before installing this test's trap: the script
# defines its own cleanup().
# shellcheck source=/dev/null
source "${QUICK}" >/dev/null 2>&1

[ "${FIRMWARE_RELEASE}" = "ch-97eeb7b09" ] || FAIL "FIRMWARE_RELEASE is '${FIRMWARE_RELEASE}'"
[ "${FIRMWARE_ASSET}" = "CLOUDHV.fd" ] || FAIL "FIRMWARE_ASSET is '${FIRMWARE_ASSET}'"
[ "${FIRMWARE_SIZE}" = "4194304" ] || FAIL "FIRMWARE_SIZE is '${FIRMWARE_SIZE}'"
[ "${FIRMWARE_SHA256}" = "dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624" ] \
    || FAIL "FIRMWARE_SHA256 is '${FIRMWARE_SHA256}'"
[ "${FIRMWARE_URL}" = "https://github.com/cloud-hypervisor/edk2/releases/download/ch-97eeb7b09/CLOUDHV.fd" ] \
    || FAIL "FIRMWARE_URL is '${FIRMWARE_URL}'"
[ "${FIRMWARE_PATH}" = "/var/lib/chv/hypervisor-fw" ] || FAIL "FIRMWARE_PATH is '${FIRMWARE_PATH}'"
declare -F install_firmware >/dev/null || FAIL "quick-install.sh has no install_firmware()"
declare -F firmware_keep_if_matching >/dev/null || FAIL "quick-install.sh has no descriptor-based keep path"

WORK="$(mktemp -d)"
cleanup() { rm -rf "${WORK}"; }
trap cleanup EXIT

ZERO_SHA="$(head -c "${FIRMWARE_SIZE}" /dev/zero | sha256sum | awk '{print $1}')"
LEGACY_SIZE=134536

# run_install <name> <arch> <mode> [prepare-fn]
# Modes: good, wrong-size, wrong-digest, fail. prepare-fn may build a special
# destination (directory, symlink) under ${WORK}/<name> beforehand.
run_install() {
    local name="$1" arch="$2" mode="$3" prepare="${4:-}"
    local dir="${WORK}/${name}"
    local dest="${dir}/hypervisor-fw"
    mkdir -p "${dir}"
    if [ -n "${prepare}" ]; then
        ( cd "${dir}" && "${prepare}" )
    fi
    rm -f "${WORK}/${name}.chown" "${WORK}/${name}.chmod"
    set +e
    (
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        CHV_ARCH="${arch}"
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        CHV_DATA_DIR="${dir}"
        FIRMWARE_PATH="${dest}"
        FIRMWARE_SHA256="${ZERO_SHA}"
        # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
        chown() { printf '%s\n' "$*" >> "${WORK}/${name}.chown"; }
        # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
        chmod() { printf '%s\n' "$*" >> "${WORK}/${name}.chmod"; }
        # The download temp is caller-owned (root-only). Name it under WORK so
        # the test can assert it is removed on every failure path.
        # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
        mktemp() { printf '%s\n' "${WORK}/${name}.src"; }
        # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
        curl() {
            local out=""
            while [ "$#" -gt 0 ]; do
                case "$1" in
                    -o) out="$2"; shift 2 ;;
                    *) shift ;;
                esac
            done
            case "${mode}" in
                good|race) head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}" ;;
                wrong-size) head -c 16 /dev/zero > "${out}" ;;
                wrong-digest) head -c "${FIRMWARE_SIZE}" /dev/zero | tr '\0' 'x' > "${out}" ;;
                fail) return 1 ;;
                *) : ;;
            esac
            return 0
        }
        if [ "${mode}" = "race" ]; then
            # Simulate an attacker recreating the destination after the helper
            # unlinks it: the post-write inode check must fail closed.
            # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
            cat() {
                head -c "${FIRMWARE_SIZE}" /dev/zero
                rm -f -- "${dest}"
                ln -s "${WORK}/${name}.race-target" "${dest}"
                return 0
            }
        fi
        install_firmware
    ) > "${WORK}/${name}.log" 2>&1
    local status=$?
    set -e
    out="$(cat "${WORK}/${name}.log")"
    return "${status}"
}

# Non-amd64 hosts must skip with a clear warning, never install the x86 pin.
out=""
if run_install arm64 arm64 good; then
    case "${out}" in
        *"provisioned firmware only for amd64"*) ;;
        *) FAIL "arm64 install did not warn about the amd64-only pin; output: ${out}" ;;
    esac
    [ ! -e "${WORK}/arm64/hypervisor-fw" ] || FAIL "arm64 install wrote the x86_64 firmware"
else
    FAIL "arm64 install should skip, not abort: ${out}"
fi

# Fresh install with a verified body lands the pin.
out=""
if run_install good amd64 good; then
    [ -f "${WORK}/good/hypervisor-fw" ] || FAIL "verified firmware was not installed"
    [ "$(sha256sum "${WORK}/good/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
        || FAIL "installed firmware does not match the verified body"
else
    FAIL "a verified firmware body was not installed: ${out}"
fi

# Wrong size and wrong digest abort and leave no firmware behind.
out=""
if run_install wrong-size amd64 wrong-size; then
    FAIL "install_firmware accepted a wrong-size body"
else
    case "${out}" in
        *"size mismatch"*) ;;
        *) FAIL "wrong-size body did not report a size mismatch; output: ${out}" ;;
    esac
fi
[ ! -e "${WORK}/wrong-size/hypervisor-fw" ] || FAIL "wrong-size body left firmware at the destination"

out=""
if run_install wrong-digest amd64 wrong-digest; then
    FAIL "install_firmware accepted a wrong-digest body"
else
    case "${out}" in
        *"digest mismatch"*) ;;
        *) FAIL "wrong-digest body did not report a digest mismatch; output: ${out}" ;;
    esac
fi
[ ! -e "${WORK}/wrong-digest/hypervisor-fw" ] || FAIL "wrong-digest body left firmware at the destination"

# Matching firmware that already has chv:chv 0644 is kept without a download
# and without any privileged metadata operation (no path-based chown/chmod).
mkdir -p "${WORK}/keep"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep/hypervisor-fw"
chmod 0644 "${WORK}/keep/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_ARCH="amd64"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep"
    FIRMWARE_PATH="${WORK}/keep/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    install_firmware
) > "${WORK}/keep.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "matching firmware was not kept: $(cat "${WORK}/keep.log")"
case "$(cat "${WORK}/keep.log")" in
    *"matches the pinned"*) ;;
    *) FAIL "matching firmware did not log an idempotent keep; output: $(cat "${WORK}/keep.log")" ;;
esac
if [ -e "${WORK}/keep.chown" ] || [ -e "${WORK}/keep.chmod" ]; then
    FAIL "the keep path performed a privileged chown/chmod instead of a metadata check"
fi

# Review regression: a symlink at the destination (even to a pin-identical
# file) is never kept, and the keep path never chowns/chmods the link target.
# The exclusive writer replaces the link itself; the victim is untouched.
mkdir -p "${WORK}/keep-link"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep-link.victim"
chmod 0644 "${WORK}/keep-link.victim"
ln -s "${WORK}/keep-link.victim" "${WORK}/keep-link/hypervisor-fw"
victim_before="$(stat -c '%U:%G:%a:%s' "${WORK}/keep-link.victim")"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_ARCH="amd64"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep-link"
    FIRMWARE_PATH="${WORK}/keep-link/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep-link.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep-link.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    mktemp() { printf '%s\n' "${WORK}/keep-link.src"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    curl() {
        local out=""
        while [ "$#" -gt 0 ]; do
            case "$1" in
                -o) out="$2"; shift 2 ;;
                *) shift ;;
            esac
        done
        head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}"
    }
    install_firmware
) > "${WORK}/keep-link.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "a symlinked keep candidate did not reinstall safely: $(cat "${WORK}/keep-link.log")"
[ -f "${WORK}/keep-link/hypervisor-fw" ] && [ ! -L "${WORK}/keep-link/hypervisor-fw" ] \
    || FAIL "a symlinked keep candidate left the link installed"
[ "$(sha256sum "${WORK}/keep-link/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "a symlinked keep candidate did not reinstall the pinned firmware"
[ "$(stat -c '%U:%G:%a:%s' "${WORK}/keep-link.victim")" = "${victim_before}" ] \
    || FAIL "the keep path changed the symlink victim's metadata"
if grep -qF 'keep-link.victim' "${WORK}/keep-link.chown" 2>/dev/null \
    || grep -qF 'keep-link.victim' "${WORK}/keep-link.chmod" 2>/dev/null \
    || grep -qF 'keep-link/hypervisor-fw' "${WORK}/keep-link.chown" 2>/dev/null \
    || grep -qF 'keep-link/hypervisor-fw' "${WORK}/keep-link.chmod" 2>/dev/null; then
    FAIL "the keep path chowned/chmodded a pathname instead of only the writer's inode"
fi

# A pin-identical file with the wrong owner/mode is not normalized in place:
# the keep path returns "not kept" and the exclusive writer reinstalls it.
mkdir -p "${WORK}/keep-meta"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep-meta/hypervisor-fw"
chmod 0600 "${WORK}/keep-meta/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_ARCH="amd64"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/keep-meta"
    FIRMWARE_PATH="${WORK}/keep-meta/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep-meta.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep-meta.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    mktemp() { printf '%s\n' "${WORK}/keep-meta.src"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    curl() {
        local out=""
        while [ "$#" -gt 0 ]; do
            case "$1" in
                -o) out="$2"; shift 2 ;;
                *) shift ;;
            esac
        done
        head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}"
    }
    install_firmware
) > "${WORK}/keep-meta.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "a wrongly-moded keep candidate was not reinstalled: $(cat "${WORK}/keep-meta.log")"
case "$(cat "${WORK}/keep-meta.log")" in
    *"keeping it"*) FAIL "a wrongly-moded candidate was kept/normalized in place" ;;
esac
[ "$(stat -c '%a' "${WORK}/keep-meta/hypervisor-fw")" = "644" ] \
    || FAIL "a wrongly-moded keep candidate was not reinstalled with 0644"
if grep -qF 'keep-meta/hypervisor-fw' "${WORK}/keep-meta.chown" 2>/dev/null \
    || grep -qF 'keep-meta/hypervisor-fw' "${WORK}/keep-meta.chmod" 2>/dev/null; then
    FAIL "a wrongly-moded keep candidate was normalized by pathname"
fi
grep -qE '^[^:]+:[^:]+ /proc/self/fd/[0-9]+$' "${WORK}/keep-meta.chown" 2>/dev/null \
    || FAIL "the reinstall did not chown through the held descriptor"
grep -qE '^0644 /proc/self/fd/[0-9]+$' "${WORK}/keep-meta.chmod" 2>/dev/null \
    || FAIL "the reinstall did not chmod through the held descriptor"

# The writer verifies expected size through the held descriptor and prints only
# the expected value.
mkdir -p "${WORK}/writer-size"
head -c 16 /dev/zero > "${WORK}/writer-size/src"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    firmware_atomic_install "${WORK}/writer-size/src" "${WORK}/writer-size/dest" 1 "${FIRMWARE_SIZE}" "${ZERO_SHA}"
) > "${WORK}/writer-size.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "the writer accepted a wrong-size body"
[ ! -e "${WORK}/writer-size/dest" ] || FAIL "a wrong-size writer left the destination"
[ ! -e "${WORK}/writer-size/src" ] || FAIL "a wrong-size writer leaked its source temp"
grep -qF "expected ${FIRMWARE_SIZE}-byte" "${WORK}/writer-size.log" \
    || FAIL "the writer did not report the expected size"
if grep -qE 'got [0-9]+|has size [0-9]+' "${WORK}/writer-size.log"; then
    FAIL "the writer printed the actual size read from a swappable pathname"
fi

# Same descriptor-side check for a wrong digest: only the expected digest may
# be printed, and the wrong body/source must be removed.
mkdir -p "${WORK}/writer-sha"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/writer-sha/src"
WRONG_SHA="$(printf 'not-the-pin' | sha256sum | awk '{print $1}')"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    firmware_atomic_install "${WORK}/writer-sha/src" "${WORK}/writer-sha/dest" 1 "${FIRMWARE_SIZE}" "${WRONG_SHA}"
) > "${WORK}/writer-sha.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "the writer accepted a wrong-digest body"
[ ! -e "${WORK}/writer-sha/dest" ] || FAIL "a wrong-digest writer left the destination"
[ ! -e "${WORK}/writer-sha/src" ] || FAIL "a wrong-digest writer leaked its source temp"
grep -qF "expected sha256 ${WRONG_SHA}" "${WORK}/writer-sha.log" \
    || FAIL "the writer did not report the expected digest"
if grep -qF "${ZERO_SHA}" "${WORK}/writer-sha.log"; then
    FAIL "the writer printed the actual digest read from a swappable pathname"
fi

# Post-writer swap regression: the caller must not reopen the destination for
# size/digest after the writer returns.
mkdir -p "${WORK}/leak"
printf 'root-only victim content\n' > "${WORK}/leak.victim"
VICTIM_SHA="$(sha256sum "${WORK}/leak.victim" | awk '{print $1}')"
VICTIM_SIZE="$(stat -c%s "${WORK}/leak.victim")"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_ARCH="amd64"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    FIRMWARE_PATH="${WORK}/leak/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    mktemp() { printf '%s\n' "${WORK}/leak.src"; }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    curl() {
        local out=""
        while [ "$#" -gt 0 ]; do
            case "$1" in
                -o) out="$2"; shift 2 ;;
                *) shift ;;
            esac
        done
        head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}"
    }
    # Simulate the destination being swapped after the writer returns.
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    firmware_atomic_install() {
        rm -f -- "${FIRMWARE_PATH}"
        ln -s "${WORK}/leak.victim" "${FIRMWARE_PATH}"
    }
    install_firmware
) > "${WORK}/leak.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "the post-writer swap regression aborted unexpectedly: $(cat "${WORK}/leak.log")"
grep -qF "(${FIRMWARE_SIZE} bytes)" "${WORK}/leak.log" \
    || FAIL "the success log did not carry the expected size"
if grep -qF "${VICTIM_SHA}" "${WORK}/leak.log"; then
    FAIL "the caller disclosed a root-only victim's digest after the writer returned"
fi
if grep -qF "(${VICTIM_SIZE} bytes)" "${WORK}/leak.log"; then
    FAIL "the caller disclosed a root-only victim's size after the writer returned"
fi
[ "$(cat "${WORK}/leak.victim")" = "root-only victim content" ] \
    || FAIL "the post-writer swap modified the victim"

# Mismatched (legacy-sized) firmware is replaced by the verified download.
mkdir -p "${WORK}/upgrade"
head -c "${LEGACY_SIZE}" /dev/zero > "${WORK}/upgrade/hypervisor-fw"
out=""
if run_install upgrade amd64 good; then
    [ "$(stat -c%s "${WORK}/upgrade/hypervisor-fw")" -eq "${FIRMWARE_SIZE}" ] \
        || FAIL "legacy firmware was not replaced with the pinned size"
    [ "$(sha256sum "${WORK}/upgrade/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
        || FAIL "legacy firmware was not replaced with the pinned digest"
    case "${out}" in
        *"replaced with the verified pin"*) ;;
        *) FAIL "replacement did not log the pinned replacement; output: ${out}" ;;
    esac
else
    FAIL "legacy firmware was not replaced: ${out}"
fi

# Mismatched firmware plus a failed download aborts and keeps the file untouched.
mkdir -p "${WORK}/nofetch"
head -c "${LEGACY_SIZE}" /dev/zero > "${WORK}/nofetch/hypervisor-fw"
out=""
if run_install nofetch amd64 fail; then
    FAIL "a failed replacement download did not abort the install"
else
    case "${out}" in
        *"was left untouched"*) ;;
        *) FAIL "failed replacement did not explain the untouched firmware; output: ${out}" ;;
    esac
fi
[ "$(stat -c%s "${WORK}/nofetch/hypervisor-fw")" -eq "${LEGACY_SIZE}" ] \
    || FAIL "a failed replacement download altered the existing firmware"

# A directory destination is rejected instead of swallowing the staged file.
prepare_dir_dest() { mkdir -p hypervisor-fw; }
out=""
if run_install dir-dest amd64 good prepare_dir_dest; then
    FAIL "a directory firmware destination was accepted"
else
    case "${out}" in
        *"not a regular file"*) ;;
        *) FAIL "directory destination did not explain the refusal; output: ${out}" ;;
    esac
fi
[ -d "${WORK}/dir-dest/hypervisor-fw" ] || FAIL "directory destination was modified"
[ ! -e "${WORK}/dir-dest.src" ] || FAIL "a directory destination left the root download temp behind"
[ -z "$(find "${WORK}/dir-dest" -name 'hypervisor-fw.new.*' -print -quit)" ] \
    || FAIL "a directory destination left a staged file behind"

# A symlink to a directory is rejected the same way and its target is untouched.
prepare_link_dest() { mkdir -p real-dir; ln -s real-dir hypervisor-fw; }
out=""
if run_install link-dest amd64 good prepare_link_dest; then
    FAIL "a symlink-to-directory firmware destination was accepted"
else
    case "${out}" in
        *"not a regular file"*) ;;
        *) FAIL "symlink-to-directory destination did not explain the refusal; output: ${out}" ;;
    esac
fi
[ -L "${WORK}/link-dest/hypervisor-fw" ] || FAIL "symlink-to-directory destination was modified"
[ ! -e "${WORK}/link-dest.src" ] || FAIL "a symlink-to-directory destination left the root download temp behind"
[ -z "$(find "${WORK}/link-dest/real-dir" -mindepth 1 -print -quit)" ] \
    || FAIL "symlink-to-directory destination target was written through"

# A symlink to a regular file is replaced by the pinned regular file: the
# exclusive write unlinks the link, never its target.
prepare_link_file_dest() {
    printf 'link target untouched\n' > target.fd
    ln -s target.fd hypervisor-fw
}
out=""
if run_install link-file-dest amd64 good prepare_link_file_dest; then
    [ -f "${WORK}/link-file-dest/hypervisor-fw" ] || FAIL "symlink-to-file destination is not a regular file"
    [ ! -L "${WORK}/link-file-dest/hypervisor-fw" ] || FAIL "symlink-to-file destination was kept as a symlink"
    [ "$(sha256sum "${WORK}/link-file-dest/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
        || FAIL "symlink-to-file destination was not replaced with the pinned body"
    [ "$(cat "${WORK}/link-file-dest/target.fd")" = "link target untouched" ] \
        || FAIL "symlink-to-file replacement modified the link target"
else
    FAIL "a symlink-to-regular-file destination failed: ${out}"
fi

# No path-based staging may exist at all: nothing ending in .chv-fw.* or
# hypervisor-fw.new.$$ may be created in the destination directory.
[ -z "$(find "${WORK}/good" -maxdepth 1 \( -name '.chv-fw.*' -o -name 'hypervisor-fw.new.*' \) -print -quit)" ] \
    || FAIL "a path-based firmware staging artifact was created"

# Destination recreated after the helper's unlink (simulated attacker win):
# the write must fail closed via the inode check, not install the attacker's
# symlink, and the symlink target must be untouched.
printf 'race target untouched\n' > "${WORK}/race.race-target"
out=""
if run_install race amd64 race; then
    FAIL "a destination replaced during install was accepted"
else
    case "${out}" in
        *"was replaced during install"*) ;;
        *) FAIL "a raced destination did not fail closed; output: ${out}" ;;
    esac
fi
[ ! -e "${WORK}/race/hypervisor-fw" ] && [ ! -L "${WORK}/race/hypervisor-fw" ] \
    || FAIL "a raced destination left the attacker's path installed"
[ "$(cat "${WORK}/race.race-target")" = "race target untouched" ] \
    || FAIL "a raced install wrote through the attacker symlink"
[ -z "$(find "${WORK}/race" -maxdepth 1 -name '.chv-fw.*' -print -quit)" ] \
    || FAIL "a raced install left a path-based staging artifact"

if [ "${failures}" -ne 0 ]; then
    echo "${failures} quick-install firmware pin contract failure(s)." >&2
    exit 1
fi

echo "quick-install firmware pin contract test passed."

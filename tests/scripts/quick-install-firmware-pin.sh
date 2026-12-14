#!/bin/bash
# Firmware pin and upgrade contract for scripts/quick-install.sh (#1002).
#
# quick-install.sh is a supported install path, so it must provision the same
# Cloud Hypervisor edk2 UEFI pin as scripts/install.sh: size+digest verified,
# a match kept (owner/mode normalised), a mismatch replaced atomically, and a
# failed replacement aborting the install. quick-install.sh supports sourcing,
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

# Matching existing firmware is kept without a download, and owner/mode are
# normalised (a matching root:root 0600 file would be unreadable by chv).
mkdir -p "${WORK}/keep"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep/hypervisor-fw"
out=""
if run_install keep amd64 fail; then
    case "${out}" in
        *"matches the pinned"*) ;;
        *) FAIL "matching firmware did not log an idempotent keep; output: ${out}" ;;
    esac
else
    FAIL "matching firmware was not kept: ${out}"
fi
grep -qE '^chv:chv /proc/self/fd/[0-9]+$' "${WORK}/keep.chown" 2>/dev/null \
    || FAIL "kept firmware was not chowned through the held descriptor"
grep -qE '^0644 /proc/self/fd/[0-9]+$' "${WORK}/keep.chmod" 2>/dev/null \
    || FAIL "kept firmware was not chmod 0644 through the held descriptor"
if grep -qF "${WORK}/keep/hypervisor-fw" "${WORK}/keep.chown" 2>/dev/null \
    || grep -qF "${WORK}/keep/hypervisor-fw" "${WORK}/keep.chmod" 2>/dev/null; then
    FAIL "kept firmware was chowned/chmodded by path instead of the held descriptor"
fi

# Review regression: swap the verified file for a symlink to a root-only victim
# between the pin check and the privileged normalisation. The fd-based keep
# path must not chown/chmod the victim; it must notice the swap, fall through
# to the exclusive install, and still land the pinned firmware.
mkdir -p "${WORK}/keep-race"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep-race/hypervisor-fw"
printf 'victim untouched\n' > "${WORK}/keep-race.victim"
chmod 0600 "${WORK}/keep-race.victim"
victim_before="$(stat -c '%U:%G:%a:%s' "${WORK}/keep-race.victim")"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_ARCH="amd64"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/keep-race"
    FIRMWARE_PATH="${WORK}/keep-race/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chown() {
        printf '%s\n' "$*" >> "${WORK}/keep-race.chown"
        if [ ! -e "${WORK}/keep-race.swapped" ]; then
            : > "${WORK}/keep-race.swapped"
            rm -f -- "${WORK}/keep-race/hypervisor-fw"
            ln -s "${WORK}/keep-race.victim" "${WORK}/keep-race/hypervisor-fw"
        fi
        command chown "$@" 2>/dev/null || true
        return 0
    }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    chmod() {
        printf '%s\n' "$*" >> "${WORK}/keep-race.chmod"
        command chmod "$@" 2>/dev/null || true
    }
    # shellcheck disable=SC2317  # invoked indirectly by install_firmware.
    mktemp() { printf '%s\n' "${WORK}/keep-race.src"; }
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
) > "${WORK}/keep-race.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "a swapped keep candidate did not reinstall safely: $(cat "${WORK}/keep-race.log")"
[ -f "${WORK}/keep-race/hypervisor-fw" ] && [ ! -L "${WORK}/keep-race/hypervisor-fw" ] \
    || FAIL "a swapped keep candidate left the attacker symlink installed"
[ "$(sha256sum "${WORK}/keep-race/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "a swapped keep candidate did not reinstall the pinned firmware"
[ "$(cat "${WORK}/keep-race.victim")" = "victim untouched" ] \
    || FAIL "the fd-based keep path wrote through a swapped symlink"
[ "$(stat -c '%U:%G:%a:%s' "${WORK}/keep-race.victim")" = "${victim_before}" ] \
    || FAIL "the fd-based keep path changed the swapped victim's metadata"
if grep -qF 'keep-race.victim' "${WORK}/keep-race.chown" 2>/dev/null \
    || grep -qF 'keep-race.victim' "${WORK}/keep-race.chmod" 2>/dev/null \
    || grep -qF 'keep-race/hypervisor-fw' "${WORK}/keep-race.chown" 2>/dev/null \
    || grep -qF 'keep-race/hypervisor-fw' "${WORK}/keep-race.chmod" 2>/dev/null; then
    FAIL "the fd-based keep path chowned/chmodded a pathname instead of the held inode"
fi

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

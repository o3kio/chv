#!/bin/bash
# Firmware pin and upgrade contract for scripts/install.sh (#1002).
#
# The shipped installer must provision the Cloud Hypervisor edk2 UEFI build
# (ch-97eeb7b09) for both architectures, keep a matching artifact only when it
# already has chv:chv 0644 (no privileged normalisation), atomically replace a
# mismatch, and fail closed on a size/digest mismatch or an unusable destination
# without leaving staged files behind.
# The pin block is extracted rather than sourced so the aarch64 row stays
# testable on x86_64 hosts (install.sh intentionally refuses arm64 at startup,
# #647). Behaviour is exercised against the real download_firmware() with a
# stubbed curl, so this test needs no network.
#
# A bind-mounted firmware destination fails mv with EBUSY; that path cannot be
# staged in unprivileged CI. It is covered by the same `mv -fT` failure branch
# as the directory/symlink cases and by the explicit staged-file cleanup.
#
# Usage: ./tests/scripts/install-firmware-pin.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
INSTALL="${REPO_ROOT}/scripts/install.sh"

failures=0
FAIL() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

# The pin block is self-contained: release, path, per-arch case, URL. Extracting
# it keeps the aarch64 assertion meaningful on an amd64 test host.
PIN_BLOCK="$(sed -n '/^FIRMWARE_RELEASE=/,/^FIRMWARE_URL=/p' "${INSTALL}")"
if [ -z "${PIN_BLOCK}" ]; then
    FAIL "could not extract the firmware pin block from ${INSTALL}"
fi

check_pin() {
    local arch="$1" want_url="$2" want_sha="$3" want_size="$4" want_asset="$5"
    local out status
    set +e
    out="$(bash -c '
        set -euo pipefail
        FIRMWARE_ARCH="$1"
        CHV_DATA_DIR="$2"
        eval "$3"
        printf "%s\n" "${FIRMWARE_URL}" "${FIRMWARE_SHA256}" "${FIRMWARE_SIZE}" "${FIRMWARE_PATH}" "${FIRMWARE_ASSET}"
    ' _ "${arch}" "/var/lib/chv" "${PIN_BLOCK}" 2>&1)"
    status=$?
    set -e
    if [ "${status}" -ne 0 ]; then
        FAIL "firmware pin block failed for ${arch}: ${out}"
        return
    fi
    local got_url got_sha got_size got_path got_asset
    { read -r got_url; read -r got_sha; read -r got_size; read -r got_path; read -r got_asset; } <<<"${out}"
    [ "${got_url}" = "${want_url}" ] || FAIL "${arch} firmware URL is '${got_url}', expected '${want_url}'"
    [ "${got_sha}" = "${want_sha}" ] || FAIL "${arch} firmware sha256 is '${got_sha}', expected '${want_sha}'"
    [ "${got_size}" = "${want_size}" ] || FAIL "${arch} firmware size is '${got_size}', expected '${want_size}'"
    [ "${got_path}" = "/var/lib/chv/hypervisor-fw" ] || FAIL "${arch} firmware path is '${got_path}', expected /var/lib/chv/hypervisor-fw"
    [ "${got_asset}" = "${want_asset}" ] || FAIL "${arch} firmware asset is '${got_asset}', expected '${want_asset}'"
}

check_pin x86_64 \
    "https://github.com/cloud-hypervisor/edk2/releases/download/ch-97eeb7b09/CLOUDHV.fd" \
    "dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624" \
    "4194304" \
    "CLOUDHV.fd"

check_pin aarch64 \
    "https://github.com/cloud-hypervisor/edk2/releases/download/ch-97eeb7b09/CLOUDHV_EFI.fd" \
    "13cf4eddc44f3fac4e223b54bcf958de99539297fee8b61cca2605ab5b5009fb" \
    "3145728" \
    "CLOUDHV_EFI.fd"

# install.sh refuses non-x86_64 hosts at startup (#647), so the sourced
# behaviour tests only run where the installer itself runs.
if [ "$(uname -m)" != "x86_64" ]; then
    echo "SKIP: firmware download behaviour tests run on x86_64 only."
    if [ "${failures}" -ne 0 ]; then
        echo "${failures} firmware pin contract failure(s)." >&2
        exit 1
    fi
    echo "install firmware pin contract test passed."
    exit 0
fi

# Source the installer functions without running main. This must happen BEFORE
# the test cleanup trap: scripts/install.sh defines its own `cleanup`, and a
# trap installed earlier would be replaced. CHV_DB_PATH keeps the sourced
# cleanup away from any real database.
#
# The environment-supplied override flag must not survive sourcing: with
# FIRMWARE_OVERRIDE_USED=1 and no /root/CLOUDHV.fd the installer would otherwise
# report success without provisioning firmware.
unset FIRMWARE_OVERRIDE_USED
export FIRMWARE_OVERRIDE_USED=1
# shellcheck source=/dev/null
source "${INSTALL}" >/dev/null 2>&1
if [ "${FIRMWARE_OVERRIDE_USED}" != "0" ]; then
    FAIL "sourcing install.sh did not reset an exported FIRMWARE_OVERRIDE_USED"
fi
unset FIRMWARE_OVERRIDE_USED

WORK="$(mktemp -d)"
# shellcheck disable=SC2034  # consumed by the sourced install.sh cleanup.
CHV_DB_PATH="${WORK}/does-not-exist.db"
cleanup() { rm -rf "${WORK}"; }
trap cleanup EXIT

ZERO_SHA="$(head -c "${FIRMWARE_SIZE}" /dev/zero | sha256sum | awk '{print $1}')"
LEGACY_SIZE=134536

# Shared curl body writer: the stub is defined per case so each case can
# choose its failure mode or record that it was never called.
curl_write_body() {
    local out=""
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -o) out="$2"; shift 2 ;;
            *) shift ;;
        esac
    done
    head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}"
}

# run_download <name> <mode> [prepare-fn]
# Modes: good, wrong-size, wrong-digest, fail. prepare-fn may build a special
# destination (directory, symlink) under ${WORK}/<name> beforehand.
run_download() {
    local name="$1" mode="$2" prepare="${3:-}"
    local dir="${WORK}/${name}"
    local dest="${dir}/hypervisor-fw"
    mkdir -p "${dir}"
    if [ -n "${prepare}" ]; then
        ( cd "${dir}" && "${prepare}" )
    fi
    set +e
    (
        CHV_DATA_DIR="${dir}"
        FIRMWARE_PATH="${dest}"
        FIRMWARE_SHA256="${ZERO_SHA}"
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        chmod() { :; }
        # The download temp is caller-owned (root-only). Name it under WORK so
        # the test can assert it is removed on every failure path.
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        mktemp() { printf '%s\n' "${WORK}/${name}.src"; }
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        curl() {
            case "${mode}" in
                good|race) curl_write_body "$@" ;;
                wrong-size) head -c 16 /dev/zero > "${@: -1}" ;;
                wrong-digest) head -c "${FIRMWARE_SIZE}" /dev/zero | tr '\0' 'x' > "${@: -1}" ;;
                fail) return 1 ;;
                *) : ;;
            esac
            return 0
        }
        if [ "${mode}" = "race" ]; then
            # Simulate an attacker recreating the destination after the helper
            # unlinks it: the post-write inode check must fail closed.
            # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
            cat() {
                head -c "${FIRMWARE_SIZE}" /dev/zero
                rm -f -- "${dest}"
                ln -s "${WORK}/${name}.race-target" "${dest}"
                return 0
            }
        fi
        download_firmware
    ) > "${WORK}/${name}.log" 2>&1
    status=$?
    set -e
    out="$(cat "${WORK}/${name}.log")"
}

# Fresh install: wrong size and wrong digest abort, leaving nothing behind.
out=""
run_download wrong-size wrong-size
[ "${status}" -ne 0 ] || FAIL "download_firmware accepted a wrong-size body"
case "${out}" in
    *"size mismatch"*) ;;
    *) FAIL "wrong-size body did not report a size mismatch; output: ${out}" ;;
esac
[ ! -e "${WORK}/wrong-size/hypervisor-fw" ] || FAIL "wrong-size body left firmware at the destination"

out=""
run_download wrong-digest wrong-digest
[ "${status}" -ne 0 ] || FAIL "download_firmware accepted a wrong-digest body"
case "${out}" in
    *"digest mismatch"*) ;;
    *) FAIL "wrong-digest body did not report a digest mismatch; output: ${out}" ;;
esac
[ ! -e "${WORK}/wrong-digest/hypervisor-fw" ] || FAIL "wrong-digest body left firmware at the destination"

# A fresh install whose download fails warns and continues (VMs can use
# direct-kernel boot); this also proves the normal download path still runs
# after an exported FIRMWARE_OVERRIDE_USED was reset.
out=""
run_download no-firmware fail
[ "${status}" -eq 0 ] || FAIL "fresh-install download failure should warn, not abort: ${out}"
case "${out}" in
    *"No firmware will be present"*) ;;
    *) FAIL "fresh-install download failure did not warn; output: ${out}" ;;
esac
[ ! -e "${WORK}/no-firmware/hypervisor-fw" ] || FAIL "failed fresh download created firmware"

# Verified success installs the staged file at the destination.
out=""
run_download good good
[ "${status}" -eq 0 ] || FAIL "a verified firmware body was not installed: ${out}"
[ -f "${WORK}/good/hypervisor-fw" ] || FAIL "a verified firmware body was not installed"
[ "$(sha256sum "${WORK}/good/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "the installed firmware does not match the verified body"

# Matching firmware that already has chv:chv 0644 is kept without a download
# and without any privileged metadata operation (no path-based chown/chmod).
mkdir -p "${WORK}/keep"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep/hypervisor-fw"
chmod 0644 "${WORK}/keep/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep"
    FIRMWARE_PATH="${WORK}/keep/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    download_firmware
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
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep-link"
    FIRMWARE_PATH="${WORK}/keep-link/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep-link.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep-link.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { curl_write_body "$@"; }
    download_firmware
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
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep-meta"
    FIRMWARE_PATH="${WORK}/keep-meta/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep-meta.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep-meta.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { curl_write_body "$@"; }
    download_firmware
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

# The writer verifies expected size/digest through the held descriptor and its
# failure messages print only expected values, never actual content metadata.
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
case "$(cat "${WORK}/writer-size.log")" in
    *"expected ${FIRMWARE_SIZE}-byte"*) ;;
    *) FAIL "the writer did not report the expected size; output: $(cat "${WORK}/writer-size.log")" ;;
esac
if grep -qE 'got [0-9]+|has size [0-9]+' "${WORK}/writer-size.log"; then
    FAIL "the writer printed the actual size read from a swappable pathname"
fi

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
# size/digest after the writer returns. Simulate a writer that leaves a symlink
# to a root-only victim at the destination; the success log must carry only the
# expected size and must never disclose the victim's size or digest.
mkdir -p "${WORK}/leak"
printf 'root-only victim content\n' > "${WORK}/leak.victim"
VICTIM_SHA="$(sha256sum "${WORK}/leak.victim" | awk '{print $1}')"
VICTIM_SIZE="$(stat -c%s "${WORK}/leak.victim")"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/leak"
    FIRMWARE_PATH="${WORK}/leak/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { curl_write_body "$@"; }
    # Simulate the destination being swapped after the writer returns.
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    firmware_atomic_install() {
        rm -f -- "${FIRMWARE_PATH}"
        ln -s "${WORK}/leak.victim" "${FIRMWARE_PATH}"
    }
    download_firmware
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
run_download upgrade good
[ "${status}" -eq 0 ] || FAIL "legacy firmware was not replaced: ${out}"
[ "$(stat -c%s "${WORK}/upgrade/hypervisor-fw")" -eq "${FIRMWARE_SIZE}" ] \
    || FAIL "legacy firmware was not replaced with the pinned size"
[ "$(sha256sum "${WORK}/upgrade/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "legacy firmware was not replaced with the pinned digest"
case "${out}" in
    *"replaced with the verified pin"*) ;;
    *) FAIL "replacement did not log the pinned replacement; output: ${out}" ;;
esac

# Mismatched firmware plus a failed download aborts and keeps the file.
mkdir -p "${WORK}/nofetch"
head -c "${LEGACY_SIZE}" /dev/zero > "${WORK}/nofetch/hypervisor-fw"
out=""
run_download nofetch fail
[ "${status}" -ne 0 ] || FAIL "a failed replacement download did not abort the install"
case "${out}" in
    *"was left untouched"*) ;;
    *) FAIL "failed replacement did not explain the untouched firmware; output: ${out}" ;;
esac
[ "$(stat -c%s "${WORK}/nofetch/hypervisor-fw")" -eq "${LEGACY_SIZE}" ] \
    || FAIL "a failed replacement download altered the existing firmware"

# A directory destination is rejected instead of swallowing the staged file.
prepare_dir_dest() { mkdir -p hypervisor-fw; }
out=""
run_download dir-dest good prepare_dir_dest
[ "${status}" -ne 0 ] || FAIL "a directory firmware destination was accepted"
case "${out}" in
    *"not a regular file"*) ;;
    *) FAIL "directory destination did not explain the refusal; output: ${out}" ;;
esac
[ -d "${WORK}/dir-dest/hypervisor-fw" ] || FAIL "directory destination was modified"
[ ! -e "${WORK}/dir-dest.src" ] || FAIL "a directory destination left the root download temp behind"
[ -z "$(find "${WORK}/dir-dest" -name 'hypervisor-fw.new.*' -print -quit)" ] \
    || FAIL "a directory destination left a staged file behind"

# A symlink to a directory is rejected the same way and its target is untouched.
prepare_link_dest() { mkdir -p real-dir; ln -s real-dir hypervisor-fw; }
out=""
run_download link-dest good prepare_link_dest
[ "${status}" -ne 0 ] || FAIL "a symlink-to-directory firmware destination was accepted"
case "${out}" in
    *"not a regular file"*) ;;
    *) FAIL "symlink-to-directory destination did not explain the refusal; output: ${out}" ;;
esac
[ -L "${WORK}/link-dest/hypervisor-fw" ] || FAIL "symlink-to-directory destination was modified"
[ ! -e "${WORK}/link-dest.src" ] || FAIL "a symlink-to-directory destination left the root download temp behind"
[ -z "$(find "${WORK}/link-dest/real-dir" -mindepth 1 -print -quit)" ] \
    || FAIL "symlink-to-directory destination target was written through"

# A symlink to a regular file is accepted as a destination and replaced by the
# pinned regular file: the exclusive write unlinks the link, never its target.
prepare_link_file_dest() {
    printf 'link target untouched\n' > target.fd
    ln -s target.fd hypervisor-fw
}
out=""
run_download link-file-dest good prepare_link_file_dest
[ "${status}" -eq 0 ] || FAIL "a symlink-to-regular-file destination failed: ${out}"
[ -f "${WORK}/link-file-dest/hypervisor-fw" ] || FAIL "symlink-to-file destination is not a regular file"
[ ! -L "${WORK}/link-file-dest/hypervisor-fw" ] || FAIL "symlink-to-file destination was kept as a symlink"
[ "$(sha256sum "${WORK}/link-file-dest/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "symlink-to-file destination was not replaced with the pinned body"
[ "$(cat "${WORK}/link-file-dest/target.fd")" = "link target untouched" ] \
    || FAIL "symlink-to-file replacement modified the link target"

# No path-based staging may exist at all: nothing ending in .chv-fw.* or
# hypervisor-fw.new.$$ may be created in the destination directory, because a
# chv-writable parent lets the service user swap such a path.
[ -z "$(find "${WORK}/good" -maxdepth 1 \( -name '.chv-fw.*' -o -name 'hypervisor-fw.new.*' \) -print -quit)" ] \
    || FAIL "a path-based firmware staging artifact was created"

# Destination recreated after the helper's unlink (simulated attacker win):
# the write must fail closed via the inode check, not install the attacker's
# symlink, and the symlink target must be untouched.
printf 'race target untouched\n' > "${WORK}/race.race-target"
out=""
run_download race race
[ "${status}" -ne 0 ] || FAIL "a destination replaced during install was accepted"
case "${out}" in
    *"was replaced during install"*) ;;
    *) FAIL "a raced destination did not fail closed; output: ${out}" ;;
esac
[ ! -e "${WORK}/race/hypervisor-fw" ] && [ ! -L "${WORK}/race/hypervisor-fw" ] \
    || FAIL "a raced destination left the attacker's path installed"
[ "$(cat "${WORK}/race.race-target")" = "race target untouched" ] \
    || FAIL "a raced install wrote through the attacker symlink"
[ -z "$(find "${WORK}/race" -maxdepth 1 -name '.chv-fw.*' -print -quit)" ] \
    || FAIL "a raced install left a path-based staging artifact"

# copy_firmware(): an explicitly supplied override wins, is logged as
# unchecked, and download_firmware() leaves it alone (curl must not run).
mkdir -p "${WORK}/override"
printf 'local override firmware\n' > "${WORK}/override/CLOUDHV.fd"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override/hypervisor-fw"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${WORK}/override/CLOUDHV.fd"
    [ "${FIRMWARE_OVERRIDE_USED}" = "1" ] || exit 4
    download_firmware
) > "${WORK}/override.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "copy_firmware/download_firmware override path failed: $(cat "${WORK}/override.log")"
[ "$(cat "${WORK}/override/hypervisor-fw")" = "local override firmware" ] \
    || FAIL "copy_firmware did not install the override"
case "$(cat "${WORK}/override.log")" in
    *"unchecked local override"*) ;;
    *) FAIL "copy_firmware did not log the override as unchecked; output: $(cat "${WORK}/override.log")" ;;
esac
case "$(cat "${WORK}/override.log")" in
    *"override; leaving it"*) ;;
    *) FAIL "download_firmware did not leave the override in place; output: $(cat "${WORK}/override.log")" ;;
esac

# The override must use the same atomic path: a symlink at the destination is
# replaced as a link and its target is never written through.
mkdir -p "${WORK}/override-link"
printf 'local override firmware\n' > "${WORK}/override-link/CLOUDHV.fd"
printf 'override target untouched\n' > "${WORK}/override-link/target.fd"
ln -s target.fd "${WORK}/override-link/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override-link"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override-link/hypervisor-fw"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${WORK}/override-link/CLOUDHV.fd"
    download_firmware
) > "${WORK}/override-link.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "override symlink path failed: $(cat "${WORK}/override-link.log")"
[ -f "${WORK}/override-link/hypervisor-fw" ] || FAIL "override symlink destination is not a regular file"
[ ! -L "${WORK}/override-link/hypervisor-fw" ] || FAIL "override kept the destination as a symlink"
[ "$(cat "${WORK}/override-link/hypervisor-fw")" = "local override firmware" ] \
    || FAIL "override did not install its content over the link"
[ "$(cat "${WORK}/override-link/target.fd")" = "override target untouched" ] \
    || FAIL "override wrote through the symlink into its target"

if [ "${failures}" -ne 0 ]; then
    echo "${failures} firmware pin contract failure(s)." >&2
    exit 1
fi

echo "install firmware pin contract test passed."

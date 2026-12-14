#!/bin/bash
# Firmware pin contract for scripts/install.sh (#1002).
#
# The shipped installer must provision the Cloud Hypervisor edk2 UEFI build
# (ch-97eeb7b09) for both architectures, and must fail closed on a size or
# digest mismatch without leaving firmware at the destination. The pin block
# is extracted rather than sourced so the aarch64 row stays testable on x86_64
# hosts (install.sh intentionally refuses arm64 at startup, #647). The
# fail-closed behaviour is exercised against the real download_firmware() with
# a stubbed curl, so this test needs no network.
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
# shellcheck source=/dev/null
source "${INSTALL}" >/dev/null 2>&1

WORK="$(mktemp -d)"
# shellcheck disable=SC2034  # consumed by the sourced install.sh cleanup.
CHV_DB_PATH="${WORK}/does-not-exist.db"
cleanup() { rm -rf "${WORK}"; }
trap cleanup EXIT

# Fail-closed behaviour: run the real download_firmware() with a curl stub that
# returns a wrong-size or wrong-content body. The installer must abort and must
# not create the destination file. `good` proves the verify-then-install path.
run_download() {
    local mode="$1"
    local dir="${WORK}/${mode}"
    local dest="${dir}/hypervisor-fw"
    mkdir -p "${dir}"
    set +e
    (
        CHV_DATA_DIR="${dir}"
        FIRMWARE_PATH="${dest}"
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        curl() {
            local out=""
            while [ "$#" -gt 0 ]; do
                case "$1" in
                    -o) out="$2"; shift 2 ;;
                    *) shift ;;
                esac
            done
            case "${mode}" in
                wrong-size) head -c 16 /dev/zero > "${out}" ;;
                wrong-digest) head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}" ;;
                good) head -c "${FIRMWARE_SIZE}" /dev/zero > "${out}" ;;
                *) : > "${out}" ;;
            esac
            return 0
        }
        if [ "${mode}" = "good" ]; then
            # Match the overridden pin to the stub body so the success path
            # proves "verify, then install".
            FIRMWARE_SHA256="$(head -c "${FIRMWARE_SIZE}" /dev/zero | sha256sum | awk '{print $1}')"
        fi
        download_firmware
    ) > "${WORK}/${mode}.log" 2>&1
    local status=$?
    set -e
    out="$(cat "${WORK}/${mode}.log")"
    if [ "${status}" -eq 0 ]; then
        FAIL "download_firmware accepted the ${mode} firmware body"
    fi
    if [ -e "${dest}" ]; then
        FAIL "download_firmware left firmware at the destination for the ${mode} body"
    fi
}

out=""
run_download wrong-size
case "${out}" in
    *"size mismatch"*) ;;
    *) FAIL "wrong-size body did not report a size mismatch; output: ${out}" ;;
esac

run_download wrong-digest
case "${out}" in
    *"digest mismatch"*) ;;
    *) FAIL "wrong-digest body did not report a digest mismatch; output: ${out}" ;;
esac

# The success path is separate: it must install, so its expected status is 0.
mkdir -p "${WORK}/good"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced download_firmware.
    CHV_DATA_DIR="${WORK}/good"
    # shellcheck disable=SC2034  # consumed by the sourced download_firmware.
    FIRMWARE_PATH="${WORK}/good/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced download_firmware.
    FIRMWARE_SHA256="$(head -c "${FIRMWARE_SIZE}" /dev/zero | sha256sum | awk '{print $1}')"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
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
    download_firmware
) > "${WORK}/good.log" 2>&1
status=$?
set -e
if [ "${status}" -ne 0 ]; then
    FAIL "a verified firmware body was not installed: $(cat "${WORK}/good.log")"
fi
if [ ! -f "${WORK}/good/hypervisor-fw" ]; then
    FAIL "a verified firmware body was not installed"
fi

# Upgrade path (#1002): a legacy rust-hypervisor-firmware artifact is 134536
# bytes. A matching file must be kept without a download; a mismatched one must
# be replaced atomically; a mismatched one whose replacement cannot be fetched
# must abort loudly instead of being kept silently.
ZERO_SHA="$(head -c "${FIRMWARE_SIZE}" /dev/zero | sha256sum | awk '{print $1}')"
LEGACY_SIZE=134536

# A. Matching existing firmware is kept and curl is never called.
mkdir -p "${WORK}/keep"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep/hypervisor-fw"
set +e
(
    CHV_DATA_DIR="${WORK}/keep"
    FIRMWARE_PATH="${WORK}/keep/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    download_firmware
) > "${WORK}/keep.log" 2>&1
status=$?
set -e
if [ "${status}" -ne 0 ]; then
    FAIL "matching firmware was not kept: $(cat "${WORK}/keep.log")"
fi
case "$(cat "${WORK}/keep.log")" in
    *"matches the pinned"*) ;;
    *) FAIL "matching firmware did not log an idempotent keep; output: $(cat "${WORK}/keep.log")" ;;
esac

# B. Mismatched (legacy-sized) firmware is replaced by the verified download.
mkdir -p "${WORK}/upgrade"
head -c "${LEGACY_SIZE}" /dev/zero > "${WORK}/upgrade/hypervisor-fw"
set +e
(
    CHV_DATA_DIR="${WORK}/upgrade"
    FIRMWARE_PATH="${WORK}/upgrade/hypervisor-fw"
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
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
    download_firmware
) > "${WORK}/upgrade.log" 2>&1
status=$?
set -e
if [ "${status}" -ne 0 ]; then
    FAIL "legacy firmware was not replaced: $(cat "${WORK}/upgrade.log")"
fi
if [ "$(stat -c%s "${WORK}/upgrade/hypervisor-fw" 2>/dev/null || echo 0)" -ne "${FIRMWARE_SIZE}" ]; then
    FAIL "legacy firmware was not replaced with the pinned size"
fi
if [ "$(sha256sum "${WORK}/upgrade/hypervisor-fw" | awk '{print $1}')" != "${ZERO_SHA}" ]; then
    FAIL "legacy firmware was not replaced with the pinned digest"
fi
case "$(cat "${WORK}/upgrade.log")" in
    *"replaced with the verified pin"*) ;;
    *) FAIL "replacement did not log the pinned replacement; output: $(cat "${WORK}/upgrade.log")" ;;
esac

# C. Mismatched firmware plus a failed download aborts and keeps the file.
mkdir -p "${WORK}/nofetch"
head -c "${LEGACY_SIZE}" /dev/zero > "${WORK}/nofetch/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced download_firmware.
    CHV_DATA_DIR="${WORK}/nofetch"
    # shellcheck disable=SC2034  # consumed by the sourced download_firmware.
    FIRMWARE_PATH="${WORK}/nofetch/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced download_firmware.
    FIRMWARE_SHA256="${ZERO_SHA}"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { return 1; }
    download_firmware
) > "${WORK}/nofetch.log" 2>&1
status=$?
set -e
if [ "${status}" -eq 0 ]; then
    FAIL "a failed replacement download did not abort the install"
fi
case "$(cat "${WORK}/nofetch.log")" in
    *"was left untouched"*) ;;
    *) FAIL "failed replacement did not explain the untouched firmware; output: $(cat "${WORK}/nofetch.log")" ;;
esac
if [ "$(stat -c%s "${WORK}/nofetch/hypervisor-fw" 2>/dev/null || echo 0)" -ne "${LEGACY_SIZE}" ]; then
    FAIL "a failed replacement download altered the existing firmware"
fi

if [ "${failures}" -ne 0 ]; then
    echo "${failures} firmware pin contract failure(s)." >&2
    exit 1
fi

echo "install firmware pin contract test passed."

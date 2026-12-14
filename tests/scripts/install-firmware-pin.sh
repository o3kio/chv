#!/bin/bash
# Firmware pin and upgrade contract for scripts/install.sh (#1002).
#
# The shipped installer must provision the Cloud Hypervisor edk2 UEFI build
# (ch-97eeb7b09) for both architectures, keep a matching artifact only when it
# already has chv:chv 0644 (no privileged normalisation), atomically replace a
# mismatch, and fail closed on a size/digest mismatch or an unusable destination
# without leaving staged files behind. Firmware overrides are explicit
# (INSTALL_CHV_FIRMWARE_OVERRIDE): a bare /root/CLOUDHV.fd is ignored, and every
# installed firmware writes a root-owned /etc/chv/firmware-provenance.json
# audit record. An explicitly named override that is missing, a directory, a
# symlink, or unreadable is fatal; it never falls back to the pinned download.
# A pre-existing provenance/config directory that is not owned by the
# installer or is group/other-writable is fatal, non-UTF-8 provenance values
# are rejected before firmware replacement, and a failed download/provenance
# step removes the root-only download temp.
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

# Provenance fields are asserted by fixed-shape text; the writer emits one
# two-space-indented key per line.
assert_provenance_string() {
    local file="$1" field="$2" want="$3"
    grep -qF "  \"${field}\": \"${want}\"" "${file}" 2>/dev/null \
        || FAIL "provenance ${file} missing ${field}=\"${want}\""
}

assert_provenance_literal() {
    local file="$1" field="$2" want="$3"
    grep -qF "  \"${field}\": ${want}" "${file}" 2>/dev/null \
        || FAIL "provenance ${file} missing ${field}=${want}"
}

assert_provenance_number() {
    local file="$1" field="$2"
    grep -qE "^  \"${field}\": [0-9]+$" "${file}" 2>/dev/null \
        || FAIL "provenance ${file} has no numeric ${field}"
}

# Point provenance at a per-case sandbox. The real path is root-owned
# /etc/chv/firmware-provenance.json; tests must never touch it, and the
# root-only mktemp stage stays under WORK.
set_firmware_provenance_env() {
    local dir="$1"
    FIRMWARE_PROVENANCE_PATH="${dir}/firmware-provenance.json"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PROVENANCE_STAGE_ROOT="${WORK}"
}

# Parse the emitted record with a real JSON parser and compare a top-level
# string field. Text-shape assertions above stay for the fixed layout; this
# catches invalid escaping/UTF-8 that grep cannot.
assert_json_string() {
    local file="$1" field="$2" want="$3"
    if ! command -v python3 >/dev/null 2>&1; then
        FAIL "python3 is required to validate provenance JSON"
        return
    fi
    if ! PYTHONUTF8=1 python3 -c '
import json, sys
try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        record = json.load(fh)
    value = record[sys.argv[2]]
except Exception as exc:  # noqa: BLE001 - report any parse/shape failure
    sys.stderr.write("%s\n" % exc)
    raise SystemExit(1)
if value != sys.argv[3]:
    sys.stderr.write("field %s is %r, expected %r\n" % (sys.argv[2], value, sys.argv[3]))
    raise SystemExit(1)
' "$file" "$field" "$want"; then
        FAIL "provenance ${file} is not valid JSON or ${field} is not ${want}"
    fi
}

# An explicitly named override must fail closed. Run one case and assert the
# fatal message and that no firmware/provenance was installed.
run_override_failure() {
    local name="$1" override="$2" want="$3"
    local dir="${WORK}/${name}" status out
    mkdir -p "${dir}"
    set +e
    (
        CHV_DATA_DIR="${dir}"
        FIRMWARE_PATH="${dir}/hypervisor-fw"
        set_firmware_provenance_env "${dir}"
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chmod() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        curl() { echo "curl must not run" >&2; return 1; }
        copy_firmware "${override}"
    ) > "${WORK}/${name}.log" 2>&1
    status=$?
    set -e
    out="$(cat "${WORK}/${name}.log")"
    [ "${status}" -ne 0 ] || FAIL "override case ${name} did not abort"
    case "${out}" in
        *"${want}"*) ;;
        *) FAIL "override case ${name} did not report '${want}'; output: ${out}" ;;
    esac
    [ ! -e "${dir}/hypervisor-fw" ] || FAIL "override case ${name} installed firmware"
    [ ! -e "${dir}/firmware-provenance.json" ] || FAIL "override case ${name} wrote provenance"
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
        CHV_CONFIG_DIR="/etc/chv"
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
# Capture the real x86_64 pin before any case overrides FIRMWARE_SHA256 in a
# subshell (shellcheck otherwise flags the later outer-scope use).
PIN_SHA="${FIRMWARE_SHA256}"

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
        set_firmware_provenance_env "${dir}"
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        chmod() { :; }
        # The download temp is caller-owned (root-only). Name it under WORK so
        # the test can assert it is removed on every failure path. Provenance
        # staging also calls mktemp -d and must get a real directory.
        # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
        mktemp() {
            if [ "${1:-}" = "-d" ]; then
                command mktemp -d "${WORK}/${name}.prov.XXXXXX"
            else
                printf '%s\n' "${WORK}/${name}.src"
            fi
        }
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
[ ! -e "${WORK}/wrong-size.src" ] || FAIL "wrong-size body left the download temp behind"

out=""
run_download wrong-digest wrong-digest
[ "${status}" -ne 0 ] || FAIL "download_firmware accepted a wrong-digest body"
case "${out}" in
    *"digest mismatch"*) ;;
    *) FAIL "wrong-digest body did not report a digest mismatch; output: ${out}" ;;
esac
[ ! -e "${WORK}/wrong-digest/hypervisor-fw" ] || FAIL "wrong-digest body left firmware at the destination"
[ ! -e "${WORK}/wrong-digest.src" ] || FAIL "wrong-digest body left the download temp behind"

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
[ ! -e "${WORK}/no-firmware.src" ] || FAIL "failed fresh download left the download temp behind"

# Verified success installs the staged file at the destination.
out=""
run_download good good
[ "${status}" -eq 0 ] || FAIL "a verified firmware body was not installed: ${out}"
[ -f "${WORK}/good/hypervisor-fw" ] || FAIL "a verified firmware body was not installed"
[ "$(sha256sum "${WORK}/good/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "the installed firmware does not match the verified body"
[ ! -e "${WORK}/good.src" ] || FAIL "a successful install left the download temp behind"

# The pinned download path records root-owned audit provenance.
GOOD_PROV="${WORK}/good/firmware-provenance.json"
[ -f "${GOOD_PROV}" ] || FAIL "the pinned download did not write provenance"
assert_provenance_string "${GOOD_PROV}" source "pinned-download"
assert_provenance_string "${GOOD_PROV}" source_path "${FIRMWARE_URL}"
assert_provenance_string "${GOOD_PROV}" firmware_path "${WORK}/good/hypervisor-fw"
assert_provenance_literal "${GOOD_PROV}" size_bytes "${FIRMWARE_SIZE}"
assert_provenance_string "${GOOD_PROV}" sha256 "${ZERO_SHA}"
assert_provenance_string "${GOOD_PROV}" pinned_sha256 "${ZERO_SHA}"
assert_provenance_literal "${GOOD_PROV}" pin_match "true"
assert_provenance_string "${GOOD_PROV}" firmware_asset "${FIRMWARE_ASSET}"
assert_provenance_string "${GOOD_PROV}" firmware_release "${FIRMWARE_RELEASE}"
assert_provenance_number "${GOOD_PROV}" installed_at_unix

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
    set_firmware_provenance_env "${WORK}/keep"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { printf '%s\n' "$*" >> "${WORK}/keep.chown"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { printf '%s\n' "$*" >> "${WORK}/keep.chmod"; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # The no-privileged-operation assertion below is specific to the firmware
    # keep path; provenance writing (which normalises its own new inode) is
    # covered by the keep-provenance case further down.
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    firmware_record_existing_provenance() { :; }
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

# The keep path also records provenance, with source pinned-existing and
# pin_match true. Metadata normalisation applies only to the new provenance
# inode, so chown/chmod are stubbed here.
mkdir -p "${WORK}/keep-provenance"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep-provenance/hypervisor-fw"
chmod 0644 "${WORK}/keep-provenance/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep-provenance"
    FIRMWARE_PATH="${WORK}/keep-provenance/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/keep-provenance"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    download_firmware
) > "${WORK}/keep-provenance.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "the keep path failed to record provenance: $(cat "${WORK}/keep-provenance.log")"
KEEP_PROV="${WORK}/keep-provenance/firmware-provenance.json"
[ -f "${KEEP_PROV}" ] || FAIL "the keep path did not write provenance"
assert_provenance_string "${KEEP_PROV}" source "pinned-existing"
assert_provenance_string "${KEEP_PROV}" sha256 "${ZERO_SHA}"
assert_provenance_literal "${KEEP_PROV}" size_bytes "${FIRMWARE_SIZE}"
assert_provenance_literal "${KEEP_PROV}" pin_match "true"

# Provenance is audit evidence: if it cannot be written, the install must fail
# loudly instead of reporting a firmware install with no record. A directory at
# the record path is refused during discard, before the firmware is replaced.
mkdir -p "${WORK}/prov-fail/firmware-provenance.json"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/prov-fail/hypervisor-fw"
chmod 0644 "${WORK}/prov-fail/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/prov-fail"
    FIRMWARE_PATH="${WORK}/prov-fail/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/prov-fail"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    download_firmware
) > "${WORK}/prov-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a directory at the provenance path did not abort the install"
case "$(cat "${WORK}/prov-fail.log")" in
    *"is a directory"*) ;;
    *) FAIL "provenance failure did not explain the refused destination; output: $(cat "${WORK}/prov-fail.log")" ;;
esac
[ -d "${WORK}/prov-fail/firmware-provenance.json" ] \
    || FAIL "a refused provenance destination was modified"

# Stage failure: the payload cannot be created. The old record must be gone and
# the firmware must be untouched, so an aborted run cannot leave a stale claim.
mkdir -p "${WORK}/prov-stage-fail"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/prov-stage-fail/hypervisor-fw"
chmod 0644 "${WORK}/prov-stage-fail/hypervisor-fw"
printf '{"source": "old"}\n' > "${WORK}/prov-stage-fail/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/prov-stage-fail"
    FIRMWARE_PATH="${WORK}/prov-stage-fail/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/prov-stage-fail"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    mktemp() { return 1; }
    download_firmware
) > "${WORK}/prov-stage-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a provenance stage failure did not abort the install"
case "$(cat "${WORK}/prov-stage-fail.log")" in
    *"Failed to create a root-only firmware provenance stage"*) ;;
    *) FAIL "stage failure did not explain the provenance stage; output: $(cat "${WORK}/prov-stage-fail.log")" ;;
esac
[ ! -e "${WORK}/prov-stage-fail/firmware-provenance.json" ] \
    || FAIL "a failed provenance stage left the old record in place"
[ "$(sha256sum "${WORK}/prov-stage-fail/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "a failed provenance stage changed the kept firmware"

# A real download that fails while staging provenance must not leak the
# root-owned download temp: the path is tracked and removed by the provenance
# failure/cleanup path.
mkdir -p "${WORK}/dl-prov-stage-fail"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/dl-prov-stage-fail"
    FIRMWARE_PATH="${WORK}/dl-prov-stage-fail/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/dl-prov-stage-fail"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # Fail only the provenance stage; the download temp must still be created.
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    mktemp() {
        if [ "${1:-}" = "-d" ]; then
            return 1
        fi
        printf '%s\n' "${WORK}/dl-prov-stage-fail.src"
    }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { curl_write_body "$@"; }
    download_firmware
) > "${WORK}/dl-prov-stage-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a provenance stage failure after download did not abort"
case "$(cat "${WORK}/dl-prov-stage-fail.log")" in
    *"Failed to create a root-only firmware provenance stage"*) ;;
    *) FAIL "download stage failure did not explain the provenance stage; output: $(cat "${WORK}/dl-prov-stage-fail.log")" ;;
esac
[ ! -e "${WORK}/dl-prov-stage-fail.src" ] \
    || FAIL "a provenance stage failure left the downloaded temp behind"
[ ! -e "${WORK}/dl-prov-stage-fail/hypervisor-fw" ] \
    || FAIL "a provenance stage failure installed the downloaded firmware"
[ ! -e "${WORK}/dl-prov-stage-fail/firmware-provenance.json" ] \
    || FAIL "a provenance stage failure wrote a record"

# A real download whose old-record discard fails (directory at the record
# path) must also remove the download temp and leave no firmware.
mkdir -p "${WORK}/dl-prov-discard-fail/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/dl-prov-discard-fail"
    FIRMWARE_PATH="${WORK}/dl-prov-discard-fail/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/dl-prov-discard-fail"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # Stage for real; only the download temp is redirected.
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    mktemp() {
        if [ "${1:-}" = "-d" ]; then
            command mktemp -d "${WORK}/dl-prov-discard-fail.prov.XXXXXX"
        else
            printf '%s\n' "${WORK}/dl-prov-discard-fail.src"
        fi
    }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { curl_write_body "$@"; }
    download_firmware
) > "${WORK}/dl-prov-discard-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a provenance discard failure after download did not abort"
case "$(cat "${WORK}/dl-prov-discard-fail.log")" in
    *"is a directory"*) ;;
    *) FAIL "download discard failure did not explain the refused record; output: $(cat "${WORK}/dl-prov-discard-fail.log")" ;;
esac
[ ! -e "${WORK}/dl-prov-discard-fail.src" ] \
    || FAIL "a provenance discard failure left the downloaded temp behind"
[ ! -e "${WORK}/dl-prov-discard-fail/hypervisor-fw" ] \
    || FAIL "a provenance discard failure installed the downloaded firmware"
[ -z "$(find "${WORK}" -maxdepth 1 -name 'dl-prov-discard-fail.prov.*' -print -quit)" ] \
    || FAIL "a provenance discard failure left the provenance stage behind"

# Payload write failure: the stage exists but the payload path is not a regular
# file. The old record is removed and the firmware is not replaced.
mkdir -p "${WORK}/prov-write-fail"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/prov-write-fail/hypervisor-fw"
chmod 0644 "${WORK}/prov-write-fail/hypervisor-fw"
printf '{"source": "old"}\n' > "${WORK}/prov-write-fail/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/prov-write-fail"
    FIRMWARE_PATH="${WORK}/prov-write-fail/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/prov-write-fail"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # Return a stage whose provenance.json is a directory so the payload write
    # fails after the stage is created.
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    mktemp() {
        local stage="${WORK}/prov-write-fail.stage"
        mkdir -p "${stage}/provenance.json"
        printf '%s\n' "${stage}"
    }
    download_firmware
) > "${WORK}/prov-write-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a provenance payload write failure did not abort the install"
case "$(cat "${WORK}/prov-write-fail.log")" in
    *"Failed to write the firmware provenance payload"*) ;;
    *) FAIL "write failure did not explain the provenance payload; output: $(cat "${WORK}/prov-write-fail.log")" ;;
esac
[ ! -e "${WORK}/prov-write-fail/firmware-provenance.json" ] \
    || FAIL "a failed provenance write left the old record in place"
[ "$(sha256sum "${WORK}/prov-write-fail/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "a failed provenance write changed the kept firmware"

# Payload validation failure: the staged bytes cannot be digested. The old
# record is removed and the firmware is not replaced.
mkdir -p "${WORK}/prov-digest-fail"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/prov-digest-fail/hypervisor-fw"
chmod 0644 "${WORK}/prov-digest-fail/hypervisor-fw"
printf '{"source": "old"}\n' > "${WORK}/prov-digest-fail/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/prov-digest-fail"
    FIRMWARE_PATH="${WORK}/prov-digest-fail/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/prov-digest-fail"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # Fail only when the staged provenance payload is digested; the keep
    # check hashes through sha256_fd and still works.
    eval "$(declare -f sha256_file | sed '1s/^sha256_file/real_sha256_file/')"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    sha256_file() {
        case "$1" in
            *chv-fwprov*) return 1 ;;
        esac
        real_sha256_file "$@"
    }
    download_firmware
) > "${WORK}/prov-digest-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a provenance payload digest failure did not abort the install"
case "$(cat "${WORK}/prov-digest-fail.log")" in
    *"Failed to digest the firmware provenance payload"*) ;;
    *) FAIL "digest failure did not explain the provenance payload; output: $(cat "${WORK}/prov-digest-fail.log")" ;;
esac
[ ! -e "${WORK}/prov-digest-fail/firmware-provenance.json" ] \
    || FAIL "a failed provenance digest left the old record in place"
[ "$(sha256sum "${WORK}/prov-digest-fail/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
    || FAIL "a failed provenance digest changed the kept firmware"

# Install failure after the firmware was replaced: the old record was removed
# first, so the abort leaves no provenance that could describe either image.
mkdir -p "${WORK}/prov-install-fail"
printf 'old firmware\n' > "${WORK}/prov-install-fail/hypervisor-fw"
printf 'new override firmware\n' > "${WORK}/prov-install-fail/new.fd"
printf '{"source": "old"}\n' > "${WORK}/prov-install-fail/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/prov-install-fail"
    FIRMWARE_PATH="${WORK}/prov-install-fail/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/prov-install-fail"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # Keep the real firmware writer, but fail the provenance install after the
    # firmware has already been replaced.
    eval "$(declare -f firmware_atomic_install | sed '1s/^firmware_atomic_install/real_firmware_atomic_install/')"
    # shellcheck disable=SC2317  # invoked indirectly by firmware_commit_provenance.
    firmware_atomic_install() {
        if [ "$2" = "${FIRMWARE_PROVENANCE_PATH}" ]; then
            return 1
        fi
        real_firmware_atomic_install "$@"
    }
    copy_firmware "${WORK}/prov-install-fail/new.fd"
) > "${WORK}/prov-install-fail.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a provenance install failure did not abort the install"
case "$(cat "${WORK}/prov-install-fail.log")" in
    *"Failed to install firmware provenance"*) ;;
    *) FAIL "install failure did not explain the provenance write; output: $(cat "${WORK}/prov-install-fail.log")" ;;
esac
[ "$(cat "${WORK}/prov-install-fail/hypervisor-fw")" = "new override firmware" ] \
    || FAIL "the provenance install failure did not occur after the firmware replacement"
if [ -e "${WORK}/prov-install-fail/firmware-provenance.json" ]; then
    FAIL "a failed provenance install left a stale or new record beside the new firmware"
fi

# Keep/provenance swap: the retained inode is revalidated immediately before
# the record is written. A chv-user swap in that window must abort, not write
# pin_match true for bytes the installer never verified.
mkdir -p "${WORK}/keep-swap"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep-swap/hypervisor-fw"
chmod 0644 "${WORK}/keep-swap/hypervisor-fw"
printf '{"source": "old"}\n' > "${WORK}/keep-swap/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep-swap"
    FIRMWARE_PATH="${WORK}/keep-swap/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/keep-swap"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # Stage the record, then simulate a swap between the keep check and the
    # provenance write.
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    firmware_prepare_provenance() {
        firmware_stage_provenance "$@"
        # Create the replacement while the verified inode still exists so the
        # filesystem cannot recycle the same inode number.
        printf 'swapped firmware\n' > "${FIRMWARE_PATH}.swap"
        mv -f -- "${FIRMWARE_PATH}.swap" "$FIRMWARE_PATH"
        firmware_provenance_discard
    }
    download_firmware
) > "${WORK}/keep-swap.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a keep/provenance swap did not abort the install"
case "$(cat "${WORK}/keep-swap.log")" in
    *"changed identity after verification"*) ;;
    *) FAIL "the keep/provenance swap did not report the changed inode; output: $(cat "${WORK}/keep-swap.log")" ;;
esac
[ "$(cat "${WORK}/keep-swap/hypervisor-fw")" = "swapped firmware" ] \
    || FAIL "the keep/provenance swap simulation did not replace the firmware"
if [ -e "${WORK}/keep-swap/firmware-provenance.json" ]; then
    FAIL "the keep/provenance swap left a false provenance record"
fi

# Post-write swap: a chv-user swap after the record is installed but before the
# final inode recheck must remove the record rather than leave pin_match true
# for bytes the installer did not verify. This is deliberately later than the
# keep-swap case above (which exercises the pre-write recheck).
mkdir -p "${WORK}/keep-swap-post"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/keep-swap-post/hypervisor-fw"
chmod 0644 "${WORK}/keep-swap-post/hypervisor-fw"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_USER="$(id -un)"
    CHV_DATA_DIR="${WORK}/keep-swap-post"
    FIRMWARE_PATH="${WORK}/keep-swap-post/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/keep-swap-post"
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by download_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # Let the real installer write the record, then swap the firmware before
    # the final inode recheck runs.
    eval "$(declare -f firmware_install_staged_provenance | sed '1s/^firmware_install_staged_provenance/real_firmware_install_staged_provenance/')"
    # shellcheck disable=SC2317  # invoked indirectly by firmware_commit_provenance.
    firmware_install_staged_provenance() {
        real_firmware_install_staged_provenance "$@"
        printf 'swapped after provenance\n' > "${FIRMWARE_PATH}.swap"
        mv -f -- "${FIRMWARE_PATH}.swap" "$FIRMWARE_PATH"
    }
    download_firmware
) > "${WORK}/keep-swap-post.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a post-provenance firmware swap did not abort the install"
case "$(cat "${WORK}/keep-swap-post.log")" in
    *"changed identity after verification"*) ;;
    *) FAIL "the post-provenance swap did not report the changed inode; output: $(cat "${WORK}/keep-swap-post.log")" ;;
esac
[ "$(cat "${WORK}/keep-swap-post/hypervisor-fw")" = "swapped after provenance" ] \
    || FAIL "the post-provenance swap simulation did not replace the firmware"
if [ -e "${WORK}/keep-swap-post/firmware-provenance.json" ]; then
    FAIL "a post-provenance swap left a pin_match record for unverified bytes"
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
    set_firmware_provenance_env "${WORK}/keep-link"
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
if [ ! -f "${WORK}/keep-link/hypervisor-fw" ] || [ -L "${WORK}/keep-link/hypervisor-fw" ]; then
    FAIL "a symlinked keep candidate left the link installed"
fi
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
    set_firmware_provenance_env "${WORK}/keep-meta"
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
# size/digest after the writer returns, and provenance must not claim an inode
# the installer never verified. Simulate a writer that leaves a symlink to a
# root-only victim at the destination; the abort must never disclose the
# victim's size or digest and must leave no provenance.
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
    set_firmware_provenance_env "${WORK}/leak"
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
[ "${status}" -ne 0 ] || FAIL "a post-writer swap did not abort without a verified inode"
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
[ ! -e "${WORK}/leak/firmware-provenance.json" ] \
    || FAIL "a post-writer swap left a provenance record for an unverified inode"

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
if [ -e "${WORK}/race/hypervisor-fw" ] || [ -L "${WORK}/race/hypervisor-fw" ]; then
    FAIL "a raced destination left the attacker's path installed"
fi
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
    set_firmware_provenance_env "${WORK}/override"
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

# A non-matching override is recorded as unverified provenance (pin_match
# false) with the actual size/digest and the pinned expectation.
OVERRIDE_PROV="${WORK}/override/firmware-provenance.json"
OVERRIDE_SIZE="$(stat -c%s "${WORK}/override/CLOUDHV.fd")"
OVERRIDE_SHA="$(sha256sum "${WORK}/override/CLOUDHV.fd" | awk '{print $1}')"
[ -f "${OVERRIDE_PROV}" ] || FAIL "the override did not write provenance"
assert_provenance_string "${OVERRIDE_PROV}" source "local-override"
assert_provenance_string "${OVERRIDE_PROV}" source_path "${WORK}/override/CLOUDHV.fd"
assert_provenance_string "${OVERRIDE_PROV}" firmware_path "${WORK}/override/hypervisor-fw"
assert_provenance_literal "${OVERRIDE_PROV}" size_bytes "${OVERRIDE_SIZE}"
assert_provenance_string "${OVERRIDE_PROV}" sha256 "${OVERRIDE_SHA}"
assert_provenance_string "${OVERRIDE_PROV}" pinned_sha256 "${PIN_SHA}"
assert_provenance_literal "${OVERRIDE_PROV}" pin_match "false"
assert_provenance_string "${OVERRIDE_PROV}" firmware_asset "${FIRMWARE_ASSET}"
assert_provenance_string "${OVERRIDE_PROV}" firmware_release "${FIRMWARE_RELEASE}"
assert_provenance_number "${OVERRIDE_PROV}" installed_at_unix
case "$(cat "${WORK}/override.log")" in
    *"CUSTOM/UNVERIFIED"*) ;;
    *) FAIL "a non-matching override was not reported as custom/unverified; output: $(cat "${WORK}/override.log")" ;;
esac

# copy_firmware's default is INSTALL_CHV_FIRMWARE_OVERRIDE (not a hardcoded
# /root/CLOUDHV.fd), and it records that environment-supplied source path.
mkdir -p "${WORK}/env-override"
printf 'env override firmware\n' > "${WORK}/env-override/local.fd"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/env-override"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/env-override/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/env-override"
    # shellcheck disable=SC2034  # consumed by the sourced copy_firmware.
    INSTALL_CHV_FIRMWARE_OVERRIDE="${WORK}/env-override/local.fd"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware
) > "${WORK}/env-override.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "the environment override path failed: $(cat "${WORK}/env-override.log")"
[ "$(cat "${WORK}/env-override/hypervisor-fw")" = "env override firmware" ] \
    || FAIL "copy_firmware did not use INSTALL_CHV_FIRMWARE_OVERRIDE"
assert_provenance_string "${WORK}/env-override/firmware-provenance.json" \
    source_path "${WORK}/env-override/local.fd"

# An override whose size and digest equal the (test-stubbed) pin is logged as
# matching and records pin_match true. It is still a locally supplied file, so
# the install already warned that it is unqualified.
mkdir -p "${WORK}/override-match"
head -c "${FIRMWARE_SIZE}" /dev/zero > "${WORK}/override-match/CLOUDHV.fd"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override-match"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override-match/hypervisor-fw"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_SHA256="${ZERO_SHA}"
    set_firmware_provenance_env "${WORK}/override-match"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${WORK}/override-match/CLOUDHV.fd"
) > "${WORK}/override-match.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "matching override path failed: $(cat "${WORK}/override-match.log")"
case "$(cat "${WORK}/override-match.log")" in
    *"matches the pinned firmware"*) ;;
    *) FAIL "a pin-identical override was not logged as matching; output: $(cat "${WORK}/override-match.log")" ;;
esac
MATCH_PROV="${WORK}/override-match/firmware-provenance.json"
[ -f "${MATCH_PROV}" ] || FAIL "the matching override did not write provenance"
assert_provenance_string "${MATCH_PROV}" source "local-override"
assert_provenance_string "${MATCH_PROV}" sha256 "${ZERO_SHA}"
assert_provenance_string "${MATCH_PROV}" pinned_sha256 "${ZERO_SHA}"
assert_provenance_literal "${MATCH_PROV}" size_bytes "${FIRMWARE_SIZE}"
assert_provenance_literal "${MATCH_PROV}" pin_match "true"

# Review regression: once INSTALL_CHV_FIRMWARE_OVERRIDE is non-empty, a bad
# source is fatal. It must never fall back to the pinned download and silently
# install different firmware.
mkdir -p "${WORK}/ov-failures"
run_override_failure ov-missing "${WORK}/ov-failures/does-not-exist.fd" \
    "does not exist"
mkdir -p "${WORK}/ov-failures/a-directory"
run_override_failure ov-directory "${WORK}/ov-failures/a-directory" \
    "is not a regular file"
printf 'symlink target firmware\n' > "${WORK}/ov-failures/target.fd"
ln -s target.fd "${WORK}/ov-failures/symlink.fd"
run_override_failure ov-symlink "${WORK}/ov-failures/symlink.fd" \
    "is a symbolic link"
ln -s does-not-exist.fd "${WORK}/ov-failures/broken-symlink.fd"
run_override_failure ov-broken-symlink "${WORK}/ov-failures/broken-symlink.fd" \
    "is a symbolic link"

# Unreadable: a mode-000 file is unreadable to a normal user. CI runs this test
# unprivileged, so the direct case works there; as root, drop privileges for a
# child shell if setpriv is available.
printf 'unreadable firmware\n' > "${WORK}/ov-failures/unreadable.fd"
chmod 0000 "${WORK}/ov-failures/unreadable.fd"
if [ "$(id -u)" -ne 0 ]; then
    run_override_failure ov-unreadable "${WORK}/ov-failures/unreadable.fd" \
        "is not readable"
elif command -v setpriv >/dev/null 2>&1; then
    # /root is not traversable by nobody; source a readable copy instead.
    cp "${INSTALL}" "${WORK}/ov-failures/install.sh"
    chmod 0644 "${WORK}/ov-failures/install.sh"
    chmod 0755 "${WORK}"
    set +e
    # shellcheck disable=SC2016  # positional args are expanded by the child.
    setpriv --reuid=65534 --regid=65534 --clear-groups \
        bash -c '
            set -euo pipefail
            src="$1" dir="$2" fw="$3"
            shift 3
            source "$src" >/dev/null 2>&1
            CHV_DATA_DIR="$dir"
            FIRMWARE_PATH="$dir/hypervisor-fw"
            chown() { :; }
            chmod() { :; }
            curl() { echo "curl must not run" >&2; return 1; }
            copy_firmware "$fw"
        ' _ "${WORK}/ov-failures/install.sh" "${WORK}/ov-failures" "${WORK}/ov-failures/unreadable.fd" \
        > "${WORK}/ov-unreadable.log" 2>&1
    status=$?
    set -e
    chmod 0700 "${WORK}"
    [ "${status}" -ne 0 ] || FAIL "an unreadable override did not abort as root"
    case "$(cat "${WORK}/ov-unreadable.log")" in
        *"is not readable"*) ;;
        *) FAIL "unreadable override did not report permissions; output: $(cat "${WORK}/ov-unreadable.log")" ;;
    esac
    [ ! -e "${WORK}/ov-failures/hypervisor-fw" ] || FAIL "an unreadable override installed firmware"
else
    echo "SKIP: cannot drop privileges to exercise the unreadable override as root." >&2
fi
chmod 0644 "${WORK}/ov-failures/unreadable.fd"

# Control bytes in a value must be JSON-escaped, not emitted literally.
mkdir -p "${WORK}/override-control"
ctrl_path="${WORK}/override-control/fw"$'\001'".fd"
printf 'control firmware\n' > "${ctrl_path}"
set +e
(
    CHV_DATA_DIR="${WORK}/override-control"
    FIRMWARE_PATH="${WORK}/override-control/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/override-control"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${ctrl_path}"
) > "${WORK}/override-control.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "a control character in the override path aborted unexpectedly: $(cat "${WORK}/override-control.log")"
CTRL_PROV="${WORK}/override-control/firmware-provenance.json"
assert_provenance_string "${CTRL_PROV}" source_path "${ctrl_path//$'\001'/\\u0001}"
if LC_ALL=C grep -q "$(printf '\001')" "${CTRL_PROV}"; then
    FAIL "the provenance record emitted a raw control byte instead of a JSON escape"
fi

# An implicit /root/CLOUDHV.fd-style file is ignored, never copied, and the
# warning names the explicit opt-in. The implicit path is redirected to a
# temp directory so the test never touches /root.
mkdir -p "${WORK}/implicit"
printf 'implicit override firmware\n' > "${WORK}/implicit/CLOUDHV.fd"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/implicit"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/implicit/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/implicit"
    # shellcheck disable=SC2034  # consumed by the sourced copy_firmware.
    FIRMWARE_IMPLICIT_OVERRIDE_PATH="${WORK}/implicit/CLOUDHV.fd"
    # shellcheck disable=SC2034  # consumed by the sourced copy_firmware.
    INSTALL_CHV_FIRMWARE_OVERRIDE=""
    copy_firmware
    [ "${FIRMWARE_OVERRIDE_USED:-0}" = "0" ] || exit 4
    [ ! -e "${WORK}/implicit/hypervisor-fw" ] || exit 5
) > "${WORK}/implicit.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "the implicit override was not ignored cleanly: $(cat "${WORK}/implicit.log")"
[ ! -e "${WORK}/implicit/hypervisor-fw" ] || FAIL "an implicit firmware override was copied"
[ ! -e "${WORK}/implicit/firmware-provenance.json" ] \
    || FAIL "an ignored implicit override wrote provenance"
case "$(cat "${WORK}/implicit.log")" in
    *"Ignoring the unchecked firmware file"*) ;;
    *) FAIL "the implicit override was not reported as ignored; output: $(cat "${WORK}/implicit.log")" ;;
esac
case "$(cat "${WORK}/implicit.log")" in
    *"INSTALL_CHV_FIRMWARE_OVERRIDE=${WORK}/implicit/CLOUDHV.fd"*) ;;
    *) FAIL "the ignore warning did not name the explicit opt-in; output: $(cat "${WORK}/implicit.log")" ;;
esac
case "$(cat "${WORK}/implicit.log")" in
    *"pinned-firmware qualification does not apply"*) ;;
    *) FAIL "the ignore warning did not disclose the qualification gap; output: $(cat "${WORK}/implicit.log")" ;;
esac

# A symlink at the provenance destination is replaced, not followed: the
# writer unlinks the link and installs a regular 0644-recorded file.
mkdir -p "${WORK}/override-prov-link"
printf 'local override firmware\n' > "${WORK}/override-prov-link/CLOUDHV.fd"
printf 'provenance target untouched\n' > "${WORK}/override-prov-link/prov-target.json"
ln -s prov-target.json "${WORK}/override-prov-link/firmware-provenance.json"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override-prov-link"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override-prov-link/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/override-prov-link"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # Keep the real chmod so the provenance mode is testable (0644).
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${WORK}/override-prov-link/CLOUDHV.fd"
) > "${WORK}/override-prov-link.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "override provenance symlink path failed: $(cat "${WORK}/override-prov-link.log")"
PROV_LINK_PROV="${WORK}/override-prov-link/firmware-provenance.json"
[ -f "${PROV_LINK_PROV}" ] || FAIL "the provenance symlink was not replaced by a regular file"
[ ! -L "${PROV_LINK_PROV}" ] || FAIL "the provenance destination was kept as a symlink"
[ "$(stat -c '%a' "${PROV_LINK_PROV}")" = "644" ] \
    || FAIL "the provenance file is not service-readable 0644"
[ "$(cat "${WORK}/override-prov-link/prov-target.json")" = "provenance target untouched" ] \
    || FAIL "provenance writing followed the destination symlink into its target"
assert_provenance_string "${PROV_LINK_PROV}" source "local-override"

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
    set_firmware_provenance_env "${WORK}/override-link"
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

# An insecure provenance/config directory must abort before the firmware is
# replaced, with actionable remediation. A chv-owned or group/other-writable
# /etc/chv lets the audited user replace the root-owned record.
run_insecure_config_dir() {
    local name="$1" mode="$2" owner="${3:-}"
    local root="${WORK}/${name}"
    mkdir -p "${root}/config" "${root}/data"
    printf 'old firmware\n' > "${root}/data/hypervisor-fw"
    printf '{"source": "old"}\n' > "${root}/config/firmware-provenance.json"
    printf 'new override\n' > "${root}/override.fd"
    chmod "${mode}" "${root}/config"
    if [ -n "${owner}" ]; then
        chown "${owner}" "${root}/config"
    fi
    set +e
    (
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        CHV_CONFIG_DIR="${root}/config"
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        CHV_DATA_DIR="${root}/data"
        FIRMWARE_PATH="${root}/data/hypervisor-fw"
        set_firmware_provenance_env "${root}/config"
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chmod() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        curl() { echo "curl must not run" >&2; return 1; }
        copy_firmware "${root}/override.fd"
    ) > "${root}.log" 2>&1
    status=$?
    set -e
    [ "${status}" -ne 0 ] || FAIL "insecure config dir ${name} did not abort"
    case "$(cat "${root}.log")" in
        *"insecure"*|*"group/other-writable"*|*"owned by uid"*) ;;
        *) FAIL "insecure config dir ${name} did not explain the refusal; output: $(cat "${root}.log")" ;;
    esac
    [ "$(cat "${root}/data/hypervisor-fw")" = "old firmware" ] \
        || FAIL "insecure config dir ${name} replaced firmware before validation"
    if [ -e "${root}/config/firmware-provenance.json" ]; then
        FAIL "insecure config dir ${name} left a provenance record"
    fi
}

run_insecure_config_dir insecure-config-group-writable 0775
if [ "$(id -u)" -eq 0 ]; then
    run_insecure_config_dir insecure-config-chv-owned 0755 65534:65534
else
    echo "SKIP: cannot create a chv-owned config dir without root." >&2
fi

# The emitted record must parse as real JSON for ASCII and valid multibyte
# UTF-8 paths, and a non-UTF-8 path must abort before firmware replacement.
assert_json_string "${WORK}/override/firmware-provenance.json" \
    source_path "${WORK}/override/CLOUDHV.fd"

mkdir -p "${WORK}/override-utf8"
utf8_path="${WORK}/override-utf8/fw-é-你好.fd"
printf 'utf8 firmware\n' > "${utf8_path}"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override-utf8"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override-utf8/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/override-utf8"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${utf8_path}"
) > "${WORK}/override-utf8.log" 2>&1
status=$?
set -e
[ "${status}" -eq 0 ] || FAIL "a valid multibyte UTF-8 override path was rejected: $(cat "${WORK}/override-utf8.log")"
assert_json_string "${WORK}/override-utf8/firmware-provenance.json" \
    source_path "${utf8_path}"

mkdir -p "${WORK}/override-badutf8"
badutf8_path="${WORK}/override-badutf8/fw-"$'\xff'".fd"
printf 'bad utf8 firmware\n' > "${badutf8_path}"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override-badutf8"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override-badutf8/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/override-badutf8"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${badutf8_path}"
) > "${WORK}/override-badutf8.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "a non-UTF-8 override path was accepted"
case "$(cat "${WORK}/override-badutf8.log")" in
    *"not valid UTF-8"*) ;;
    *) FAIL "a non-UTF-8 path did not explain the refusal; output: $(cat "${WORK}/override-badutf8.log")" ;;
esac
[ ! -e "${WORK}/override-badutf8/hypervisor-fw" ] \
    || FAIL "a non-UTF-8 override path installed firmware"
if [ -e "${WORK}/override-badutf8/firmware-provenance.json" ]; then
    FAIL "a non-UTF-8 override path wrote an unparseable record"
fi

# Swap the override source between hashing and the exclusive write. The writer
# must fail closed on the expected size or digest through its held descriptor.
run_override_source_swap() {
    local name="$1" replacement="$2" want="$3"
    local root="${WORK}/${name}"
    mkdir -p "${root}"
    printf 'original override' > "${root}/src.fd"
    set +e
    (
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        CHV_DATA_DIR="${root}"
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        FIRMWARE_PATH="${root}/hypervisor-fw"
        set_firmware_provenance_env "${root}"
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chmod() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        curl() { echo "curl must not run" >&2; return 1; }
        # Stage the record for the original bytes, then swap the source before
        # the writer reads it.
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        firmware_prepare_provenance() {
            firmware_stage_provenance "$@"
            firmware_provenance_discard
            printf '%s' "${replacement}" > "${root}/src.fd"
        }
        copy_firmware "${root}/src.fd"
    ) > "${root}.log" 2>&1
    status=$?
    set -e
    [ "${status}" -ne 0 ] || FAIL "override source swap ${name} was accepted"
    case "$(cat "${root}.log")" in
        *"${want}"*) ;;
        *) FAIL "override source swap ${name} did not report '${want}'; output: $(cat "${root}.log")" ;;
    esac
    [ ! -e "${root}/hypervisor-fw" ] || FAIL "override source swap ${name} installed unverified bytes"
    if [ -e "${root}/firmware-provenance.json" ]; then
        FAIL "override source swap ${name} left a provenance record"
    fi
}

run_override_source_swap override-swap-size "short" "does not match the expected"
same_size_swap="$(printf '%*s' 17 '' | tr ' ' 'Z')"
run_override_source_swap override-swap-digest "${same_size_swap}" \
    "does not match the expected sha256"

# Ordering: the old record must be gone before the firmware writer runs, even
# if the writer exits abruptly. A stale record beside a new image is the
# failure mode this ordering exists to prevent.
mkdir -p "${WORK}/order-abrupt"
printf 'old firmware\n' > "${WORK}/order-abrupt/hypervisor-fw"
printf '{"source": "old"}\n' > "${WORK}/order-abrupt/firmware-provenance.json"
printf 'new override\n' > "${WORK}/order-abrupt/override.fd"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/order-abrupt"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/order-abrupt/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/order-abrupt"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    # Abrupt success-side exit. If the old record is still present at this
    # point, ordering regressed; return a distinct status so the test fails.
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    firmware_atomic_install() {
        if [ "$2" = "${FIRMWARE_PATH}" ]; then
            if [ -e "${FIRMWARE_PROVENANCE_PATH}" ]; then
                echo "old provenance was not discarded before firmware replacement" >&2
                return 77
            fi
            exit 9
        fi
        echo "unexpected writer call" >&2
        return 78
    }
    copy_firmware "${WORK}/order-abrupt/override.fd"
) > "${WORK}/order-abrupt.log" 2>&1
status=$?
set -e
[ "${status}" -eq 9 ] \
    || FAIL "old provenance was not discarded before the firmware writer (status ${status}): $(cat "${WORK}/order-abrupt.log")"
[ "$(cat "${WORK}/order-abrupt/hypervisor-fw")" = "old firmware" ] \
    || FAIL "the abrupt-exit ordering test changed the firmware"
if [ -e "${WORK}/order-abrupt/firmware-provenance.json" ]; then
    FAIL "an abrupt exit after discard left a stale provenance record"
fi

# Hash through the held descriptor, not the pathname: a pin-identical override
# whose name contains a backslash or newline must still be recognized as the
# pin. GNU sha256sum escapes such names and prefixes the line with '\', which
# would corrupt a first-field parse and then fail the writer's digest check.
run_pinned_override_path() {
    local name="$1" path="$2"
    local root="${WORK}/${name}"
    mkdir -p "${root}"
    head -c "${FIRMWARE_SIZE}" /dev/zero > "$path"
    set +e
    (
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        CHV_DATA_DIR="${root}"
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        FIRMWARE_PATH="${root}/hypervisor-fw"
        # shellcheck disable=SC2034  # consumed by the sourced installer.
        FIRMWARE_SHA256="${ZERO_SHA}"
        set_firmware_provenance_env "${root}"
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chown() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        chmod() { :; }
        # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
        curl() { echo "curl must not run" >&2; return 1; }
        copy_firmware "$path"
    ) > "${root}.log" 2>&1
    status=$?
    set -e
    [ "${status}" -eq 0 ] \
        || FAIL "pin-identical override path ${name} was rejected: $(cat "${root}.log")"
    case "$(cat "${root}.log")" in
        *"matches the pinned firmware"*) ;;
        *) FAIL "override path ${name} was not recognized as the pin; output: $(cat "${root}.log")" ;;
    esac
    [ "$(sha256sum "${root}/hypervisor-fw" | awk '{print $1}')" = "${ZERO_SHA}" ] \
        || FAIL "override path ${name} did not install the pinned bytes"
    assert_json_string "${root}/firmware-provenance.json" source_path "$path"
    assert_provenance_literal "${root}/firmware-provenance.json" pin_match "true"
}

backslash_path="${WORK}/override-backslash/fw\\name.fd"
run_pinned_override_path override-backslash "${backslash_path}"

newline_path="${WORK}/override-newline/fw"$'\n'"line.fd"
mkdir -p "${WORK}/override-newline"
if head -c "${FIRMWARE_SIZE}" /dev/zero > "${newline_path}" 2>/dev/null; then
    run_pinned_override_path override-newline "${newline_path}"
else
    echo "SKIP: filesystem rejects a newline in a filename." >&2
fi

# An override that names the installed destination must abort before the
# writer unlinks it; otherwise the writer would copy from the empty file it
# just created and destroy the existing firmware.
mkdir -p "${WORK}/override-self"
printf 'existing firmware bytes\n' > "${WORK}/override-self/hypervisor-fw"
SELF_BEFORE="$(sha256sum "${WORK}/override-self/hypervisor-fw" | awk '{print $1}')"
set +e
(
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    CHV_DATA_DIR="${WORK}/override-self"
    # shellcheck disable=SC2034  # consumed by the sourced installer.
    FIRMWARE_PATH="${WORK}/override-self/hypervisor-fw"
    set_firmware_provenance_env "${WORK}/override-self"
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chown() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    chmod() { :; }
    # shellcheck disable=SC2317  # invoked indirectly by copy_firmware.
    curl() { echo "curl must not run" >&2; return 1; }
    copy_firmware "${FIRMWARE_PATH}"
) > "${WORK}/override-self.log" 2>&1
status=$?
set -e
[ "${status}" -ne 0 ] || FAIL "an override naming the destination did not abort"
case "$(cat "${WORK}/override-self.log")" in
    *"is the installed firmware destination"*) ;;
    *) FAIL "the self-override did not explain the aliased destination; output: $(cat "${WORK}/override-self.log")" ;;
esac
[ "$(sha256sum "${WORK}/override-self/hypervisor-fw" | awk '{print $1}')" = "${SELF_BEFORE}" ] \
    || FAIL "the self-override destroyed the existing firmware"
if [ -e "${WORK}/override-self/firmware-provenance.json" ]; then
    FAIL "the self-override wrote a provenance record"
fi

if [ "${failures}" -ne 0 ]; then
    echo "${failures} firmware pin contract failure(s)." >&2
    exit 1
fi

echo "install firmware pin contract test passed."

#!/usr/bin/env bash
# build-guest-online-policy-image.sh — deterministic #1204 B4.3 QP-4 guest
# image preparation for ACPI CPU/memory online policy.
#
# This is offline image preparation scaffolding for a future, separately
# approved qualification run. It does NOT boot a guest, run a VMM, or exercise
# live compute. It is not a qualification result and does not claim guest
# online behavior.
#
# What it does (deterministically, from a pinned stock image):
#   1. Verifies the stock qcow2 SHA-256 against EXPECTED_INPUT_SHA256.
#   2. Mounts guest filesystems with nodev,nosuid,noexec,nosymfollow and
#      rejects symlinked guest path components before root-side writes, then
#      applies the historical boot patch (root=/dev/vda1, no initrd) and adds
#      the kernel command-line policy `memhp_default_state=online` to every
#      GRUB linux entry.
#   3. Installs an exact udev rule under /etc/udev/rules.d that onlines newly
#      added ACPI CPU devices and memory blocks (as defense in depth beside the
#      kernel parameter).
#   4. Converts to qcow2, verifies EXPECTED_OUTPUT_SHA256 when supplied, and
#      writes a root-owned manifest with input/output/script hashes, tool
#      versions, and the exact patched-policy digests.
#
# Usage (future operator, root required for loop mounts; DO NOT run in a
# non-lab/shared environment):
#   sudo env \
#     EXPECTED_INPUT_SHA256=<64-hex stock digest> \
#     [EXPECTED_OUTPUT_SHA256=<64-hex expected output digest>] \
#     ./scripts/qual/1204/build-guest-online-policy-image.sh [--force]
#   ./scripts/qual/1204/build-guest-online-policy-image.sh --self-test
#
# Environment:
#   CHV_QUAL_ROOT          qualification root (default: /var/lib/chv-qual)
#   GUEST_STOCK_IMAGE      stock qcow2 path (default:
#                          ${CHV_QUAL_ROOT}/images/noble-server-cloudimg-amd64.img)
#   GUEST_OUTPUT_IMAGE     output qcow2 path (default:
#                          ${CHV_QUAL_ROOT}/images/noble-b43-online-patched.img)
#   EXPECTED_INPUT_SHA256  required 64-hex SHA-256 pin for the stock image
#   EXPECTED_OUTPUT_SHA256 optional 64-hex SHA-256 pin for the output image;
#                          when unset the computed digest is recorded in the
#                          manifest and must be pinned before a live run (see
#                          docs/plans QP-4 doc; byte-identical rebuilds are not
#                          claimed because ext4/qcow2 metadata timestamps vary)

set -euo pipefail
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
# shellcheck source=../../integration/qual/lib.sh
source "${REPO_ROOT}/scripts/integration/qual/lib.sh"

CHV_QUAL_ROOT="${CHV_QUAL_ROOT:-/var/lib/chv-qual}"
GUEST_STOCK_IMAGE="${GUEST_STOCK_IMAGE:-${CHV_QUAL_ROOT}/images/noble-server-cloudimg-amd64.img}"
GUEST_OUTPUT_IMAGE="${GUEST_OUTPUT_IMAGE:-${CHV_QUAL_ROOT}/images/noble-b43-online-patched.img}"
EXPECTED_INPUT_SHA256="${EXPECTED_INPUT_SHA256:-}"
EXPECTED_OUTPUT_SHA256="${EXPECTED_OUTPUT_SHA256:-}"
UDEV_RULE_REL="etc/udev/rules.d/90-chv-hotplug-online.rules"
UDEV_RULE_SHA256="cb42bc8099404d89a6ee25992e19355ec45c3fc95ab87e45606a25eef45a4bbc"
GUEST_MOUNT_OPTIONS="noatime,nodev,nosuid,noexec,nosymfollow"

# Return 0 only for a syntactically valid octal mode with neither group-write
# nor other-write bits set. stat(1) prints "755" without a leading zero, so
# parsing must explicitly use base 8 (matching lib.sh's 8#$mode approach).
output_dir_mode_is_safe() {
    local mode="${1:-}"
    [[ "$mode" =~ ^[0-7]{3,4}$ ]] || return 1
    local bits=$((8#$mode))
    (( (bits & 8#0022) == 0 ))
}

# Verify the mounted guest filesystem reports all required per-mount options.
guest_mount_options_are_safe() {
    local opts="${1:-}" required
    for required in nodev nosuid noexec nosymfollow; do
        case ",$opts," in
            *",$required,"*) ;;
            *) return 1 ;;
        esac
    done
    return 0
}

verify_guest_mount_options() {
    local mountpoint="$1" opts
    opts="$(findmnt -n -o OPTIONS --mountpoint "$mountpoint" 2>/dev/null)" \
        || return 1
    guest_mount_options_are_safe "$opts"
}

validate_relative_guest_path() {
    local rel="${1:-}"
    [ -n "$rel" ] || return 1
    case "$rel" in
        /* | */ | *//* | ./* | ../* | */./* | */../* | */. | */.. | . | ..)
            return 1
            ;;
    esac
    return 0
}

# True (returns 0) only when every component from mount_root through rel is not
# a symlink, every ancestor is a directory, and the leaf matches the requested
# expectation. This is used before and after root-side writes into the mounted
# guest tree, in addition to the kernel nosymfollow mount flag.
guest_path_is_symlink_free() {
    local mount_root="$1" rel="$2" expect="${3:-any}"
    local current part i last
    local -a parts

    [ -n "$mount_root" ] && [ -d "$mount_root" ] && [ ! -L "$mount_root" ] \
        || return 1
    validate_relative_guest_path "$rel" || return 1
    IFS='/' read -r -a parts <<< "$rel"
    [ "${#parts[@]}" -gt 0 ] || return 1

    last=$(( ${#parts[@]} - 1 ))
    current="$mount_root"
    for i in "${!parts[@]}"; do
        part="${parts[i]}"
        case "$part" in
            '' | . | ..) return 1 ;;
        esac
        current="${current}/${part}"
        [ -L "$current" ] && return 1
        if (( i < last )); then
            [ -d "$current" ] || return 1
        fi
    done

    case "$expect" in
        any)
            return 0
            ;;
        file)
            [ -f "$current" ] && [ ! -L "$current" ]
            ;;
        dir)
            [ -d "$current" ] && [ ! -L "$current" ]
            ;;
        file-or-absent)
            if [ -L "$current" ]; then
                return 1
            fi
            if [ -e "$current" ]; then
                [ -f "$current" ] || return 1
            fi
            return 0
            ;;
        dir-or-absent)
            if [ -L "$current" ]; then
                return 1
            fi
            if [ -e "$current" ]; then
                [ -d "$current" ] || return 1
            fi
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

# Create missing components of rel beneath mount_root one component at a time,
# refusing any existing symlink or non-directory component. Never invokes
# mkdir -p on an unvalidated path.
safe_ensure_guest_dir_chain() {
    local mount_root="$1" rel="$2"
    local current part
    local -a parts

    [ -n "$mount_root" ] && [ -d "$mount_root" ] && [ ! -L "$mount_root" ] \
        || return 1
    validate_relative_guest_path "$rel" || return 1
    IFS='/' read -r -a parts <<< "$rel"
    [ "${#parts[@]}" -gt 0 ] || return 1

    current="$mount_root"
    for part in "${parts[@]}"; do
        case "$part" in
            '' | . | ..) return 1 ;;
        esac
        current="${current}/${part}"
        if [ -L "$current" ]; then
            return 1
        fi
        if [ -e "$current" ]; then
            [ -d "$current" ] || return 1
        else
            mkdir -- "$current" || return 1
            [ ! -L "$current" ] && [ -d "$current" ] || return 1
        fi
    done
    return 0
}

# Preserve a non-zero original status; otherwise force failure if cleanup had
# any failure. Returns the effective process exit status.
cleanup_effective_status() {
    local original="$1" cleanup_failed="$2"
    if (( original != 0 )); then
        return "$original"
    fi
    if (( cleanup_failed != 0 )); then
        return 1
    fi
    return 0
}

cleanup_on_exit() {
    local rc=$?
    local cleanup_failed=0
    local current_efvi=""

    trap - EXIT
    set +e

    if [ -n "${UDEV_TMP:-}" ]; then
        if rm -f -- "$UDEV_TMP"; then
            UDEV_TMP=""
        else
            qual_error "failed to remove temporary udev file ${UDEV_TMP}; preserving attempt state"
            cleanup_failed=1
        fi
    fi
    if [ -n "${TMP_OUT:-}" ]; then
        if rm -f -- "$TMP_OUT"; then
            TMP_OUT=""
        else
            qual_error "failed to remove temporary output image ${TMP_OUT}"
            cleanup_failed=1
        fi
    fi

    if [ "${BOOT_MOUNTED:-0}" = "1" ]; then
        if umount "${WORK}/boot"; then
            BOOT_MOUNTED=0
        else
            qual_error "failed to unmount guest BOOT filesystem at ${WORK}/boot; preserving ${WORK} for inspection"
            cleanup_failed=1
        fi
    fi
    if [ "${ROOT_MOUNTED:-0}" = "1" ]; then
        if umount "${WORK}/root"; then
            ROOT_MOUNTED=0
        else
            qual_error "failed to unmount guest root filesystem at ${WORK}/root; preserving ${WORK} for inspection"
            cleanup_failed=1
        fi
    fi
    if [ -n "${LOOPDEV:-}" ]; then
        if losetup -d "$LOOPDEV"; then
            LOOPDEV=""
        else
            qual_error "failed to detach loop device ${LOOPDEV}; preserving ${WORK} for inspection"
            cleanup_failed=1
        fi
    fi

    if [ -n "${EFVI_SOURCE:-}" ]; then
        current_efvi="$(findmnt -n -o SOURCE /boot/efi 2>/dev/null || true)"
        if [ "$current_efvi" != "$EFVI_SOURCE" ]; then
            qual_warn "/boot/efi was remounted from ${current_efvi:-nothing} — repairing to ${EFVI_SOURCE}"
            if umount /boot/efi 2>/dev/null; then
                if ! mount "$EFVI_SOURCE" /boot/efi 2>/dev/null; then
                    qual_error "failed to restore /boot/efi from ${EFVI_SOURCE}"
                    cleanup_failed=1
                fi
            else
                qual_error "failed to unmount unexpected /boot/efi source ${current_efvi:-nothing} before restoring ${EFVI_SOURCE}"
                cleanup_failed=1
            fi
            current_efvi="$(findmnt -n -o SOURCE /boot/efi 2>/dev/null || true)"
            if [ "$current_efvi" != "$EFVI_SOURCE" ]; then
                qual_error "could not verify /boot/efi restoration to ${EFVI_SOURCE} (current: ${current_efvi:-nothing})"
                cleanup_failed=1
            fi
        fi
    fi

    if (( cleanup_failed == 0 )); then
        if [ -n "${WORK:-}" ] && [ -e "$WORK" ]; then
            if rm -rf -- "$WORK"; then
                WORK=""
            else
                qual_error "failed to remove work directory ${WORK}"
                cleanup_failed=1
            fi
        fi
    else
        qual_error "cleanup incomplete; preserving ${WORK:-work directory} for inspection"
    fi

    cleanup_effective_status "$rc" "$cleanup_failed" || rc=$?
    exit "$rc"
}

run_self_tests() {
    local mode opts rel tmp rc
    local -a safe_modes=(755 750 700 0755 1755)
    local -a unsafe_modes=(775 777 757 0775 0777 002 022 "" 999)
    local -a safe_opts=(
        "rw,noatime,nodev,nosuid,noexec,nosymfollow"
        "ro,nodev,nosuid,noexec,nosymfollow"
    )
    local -a unsafe_opts=(
        "rw,noatime,nodev,nosuid,noexec"
        "rw,noatime,nodev,nosuid,nosymfollow"
        "rw,noatime,nosuid,noexec,nosymfollow"
        "rw,noatime,nodev,noexec,nosymfollow"
        "rw,noatime,nodev,nosuid,nosymfollow"
        ""
    )

    for mode in "${safe_modes[@]}"; do
        if ! output_dir_mode_is_safe "$mode"; then
            echo "self-test failed: safe mode '$mode' was rejected" >&2
            return 1
        fi
    done
    for mode in "${unsafe_modes[@]}"; do
        if output_dir_mode_is_safe "$mode"; then
            echo "self-test failed: unsafe mode '$mode' was accepted" >&2
            return 1
        fi
    done
    for opts in "${safe_opts[@]}"; do
        if ! guest_mount_options_are_safe "$opts"; then
            echo "self-test failed: safe mount options '$opts' rejected" >&2
            return 1
        fi
    done
    for opts in "${unsafe_opts[@]}"; do
        if guest_mount_options_are_safe "$opts"; then
            echo "self-test failed: unsafe mount options '$opts' accepted" >&2
            return 1
        fi
    done

    if cleanup_effective_status 0 0; then
        :
    else
        echo "self-test failed: clean success changed status" >&2
        return 1
    fi
    set +e
    cleanup_effective_status 7 0
    rc=$?
    set -e
    if [ "$rc" -ne 7 ]; then
        echo "self-test failed: original failure status was not preserved" >&2
        return 1
    fi
    set +e
    cleanup_effective_status 0 1
    rc=$?
    set -e
    if [ "$rc" -ne 1 ]; then
        echo "self-test failed: cleanup failure did not override success" >&2
        return 1
    fi
    set +e
    cleanup_effective_status 7 1
    rc=$?
    set -e
    if [ "$rc" -ne 7 ]; then
        echo "self-test failed: cleanup failure overwrote original failure" >&2
        return 1
    fi

    tmp="$(mktemp -d "${TMPDIR:-/tmp}/chv-qp4-selftest-XXXXXX")"
    SELF_TEST_TMP="$tmp"
    trap 'rm -rf -- "${SELF_TEST_TMP:-}"' EXIT

    mkdir -p "$tmp/cleanup-ok"
    set +e
    (
        set +e
        WORK="$tmp/cleanup-ok"
        BOOT_MOUNTED=0
        ROOT_MOUNTED=0
        LOOPDEV=""
        TMP_OUT=""
        UDEV_TMP=""
        EFVI_SOURCE=""
        fail_with_seven() { return 7; }
        fail_with_seven || cleanup_on_exit
    )
    rc=$?
    set -e
    if [ "$rc" -ne 7 ] || [ -e "$tmp/cleanup-ok" ]; then
        echo "self-test failed: cleanup did not preserve original status or clean workdir" >&2
        return 1
    fi

    mkdir -p "$tmp/cleanup-mount/root" "$tmp/cleanup-mount/boot"
    : > "$tmp/cleanup-mount/sentinel"
    set +e
    (
        set +e
        umount() { return 1; }
        WORK="$tmp/cleanup-mount"
        BOOT_MOUNTED=0
        ROOT_MOUNTED=1
        LOOPDEV=""
        TMP_OUT=""
        UDEV_TMP=""
        EFVI_SOURCE=""
        cleanup_on_exit
    ) 2>/dev/null
    rc=$?
    set -e
    if [ "$rc" -eq 0 ] || [ ! -f "$tmp/cleanup-mount/sentinel" ]; then
        echo "self-test failed: failed unmount did not force failure/preserve workdir" >&2
        return 1
    fi

    mkdir -p "$tmp/safe/etc/udev/rules.d"
    : > "$tmp/safe/etc/udev/rules.d/90-chv-hotplug-online.rules"
    if ! guest_path_is_symlink_free "$tmp/safe" \
        "etc/udev/rules.d/90-chv-hotplug-online.rules" file; then
        echo "self-test failed: safe udev rule path rejected" >&2
        return 1
    fi
    if ! guest_path_is_symlink_free "$tmp/safe" "etc/udev/rules.d" dir; then
        echo "self-test failed: safe udev dir path rejected" >&2
        return 1
    fi
    if ! guest_path_is_symlink_free "$tmp/safe" \
        "etc/udev/rules.d/90-chv-hotplug-online.rules" file-or-absent; then
        echo "self-test failed: safe writable rule path rejected" >&2
        return 1
    fi

    mkdir -p "$tmp/escape-target" "$tmp/symlink-parent/etc"
    ln -s "$tmp/escape-target" "$tmp/symlink-parent/etc/udev"
    if guest_path_is_symlink_free "$tmp/symlink-parent" \
        "etc/udev/rules.d/90-chv-hotplug-online.rules" file-or-absent; then
        echo "self-test failed: symlinked parent accepted" >&2
        return 1
    fi
    if safe_ensure_guest_dir_chain "$tmp/symlink-parent" "etc/udev/rules.d"; then
        echo "self-test failed: safe_ensure_guest_dir_chain followed symlink" >&2
        return 1
    fi
    if [ -e "$tmp/escape-target/rules.d" ]; then
        echo "self-test failed: symlink escape created directory outside root" >&2
        return 1
    fi

    mkdir -p "$tmp/leaf/etc/udev/rules.d"
    ln -s "$tmp/escape-target/sentinel" \
        "$tmp/leaf/etc/udev/rules.d/90-chv-hotplug-online.rules"
    if guest_path_is_symlink_free "$tmp/leaf" \
        "etc/udev/rules.d/90-chv-hotplug-online.rules" file-or-absent; then
        echo "self-test failed: symlinked udev leaf accepted" >&2
        return 1
    fi
    if guest_path_is_symlink_free "$tmp/leaf" \
        "etc/udev/rules.d/90-chv-hotplug-online.rules" file; then
        echo "self-test failed: symlinked udev leaf accepted as file" >&2
        return 1
    fi

    mkdir -p "$tmp/grub/boot"
    ln -s "$tmp/escape-target" "$tmp/grub/boot/grub"
    if guest_path_is_symlink_free "$tmp/grub" "boot/grub" dir; then
        echo "self-test failed: symlinked grub directory accepted" >&2
        return 1
    fi
    if guest_path_is_symlink_free "$tmp/grub" "boot/grub/grub.cfg" file; then
        echo "self-test failed: symlinked grub parent accepted" >&2
        return 1
    fi
    mkdir -p "$tmp/grub-leaf/boot/grub"
    ln -s "$tmp/escape-target/sentinel" "$tmp/grub-leaf/boot/grub/grub.cfg"
    if guest_path_is_symlink_free "$tmp/grub-leaf" "boot/grub/grub.cfg" file; then
        echo "self-test failed: symlinked grub.cfg accepted" >&2
        return 1
    fi

    mkdir -p "$tmp/create/etc"
    if ! safe_ensure_guest_dir_chain "$tmp/create" "etc/udev/rules.d"; then
        echo "self-test failed: safe missing directory chain was refused" >&2
        return 1
    fi
    if [ ! -d "$tmp/create/etc/udev/rules.d" ] \
        || [ -L "$tmp/create/etc/udev/rules.d" ]; then
        echo "self-test failed: safe directory chain not created correctly" >&2
        return 1
    fi

    for rel in "../escape" "/etc/passwd" "etc//udev" "etc/./udev" \
        "etc/../udev" "etc/udev/" "."; do
        if guest_path_is_symlink_free "$tmp/safe" "$rel" any; then
            echo "self-test failed: unsafe relative path '$rel' accepted" >&2
            return 1
        fi
        if safe_ensure_guest_dir_chain "$tmp/create" "$rel"; then
            echo "self-test failed: unsafe directory path '$rel' accepted" >&2
            return 1
        fi
    done

    rm -rf -- "$tmp"
    SELF_TEST_TMP=""
    trap - EXIT
    echo "self-test: ok (octal modes, mount options, cleanup status, symlink guards)"
    return 0
}

FORCE=false
SELF_TEST=false
for arg in "$@"; do
    case "$arg" in
        --force) FORCE=true ;;
        --self-test) SELF_TEST=true ;;
        *)
            qual_die "unknown argument: $arg (usage: build-guest-online-policy-image.sh [--force|--self-test])"
            ;;
    esac
done
if [ "$SELF_TEST" = true ]; then
    if [ "$FORCE" = true ]; then
        qual_die "--self-test cannot be combined with --force"
    fi
    run_self_tests
    exit 0
fi

[ "$(id -u)" -eq 0 ] || qual_die "must run as root (loop mounts)"
[[ "$EXPECTED_INPUT_SHA256" =~ ^[0-9a-f]{64}$ ]] \
    || qual_die "EXPECTED_INPUT_SHA256 must be a lowercase 64-hex SHA-256 digest"
if [ -n "$EXPECTED_OUTPUT_SHA256" ]; then
    [[ "$EXPECTED_OUTPUT_SHA256" =~ ^[0-9a-f]{64}$ ]] \
        || qual_die "EXPECTED_OUTPUT_SHA256 must be a lowercase 64-hex SHA-256 digest when set"
fi

CHV_QUAL_ROOT="${CHV_QUAL_ROOT%/}"
case "$CHV_QUAL_ROOT" in
    /*) ;;
    *) qual_die "CHV_QUAL_ROOT must be an absolute path" ;;
esac
case "$GUEST_STOCK_IMAGE" in
    "${CHV_QUAL_ROOT}"/*) ;;
    *) qual_die "GUEST_STOCK_IMAGE must be under CHV_QUAL_ROOT (${CHV_QUAL_ROOT})" ;;
esac
case "$GUEST_OUTPUT_IMAGE" in
    "${CHV_QUAL_ROOT}"/*) ;;
    *) qual_die "GUEST_OUTPUT_IMAGE must be under CHV_QUAL_ROOT (${CHV_QUAL_ROOT})" ;;
esac
[ "$GUEST_STOCK_IMAGE" != "$GUEST_OUTPUT_IMAGE" ] \
    || qual_die "GUEST_STOCK_IMAGE and GUEST_OUTPUT_IMAGE must differ"
[ ! -L "$GUEST_STOCK_IMAGE" ] || qual_die "stock image ${GUEST_STOCK_IMAGE} is a symlink"
[ ! -L "$GUEST_OUTPUT_IMAGE" ] || qual_die "output image ${GUEST_OUTPUT_IMAGE} is a symlink"
[ -s "$GUEST_STOCK_IMAGE" ] || qual_die "stock image missing: ${GUEST_STOCK_IMAGE}"
qual_check_path "$CHV_QUAL_ROOT" "CHV_QUAL_ROOT"
qual_ensure_root_dir "$CHV_QUAL_ROOT" "qualification root"
qual_ensure_root_dir "${CHV_QUAL_ROOT}/images" "qualification images dir"
qual_check_path "$GUEST_STOCK_IMAGE" "stock image"
qual_check_path "$GUEST_OUTPUT_IMAGE" "output image"
qual_assert_root_owned_file "$GUEST_STOCK_IMAGE" "stock image"

OUTPUT_DIR="$(dirname "$GUEST_OUTPUT_IMAGE")"
[ -d "$OUTPUT_DIR" ] || qual_die "output directory missing: ${OUTPUT_DIR}"
[ ! -L "$OUTPUT_DIR" ] || qual_die "output directory is a symlink: ${OUTPUT_DIR}"
[ "$(stat -c '%u' "$OUTPUT_DIR")" = "0" ] \
    || qual_die "output directory must be root-owned: ${OUTPUT_DIR}"
OUTPUT_DIR_MODE="$(stat -c '%a' "$OUTPUT_DIR")"
output_dir_mode_is_safe "$OUTPUT_DIR_MODE" \
    || qual_die "output directory must not be group/other writable: ${OUTPUT_DIR} (mode ${OUTPUT_DIR_MODE})"
qual_check_path "$OUTPUT_DIR" "output directory"

command -v qemu-img >/dev/null 2>&1 \
    || qual_die "qemu-img missing — install qemu-utils"
for tool in losetup blkid findmnt sha256sum sed grep awk mount umount stat mktemp; do
    command -v "$tool" >/dev/null 2>&1 || qual_die "required tool missing: $tool"
done

if [ -e "$GUEST_OUTPUT_IMAGE" ] && [ "$FORCE" != true ]; then
    qual_die "output exists: ${GUEST_OUTPUT_IMAGE} (use --force to rebuild; never overwrite a qualification artifact without a new attempt/run id)"
fi
if [ -e "$GUEST_OUTPUT_IMAGE" ]; then
    qual_assert_root_owned_file "$GUEST_OUTPUT_IMAGE" "existing output image"
fi

INPUT_SHA="$(sha256_of "$GUEST_STOCK_IMAGE")"
if [ "$INPUT_SHA" != "$EXPECTED_INPUT_SHA256" ]; then
    qual_die "stock image digest mismatch: expected ${EXPECTED_INPUT_SHA256}, computed ${INPUT_SHA}"
fi
qual_pass "stock image digest verified: ${INPUT_SHA}"

# Guard against the cloud image ESP label colliding with the host /boot/efi,
# matching scripts/integration/qual/patch-guest-image.sh.
EFVI_SOURCE=""
if findmnt -n /boot/efi >/dev/null 2>&1; then
    EFVI_SOURCE="$(findmnt -n -o SOURCE /boot/efi)"
    qual_info "/boot/efi mounted from ${EFVI_SOURCE} — will verify after detach"
fi

WORK="$(mktemp -d /tmp/chv-b43-guest-XXXXXX)"
BOOT_MOUNTED=0
ROOT_MOUNTED=0
LOOPDEV=""
TMP_OUT=""
UDEV_TMP=""
SELF_TEST_TMP=""
trap cleanup_on_exit EXIT
mkdir -p "${WORK}/root" "${WORK}/boot"

qual_info "converting stock qcow2 to raw"
qemu-img convert -O raw "$GUEST_STOCK_IMAGE" "${WORK}/guest.raw"
LOOPDEV="$(losetup -Pf --show "${WORK}/guest.raw")"
qual_info "loop device: ${LOOPDEV}"
for _ in $(seq 1 20); do
    [ -b "${LOOPDEV}p1" ] && break
    sleep 0.5
done
[ -b "${LOOPDEV}p1" ] || qual_die "partition 1 did not appear on ${LOOPDEV}"

ROOT_PARTITION=""
BOOT_PARTITION=""
for part in "${LOOPDEV}"p*; do
    [ -b "$part" ] || continue
    [ "$(blkid -o value -s TYPE "$part" 2>/dev/null || true)" = "ext4" ] || continue
    label="$(blkid -o value -s LABEL "$part" 2>/dev/null || true)"
    case "$label" in
        cloudimg-rootfs) ROOT_PARTITION="$part" ;;
        BOOT) BOOT_PARTITION="$part" ;;
    esac
done
[ -n "$ROOT_PARTITION" ] \
    || qual_die "no ext4 cloudimg-rootfs partition found on ${LOOPDEV} (unexpected image layout)"
[ -n "$BOOT_PARTITION" ] \
    || qual_die "no ext4 BOOT-label partition found on ${LOOPDEV} (unexpected image layout)"

if ! mount -t ext4 -o "$GUEST_MOUNT_OPTIONS" "$BOOT_PARTITION" "${WORK}/boot"; then
    qual_die "failed to mount guest BOOT partition with required protections (${GUEST_MOUNT_OPTIONS}); refusing"
fi
BOOT_MOUNTED=1
verify_guest_mount_options "${WORK}/boot" \
    || qual_die "guest BOOT mount is missing required protections (${GUEST_MOUNT_OPTIONS}); refusing"
if ! mount -t ext4 -o "$GUEST_MOUNT_OPTIONS" "$ROOT_PARTITION" "${WORK}/root"; then
    qual_die "failed to mount guest root partition with required protections (${GUEST_MOUNT_OPTIONS}); refusing"
fi
ROOT_MOUNTED=1
verify_guest_mount_options "${WORK}/root" \
    || qual_die "guest root mount is missing required protections (${GUEST_MOUNT_OPTIONS}); refusing"

GRUB_REL="grub/grub.cfg"
if ! guest_path_is_symlink_free "${WORK}/boot" "$GRUB_REL" file; then
    qual_die "refusing guest grub path with symlink/non-regular component: /${GRUB_REL}"
fi
GRUB_CFG="${WORK}/boot/${GRUB_REL}"

LINUX_BEFORE="$(grep -cE '^[[:space:]]*linux' "$GRUB_CFG" || true)"
[ "$LINUX_BEFORE" -ge 1 ] || qual_die "no linux entries found in ${GRUB_CFG}"

# Base boot patch (same intent as scripts/integration/qual/patch-guest-image.sh):
# root by device and no initrd lines.
sed -i 's/root=LABEL=cloudimg-rootfs/root=\/dev\/vda1/g' "$GRUB_CFG"
sed -i '/^[[:space:]]*initrd\b/d' "$GRUB_CFG"
if ! guest_path_is_symlink_free "${WORK}/boot" "$GRUB_REL" file; then
    qual_die "guest grub path became a symlink/non-regular file after sed temp creation; refusing"
fi

# ACPI memory online policy on every linux command line. Refuse pre-existing
# conflicting policy values instead of silently rewriting them.
if grep -E '^[[:space:]]*linux\b' "$GRUB_CFG" \
    | grep -qE 'memhp_default_state='; then
    if grep -E '^[[:space:]]*linux\b' "$GRUB_CFG" \
        | grep -vE 'memhp_default_state=online([[:space:]]|$)' >/dev/null; then
        qual_die "grub.cfg contains an unexpected/conflicting memhp_default_state value"
    fi
fi
sed -i -E '/^[[:space:]]*linux([[:space:]]|$)/{
    /memhp_default_state=online([[:space:]]|$)/! s/[[:space:]]*$/ memhp_default_state=online/
}' "$GRUB_CFG"
if ! guest_path_is_symlink_free "${WORK}/boot" "$GRUB_REL" file; then
    qual_die "guest grub path became a symlink/non-regular file after policy edit; refusing"
fi

ROOT_PATCHED="$(grep -c 'root=/dev/vda1' "$GRUB_CFG" || true)"
[ "$ROOT_PATCHED" -ge "$LINUX_BEFORE" ] \
    || qual_die "not every linux entry was patched to root=/dev/vda1"
if grep -qE '^[[:space:]]*initrd\b' "$GRUB_CFG"; then
    qual_die "initrd lines remain in grub.cfg after patch"
fi
MEMHP_PATCHED="$(grep -E '^[[:space:]]*linux\b' "$GRUB_CFG" \
    | grep -cE 'memhp_default_state=online([[:space:]]|$)' || true)"
[ "$MEMHP_PATCHED" -eq "$LINUX_BEFORE" ] \
    || qual_die "not every linux entry carries memhp_default_state=online"
if grep -E '^[[:space:]]*linux\b' "$GRUB_CFG" \
    | grep -E 'memhp_default_state=' \
    | grep -qvE 'memhp_default_state=online([[:space:]]|$)'; then
    qual_die "grub.cfg contains a non-online memhp_default_state value"
fi

UDEV_DIR_REL="etc/udev/rules.d"
safe_ensure_guest_dir_chain "${WORK}/root" "$UDEV_DIR_REL" \
    || qual_die "refusing guest udev directory path with symlink/non-directory component: /${UDEV_DIR_REL}"
if ! guest_path_is_symlink_free "${WORK}/root" "$UDEV_RULE_REL" file-or-absent; then
    qual_die "refusing guest udev rule path with symlink/non-regular leaf: /${UDEV_RULE_REL}"
fi
UDEV_PATH="${WORK}/root/${UDEV_RULE_REL}"
UDEV_TMP="$(mktemp "${WORK}/root/${UDEV_DIR_REL}/.chv-udev-rule-XXXXXX")"
cat > "$UDEV_TMP" <<'EOF'
# #1204 B4.3 QP-4 deterministic ACPI CPU/memory online policy.
# Guest cmdline also carries memhp_default_state=online.
SUBSYSTEM=="cpu", ACTION=="add", TEST=="online", ATTR{online}="1"
SUBSYSTEM=="memory", ACTION=="add", TEST=="state", ATTR{state}="online"
EOF
chown 0:0 "$UDEV_TMP"
chmod 0644 "$UDEV_TMP"
[ "$(sha256_of "$UDEV_TMP")" = "$UDEV_RULE_SHA256" ] \
    || qual_die "udev rule content hash mismatch after write"
if ! guest_path_is_symlink_free "${WORK}/root" "$UDEV_RULE_REL" file-or-absent; then
    qual_die "guest udev rule path changed to symlink/non-regular before rename; refusing"
fi
mv -f -- "$UDEV_TMP" "$UDEV_PATH"
UDEV_TMP=""
if ! guest_path_is_symlink_free "${WORK}/root" "$UDEV_RULE_REL" file; then
    qual_die "guest udev rule path is not a symlink-free regular file after rename; refusing"
fi
chown 0:0 "$UDEV_PATH"
chmod 0644 "$UDEV_PATH"
[ "$(sha256_of "$UDEV_PATH")" = "$UDEV_RULE_SHA256" ] \
    || qual_die "udev rule content hash mismatch after install"

GRUB_SHA="$(sha256_of "$GRUB_CFG")"
UDEV_SHA="$(sha256_of "$UDEV_PATH")"

umount "${WORK}/boot"
BOOT_MOUNTED=0
umount "${WORK}/root"
ROOT_MOUNTED=0
losetup -d "${LOOPDEV}"
LOOPDEV=""

TMP_OUT="${OUTPUT_DIR}/.tmp-noble-b43-online-$$.qcow2"
qemu-img convert -O qcow2 "${WORK}/guest.raw" "$TMP_OUT"
chown 0:0 "$TMP_OUT"
chmod 0644 "$TMP_OUT"
qual_assert_root_owned_file "$TMP_OUT" "temporary patched guest image"
OUTPUT_SHA="$(sha256_of "$TMP_OUT")"
if [ -n "$EXPECTED_OUTPUT_SHA256" ] && [ "$OUTPUT_SHA" != "$EXPECTED_OUTPUT_SHA256" ]; then
    qual_die "output image digest mismatch: expected ${EXPECTED_OUTPUT_SHA256}, computed ${OUTPUT_SHA} (existing output preserved)"
fi
mv -f "$TMP_OUT" "$GUEST_OUTPUT_IMAGE"
TMP_OUT=""
qual_assert_root_owned_file "$GUEST_OUTPUT_IMAGE" "patched guest image"
if [ -n "$EXPECTED_OUTPUT_SHA256" ]; then
    qual_pass "output image digest verified: ${OUTPUT_SHA}"
else
    qual_warn "EXPECTED_OUTPUT_SHA256 unset — computed output digest ${OUTPUT_SHA}; record and pin this digest before a live run"
fi

MANIFEST="${GUEST_OUTPUT_IMAGE}.manifest.txt"
{
    printf 'qp=QP-4\n'
    printf 'run_utc=%s\n' "$(date -u +%FT%TZ)"
    printf 'script=scripts/qual/1204/build-guest-online-policy-image.sh\n'
    printf 'script_sha256=%s\n' "$(sha256_of "${SCRIPT_DIR}/build-guest-online-policy-image.sh")"
    printf 'stock_image=%s\n' "$GUEST_STOCK_IMAGE"
    printf 'stock_sha256=%s\n' "$INPUT_SHA"
    printf 'output_image=%s\n' "$GUEST_OUTPUT_IMAGE"
    printf 'output_sha256=%s\n' "$OUTPUT_SHA"
    printf 'expected_output_sha256=%s\n' "${EXPECTED_OUTPUT_SHA256:-unset}"
    printf 'linux_entries=%s\n' "$LINUX_BEFORE"
    printf 'grub_cmdline_policy=memhp_default_state=online\n'
    printf 'grub_cfg_sha256=%s\n' "$GRUB_SHA"
    printf 'udev_rule_path=/%s\n' "$UDEV_RULE_REL"
    printf 'udev_rule_sha256=%s\n' "$UDEV_SHA"
    printf 'udev_rule_pinned_sha256=%s\n' "$UDEV_RULE_SHA256"
    printf 'guest_mount_options=%s\n' "$GUEST_MOUNT_OPTIONS"
    printf 'qemu_img_version=%s\n' "$(qemu-img --version | head -1)"
    printf 'blkid_version=%s\n' "$(blkid --version 2>/dev/null | head -1 || true)"
} > "${MANIFEST}.tmp"
chown 0:0 "${MANIFEST}.tmp"
chmod 0644 "${MANIFEST}.tmp"
mv -f "${MANIFEST}.tmp" "$MANIFEST"
qual_assert_root_owned_file "$MANIFEST" "guest online-policy manifest"

qual_pass "patched image written: ${GUEST_OUTPUT_IMAGE} (sha256 ${OUTPUT_SHA})"
qual_pass "manifest written: ${MANIFEST}"

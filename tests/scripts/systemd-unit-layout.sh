#!/usr/bin/env bash
# Regression coverage for #1078: tarball installs must not leave units in
# /etc/systemd/system (they shadow package units forever), pristine legacy
# copies must be cleaned, and operator-modified units must survive.
#
# Covers the shared helper, the package cleanup wrapper, all four CHV units,
# every historical unit body in the frozen allowlist, tarball <-> package
# transitions, repeated installs, missing-helper fallbacks, paths with spaces,
# and daemon-reload behavior. Runs unprivileged.
#
# Usage: ./tests/scripts/systemd-unit-layout.sh

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
LIB="${REPO_ROOT}/packaging/scripts/lib/systemd-unit-layout.sh"
WRAPPER="${REPO_ROOT}/packaging/scripts/lib/chv-clean-legacy-units.sh"
FIXTURES="${REPO_ROOT}/tests/fixtures/legacy-units"
UNITS="chv-controlplane chv-agent chv-stord chv-nwd"

failures=0
fail() { echo "FAIL: $*" >&2; failures=$((failures + 1)); }
pass() { echo "ok: $*"; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

sandbox() {
    local name="$1"
    SB="${TMP}/${name}"
    mkdir -p "${SB}/etc" "${SB}/vendor" "${SB}/state" "${SB}/tmpfiles" "${SB}/bin"
    export CHV_SYSTEMD_ETC_DIR="${SB}/etc"
    export CHV_SYSTEMD_VENDOR_DIR="${SB}/vendor"
    export CHV_SYSTEMD_STATE_DIR="${SB}/state"
    export CHV_TMPFILES_DIR="${SB}/tmpfiles"
}

load_lib() {
    # shellcheck source=/dev/null
    . "$LIB"
}

assert_vendor_matches() {
    local src="$1" unit
    for unit in $UNITS; do
        if [ ! -f "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service" ]; then
            fail "vendor unit missing: ${unit}.service"
        elif ! cmp -s "${src}/${unit}.service" "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service"; then
            fail "vendor unit differs from canonical: ${unit}.service"
        fi
        if [ ! -f "${CHV_SYSTEMD_STATE_DIR}/${unit}.service" ]; then
            fail "staged tarball unit missing: ${unit}.service"
        fi
    done
}

make_command_stubs() {
    cat > "${SB}/bin/systemctl" <<'EOF'
#!/bin/sh
echo "systemctl $*" >> "${RELOAD_LOG:-/dev/null}"
exit "${SYSTEMCTL_RC:-0}"
EOF
    cat > "${SB}/bin/systemd-tmpfiles" <<'EOF'
#!/bin/sh
exit 0
EOF
    cat > "${SB}/bin/dpkg-query" <<'EOF'
#!/bin/sh
[ "${1:-}" = "-S" ] || exit 1
[ "${2:-}" = "${CHV_TEST_PACKAGE_OWNED:-}" ] && exit 0
exit 1
EOF
    cat > "${SB}/bin/rpm" <<'EOF'
#!/bin/sh
exit 1
EOF
    chmod +x "${SB}/bin/systemctl" "${SB}/bin/systemd-tmpfiles" \
        "${SB}/bin/dpkg-query" "${SB}/bin/rpm"
}

# ---------------------------------------------------------------------------
# 1. Fresh tarball install: vendor + state only, no /etc shadowing, repeatable.
# ---------------------------------------------------------------------------
sandbox fresh
load_lib
chv_install_tarball_units "${REPO_ROOT}/packaging/systemd" "$LIB" \
    || fail "fresh chv_install_tarball_units returned non-zero"
assert_vendor_matches "${REPO_ROOT}/packaging/systemd"
for unit in $UNITS; do
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "fresh install wrote /etc/${unit}.service"
done
[ -f "${CHV_SYSTEMD_STATE_DIR}/systemd-unit-layout.sh" ] \
    || fail "helper was not staged for later uninstall"
chv_install_tarball_units "${REPO_ROOT}/packaging/systemd" "$LIB" \
    || fail "repeated chv_install_tarball_units returned non-zero"
assert_vendor_matches "${REPO_ROOT}/packaging/systemd"
pass "fresh tarball install uses vendor units and is idempotent"

sandbox unsafe-state
load_lib
if CHV_SYSTEMD_STATE_DIR=/ chv_install_tarball_units \
    "${REPO_ROOT}/packaging/systemd" "$LIB" >"${SB}/unsafe-install.log" 2>&1; then
    fail "tarball install accepted an unsafe state directory"
fi
grep -q "refusing to use unsafe state directory" "${SB}/unsafe-install.log" \
    || fail "tarball install did not explain the unsafe state-directory refusal"
CHV_SYSTEMD_STATE_DIR=/ chv_restore_tarball_units >"${SB}/unsafe-restore.log" 2>&1
grep -q "refusing to use unsafe state directory" "${SB}/unsafe-restore.log" \
    || fail "tarball restore did not explain the unsafe state-directory refusal"
pass "unsafe state directories are refused before vendor/state writes"

# ---------------------------------------------------------------------------
# 2. Legacy cleanup: every allowlist entry (all historical unit bodies) and
#    both current canonical source directories are recognized.
# ---------------------------------------------------------------------------
fixture_count=0
for fixture in "${FIXTURES}"/chv-*.service.*; do
    [ -f "$fixture" ] || continue
    fixture_count=$((fixture_count + 1))
    name="${fixture##*/}"
    unit="${name%%.*}"
    expected_hash="${name##*.}"
    actual_hash="$(sha256sum "$fixture" | awk '{print $1}')"
    [ "$actual_hash" = "$expected_hash" ] \
        || fail "fixture filename hash mismatch: ${name}"
    sandbox "fixture-${fixture_count}"
    load_lib
    cp "$fixture" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
    chv_remove_legacy_etc_units >"${SB}/cleanup.log" 2>&1 \
        || fail "legacy cleanup failed for ${name}"
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "allowlisted historical unit survived: ${name}"
    [ "$CHV_LEGACY_UNITS_REMOVED" = "1" ] \
        || fail "allowlisted historical unit not reported removed: ${name}"
done
[ "$fixture_count" -ge 69 ] \
    || fail "expected at least 69 historical unit fixtures, found ${fixture_count}"

for variant in packaging/systemd docs/examples/systemd; do
    sandbox "legacy-$(basename "$variant")"
    load_lib
    for unit in $UNITS; do
        cp "${REPO_ROOT}/${variant}/${unit}.service" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
    done
    chv_remove_legacy_etc_units >"${SB}/cleanup.log" 2>&1 \
        || fail "legacy cleanup returned non-zero (${variant})"
    [ "$CHV_LEGACY_UNITS_REMOVED" = "1" ] \
        || fail "legacy cleanup did not report removal (${variant})"
    for unit in $UNITS; do
        [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
            && fail "pristine legacy ${variant} ${unit}.service survived"
    done
done
sandbox legacy-clean
load_lib
chv_remove_legacy_etc_units >/dev/null 2>&1 || fail "clean-host cleanup returned non-zero"
[ "$CHV_LEGACY_UNITS_REMOVED" = "0" ] || fail "clean host reported removals"
pass "all ${fixture_count} allowlisted historical unit bodies are removed"

# ---------------------------------------------------------------------------
# 3. Operator-modified units, symlinks, and package-owned files are preserved.
# ---------------------------------------------------------------------------
sandbox modified
load_lib
for unit in $UNITS; do
    cp "${REPO_ROOT}/packaging/systemd/${unit}.service" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
    printf '\n# operator override\n' >> "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
done
rm -f "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"
ln -s "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service" "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"
warn_out="${SB}/warnings.txt"
chv_remove_legacy_etc_units 2>"$warn_out" || fail "modified-unit cleanup returned non-zero"
[ "$CHV_LEGACY_UNITS_REMOVED" = "0" ] || fail "modified units were reported as removed"
for unit in $UNITS; do
    if [ "$unit" = "chv-agent" ]; then
        [ -L "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
            || fail "symlinked ${unit}.service was replaced"
    else
        [ -f "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
            || fail "modified ${unit}.service was deleted"
    fi
done
grep -q "preserving the local unit" "$warn_out" \
    || fail "modified unit did not produce a preservation warning"
grep -q "is a symlink" "$warn_out" \
    || fail "symlinked unit did not produce a warning"

sandbox package-owned
load_lib
make_command_stubs
cp "${REPO_ROOT}/packaging/systemd/chv-agent.service" "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"
export CHV_TEST_PACKAGE_OWNED="${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"
PATH="${SB}/bin:/usr/bin:/bin" chv_remove_legacy_etc_units >"${SB}/owned.log" 2>&1 \
    || fail "package-owned cleanup returned non-zero"
[ -f "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service" ] \
    || fail "package-owned /etc unit was deleted"
grep -q "is package-owned" "${SB}/owned.log" \
    || fail "package-owned unit did not produce a warning"
unset CHV_TEST_PACKAGE_OWNED
# usrmerge: the package DB may record /lib/... while the installer uses
# /usr/lib/... (or vice versa). Ownership checks must try both spellings.
sandbox usrmerge
load_lib
make_command_stubs
cat > "${SB}/bin/dpkg-query" <<'EOF'
#!/bin/sh
[ "${1:-}" = "-S" ] || exit 1
case "${2:-}" in
    /lib/systemd/system/chv-agent.service|/usr/lib/systemd/system/chv-agent.service)
        exit 0 ;;
esac
exit 1
EOF
chmod +x "${SB}/bin/dpkg-query"
if PATH="${SB}/bin:/usr/bin:/bin" chv_path_owned_by_package /usr/lib/systemd/system/chv-agent.service; then
    pass "usrmerge /usr/lib path resolves to a /lib package-owned path"
else
    fail "usrmerge /usr/lib path did not resolve package ownership"
fi
if PATH="${SB}/bin:/usr/bin:/bin" chv_path_owned_by_package /lib/systemd/system/chv-agent.service; then
    pass "usrmerge /lib path resolves to a /usr/lib package-owned path"
else
    fail "usrmerge /lib path did not resolve package ownership"
fi
if PATH="${SB}/bin:/usr/bin:/bin" chv_path_owned_by_package /usr/lib/systemd/system/chv-nwd.service; then
    fail "unrelated path reported as package-owned"
else
    pass "unrelated vendor path is not package-owned"
fi

pass "operator-modified, symlinked, and package-owned units are preserved"

# ---------------------------------------------------------------------------
# 4. Tarball <-> package transitions resolve through the vendor path, restore
#    on package removal, and never remove package-owned vendor files.
# ---------------------------------------------------------------------------
sandbox mixed
load_lib
chv_install_tarball_units "${REPO_ROOT}/packaging/systemd" "$LIB" \
    || fail "mixed-host tarball install failed"
mkdir -p "${SB}/pkg"
for unit in $UNITS; do
    cp "${REPO_ROOT}/packaging/systemd/${unit}.service" "${SB}/pkg/${unit}.service"
    printf '\n# package build marker\n' >> "${SB}/pkg/${unit}.service"
    install -m 0644 "${SB}/pkg/${unit}.service" "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service"
done
for unit in $UNITS; do
    grep -q "# package build marker" "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service" \
        || fail "package unit did not replace ${unit}.service at the vendor path"
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "mixed host still has an /etc shadow for ${unit}.service"
done
# Package removal deletes vendor files; postremove restores tarball copies.
for unit in $UNITS; do rm -f "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service"; done
chv_restore_tarball_units || fail "tarball restore returned non-zero"
[ "$CHV_TARBALL_UNITS_RESTORED" = "1" ] || fail "restore did not report work"
assert_vendor_matches "${REPO_ROOT}/packaging/systemd"
# Reinstall the tarball over the restored copies (idempotent transition).
chv_install_tarball_units "${REPO_ROOT}/packaging/systemd" "$LIB" \
    || fail "tarball reinstall after package removal failed"
assert_vendor_matches "${REPO_ROOT}/packaging/systemd"
# A package-owned vendor file must survive an explicit tarball uninstall.
make_command_stubs
export CHV_TEST_PACKAGE_OWNED="${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service"
PATH="${SB}/bin:/usr/bin:/bin" chv_remove_tarball_units \
    || fail "tarball removal returned non-zero"
[ -f "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service" ] \
    || fail "package-owned vendor unit was removed"
for unit in chv-controlplane chv-stord chv-nwd; do
    [ -e "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service" ] \
        && fail "tarball uninstall left ${unit}.service"
done
unset CHV_TEST_PACKAGE_OWNED
# Package -> tarball: a direct tarball install must not overwrite units the
# package manager owns. The tarball copy is still staged, and package removal
# restores it. Symlinked vendor paths are never followed.
sandbox package-to-tarball
load_lib
make_command_stubs
for unit in $UNITS; do
    printf '# package-owned %s\n' "$unit" > "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service"
done
export CHV_TEST_PACKAGE_OWNED="${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service"
PATH="${SB}/bin:/usr/bin:/bin" chv_install_tarball_units \
    "${REPO_ROOT}/packaging/systemd" "$LIB"     || fail "package -> tarball install returned non-zero"
[ "$(cat "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service")" = "# package-owned chv-agent" ] \
    || fail "tarball install overwrote a package-owned vendor unit"
for unit in $UNITS; do
    cmp -s "${REPO_ROOT}/packaging/systemd/${unit}.service" \
        "${CHV_SYSTEMD_STATE_DIR}/${unit}.service" \
        || fail "tarball install did not stage ${unit}.service"
done
for unit in chv-controlplane chv-stord chv-nwd; do
    cmp -s "${REPO_ROOT}/packaging/systemd/${unit}.service" \
        "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service" \
        || fail "tarball install did not update non-package ${unit}.service"
done
rm -f "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service"
chv_restore_tarball_units || fail "restore after package removal failed"
cmp -s "${REPO_ROOT}/packaging/systemd/chv-agent.service" \
    "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service" \
    || fail "package removal did not restore the staged tarball unit"
unset CHV_TEST_PACKAGE_OWNED

sandbox vendor-symlink
load_lib
mkdir -p "${SB}/real"
printf '# symlink target\n' > "${SB}/real/target"
ln -s "${SB}/real/target" "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service"
chv_install_tarball_units "${REPO_ROOT}/packaging/systemd" "$LIB" \
    || fail "tarball install with a symlinked vendor unit returned non-zero"
[ -L "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service" ] \
    || fail "tarball install replaced a symlinked vendor unit"
[ "$(cat "${SB}/real/target")" = "# symlink target" ] \
    || fail "tarball install followed a symlinked vendor unit"
pass "package -> tarball preserves package-owned units and restores later"

pass "tarball <-> package transitions resolve through the vendor path"

# ---------------------------------------------------------------------------
# 5. Package cleanup wrapper (the code postinstall invokes) is POSIX-safe,
#    removes pristine copies, and preserves modified ones.
# ---------------------------------------------------------------------------
sandbox package-wrapper
mkdir -p "${SB}/pkg"
cp "$LIB" "$WRAPPER" "${SB}/pkg/"
for unit in $UNITS; do
    cp "${REPO_ROOT}/packaging/systemd/${unit}.service" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
done
printf '\n# operator override\n' >> "${CHV_SYSTEMD_ETC_DIR}/chv-stord.service"
wrapper_out="${SB}/wrapper.out"
if CHV_SYSTEMD_ETC_DIR="$CHV_SYSTEMD_ETC_DIR" \
   CHV_SYSTEMD_VENDOR_DIR="$CHV_SYSTEMD_VENDOR_DIR" \
   CHV_SYSTEMD_STATE_DIR="$CHV_SYSTEMD_STATE_DIR" \
   sh "${SB}/pkg/chv-clean-legacy-units.sh" >"$wrapper_out" 2>&1; then
    pass "package cleanup wrapper exits 0"
else
    fail "package cleanup wrapper failed: $(cat "$wrapper_out")"
fi
for unit in chv-controlplane chv-agent chv-nwd; do
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "package wrapper left pristine ${unit}.service"
done
[ -e "${CHV_SYSTEMD_ETC_DIR}/chv-stord.service" ] \
    || fail "package wrapper removed a modified unit"
grep -q "preserving the local unit" "$wrapper_out" \
    || fail "package wrapper did not warn about the modified unit"
# Both packages invoke the cleanup from their own postinstall. Running the
# second package's copy must be a no-op and must not touch the modified unit.
mkdir -p "${SB}/pkg-node"
cp "$LIB" "$WRAPPER" "${SB}/pkg-node/"
before="$(sha256sum "${CHV_SYSTEMD_ETC_DIR}/chv-stord.service" | awk '{print $1}')"
CHV_SYSTEMD_ETC_DIR="$CHV_SYSTEMD_ETC_DIR" \
CHV_SYSTEMD_VENDOR_DIR="$CHV_SYSTEMD_VENDOR_DIR" \
CHV_SYSTEMD_STATE_DIR="$CHV_SYSTEMD_STATE_DIR" \
    sh "${SB}/pkg-node/chv-clean-legacy-units.sh" >"${SB}/wrapper2.out" 2>&1 \
    || fail "second package cleanup invocation failed"
after="$(sha256sum "${CHV_SYSTEMD_ETC_DIR}/chv-stord.service" | awk '{print $1}')"
[ "$before" = "$after" ] || fail "second package cleanup modified an admin unit"

# Full-history validation when the checkout has it (skips in shallow CI).
if command -v python3 >/dev/null 2>&1; then
    python3 -B "${REPO_ROOT}/tests/scripts/validate-legacy-unit-allowlist.py" \
        || fail "allowlist history validation failed"
fi

# ---------------------------------------------------------------------------
# 6. Missing-helper fallbacks in both installers keep the vendor layout and
#    only remove /etc copies identical to the units being installed.
# ---------------------------------------------------------------------------
sandbox fallback
make_command_stubs
mkdir -p "${SB}/isolated" "${SB}/extract/systemd" "${SB}/extract/tmpfiles"
cp "${REPO_ROOT}/scripts/install.sh" "${SB}/isolated/install.sh"
cp "${REPO_ROOT}"/packaging/systemd/*.service "${SB}/extract/systemd/"
cp "${REPO_ROOT}/packaging/tmpfiles/chv-node.conf" "${SB}/extract/tmpfiles/"
for unit in $UNITS; do
    cp "${SB}/extract/systemd/${unit}.service" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
done
printf '\n# operator override\n' >> "${CHV_SYSTEMD_ETC_DIR}/chv-nwd.service"
printf '# package-owned chv-agent\n' > "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service"
export CHV_TEST_PACKAGE_OWNED="${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service"
export RELOAD_LOG="${SB}/fallback-reload.log"
(
    # The command stubs must not leak into the parent harness.
    # shellcheck disable=SC2030
    export PATH="${SB}/bin:/usr/bin:/bin"
    export CHV_HOST_ETC="${SB}/host-etc"
    export CHV_SYSTEMD_ETC_DIR CHV_SYSTEMD_VENDOR_DIR CHV_SYSTEMD_STATE_DIR CHV_TMPFILES_DIR
    # shellcheck source=/dev/null
    . "${SB}/isolated/install.sh"
    # Consumed by the sourced install.sh function below.
    # shellcheck disable=SC2034
    EXTRACT_DIR="${SB}/extract"
    install_systemd_services
) >"${SB}/install-fallback.log" 2>&1 \
    || fail "install.sh fallback path failed: $(tail -5 "${SB}/install-fallback.log")"
for unit in chv-controlplane chv-agent chv-stord; do
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "install.sh fallback left pristine ${unit}.service in /etc"
    [ -f "${CHV_SYSTEMD_VENDOR_DIR}/${unit}.service" ] \
        || fail "install.sh fallback did not install vendor ${unit}.service"
done
[ -f "${CHV_SYSTEMD_ETC_DIR}/chv-nwd.service" ] \
    || fail "install.sh fallback removed a modified unit"
[ "$(cat "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service")" = "# package-owned chv-agent" ] \
    || fail "install.sh fallback overwrote a package-owned vendor unit"
grep -q "daemon-reload" "$RELOAD_LOG" \
    || fail "install.sh fallback did not reload systemd"
unset CHV_TEST_PACKAGE_OWNED

# quick-install fallback, isolated from the repository helper.
sandbox quick-fallback
make_command_stubs
mkdir -p "${SB}/isolated" "${SB}/extract/systemd" "${SB}/extract/tmpfiles"
cp "${REPO_ROOT}/scripts/quick-install.sh" "${SB}/isolated/quick-install.sh"
cp "${REPO_ROOT}"/packaging/systemd/*.service "${SB}/extract/systemd/"
cp "${REPO_ROOT}/packaging/tmpfiles/chv-node.conf" "${SB}/extract/tmpfiles/"
for unit in $UNITS; do
    cp "${SB}/extract/systemd/${unit}.service" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
done
printf '\n# operator override\n' >> "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"
printf '# package-owned chv-nwd\n' > "${CHV_SYSTEMD_VENDOR_DIR}/chv-nwd.service"
export CHV_TEST_PACKAGE_OWNED="${CHV_SYSTEMD_VENDOR_DIR}/chv-nwd.service"
(
    # shellcheck disable=SC2031
    export PATH="${SB}/bin:/usr/bin:/bin"
    export CHV_SYSTEMD_ETC_DIR CHV_SYSTEMD_VENDOR_DIR CHV_SYSTEMD_STATE_DIR CHV_TMPFILES_DIR
    # shellcheck source=/dev/null
    . "${SB}/isolated/quick-install.sh"
    install_tarball_systemd_units "${SB}/extract"
) >"${SB}/quick-fallback.log" 2>&1 \
    || fail "quick-install fallback path failed: $(tail -5 "${SB}/quick-fallback.log")"
for unit in chv-controlplane chv-stord chv-nwd; do
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "quick-install fallback left pristine ${unit}.service in /etc"
done
[ -f "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service" ] \
    || fail "quick-install fallback removed a modified unit"
[ -f "${CHV_SYSTEMD_VENDOR_DIR}/chv-agent.service" ] \
    || fail "quick-install fallback did not install vendor units"
[ "$(cat "${CHV_SYSTEMD_VENDOR_DIR}/chv-nwd.service")" = "# package-owned chv-nwd" ] \
    || fail "quick-install fallback overwrote a package-owned vendor unit"
unset CHV_TEST_PACKAGE_OWNED
pass "missing-helper fallbacks keep the non-shadowing layout"

sandbox fallback-unsafe-state
cp "${REPO_ROOT}/scripts/install.sh" "${SB}/install.sh"
cp "${REPO_ROOT}/scripts/quick-install.sh" "${SB}/quick-install.sh"
for installer in install.sh quick-install.sh; do
    (
        # shellcheck source=/dev/null
        . "${SB}/${installer}"
        if CHV_SYSTEMD_STATE_DIR=/ chv_install_units_vendor_fallback \
            "${REPO_ROOT}/packaging/systemd" >"${SB}/${installer}.install.log" 2>&1; then
            exit 1
        fi
        CHV_SYSTEMD_STATE_DIR=/ chv_remove_state_dir_fallback / \
            >"${SB}/${installer}.remove.log" 2>&1
    ) || fail "${installer} fallback accepted an unsafe state directory"
    grep -q "refusing to use unsafe state directory" \
        "${SB}/${installer}.install.log" \
        || fail "${installer} fallback install did not explain its refusal"
    grep -q "refusing to remove unsafe state directory '/'" \
        "${SB}/${installer}.remove.log" \
        || fail "${installer} fallback removal did not explain its refusal"
done
pass "missing-helper fallbacks refuse unsafe state directories"

# ---------------------------------------------------------------------------
# 7. Paths containing spaces work for install, cleanup, and the wrapper.
# ---------------------------------------------------------------------------
sandbox "space dir"
load_lib
chv_install_tarball_units "${REPO_ROOT}/packaging/systemd" "$LIB" \
    || fail "install with spaces in paths failed"
assert_vendor_matches "${REPO_ROOT}/packaging/systemd"
for unit in $UNITS; do
    cp "${REPO_ROOT}/packaging/systemd/${unit}.service" "${CHV_SYSTEMD_ETC_DIR}/${unit}.service"
done
printf '\n# operator override\n' >> "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"
chv_remove_legacy_etc_units >"${SB}/space.log" 2>&1 \
    || fail "cleanup with spaces in paths failed"
for unit in chv-controlplane chv-stord chv-nwd; do
    [ -e "${CHV_SYSTEMD_ETC_DIR}/${unit}.service" ] \
        && fail "space-path cleanup left ${unit}.service"
done
[ -f "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service" ] \
    || fail "space-path cleanup removed a modified unit"
mkdir -p "${SB}/pkg dir"
cp "$LIB" "$WRAPPER" "${SB}/pkg dir/"
CHV_SYSTEMD_ETC_DIR="$CHV_SYSTEMD_ETC_DIR" \
CHV_SYSTEMD_VENDOR_DIR="$CHV_SYSTEMD_VENDOR_DIR" \
CHV_SYSTEMD_STATE_DIR="$CHV_SYSTEMD_STATE_DIR" \
    sh "${SB}/pkg dir/chv-clean-legacy-units.sh" >/dev/null 2>&1 \
    || fail "wrapper with spaces in paths failed"
pass "paths with spaces are handled"

# ---------------------------------------------------------------------------
# 8. daemon-reload helper: called when systemctl exists, propagates failure,
#    and is a no-op on a host without systemctl.
# ---------------------------------------------------------------------------
sandbox reload
load_lib
make_command_stubs
export RELOAD_LOG="${SB}/reload.log"
PATH="${SB}/bin:/usr/bin:/bin" chv_systemd_daemon_reload \
    || fail "daemon-reload helper failed with a healthy systemctl"
grep -qx "systemctl daemon-reload" "$RELOAD_LOG" \
    || fail "daemon-reload helper did not invoke systemctl daemon-reload"
if PATH="${SB}/bin:/usr/bin:/bin" SYSTEMCTL_RC=1 chv_systemd_daemon_reload; then
    fail "daemon-reload helper swallowed a systemctl failure"
fi
mkdir -p "${SB}/empty-path"
if PATH="${SB}/empty-path" chv_systemd_daemon_reload; then
    pass "daemon-reload is a no-op without systemctl"
else
    fail "daemon-reload failed without systemctl"
fi

if [ "$failures" -gt 0 ]; then
    echo "${failures} systemd unit-layout check(s) failed" >&2
    exit 1
fi
echo "systemd unit-layout checks passed"
exit 0
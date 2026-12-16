#!/bin/sh
# systemd-unit-layout.sh — CHV systemd unit layout and legacy-shadow cleanup
# (#1078). POSIX sh; sourced by scripts/install.sh, scripts/quick-install.sh
# and packaging/scripts/postinstall.sh.
#
# Why this exists: install.sh used to copy units into /etc/systemd/system,
# which has higher precedence than the package-owned /usr/lib/systemd/system.
# A tarball-installed host therefore kept the tarball units forever, even
# after a package upgrade replaced the canonical vendor units. The fixed
# layout installs tarball units into the vendor directory too, and removes
# old installer-managed /etc copies only when their bytes exactly match a
# unit CHV is known to have shipped. Operator-modified /etc units are left
# alone (and warned about) because they are local configuration, not stale
# installer output.
#
# The allowlist below is frozen at the #1078 fix. It contains every unit body
# install.sh (the historical root installer and scripts/install.sh, including
# the pre-#334 embedded heredocs) and scripts/quick-install.sh are known to
# have installed into /etc, from packaging/systemd/, docs/examples/systemd/,
# and the root installer's standalone chv-agent.service files. Do not add new
# entries for the fixed layout: it never writes units to /etc.

CHV_SYSTEMD_UNIT_NAMES="chv-controlplane chv-agent chv-stord chv-nwd"

chv_systemd_etc_dir() {
    printf '%s\n' "${CHV_SYSTEMD_ETC_DIR:-/etc/systemd/system}"
}

chv_systemd_vendor_dir() {
    printf '%s\n' "${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
}

chv_systemd_state_dir() {
    printf '%s\n' "${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
}

chv_systemd_log() {
    printf 'chv-systemd-units: %s\n' "$*"
}

chv_systemd_warn() {
    printf 'chv-systemd-units: WARNING: %s\n' "$*" >&2
}

# Return 0 when a package manager owns the path. Used so tarball installs and
# cleanup never remove or overwrite package-managed files.
chv_path_owned_by_package_one() {
    _chv_candidate="$1"
    if command -v dpkg-query >/dev/null 2>&1; then
        if dpkg-query -S "$_chv_candidate" >/dev/null 2>&1; then
            return 0
        fi
    fi
    if command -v rpm >/dev/null 2>&1; then
        if rpm -qf "$_chv_candidate" >/dev/null 2>&1; then
            return 0
        fi
    fi
    return 1
}

chv_path_owned_by_package() {
    _chv_owned_path="$1"
    _chv_owned_alt=""
    _chv_owned_real=""
    chv_path_owned_by_package_one "$_chv_owned_path" && return 0
    # usrmerge: the package DB may record /lib/... while the installer uses
    # /usr/lib/... (or vice versa), even though they are the same file.
    case "$_chv_owned_path" in
        /usr/lib/*)
            _chv_owned_alt="/lib/${_chv_owned_path#/usr/lib/}" ;;
        /lib/*)
            _chv_owned_alt="/usr/lib/${_chv_owned_path#/lib/}" ;;
        /usr/lib64/*)
            _chv_owned_alt="/lib64/${_chv_owned_path#/usr/lib64/}" ;;
        /lib64/*)
            _chv_owned_alt="/usr/lib64/${_chv_owned_path#/lib64/}" ;;
    esac
    if [ -n "$_chv_owned_alt" ]; then
        chv_path_owned_by_package_one "$_chv_owned_alt" && return 0
    fi
    # Custom vendor dirs (tests, /opt layouts) may themselves be symlinks.
    if command -v readlink >/dev/null 2>&1; then
        _chv_owned_real="$(readlink -f "$_chv_owned_path" 2>/dev/null || true)"
        if [ -n "$_chv_owned_real" ] && [ "$_chv_owned_real" != "$_chv_owned_path" ]; then
            chv_path_owned_by_package_one "$_chv_owned_real" && return 0
        fi
    fi
    return 1
}

chv_legacy_unit_allowlist() {
    cat <<'CHV_LEGACY_UNIT_ALLOWLIST'
03fe7cb3cfd39590bd1d0269595dee3f94fcc8aa109d761403ee93178d7c68cf  chv-agent.service
1c9cdbd82f3f3ec7dff9f309ff7280689502981bec1ad753ae710a5d57e035e2  chv-agent.service
2d12c81d37f518a145fae21a05bda4b99f66244b6a4acad50e517d4ae445fd78  chv-agent.service
380dde81e4d1888fe628d8d7675854e26dbbaaeec2ec654bd32db5514402197b  chv-agent.service
3854c99badb90bf1f64e6fc9a88a14edfe932f031bb3b222930fb1353fa0c62c  chv-agent.service
3d8c974d5af49e018bb408cb438a688bb98f228e4dabb8f7816f90cbd96f0b0a  chv-agent.service
4341afb9135d862238055315f3c3924e392881ab0f8d9b0b5b8ff43838798ccb  chv-agent.service
46fc984f1acfb67fac34e5acd87cfc35409f42fed337c4371c6e097b54e35a52  chv-agent.service
4b0a98d86a4bc8847dcbba0a00d422196cab56e5d7c46829c44fa6d0b8e7dddb  chv-agent.service
5e547ee230adb81fe1610b47e85f96f909d00765acb3deacbf787d24cf56c503  chv-agent.service
648a20f2dfc247ad33c46b9ec6dbf97a821d0dac1b1eeae9754ebf09a0609afe  chv-agent.service
67746dc635eace418a951bfb693a0d30f88553f523f91d740eeb39269e597600  chv-agent.service
6d9a681972d4f9e677a288a706e9a246ec5a53c0c07c5aae4f65b1508920976a  chv-agent.service
740478fae8aa4c488598a217fd39eaf500a2a8984bafd7c4f34968254f6df787  chv-agent.service
7ef117c1e7a3e8799769690accbed84b23cff933731289915f30462c72255212  chv-agent.service
7f6484ac895fd74f81b2a8ef0434aa02e0d211b4583b49e2f55fb83ed270ac41  chv-agent.service
8128752d86f1c0bc579a87edba556ea5650993a50654019791a4ead0ce06141d  chv-agent.service
84d5e2acdaa19c2971bb3a209f89ee876576a9ce0ba3565ed6460d8195a2d80e  chv-agent.service
85d92cb83faf0becdd17c255e9da1b3382281428b8df171852377f31860954f7  chv-agent.service
8c97a377d96de629f7597bf4411abbd9733f81c60d629e4a59bbe7a5732b00e3  chv-agent.service
957f7e85a07d7c718a11714a78a4b88703df2c25771c196c22d7479ed0d15ce4  chv-agent.service
971bb9d230246ce2790a476e3f8be51981f64349b76fcf5b27e33f6509bc19dc  chv-agent.service
a3142060c365401fa1fd8fa71f58b235d55d3b15926a73f5ff2d17e71334e6bc  chv-agent.service
a3934a7c857a54f6d34da1fa14c504349747e1830d489bf1720a0bd236b8292e  chv-agent.service
b337c2bde9474cbd84312c349f6fa0802df098bbeaa296c40e1dec97b6afdc01  chv-agent.service
bcd7a4fa25ebb1ed83d6638f61dafca07820b20d4a8bc50605b4971882c33521  chv-agent.service
ceb8444c7c45911dbf1e2a664cfe8b9d16b0b29d6b3af0b5837fc58dcc44ac6d  chv-agent.service
dc5de5bd2e0f45d2e2978a57a6b82d0e5101ea28b07148ba3ee09825a1c8eb6f  chv-agent.service
dc7a1962870abcad4c73a6becebb5f2a482ea5b92e55b1f3e6905fe17b642722  chv-agent.service
e4c344d747aaca0992d8f7c7ecebe50e4a9e51b20e284d2db112859cf05e2fdc  chv-agent.service
f0e366e24616b53e06df8080c5f60e8ee763d300bf552184d64c301637d59ba4  chv-agent.service
fcfda07d782bc102e4f3cb7f60fd70409206f7ea3b0c2767c870adef2cd09e3a  chv-agent.service
056e8092092960b2d5ec244f628a20cefb3574ad4e22a1afff9cccc8ea9cf0a6  chv-controlplane.service
0f1c0a2abee2f10410eb91f72f2e8523374c2d01352bbafe34f5f004cbd97f1e  chv-controlplane.service
13aed9b1b8f2c31dce93d59e4d404272b12e668aef85ae88a1890a85ec307345  chv-controlplane.service
25b3bd0f4d9f3c2c0c3fdf4d2bae2b4d1bc441d550d1f56dc4240b6e37a30a16  chv-controlplane.service
346000f9a8fc1d39a6e90c210acfefe057382a2ae294ba8e54b0b0cecc653734  chv-controlplane.service
3cf375df84a15c65f8d708e1af3b02ce653d2caf957ec03f651bc6bf923852e2  chv-controlplane.service
43b0afd92b92990d295ecb11de5e1e6013788a15bf49ac564ff341726970e774  chv-controlplane.service
4ac10d8de9c807f63b2315b8868ffaae86de2f6abf66a4b705b713431b10eb23  chv-controlplane.service
4e7bf58faa67305f48912e2506c9dcdefc0d04daec075ff017d070f7c3bc383f  chv-controlplane.service
55194c63ea054e5db76b221e285ac52fde9b9c5883a739be3fad759ae70ecc19  chv-controlplane.service
73649fa008abe150b359e6b55cac98e35ed9b6a3a91ee55ec5756ca2f3469bc7  chv-controlplane.service
e55bdc032ee270fd707f77664d9f96552bb56b0b0ec5a6b8ed9c70ab7f173597  chv-controlplane.service
e7e5137acacd3d2f54dd7fb8b82fcf0dd1a47b6091a2f14b25e5079c1cae4e17  chv-controlplane.service
f1251b5f1753b3cf1a1cdc4bef4cb6f17a455ba049ca3ae2e6a093505d2dc328  chv-controlplane.service
f4f1d1e5baa6b2d815c1d79cdd97c5254e89b737d9e79435e2d8b666ea64bb44  chv-controlplane.service
459dbd75fa98b4a7d3814f7c5acdce4f029949a6a7232684af03be1d6ecf08df  chv-nwd.service
4c657720031854655ee8752856c0a2b1f4c80776a2f9e9f2706695288771eaf9  chv-nwd.service
598bb11e9c38f39a13526d5ed309be5bebec7966972bf6df04f459f2e1f483f6  chv-nwd.service
5e74bbeecd507b51262a86ecf24dad856f257274851d164a2071c4a5333fdc46  chv-nwd.service
6c738f484044349fab903726d80b1f6a3df8cfc35f30d93ea00de39f84482a3d  chv-nwd.service
73808e020a89eaf8cb7e9923d4948ad0f0cdc0f99073d6d1ec6d1c54cf110732  chv-nwd.service
73fdffc50640f656cb20af5f5b9f1de1395fbf24230244705c7f0bba75d81560  chv-nwd.service
78f7114879c3b32444ae78b848afae593dcf16f95675e6f24255115ca8124ce6  chv-nwd.service
881313c495b0f4cc81f685d2795a3594984396e3490fb2480a36106e9aba6fcd  chv-nwd.service
983a5d8e02cd85d0c432a7da9d33c1e6c442dda03b6436ef52371582a60fcbf7  chv-nwd.service
9851e23ef01cd0a4a7571a2a99a48c2321bd8b5ec4e307b7989afa1aa49f5f9d  chv-nwd.service
a8ca5dd061e832f100626ede9a309059a964875ddd8dbb8e8fbdac15772c3c17  chv-nwd.service
f784067feb7c4840497a4cdc676d4355bd4b7afe315df46854b7d1edc8a359e9  chv-nwd.service
0233ff8a93aeb04776fd441d949d7221eee95b2cc9d5b0e85456c1cce77597b5  chv-stord.service
03c6009cba8e9efbf3f08128b01cb42cc811d255fd81dca2a367ebf1c5f2fdf8  chv-stord.service
2a747f44875d0b8c035982525c1cb1d248a9fec9e3f6d8c617c762b4f520bb2a  chv-stord.service
44f6d9ec3842459e9a60be268800db52bf238d1366cd521ba3a1df1f887f2ce0  chv-stord.service
591a11f962faf87777d87189c03e4c5e29020441e0495f326393ab9b349ac7a9  chv-stord.service
601fefca3945fdd6a4e46d9e03837c1c54e7c1f30b9d64a0cab1e712a58b5c43  chv-stord.service
631d52fcac26323391b0e6c207b30de9e67db4be545d0f87c71a9e178ab5f284  chv-stord.service
6c312b4affb7c6a09bbf24c5384c1f73421bbda25a127125b6989844f60c1eda  chv-stord.service
a253e29fb29be6f763fa4f592aebfbeebb06051c5ec7aa72dcb8f321342b2631  chv-stord.service
f9dc60599d507ddd930e1ca4ecebdfdb6aead342850ae1b074abb57e4a461491  chv-stord.service
CHV_LEGACY_UNIT_ALLOWLIST
}

# chv_legacy_allowlist_has UNIT_BASENAME SHA256
chv_legacy_allowlist_has() {
    _chv_allow_unit="$1"
    _chv_allow_hash="$2"
    chv_legacy_unit_allowlist | awk -v want_hash="$_chv_allow_hash" -v want_unit="$_chv_allow_unit" '
        $1 == want_hash && $2 == want_unit { found = 1; exit }
        END { exit(found ? 0 : 1) }
    '
}

# Remove stale installer-managed /etc unit copies. Only exact byte matches of
# the frozen allowlist are removed; modified files, symlinks and package-owned
# paths are preserved. Sets CHV_LEGACY_UNITS_REMOVED=1 when it removed a file
# so callers can decide whether a daemon-reload is needed.
chv_remove_legacy_etc_units() {
    _chv_etc="$(chv_systemd_etc_dir)"
    # Consumed by the installer/wrapper after this function returns.
    # shellcheck disable=SC2034
    CHV_LEGACY_UNITS_REMOVED=0
    if ! command -v sha256sum >/dev/null 2>&1; then
        chv_systemd_warn "sha256sum is unavailable; leaving ${_chv_etc}/chv-*.service untouched"
        return 0
    fi
    for _chv_unit in $CHV_SYSTEMD_UNIT_NAMES; do
        _chv_path="${_chv_etc}/${_chv_unit}.service"
        if [ ! -e "$_chv_path" ] && [ ! -L "$_chv_path" ]; then
            continue
        fi
        if [ -L "$_chv_path" ]; then
            chv_systemd_warn "${_chv_path} is a symlink; leaving the local unit in place"
            continue
        fi
        if [ ! -f "$_chv_path" ]; then
            continue
        fi
        if chv_path_owned_by_package "$_chv_path"; then
            chv_systemd_warn "${_chv_path} is package-owned; leaving it in place"
            continue
        fi
        _chv_hash="$(sha256sum "$_chv_path" 2>/dev/null | awk '{print $1}')" || _chv_hash=""
        if [ -z "$_chv_hash" ]; then
            chv_systemd_warn "could not hash ${_chv_path}; leaving it in place"
            continue
        fi
        if chv_legacy_allowlist_has "${_chv_unit}.service" "$_chv_hash"; then
            if rm -f "$_chv_path"; then
                chv_systemd_log "removed stale installer-managed ${_chv_path}"
                # shellcheck disable=SC2034
                CHV_LEGACY_UNITS_REMOVED=1
            else
                chv_systemd_warn "could not remove ${_chv_path}"
            fi
        else
            chv_systemd_warn "${_chv_path} differs from every CHV-shipped unit; preserving the local unit (it overrides the packaged unit)"
        fi
    done
    return 0
}

# Install the tarball's canonical units into the vendor directory (the same
# place the packages use, so a later package install replaces them) and keep
# a tarball-owned copy in the state directory so package removal can restore
# a standalone tarball install.
chv_install_tarball_units() {
    _chv_src="${1:?unit source directory required}"
    # Optional: the helper file itself. Staging it beside the saved units
    # lets quick-install --uninstall (and later installer runs) reuse the
    # exact allowlist even when no release tree is at hand.
    _chv_helper_src="${2:-}"
    _chv_vendor="$(chv_systemd_vendor_dir)"
    _chv_state="$(chv_systemd_state_dir)"
    case "$_chv_state" in
        ""|/)
            chv_systemd_warn "refusing to use unsafe state directory '${_chv_state}'"
            return 1
            ;;
    esac
    for _chv_unit in $CHV_SYSTEMD_UNIT_NAMES; do
        if [ ! -f "${_chv_src}/${_chv_unit}.service" ]; then
            chv_systemd_warn "canonical unit missing: ${_chv_src}/${_chv_unit}.service"
            return 1
        fi
    done
    if ! mkdir -p "$_chv_vendor" "$_chv_state"; then
        chv_systemd_warn "could not create ${_chv_vendor} and ${_chv_state}"
        return 1
    fi
    for _chv_unit in $CHV_SYSTEMD_UNIT_NAMES; do
        if ! install -m 0644 "${_chv_src}/${_chv_unit}.service" "${_chv_state}/${_chv_unit}.service"; then
            chv_systemd_warn "could not stage ${_chv_state}/${_chv_unit}.service"
            return 1
        fi
        _chv_vendor_path="${_chv_vendor}/${_chv_unit}.service"
        # A package manager may own the vendor path (package -> tarball
        # direction). Never overwrite or follow a symlink there; the package
        # is authoritative until it is removed, and postremove restores the
        # staged tarball copy afterwards.
        if [ -L "$_chv_vendor_path" ]; then
            chv_systemd_warn "${_chv_vendor_path} is a symlink; leaving it in place"
            continue
        fi
        if [ -e "$_chv_vendor_path" ] && chv_path_owned_by_package "$_chv_vendor_path"; then
            chv_systemd_log "leaving package-owned ${_chv_vendor_path} in place"
            continue
        fi
        if ! install -m 0644 "${_chv_src}/${_chv_unit}.service" "$_chv_vendor_path"; then
            chv_systemd_warn "could not install ${_chv_vendor_path}"
            return 1
        fi
    done
    if [ -n "$_chv_helper_src" ] && [ -f "$_chv_helper_src" ]; then
        if ! install -m 0644 "$_chv_helper_src" "${_chv_state}/systemd-unit-layout.sh"; then
            chv_systemd_warn "could not stage ${_chv_state}/systemd-unit-layout.sh"
            return 1
        fi
    fi
    return 0
}

# Restore tarball units after the packages that replaced them are removed.
# Only fills an absent vendor path; an existing file (another package or an
# administrator's copy) is never overwritten.
chv_restore_tarball_units() {
    _chv_vendor="$(chv_systemd_vendor_dir)"
    _chv_state="$(chv_systemd_state_dir)"
    # Consumed by callers (postremove/installers) after this function returns.
    # shellcheck disable=SC2034
    CHV_TARBALL_UNITS_RESTORED=0
    case "$_chv_state" in
        ""|/)
            chv_systemd_warn "refusing to use unsafe state directory '${_chv_state}'"
            return 0
            ;;
    esac
    [ -d "$_chv_state" ] || return 0
    for _chv_unit in $CHV_SYSTEMD_UNIT_NAMES; do
        _chv_saved="${_chv_state}/${_chv_unit}.service"
        _chv_path="${_chv_vendor}/${_chv_unit}.service"
        [ -f "$_chv_saved" ] || continue
        if [ -e "$_chv_path" ] || [ -L "$_chv_path" ]; then
            continue
        fi
        if ! mkdir -p "$_chv_vendor"; then
            chv_systemd_warn "could not create ${_chv_vendor} to restore tarball units"
            return 0
        fi
        if install -m 0644 "$_chv_saved" "$_chv_path"; then
            chv_systemd_log "restored tarball unit ${_chv_path}"
            # shellcheck disable=SC2034
            CHV_TARBALL_UNITS_RESTORED=1
        else
            chv_systemd_warn "could not restore ${_chv_path}"
        fi
    done
    return 0
}

# Remove tarball-owned units and the staged copies. Vendor units are removed
# only when no package owns them (a package install may have replaced the
# tarball copy); the state directory is always tarball-owned.
chv_remove_tarball_units() {
    _chv_vendor="$(chv_systemd_vendor_dir)"
    _chv_state="$(chv_systemd_state_dir)"
    for _chv_unit in $CHV_SYSTEMD_UNIT_NAMES; do
        _chv_path="${_chv_vendor}/${_chv_unit}.service"
        if [ -L "$_chv_path" ]; then
            chv_systemd_warn "${_chv_path} is a symlink; leaving it in place"
            continue
        fi
        [ -f "$_chv_path" ] || continue
        if chv_path_owned_by_package "$_chv_path"; then
            continue
        fi
        rm -f "$_chv_path" || chv_systemd_warn "could not remove ${_chv_path}"
    done
    case "$_chv_state" in
        ""|/) chv_systemd_warn "refusing to remove unsafe state directory '${_chv_state}'" ;;
        *) rm -rf -- "$_chv_state" 2>/dev/null || chv_systemd_warn "could not remove ${_chv_state}" ;;
    esac
    return 0
}

chv_systemd_daemon_reload() {
    # Callers that must tolerate a non-systemd host/chroot append `|| true`.
    # When systemctl exists, its failure is returned so installers keep their
    # historical fail-closed behavior.
    if command -v systemctl >/dev/null 2>&1; then
        systemctl daemon-reload
        return $?
    fi
    return 0
}

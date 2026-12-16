#!/bin/sh
set -e

# CHV Generic Postremove
# Runs after package removal. Safe operations only.
#
# This script intentionally does NOT remove:
#   - /var/lib/chv/   (persistent state: databases, caches, VM data)
#   - /etc/chv/       (operator configuration)
#   - /var/log/chv/   (log history)
#
# Destructive cleanup requires explicit operator action.

# #1078: a tarball install may have staged its units under
# /usr/local/share/chv/systemd before a package replaced the vendor copies.
# Package removal deletes the vendor files it owns, so restore any missing
# tarball-owned unit from that staging directory. Existing files (another
# package's unit or an administrator's copy) are never overwritten.
CHV_SYSTEMD_VENDOR_DIR="${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
CHV_SYSTEMD_STATE_DIR="${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
if [ -d "$CHV_SYSTEMD_STATE_DIR" ]; then
    for _chv_unit in chv-controlplane chv-agent chv-stord chv-nwd; do
        _chv_saved="${CHV_SYSTEMD_STATE_DIR}/${_chv_unit}.service"
        _chv_path="${CHV_SYSTEMD_VENDOR_DIR}/${_chv_unit}.service"
        [ -f "$_chv_saved" ] || continue
        if [ -e "$_chv_path" ] || [ -L "$_chv_path" ]; then
            continue
        fi
        if mkdir -p "$CHV_SYSTEMD_VENDOR_DIR" 2>/dev/null \
            && cp -a "$_chv_saved" "$_chv_path" 2>/dev/null; then
            echo "chv-systemd-units: restored tarball unit ${_chv_path}"
        else
            echo "chv-systemd-units: WARNING: could not restore ${_chv_path}" >&2
        fi
    done
fi

if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload 2>/dev/null || true
fi

exit 0

#!/bin/sh
# chv-clean-legacy-units.sh — remove pristine pre-#1078 /etc unit copies.
# POSIX sh. Shipped beside systemd-unit-layout.sh in each CHV package and
# invoked by postinstall.sh; safe to run repeatedly.
set -eu

SCRIPT_DIR=$(
    CDPATH=
    export CDPATH
    cd -- "$(dirname -- "$0")" && pwd
)
# shellcheck source-path=SCRIPTDIR
# shellcheck source=systemd-unit-layout.sh
. "${SCRIPT_DIR}/systemd-unit-layout.sh"

chv_remove_legacy_etc_units
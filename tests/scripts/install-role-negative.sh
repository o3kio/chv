#!/bin/bash
# cluster-1.0 E00: scripts/install.sh role selection.
#
# A node-only host can now be installed without a control plane (ADR-029 P2.1),
# but a node without the authenticated transport has nothing to enroll with,
# and a control plane without node listeners can manage no node. Both roles
# therefore fail closed with exit 2 until E01 (mTLS transport) and E02 (enroll +
# role-aware install) land. Refusing is deliberate: silently installing the
# all-in-one shape under a different name is the bug this flag prevents.
#
# Every case below exits during argument parsing, before any host mutation, so
# this test is safe to run unprivileged.
#
# Usage: ./tests/scripts/install-role-negative.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
INSTALL="${REPO_ROOT}/scripts/install.sh"

failures=0
FAIL() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

expect_refusal() {
    local needle="$1"
    shift
    local out status
    set +e
    out="$(bash "${INSTALL}" "$@" 2>&1)"
    status=$?
    set -e
    if [ "${status}" -ne 2 ]; then
        FAIL "'install.sh $*' exited ${status}, expected 2; output: ${out}"
        return
    fi
    case "${out}" in
        *"${needle}"*) ;;
        *) FAIL "'install.sh $*' did not mention '${needle}'; output: ${out}" ;;
    esac
}

# Roles that need the transport + enrollment land fail closed.
expect_refusal "not available yet" --role=node
expect_refusal "not available yet" --role=control-plane
expect_refusal "not available yet" --role=controlplane
expect_refusal "not available yet" --role control-plane

# Bad input is a usage error, not a silent fallback to all-in-one.
expect_refusal "requires a value" --role
expect_refusal "invalid --role value" --role=galaxy
expect_refusal "unknown argument" --bogus

# The default (no arguments) stays all-in-one. Source the installer without
# running main; scripts/install.sh only parses arguments at source time.
default_role="$(
    set --
    # shellcheck source=/dev/null
    source "${INSTALL}" >/dev/null 2>&1
    printf '%s' "${INSTALL_CHV_ROLE}"
)"
case "${default_role}" in
    all-in-one) ;;
    *) FAIL "default role was '${default_role}', expected 'all-in-one'" ;;
esac

if [ "${failures}" -ne 0 ]; then
    echo "install role negative test FAILED (${failures} failure(s))." >&2
    exit 1
fi
echo "install role negative test passed."

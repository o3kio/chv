#!/usr/bin/env bash
# Offline contract test for scripts/release/verify-latest-channel.sh and its
# release.yml wiring.
#
# A PATH stub for curl replays canned GitHub API responses, so the real retry
# and channel logic runs without network access. The token is set to a known
# sentinel and must never appear in the script's output.
#
# Usage: ./tests/scripts/release-latest-channel.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
VERIFY="${REPO_ROOT}/scripts/release/verify-latest-channel.sh"
RELEASE_YML="${REPO_ROOT}/.github/workflows/release.yml"
CI_YML="${REPO_ROOT}/.github/workflows/ci.yml"

WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT
mkdir -p "${WORK}/bin"

cat > "${WORK}/bin/curl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
out=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        -o) out="$2"; shift 2 ;;
        -w) shift 2 ;;
        -H) printf 'header: %s\n' "$2" >> "${FAKE_CURL_LOG}"; shift 2 ;;
        --connect-timeout|--max-time|--proto) shift 2 ;;
        --) shift; break ;;
        -*) shift ;;
        *) break ;;
    esac
done
printf 'url: %s\n' "${1:-}" >> "${FAKE_CURL_LOG}"

count=0
if [[ -f "${FAKE_CURL_COUNT}" ]]; then count="$(cat "${FAKE_CURL_COUNT}")"; fi
count=$((count + 1))
printf '%s' "${count}" > "${FAKE_CURL_COUNT}"

line="$(sed -n "${count}p" "${FAKE_CURL_SCENARIO}")"
if [[ -z "${line}" ]]; then line="$(tail -n 1 "${FAKE_CURL_SCENARIO}")"; fi
code="${line%%|*}"
tag="${line#*|}"

if [[ "${code}" == "000" ]]; then
    echo "simulated curl failure" >&2
    exit 7
fi
if [[ -n "${out}" ]]; then
    if [[ "${code}" == "200" ]]; then
        printf '{"tag_name":"%s"}\n' "${tag}" > "${out}"
    else
        printf '{"message":"stub response"}\n' > "${out}"
    fi
fi
printf '%s' "${code}"
STUB
chmod +x "${WORK}/bin/curl"

export PATH="${WORK}/bin:${PATH}"
export GITHUB_TOKEN="latest-channel-test-token-sentinel"
export FAKE_CURL_LOG="${WORK}/curl.log"
export FAKE_CURL_COUNT="${WORK}/curl.count"
export FAKE_CURL_SCENARIO="${WORK}/scenario"

failures=0
FAIL() { echo "FAIL: $*" >&2; failures=$((failures + 1)); }
pass() { echo "ok: $*"; }

reset_stub() {
    : > "${FAKE_CURL_LOG}"
    : > "${FAKE_CURL_COUNT}"
    : > "${FAKE_CURL_SCENARIO}"
}
scenario() { printf '%s\n' "$@" > "${FAKE_CURL_SCENARIO}"; }

run_verify() {
    local expected="$1"
    shift
    set +e
    OUTPUT="$("${VERIFY}" --repo o3kio/chv --api-url http://127.0.0.1:19999 --delay 0 "$@" 2>&1)"
    STATUS=$?
    set -e
    if [[ "${STATUS}" -ne "${expected}" ]]; then
        FAIL "expected exit ${expected}, got ${STATUS}; args: $*; output: ${OUTPUT}"
        return 1
    fi
    return 0
}

assert_count() {
    local expected="$1" actual
    actual="$(cat "${FAKE_CURL_COUNT}")"
    if [[ "${actual}" != "${expected}" ]]; then
        FAIL "expected ${expected} API attempt(s), got ${actual}"
    fi
}

# --- stable -------------------------------------------------------------
reset_stub; scenario '200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 3; then
    assert_count 1
    case "${OUTPUT}" in
        *"OK: stable v0.4.0 is served"*) pass "stable is latest" ;;
        *) FAIL "stable success message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '200|v0.3.0' '404|' '200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 5; then
    assert_count 3
    case "${OUTPUT}" in
        *"retrying"*) pass "stable retries through eventual consistency" ;;
        *) FAIL "stable retry message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '200|v0.3.0'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 3; then
    assert_count 3
    case "${OUTPUT}" in
        *"stable v0.4.0 must be served"*) pass "stable fails when not latest after bounded retries" ;;
        *) FAIL "stable failure message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '404|'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2; then
    assert_count 2
    pass "stable fails when releases/latest is absent"
fi

reset_stub; scenario '500|'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2; then
    assert_count 2
    case "${OUTPUT}" in
        *"HTTP 500"*) pass "stable fails on an unverifiable API response" ;;
        *) FAIL "stable HTTP error not reported: ${OUTPUT}" ;;
    esac
fi

# --- RC -----------------------------------------------------------------
reset_stub; scenario '200|v0.3.0'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 3; then
    assert_count 1
    case "${OUTPUT}" in
        *"RC v0.4.0-rc.16 is not latest"*) pass "RC is not latest" ;;
        *) FAIL "RC success message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '404|'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 3; then
    assert_count 1
    pass "RC passes when no latest release exists"
fi

reset_stub; scenario '200|v0.4.0-rc.16' '200|v0.3.0'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 3; then
    assert_count 2
    case "${OUTPUT}" in
        *"retrying"*) pass "RC retries while it is still latest" ;;
        *) FAIL "RC retry message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '200|v0.4.0-rc.16'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2; then
    assert_count 2
    case "${OUTPUT}" in
        *"RC v0.4.0-rc.16 is served as latest"*) pass "RC fails while it remains latest" ;;
        *) FAIL "RC latest failure message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '200|v0.4.0-rc.15'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2; then
    assert_count 2
    case "${OUTPUT}" in
        *"RC v0.4.0-rc.15 is served as latest"*) pass "a different RC on the latest channel also fails" ;;
        *) FAIL "other-RC latest failure message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '403|'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2; then
    assert_count 2
    case "${OUTPUT}" in
        *"cannot prove no RC is latest"*) pass "RC fails closed on an unverifiable API response" ;;
        *) FAIL "RC unverifiable failure message missing: ${OUTPUT}" ;;
    esac
fi

reset_stub; scenario '000|'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2; then
    assert_count 2
    case "${OUTPUT}" in
        *"curl exit 7"*) pass "network failures are retried then fatal" ;;
        *) FAIL "curl failure not reported: ${OUTPUT}" ;;
    esac
fi

# --- token handling -----------------------------------------------------
if grep -q "Authorization: Bearer ${GITHUB_TOKEN}" "${FAKE_CURL_LOG}"; then
    pass "the API token is sent as a bearer header"
else
    FAIL "bearer token header was not passed to curl"
fi
if printf '%s' "${OUTPUT}" | grep -q "${GITHUB_TOKEN}"; then
    FAIL "the API token leaked into script output"
else
    pass "the API token is not printed"
fi

# --- usage errors -------------------------------------------------------
run_verify 2 --tag v0.4.0 --channel beta --attempts 1 || true
run_verify 2 --tag v0.4.0-rc.1 --channel stable --attempts 1 || true
run_verify 2 --tag v0.4.0 --channel rc --attempts 1 || true
run_verify 2 --repo invalid --tag v0.4.0 --channel stable --attempts 1 || true

# --- workflow wiring ----------------------------------------------------
if grep -q 'make_latest: ${{ needs.build.outputs.make_latest }}' "${RELEASE_YML}"; then
    pass "release.yml passes make_latest to action-gh-release"
else
    FAIL "release.yml does not pass make_latest to action-gh-release"
fi
parse_step="$(sed -n '/- name: Parse version/,/- name: Checkout matches release tag/p' "${RELEASE_YML}")"
if grep -q 'echo "make_latest=${MAKE_LATEST}" >> "$GITHUB_OUTPUT"' <<< "${parse_step}" \
    && grep -q 'MAKE_LATEST="false"' <<< "${parse_step}" \
    && grep -q 'MAKE_LATEST="true"' <<< "${parse_step}"; then
    pass "build computes make_latest from the channel"
else
    FAIL "build does not compute make_latest"
fi
if grep -q 'verify-latest-channel.sh' "${RELEASE_YML}"; then
    pass "release.yml runs the post-publication latest-channel assertion"
else
    FAIL "release.yml does not run verify-latest-channel.sh"
fi
if grep -q 'tests/scripts/release-latest-channel.sh' "${CI_YML}"; then
    pass "CI runs this test"
else
    FAIL "CI does not run this test"
fi
# The post-publication step must not interpolate expressions into its shell.
verify_step="$(sed -n '/^      - name: Verify latest release channel$/,/^$/p' "${RELEASE_YML}")"
if printf '%s' "${verify_step}" | sed -n '/run: |/,$p' | grep -q '\${{'; then
    FAIL "post-publication step interpolates an expression into its shell"
else
    pass "post-publication step passes expressions through env"
fi

if [[ "${failures}" -ne 0 ]]; then
    echo "release latest-channel contract test FAILED (${failures} failure(s))." >&2
    exit 1
fi
echo "release latest-channel contract test passed."
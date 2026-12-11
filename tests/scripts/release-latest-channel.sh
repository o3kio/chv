#!/usr/bin/env bash
# shellcheck disable=SC2016
# Offline contract test for scripts/release/verify-latest-channel.sh and its
# release.yml wiring.
#
# A PATH stub for curl replays canned GitHub API responses per endpoint
# (`releases/tags/{tag}` and `releases/latest`), so the real retry, settle,
# prerelease, and channel logic runs without network access. The token is set
# to a known sentinel and must never appear in the script's output in any
# success, retry, or failure scenario.
#
# Usage: ./tests/scripts/release-latest-channel.sh

set -euo pipefail

# GitHub expression text in this test is matched literally, not expanded.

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
url="${1:-}"
printf 'url: %s\n' "${url}" >> "${FAKE_CURL_LOG}"

endpoint="other"
case "${url}" in
    */releases/latest) endpoint="latest" ;;
    */releases/tags/*) endpoint="tag" ;;
esac

# Count calls per endpoint so a tag call and a latest call in the same script
# attempt consume independent scenario lines.
count_file="${FAKE_CURL_COUNT}.${endpoint}"
count=0
if [[ -f "${count_file}" ]]; then count="$(cat "${count_file}")"; fi
count=$((count + 1))
printf '%s' "${count}" > "${count_file}"

matches=()
while IFS= read -r line; do
    [[ -z "${line}" ]] && continue
    line_endpoint="${line%%|*}"
    if [[ "${line_endpoint}" == "${endpoint}" || "${line_endpoint}" == "*" ]]; then
        matches+=("${line}")
    fi
done < "${FAKE_CURL_SCENARIO}"

if [[ ${#matches[@]} -eq 0 ]]; then
    echo "stub: no scenario line for endpoint ${endpoint} (${url})" >&2
    exit 99
fi

index=$((count - 1))
if (( index >= ${#matches[@]} )); then
    index=$((${#matches[@]} - 1))
fi
line="${matches[$index]}"
IFS='|' read -r _ code tag prerelease <<< "${line}"

if [[ "${code}" == "000" ]]; then
    echo "simulated curl failure" >&2
    exit 7
fi
if [[ -n "${out}" ]]; then
    if [[ "${code}" == "200" ]]; then
        case "${endpoint}" in
            tag) printf '{"tag_name":"%s","prerelease":%s}\n' "${tag}" "${prerelease:-false}" > "${out}" ;;
            *) printf '{"tag_name":"%s"}\n' "${tag}" > "${out}" ;;
        esac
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
    : > "${FAKE_CURL_SCENARIO}"
    rm -f "${FAKE_CURL_COUNT}".*
}
scenario() { printf '%s\n' "$@" > "${FAKE_CURL_SCENARIO}"; }

run_verify_mode() {
    local test_opt_in="$1" expected="$2"
    shift 2
    set +e
    if [[ "${test_opt_in}" == "1" ]]; then
        OUTPUT="$(env "CHV_VERIFY_LATEST_TEST_ALLOW_ZERO_DELAY=1" \
            "${VERIFY}" --repo o3kio/chv --api-url http://127.0.0.1:19999 --delay 0 "$@" 2>&1)"
    else
        OUTPUT="$(env -u CHV_VERIFY_LATEST_TEST_ALLOW_ZERO_DELAY \
            "${VERIFY}" --repo o3kio/chv --api-url http://127.0.0.1:19999 --delay 0 "$@" 2>&1)"
    fi
    STATUS=$?
    set -e
    if [[ "${STATUS}" -ne "${expected}" ]]; then
        FAIL "expected exit ${expected}, got ${STATUS}; args: $*; output: ${OUTPUT}"
        return 1
    fi
    if [[ "${OUTPUT}" == *"${GITHUB_TOKEN}"* ]]; then
        FAIL "the API token leaked into output; args: $*; output: ${OUTPUT}"
        return 1
    fi
    return 0
}

# All fast retry/settle tests opt in explicitly; production-shaped invocations
# use run_verify_no_test_optin below.
run_verify() { run_verify_mode 1 "$@"; }
run_verify_no_test_optin() { run_verify_mode 0 "$@"; }

assert_count() {
    local endpoint="$1" expected="$2" actual=0
    if [[ -f "${FAKE_CURL_COUNT}.${endpoint}" ]]; then
        actual="$(cat "${FAKE_CURL_COUNT}.${endpoint}")"
    fi
    if [[ "${actual}" != "${expected}" ]]; then
        FAIL "expected ${expected} ${endpoint} API attempt(s), got ${actual}"
    fi
}

expect_output() {
    local needle="$1" label="$2"
    case "${OUTPUT}" in
        *"${needle}"*) pass "${label}" ;;
        *) FAIL "${label}: missing '${needle}' in output: ${OUTPUT}" ;;
    esac
}

reject_output() {
    local needle="$1" label="$2"
    case "${OUTPUT}" in
        *"${needle}"*) FAIL "${label}: unexpectedly found '${needle}' in output: ${OUTPUT}" ;;
        *) pass "${label}" ;;
    esac
}

# Extract the whole step, not just up to the first blank line. Comments and
# blank lines inside the step must not hide the `run:` block from the guard.
extract_verify_step() {
    local file="$1"
    awk '
        /^      - name: Verify latest release channel$/ { inside = 1; print; next }
        inside && /^      - name: / { exit }
        inside {
            if ($0 ~ /^[[:space:]]*$/ || $0 ~ /^[[:space:]]*#/) { print; next }
            if ($0 !~ /^      /) { exit }
            print
        }
    ' "${file}"
}

# --- stable -------------------------------------------------------------
reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 3; then
    assert_count tag 1
    assert_count latest 1
    expect_output "OK: stable v0.4.0 is served" "stable is latest and not a prerelease"
fi

reset_stub; scenario 'tag|404||' 'tag|200|v0.4.0|false' 'latest|200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 5; then
    assert_count tag 2
    assert_count latest 1
    expect_output "retrying" "stable retries until the tag and latest metadata converge"
fi

reset_stub; scenario 'tag|200|v0.4.0|true' 'latest|200|v0.4.0'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 0
    expect_output "stable release v0.4.0 is marked prerelease" "stable rejects prerelease=true"
fi

reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|200|v0.3.0'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 3; then
    assert_count tag 3
    assert_count latest 3
    expect_output "stable v0.4.0 must be served" "stable fails when not latest after bounded retries"
fi

reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|404|'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 2
    expect_output "releases/latest returned HTTP 404" "stable fails when releases/latest is absent"
fi

reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|500|'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 2
    expect_output "HTTP 500" "stable fails on an unverifiable latest response"
fi

reset_stub; scenario 'tag|401|' 'latest|200|v0.4.0'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 0
    expect_output "release v0.4.0 returned HTTP 401" "stable fails when the release endpoint is unauthorized"
fi

# --- RC -----------------------------------------------------------------
reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|200|v0.3.0'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 6 --settle 3; then
    assert_count tag 3
    assert_count latest 3
    expect_output "OK: RC v0.4.0-rc.16 is not latest after 3 consecutive polls" "RC passes only after the settle window"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|404|'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 6 --settle 3; then
    assert_count tag 3
    assert_count latest 3
    expect_output "releases/latest returned HTTP 404" "RC accepts latest 404 only after the tag endpoint is verified"
fi

reset_stub; scenario 'tag|404||' 'latest|404|'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 3 --settle 2; then
    assert_count tag 3
    assert_count latest 0
    expect_output "must be readable from releases/tags" "RC does not fail-open on latest 404 when the release is missing"
fi

reset_stub; scenario 'tag|403|' 'latest|404|'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 0
    expect_output "release v0.4.0-rc.16 returned HTTP 403" "RC fails closed when the release endpoint is unauthorized"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|false' 'latest|200|v0.3.0'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 0
    expect_output "release v0.4.0-rc.16 is not marked prerelease" "RC rejects prerelease=false (rc.16 incident)"
fi

# Regression: the first RC latest polls look good, then the RC is promoted.
# A single stale-good response must not pass.
reset_stub; scenario \
    'tag|200|v0.4.0-rc.16|true' \
    'latest|200|v0.3.0' \
    'latest|200|v0.3.0' \
    'latest|200|v0.4.0-rc.16'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 6 --settle 3; then
    assert_count tag 6
    assert_count latest 6
    expect_output "non-latest state seen 2/3 times" "RC does not exit on the first stale-good latest response"
    expect_output "RC v0.4.0-rc.16 is served as latest" "RC fails after becoming latest inside the settle window"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' \
    'latest|200|v0.4.0-rc.16' \
    'latest|200|v0.4.0-rc.16' \
    'latest|200|v0.3.0'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 6 --settle 3; then
    assert_count tag 5
    assert_count latest 5
    expect_output "OK: RC v0.4.0-rc.16 is not latest after 3 consecutive polls" "RC retries while latest is stale and then settles"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|200|v0.4.0-rc.15'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 2
    expect_output "RC v0.4.0-rc.15 is served as latest" "a different RC on the latest channel also fails"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|500|'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 2
    expect_output "cannot prove no RC is latest" "RC fails closed on an unverifiable latest response"
fi

reset_stub; scenario 'tag|000||' 'latest|200|v0.3.0'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 0
    expect_output "curl exit 7" "network failures on the release endpoint are retried then fatal"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|000|'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 2
    expect_output "cannot prove no RC is latest" "network failures on latest are retried then fatal"
fi

# --- configuration bounds -----------------------------------------------
reset_stub
if run_verify 2 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 3; then
    if [[ -s "${FAKE_CURL_LOG}" ]]; then
        FAIL "settle > attempts still invoked the API"
    else
        pass "settle > attempts is rejected before any request"
    fi
    expect_output "must be <= --attempts" "settle > attempts is a usage error"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --attempts 2 --settle 3; then
    expect_output "must be <= --attempts" "settle > attempts is rejected on stable too"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --attempts 1001; then
    expect_output "between 1 and 1000" "attempts above the cap are rejected"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --attempts 999999999999999999999; then
    expect_output "between 1 and 1000" "oversized attempts cannot overflow arithmetic"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --delay 3601; then
    expect_output "between 0 and 3600" "delay above the cap is rejected"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --delay 999999999999999999999; then
    expect_output "between 0 and 3600" "oversized delay cannot overflow arithmetic"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --delay 08; then
    if [[ -s "${FAKE_CURL_LOG}" ]]; then
        FAIL "leading-zero delay still invoked the API"
    else
        pass "leading-zero delay is rejected before any request"
    fi
    expect_output "between 0 and 3600" "leading-zero delay is a usage error"
    reject_output "value too great for base" "leading-zero delay is rejected before arithmetic"
fi

reset_stub
if run_verify 2 --tag v0.4.0-rc.16 --channel rc --attempts 1000 --settle 1001; then
    expect_output "between 1 and 1000" "settle above the cap is rejected"
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --attempts 1000 --settle 999999999999999999999; then
    expect_output "between 1 and 1000" "oversized settle cannot overflow arithmetic"
fi

# --- settle delay policy ------------------------------------------------
reset_stub
if run_verify_no_test_optin 2 --tag v0.4.0-rc.16 --channel rc --attempts 3 --settle 3; then
    if [[ -s "${FAKE_CURL_LOG}" ]]; then
        FAIL "zero-delay settle polling invoked the API before rejection"
    else
        pass "production rejects zero-delay settle polling before any request"
    fi
    expect_output "requires --delay >= 2" "production zero-delay settle rejection names the minimum"
    expect_output "test-only" "production rejection identifies the test-only opt-in"
fi

reset_stub
if run_verify_no_test_optin 2 --tag v0.4.0-rc.16 --channel rc --attempts 3 --settle 3 --delay 1; then
    expect_output "requires --delay >= 2" "production rejects sub-minimum settle delays"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|200|v0.3.0'
if run_verify 0 --tag v0.4.0-rc.16 --channel rc --attempts 3 --settle 3; then
    assert_count latest 3
    expect_output "OK: RC v0.4.0-rc.16 is not latest after 3 consecutive polls" "test-only zero-delay opt-in allows fast settle polling"
fi

reset_stub; scenario 'tag|200|v0.4.0-rc.16|true' 'latest|200|v0.3.0'
if run_verify_no_test_optin 0 --tag v0.4.0-rc.16 --channel rc --attempts 1 --settle 1; then
    assert_count latest 1
    expect_output "OK: RC v0.4.0-rc.16 is not latest after 1 consecutive polls" "single-poll RC verification does not require a settle delay"
fi

# --- failure classification ---------------------------------------------
reset_stub; scenario \
    'tag|200|v0.4.0-rc.16|true' \
    'latest|200|v0.3.0' \
    'latest|500|' \
    'latest|200|v0.3.0'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 3 --settle 3; then
    assert_count tag 3
    assert_count latest 3
    expect_output "settle window not reached" "partial settle window is reported distinctly"
    reject_output "violation was observed" "partial settle window is not misreported as a violation"
fi

reset_stub; scenario \
    'tag|200|v0.4.0-rc.16|true' \
    'latest|200|v0.4.0-rc.16' \
    'latest|200|v0.3.0' \
    'latest|200|v0.3.0'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 3 --settle 3; then
    assert_count tag 3
    assert_count latest 3
    expect_output "latest-channel violation was observed" "an earlier latest-channel violation is reported"
    expect_output "RC v0.4.0-rc.16 is served as latest" "violation detail is preserved"
    reject_output "settle window not reached" "a violation is not misreported as an incomplete settle window"
fi

reset_stub; scenario \
    'tag|200|v0.4.0-rc.16|true' \
    'tag|500|' \
    'latest|200|v0.4.0-rc.16'
if run_verify 1 --tag v0.4.0-rc.16 --channel rc --attempts 2 --settle 2; then
    assert_count tag 2
    assert_count latest 1
    expect_output "latest-channel violation was observed" "violation takes precedence over a later tag poll failure"
    expect_output "no release candidate may be served by releases/latest" "violation failure uses the channel expectation"
    reject_output "must be readable from releases/tags" "stale tag expectation is not mixed into the violation message"
fi

# --- token handling -----------------------------------------------------
reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    if [[ "${OUTPUT}" == *"${GITHUB_TOKEN}"* ]]; then
        FAIL "the API token leaked into success output"
    else
        pass "token hygiene holds on the success path"
    fi
fi

reset_stub; scenario 'tag|404||' 'tag|200|v0.4.0|false' 'latest|200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 4; then
    if [[ "${OUTPUT}" == *"${GITHUB_TOKEN}"* ]]; then
        FAIL "the API token leaked into retry output"
    else
        pass "token hygiene holds on the retry path"
    fi
fi

reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|200|v0.3.0'
if run_verify 1 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    if [[ "${OUTPUT}" == *"${GITHUB_TOKEN}"* ]]; then
        FAIL "the API token leaked into failure output"
    else
        pass "token hygiene holds on the failure path"
    fi
fi

reset_stub; scenario 'tag|200|v0.4.0|false' 'latest|200|v0.4.0'
if run_verify 0 --tag v0.4.0 --channel stable --attempts 2 --settle 2; then
    auth_headers="$(grep -c '^header: Authorization: Bearer '"${GITHUB_TOKEN}"'$' "${FAKE_CURL_LOG}" || true)"
    requests="$(grep -c '^url: ' "${FAKE_CURL_LOG}" || true)"
    if [[ "${requests}" -gt 0 && "${auth_headers}" -eq "${requests}" ]]; then
        pass "every API request carries the bearer header"
    else
        FAIL "expected a bearer header on every request; ${auth_headers}/${requests} requests had one"
    fi
    if grep "${GITHUB_TOKEN}" "${FAKE_CURL_LOG}" | grep -qv '^header: Authorization: Bearer '; then
        FAIL "the API token appeared outside the authorization header"
    else
        pass "the token is only present in the authorization header"
    fi
fi

# --- plaintext non-loopback rejection -----------------------------------
reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --api-url http://192.0.2.10:8080 --attempts 1 --settle 1; then
    if [[ -s "${FAKE_CURL_LOG}" ]]; then
        FAIL "plaintext non-loopback api-url still invoked curl (token may have leaked)"
    else
        pass "plaintext non-loopback api-url is rejected before any request"
    fi
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --api-url http://example.com --attempts 1 --settle 1; then
    if [[ -s "${FAKE_CURL_LOG}" ]]; then
        FAIL "plaintext non-loopback hostname api-url still invoked curl"
    else
        pass "plaintext non-loopback hostname api-url is rejected before any request"
    fi
fi

reset_stub
if run_verify 2 --tag v0.4.0 --channel stable --api-url ftp://example.com --attempts 1 --settle 1; then
    if [[ -s "${FAKE_CURL_LOG}" ]]; then
        FAIL "non-https api-url still invoked curl"
    else
        pass "non-https api-url is rejected before any request"
    fi
fi

# --- usage errors -------------------------------------------------------
run_verify 2 --tag v0.4.0 --channel beta --attempts 1 || true
run_verify 2 --tag v0.4.0-rc.1 --channel stable --attempts 1 || true
run_verify 2 --tag v0.4.0 --channel rc --attempts 1 || true
run_verify 2 --repo invalid --tag v0.4.0 --channel stable --attempts 1 || true
run_verify 2 --tag v0.4.0 --channel stable --attempts 0 || true
run_verify 2 --tag v0.4.0 --channel stable --settle 0 || true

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

# Extract the whole step, not just up to the first blank line. Comments and
# blank lines inside the step must not hide the `run:` block from the guard.
verify_step="$(extract_verify_step "${RELEASE_YML}")"
if [[ -z "${verify_step}" ]]; then
    FAIL "could not extract the post-publication verify step from release.yml"
else
    run_block="$(printf '%s\n' "${verify_step}" | sed -n '/run: |/,$p')"
    if [[ -z "${run_block}" ]]; then
        FAIL "post-publication verify step has no run block"
    elif printf '%s' "${run_block}" | grep -q '\${{'; then
        FAIL "post-publication step interpolates an expression into its shell"
    else
        pass "post-publication step passes expressions through env"
    fi
    if grep -q 'RELEASE_TAG' <<< "${verify_step}" && grep -q 'RELEASE_CHANNEL' <<< "${verify_step}"; then
        pass "post-publication step passes tag and channel through env"
    else
        FAIL "post-publication step is missing tag/channel env wiring"
    fi
    if grep -q 'publish-repo' <<< "${verify_step}"; then
        FAIL "verify-step extraction leaked into the next job"
    else
        pass "verify-step extraction stops at the step boundary"
    fi
fi

# A blank line before `run:` must not truncate the extracted step (the old
# sed-to-first-blank approach would then miss the shell body entirely).
awk '
    /^      - name: Verify latest release channel$/ { in_step = 1 }
    in_step && /^        run: \|/ && !inserted { print ""; inserted = 1 }
    { print }
' "${RELEASE_YML}" > "${WORK}/release-blank-line.yml"
blank_step="$(extract_verify_step "${WORK}/release-blank-line.yml")"
if printf '%s\n' "${blank_step}" | grep -q 'run: |' \
    && printf '%s\n' "${blank_step}" | grep -q 'RELEASE_TAG'; then
    pass "verify-step extraction tolerates blank lines inside the step"
else
    FAIL "verify-step extraction truncated at a blank line before run:"
fi

if [[ "${failures}" -ne 0 ]]; then
    echo "release latest-channel contract test FAILED (${failures} failure(s))." >&2
    exit 1
fi
echo "release latest-channel contract test passed."

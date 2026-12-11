#!/usr/bin/env bash
# Verify the GitHub "latest release" channel after publication.
#
# release.yml sets make_latest explicitly when it creates the release, but
# release metadata can still be wrong: v0.4.0-rc.16 was published with
# prerelease=false and became the release served by releases/latest. This
# script is the post-publication backstop.
#
# It verifies the just-published release itself first:
#
#   repos/{owner}/{repo}/releases/tags/{tag} must return HTTP 200 for the tag
#   being verified, so a 404 from releases/latest cannot hide a missing,
#   renamed, unauthorized, or not-yet-visible repository/release. The
#   `prerelease` flag must be true for an RC and false for stable.
#
# Only after the release is proven to exist does it check the channel:
#
#   stable: repos/{owner}/{repo}/releases/latest must serve the expected tag.
#   rc:     releases/latest must NOT serve the RC tag, and no other RC may be
#           served either. A 404 (no latest release at all) is acceptable
#           only because the release endpoint returned 200 in the same poll.
#
# GitHub release metadata is eventually consistent. Both channels retry a
# bounded number of times. The RC "not latest" result must also persist for a
# settle window (consecutive non-latest polls) so a single stale-good response
# cannot pass before the RC is promoted to latest. Settle polls require a real
# delay (--delay >= 2) so they cannot read the same stale replica back-to-back;
# --settle must fit inside --attempts, and all three knobs are capped.
#
# Usage:
#   verify-latest-channel.sh --repo OWNER/REPO --tag TAG --channel stable|rc \
#       [--api-url URL] [--attempts N] [--delay SECONDS] [--settle N]
#
# Environment:
#   GITHUB_TOKEN    Optional bearer token. Sent to the API when set and never
#                   printed. release.yml passes secrets.GITHUB_TOKEN here.
#   GITHUB_API_URL  Default API base when --api-url is omitted.
#   CHV_VERIFY_LATEST_TEST_ALLOW_ZERO_DELAY
#                   Test-only escape hatch. Set to 1 to allow an RC settle
#                   window (--settle > 1) with --delay below the production
#                   minimum, including 0. Offline tests use it to avoid
#                   sleeping; release.yml must never set it.
#
# Exit codes: 0 = verified, 1 = violation or the channel could not be verified
#             after the bounded retries, 2 = usage error.

set -euo pipefail

MAX_ATTEMPTS=1000
MAX_DELAY=3600
MAX_SETTLE=1000
MIN_SETTLE_DELAY=2
TEST_ALLOW_ZERO_DELAY_ENV="CHV_VERIFY_LATEST_TEST_ALLOW_ZERO_DELAY"

API_URL="${GITHUB_API_URL:-https://api.github.com}"
REPO=""
TAG=""
CHANNEL=""
ATTEMPTS=12
DELAY=5
SETTLE=3

usage() {
    cat >&2 <<EOF
Usage: $0 --repo OWNER/REPO --tag TAG --channel stable|rc [--api-url URL] [--attempts N] [--delay SECONDS] [--settle N]
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --repo)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            REPO="$2"
            shift 2
            ;;
        --tag)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            TAG="$2"
            shift 2
            ;;
        --channel)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            CHANNEL="$2"
            shift 2
            ;;
        --api-url)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            API_URL="$2"
            shift 2
            ;;
        --attempts)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            ATTEMPTS="$2"
            shift 2
            ;;
        --delay)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            DELAY="$2"
            shift 2
            ;;
        --settle)
            [[ $# -ge 2 ]] || { usage; exit 2; }
            SETTLE="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Error: unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
done

if [[ -z "$REPO" || -z "$TAG" || -z "$CHANNEL" ]]; then
    usage
    exit 2
fi
case "$CHANNEL" in
    stable|rc) ;;
    *)
        echo "Error: --channel must be 'stable' or 'rc', got '${CHANNEL}'" >&2
        exit 2
        ;;
esac
if ! [[ "$REPO" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
    echo "Error: --repo must be OWNER/REPO, got '${REPO}'" >&2
    exit 2
fi
if ! [[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$ ]]; then
    echo "Error: --tag must be vX.Y.Z or vX.Y.Z-rc.N, got '${TAG}'" >&2
    exit 2
fi
if [[ "$CHANNEL" == "stable" && "$TAG" == *-rc.* ]]; then
    echo "Error: stable channel cannot verify RC tag '${TAG}'" >&2
    exit 2
fi
if [[ "$CHANNEL" == "rc" && "$TAG" != *-rc.* ]]; then
    echo "Error: rc channel requires an RC tag, got '${TAG}'" >&2
    exit 2
fi
if ! [[ "$ATTEMPTS" =~ ^[1-9][0-9]*$ ]] \
    || (( ${#ATTEMPTS} > 4 )) \
    || (( ATTEMPTS > MAX_ATTEMPTS )); then
    echo "Error: --attempts must be an integer between 1 and ${MAX_ATTEMPTS}, got '${ATTEMPTS}'" >&2
    exit 2
fi
if ! [[ "$DELAY" =~ ^(0|[1-9][0-9]*)$ ]] \
    || (( ${#DELAY} > 4 )) \
    || (( DELAY > MAX_DELAY )); then
    echo "Error: --delay must be an integer between 0 and ${MAX_DELAY}, got '${DELAY}'" >&2
    exit 2
fi
if ! [[ "$SETTLE" =~ ^[1-9][0-9]*$ ]] \
    || (( ${#SETTLE} > 4 )) \
    || (( SETTLE > MAX_SETTLE )); then
    echo "Error: --settle must be an integer between 1 and ${MAX_SETTLE}, got '${SETTLE}'" >&2
    exit 2
fi
# Validate the settle window against the attempt budget so a correct channel
# cannot be failed by an unreachable window. This also rejects an explicitly
# inconsistent config on stable, where --settle is otherwise unused.
if (( SETTLE > ATTEMPTS )); then
    echo "Error: --settle (${SETTLE}) must be <= --attempts (${ATTEMPTS})" >&2
    exit 2
fi
# Back-to-back polls can hit the same stale replica. Require a real gap
# between settle polls outside the offline tests, which opt in explicitly.
TEST_ALLOW_ZERO_DELAY=0
if [[ "${CHV_VERIFY_LATEST_TEST_ALLOW_ZERO_DELAY:-}" == "1" ]]; then
    TEST_ALLOW_ZERO_DELAY=1
fi
if [[ "$CHANNEL" == "rc" ]] && (( SETTLE > 1 )) \
    && (( DELAY < MIN_SETTLE_DELAY )) \
    && (( TEST_ALLOW_ZERO_DELAY == 0 )); then
    echo "Error: --settle > 1 requires --delay >= ${MIN_SETTLE_DELAY} so settle polls are not back-to-back; got --delay ${DELAY}. ${TEST_ALLOW_ZERO_DELAY_ENV}=1 is test-only." >&2
    exit 2
fi
# Do not send the bearer token over plaintext to a non-loopback host.
if [[ "$API_URL" != https://* ]] \
    && ! [[ "$API_URL" =~ ^http://(127\.0\.0\.1|localhost)(:[0-9]+)?(/.*)?$ ]]; then
    echo "Error: --api-url must use https (http is allowed only for loopback tests), got '${API_URL}'" >&2
    exit 2
fi

AUTH_HEADERS=()
if [[ -n "${GITHUB_TOKEN:-}" ]]; then
    # Never echo this array or enable xtrace: it contains the bearer token.
    AUTH_HEADERS=(-H "Authorization: Bearer ${GITHUB_TOKEN}")
fi

WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT
RELEASE_BODY="${WORKDIR}/release.json"
LATEST_BODY="${WORKDIR}/latest.json"
RELEASE_ERR="${WORKDIR}/release.curl.err"
LATEST_ERR="${WORKDIR}/latest.curl.err"
RELEASE_URL="${API_URL%/}/repos/${REPO}/releases/tags/${TAG}"
LATEST_URL="${API_URL%/}/repos/${REPO}/releases/latest"
LAST_ERR_FILE=""

http_get() {
    local url="$1" body="$2" err="$3"
    local status=0
    : > "$err"
    HTTP_CODE="$(curl -sS -o "$body" -w '%{http_code}' \
        --connect-timeout 10 --max-time 30 \
        "${AUTH_HEADERS[@]}" \
        -H "Accept: application/vnd.github+json" \
        -H "X-GitHub-Api-Version: 2022-11-28" \
        "$url" 2>"$err")" || status=$?
    CURL_STATUS=$status
    LAST_ERR_FILE="$err"
    if [[ $CURL_STATUS -ne 0 ]]; then
        HTTP_CODE="000"
    fi
}

parse_tag_name() {
    local body="$1"
    if command -v jq >/dev/null 2>&1; then
        jq -er '.tag_name | select(type == "string")' "$body" 2>/dev/null || true
    else
        # Minimal fallback for hosts without jq; GitHub's JSON has one
        # top-level tag_name string.
        sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$body" | head -n 1
    fi
}

parse_prerelease() {
    local body="$1"
    if command -v jq >/dev/null 2>&1; then
        jq -er '.prerelease | if type == "boolean" then tostring else empty end' "$body" 2>/dev/null || true
    else
        sed -n 's/.*"prerelease"[[:space:]]*:[[:space:]]*\(true\|false\).*/\1/p' "$body" | head -n 1
    fi
}

fetch_release() {
    http_get "$RELEASE_URL" "$RELEASE_BODY" "$RELEASE_ERR"
    RELEASE_TAG_OBSERVED=""
    RELEASE_PRERELEASE=""
    if [[ "$HTTP_CODE" == "200" ]]; then
        RELEASE_TAG_OBSERVED="$(parse_tag_name "$RELEASE_BODY")"
        RELEASE_PRERELEASE="$(parse_prerelease "$RELEASE_BODY")"
    fi
}

fetch_latest() {
    http_get "$LATEST_URL" "$LATEST_BODY" "$LATEST_ERR"
    LATEST_TAG=""
    if [[ "$HTTP_CODE" == "200" ]]; then
        LATEST_TAG="$(parse_tag_name "$LATEST_BODY")"
    fi
}

describe_release_observation() {
    if [[ "$HTTP_CODE" == "000" ]]; then
        printf 'GitHub API request for release %s failed (curl exit %s)' "$TAG" "$CURL_STATUS"
    elif [[ "$HTTP_CODE" == "200" ]]; then
        printf 'release %s returned HTTP 200 without a usable tag_name' "$TAG"
    else
        printf 'release %s returned HTTP %s' "$TAG" "$HTTP_CODE"
    fi
}

describe_latest_observation() {
    if [[ "$HTTP_CODE" == "000" ]]; then
        printf 'GitHub API request for releases/latest failed (curl exit %s)' "$CURL_STATUS"
    elif [[ "$HTTP_CODE" == "200" ]]; then
        if [[ -n "$LATEST_TAG" ]]; then
            printf 'releases/latest serves %s' "$LATEST_TAG"
        else
            printf 'releases/latest returned HTTP 200 without a tag_name'
        fi
    else
        printf 'releases/latest returned HTTP %s' "$HTTP_CODE"
    fi
}

GOOD_STREAK=0
RC_VIOLATION=0
VIOLATION_REASON=""
REASON=""
EXPECTATION="the latest-release channel could not be verified"

for ((attempt = 1; attempt <= ATTEMPTS; attempt++)); do
    fetch_release

    if [[ "$HTTP_CODE" != "200" ]]; then
        GOOD_STREAK=0
        REASON="$(describe_release_observation)"
        EXPECTATION="release ${TAG} must be readable from releases/tags/${TAG} before the latest channel can be trusted"
    elif [[ "$RELEASE_TAG_OBSERVED" != "$TAG" ]]; then
        GOOD_STREAK=0
        REASON="release endpoint for ${TAG} returned tag_name '${RELEASE_TAG_OBSERVED}'"
        EXPECTATION="release ${TAG} must be readable from releases/tags/${TAG} before the latest channel can be trusted"
    elif [[ "$CHANNEL" == "rc" && "$RELEASE_PRERELEASE" != "true" ]]; then
        GOOD_STREAK=0
        REASON="release ${TAG} is not marked prerelease (prerelease=${RELEASE_PRERELEASE:-unknown})"
        EXPECTATION="RC ${TAG} must have prerelease=true"
    elif [[ "$CHANNEL" == "stable" && "$RELEASE_PRERELEASE" != "false" ]]; then
        GOOD_STREAK=0
        REASON="stable release ${TAG} is marked prerelease (prerelease=${RELEASE_PRERELEASE:-unknown})"
        EXPECTATION="stable ${TAG} must have prerelease=false"
    else
        fetch_latest

        if [[ "$CHANNEL" == "stable" ]]; then
            if [[ "$HTTP_CODE" == "200" && "$LATEST_TAG" == "$TAG" ]]; then
                echo "OK: stable ${TAG} is served by ${LATEST_URL} and is marked prerelease=false."
                exit 0
            fi
            GOOD_STREAK=0
            REASON="$(describe_latest_observation)"
            EXPECTATION="stable ${TAG} must be served by releases/latest and marked prerelease=false"
        else
            if [[ "$HTTP_CODE" == "404" ]]; then
                # The release endpoint returned 200 above, so this 404 really
                # means "no latest release", not a missing/unauthorized repo.
                GOOD_STREAK=$((GOOD_STREAK + 1))
                REASON="releases/latest returned HTTP 404 (no latest release)"
            elif [[ "$HTTP_CODE" == "200" && -n "$LATEST_TAG" ]]; then
                if [[ "$LATEST_TAG" == "$TAG" ]]; then
                    GOOD_STREAK=0
                    REASON="RC ${TAG} is served as latest"
                    RC_VIOLATION=1
                    VIOLATION_REASON="$REASON"
                elif [[ "$LATEST_TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+-rc\.[0-9]+$ ]]; then
                    # Another RC on the latest channel is the same incident
                    # class, even when it is not the tag being published.
                    GOOD_STREAK=0
                    REASON="RC ${LATEST_TAG} is served as latest (while verifying ${TAG})"
                    RC_VIOLATION=1
                    VIOLATION_REASON="$REASON"
                else
                    GOOD_STREAK=$((GOOD_STREAK + 1))
                    REASON="releases/latest serves ${LATEST_TAG}"
                fi
            else
                GOOD_STREAK=0
                REASON="$(describe_latest_observation); cannot prove no RC is latest"
            fi
            EXPECTATION="no release candidate may be served by releases/latest (verifying ${TAG}, which must have prerelease=true)"

            if (( GOOD_STREAK >= SETTLE )); then
                echo "OK: RC ${TAG} is not latest after ${GOOD_STREAK} consecutive polls (settle window ${SETTLE}) and is marked prerelease=true."
                exit 0
            fi
        fi
    fi

    if (( attempt < ATTEMPTS )); then
        if [[ "$CHANNEL" == "rc" && $GOOD_STREAK -gt 0 ]]; then
            echo "${REASON}; non-latest state seen ${GOOD_STREAK}/${SETTLE} times; retrying in ${DELAY}s (attempt ${attempt}/${ATTEMPTS})."
        else
            echo "${REASON}; retrying in ${DELAY}s (attempt ${attempt}/${ATTEMPTS})."
        fi
        sleep "$DELAY"
    fi
done

if [[ "$CHANNEL" == "rc" && "$RC_VIOLATION" -eq 1 ]]; then
    echo "Error: no release candidate may be served by releases/latest (verifying ${TAG}, which must have prerelease=true). A latest-channel violation was observed: ${VIOLATION_REASON}." >&2
elif [[ "$CHANNEL" == "rc" && "$GOOD_STREAK" -gt 0 ]]; then
    echo "Error: settle window not reached: observed only ${GOOD_STREAK}/${SETTLE} consecutive non-latest polls within ${ATTEMPTS} attempts; last observation: ${REASON}." >&2
else
    echo "Error: ${EXPECTATION}. Last observation: ${REASON}." >&2
fi
if [[ -n "$LAST_ERR_FILE" && -s "$LAST_ERR_FILE" ]]; then
    # curl does not print request headers here, so the token is not exposed.
    sed 's/^/curl: /' "$LAST_ERR_FILE" >&2
fi
exit 1

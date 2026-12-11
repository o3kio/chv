#!/usr/bin/env bash
# Verify the GitHub "latest release" channel after publication.
#
# release.yml sets make_latest explicitly when it creates the release, but
# release metadata can still be wrong: v0.4.0-rc.16 was published with
# prerelease=false and became the release served by releases/latest. This
# script is the post-publication backstop:
#
#   stable: repos/{owner}/{repo}/releases/latest must serve the expected tag.
#   rc:     releases/latest must NOT serve the RC tag. A 404 (no latest
#           release at all) is acceptable; an RC cannot be latest then.
#
# GitHub release metadata is eventually consistent, so both channels retry a
# bounded number of times before failing.
#
# Usage:
#   verify-latest-channel.sh --repo OWNER/REPO --tag TAG --channel stable|rc \
#       [--api-url URL] [--attempts N] [--delay SECONDS]
#
# Environment:
#   GITHUB_TOKEN    Optional bearer token. Sent to the API when set and never
#                   printed. release.yml passes secrets.GITHUB_TOKEN here.
#   GITHUB_API_URL  Default API base when --api-url is omitted.
#
# Exit codes: 0 = latest-channel contract holds, 1 = violation or the channel
#             could not be verified after the bounded retries, 2 = usage error.

set -euo pipefail

API_URL="${GITHUB_API_URL:-https://api.github.com}"
REPO=""
TAG=""
CHANNEL=""
ATTEMPTS=12
DELAY=5

usage() {
    cat >&2 <<EOF
Usage: $0 --repo OWNER/REPO --tag TAG --channel stable|rc [--api-url URL] [--attempts N] [--delay SECONDS]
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
if ! [[ "$ATTEMPTS" =~ ^[1-9][0-9]*$ ]]; then
    echo "Error: --attempts must be a positive integer, got '${ATTEMPTS}'" >&2
    exit 2
fi
if ! [[ "$DELAY" =~ ^[0-9]+$ ]]; then
    echo "Error: --delay must be a non-negative integer, got '${DELAY}'" >&2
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
BODY="${WORKDIR}/latest.json"
CURL_ERR="${WORKDIR}/curl.err"
URL="${API_URL%/}/repos/${REPO}/releases/latest"

fetch_latest() {
    local status=0
    HTTP_CODE="$(curl -sS -o "$BODY" -w '%{http_code}' \
        --connect-timeout 10 --max-time 30 \
        "${AUTH_HEADERS[@]}" \
        -H "Accept: application/vnd.github+json" \
        -H "X-GitHub-Api-Version: 2022-11-28" \
        "$URL" 2>"$CURL_ERR")" || status=$?
    CURL_STATUS=$status
    if [[ $CURL_STATUS -ne 0 ]]; then
        HTTP_CODE="000"
    fi
    LATEST_TAG=""
    if [[ "$HTTP_CODE" == "200" ]]; then
        if command -v jq >/dev/null 2>&1; then
            LATEST_TAG="$(jq -er '.tag_name | select(type == "string")' "$BODY" 2>/dev/null)" || LATEST_TAG=""
        else
            # Minimal fallback for hosts without jq; GitHub's JSON has one
            # top-level tag_name string.
            LATEST_TAG="$(sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$BODY" | head -n 1)"
        fi
    fi
}

describe_observation() {
    if [[ "$HTTP_CODE" == "000" ]]; then
        printf 'GitHub API request failed (curl exit %s)' "$CURL_STATUS"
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

for ((attempt = 1; attempt <= ATTEMPTS; attempt++)); do
    fetch_latest

    if [[ "$CHANNEL" == "stable" ]]; then
        if [[ "$HTTP_CODE" == "200" && "$LATEST_TAG" == "$TAG" ]]; then
            echo "OK: stable ${TAG} is served by ${URL}."
            exit 0
        fi
        reason="$(describe_observation)"
        expectation="stable ${TAG} must be served by releases/latest"
    else
        if [[ "$HTTP_CODE" == "404" ]]; then
            echo "OK: no release is served by ${URL}; RC ${TAG} is not latest."
            exit 0
        fi
        if [[ "$HTTP_CODE" == "200" && -n "$LATEST_TAG" ]]; then
            if [[ "$LATEST_TAG" == "$TAG" ]]; then
                reason="RC ${TAG} is served as latest"
            elif [[ "$LATEST_TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+-rc\.[0-9]+$ ]]; then
                # Another RC on the latest channel is the same incident class,
                # even when it is not the tag being published.
                reason="RC ${LATEST_TAG} is served as latest (while verifying ${TAG})"
            else
                echo "OK: releases/latest serves ${LATEST_TAG}; RC ${TAG} is not latest."
                exit 0
            fi
        else
            reason="$(describe_observation); cannot prove no RC is latest"
        fi
        expectation="no release candidate may be served by releases/latest (verifying ${TAG})"
    fi

    if (( attempt < ATTEMPTS )); then
        echo "${reason}; retrying in ${DELAY}s (attempt ${attempt}/${ATTEMPTS})."
        sleep "$DELAY"
    fi
done

echo "Error: ${expectation}. Last observation: ${reason}." >&2
if [[ -s "$CURL_ERR" ]]; then
    # curl does not print request headers here, so the token is not exposed.
    sed 's/^/curl: /' "$CURL_ERR" >&2
fi
exit 1
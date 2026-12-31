#!/bin/bash
# Container package-smoke test for the converged WebUI serving shape.
#
# Issue #549 (the #447 tier-label gate): builds the converged container
# image FROM the built .deb packages — the packaged proxy-only nginx
# edge (packaging/nginx/chv-example.conf) in front of chv-controlplane
# with [webui] enabled, serving the packaged UI tree and the same-origin
# BFF /ws/vms/... console bridge (the /ws/ proxy targets the BFF on
# 127.0.0.1:8080, not the agent) — then smoke-tests the single-listener
# shape end to end.
#
# Assertions (all against the edge's TLS default front door on :443; :80 only
# redirects to HTTPS, D7):
#   0. GET http://127.0.0.1:80/   -> 301 Location https://... (redirect only)
#   1. GET /                      -> 200 over HTTPS, HTML shell, no-cache header,
#                                    HSTS header (Strict-Transport-Security),
#                                    CSP authorizing the inline bootstrap hash
#                                    without script-src 'unsafe-inline'
#   1a. Browser (Playwright)      -> GET / through the TLS edge executes the
#                                    SvelteKit inline bootstrap, renders the
#                                    login form, probes a same-origin
#                                    wss://<edge>/ws/vms/.../console request
#                                    (auth/route failure acceptable, CSP
#                                    connect-src block not), and reports no
#                                    CSP violations
#      login via BFF /v1/auth/login -> Secure HttpOnly SameSite session cookie
#   2. GET /_app/immutable/...    -> 200, 1-year immutable cache header
#   3. GET /observability         -> 200, HTML shell (hard-load, the
#                                    #447 review rename)
#   4. GET /v1/<missing>          -> JSON 404 (reserved prefix, never
#                                    the SPA shell)
#   4a. POST /internal/bootstrap-token -> 404 (internal management routes
#                                    are never proxied through the edge)
#   5. GET /metrics               -> 401 unauthenticated (admin-gated
#                                    prometheus route, not shadowed)
# 6. POST /api/v1/auth/login    -> 200 + JWT (login round-trip)
#   6a. POST /v1/auth/change-password -> 200 (the first-login flow: the
#       seeded admin carries must_change_password=1, the deployment
#       contract; the BFF gates every non-auth route behind it)
#   6b. POST /api/v1/auth/login  -> 200 + fresh JWT (re-login after the
#       password change — the old token's claim stays set)
#   6c. GET /api/v1/auth/me      -> 200 + admin identity
#   6d. POST /v1/overview        -> 200 JSON (BFF API through the edge)
#   9. /ws/vms/<node>/<vm>/console
#                                 -> agent-sourced response (4xx or
#                                    101), never an edge 502 — proves
#                                    the /ws/ proxy reaches the agent.
#                                    The console token is offered as a
#                                    Sec-WebSocket-Protocol value; the
#                                    query-string form is ignored.
#
# All curl/API requests run from INSIDE the stack container (engine exec,
# https://127.0.0.1 verified with /etc/chv/certs/ca.crt — never -k):
# host-side port publishing is unreliable on locked-down hosts (rootless
# podman without routed netns access), and the leg's contract is the
# edge's single TLS front door, not the host mapping. The browser login-page
# render (1a) uses Playwright on the host against the published TLS port; it
# requires ui/node_modules/@playwright/test and a Playwright Chromium browser.
# Set WEBUI_SMOKE_SKIP_BROWSER=1 only for an explicit local skip.
#
# Usage: ./scripts/package/smoke-webui.sh [packages_dir]
#   packages_dir defaults to dist/packages (make package-deb output).
#
# Environment:
#   CONTAINER_ENGINE  - docker (default) or podman. The driver is
#                       engine-agnostic; CI uses docker, local
#                       qualification can use podman.
#   CONTAINER_BUILD_NETWORK - passed as --network to the image build
#                       (e.g. "host" on hosts whose container networking
#                       has no outbound DNS; unset = engine default).
#   WEBUI_SMOKE_BASE_IMAGE - base image build-arg override (default
#                       debian:12-slim; e.g. ubuntu:24.04 when the
#                       packages were built on a glibc-newer host — the
#                       release.yml ubuntu-22.04 build pin exists for
#                       exactly this reason).
#   WEBUI_SMOKE_PORT  - host port mapped to the edge's :80 redirect for
#                       manual debugging (default 18080; assertions do not
#                       depend on it).
#   WEBUI_SMOKE_TLS_PORT - host port mapped to the edge's :443 for manual
#                       debugging and the browser smoke (default 18443;
#                       curl assertions run in-container and do not depend
#                       on it).
#   WEBUI_SMOKE_SKIP_BROWSER - set to 1 to skip the host Playwright login-page
#                       render smoke (default 0; CI installs Chromium via
#                       `cd ui && npx playwright install --with-deps chromium`).
#   IMAGE              - image tag (default chv-webui-smoke:<version>).
#   PACKAGE_VERSION    - exact package version to smoke (the CI
#                       convention; default: newest by mtime).
#
# Make: package-smoke-webui. Siblings: smoke-deb.sh / smoke-rpm.sh
# (packaging-contract smokes); this one adds the runtime leg — the
# binary actually starts and serves.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
PKGDIR="${1:-${REPO_ROOT}/dist/packages}"

CONTAINER_ENGINE="${CONTAINER_ENGINE:-docker}"
WEBUI_SMOKE_PORT="${WEBUI_SMOKE_PORT:-18080}"
WEBUI_SMOKE_TLS_PORT="${WEBUI_SMOKE_TLS_PORT:-18443}"

ERRORS=0

info()  { echo "[webui-smoke] $*"; }
pass()  { echo "[webui-smoke] PASS: $*"; }
error() { echo "[webui-smoke] ERROR: $*" >&2; ERRORS=$((ERRORS + 1)); }

# --- preflight -------------------------------------------------------------

if ! command -v "${CONTAINER_ENGINE}" > /dev/null 2>&1; then
    echo "ERROR: container engine '${CONTAINER_ENGINE}' not found" >&2
    exit 1
fi
if ! "${CONTAINER_ENGINE}" info > /dev/null 2>&1; then
    echo "ERROR: container engine '${CONTAINER_ENGINE}' is not running" >&2
    exit 1
fi

# Package selection: exact PACKAGE_VERSION when exported (the CI
# convention) — failing closed on a mismatch rather than silently
# smoking a different build (a dist/packages dir can carry stale
# older-version debs from previous builds). Without PACKAGE_VERSION,
# the newest build by mtime is used.
select_deb() {
    local name="$1"
    if [ -n "${PACKAGE_VERSION:-}" ]; then
        # GitHub (and build-packages.sh) use a filename-safe version:
        # characters outside [A-Za-z0-9._-] are replaced with '.', so the
        # internal 0.4.0~rc.1 package is stored as ..._0.4.0.rc.1_....
        local asset_version exact
        asset_version="$(printf '%s' "${PACKAGE_VERSION}" | tr -c 'A-Za-z0-9._-' '.')"
        exact="$(ls "${PKGDIR}/${name}_${asset_version}"_*.deb 2>/dev/null | head -n1 || true)"
        if [ -z "${exact}" ]; then
            echo "ERROR: PACKAGE_VERSION='${PACKAGE_VERSION}' (asset version '${asset_version}') set but no ${name}_${asset_version}_*.deb under ${PKGDIR}" >&2
            return 1
        fi
        echo "${exact}"
    else
        ls -t "${PKGDIR}"/${name}_*.deb 2>/dev/null | head -n1 || true
    fi
}
CONTROLPLANE_DEB="$(select_deb chv-controlplane)" || exit 1
NODE_DEB="$(select_deb chv-node)" || exit 1
if [ -z "${CONTROLPLANE_DEB}" ] || [ -z "${NODE_DEB}" ]; then
    echo "ERROR: chv-controlplane/chv-node .deb not found under ${PKGDIR}" >&2
    echo "  build them first: make package-deb" >&2
    exit 1
fi

PKG_VERSION="$(basename "${CONTROLPLANE_DEB}" | sed -E 's/^chv-controlplane_(.+)_(amd64|arm64)\.deb$/\1/')"
# Image tags cannot carry '~'; older artifact names used it (0.4.0~rc.2),
# so keep the defensive replacement even though published filenames are
# already sanitized to '.'.
IMAGE="${IMAGE:-chv-webui-smoke:$(echo "${PKG_VERSION}" | tr '~+' '--')}"
CONTAINER="chv-webui-smoke-$$"

# --- build the converged image (minimal context: debs + Dockerfile +
# entrypoint — never the whole repo tree) ------------------------------------

CONTEXT="$(mktemp -d)"
TMP="$(mktemp -d)"
cleanup() {
    "${CONTAINER_ENGINE}" rm -f "${CONTAINER}" > /dev/null 2>&1 || true
    rm -rf "${CONTEXT}" "${TMP:-}"
}
trap cleanup EXIT
chmod 700 "${CONTEXT}" "${TMP}"
cp "${REPO_ROOT}/packaging/container/Dockerfile.webui-smoke" "${CONTEXT}/Dockerfile"
cp "${REPO_ROOT}/packaging/container/webui-smoke-entrypoint.sh" "${CONTEXT}/"
cp "${CONTROLPLANE_DEB}" "${NODE_DEB}" "${CONTEXT}/"

BUILD_ARGS=()
if [ -n "${WEBUI_SMOKE_BASE_IMAGE:-}" ]; then
    BUILD_ARGS=(--build-arg "BASE_IMAGE=${WEBUI_SMOKE_BASE_IMAGE}")
fi
BUILD_NETWORK_ARGS=()
if [ -n "${CONTAINER_BUILD_NETWORK:-}" ]; then
    BUILD_NETWORK_ARGS=(--network "${CONTAINER_BUILD_NETWORK}")
fi

info "building ${IMAGE} from ${PKGDIR} (context: $(du -sh "${CONTEXT}" | cut -f1))"
if ! "${CONTAINER_ENGINE}" build -t "${IMAGE}" "${BUILD_ARGS[@]+"${BUILD_ARGS[@]}"}" "${BUILD_NETWORK_ARGS[@]+"${BUILD_NETWORK_ARGS[@]}"}" "${CONTEXT}" > "${CONTEXT}/build.log" 2>&1; then
    echo "ERROR: image build failed; last 40 lines:" >&2
    tail -n 40 "${CONTEXT}/build.log" >&2
    echo "[webui-smoke] RESULT: FAILED"
    exit 1
fi

# --- run ---------------------------------------------------------------------

ADMIN_PASSWORD="$(openssl rand -base64 18 | tr -d '\n' | tr '+/' '-_')"
ADMIN_ENV="${TMP}/admin.env"
(
    umask 077
    printf 'CHV_SMOKE_ADMIN_PASSWORD=%s\n' "${ADMIN_PASSWORD}" > "${ADMIN_ENV}"
) || { echo "ERROR: failed to stage the smoke admin credential" >&2; exit 1; }
chmod 600 "${ADMIN_ENV}"

# The curl/API assertions run in-container, but the host-side browser
# smoke (1a) needs the published TLS port. On hosts where publishing fails
# (locked-down rootless setups), fall back to running unpublished so the
# in-container assertions still run; the browser step then fails unless
# WEBUI_SMOKE_SKIP_BROWSER=1 is set explicitly. The credential is passed
# with --env-file, never on the engine command line.
info "running ${CONTAINER} (TLS edge on container :443, redirect on :80; host ports ${WEBUI_SMOKE_PORT}/${WEBUI_SMOKE_TLS_PORT})"
PORTS_PUBLISHED=1
if ! "${CONTAINER_ENGINE}" run -d --rm --name "${CONTAINER}" \
    -p "127.0.0.1:${WEBUI_SMOKE_PORT}:80" \
    -p "127.0.0.1:${WEBUI_SMOKE_TLS_PORT}:443" \
    --env-file "${ADMIN_ENV}" \
    "${IMAGE}" > /dev/null; then
    info "port publish unavailable on this host; running without -p (curl assertions are in-container)"
    PORTS_PUBLISHED=0
    "${CONTAINER_ENGINE}" run -d --rm --name "${CONTAINER}" \
        --env-file "${ADMIN_ENV}" \
        "${IMAGE}" > /dev/null
fi
rm -f "${ADMIN_ENV}"

# --- request layer: curl from inside the stack container ---------------------
# One request = one engine exec; headers and body come back on stdout
# between ===HDRS=== / ===BODY=== markers (the container's /tmp holds
# the intermediate files).

EDGE_URL="https://127.0.0.1"

edge_request() {
    "${CONTAINER_ENGINE}" exec "${CONTAINER}" bash -c '
        curl -sS --max-time 10 --cacert /etc/chv/certs/ca.crt -D /tmp/webui-smoke.h -o /tmp/webui-smoke.b "$@" 2>/dev/null || true
        printf "===HDRS===\n"
        cat /tmp/webui-smoke.h 2>/dev/null
        printf "===BODY===\n"
        cat /tmp/webui-smoke.b 2>/dev/null
    ' smoke "$@"
}

split_response() {
    awk '/^===BODY===$/{exit} !/^===HDRS===$/{print}' "${TMP}/resp.raw" > "${TMP}/h"
    awk 'f{print} /^===BODY===$/{f=1}' "${TMP}/resp.raw" > "${TMP}/b"
}

# do_request <url> [curl args...] -> ${TMP}/h (headers), ${TMP}/b (body)
do_request() {
    edge_request "$@" > "${TMP}/resp.raw"
    split_response
}

# Secret-bearing request: the optional Authorization header line and request
# body travel on stdin and become root-only files inside the container, so
# neither the host engine exec argv nor the container curl argv sees them.
# Usage: <header> <body> <url> [nonsecret curl args...]
# shellcheck disable=SC2016 # the single-quoted body runs inside the container
edge_request_secret() {
    local header="$1" body="$2"
    shift 2
    {
        printf '%s\n' "$header"
        printf '%s' "$body"
    } | "${CONTAINER_ENGINE}" exec -i "${CONTAINER}" bash -c '
        umask 077
        auth_header=""
        IFS= read -r auth_header || auth_header=""
        body_file="$(mktemp /tmp/webui-smoke.body.XXXXXX)" || exit 1
        hdr_file=""
        cleanup_secret_files() {
            rm -f "$body_file"
            [ -z "$hdr_file" ] || rm -f "$hdr_file"
        }
        trap cleanup_secret_files EXIT
        cat > "$body_file"
        extra=()
        if [ -n "$auth_header" ]; then
            hdr_file="$(mktemp /tmp/webui-smoke.hdr.XXXXXX)" || exit 1
            printf "%s\n" "$auth_header" > "$hdr_file"
            extra+=(-H "@$hdr_file")
        fi
        if [ -s "$body_file" ]; then
            extra+=(--data-binary "@$body_file")
        fi
        curl -sS --max-time 10 --cacert /etc/chv/certs/ca.crt -D /tmp/webui-smoke.h -o /tmp/webui-smoke.b "${extra[@]}" "$@" 2>/dev/null || true
        printf "===HDRS===\n"
        cat /tmp/webui-smoke.h 2>/dev/null
        printf "===BODY===\n"
        cat /tmp/webui-smoke.b 2>/dev/null
    ' smoke "$@"
}

do_secret_request() {
    edge_request_secret "$@" > "${TMP}/resp.raw"
    split_response
}

container_logs() {
    "${CONTAINER_ENGINE}" logs "${CONTAINER}" 2>&1 | tail -n 40 >&2 || true
}

# --- wait for the stack (CP migrations + admin seed + nginx) -----------------

STACK_UP=0
for _ in $(seq 1 90); do
    if "${CONTAINER_ENGINE}" exec "${CONTAINER}" curl -sf --cacert /etc/chv/certs/ca.crt "https://127.0.0.1/health" > /dev/null 2>&1; then
        STACK_UP=1
        break
    fi
    sleep 1
done
if [ "${STACK_UP}" -ne 1 ]; then
    error "stack did not come up within 90s; container logs follow"
    container_logs
    echo "[webui-smoke] RESULT: FAILED"
    exit 1
fi
pass "stack up: /health reachable through the TLS edge"

# 0. Plaintext :80 only redirects to HTTPS ------------------------------------
do_request "http://127.0.0.1:80/"
grep -qi '^HTTP/.* 301' "${TMP}/h" \
    && pass "GET http://127.0.0.1:80/ -> 301" \
    || error "GET http://127.0.0.1:80/ did not redirect with 301 (got: $(head -n1 "${TMP}/h"))"
grep -qi '^location: https://' "${TMP}/h" \
    && pass ":80 redirect targets https://" \
    || error ":80 redirect is missing an https:// Location header"

# 1. Console shell + no-cache + HSTS -----------------------------------------
do_request "${EDGE_URL}/"
grep -qi '^HTTP/.* 200' "${TMP}/h" \
    && pass "GET / -> 200" \
    || error "GET / did not return 200"
grep -qi '<!doctype html>' "${TMP}/b" \
    && pass "GET / serves the HTML shell" \
    || error "GET / did not serve the HTML shell"
grep -qi '^cache-control: no-cache, no-store, must-revalidate' "${TMP}/h" \
    && pass "GET / index no-cache header" \
    || error "GET / missing no-cache cache-control (got: $(grep -i '^cache-control' "${TMP}/h" || echo none))"
grep -qi '^strict-transport-security:.*max-age=31536000' "${TMP}/h" \
    && pass "HTTPS edge carries HSTS header" \
    || error "HTTPS edge missing Strict-Transport-Security header"
CSP_HEADER="$(sed -n 's/^[Cc]ontent-[Ss]ecurity-[Pp]olicy:[[:space:]]*//p' "${TMP}/h" | tr -d '\r' | head -n1)"
CSP_SCRIPT_SRC="$(printf '%s\n' "${CSP_HEADER}" | tr ';' '\n' | sed -E 's/^[[:space:]]+//' | grep -i '^script-src' | head -n1 || true)"
if printf '%s\n' "${CSP_SCRIPT_SRC}" | grep -Eq "'sha256-[A-Za-z0-9+/]{43}='"; then
    pass "GET / CSP allows the inline bootstrap script by SHA-256 hash"
else
    error "GET / CSP is missing a well-formed inline bootstrap script hash (#1345; script-src: ${CSP_SCRIPT_SRC:-none})"
fi
if printf '%s\n' "${CSP_SCRIPT_SRC}" | grep -qi "'unsafe-inline'"; then
    error "GET / CSP weakens script-src with 'unsafe-inline'"
else
    pass "GET / CSP script-src does not use 'unsafe-inline'"
fi

# 1a. Browser login-page render + console-WSS CSP probe through the TLS edge
# (#1345/#1348) ---------------------------------------------------------------
if [ "${WEBUI_SMOKE_SKIP_BROWSER:-0}" = "1" ]; then
    info "browser login-page smoke skipped (WEBUI_SMOKE_SKIP_BROWSER=1)"
elif [ "${PORTS_PUBLISHED}" -ne 1 ]; then
    error "browser login-page smoke needs the host-published TLS port (WEBUI_SMOKE_TLS_PORT=${WEBUI_SMOKE_TLS_PORT}); set WEBUI_SMOKE_SKIP_BROWSER=1 to skip explicitly"
else
    if WEBUI_SMOKE_URL="https://127.0.0.1:${WEBUI_SMOKE_TLS_PORT}" \
        node "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs" \
            > "${TMP}/browser.log" 2>&1; then
        sed 's/^/[webui-smoke] /' "${TMP}/browser.log"
        pass "browser rendered the login page and probed same-origin console WSS under CSP connect-src with no CSP violations"
    else
        sed 's/^/[webui-smoke] /' "${TMP}/browser.log" >&2 || true
        error "browser smoke failed (#1345/#1348): the SvelteKit inline bootstrap must execute and same-origin console WSS must not be blocked by CSP connect-src"
    fi
fi

# 2. Immutable asset ---------------------------------------------------------
IMMUTABLE="$(sed -n 's/.*\(\/_app\/immutable\/[^"]*\).*/\1/p' "${TMP}/b" | head -n1)"
if [ -n "${IMMUTABLE}" ]; then
    do_request "${EDGE_URL}${IMMUTABLE}"
    grep -qi '^HTTP/.* 200' "${TMP}/h" \
        && pass "immutable asset ${IMMUTABLE} -> 200" \
        || error "immutable asset ${IMMUTABLE} did not return 200"
    grep -qi '^cache-control: public, max-age=31536000, immutable' "${TMP}/h" \
        && pass "immutable asset 1-year immutable header" \
        || error "immutable asset missing immutable cache-control (got: $(grep -i '^cache-control' "${TMP}/h" || echo none))"
else
    error "no /_app/immutable/ reference found in the served index"
fi

# 3. /observability hard-load ------------------------------------------------
do_request "${EDGE_URL}/observability"
grep -qi '^HTTP/.* 200' "${TMP}/h" \
    && pass "GET /observability -> 200" \
    || error "GET /observability did not return 200"
grep -qi '<!doctype html>' "${TMP}/b" \
    && pass "GET /observability serves the shell (hard-load)" \
    || error "GET /observability did not serve the SPA shell"

# 4. Reserved prefix: JSON 404, never the shell -------------------------------
do_request "${EDGE_URL}/v1/definitely-not-a-route"
grep -qi '^HTTP/.* 404' "${TMP}/h" \
    && pass "GET /v1/<missing> -> 404" \
    || error "GET /v1/<missing> did not return 404"
grep -qi 'content-type: application/json' "${TMP}/h" \
    && pass "reserved-prefix miss is JSON" \
    || error "reserved-prefix miss is not JSON (the SPA shell must never shadow API 404s)"

# 4a. Internal management routes are never exposed through the edge ----------
do_secret_request "" '{"token":"edge-must-not-reach-this"}' \
    "${EDGE_URL}/internal/bootstrap-token" \
    -H 'Content-Type: application/json' \
    -X POST
grep -qi '^HTTP/.* 404' "${TMP}/h" \
    && pass "POST /internal/bootstrap-token -> 404 (not proxied)" \
    || error "POST /internal/bootstrap-token was exposed through the edge (got: $(head -n1 "${TMP}/h"))"

# 5. /metrics stays the admin-gated prometheus route --------------------------
do_request "${EDGE_URL}/metrics"
grep -qi '^HTTP/.* 401' "${TMP}/h" \
    && pass "GET /metrics unauthenticated -> 401 (route not shadowed by the UI)" \
    || error "GET /metrics unauthenticated did not return 401 (got: $(head -n1 "${TMP}/h"))"

# 6. Login round-trip ----------------------------------------------------------
do_secret_request "" "$(printf '{"username":"admin","password":"%s"}' "${ADMIN_PASSWORD}")" \
    "${EDGE_URL}/api/v1/auth/login" \
    -H 'Content-Type: application/json' \
    -X POST
grep -qi '^HTTP/.* 200' "${TMP}/h" \
    && pass "POST /api/v1/auth/login -> 200" \
    || error "login did not return 200 (body: $(head -c 200 "${TMP}/b"))"
TOKEN="$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "${TMP}/b" | head -n1)"
if [ -n "${TOKEN}" ]; then
    pass "login returned a JWT"
else
    error "login response did not include a JWT token"
fi

# 7. /api/v1/auth/me (with the bootstrap token) ------------------------------
if [ -n "${TOKEN}" ]; then
    do_secret_request "Authorization: Bearer ${TOKEN}" "" \
        "${EDGE_URL}/api/v1/auth/me"
    grep -qi '^HTTP/.* 200' "${TMP}/h" \
        && pass "GET /api/v1/auth/me -> 200" \
        || error "GET /api/v1/auth/me did not return 200"
    grep -q '"username":"admin"' "${TMP}/b" \
        && pass "auth/me carries the admin identity" \
        || error "auth/me payload missing admin identity"
fi

# 7a. First-login flow: change-password, then re-login -----------------------
# The seeded admin carries must_change_password=1 (the quick-install
# contract); the BFF's role middleware answers 403
# PASSWORD_CHANGE_REQUIRED to everything else until the password is
# changed — the exact first-login UX every fresh deployment walks.
NEW_PASSWORD="webui-smoke-$(openssl rand -hex 8)"
TOKEN2=""
if [ -n "${TOKEN}" ]; then
    do_secret_request "Authorization: Bearer ${TOKEN}" \
        "$(printf '{"current_password":"%s","new_password":"%s"}' "${ADMIN_PASSWORD}" "${NEW_PASSWORD}")" \
        "${EDGE_URL}/v1/auth/change-password" \
        -H 'Content-Type: application/json' \
        -X POST
    grep -qi '^HTTP/.* 200' "${TMP}/h" \
        && pass "POST /v1/auth/change-password -> 200" \
        || error "change-password did not return 200 (body: $(head -c 200 "${TMP}/b"))"

    # The changed token's must_change_password claim is minted at issue
    # time — the flow re-logs-in for a clean one, like the UI does.
    do_secret_request "" "$(printf '{"username":"admin","password":"%s"}' "${NEW_PASSWORD}")" \
        "${EDGE_URL}/api/v1/auth/login" \
        -H 'Content-Type: application/json' \
        -X POST
    grep -qi '^HTTP/.* 200' "${TMP}/h" \
        && pass "re-login with the new password -> 200" \
        || error "re-login did not return 200 (body: $(head -c 200 "${TMP}/b"))"
    TOKEN2="$(sed -n 's/.*"token":"\([^"]*\)".*/\1/p' "${TMP}/b" | head -n1)"
    if [ -n "${TOKEN2}" ]; then
        pass "re-login returned a fresh JWT"
    else
        error "re-login response did not include a JWT token"
    fi
fi

# 7b. BFF login cookie is Secure behind the TLS edge (CHV_COOKIE_SECURE=1)
if [ -n "${NEW_PASSWORD}" ]; then
    do_secret_request "" "$(printf '{"username":"admin","password":"%s"}' "${NEW_PASSWORD}")" \
        "${EDGE_URL}/v1/auth/login" \
        -H 'Content-Type: application/json' \
        -X POST
    grep -qi '^set-cookie:.*chv_session=.*; Secure' "${TMP}/h" \
        && pass "BFF login sets Secure chv_session cookie" \
        || error "BFF login missing Secure chv_session cookie"
    grep -qi '^set-cookie:.*chv_session=.*HttpOnly' "${TMP}/h" \
        && grep -qi '^set-cookie:.*chv_session=.*SameSite=Strict' "${TMP}/h" \
        && pass "BFF session cookie keeps HttpOnly and SameSite=Strict" \
        || error "BFF session cookie lost HttpOnly/SameSite=Strict"
fi

# 8. API through the single listener -------------------------------------------
# The BFF namespace the UI itself drives: JSON-body POSTs at /v1/*
# (bff_router merged bare into the CP listener — ui/src/lib/bff/
# endpoints.ts; the /api/v1/* namespace is the CP's own auth surface,
# exercised by the login assertions above).
if [ -n "${TOKEN2}" ]; then
    do_secret_request "Authorization: Bearer ${TOKEN2}" '{}' \
        "${EDGE_URL}/v1/overview" \
        -H 'Content-Type: application/json' \
        -X POST
    grep -qi '^HTTP/.* 200' "${TMP}/h" \
        && pass "POST /v1/overview -> 200 (BFF API through the edge)" \
        || error "POST /v1/overview did not return 200 (got: $(head -n1 "${TMP}/h"); body: $(head -c 200 "${TMP}/b"))"
    grep -qi 'content-type: application/json' "${TMP}/h" \
        && pass "overview response is JSON" \
        || error "overview response is not JSON"
fi

# 9. /ws/ console proxy reaches the BFF over wss:// (TLS edge) ----------------
# A websocket upgrade attempt with an invalid console token: the BFF must
# answer (401 ticket rejection when the managed gate is configured, 503 typed
# CONSOLE_ROUTE_UNAVAILABLE when hardened ticket signing is not configured in
# this smoke config, or another typed 4xx/101) — an nginx 502/504 would mean
# the edge cannot reach the BFF on 127.0.0.1:8080, which is the failure this
# assertion exists to catch. The token is offered as the
# `Sec-WebSocket-Protocol` value (#660); a query-string token is ignored.
do_request "${EDGE_URL}/ws/vms/smoke-node/smoke-vm/console" \
    -H 'Connection: Upgrade' \
    -H 'Upgrade: websocket' \
    -H 'Sec-WebSocket-Version: 13' \
    -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
    -H 'Sec-WebSocket-Protocol: invalid.smoke.token'
WS_STATUS="$(head -n1 "${TMP}/h" | tr -d '\r' | awk '{print $2}')"
case "${WS_STATUS}" in
    101|400|401|403|404|503)
        pass "/ws/ upgrade reached the BFF (status ${WS_STATUS})"
        # A BFF rejection is a typed JSON error (or an agent-style bare
        # StatusCode on success paths); an nginx-generated 502/504 upstream
        # error would carry an HTML error page. Pin the response as
        # upstream-sourced rather than edge-generated.
        if ! grep -qi '^content-type: text/html' "${TMP}/h"; then
            pass "/ws/ rejection is upstream-sourced (not an nginx HTML error page)"
        else
            error "/ws/ response looks edge-generated (content-type: $(grep -i '^content-type' "${TMP}/h" || echo none); body: $(head -c 100 "${TMP}/b"))"
        fi
        ;;
    *)
        error "/ws/ console proxy did not reach the BFF (status: ${WS_STATUS:-none}; the edge's /ws/ location must proxy unchanged to 127.0.0.1:8080)"
        container_logs
        ;;
esac

# --- summary -------------------------------------------------------------------

echo
echo "==================================================="
if [ "${ERRORS}" -eq 0 ]; then
    echo "[webui-smoke] RESULT: PASSED (all assertions green)"
    exit 0
else
    echo "[webui-smoke] RESULT: FAILED (${ERRORS} error(s))"
    exit 1
fi

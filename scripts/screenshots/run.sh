#!/usr/bin/env bash
# Capture the README screenshots from a disposable copy of a real CHV
# control-plane database. The UI and BFF are the real binaries; only the
# database rows are demo data.
#
# Requirements:
#   * a real control-plane SQLite database (CHV_SOURCE_DB);
#   * a built UI at ui/build (or run `npm ci && npm run build` in ui/);
#   * Node + the Playwright dependency already installed under ui/;
#   * python3 with bcrypt (or htpasswd from apache2-utils);
#   * for the serial-console shot, a reachable chv-agent on loopback.
#
# Usage:
#   CHV_SOURCE_DB=/var/lib/chv/controlplane.db scripts/screenshots/run.sh
#   CHV_SOURCE_DB=... scripts/screenshots/run.sh --publish
#
# Environment:
#   CHV_SOURCE_DB             required, source control-plane SQLite file
#   CHV_CAPTURE_DIR           empty work directory; default: mktemp under TMPDIR
#   CHV_CAPTURE_KEEP          set to 1 to keep the work directory on exit
#   CHV_CAPTURE_HTTP_PORT     BFF HTTP port (default 18080)
#   CHV_CAPTURE_GRPC_PORT     gRPC port (default 18443)
#   CHV_CAPTURE_METRICS_PORT  metrics port (default 19103)
#   CHV_CAPTURE_PROXY_PORT    capture proxy port (default 18081)
#   CHV_AGENT_ADDR            loopback agent host:port (default 127.0.0.1:8444)
#   CHV_CONTROLPLANE_BIN      control-plane binary (default: target/debug, target/release, or /usr/bin)
#   CHV_ALLOW_INSECURE        1 for a dev-feature build; default inferred from the binary path
#   CHV_CERTS_DIR             TLS certs for a release build (default /etc/chv/certs)
#   CHV_UI_DIR                built UI directory (default ui/build)
#   CHV_CAPTURE_USER          demo username (default screenshots)
#   CHV_CAPTURE_PASS          demo password (default: generated per run)
#   CHV_CAPTURE_SKIP_CONSOLE  set to 1 when no agent is reachable
#   CHV_CAPTURE_SHOW_RAIL     set to 1 to keep the dashboard operation rail
#   CHV_CAPTURE_SHOW_BRIEFING set to 1 to keep the dashboard fleet briefing
#   CHV_CAPTURE_NOW           fixed UTC capture time (default: current time)
#   CHV_JWT_SECRET            console signing secret; defaults to the local
#                             agent's jwt_secret when /etc/chv/agent.toml is readable
#
# The source database is opened read-only and copied with SQLite's backup API.
# Nothing is written back to it. The disposable copy, logs, config, and session
# data are owner-only (umask 077) and are removed on exit unless
# CHV_CAPTURE_KEEP=1.

set -euo pipefail
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
KEEP_WORKDIR="${CHV_CAPTURE_KEEP:-0}"

usage() {
    awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
}

PUBLISH=0
for arg in "$@"; do
    case "$arg" in
        --publish) PUBLISH=1 ;;
        -h|--help) usage; exit 0 ;;
        *)
            echo "unknown argument: $arg" >&2
            exit 2
            ;;
    esac
done

fail() {
    echo "screenshots: $*" >&2
    exit 1
}

[ -n "${CHV_SOURCE_DB:-}" ] || fail "CHV_SOURCE_DB is required (path to a real control-plane.db)"
[ -f "$CHV_SOURCE_DB" ] || fail "source database not found: $CHV_SOURCE_DB"
command -v python3 >/dev/null 2>&1 || fail "python3 is required"
command -v node >/dev/null 2>&1 || fail "node is required"
command -v curl >/dev/null 2>&1 || fail "curl is required"
[ -d "${REPO_ROOT}/ui/node_modules/@playwright/test" ] \
    || fail "Playwright is not installed under ui/; run 'npm ci' in ui/"

SOURCE_DB="$(realpath "$CHV_SOURCE_DB")"

# A work directory is either a fresh mktemp directory or an explicitly named
# empty directory. Never delete or reuse a pre-existing tree: that is how a
# capture tool ends up erasing tracked files or a live database.
WORKDIR=""
if [ -n "${CHV_CAPTURE_DIR:-}" ]; then
    WORKDIR="$(realpath -m "$CHV_CAPTURE_DIR")"
    case "$WORKDIR" in
        ""|"/"|"$REPO_ROOT"|"$REPO_ROOT"/*)
            fail "refusing unsafe CHV_CAPTURE_DIR: ${CHV_CAPTURE_DIR}"
            ;;
    esac
    case "$SOURCE_DB" in
        "$WORKDIR"|"$WORKDIR"/*)
            fail "CHV_SOURCE_DB must not be inside CHV_CAPTURE_DIR"
            ;;
    esac
    if [ -e "$WORKDIR" ]; then
        [ -d "$WORKDIR" ] || fail "CHV_CAPTURE_DIR exists and is not a directory: ${WORKDIR}"
        [ -z "$(ls -A "$WORKDIR")" ] || fail "CHV_CAPTURE_DIR must be empty: ${WORKDIR}"
    fi
    mkdir -p "$WORKDIR"
else
    BASE_DIR="${TMPDIR:-/tmp}"
    mkdir -p "$BASE_DIR"
    WORKDIR="$(mktemp -d "${BASE_DIR%/}/chv-screenshots.XXXXXX")"
fi
chmod 700 "$WORKDIR"

HTTP_PORT="${CHV_CAPTURE_HTTP_PORT:-18080}"
GRPC_PORT="${CHV_CAPTURE_GRPC_PORT:-18443}"
METRICS_PORT="${CHV_CAPTURE_METRICS_PORT:-19103}"
PROXY_PORT="${CHV_CAPTURE_PROXY_PORT:-18081}"
AGENT_ADDR="${CHV_AGENT_ADDR:-127.0.0.1:8444}"
USERNAME="${CHV_CAPTURE_USER:-screenshots}"
UI_DIR="${CHV_UI_DIR:-${REPO_ROOT}/ui/build}"
CERTS_DIR="${CHV_CERTS_DIR:-/etc/chv/certs}"
SKIP_CONSOLE="${CHV_CAPTURE_SKIP_CONSOLE:-0}"
SHOW_RAIL="${CHV_CAPTURE_SHOW_RAIL:-0}"
SHOW_BRIEFING="${CHV_CAPTURE_SHOW_BRIEFING:-0}"
CAPTURE_NOW="${CHV_CAPTURE_NOW:-}"

# The console proxy is loopback-only by design. Fail closed rather than letting
# a remote CHV_AGENT_ADDR silently turn into a connection to a local service.
AGENT_PARTS="$(python3 - "$AGENT_ADDR" <<'PY'
import ipaddress
import socket
import sys

raw = sys.argv[1]
host, _, port = raw.rpartition(":")
if not host or not port.isdigit() or not 0 < int(port) < 65536:
    raise SystemExit(f"invalid CHV_AGENT_ADDR: {raw!r}")
host = host.strip("[]")
try:
    infos = socket.getaddrinfo(host, None)
except OSError as exc:
    raise SystemExit(f"invalid CHV_AGENT_ADDR: {raw!r} ({exc})")
addresses = []
for info in infos:
    address = info[4][0]
    if not ipaddress.ip_address(address).is_loopback:
        raise SystemExit(f"CHV_AGENT_ADDR must resolve to loopback: {raw!r}")
    addresses.append(address)
# Print a literal loopback address, not the input name: the proxy must not
# re-resolve a name that could rebind after this check.
chosen = next((address for address in addresses if address == "127.0.0.1"), addresses[0])
print(chosen, port)
PY
)" || fail "CHV_AGENT_ADDR must be a loopback host:port pair"
read -r AGENT_HOST AGENT_PORT <<<"$AGENT_PARTS"

port_free() {
    python3 - "$1" <<'PY'
import socket
import sys

sock = socket.socket()
sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
try:
    sock.bind(("127.0.0.1", int(sys.argv[1])))
except OSError:
    sys.exit(1)
finally:
    sock.close()
PY
}
for port in "$HTTP_PORT" "$GRPC_PORT" "$METRICS_PORT" "$PROXY_PORT"; do
    port_free "$port" || fail "127.0.0.1:${port} is already in use; stop the stale process or choose another port"
done

if [ -z "${CHV_CONTROLPLANE_BIN:-}" ]; then
    for candidate in \
        "${REPO_ROOT}/target/debug/chv-controlplane" \
        "${REPO_ROOT}/target/release/chv-controlplane" \
        "/usr/bin/chv-controlplane"; do
        if [ -x "$candidate" ]; then
            CHV_CONTROLPLANE_BIN="$candidate"
            break
        fi
    done
fi
[ -n "${CHV_CONTROLPLANE_BIN:-}" ] && [ -x "$CHV_CONTROLPLANE_BIN" ] \
    || fail "control-plane binary not found (set CHV_CONTROLPLANE_BIN)"

if [ -z "${CHV_ALLOW_INSECURE:-}" ]; then
    case "$CHV_CONTROLPLANE_BIN" in
        */target/*) CHV_ALLOW_INSECURE=1 ;;
        *) CHV_ALLOW_INSECURE=0 ;;
    esac
fi

[ -f "${UI_DIR}/index.html" ] || fail "built UI not found at ${UI_DIR}; run 'npm ci && npm run build' in ui/"
if [ "$CHV_ALLOW_INSECURE" != "1" ]; then
    [ -f "${CERTS_DIR}/ca.crt" ] && [ -f "${CERTS_DIR}/ca.key" ] \
        && [ -f "${CERTS_DIR}/server.crt" ] && [ -f "${CERTS_DIR}/server.key" ] \
        || fail "TLS certs not found in ${CERTS_DIR}; set CHV_CERTS_DIR or use a dev-feature build"
fi

if [ -z "${CHV_CAPTURE_PASS:-}" ]; then
    CHV_CAPTURE_PASS="$(python3 -c 'import secrets; print(secrets.token_urlsafe(18))')"
fi

# The serial-console JWT is signed by the BFF and verified by the agent. Use
# the agent's secret when it is readable locally; otherwise the operator must
# supply CHV_JWT_SECRET. The fallback is random, never a repository constant,
# because it also signs user sessions for the loopback control plane.
JWT_SECRET="${CHV_JWT_SECRET:-}"
if [ -z "$JWT_SECRET" ] && [ -r /etc/chv/agent.toml ]; then
    JWT_SECRET="$(awk -F'"' '/^[[:space:]]*jwt_secret[[:space:]]*=/{print $2; exit}' /etc/chv/agent.toml)"
fi
if [ -z "$JWT_SECRET" ] && [ "$SKIP_CONSOLE" != "1" ]; then
    fail "console signing secret unavailable; set CHV_JWT_SECRET or CHV_CAPTURE_SKIP_CONSOLE=1"
fi
[ -n "$JWT_SECRET" ] || JWT_SECRET="$(python3 -c 'import secrets; print(secrets.token_urlsafe(32))')"

DB="${WORKDIR}/controlplane.db"
CONFIG="${WORKDIR}/controlplane.toml"
CP_LOG="${WORKDIR}/controlplane.log"
PROXY_LOG="${WORKDIR}/proxy.log"
SHOTS="${WORKDIR}/shots"
CP_PID=""
PROXY_PID=""

stop() {
    if [ -n "$PROXY_PID" ] && kill -0 "$PROXY_PID" 2>/dev/null; then
        kill "$PROXY_PID" 2>/dev/null || true
    fi
    if [ -n "$CP_PID" ] && kill -0 "$CP_PID" 2>/dev/null; then
        kill "$CP_PID" 2>/dev/null || true
        for _ in $(seq 1 50); do
            kill -0 "$CP_PID" 2>/dev/null || break
            sleep 0.1
        done
        kill -9 "$CP_PID" 2>/dev/null || true
    fi
    wait 2>/dev/null || true
}

cleanup() {
    stop
    if [ "$KEEP_WORKDIR" = "1" ]; then
        echo "screenshots: kept work directory ${WORKDIR}" >&2
        return
    fi
    case "$WORKDIR" in
        ""|"/"|"$REPO_ROOT"|"$REPO_ROOT"/*) return ;;
    esac
    rm -rf "$WORKDIR"
}
trap cleanup EXIT

mkdir -p "${WORKDIR}/cp-run" "$SHOTS"

echo "screenshots: copying ${SOURCE_DB} (read-only)"
python3 - "$SOURCE_DB" "$DB" <<'PY'
import sqlite3
import sys
from urllib.parse import quote

source_path, target_path = sys.argv[1:]
uri = f"file:{quote(source_path)}?mode=ro"
try:
    source = sqlite3.connect(uri, uri=True)
except sqlite3.Error as exc:
    raise SystemExit(
        f"cannot open source database read-only: {source_path} ({exc}). "
        "If it is a WAL database, the writer must be running or the WAL must be checkpointed."
    )
try:
    target = sqlite3.connect(target_path)
    try:
        with target:
            source.backup(target)
    finally:
        target.close()
finally:
    source.close()
PY

hash_password() {
    if python3 -c 'import bcrypt' >/dev/null 2>&1; then
        python3 -c '
import bcrypt, sys
password = sys.stdin.readline().rstrip("\n").encode()
print(bcrypt.hashpw(password, bcrypt.gensalt(rounds=12)).decode())
'
    elif command -v htpasswd >/dev/null 2>&1; then
        htpasswd -inBC 10 "" 2>/dev/null | tr -d ':\n' | sed 's/^\$2y\$/\$2b$/'
    else
        return 1
    fi
}

# Keep the generated password out of argv.
HASH="$(printf '%s' "$CHV_CAPTURE_PASS" | hash_password)" \
    || fail "no bcrypt implementation (install python3-bcrypt or apache2-utils)"
CHV_CAPTURE_NOW="$CAPTURE_NOW" python3 "$SCRIPT_DIR/prepare-demo-db.py" "$DB" "$USERNAME" "$HASH"

cat > "$CONFIG" <<EOF
grpc_bind = "127.0.0.1:${GRPC_PORT}"
http_bind = "127.0.0.1:${HTTP_PORT}"
metrics_bind = "127.0.0.1:${METRICS_PORT}"
log_level = "info"
runtime_dir = "${WORKDIR}/cp-run"
jwt_secret = "${JWT_SECRET}"

[database]
url = "sqlite://${DB}"
migrations_dir = "${REPO_ROOT}/cmd/chv-controlplane/migrations"
max_connections = 4
min_connections = 1
acquire_timeout_secs = 5

[monitoring]
enabled = false

[webui]
enabled = true
dir = "${UI_DIR}"
EOF

if [ "$CHV_ALLOW_INSECURE" != "1" ]; then
    cat >> "$CONFIG" <<EOF

[tls]
ca_cert_path = "${CERTS_DIR}/ca.crt"
ca_key_path = "${CERTS_DIR}/ca.key"
server_cert_path = "${CERTS_DIR}/server.crt"
server_key_path = "${CERTS_DIR}/server.key"
client_ca_path = "${CERTS_DIR}/ca.crt"
EOF
fi

chmod 600 "$CONFIG"

echo "screenshots: starting control plane on 127.0.0.1:${HTTP_PORT}"
if [ "$CHV_ALLOW_INSECURE" = "1" ]; then
    CHV_ALLOW_INSECURE=1 "$CHV_CONTROLPLANE_BIN" "$CONFIG" >"$CP_LOG" 2>&1 &
else
    "$CHV_CONTROLPLANE_BIN" "$CONFIG" >"$CP_LOG" 2>&1 &
fi
CP_PID=$!

for _ in $(seq 1 120); do
    if ! kill -0 "$CP_PID" 2>/dev/null; then
        tail -n 30 "$CP_LOG" >&2 || true
        fail "control plane exited during startup"
    fi
    if curl -fsS "http://127.0.0.1:${HTTP_PORT}/health" >/dev/null 2>&1; then
        break
    fi
    sleep 0.5
done
curl -fsS "http://127.0.0.1:${HTTP_PORT}/health" >/dev/null 2>&1 \
    || { tail -n 30 "$CP_LOG" >&2 || true; fail "control plane did not become ready"; }

echo "screenshots: starting capture proxy on 127.0.0.1:${PROXY_PORT}"
API_PORT="$HTTP_PORT" AGENT_HOST="$AGENT_HOST" AGENT_PORT="$AGENT_PORT" PROXY_PORT="$PROXY_PORT" \
    node "$SCRIPT_DIR/proxy.mjs" >"$PROXY_LOG" 2>&1 &
PROXY_PID=$!

for _ in $(seq 1 40); do
    if ! kill -0 "$PROXY_PID" 2>/dev/null; then
        tail -n 20 "$PROXY_LOG" >&2 || true
        fail "capture proxy exited during startup"
    fi
    if curl -fsS "http://127.0.0.1:${PROXY_PORT}/login" >/dev/null 2>&1; then
        break
    fi
    sleep 0.25
done
curl -fsS "http://127.0.0.1:${PROXY_PORT}/login" >/dev/null 2>&1 \
    || { tail -n 20 "$PROXY_LOG" >&2 || true; fail "capture proxy did not become ready"; }

echo "screenshots: capturing"
(
    cd "$REPO_ROOT/ui"
    CHV_CAPTURE_BASE="http://127.0.0.1:${PROXY_PORT}" \
    CHV_CAPTURE_USER="$USERNAME" \
    CHV_CAPTURE_PASS="$CHV_CAPTURE_PASS" \
    CHV_CAPTURE_OUT="$SHOTS" \
    CHV_CAPTURE_SKIP_CONSOLE="$SKIP_CONSOLE" \
    CHV_CAPTURE_SHOW_RAIL="$SHOW_RAIL" \
    CHV_CAPTURE_SHOW_BRIEFING="$SHOW_BRIEFING" \
    CHV_CAPTURE_NOW="$CAPTURE_NOW" \
        node "$SCRIPT_DIR/capture.mjs"
)

echo "screenshots: output in ${SHOTS}"
if [ "$PUBLISH" = "1" ]; then
    DEST="${REPO_ROOT}/docs/assets/readme"
    mkdir -p "$DEST"
    EXPECTED=(dashboard-dark vm-detail-dark architectures-dark)
    if [ "$SKIP_CONSOLE" = "1" ]; then
        rm -f "${DEST}/vm-console-dark.png"
    else
        EXPECTED+=(vm-console-dark)
    fi
    for name in "${EXPECTED[@]}"; do
        [ -f "${SHOTS}/${name}.png" ] || fail "expected capture missing: ${SHOTS}/${name}.png"
        cp "${SHOTS}/${name}.png" "${DEST}/${name}.png"
    done
    echo "screenshots: published to ${DEST}"
fi

if [ "$KEEP_WORKDIR" = "1" ]; then
    echo "screenshots: control-plane log ${CP_LOG}"
    echo "screenshots: proxy log ${PROXY_LOG}"
fi

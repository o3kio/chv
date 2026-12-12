#!/usr/bin/env bash
# Mint one node's enrollment bootstrap credential and one-time token.
#
# Run this on the control-plane host: it needs the node CA private key that the
# control plane uses for enrollment. The node receives only the bootstrap
# certificate/key pair, the two public control-plane CAs, and the token.
#
# Usage:
#   mint-node-bootstrap.sh [options] <pki-dir> <node-id> <out-dir>
#
#     --force          overwrite an existing bootstrap pair / token
#     --days N         bootstrap certificate lifetime (default 30)
#     --database PATH  control-plane database for the printed insert
#                      (default /var/lib/chv/controlplane.db)
#
# The command prints:
#   - the bootstrap certificate and key paths;
#   - a one-time token in <out-dir>/bootstrap.token (0600);
#   - the exact SQLite insert for the control-plane database.
#
# The token is single-use. Insert it with the control plane stopped (the
# installer's and DEPLOYMENT.md's offline-insert rule): a live SQLite write can
# leave a WAL sidecar the service cannot open (#669).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GEN="${SCRIPT_DIR}/gen-node-bootstrap-cert.sh"

FORCE=0
DAYS=30
DB_PATH="/var/lib/chv/controlplane.db"

usage() {
  sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//' | sed '/^$/q'
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --force) FORCE=1; shift ;;
  --days) DAYS=${2:?--days needs a value}; shift 2 ;;
  --database) DB_PATH=${2:?--database needs a value}; shift 2 ;;
  -h | --help) usage ;;
  --) shift; break ;;
  -*) echo "unknown option: $1" >&2; usage ;;
  *) break ;;
  esac
done

PKI=${1:-}
NODE_ID=${2:-}
OUT=${3:-}
if [[ -z $PKI || -z $NODE_ID || -z $OUT ]]; then
  echo "usage: $0 [--force] [--days N] [--database PATH] <pki-dir> <node-id> <out-dir>" >&2
  exit 1
fi
[[ -x $GEN ]] || {
  echo "FATAL: $GEN is missing or not executable" >&2
  exit 1
}
[[ -r $PKI/node-ca.crt && -r $PKI/node-ca.key ]] || {
  echo "FATAL: $PKI does not hold node-ca.crt and node-ca.key; run on the control-plane host" >&2
  exit 1
}

mkdir -p "$OUT"
chmod 750 "$OUT"

GEN_ARGS=(--days "$DAYS")
[[ $FORCE -eq 1 ]] && GEN_ARGS+=(--force)
"$GEN" "${GEN_ARGS[@]}" "$PKI" "$NODE_ID" "$OUT"

TOKEN_FILE="$OUT/bootstrap.token"
if [[ -e $TOKEN_FILE && $FORCE -ne 1 ]]; then
  echo "FATAL: $TOKEN_FILE already exists (use --force)" >&2
  exit 1
fi
TOKEN=$(openssl rand -hex 32)
(
  umask 077
  printf '%s' "$TOKEN" >"$TOKEN_FILE"
)
TOKEN_HASH=$(printf '%s' "$TOKEN" | sha256sum | awk '{print $1}')
EXPIRES=$(date -u -d "+1 hour" '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null ||
  date -u -v+1H '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null || true)
if [[ -z $EXPIRES ]]; then
  echo "FATAL: could not compute the token expiry with date(1)" >&2
  exit 1
fi

cat <<EOF

Bootstrap credential for node '${NODE_ID}':
  ${OUT}/bootstrap-${NODE_ID}.crt   (0644)
  ${OUT}/bootstrap-${NODE_ID}.key   (0600 until installed as 0640 root:chv)
  ${TOKEN_FILE}                     (one-time token, valid once inserted)

Copy to the node:
  cp-server-ca.crt  cp-client-ca.crt
  bootstrap-${NODE_ID}.crt  bootstrap-${NODE_ID}.key
  bootstrap.token   jwt.secret   (from the control plane's /etc/chv/jwt.secret)

Insert the token hash on the control-plane host with the control plane
stopped (see docs/DEPLOYMENT.md §10):

  sudo systemctl stop chv-controlplane
  sudo runuser -u chv -- sqlite3 '${DB_PATH}' \\
    "INSERT OR IGNORE INTO bootstrap_tokens
       (token_hash, description, one_time_use, expires_at, created_at)
     VALUES ('${TOKEN_HASH}', 'node ${NODE_ID}', 1,
             '${EXPIRES}', strftime('%Y-%m-%dT%H:%M:%SZ','now'));"
  sudo chown chv:chv '${DB_PATH}' '${DB_PATH}-wal' '${DB_PATH}-shm' 2>/dev/null || true
  sudo systemctl start chv-controlplane

The token is single-use. After the node reports TenantReady, delete the
bootstrap pair from the node; the enrolled managed identity takes over.
EOF

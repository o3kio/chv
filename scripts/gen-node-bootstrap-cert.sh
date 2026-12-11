#!/usr/bin/env bash
# Mint one enrollment bootstrap client certificate (ADR-029 §3).
#
# A node's very first connection to the control plane still has to present a
# client certificate: the enrollment interceptor is identity-only, not
# anonymous, and the one-time bootstrap token is the credential that actually
# authorises the call. This helper signs that throw-away credential with the
# node CA — the same CA the control plane's [tls].client_ca_path trusts. The
# control plane issues the real node-client/node-server identities in the
# enrollment response and the agent prefers those; the bootstrap pair is
# retired after enrollment.
#
# Because it needs node-ca.key, run it on the control-plane host only.
#
# Usage:
#   gen-node-bootstrap-cert.sh [options] <pki-dir> <node-id> <out-dir>
#
#     --force          overwrite existing files
#     --days N         credential lifetime in days (default 30)
#
# The output directory is created 0750, the key is 0600 and the certificate
# 0644. Copy only this node's pair to that node, and remove it from the node
# after enrollment succeeds.
set -euo pipefail

FORCE=0
DAYS=30

usage() {
  sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//' | sed '/^$/q'
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --force) FORCE=1; shift ;;
  --days) DAYS=${2:?--days needs a value}; shift 2 ;;
  -h | --help) usage ;;
  --) shift; break ;;
  -*) echo "unknown option: $1" >&2; usage ;;
  *) break ;;
  esac
done

PKI=${1:?pki dir}
NODE_ID=${2:?node id}
OUT=${3:?out dir}

# Same contract as the installers: one DNS SAN, alphanumeric at both ends.
# Rejecting here keeps a hand-minted credential and an installer-minted one
# interchangeable, and avoids writing a subject/DNS SAN openssl will mangle.
if [[ ! $NODE_ID =~ ^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$ ]] ||
  [[ ${#NODE_ID} -gt 253 ]]; then
  echo "FATAL: '$NODE_ID' is not a valid node id (1-253 chars, [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?)" >&2
  exit 1
fi
[[ -r $PKI/node-ca.crt && -r $PKI/node-ca.key ]] || {
  echo "FATAL: $PKI does not hold node-ca.crt and node-ca.key" >&2
  exit 1
}

mkdir -p "$OUT"
chmod 750 "$OUT"
CRT="$OUT/bootstrap-$NODE_ID.crt"
KEY="$OUT/bootstrap-$NODE_ID.key"
if [[ -e $CRT || -e $KEY ]] && [[ $FORCE -ne 1 ]]; then
  echo "FATAL: $CRT or $KEY already exists (use --force)" >&2
  exit 1
fi

EXT=$(mktemp)
CSR=$(mktemp)
trap 'rm -f "$EXT" "$CSR"' EXIT
cat >"$EXT" <<EOF
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=clientAuth
subjectAltName=DNS:$NODE_ID
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid
EOF

openssl genrsa -out "$KEY" 2048 2>/dev/null
openssl req -new -key "$KEY" -subj "/O=CHV/CN=$NODE_ID" -out "$CSR" 2>/dev/null
openssl x509 -req -in "$CSR" \
  -CA "$PKI/node-ca.crt" -CAkey "$PKI/node-ca.key" -CAcreateserial \
  -days "$DAYS" -sha256 -extfile "$EXT" -out "$CRT" 2>/dev/null
chmod 600 "$KEY"
chmod 644 "$CRT"
openssl verify -CAfile "$PKI/node-ca.crt" "$CRT" >/dev/null

echo "wrote $CRT"
echo "      $KEY  (clientAuth, node CA, $DAYS days)"
echo "      copy both to the node as /etc/chv/pki/bootstrap-$NODE_ID.{crt,key},"
echo "      set tls_cert_path/tls_key_path, enroll, then remove the pair"

#!/usr/bin/env bash
# Generate the cluster-1.0 multi-host credential set (ADR-029 §3).
#
# Four independent trust domains, never interchangeable:
#
#   node CA        -> node-client (clientAuth) and node-server (serverAuth)
#                     certificates. The control plane issues these at
#                     enrollment; this script only creates the CA so the
#                     control plane can sign with it.
#   CP server CA   -> the control-plane TLS server certificate agents verify
#                     (agents' [agent].control_plane_ca_cert_path).
#   CP client CA   -> the control-plane client identity node listeners verify
#                     ([agent.grpc].client_ca_path / allowed_client_identity).
#   migration CA   -> Cloud Hypervisor tcp: migration memory-stream client/server
#                     leaves (ADR-056). The control plane issues those leaves
#                     from agent-local CSRs; this script only creates the CA
#                     and proves it is separate from the other trust domains.
#
# Any holder of a node certificate must not be able to impersonate the control
# plane, so the CP server certificate MUST NOT chain to the node CA. The
# migration CA is likewise a separate trust domain from the node/CP CAs and
# from stord mTLS. This script refuses to reuse a key and proves the
# separation before exiting.
#
# Usage:
#   gen-multi-host-pki.sh [options] <outdir> <cp-ip> [cp-dns]
#
#     --force          overwrite existing files
#     --refresh-leaves reissue only cp-server/cp-client from the existing CAs
#                      (safe: enrolled nodes pin the node CA, not these leaves);
#                      if a legacy PKI lacks migration-ca, create that CA too
#                      without rotating the existing node/CP CAs; an existing
#                      migration CA pair is validated (key match, CA:TRUE,
#                      unexpired) before reuse, otherwise rotate the whole PKI
#     --months N       leaf lifetime in months (default 27)
#     --ca-years N     CA lifetime in years (default 10)
#
# Examples:
#   gen-multi-host-pki.sh /etc/chv/pki 192.168.122.1 chv-cp.lab
#   gen-multi-host-pki.sh --force /etc/chv/pki 10.0.0.10
#
# The output directory ends up owning private keys: it is created 0750 and
# every key is 0600. Copy the CP server key + certificate and the client
# identity to the control plane, the node CA certificate (public) to every
# agent, and the CP client CA certificate (public) to every agent's
# [agent.grpc].client_ca_path. The migration CA private key stays on the
# control plane; agents receive the public migration CA and their migration
# leaves through enrollment/rotation. Never copy node-ca.key, cp-server.key,
# cp-client.key, or migration-ca.key to an agent.
set -euo pipefail

FORCE=0
REFRESH_LEAVES=0
LEAF_MONTHS=27
CA_YEARS=10

usage() {
  sed -n '2,52p' "$0" | sed 's/^# \{0,1\}//' | sed '/^$/q'
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --force) FORCE=1; shift ;;
  --refresh-leaves) REFRESH_LEAVES=1; shift ;;
  --months) LEAF_MONTHS=${2:?--months needs a value}; shift 2 ;;
  --ca-years) CA_YEARS=${2:?--ca-years needs a value}; shift 2 ;;
  -h | --help) usage ;;
  --*) echo "unknown option: $1" >&2; usage ;;
  *) break ;;
  esac
done

OUT=${1:-}
CP_IP=${2:-}
CP_DNS=${3:-}
if [[ -z $OUT || -z $CP_IP ]]; then
  echo "usage: $0 [--force] <outdir> <cp-ip> [cp-dns]" >&2
  exit 1
fi

for tool in openssl base64 cmp; do
  command -v "$tool" >/dev/null || {
    echo "FATAL: $tool is required" >&2
    exit 1
  }
done

# A DNS SAN is optional but an IP SAN is not: agents dial the address, and
# ADR-029 §3.3 refuses a server certificate without one.
if [[ -n ${CP_DNS:-} && ! $CP_DNS =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]]; then
  echo "FATAL: '$CP_DNS' is not a valid DNS name" >&2
  exit 1
fi
if [[ ! $CP_IP =~ ^[0-9.]+$ && ! $CP_IP =~ : ]]; then
  echo "FATAL: '$CP_IP' is not an IP address (use the address agents dial)" >&2
  exit 1
fi

mkdir -p "$OUT"
chmod 750 "$OUT"

refuse_existing() {
  local path=$1
  if [[ -e $path && $FORCE -eq 0 ]]; then
    echo "FATAL: $path already exists (use --force to overwrite)" >&2
    exit 1
  fi
}

fail() {
  echo "FATAL: $*" >&2
  exit 1
}

cert_pubkey_hash() {
  local cert=$1
  openssl x509 -in "$cert" -noout -pubkey 2>/dev/null \
    | openssl pkey -pubin -outform DER 2>/dev/null \
    | sha256sum | awk '{print $1}'
}

validate_ca_pair_for_refresh() {
  local name=$1 cert="$OUT/$1.crt" key="$OUT/$1.key"
  local rotate="rotate the whole PKI with --force and re-enroll every node"
  local cert_pub key_pub constraints
  openssl x509 -in "$cert" -noout >/dev/null 2>&1 \
    || fail "cannot read existing $name certificate $cert; $rotate"
  openssl pkey -in "$key" -noout -passin pass: >/dev/null 2>&1 \
    || fail "cannot read existing $name private key $key; $rotate"
  cert_pub="$(cert_pubkey_hash "$cert")"
  key_pub="$(openssl pkey -in "$key" -pubout -outform DER -passin pass: 2>/dev/null \
    | sha256sum | awk '{print $1}')"
  [[ $cert_pub == "$key_pub" ]] \
    || fail "existing $name certificate and private key do not match; $rotate"
  openssl x509 -in "$cert" -noout -checkend 0 >/dev/null 2>&1 \
    || fail "existing $name certificate is expired (openssl x509 -checkend 0 failed); $rotate"
  constraints="$(openssl x509 -in "$cert" -noout -ext basicConstraints 2>/dev/null || true)"
  [[ $constraints == *CA:TRUE* ]] \
    || fail "existing $name certificate is not a CA (basicConstraints CA:TRUE missing); $rotate"
}

san_for() {
  local san="IP:$CP_IP"
  if [[ -n ${CP_DNS:-} ]]; then
    san="DNS:$CP_DNS,$san"
  fi
  printf '%s' "$san"
}

gen_ca() {
  local name=$1 cn=$2
  refuse_existing "$OUT/$name.key"
  refuse_existing "$OUT/$name.crt"
  openssl genrsa -out "$OUT/$name.key" 4096 2>/dev/null
  openssl req -x509 -new -nodes -key "$OUT/$name.key" -sha256 \
    -days $((CA_YEARS * 365)) \
    -subj "/O=CHV/CN=$cn" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "subjectKeyIdentifier=hash" \
    -out "$OUT/$name.crt" 2>/dev/null
  chmod 600 "$OUT/$name.key"
  chmod 644 "$OUT/$name.crt"
}

leaf() {
  local ca=$1 name=$2 cn=$3 eku=$4 san=$5
  refuse_existing "$OUT/$name.key"
  refuse_existing "$OUT/$name.crt"
  local extfile
  extfile=$(mktemp)
  trap 'rm -f "$extfile" "$OUT/$name.csr"' RETURN
  printf 'subjectAltName=%s\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage=%s\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n' \
    "$san" "$eku" >"$extfile"
  openssl genrsa -out "$OUT/$name.key" 2048 2>/dev/null
  openssl req -new -key "$OUT/$name.key" -out "$OUT/$name.csr" \
    -subj "/O=CHV/CN=$cn" 2>/dev/null
  openssl x509 -req -in "$OUT/$name.csr" \
    -CA "$OUT/$ca.crt" -CAkey "$OUT/$ca.key" -CAcreateserial \
    -days $((LEAF_MONTHS * 31)) -sha256 \
    -extfile "$extfile" -out "$OUT/$name.crt" 2>/dev/null
  rm -f "$OUT/$name.csr"
  chmod 600 "$OUT/$name.key"
  chmod 644 "$OUT/$name.crt"
  openssl verify -CAfile "$OUT/$ca.crt" "$OUT/$name.crt" >/dev/null
}

if [[ $REFRESH_LEAVES -eq 1 ]]; then
  for f in node-ca.crt node-ca.key cp-server-ca.crt cp-server-ca.key \
    cp-client-ca.crt cp-client-ca.key; do
    [[ -s "$OUT/$f" ]] || {
      echo "FATAL: --refresh-leaves requires the existing CA set ($OUT/$f is missing)" >&2
      exit 1
    }
  done
  if [[ -e "$OUT/migration-ca.crt" || -e "$OUT/migration-ca.key" ]]; then
    if [[ ! -s "$OUT/migration-ca.crt" || ! -s "$OUT/migration-ca.key" ]]; then
      echo "FATAL: --refresh-leaves found an incomplete migration CA pair at $OUT/migration-ca.{crt,key}; restore the missing file or rotate the whole PKI with --force" >&2
      exit 1
    fi
    validate_ca_pair_for_refresh migration-ca
    echo "==> reusing existing migration CA"
  else
    echo "==> migration CA (legacy PKI lacked it; existing node/CP CAs stay untouched)"
    gen_ca migration-ca chv-migration-memory-stream-ca
  fi
  echo "==> reissuing control-plane leaves from the existing CAs"
  rm -f "$OUT/cp-server.crt" "$OUT/cp-server.key" \
    "$OUT/cp-client.crt" "$OUT/cp-client.key"
  leaf cp-server-ca cp-server chv-controlplane-server serverAuth "$(san_for)"
  leaf cp-client-ca cp-client chv-controlplane-client clientAuth \
    "DNS:chv-controlplane-client"
else
  echo "==> node CA (issues node identities at enrollment)"
  gen_ca node-ca chv-node-ca
  echo "==> control-plane server CA"
  gen_ca cp-server-ca chv-control-plane-server-ca
  echo "==> control-plane client CA"
  gen_ca cp-client-ca chv-control-plane-client-ca
  echo "==> migration CA (ADR-056 memory-stream TLS trust domain)"
  gen_ca migration-ca chv-migration-memory-stream-ca

  echo "==> control-plane server certificate (agents verify this)"
  leaf cp-server-ca cp-server chv-controlplane-server serverAuth "$(san_for)"

  echo "==> control-plane client identity (node listeners verify this)"
  # The CN is the allowlist token node listeners check; it is not a node id.
  leaf cp-client-ca cp-client chv-controlplane-client clientAuth \
    "DNS:chv-controlplane-client"
fi

# ---------------------------------------------------------------------------
# Separation proofs. These are the trust-separation properties the control
# plane depends on; failing here is cheaper than failing at startup.
# ---------------------------------------------------------------------------
ca_names=(node-ca cp-server-ca cp-client-ca migration-ca)
for ((i = 0; i < ${#ca_names[@]}; i++)); do
  for ((j = i + 1; j < ${#ca_names[@]}; j++)); do
    first=${ca_names[i]}
    second=${ca_names[j]}
    cmp -s "$OUT/$first.crt" "$OUT/$second.crt" \
      && fail "$first and $second are the same certificate"
    [[ "$(cert_pubkey_hash "$OUT/$first.crt")" != "$(cert_pubkey_hash "$OUT/$second.crt")" ]] \
      || fail "$first and $second share the same public key"
  done
done

if openssl verify -CAfile "$OUT/node-ca.crt" "$OUT/cp-server.crt" >/dev/null 2>&1; then
  fail "cp-server.crt verifies against the node CA; a node certificate holder could impersonate the control plane (ADR-029 §3)"
fi
if openssl verify -CAfile "$OUT/node-ca.crt" "$OUT/cp-client.crt" >/dev/null 2>&1; then
  fail "cp-client.crt verifies against the node CA; node certificates must not authenticate as the control plane (ADR-029 §3)"
fi
if openssl verify -CAfile "$OUT/migration-ca.crt" "$OUT/cp-server.crt" >/dev/null 2>&1; then
  fail "cp-server.crt verifies against the migration CA; migration identities must not authenticate as the control plane"
fi
if openssl verify -CAfile "$OUT/migration-ca.crt" "$OUT/cp-client.crt" >/dev/null 2>&1; then
  fail "cp-client.crt verifies against the migration CA; migration identities must not authenticate as the control plane"
fi

# The server certificate must carry the address agents dial.
if ! openssl x509 -in "$OUT/cp-server.crt" -noout -ext subjectAltName |
  grep -q "IP Address:$CP_IP"; then
  fail "cp-server.crt has no IP SAN $CP_IP; agents cannot verify the endpoint they dial (ADR-029 §3.3)"
fi

cat <<EOF

PKI written to $OUT

  control plane (server identity)
    [tls]
    server_cert_path = "$OUT/cp-server.crt"
    server_key_path  = "$OUT/cp-server.key"
    client_ca_path   = "$OUT/node-ca.crt"        # verifies node client certs (incl. bootstrap)
    ca_cert_path     = "$OUT/node-ca.crt"        # issues node identities
    ca_key_path      = "$OUT/node-ca.key"

  control plane (dispatch identity, [agent_transport.tls])
    client_cert_path = "$OUT/cp-client.crt"
    client_key_path  = "$OUT/cp-client.key"
    ca_cert_path     = "$OUT/node-ca.crt"        # verifies agent node-server certs

  control plane (migration memory-stream TLS, [migration])
    ca_cert_path = "$OUT/migration-ca.crt"       # issues migration identities (ADR-056)
    ca_key_path  = "$OUT/migration-ca.key"
    # network_cidr = "10.44.0.0/30"              # D-CL7 exclusive migration segment; unset refuses TCP migration

  every agent
    [agent]
    control_plane_ca_cert_path = "$OUT/cp-server-ca.crt"
    [agent.grpc]
    client_ca_path = "$OUT/cp-client-ca.crt"
    allowed_client_identity = "chv-controlplane-client"
    [migration]                                  # unicast IPv4 inside CP network_cidr
    advertise_address = "<node-migration-ip>"

  never copy cp-server.key, cp-client.key, node-ca.key, or migration-ca.key to an
  agent. Agents receive migration-ca.crt and their migration leaves via enrollment
  and rotation; their private keys are generated locally and never returned to the CP.
EOF

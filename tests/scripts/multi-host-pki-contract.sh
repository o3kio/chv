#!/bin/bash
# cluster-1.0 E01: multi-host PKI + role-config contract.
#
# Runs the shipped generators and the role-install config renderer against a
# temporary directory. No root, network, systemd, or KVM is needed.
#
#   - the three CAs are distinct;
#   - cp-server carries the dialled IP (and optional DNS) and serverAuth;
#   - cp-server/cp-client do NOT verify against the node CA;
#   - private keys are 0600 and certificates are 0644;
#   - one bootstrap certificate names exactly one node id and chains to the
#     node CA with clientAuth;
#   - mint-node-bootstrap.sh emits the one-time token + exact insert;
#   - the role renderer emits both multi-host TOMLs with the required keys.
#
# Usage: ./tests/scripts/multi-host-pki-contract.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
TMP="$(mktemp -d /tmp/chv-multi-host-pki.XXXXXX)"
trap 'rm -rf "$TMP"' EXIT

failures=0
FAIL() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}
pass() { echo "ok: $*"; }

file_mode() { stat -c '%a' "$1"; }

expect_mode() {
    local path="$1" want="$2" got
    got="$(file_mode "$path")"
    if [ "$got" = "$want" ]; then
        pass "$(basename "$path") mode $got"
    else
        FAIL "$(basename "$path") mode $got, expected $want"
    fi
}

CP_IP="192.168.122.12"
CP_DNS="chv-cp.lab"
PKI="$TMP/pki"

"${REPO_ROOT}/scripts/gen-multi-host-pki.sh" "$PKI" "$CP_IP" "$CP_DNS" >/dev/null

for f in node-ca.crt node-ca.key cp-server-ca.crt cp-client-ca.crt \
    cp-server.crt cp-server.key cp-client.crt cp-client.key; do
    [ -s "$PKI/$f" ] || FAIL "missing $PKI/$f"
done
expect_mode "$PKI/node-ca.key" 600
expect_mode "$PKI/cp-server.key" 600
expect_mode "$PKI/cp-server.crt" 644
expect_mode "$PKI/node-ca.crt" 644

for pair in "node-ca cp-server-ca" "node-ca cp-client-ca" "cp-server-ca cp-client-ca"; do
    set -- $pair
    if cmp -s "$PKI/$1.crt" "$PKI/$2.crt"; then
        FAIL "$1 and $2 are the same certificate"
    else
        pass "$1 and $2 are distinct CAs"
    fi
done

san="$(openssl x509 -in "$PKI/cp-server.crt" -noout -ext subjectAltName)"
case "$san" in
    *"IP Address:${CP_IP}"*) pass "cp-server has the dialled IP SAN" ;;
    *) FAIL "cp-server SAN lacks ${CP_IP}: ${san}" ;;
esac
case "$san" in
    *"DNS:${CP_DNS}"*) pass "cp-server has the optional DNS SAN" ;;
    *) FAIL "cp-server SAN lacks ${CP_DNS}: ${san}" ;;
esac

eku="$(openssl x509 -in "$PKI/cp-server.crt" -noout -ext extendedKeyUsage)"
case "$eku" in
    *"TLS Web Server Authentication"*|*serverAuth*) pass "cp-server has serverAuth" ;;
    *) FAIL "cp-server EKU lacks serverAuth: ${eku}" ;;
esac
eku="$(openssl x509 -in "$PKI/cp-client.crt" -noout -ext extendedKeyUsage)"
case "$eku" in
    *"TLS Web Client Authentication"*|*clientAuth*) pass "cp-client has clientAuth" ;;
    *) FAIL "cp-client EKU lacks clientAuth: ${eku}" ;;
esac
cp_client_cn="$(openssl x509 -in "$PKI/cp-client.crt" -noout -subject -nameopt RFC2253 \
    | sed 's/^subject=//' | tr ',' '\n' | sed -n 's/^CN=//p' | head -n1)"
[ "$cp_client_cn" = "chv-controlplane-client" ] \
    && pass "cp-client CN is chv-controlplane-client" \
    || FAIL "cp-client CN is '${cp_client_cn}', expected chv-controlplane-client"

openssl verify -CAfile "$PKI/cp-server-ca.crt" "$PKI/cp-server.crt" >/dev/null \
    && pass "cp-server chains to cp-server-ca" \
    || FAIL "cp-server does not chain to cp-server-ca"
openssl verify -CAfile "$PKI/cp-client-ca.crt" "$PKI/cp-client.crt" >/dev/null \
    && pass "cp-client chains to cp-client-ca" \
    || FAIL "cp-client does not chain to cp-client-ca"
if openssl verify -CAfile "$PKI/node-ca.crt" "$PKI/cp-server.crt" >/dev/null 2>&1; then
    FAIL "cp-server verifies against the node CA"
else
    pass "cp-server does not verify against the node CA"
fi
if openssl verify -CAfile "$PKI/node-ca.crt" "$PKI/cp-client.crt" >/dev/null 2>&1; then
    FAIL "cp-client verifies against the node CA"
else
    pass "cp-client does not verify against the node CA"
fi

# One bootstrap credential per node, named by CN and first DNS SAN.
BOOT="$TMP/bootstrap"
"${REPO_ROOT}/scripts/gen-node-bootstrap-cert.sh" "$PKI" node-a "$BOOT" >/dev/null
expect_mode "$BOOT/bootstrap-node-a.key" 600
expect_mode "$BOOT/bootstrap-node-a.crt" 644
openssl verify -CAfile "$PKI/node-ca.crt" "$BOOT/bootstrap-node-a.crt" >/dev/null \
    && pass "bootstrap node-a chains to the node CA" \
    || FAIL "bootstrap node-a does not chain to the node CA"
cn="$(openssl x509 -in "$BOOT/bootstrap-node-a.crt" -noout -subject -nameopt RFC2253 \
    | sed 's/^subject=//' | tr ',' '\n' | sed -n 's/^CN=//p' | head -n1)"
[ "$cn" = "node-a" ] && pass "bootstrap CN is node-a" || FAIL "bootstrap CN is '${cn}', expected node-a"
bsan="$(openssl x509 -in "$BOOT/bootstrap-node-a.crt" -noout -ext subjectAltName)"
case "$bsan" in
    *"DNS:node-a"*) pass "bootstrap DNS SAN is node-a" ;;
    *) FAIL "bootstrap SAN lacks DNS:node-a: ${bsan}" ;;
esac
beku="$(openssl x509 -in "$BOOT/bootstrap-node-a.crt" -noout -ext extendedKeyUsage)"
case "$beku" in
    *"TLS Web Client Authentication"*|*clientAuth*) pass "bootstrap has clientAuth" ;;
    *) FAIL "bootstrap EKU lacks clientAuth: ${beku}" ;;
esac
if openssl verify -CAfile "$PKI/node-ca.crt" "$BOOT/bootstrap-node-a.crt" >/dev/null 2>&1; then
    # The bootstrap credential is a node-CA leaf, not a control-plane identity.
    if openssl verify -CAfile "$PKI/cp-server-ca.crt" "$BOOT/bootstrap-node-a.crt" >/dev/null 2>&1; then
        FAIL "bootstrap node-a verifies against the control-plane server CA"
    else
        pass "bootstrap node-a does not verify against the control-plane server CA"
    fi
fi

# The thin mint wrapper adds the one-time token and prints the insert.
MINT="$TMP/mint"
mint_out="$("${REPO_ROOT}/scripts/mint-node-bootstrap.sh" \
    --database /tmp/contract-controlplane.db "$PKI" node-b "$MINT")"
[ -s "$MINT/bootstrap-node-b.crt" ] || FAIL "mint did not write bootstrap-node-b.crt"
[ -s "$MINT/bootstrap-node-b.key" ] || FAIL "mint did not write bootstrap-node-b.key"
expect_mode "$MINT/bootstrap.token" 600
token_hash="$(sha256sum "$MINT/bootstrap.token" | awk '{print $1}')"
case "$mint_out" in
    *"${token_hash}"*) pass "mint prints the token's SHA-256 insert hash" ;;
    *) FAIL "mint output does not contain the token hash" ;;
esac
case "$mint_out" in
    *"INSERT OR IGNORE INTO bootstrap_tokens"*) pass "mint prints the token insert" ;;
    *) FAIL "mint output does not contain the bootstrap_tokens insert" ;;
esac
case "$mint_out" in
    *"/tmp/contract-controlplane.db"*) pass "mint prints the requested database path" ;;
    *) FAIL "mint output does not contain the requested database path" ;;
esac

# A v0.4.0-rc.19+ tarball puts install.sh at the root and these helpers under
# scripts/. Prove the mint wrapper resolves its sibling generator from that
# copied layout, not just from a repository checkout.
RELEASE_SCRIPTS="$TMP/release/scripts"
mkdir -p "$RELEASE_SCRIPTS"
for helper in gen-multi-host-pki.sh gen-node-bootstrap-cert.sh mint-node-bootstrap.sh; do
    install -m 0755 "${REPO_ROOT}/scripts/${helper}" "$RELEASE_SCRIPTS/${helper}"
done
MINT_TARBALL="$TMP/mint-tarball"
"$RELEASE_SCRIPTS/mint-node-bootstrap.sh" "$PKI" node-c "$MINT_TARBALL" >/dev/null \
    && pass "tarball-layout mint finds its sibling generator" \
    || FAIL "tarball-layout mint could not find gen-node-bootstrap-cert.sh"
[ -s "$MINT_TARBALL/bootstrap-node-c.crt" ] || FAIL "tarball-layout mint did not write the bootstrap cert"

# The role renderer emits both TOMLs with the gates the Rust loader enforces.
ROLE="$TMP/role"
"${REPO_ROOT}/tests/scripts/role-install-config-contract.sh" "$ROLE" >/dev/null
for needle in \
    'deployment.topology = "multi-host"' \
    'mode = "tcp"' \
    '[agent_transport.tls]' \
    'client_ca_path' \
    'server_cert_path'; do
    grep -qF "$needle" "$ROLE/controlplane.toml" \
        && pass "controlplane.toml has: $needle" \
        || FAIL "controlplane.toml lacks: $needle"
done
for needle in \
    'deployment.topology = "multi-host"' \
    'control_plane_ca_cert_path' \
    '[agent.grpc]' \
    'advertise_addr = "192.0.2.11"' \
    'allowed_client_identity = "chv-controlplane-client"'; do
    grep -qF "$needle" "$ROLE/agent.toml" \
        && pass "agent.toml has: $needle" \
        || FAIL "agent.toml lacks: $needle"
done

if [ "${failures}" -ne 0 ]; then
    echo "multi-host PKI contract FAILED (${failures} failure(s))." >&2
    exit 1
fi
echo "multi-host PKI contract passed."

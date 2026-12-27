#!/bin/bash
# cluster-1.0 E01: multi-host PKI + role-config contract.
#
# Runs the shipped generators and the role-install config renderer against a
# temporary directory. No root, network, systemd, or KVM is needed.
#
#   - the four CAs (node, CP server, CP client, migration) are distinct and
#     have distinct public keys;
#   - cp-server carries the dialled IP (and optional DNS) and serverAuth;
#   - cp-server/cp-client do NOT verify against the node or migration CA;
#   - --refresh-leaves preserves all CAs and adds a missing legacy migration CA;
#   - --refresh-leaves validates an existing migration CA pair and refuses a
#     mismatched or non-CA pair with full-PKI rotation guidance;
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

installer_ensure_multi_host_pki() {
    local -a args=("$@")
    (
        set --
        # shellcheck source=/dev/null
        source "${REPO_ROOT}/scripts/install.sh" >/dev/null
        CHV_USER="$(id -gn)"
        ensure_multi_host_pki "${args[@]}"
    )
}

CP_IP="192.168.122.12"
CP_DNS="chv-cp.lab"
PKI="$TMP/pki"

"${REPO_ROOT}/scripts/gen-multi-host-pki.sh" "$PKI" "$CP_IP" "$CP_DNS" >/dev/null

for f in node-ca.crt node-ca.key cp-server-ca.crt cp-client-ca.crt \
    migration-ca.crt migration-ca.key \
    cp-server.crt cp-server.key cp-client.crt cp-client.key; do
    [ -s "$PKI/$f" ] || FAIL "missing $PKI/$f"
done
expect_mode "$PKI/node-ca.key" 600
expect_mode "$PKI/cp-server.key" 600
expect_mode "$PKI/migration-ca.key" 600
expect_mode "$PKI/cp-server.crt" 644
expect_mode "$PKI/node-ca.crt" 644
expect_mode "$PKI/migration-ca.crt" 644

# The generator's 0600 keys are transient staging state. Assert the installer's
# final installed modes/ownership: CP runs as User=chv and must read the keys.
(
    set --
    # shellcheck source=/dev/null
    source "${REPO_ROOT}/scripts/install.sh" >/dev/null
    CHV_USER="$(id -gn)"
    secure_multi_host_pki_modes "$PKI"
)
expect_mode "$PKI/node-ca.key" 640
expect_mode "$PKI/cp-server.key" 640
expect_mode "$PKI/cp-client.key" 640
expect_mode "$PKI/migration-ca.key" 640
expect_mode "$PKI/cp-server.crt" 644
expect_mode "$PKI/cp-server-ca.crt" 644
expect_mode "$PKI/migration-ca.crt" 644
if [ "$(id -u)" -eq 0 ]; then
    want_owner="root:$(id -gn)"
    for f in node-ca.key cp-server.key cp-client.key migration-ca.key cp-server.crt; do
        got_owner="$(stat -c '%U:%G' "$PKI/$f")"
        [ "$got_owner" = "$want_owner" ] \
            && pass "$f installed owner $got_owner" \
            || FAIL "$f owner is ${got_owner}, expected ${want_owner}"
    done
fi

ca_names=(node-ca cp-server-ca cp-client-ca migration-ca)
for ((i = 0; i < ${#ca_names[@]}; i++)); do
    for ((j = i + 1; j < ${#ca_names[@]}; j++)); do
        first=${ca_names[i]}
        second=${ca_names[j]}
        if cmp -s "$PKI/$first.crt" "$PKI/$second.crt"; then
            FAIL "$first and $second are the same certificate"
        else
            pass "$first and $second are distinct CAs"
        fi
        first_pub="$(openssl x509 -in "$PKI/$first.crt" -noout -pubkey \
            | openssl pkey -pubin -outform DER | sha256sum | awk '{print $1}')"
        second_pub="$(openssl x509 -in "$PKI/$second.crt" -noout -pubkey \
            | openssl pkey -pubin -outform DER | sha256sum | awk '{print $1}')"
        [ "$first_pub" != "$second_pub" ] \
            && pass "$first and $second use distinct keys" \
            || FAIL "$first and $second share a public key"
    done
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
if openssl verify -CAfile "$PKI/migration-ca.crt" "$PKI/cp-server.crt" >/dev/null 2>&1; then
    FAIL "cp-server verifies against the migration CA"
else
    pass "cp-server does not verify against the migration CA"
fi
if openssl verify -CAfile "$PKI/migration-ca.crt" "$PKI/cp-client.crt" >/dev/null 2>&1; then
    FAIL "cp-client verifies against the migration CA"
else
    pass "cp-client does not verify against the migration CA"
fi

# A legacy PKI generated before ADR-056 lacks migration-ca; --refresh-leaves
# creates just that CA and preserves the node/CP CAs byte-for-byte.
LEGACY_REFRESH="$TMP/legacy-refresh"
cp -a "$PKI" "$LEGACY_REFRESH"
rm -f "$LEGACY_REFRESH/migration-ca.crt" "$LEGACY_REFRESH/migration-ca.key"
legacy_before="$(cat "$LEGACY_REFRESH/node-ca.crt" "$LEGACY_REFRESH/cp-server-ca.crt" "$LEGACY_REFRESH/cp-client-ca.crt" | sha256sum | awk '{print $1}')"
"${REPO_ROOT}/scripts/gen-multi-host-pki.sh" --refresh-leaves "$LEGACY_REFRESH" "$CP_IP" "$CP_DNS" >/dev/null
legacy_after="$(cat "$LEGACY_REFRESH/node-ca.crt" "$LEGACY_REFRESH/cp-server-ca.crt" "$LEGACY_REFRESH/cp-client-ca.crt" | sha256sum | awk '{print $1}')"
[ "$legacy_before" = "$legacy_after" ] \
    && pass "--refresh-leaves adds a missing migration CA without rotating existing CAs" \
    || FAIL "--refresh-leaves rotated an existing CA while adding migration CA"
[ -s "$LEGACY_REFRESH/migration-ca.crt" ] && [ -s "$LEGACY_REFRESH/migration-ca.key" ] \
    && pass "--refresh-leaves generated the missing migration CA pair" \
    || FAIL "--refresh-leaves did not generate the missing migration CA pair"
rm -f "$LEGACY_REFRESH/migration-ca.key"
if "${REPO_ROOT}/scripts/gen-multi-host-pki.sh" --refresh-leaves "$LEGACY_REFRESH" "$CP_IP" >/dev/null 2>&1; then
    FAIL "--refresh-leaves accepted a partial migration CA pair"
else
    pass "--refresh-leaves refuses a partial migration CA pair"
fi

# An existing migration CA pair is validated before reuse rather than checked
# only for non-emptiness. A key that does not match the certificate must fail
# with actionable full-PKI rotation guidance and must never print "reusing".
MISMATCH_REFRESH="$TMP/mismatch-refresh"
cp -a "$PKI" "$MISMATCH_REFRESH"
openssl genrsa -out "$MISMATCH_REFRESH/migration-ca.key" 2048 2>/dev/null
mismatch_before="$(sha256sum "$MISMATCH_REFRESH/migration-ca.crt" | awk '{print $1}')"
if mismatch_out="$("${REPO_ROOT}/scripts/gen-multi-host-pki.sh" --refresh-leaves "$MISMATCH_REFRESH" "$CP_IP" "$CP_DNS" 2>&1)"; then
    FAIL "--refresh-leaves accepted a mismatched migration CA pair"
else
    case "$mismatch_out" in
        *"do not match"*"rotate the whole PKI with --force"*)
            pass "--refresh-leaves refuses a mismatched migration CA pair with rotation guidance" ;;
        *)
            FAIL "mismatched migration CA refusal lacked rotation guidance: $mismatch_out" ;;
    esac
    case "$mismatch_out" in
        *"reusing existing migration CA"*)
            FAIL "mismatched migration CA refusal still claimed to reuse the CA" ;;
    esac
fi
mismatch_after="$(sha256sum "$MISMATCH_REFRESH/migration-ca.crt" | awk '{print $1}')"
[ "$mismatch_before" = "$mismatch_after" ] \
    && pass "--refresh-leaves leaves a mismatched migration CA untouched" \
    || FAIL "--refresh-leaves modified a mismatched migration CA"

# A matching, unexpired keypair whose certificate is not a CA must also fail
# closed before reuse.
NONCA_REFRESH="$TMP/nonca-refresh"
cp -a "$PKI" "$NONCA_REFRESH"
openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$NONCA_REFRESH/migration-ca.key" \
    -out "$NONCA_REFRESH/migration-ca.crt" \
    -days 30 -sha256 -subj "/O=CHV/CN=not-a-migration-ca" \
    -addext "basicConstraints=critical,CA:FALSE" >/dev/null 2>&1
if nonca_out="$("${REPO_ROOT}/scripts/gen-multi-host-pki.sh" --refresh-leaves "$NONCA_REFRESH" "$CP_IP" "$CP_DNS" 2>&1)"; then
    FAIL "--refresh-leaves accepted a non-CA migration CA certificate"
else
    case "$nonca_out" in
        *"not a CA"*"rotate the whole PKI with --force"*)
            pass "--refresh-leaves refuses a non-CA migration CA pair with rotation guidance" ;;
        *)
            FAIL "non-CA migration CA refusal lacked rotation guidance: $nonca_out" ;;
    esac
    case "$nonca_out" in
        *"reusing existing migration CA"*)
            FAIL "non-CA migration CA refusal still claimed to reuse the CA" ;;
    esac
fi

# --refresh-leaves reissues only the CP leaves; the node CA (and therefore
# every enrolled node's trust) must be byte-identical, and the migration CA
# stays unchanged as well.
ca_before="$(cat "$PKI/node-ca.crt" "$PKI/cp-server-ca.crt" "$PKI/cp-client-ca.crt" "$PKI/migration-ca.crt" | sha256sum | awk '{print $1}')"
"${REPO_ROOT}/scripts/gen-multi-host-pki.sh" --refresh-leaves "$PKI" 192.168.122.99 "$CP_DNS" >/dev/null
ca_after="$(cat "$PKI/node-ca.crt" "$PKI/cp-server-ca.crt" "$PKI/cp-client-ca.crt" "$PKI/migration-ca.crt" | sha256sum | awk '{print $1}')"
[ "$ca_before" = "$ca_after" ] \
    && pass "--refresh-leaves keeps the CA set" \
    || FAIL "--refresh-leaves rotated a CA"
openssl x509 -in "$PKI/cp-server.crt" -noout -ext subjectAltName | grep -Fq "IP Address:192.168.122.99" \
    && pass "--refresh-leaves applies the new SAN" \
    || FAIL "--refresh-leaves did not apply the new SAN"

# Installer preflight: a missing leaf is reissued from the existing CA (safe);
# a changed address reloads the SAN; a missing CA fails closed.
ca_before="$(sha256sum "$PKI/node-ca.crt" | awk '{print $1}')"
rm -f "$PKI/cp-server.crt" "$PKI/cp-server.key"
if installer_ensure_multi_host_pki "$PKI" "$CP_IP" "$CP_DNS" >/dev/null 2>&1; then
    [ -s "$PKI/cp-server.crt" ] && [ -s "$PKI/cp-server.key" ] \
        && pass "installer reissues a missing CP leaf" \
        || FAIL "installer did not recreate a missing CP leaf"
else
    FAIL "installer refused/mishandled a missing CP leaf"
fi
ca_after="$(sha256sum "$PKI/node-ca.crt" | awk '{print $1}')"
[ "$ca_before" = "$ca_after" ] \
    && pass "leaf reissue keeps the node CA" \
    || FAIL "leaf reissue rotated the node CA"
openssl x509 -in "$PKI/cp-server.crt" -noout -ext subjectAltName | grep -Fq "IP Address:${CP_IP}" \
    && pass "installer restores the current CP SAN" \
    || FAIL "installer did not restore the current CP SAN"

# Installer preflight: a legacy PKI missing migration-ca gains that CA while
# preserving the existing node CA and leaf issuance.
INSTALLER_LEGACY="$TMP/installer-legacy"
cp -a "$PKI" "$INSTALLER_LEGACY"
rm -f "$INSTALLER_LEGACY/migration-ca.crt" "$INSTALLER_LEGACY/migration-ca.key"
legacy_node_before="$(sha256sum "$INSTALLER_LEGACY/node-ca.crt" | awk '{print $1}')"
if installer_ensure_multi_host_pki "$INSTALLER_LEGACY" "$CP_IP" "$CP_DNS" >/dev/null 2>&1; then
    legacy_node_after="$(sha256sum "$INSTALLER_LEGACY/node-ca.crt" | awk '{print $1}')"
    [ "$legacy_node_before" = "$legacy_node_after" ] \
        && pass "installer adds a missing migration CA without rotating the node CA" \
        || FAIL "installer rotated the node CA while adding migration CA"
    [ -s "$INSTALLER_LEGACY/migration-ca.crt" ] && [ -s "$INSTALLER_LEGACY/migration-ca.key" ] \
        && pass "installer generated the missing migration CA" \
        || FAIL "installer did not generate the migration CA"
else
    FAIL "installer refused to add a missing migration CA"
fi

# A rerun with a different management address must detect the stale SAN and
# reissue the leaf, not silently reuse an endpoint agents cannot verify.
ca_before="$(sha256sum "$PKI/node-ca.crt" | awk '{print $1}')"
if installer_ensure_multi_host_pki "$PKI" 192.168.122.77 >/dev/null 2>&1; then
    openssl x509 -in "$PKI/cp-server.crt" -noout -ext subjectAltName | grep -Fq "IP Address:192.168.122.77" \
        && pass "installer detects a stale SAN and reissues" \
        || FAIL "installer reused a stale SAN"
else
    FAIL "installer refused a stale-SAN refresh from the existing CAs"
fi
ca_after="$(sha256sum "$PKI/node-ca.crt" | awk '{print $1}')"
[ "$ca_before" = "$ca_after" ] \
    && pass "stale-SAN refresh keeps the node CA" \
    || FAIL "stale-SAN refresh rotated the node CA"

# A leaf whose key does not match its certificate is unusable; repair it from
# the existing CA rather than failing the control plane at startup.
openssl genrsa -out "$PKI/cp-client.key" 2048 2>/dev/null
if installer_ensure_multi_host_pki "$PKI" 192.168.122.77 >/dev/null 2>&1; then
    installer_cert_pub="$(openssl x509 -in "$PKI/cp-client.crt" -noout -pubkey \
        | openssl pkey -pubin -outform DER | sha256sum | awk '{print $1}')"
    installer_key_pub="$(openssl pkey -in "$PKI/cp-client.key" -pubout -outform DER \
        | sha256sum | awk '{print $1}')"
    [ "$installer_cert_pub" = "$installer_key_pub" ] \
        && pass "installer repairs a mismatched CP key" \
        || FAIL "installer kept a mismatched CP key"
else
    FAIL "installer refused to repair a mismatched CP key"
fi

BROKEN_PKI="$TMP/broken-pki"
mkdir -p "$BROKEN_PKI"
cp "$PKI/node-ca.crt" "$BROKEN_PKI/"
if installer_ensure_multi_host_pki "$BROKEN_PKI" "$CP_IP" >/dev/null 2>&1; then
    FAIL "installer accepted a PKI with missing CA files"
else
    pass "installer refuses an incomplete CA set instead of rotating it"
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
    '[migration]' \
    'migration-ca.crt' \
    'migration-ca.key' \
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

#!/bin/bash
# bootstrap-cert-identity.sh — executable coverage for the enrollment
# bootstrap certificate reuse predicates in scripts/install.sh and
# scripts/quick-install.sh (#895 review).
#
# The installers are curl-piped and deliberately self-contained, so the helper
# functions are duplicated there. This test extracts the real function bodies
# from both files and exercises them against freshly generated certificates:
#
#   - CN-only match is accepted (no SAN -> CN fallback)
#   - CN match with a wrong first DNS SAN is rejected (the control plane
#     prefers the first DNS SAN over CN)
#   - a later SAN match is rejected when an earlier DNS SAN names another node
#   - the pair predicate rejects a mismatched key, foreign CA, and expired cert
#
# Offline: needs only bash + openssl. Run directly or via
# tests/scripts/qual-harness-invariants.sh.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TMP="$(mktemp -d /tmp/chv-bootstrap-cert.XXXXXX)"
trap 'rm -rf "$TMP"' EXIT
rc=0

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    rc=1
}

pass() {
    printf 'ok: %s\n' "$*"
}

# Print one function definition, from its `name() {` line through the first
# column-0 closing brace. The installer functions are top-level and use no
# nested brace-only lines, so this is stable and keeps the test tied to the
# shipped implementations instead of a copy.
extract_function() {
    local script="$1" fn="$2"
    awk -v fn="$fn" '
        $0 ~ "^" fn "\\(\\)[[:space:]]*\\{" { in_fn = 1 }
        in_fn { print }
        in_fn && /^}/ { exit }
    ' "$script"
}

load_helpers() {
    local script="$1" fn
    for fn in \
        valid_node_id \
        agent_client_cert_effective_node_id \
        agent_client_cert_matches_node_id \
        agent_client_cert_pair_reusable; do
        extract_function "$script" "$fn"
    done
}

new_ca() {
    local dir="$1" name="$2"
    openssl genrsa -out "$dir/$name.key" 2048 2>/dev/null
    openssl req -x509 -new -nodes -key "$dir/$name.key" -sha256 -days 2 \
        -out "$dir/$name.crt" -subj "/O=CHV/CN=$name" 2>/dev/null
}

new_cert() {
    local dir="$1" name="$2" cn="$3" san="$4" days="${5:-2}"
    local ext="$dir/$name.ext"
    {
        printf 'basicConstraints=CA:FALSE\n'
        printf 'keyUsage=digitalSignature\n'
        printf 'extendedKeyUsage=clientAuth\n'
        [ -z "$san" ] || printf 'subjectAltName=%s\n' "$san"
    } > "$ext"
    openssl genrsa -out "$dir/$name.key" 2048 2>/dev/null
    openssl req -new -key "$dir/$name.key" -out "$dir/$name.csr" \
        -subj "/O=CHV/CN=$cn" 2>/dev/null
    openssl x509 -req -in "$dir/$name.csr" \
        -CA "$dir/ca.crt" -CAkey "$dir/ca.key" -CAcreateserial \
        -days "$days" -sha256 -extfile "$ext" -out "$dir/$name.crt" 2>/dev/null
    rm -f "$dir/$name.csr" "$ext"
}

expect_identity() {
    local description="$1" cert="$2" node_id="$3" expected="$4" actual
    if agent_client_cert_matches_node_id "$cert" "$node_id"; then
        actual=accept
    else
        actual=reject
    fi
    if [ "$actual" = "$expected" ]; then
        pass "$description ($actual)"
    else
        fail "$description: expected $expected, got $actual"
    fi
}

expect_valid_id() {
    local node_id="$1" expected="$2" actual
    if valid_node_id "$node_id"; then actual=accept; else actual=reject; fi
    if [ "$actual" = "$expected" ]; then
        pass "node id '${node_id}' ${actual}ed"
    else
        fail "node id '${node_id}': expected $expected, got $actual"
    fi
}

run_cases() {
    local label="$1"
    local dir="$TMP/$label" long_id
    mkdir -p "$dir"
    new_ca "$dir" ca
    mkdir -p "$dir/foreign"
    new_ca "$dir/foreign" ca

    new_cert "$dir" cn_only node-a ""
    new_cert "$dir" no_san node-c ""
    new_cert "$dir" wrong_first_san node-a "DNS:node-b"
    new_cert "$dir" multi_san node-a "DNS:node-b,DNS:node-a"
    new_cert "$dir" san_match node-a "DNS:node-a"
    new_cert "$dir" legacy chv-agent "DNS:chv-agent"
    new_cert "$dir" expired node-a "DNS:node-a" 0
    new_cert "$dir" wrong_key node-a "DNS:node-a"

    expect_identity "CN-only match accepted" "$dir/cn_only.crt" node-a accept
    expect_identity "no-SAN CN fallback accepted" "$dir/no_san.crt" node-c accept
    expect_identity "CN match plus wrong first DNS SAN rejected" \
        "$dir/wrong_first_san.crt" node-a reject
    expect_identity "multi-SAN later match rejected (first DNS SAN wins)" \
        "$dir/multi_san.crt" node-a reject
    expect_identity "matching DNS SAN accepted" "$dir/san_match.crt" node-a accept
    expect_identity "legacy CN=chv-agent/SAN=chv-agent rejected" \
        "$dir/legacy.crt" node-a reject
    expect_identity "wrong CN rejected" "$dir/cn_only.crt" node-b reject

    if agent_client_cert_pair_reusable \
        "$dir/san_match.crt" "$dir/san_match.key" "$dir/ca.crt" node-a; then
        pass "matching cert/key/CA pair is reusable"
    else
        fail "matching cert/key/CA pair was rejected"
    fi
    if agent_client_cert_pair_reusable \
        "$dir/san_match.crt" "$dir/wrong_key.key" "$dir/ca.crt" node-a; then
        fail "pair with a mismatched private key was reused"
    else
        pass "pair with a mismatched private key is re-minted"
    fi
    if agent_client_cert_pair_reusable \
        "$dir/san_match.crt" "$dir/san_match.key" "$dir/foreign/ca.crt" node-a; then
        fail "pair signed by a foreign CA was reused"
    else
        pass "pair signed by a foreign CA is re-minted"
    fi
    if agent_client_cert_pair_reusable \
        "$dir/expired.crt" "$dir/expired.key" "$dir/ca.crt" node-a; then
        fail "expired certificate was reused"
    else
        pass "expired certificate is re-minted"
    fi

    long_id="$(printf '%0254d' 0 | tr '0' 'a')"
    for id in node-a A node.a node_a uuid-1234; do
        expect_valid_id "$id" accept
    done
    for id in -node node- 'bad id' 'bad/id' "$long_id"; do
        expect_valid_id "$id" reject
    done
}

for script in "${REPO_ROOT}/scripts/install.sh" "${REPO_ROOT}/scripts/quick-install.sh"; do
    label="$(basename "$script" .sh)"
    helpers="$(load_helpers "$script")"
    if [ -z "$helpers" ]; then
        fail "${label}: could not extract bootstrap cert helpers"
        continue
    fi
    # shellcheck disable=SC1090,SC2086
    eval "$helpers"
    if ! declare -F agent_client_cert_pair_reusable >/dev/null; then
        fail "${label}: agent_client_cert_pair_reusable is not defined"
        continue
    fi
    printf '== %s ==\n' "$label"
    run_cases "$label"
done

# ---------------------------------------------------------------------------
# deploy.sh: enrollment evidence must be from this run
# ---------------------------------------------------------------------------
# Extract the real wait predicate and drive it with synthetic caches. A reused
# --test-dir must not let a previous run's identity/current or cache satisfy
# the enrollment wait.
deploy="${REPO_ROOT}/scripts/integration/qual/deploy.sh"
deploy_helper="$(extract_function "$deploy" enrolled_client_cert_path)"
if [ -z "$deploy_helper" ]; then
    fail "deploy.sh: could not extract enrolled_client_cert_path"
else
    # shellcheck disable=SC1090,SC2086
    eval "$deploy_helper"
    printf '== deploy.sh enrollment evidence ==\n'
    NODE_ID="qual-node-1"
    agent_dir="$TMP/deploy"
    mkdir -p "$agent_dir"
    new_ca "$agent_dir" ca
    new_cert "$agent_dir" node "$NODE_ID" "DNS:$NODE_ID"

    now_ms="$(date +%s%3N)"
    fresh_gen="g${now_ms}-deadbeefcafe"
    stale_gen="g$((now_ms - 60000))-deadbeefcafe"
    mkdir -p "$agent_dir/identity/$fresh_gen"
    cp "$agent_dir/node.crt" "$agent_dir/identity/$fresh_gen/client.crt"
    # shellcheck disable=SC2034  # consumed by the extracted deploy helper
    RUN_START_MS="$((now_ms - 1000))"

    write_cache() {
        printf '{"enrollment_complete":%s,"node_id":"%s","certificate_path":"%s"}\n' \
            "$1" "$2" "$3" > "$agent_dir/agent-cache.json"
    }
    point_current() {
        printf '%s\n' "$1" > "$agent_dir/identity/current"
    }
    expect_enrollment() {
        local description="$1" expected="$2" actual
        if enrolled_client_cert_path >/dev/null; then actual=accept; else actual=reject; fi
        if [ "$actual" = "$expected" ]; then
            pass "$description ($actual)"
        else
            fail "$description: expected $expected, got $actual"
        fi
    }

    fresh_cert="$agent_dir/identity/$fresh_gen/client.crt"
    point_current "$fresh_gen"
    write_cache true "$NODE_ID" "$fresh_cert"
    expect_enrollment "fresh complete enrollment accepted" accept

    point_current "$stale_gen"
    write_cache true "$NODE_ID" "$fresh_cert"
    expect_enrollment "stale identity/current generation rejected" reject

    point_current "$fresh_gen"
    write_cache false "$NODE_ID" "$fresh_cert"
    expect_enrollment "incomplete enrollment cache rejected" reject

    write_cache true other-node "$fresh_cert"
    expect_enrollment "cache for another node rejected" reject

    write_cache true "$NODE_ID" "$agent_dir/legacy-agent.crt"
    expect_enrollment "cache path outside the current generation falls back" accept
fi

exit "$rc"

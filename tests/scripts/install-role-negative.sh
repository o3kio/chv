#!/bin/bash
# cluster-1.0 E01: scripts/install.sh role selection and refusals.
#
# all-in-one stays the default. control-plane and node are real multi-host
# installs now, so the interesting cases are the fail-closed refusals: unknown
# roles, missing role inputs, and mixing a role with a flag only the other
# shape owns. CHV_INSTALL_ROLE_VALIDATE_ONLY=1 stops after validation, before
# any host mutation or root check, so every case is safe unprivileged.
#
# Usage: ./tests/scripts/install-role-negative.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
INSTALL="${REPO_ROOT}/scripts/install.sh"

failures=0
FAIL() {
    echo "FAIL: $*" >&2
    failures=$((failures + 1))
}

expect_refusal() {
    local needle="$1"
    shift
    local out status
    set +e
    out="$(bash "${INSTALL}" "$@" 2>&1)"
    status=$?
    set -e
    if [ "${status}" -ne 2 ]; then
        FAIL "'install.sh $*' exited ${status}, expected 2; output: ${out}"
        return
    fi
    case "${out}" in
        *"${needle}"*) ;;
        *) FAIL "'install.sh $*' did not mention '${needle}'; output: ${out}" ;;
    esac
}

expect_validation_ok() {
    local role="$1"
    shift
    local out status
    set +e
    out="$(CHV_INSTALL_ROLE_VALIDATE_ONLY=1 bash "${INSTALL}" "$@" 2>&1)"
    status=$?
    set -e
    if [ "${status}" -ne 0 ]; then
        FAIL "'install.sh $*' failed validation with ${status}; output: ${out}"
        return
    fi
    case "${out}" in
        "role-ok: ${role}") ;;
        *) FAIL "'install.sh $*' did not validate as ${role}; output: ${out}" ;;
    esac
}

# Unknown and malformed role values stay usage errors.
expect_refusal "invalid --role value" --role=galaxy
expect_refusal "requires a value" --role

# A node install needs its control-plane URL, id, bootstrap credential/token,
# CA certificates and endpoint. Each omission names the missing input.
expect_refusal "--control-plane-url" --role=node
expect_refusal "--node-id" --role=node --control-plane-url https://192.0.2.12:8443
expect_refusal "invalid --node-id" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id 'bad/id'
expect_refusal "https:// URL" --role=node \
    --control-plane-url http://192.0.2.12:8443 --node-id node-a
expect_refusal "--advertise-addr" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a
expect_refusal "unicast management address" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a --advertise-addr 127.0.0.1
expect_refusal "IP literal" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a --advertise-addr node-a.lab
expect_refusal "IP literal" --role=control-plane --control-plane-address not-an-ip
expect_refusal "non-loopback management address" --role=control-plane --control-plane-address 127.0.0.1
expect_refusal "DNS name" --role=control-plane --control-plane-address 192.0.2.12 --control-plane-dns 'bad dns'
expect_refusal "--grpc-bind must be an IP:port" --role=control-plane \
    --control-plane-address 192.0.2.12 --grpc-bind 192.0.2.12
expect_refusal "--agent-bind must be an IP:port" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a \
    --advertise-addr 192.0.2.11 --bootstrap-token deadbeef \
    --bootstrap-cert /nonexistent/c --bootstrap-key /nonexistent/k \
    --control-plane-ca-cert /nonexistent/ca --client-ca-cert /nonexistent/client-ca \
    --agent-bind not-a-bind
expect_refusal "not valid with --role=control-plane" --role=control-plane \
    --confirm-clean-pki

node_base=(
    --role=node
    --control-plane-url https://192.0.2.12:8443
    --node-id node-a
    --advertise-addr 192.0.2.11
    --bootstrap-cert /nonexistent/bootstrap-node-a.crt
    --bootstrap-key /nonexistent/bootstrap-node-a.key
    --control-plane-ca-cert /nonexistent/cp-server-ca.crt
    --client-ca-cert /nonexistent/cp-client-ca.crt
)
expect_refusal "bootstrap token" "${node_base[@]}"
expect_refusal "not valid with --role=node" "${node_base[@]}" --bootstrap-token deadbeef \
    --rotate-jwt-secret

# Missing CA/cert inputs are also explicit.
expect_refusal "--bootstrap-cert" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a \
    --advertise-addr 192.0.2.11 --bootstrap-token deadbeef \
    --bootstrap-key /nonexistent/k --control-plane-ca-cert /nonexistent/ca \
    --client-ca-cert /nonexistent/client-ca
expect_refusal "--control-plane-ca-cert" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a \
    --advertise-addr 192.0.2.11 --bootstrap-token deadbeef \
    --bootstrap-cert /nonexistent/c --bootstrap-key /nonexistent/k \
    --client-ca-cert /nonexistent/client-ca
expect_refusal "--client-ca-cert" --role=node \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a \
    --advertise-addr 192.0.2.11 --bootstrap-token deadbeef \
    --bootstrap-cert /nonexistent/c --bootstrap-key /nonexistent/k \
    --control-plane-ca-cert /nonexistent/ca

# Mixing shapes is refused, not silently downgraded.
expect_refusal "not valid with --role=control-plane" --role=control-plane --node-id node-a
expect_refusal "not valid with --role=node" "${node_base[@]}" --bootstrap-token deadbeef \
    --control-plane-address 192.0.2.12
expect_refusal "not valid with --role=node" "${node_base[@]}" --bootstrap-token deadbeef \
    --control-plane-dns chv-cp.lab
# All-in-one-only environment flags are refused for roles.
set +e
out="$(INSTALL_CHV_NO_SEED=1 CHV_INSTALL_ROLE_VALIDATE_ONLY=1 bash "${INSTALL}" \
    --role=node "${node_base[@]}" --bootstrap-token deadbeef 2>&1)"
status=$?
set -e
if [ "${status}" -ne 2 ] || [[ "${out}" != *"INSTALL_CHV_NO_SEED"* ]]; then
    FAIL "role=node with INSTALL_CHV_NO_SEED did not fail closed; status=${status} output=${out}"
fi
set +e
out="$(INSTALL_CHV_BRIDGE_IFACE=ens3 CHV_INSTALL_ROLE_VALIDATE_ONLY=1 bash "${INSTALL}" \
    --role=control-plane 2>&1)"
status=$?
set -e
if [ "${status}" -ne 2 ] || [[ "${out}" != *"INSTALL_CHV_BRIDGE_IFACE"* ]]; then
    FAIL "role=control-plane with a bridge override did not fail closed; status=${status} output=${out}"
fi

# Role options without a role are refused instead of being ignored.
expect_refusal "requires --role=control-plane or --role=node" --node-id node-a
expect_refusal "requires --role=control-plane or --role=node" \
    --control-plane-url https://192.0.2.12:8443

# Bad input is still a usage error.
expect_refusal "unknown argument" --bogus

# Positive parsing: shapes that satisfy every required input validate. No host
# mutation runs because CHV_INSTALL_ROLE_VALIDATE_ONLY=1 stops first.
expect_validation_ok control-plane --role=control-plane --control-plane-address 192.0.2.12
expect_validation_ok control-plane --role=controlplane --control-plane-address 192.0.2.12
expect_validation_ok node "${node_base[@]}" --bootstrap-token deadbeef
expect_validation_ok node "${node_base[@]}" --bootstrap-token-file /nonexistent/bootstrap.token

# The default (no arguments) stays all-in-one. Source the installer without
# running main; scripts/install.sh only parses arguments at source time.
default_role="$(
    set --
    # shellcheck source=/dev/null
    source "${INSTALL}" >/dev/null 2>&1
    printf '%s' "${INSTALL_CHV_ROLE}"
)"
case "${default_role}" in
    all-in-one) ;;
    *) FAIL "default role was '${default_role}', expected 'all-in-one'" ;;
esac

# A role re-run must refuse to tear down running VMs. Exercise the guard
# directly (sourcing does not run main) with a stub process list.
set +e
guard_out="$(
    set --
    # shellcheck source=/dev/null
    source "${INSTALL}" >/dev/null 2>&1
    INSTALL_CHV_ROLE=node
    INSTALL_CHV_WIPE=0
    list_chv_vmm_processes() { printf '123 cloud-hypervisor\n'; }
    role_reinstall_guard 2>&1
)"
guard_status=$?
set -e
if [ "${guard_status}" -ne 1 ] || [[ "${guard_out}" != *"CHV VMs are running"* ]]; then
    FAIL "role guard did not refuse running VMs; status=${guard_status} output=${guard_out}"
fi

# A parse-time-invalid CP address must fail before any teardown. A fake
# systemctl records the mutation that must not happen.
guard_tmp="$(mktemp -d)"
trap 'rm -rf "${guard_tmp}"' EXIT
cat > "${guard_tmp}/systemctl" <<'EOF'
#!/bin/sh
: > "${TEARDOWN_MARKER:?}"
EOF
chmod +x "${guard_tmp}/systemctl"
TEARDOWN_MARKER="${guard_tmp}/teardown" PATH="${guard_tmp}:${PATH}" \
    bash "${INSTALL}" --role=control-plane --control-plane-address not-an-ip \
    >/dev/null 2>&1 || true
[ ! -e "${guard_tmp}/teardown" ] \
    || FAIL "invalid CP address reached the destructive teardown path"

# A node install on a converted CP host must refuse while CP private keys are
# still readable by the agent, and delete them only with the explicit confirm.
conv="${guard_tmp}/convert"
mkdir -p "${conv}/pki" "${conv}/certs"
: > "${conv}/pki/node-ca.key"
: > "${conv}/certs/ca.key"
set +e
conv_out="$(
    set --
    # shellcheck source=/dev/null
    source "${INSTALL}" >/dev/null 2>&1
    CHV_CONFIG_DIR="$conv"
    INSTALL_CHV_WIPE=0
    INSTALL_CHV_CONFIRM_CLEAN_PKI=0
    refuse_control_plane_keys_on_node 2>&1
)"
conv_status=$?
set -e
if [ "${conv_status}" -ne 1 ] || [[ "${conv_out}" != *"control-plane/all-in-one private keys"* ]]; then
    FAIL "node conversion did not refuse CP private keys; status=${conv_status} output=${conv_out}"
fi
[ -e "${conv}/pki/node-ca.key" ] \
    || FAIL "node conversion deleted a CP key before confirmation"

(
    set --
    # shellcheck source=/dev/null
    source "${INSTALL}" >/dev/null 2>&1
    CHV_CONFIG_DIR="$conv"
    INSTALL_CHV_WIPE=0
    INSTALL_CHV_CONFIRM_CLEAN_PKI=1
    refuse_control_plane_keys_on_node
) >/dev/null 2>&1
[ ! -e "${conv}/pki/node-ca.key" ] && [ ! -e "${conv}/certs/ca.key" ] \
    || FAIL "node conversion did not delete CP keys after --confirm-clean-pki"

# #932: --wipe must not run until every role input has been validated. The
# installer supports sourcing (its BASH_SOURCE guard skips main), so run the
# real main() with wipe_deployment overridden to record entry and stop. That
# keeps production free of test-only early exits and never wipes the test host
# even if the ordering regresses.
prewipe="${guard_tmp}/prewipe"
mkdir -p "${prewipe}/bin" "${prewipe}/stage"
real_id="$(command -v id)"
cat > "${prewipe}/bin/id" <<EOF
#!/bin/sh
if [ "\$1" = "-u" ]; then printf '0\\n'; exit 0; fi
exec "${real_id}" "\$@"
EOF
chmod +x "${prewipe}/bin/id"

run_prewipe() {
    local marker="$1"
    shift
    (
        PATH="${prewipe}/bin:${PATH}"
        # shellcheck source=/dev/null
        source "${INSTALL}" "$@" >/dev/null 2>&1
        # The test is unprivileged; production stages under /run.
        # shellcheck disable=SC2034  # read by the sourced installer.
        CHV_ROLE_INSTALL_STAGE_ROOT="${prewipe}/stage"
        if [ "${PREWIPE_HIDE_OPENSSL:-0}" = "1" ]; then
            # Simulate a host without openssl so the ordering of token/JWT
            # input checks relative to the openssl prerequisite is provable.
            # shellcheck disable=SC2317  # invoked indirectly by main.
            cmd_exists() { [ "$1" != "openssl" ]; }
        fi
        # Override the destructive function after sourcing: record that it was
        # reached and stop before it can touch the host.
        # shellcheck disable=SC2317  # invoked indirectly by main.
        wipe_deployment() {
            printf 'wipe_deployment\n' >> "$marker"
            exit 0
        }
        main
    )
}

missing_cert_marker="${prewipe}/wipe-missing-cert"
set +e
missing_cert_out="$(run_prewipe "${missing_cert_marker}" \
    --role=node --wipe \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a \
    --advertise-addr 192.0.2.11 --bootstrap-token deadbeef \
    --bootstrap-cert "${prewipe}/does-not-exist.crt" \
    --bootstrap-key "${prewipe}/does-not-exist.key" \
    --control-plane-ca-cert "${prewipe}/does-not-exist-ca.crt" \
    --client-ca-cert "${prewipe}/does-not-exist-client-ca.crt" 2>&1)"
missing_cert_status=$?
set -e
if [ "${missing_cert_status}" -eq 0 ]; then
    FAIL "node --wipe with a missing bootstrap cert was accepted"
elif [[ "${missing_cert_out}" != *"required role input is missing or empty"* ]]; then
    FAIL "missing bootstrap cert did not report the refused input; output: ${missing_cert_out}"
fi
[ ! -e "${missing_cert_marker}" ] \
    || FAIL "missing bootstrap cert reached --wipe (destructive marker written)"

# Control-plane JWT inputs are also validated before the wipe. A short
# candidate, and --rotate-jwt-secret without a candidate, must fail before any
# teardown; valid JWT inputs must reach the (test-stubbed) wipe.
cp_short_marker="${prewipe}/wipe-cp-short-jwt"
set +e
cp_short_out="$(
    CHV_JWT_SECRET=short
    export CHV_JWT_SECRET
    run_prewipe "${cp_short_marker}" \
        --role=control-plane --wipe --control-plane-address 192.0.2.12 2>&1
)"
cp_short_status=$?
set -e
if [ "${cp_short_status}" -eq 0 ]; then
    FAIL "control-plane --wipe accepted a short JWT secret"
elif [[ "${cp_short_out}" != *"shorter than 32"* ]]; then
    FAIL "short control-plane JWT secret did not report the refused input; output: ${cp_short_out}"
fi
[ ! -e "${cp_short_marker}" ] \
    || FAIL "short control-plane JWT secret reached --wipe (destructive marker written)"

cp_rotate_marker="${prewipe}/wipe-cp-rotate-no-secret"
set +e
cp_rotate_out="$(
    unset CHV_JWT_SECRET
    run_prewipe "${cp_rotate_marker}" \
        --role=control-plane --wipe --control-plane-address 192.0.2.12 \
        --rotate-jwt-secret 2>&1
)"
cp_rotate_status=$?
set -e
if [ "${cp_rotate_status}" -eq 0 ]; then
    FAIL "control-plane --wipe accepted --rotate-jwt-secret without a candidate"
elif [[ "${cp_rotate_out}" != *"requires a new secret"* ]]; then
    FAIL "--rotate-jwt-secret without a candidate did not report the refused input; output: ${cp_rotate_out}"
fi
[ ! -e "${cp_rotate_marker}" ] \
    || FAIL "--rotate-jwt-secret without a candidate reached --wipe (destructive marker written)"

cp_valid_marker="${prewipe}/wipe-cp-valid-jwt"
set +e
cp_valid_out="$(
    CHV_JWT_SECRET=0123456789abcdef0123456789abcdef
    export CHV_JWT_SECRET
    run_prewipe "${cp_valid_marker}" \
        --role=control-plane --wipe --control-plane-address 192.0.2.12 2>&1
)"
cp_valid_status=$?
set -e
if [ "${cp_valid_status}" -ne 0 ]; then
    FAIL "valid control-plane JWT inputs did not reach the wipe marker; status=${cp_valid_status} output: ${cp_valid_out}"
fi
[ -e "${cp_valid_marker}" ] \
    || FAIL "valid control-plane JWT inputs never reached wipe_deployment; the marker assertion above is not meaningful"

# Token/JWT inputs must be named even when openssl is unavailable: the
# certificate-validation prerequisite comes after those input checks.
no_openssl="${prewipe}/no-openssl"
mkdir -p "${no_openssl}" "${no_openssl}/token-dir"
for f in cert key cp-ca client-ca; do
    printf 'placeholder\n' > "${no_openssl}/${f}"
done
printf 'deadbeef\n' > "${no_openssl}/token"
printf '%s\n' '0123456789abcdef0123456789abcdef' > "${no_openssl}/jwt"

no_openssl_token_marker="${prewipe}/wipe-no-openssl-token"
set +e
no_openssl_token_out="$(
    PREWIPE_HIDE_OPENSSL=1
    export PREWIPE_HIDE_OPENSSL
    run_prewipe "${no_openssl_token_marker}" \
        --role=node --wipe \
        --control-plane-url https://192.0.2.12:8443 --node-id node-a \
        --advertise-addr 192.0.2.11 \
        --bootstrap-token-file "${no_openssl}/token-dir" \
        --bootstrap-cert "${no_openssl}/cert" \
        --bootstrap-key "${no_openssl}/key" \
        --control-plane-ca-cert "${no_openssl}/cp-ca" \
        --client-ca-cert "${no_openssl}/client-ca" \
        --jwt-secret-file "${no_openssl}/jwt" 2>&1
)"
no_openssl_token_status=$?
set -e
if [ "${no_openssl_token_status}" -eq 0 ]; then
    FAIL "node --wipe without openssl accepted an unreadable token source"
elif [[ "${no_openssl_token_out}" != *"could not stage role input"* ]]; then
    FAIL "unreadable token source was not named without openssl; output: ${no_openssl_token_out}"
elif [[ "${no_openssl_token_out}" == *"openssl is required"* ]]; then
    FAIL "unreadable token source reported the openssl prerequisite instead; output: ${no_openssl_token_out}"
fi
[ ! -e "${no_openssl_token_marker}" ] \
    || FAIL "unreadable token source without openssl reached --wipe (destructive marker written)"

no_openssl_jwt_marker="${prewipe}/wipe-no-openssl-jwt"
set +e
no_openssl_jwt_out="$(
    CHV_JWT_SECRET=short
    export CHV_JWT_SECRET
    PREWIPE_HIDE_OPENSSL=1
    export PREWIPE_HIDE_OPENSSL
    run_prewipe "${no_openssl_jwt_marker}" \
        --role=node --wipe \
        --control-plane-url https://192.0.2.12:8443 --node-id node-a \
        --advertise-addr 192.0.2.11 \
        --bootstrap-token-file "${no_openssl}/token" \
        --bootstrap-cert "${no_openssl}/cert" \
        --bootstrap-key "${no_openssl}/key" \
        --control-plane-ca-cert "${no_openssl}/cp-ca" \
        --client-ca-cert "${no_openssl}/client-ca" 2>&1
)"
no_openssl_jwt_status=$?
set -e
if [ "${no_openssl_jwt_status}" -eq 0 ]; then
    FAIL "node --wipe without openssl accepted a short JWT secret"
elif [[ "${no_openssl_jwt_out}" != *"shorter than 32"* ]]; then
    FAIL "short JWT secret was not named without openssl; output: ${no_openssl_jwt_out}"
elif [[ "${no_openssl_jwt_out}" == *"openssl is required"* ]]; then
    FAIL "short JWT secret reported the openssl prerequisite instead; output: ${no_openssl_jwt_out}"
fi
[ ! -e "${no_openssl_jwt_marker}" ] \
    || FAIL "short JWT secret without openssl reached --wipe (destructive marker written)"

# A valid staged credential set is required to reach the bootstrap-token and
# JWT checks, so generate a throwaway identity. Then prove unreadable token,
# malformed PEM, and short JWT inputs are refused before --wipe, and that the
# same shape with valid inputs DOES reach the (test-stubbed) wipe. The positive
# control keeps the marker assertions above honest.
if command -v openssl >/dev/null 2>&1; then
    pki="${prewipe}/pki"
    mkdir -p "${pki}"
    openssl req -x509 -newkey rsa:2048 -nodes \
        -keyout "${pki}/ca.key" -out "${pki}/ca.crt" \
        -subj "/CN=chv-role-test-ca" -days 1 >/dev/null 2>&1
    openssl req -newkey rsa:2048 -nodes \
        -keyout "${pki}/bootstrap.key" -out "${pki}/bootstrap.csr" \
        -subj "/CN=node-a" >/dev/null 2>&1
    printf 'subjectAltName=DNS:node-a\nextendedKeyUsage=clientAuth\n' \
        > "${pki}/extensions.cnf"
    openssl x509 -req -in "${pki}/bootstrap.csr" \
        -CA "${pki}/ca.crt" -CAkey "${pki}/ca.key" -CAcreateserial \
        -out "${pki}/bootstrap.crt" -days 1 \
        -extfile "${pki}/extensions.cnf" >/dev/null 2>&1
    printf '%s\n' '0123456789abcdef0123456789abcdef' > "${pki}/jwt.secret"

    token_src="${pki}/unreadable.token"
    printf 'deadbeef\n' > "${token_src}"
    chmod 000 "${token_src}"
    if [ -r "${token_src}" ]; then
        # Running as root can read a 000 file; a directory is still an
        # unstgable token source and exercises the same refusal path.
        token_src="${pki}/token-is-a-directory"
        mkdir -p "${token_src}"
    fi

    unreadable_token_marker="${prewipe}/wipe-unreadable-token"
    set +e
    unreadable_token_out="$(run_prewipe "${unreadable_token_marker}" \
        --role=node --wipe \
        --control-plane-url https://192.0.2.12:8443 --node-id node-a \
        --advertise-addr 192.0.2.11 \
        --bootstrap-token-file "${token_src}" \
        --bootstrap-cert "${pki}/bootstrap.crt" \
        --bootstrap-key "${pki}/bootstrap.key" \
        --control-plane-ca-cert "${pki}/ca.crt" \
        --client-ca-cert "${pki}/ca.crt" \
        --jwt-secret-file "${pki}/jwt.secret" 2>&1)"
    unreadable_token_status=$?
    set -e
    if [ "${unreadable_token_status}" -eq 0 ]; then
        FAIL "node --wipe with an unreadable bootstrap token source was accepted"
    elif [[ "${unreadable_token_out}" != *"could not stage role input"* ]]; then
        FAIL "unreadable bootstrap token source did not report the refused input; output: ${unreadable_token_out}"
    fi
    [ ! -e "${unreadable_token_marker}" ] \
        || FAIL "unreadable bootstrap token source reached --wipe (destructive marker written)"

    printf 'deadbeef\n' > "${pki}/readable.token"
    printf 'not a PEM certificate\n' > "${pki}/malformed-ca.crt"
    malformed_cert_marker="${prewipe}/wipe-malformed-ca"
    set +e
    malformed_cert_out="$(run_prewipe "${malformed_cert_marker}" \
        --role=node --wipe \
        --control-plane-url https://192.0.2.12:8443 --node-id node-a \
        --advertise-addr 192.0.2.11 \
        --bootstrap-token-file "${pki}/readable.token" \
        --bootstrap-cert "${pki}/bootstrap.crt" \
        --bootstrap-key "${pki}/bootstrap.key" \
        --control-plane-ca-cert "${pki}/malformed-ca.crt" \
        --client-ca-cert "${pki}/ca.crt" \
        --jwt-secret-file "${pki}/jwt.secret" 2>&1)"
    malformed_cert_status=$?
    set -e
    if [ "${malformed_cert_status}" -eq 0 ]; then
        FAIL "node --wipe with a malformed control-plane CA was accepted"
    elif [[ "${malformed_cert_out}" != *"not a valid PEM certificate"* ]]; then
        FAIL "malformed control-plane CA did not report the refused input; output: ${malformed_cert_out}"
    fi
    [ ! -e "${malformed_cert_marker}" ] \
        || FAIL "malformed control-plane CA reached --wipe (destructive marker written)"

    node_short_jwt_marker="${prewipe}/wipe-node-short-jwt"
    set +e
    node_short_jwt_out="$(
        CHV_JWT_SECRET=short
        export CHV_JWT_SECRET
        run_prewipe "${node_short_jwt_marker}" \
            --role=node --wipe \
            --control-plane-url https://192.0.2.12:8443 --node-id node-a \
            --advertise-addr 192.0.2.11 \
            --bootstrap-token-file "${pki}/readable.token" \
            --bootstrap-cert "${pki}/bootstrap.crt" \
            --bootstrap-key "${pki}/bootstrap.key" \
            --control-plane-ca-cert "${pki}/ca.crt" \
            --client-ca-cert "${pki}/ca.crt" 2>&1
    )"
    node_short_jwt_status=$?
    set -e
    if [ "${node_short_jwt_status}" -eq 0 ]; then
        FAIL "node --wipe accepted a short JWT secret"
    elif [[ "${node_short_jwt_out}" != *"shorter than 32"* ]]; then
        FAIL "short node JWT secret did not report the refused input; output: ${node_short_jwt_out}"
    fi
    [ ! -e "${node_short_jwt_marker}" ] \
        || FAIL "short node JWT secret reached --wipe (destructive marker written)"

    control_marker="${prewipe}/wipe-valid-inputs"
    set +e
    control_out="$(run_prewipe "${control_marker}" \
        --role=node --wipe \
        --control-plane-url https://192.0.2.12:8443 --node-id node-a \
        --advertise-addr 192.0.2.11 \
        --bootstrap-token-file "${pki}/readable.token" \
        --bootstrap-cert "${pki}/bootstrap.crt" \
        --bootstrap-key "${pki}/bootstrap.key" \
        --control-plane-ca-cert "${pki}/ca.crt" \
        --client-ca-cert "${pki}/ca.crt" \
        --jwt-secret-file "${pki}/jwt.secret" 2>&1)"
    control_status=$?
    set -e
    if [ "${control_status}" -ne 0 ]; then
        FAIL "valid node inputs did not reach the wipe marker; status=${control_status} output: ${control_out}"
    fi
    [ -e "${control_marker}" ] \
        || FAIL "valid node inputs never reached wipe_deployment; the marker assertion above is not meaningful"
else
    echo "SKIP: openssl is not installed; node cert/token/JWT ordering cases need a bootstrap cert." >&2
fi

# A control-plane-only role install must provision the pinned firmware before
# starting the control plane: chv-controlplane registers that artifact's
# content identity for v1 boot admission. Without it, a clean role install
# leaves boot_firmware_artifacts empty, logs a startup warning, and fails every
# firmware VM create closed with BOOT_ARTIFACT_UNAVAILABLE (found by the #1396
# clean-baseline campaign). Exercise main() with network/service/destructive
# steps stubbed and assert the exact provisioning order.
cp_fw_case="${guard_tmp}/cp-firmware-provisioning"
mkdir -p "${cp_fw_case}"
cp_fw_marker="${cp_fw_case}/calls"
set +e
cp_fw_out="$(
    id() { if [ "$1" = "-u" ]; then printf '0\n'; else command id "$@"; fi; }
    # shellcheck source=/dev/null
    source "${INSTALL}" --role=control-plane --control-plane-address 192.0.2.12 >/dev/null 2>&1
    # shellcheck disable=SC2317  # invoked indirectly by main.
    preflight_control_plane_role() { printf 'preflight_control_plane_role\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    prepare_control_plane_role() { printf 'prepare_control_plane_role\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    install_dependencies() { printf 'install_dependencies\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    setup_user_and_dirs() { printf 'setup_user_and_dirs\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    resolve_version() { printf 'resolve_version\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    download_release() { printf 'download_release\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    prepare_role_reinstall() { printf 'prepare_role_reinstall\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    install_role_binaries() { printf 'install_role_binaries\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    copy_firmware() { printf 'copy_firmware\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    download_firmware() { printf 'download_firmware\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    install_control_plane_role() { printf 'install_control_plane_role\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    install_cloud_hypervisor() { printf 'install_cloud_hypervisor\n' >> "${cp_fw_marker}"; }
    # shellcheck disable=SC2317  # invoked indirectly by main.
    is_node_join_mode() { return 1; }
    main
)" 2>&1
cp_fw_status=$?
set -e
if [ "${cp_fw_status}" -ne 0 ]; then
    FAIL "control-plane role provisioning harness failed with ${cp_fw_status}; output: ${cp_fw_out}"
fi
cp_fw_prev=0
for cp_fw_step in setup_user_and_dirs copy_firmware download_firmware install_control_plane_role; do
    cp_fw_count="$(grep -cxF -- "${cp_fw_step}" "${cp_fw_marker}" 2>/dev/null || true)"
    if [ "${cp_fw_count}" -ne 1 ]; then
        FAIL "control-plane role flow did not invoke ${cp_fw_step} exactly once (count=${cp_fw_count}); calls: $(tr '\n' ' ' < "${cp_fw_marker}")"
        continue
    fi
    cp_fw_line="$(grep -nxF -- "${cp_fw_step}" "${cp_fw_marker}" | cut -d: -f1)"
    if [ "${cp_fw_line}" -le "${cp_fw_prev}" ]; then
        FAIL "control-plane role flow invoked ${cp_fw_step} out of order; calls: $(tr '\n' ' ' < "${cp_fw_marker}")"
    fi
    cp_fw_prev="${cp_fw_line}"
done
if grep -qxF 'install_cloud_hypervisor' "${cp_fw_marker}" 2>/dev/null; then
    FAIL "control-plane role unexpectedly invoked install_cloud_hypervisor"
fi

# ---------------------------------------------------------------------------
# Online join input contracts (#1350). Parse-only validation must never open a
# bundle or token path; join is a fresh-host-only mode mutually exclusive with
# legacy node credentials and --wipe.
# ---------------------------------------------------------------------------
ca_fp="$(printf 'a%.0s' {1..64})"
join_token_base=(
    --role=node
    --join-token-env CHV_JOIN_TOKEN
    --control-plane-url https://192.0.2.12:8443
    --ca-fingerprint "${ca_fp}"
    --node-id node-a
    --advertise-addr 192.0.2.11
)

expect_validation_ok node --role=node --join-bundle /nonexistent/chv-join-node-a.chvjoin
expect_validation_ok node --role=node --join-bundle /nonexistent/chv-join-node-a.chvjoin \
    --advertise-addr 192.0.2.11
expect_validation_ok node "${join_token_base[@]}"
expect_validation_ok node --role=node --join-token-stdin \
    --control-plane-url https://192.0.2.12:8443 --ca-fingerprint "${ca_fp}" \
    --node-id node-a --advertise-addr 192.0.2.11
expect_validation_ok node "${join_token_base[@]}" --agent-bind 127.0.0.1:9444

expect_refusal "requires --role=control-plane or --role=node" --join-bundle /tmp/x
expect_refusal "not valid with --role=control-plane" --role=control-plane \
    --control-plane-address 192.0.2.12 --join-bundle /tmp/x
expect_refusal "does not support --wipe" --role=node --wipe --join-bundle /tmp/x
expect_refusal "mutually exclusive with --join-token" --role=node --join-bundle /tmp/x \
    --join-token-env CHV_JOIN_TOKEN
expect_refusal "not valid with --join-bundle" --role=node --join-bundle /tmp/x --node-id node-a
expect_refusal "not valid with --join-bundle" --role=node --join-bundle /tmp/x \
    --control-plane-url https://192.0.2.12:8443
expect_refusal "mutually exclusive with --join-token" --role=node --join-bundle /tmp/x --join-token-stdin
expect_refusal "IP literal" --role=node --join-bundle /tmp/x --advertise-addr node-a.lab
expect_refusal "unicast management address" --role=node --join-bundle /tmp/x \
    --advertise-addr 127.0.0.1
expect_refusal "mutually exclusive with join mode" --role=node --join-bundle /tmp/x \
    --bootstrap-token deadbeef
expect_refusal "mutually exclusive with join mode" "${join_token_base[@]}" \
    --jwt-secret-file /nonexistent/jwt.secret
expect_refusal "not valid with join mode" "${join_token_base[@]}" --confirm-clean-pki
expect_refusal "exactly one of --join-token-env" --role=node \
    --control-plane-url https://192.0.2.12:8443 --ca-fingerprint "${ca_fp}" \
    --node-id node-a --advertise-addr 192.0.2.11
expect_refusal "exactly one of --join-token-env" "${join_token_base[@]}" \
    --join-token-file /tmp/token
expect_refusal "requires --control-plane-url" --role=node --join-token-env CHV_JOIN_TOKEN \
    --ca-fingerprint "${ca_fp}" --node-id node-a --advertise-addr 192.0.2.11
expect_refusal "requires --node-id" --role=node --join-token-env CHV_JOIN_TOKEN \
    --control-plane-url https://192.0.2.12:8443 --ca-fingerprint "${ca_fp}" \
    --advertise-addr 192.0.2.11
expect_refusal "invalid --node-id" --role=node --join-token-env CHV_JOIN_TOKEN \
    --control-plane-url https://192.0.2.12:8443 --ca-fingerprint "${ca_fp}" \
    --node-id 'bad/id' --advertise-addr 192.0.2.11
expect_refusal "https:// URL" --role=node --join-token-env CHV_JOIN_TOKEN \
    --control-plane-url http://192.0.2.12:8443 --ca-fingerprint "${ca_fp}" \
    --node-id node-a --advertise-addr 192.0.2.11
expect_refusal "requires --ca-fingerprint" --role=node --join-token-env CHV_JOIN_TOKEN \
    --control-plane-url https://192.0.2.12:8443 --node-id node-a --advertise-addr 192.0.2.11
expect_refusal "64-character SHA-256" --role=node --join-token-env CHV_JOIN_TOKEN \
    --control-plane-url https://192.0.2.12:8443 --ca-fingerprint abc --node-id node-a \
    --advertise-addr 192.0.2.11
expect_refusal "unicast management address" "${join_token_base[@]}" --advertise-addr 127.0.0.1
# Parse-only validation of a bundle path must not open the path: a directory
# with mode 000 (root cannot be blocked by mode, but unprivileged test can)
# and a nonexistent path both validate. The positive cases above already prove
# the nonexistent path works; check that no read was attempted under strace-
# free means by using a FIFO path that would block if opened.
fifo_path="${guard_tmp}/join-bundle.fifo"
mkfifo "${fifo_path}"
if ! timeout 5 env CHV_INSTALL_ROLE_VALIDATE_ONLY=1 bash "${INSTALL}" \
    --role=node --join-bundle "${fifo_path}" >/dev/null 2>&1; then
    FAIL "parse-only validation opened the join bundle path"
fi

# Fresh-host preflight refuses existing CHV config/state and active services
# before any mutation. Exercise the sourced helper directly.
fresh_case() {
    local label="$1" expect="$2" setup="$3"
    local case_root="${guard_tmp}/join-${label}"
    mkdir -p "${case_root}/etc" "${case_root}/data"
    local case_out case_status
    set +e
    case_out="$(
        set --
        # shellcheck source=/dev/null
        source "${INSTALL}" >/dev/null 2>&1
        CHV_CONFIG_DIR="${case_root}/etc"
        CHV_DATA_DIR="${case_root}/data"
        CHV_DB_PATH="${case_root}/data/controlplane.db"
        CHV_SYSTEMD_ETC_DIR="${case_root}/systemd-etc"
        CHV_SYSTEMD_VENDOR_DIR="${case_root}/systemd-vendor"
        CHV_SYSTEMD_LEGACY_LIB_DIR="${case_root}/lib-systemd"
        CHV_SYSTEMD_STATE_DIR="${case_root}/systemd-state"
        CHV_BIN_DIR="${case_root}/bin"
        systemctl() { return 1; }
        list_chv_runtime_processes() { :; }
        eval "${setup}"
        node_join_fresh_host_preflight 2>&1
    )"
    case_status=$?
    set -e
    if [ "${expect}" = "refuse" ]; then
        if [ "${case_status}" -eq 0 ] || [[ "${case_out}" != *"fresh host"* ]]; then
            FAIL "join preflight (${label}) did not refuse existing host; status=${case_status} output=${case_out}"
        fi
    elif [ "${case_status}" -ne 0 ]; then
        FAIL "join preflight (${label}) refused a fresh host; status=${case_status} output=${case_out}"
    fi
}
fresh_case clean allow :
fresh_case config refuse 'printf "node_id = \"x\"\n" > "${CHV_CONFIG_DIR}/agent.toml"'
fresh_case shared-secret refuse ': > "${CHV_CONFIG_DIR}/jwt_secret"'
fresh_case db refuse 'printf "x\n" > "${CHV_DB_PATH}"'
fresh_case identity refuse 'mkdir -p "${CHV_DATA_DIR}/agent/identity/g1"; : > "${CHV_DATA_DIR}/agent/identity/g1/client.crt"'
fresh_case service refuse 'systemctl() { [ "$1" = "is-active" ]; }'
fresh_case unit-file refuse 'mkdir -p "${CHV_SYSTEMD_ETC_DIR}"; : > "${CHV_SYSTEMD_ETC_DIR}/chv-agent.service"'
fresh_case vendor-unit-file refuse 'mkdir -p "${CHV_SYSTEMD_VENDOR_DIR}"; : > "${CHV_SYSTEMD_VENDOR_DIR}/chv-controlplane.service"'
fresh_case legacy-lib-unit-file refuse 'mkdir -p "${CHV_SYSTEMD_LEGACY_LIB_DIR}"; : > "${CHV_SYSTEMD_LEGACY_LIB_DIR}/chv-stord.service"'
fresh_case state-unit-file refuse 'mkdir -p "${CHV_SYSTEMD_STATE_DIR}"; : > "${CHV_SYSTEMD_STATE_DIR}/chv-agent.service"'
fresh_case binary refuse 'mkdir -p "${CHV_BIN_DIR}"; : > "${CHV_BIN_DIR}/chv-agent"'
fresh_case node-join-binary refuse 'mkdir -p "${CHV_BIN_DIR}"; : > "${CHV_BIN_DIR}/chv-node-join"'
fresh_case chvctl-binary refuse 'mkdir -p "${CHV_BIN_DIR}"; : > "${CHV_BIN_DIR}/chvctl"'

# The token helper is invoked with the environment variable NAME (never the
# token value), and public metadata is revalidated before use.
stage_case="${guard_tmp}/join-stage"
mkdir -p "${stage_case}/release/bin" "${stage_case}/run"
cat > "${stage_case}/release/bin/chv-node-join" <<'HELPER'
#!/bin/bash
set -euo pipefail
printf '%s\n' "$*" > "${JOIN_ARGV_LOG:?}"
mode="$1"; shift
out=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --out-dir) out="$2"; shift 2 ;;
        *) shift ;;
    esac
done
mkdir -p "$out"
printf 'node-a\n' > "$out/node_id"
printf 'https://192.0.2.12:8443\n' > "$out/control_plane_url"
printf '192.0.2.11\n' > "$out/advertise_addr"
printf '9443\n' > "$out/agent_grpc_port"
HELPER
chmod +x "${stage_case}/release/bin/chv-node-join"
token_value="chv_jtok_$(printf 'b%.0s' {1..64})"
set +e
stage_out="$(
    set --
    # shellcheck source=/dev/null
    source "${INSTALL}" >/dev/null 2>&1
    INSTALL_CHV_ROLE=node
    INSTALL_CHV_JOIN_BUNDLE=""
    INSTALL_CHV_JOIN_TOKEN_ENV=CHV_JOIN_TOKEN
    INSTALL_CHV_JOIN_TOKEN_FILE=""
    INSTALL_CHV_JOIN_TOKEN_STDIN=0
    INSTALL_CHV_CONTROL_PLANE_URL=https://192.0.2.12:8443
    INSTALL_CHV_CA_FINGERPRINT="${ca_fp}"
    INSTALL_CHV_NODE_ID=node-a
    INSTALL_CHV_ADVERTISE_ADDR=192.0.2.11
    INSTALL_CHV_AGENT_BIND=0.0.0.0:9443
    EXTRACT_DIR="${stage_case}/release"
    ROLE_STAGE_DIR="${stage_case}/run"
    JOIN_ARGV_LOG="${stage_case}/argv"
    export JOIN_ARGV_LOG
    CHV_JOIN_TOKEN="${token_value}"
    export CHV_JOIN_TOKEN
    stage_node_join_inputs 2>&1
)"
stage_status=$?
set -e
if [ "${stage_status}" -ne 0 ]; then
    FAIL "join token staging failed with fake helper; status=${stage_status} output=${stage_out}"
elif [ "$(cat "${stage_case}/argv")" = "" ]; then
    FAIL "fake join helper was not invoked"
elif grep -Fq "${token_value}" "${stage_case}/argv"; then
    FAIL "join token value was passed in helper argv"
elif [[ "$(cat "${stage_case}/argv")" != *"--token-env CHV_JOIN_TOKEN"* ]]; then
    FAIL "join helper did not receive --token-env NAME; argv=$(cat "${stage_case}/argv")"
elif [[ ! -s "${stage_case}/run/join/node_id" ]]; then
    FAIL "join staging did not preserve helper metadata"
fi

if [ "${failures}" -ne 0 ]; then
    echo "install role negative test FAILED (${failures} failure(s))." >&2
    exit 1
fi
echo "install role negative test passed."

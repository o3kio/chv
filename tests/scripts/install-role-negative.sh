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

if [ "${failures}" -ne 0 ]; then
    echo "install role negative test FAILED (${failures} failure(s))." >&2
    exit 1
fi
echo "install role negative test passed."

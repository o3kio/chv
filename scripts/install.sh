#!/bin/bash
# CHV All-in-One Installer
# Usage (requires bash — the installer uses `set -o pipefail`; dash/sh will not work):
#   curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh | sudo bash -s
#   curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh | sudo INSTALL_CHV_VERSION=0.3.0 bash -s
#   ./scripts/install.sh --wipe    # Full teardown before clean install
#   ./scripts/install.sh --fresh   # Alias for --wipe
#
# Environment variables:
#   INSTALL_CHV_VERSION         - Version to install (default: latest)
#   INSTALL_CHV_TARBALL_PATH    - Path to local release tarball (dev mode)
#   INSTALL_CHV_TARBALL_SHA256  - Expected sha256 of INSTALL_CHV_TARBALL_PATH.
#                                 Strongly recommended for local tarballs; when
#                                 unset the installer warns that the file is
#                                 unverified rather than calling it authentic.
#   CHV_RELEASE_GPG_PUBKEY      - ASCII-armored release signing public key.
#                                 When set (or INSTALL_CHV_GPG_PUBKEY_FILE),
#                                 the release checksum signature is required
#                                 and verified; missing/invalid signatures are
#                                 fatal. When unset, checksum integrity is
#                                 verified but the release is UNSIGNED and the
#                                 installer warns accordingly.
#   INSTALL_CHV_GPG_PUBKEY_FILE - Path to the ASCII-armored release signing
#                                 public key (alternative to CHV_RELEASE_GPG_PUBKEY).
#   INSTALL_CHV_BASE_IMAGE_SHA256 - Expected sha256 of the downloaded Ubuntu
#                                 noble base image. When unset, the mutable
#                                 noble/current image is fetched over TLS only
#                                 and the installer warns about that trust gap.
#   INSTALL_CHV_SKIP_DEPS       - Set to "1" to skip apt dependency installation
#   INSTALL_CHV_SKIP_CLOUD_HV   - Set to "1" to skip cloud-hypervisor download
#   INSTALL_CHV_ALLOW_VMM_MISMATCH - Set to "1" to keep host cloud-hypervisor /
#                                 ch-remote binaries whose major.minor differs
#                                 from the qualified pin (v53.0) instead of
#                                 replacing them with the pinned,
#                                 digest-verified static binaries. The
#                                 resulting install is OFF-PIN and UNQUALIFIED.
#   INSTALL_CHV_FIRMWARE_OVERRIDE - Explicit path to a local firmware image to
#                                 install instead of the pinned edk2 download.
#                                 Must be the regular file itself (no symlinks).
#                                 Once set, a missing/unreadable/non-regular
#                                 path is fatal; it never falls back to the pin.
#                                 The image is compared with the pin and recorded
#                                 in root-owned /etc/chv/firmware-provenance.json,
#                                 but custom firmware is UNQUALIFIED.
#                                 /root/CLOUDHV.fd is ignored unless this is set.
#   INSTALL_CHV_BRIDGE_IFACE    - Host interface to attach to bridge (default: ens19)
#   INSTALL_CHV_BRIDGE_NAME     - Bridge name (default: chvbr0)
#   INSTALL_CHV_BRIDGE_CIDR     - Bridge CIDR (default: 10.200.0.1/24)
#   INSTALL_CHV_NO_SEED         - Set to "1" to skip default network + test VM creation
#   INSTALL_CHV_NO_BRIDGE       - Set to "1" to skip the legacy host bridge/NAT
#                                 bootstrap (qualified networks are created via
#                                 the API and managed by chv-nwd as br-<id>
#                                 or br-<first8><hash> past 15 chars; the
#                                 pre-created chvbr0 is a dev convenience)
#   INSTALL_CHV_WIPE            - Set to "1" to wipe the previous deployment first,
#                                 including existing VMs and the control-plane database
#   INSTALL_CHV_ROLE            - Install role (see --role below). Default: all-in-one
#   INSTALL_CHV_PLAINTEXT_HTTP  - Set to "1" to explicitly opt out of the default
#                                 TLS Web UI/API edge and serve plaintext HTTP on
#                                 :80 instead. This disables TLS termination,
#                                 secure cookies, and HSTS, and is logged loudly.
#                                 Default: 0 (HTTPS on :443 with HTTP->HTTPS
#                                 redirect on :80).
#   INSTALL_CHV_TLS_CERT        - Path to an operator-supplied PEM certificate
#                                 chain for the Web UI/API edge (readable regular
#                                 file). Requires INSTALL_CHV_TLS_KEY. When unset,
#                                 install.sh generates a host-facing certificate
#                                 signed by the CHV CA (or self-signed on roles
#                                 without a local CA).
#   INSTALL_CHV_TLS_KEY         - Path to the matching PEM private key (readable
#                                 regular file, must not be world-readable).
#                                 Copied to /etc/chv/certs/edge.key with mode 0600;
#                                 key material is never logged.
#   CHV_NGINX_DIR               - nginx configuration root (default: /etc/nginx).
#                                 Primarily a sandbox/test override; changing it
#                                 on a real host diverges from the documented
#                                 paths and systemd units.

set -euo pipefail

# -----------------------------------------------------------------------------
# Configuration
# -----------------------------------------------------------------------------
INSTALL_CHV_VERSION="${INSTALL_CHV_VERSION:-latest}"
INSTALL_CHV_TARBALL_PATH="${INSTALL_CHV_TARBALL_PATH:-}"
INSTALL_CHV_TARBALL_SHA256="${INSTALL_CHV_TARBALL_SHA256:-}"
CHV_RELEASE_GPG_PUBKEY="${CHV_RELEASE_GPG_PUBKEY:-}"
INSTALL_CHV_GPG_PUBKEY_FILE="${INSTALL_CHV_GPG_PUBKEY_FILE:-}"
INSTALL_CHV_BASE_IMAGE_SHA256="${INSTALL_CHV_BASE_IMAGE_SHA256:-}"
INSTALL_CHV_SKIP_DEPS="${INSTALL_CHV_SKIP_DEPS:-0}"
INSTALL_CHV_SKIP_CLOUD_HV="${INSTALL_CHV_SKIP_CLOUD_HV:-0}"
INSTALL_CHV_FIRMWARE_OVERRIDE="${INSTALL_CHV_FIRMWARE_OVERRIDE:-}"
INSTALL_CHV_NO_SEED="${INSTALL_CHV_NO_SEED:-0}"
INSTALL_CHV_NO_BRIDGE="${INSTALL_CHV_NO_BRIDGE:-0}"
INSTALL_CHV_WIPE="${INSTALL_CHV_WIPE:-0}"
INSTALL_CHV_ROLE="${INSTALL_CHV_ROLE:-all-in-one}"
INSTALL_CHV_PLAINTEXT_HTTP="${INSTALL_CHV_PLAINTEXT_HTTP:-0}"
INSTALL_CHV_TLS_CERT="${INSTALL_CHV_TLS_CERT:-}"
INSTALL_CHV_TLS_KEY="${INSTALL_CHV_TLS_KEY:-}"

# cluster-1.0 E01 role-install inputs. Empty means "not supplied".
INSTALL_CHV_CONTROL_PLANE_URL="${INSTALL_CHV_CONTROL_PLANE_URL:-}"
INSTALL_CHV_NODE_ID="${INSTALL_CHV_NODE_ID:-}"
INSTALL_CHV_BOOTSTRAP_TOKEN="${INSTALL_CHV_BOOTSTRAP_TOKEN:-}"
INSTALL_CHV_BOOTSTRAP_TOKEN_FILE="${INSTALL_CHV_BOOTSTRAP_TOKEN_FILE:-}"
INSTALL_CHV_BOOTSTRAP_CERT="${INSTALL_CHV_BOOTSTRAP_CERT:-}"
INSTALL_CHV_BOOTSTRAP_KEY="${INSTALL_CHV_BOOTSTRAP_KEY:-}"
INSTALL_CHV_CONTROL_PLANE_CA_CERT="${INSTALL_CHV_CONTROL_PLANE_CA_CERT:-}"
INSTALL_CHV_CLIENT_CA_CERT="${INSTALL_CHV_CLIENT_CA_CERT:-}"
INSTALL_CHV_ADVERTISE_ADDR="${INSTALL_CHV_ADVERTISE_ADDR:-}"
INSTALL_CHV_CONTROL_PLANE_ADDRESS="${INSTALL_CHV_CONTROL_PLANE_ADDRESS:-}"
INSTALL_CHV_CONTROL_PLANE_DNS="${INSTALL_CHV_CONTROL_PLANE_DNS:-}"
INSTALL_CHV_GRPC_BIND="${INSTALL_CHV_GRPC_BIND:-0.0.0.0:8443}"
INSTALL_CHV_AGENT_BIND="${INSTALL_CHV_AGENT_BIND:-0.0.0.0:9443}"
INSTALL_CHV_GRPC_BIND_WAS_SET=0
INSTALL_CHV_AGENT_BIND_WAS_SET=0
INSTALL_CHV_JWT_SECRET_FILE="${INSTALL_CHV_JWT_SECRET_FILE:-}"
# Role re-run controls. A control-plane re-run reuses the existing shared
# secret unless the operator explicitly asks to rotate it; a node install on a
# host that still carries control-plane private keys refuses unless the operator
# confirms (or wipes) so an agent user cannot inherit control-plane authority.
INSTALL_CHV_ROTATE_JWT_SECRET="${INSTALL_CHV_ROTATE_JWT_SECRET:-0}"
INSTALL_CHV_CONFIRM_CLEAN_PKI="${INSTALL_CHV_CONFIRM_CLEAN_PKI:-0}"
# Online node join inputs (#1350). Join modes are fresh-host-only alternate
# node input contracts; they never reuse the legacy credential flags or the
# role reinstall path. `--agent-bind` and `--advertise-addr` (bundle mode) are
# the only safe overrides.
INSTALL_CHV_JOIN_BUNDLE="${INSTALL_CHV_JOIN_BUNDLE:-}"
INSTALL_CHV_JOIN_TOKEN_ENV="${INSTALL_CHV_JOIN_TOKEN_ENV:-}"
INSTALL_CHV_JOIN_TOKEN_FILE="${INSTALL_CHV_JOIN_TOKEN_FILE:-}"
INSTALL_CHV_JOIN_TOKEN_STDIN="${INSTALL_CHV_JOIN_TOKEN_STDIN:-0}"
INSTALL_CHV_CA_FINGERPRINT="${INSTALL_CHV_CA_FINGERPRINT:-}"

# Parse CLI flags
while [ "$#" -gt 0 ]; do
    case "$1" in
        --wipe|--fresh) INSTALL_CHV_WIPE="1" ;;
        --role)
            if [ "$#" -lt 2 ]; then
                echo "install.sh: --role requires a value (all-in-one|control-plane|node)" >&2
                exit 2
            fi
            INSTALL_CHV_ROLE="$2"
            shift
            ;;
        --role=*) INSTALL_CHV_ROLE="${1#--role=}" ;;
        --control-plane-url)
            INSTALL_CHV_CONTROL_PLANE_URL="${2:?--control-plane-url requires a value}"
            shift
            ;;
        --control-plane-url=*) INSTALL_CHV_CONTROL_PLANE_URL="${1#*=}" ;;
        --node-id)
            INSTALL_CHV_NODE_ID="${2:?--node-id requires a value}"
            shift
            ;;
        --node-id=*) INSTALL_CHV_NODE_ID="${1#*=}" ;;
        --bootstrap-token)
            INSTALL_CHV_BOOTSTRAP_TOKEN="${2:?--bootstrap-token requires a value}"
            shift
            ;;
        --bootstrap-token=*) INSTALL_CHV_BOOTSTRAP_TOKEN="${1#*=}" ;;
        --bootstrap-token-file)
            INSTALL_CHV_BOOTSTRAP_TOKEN_FILE="${2:?--bootstrap-token-file requires a value}"
            shift
            ;;
        --bootstrap-token-file=*) INSTALL_CHV_BOOTSTRAP_TOKEN_FILE="${1#*=}" ;;
        --bootstrap-cert)
            INSTALL_CHV_BOOTSTRAP_CERT="${2:?--bootstrap-cert requires a value}"
            shift
            ;;
        --bootstrap-cert=*) INSTALL_CHV_BOOTSTRAP_CERT="${1#*=}" ;;
        --bootstrap-key)
            INSTALL_CHV_BOOTSTRAP_KEY="${2:?--bootstrap-key requires a value}"
            shift
            ;;
        --bootstrap-key=*) INSTALL_CHV_BOOTSTRAP_KEY="${1#*=}" ;;
        --control-plane-ca-cert)
            INSTALL_CHV_CONTROL_PLANE_CA_CERT="${2:?--control-plane-ca-cert requires a value}"
            shift
            ;;
        --control-plane-ca-cert=*) INSTALL_CHV_CONTROL_PLANE_CA_CERT="${1#*=}" ;;
        --client-ca-cert)
            INSTALL_CHV_CLIENT_CA_CERT="${2:?--client-ca-cert requires a value}"
            shift
            ;;
        --client-ca-cert=*) INSTALL_CHV_CLIENT_CA_CERT="${1#*=}" ;;
        --advertise-addr)
            INSTALL_CHV_ADVERTISE_ADDR="${2:?--advertise-addr requires a value}"
            shift
            ;;
        --advertise-addr=*) INSTALL_CHV_ADVERTISE_ADDR="${1#*=}" ;;
        --control-plane-address)
            INSTALL_CHV_CONTROL_PLANE_ADDRESS="${2:?--control-plane-address requires a value}"
            shift
            ;;
        --control-plane-address=*) INSTALL_CHV_CONTROL_PLANE_ADDRESS="${1#*=}" ;;
        --control-plane-dns)
            INSTALL_CHV_CONTROL_PLANE_DNS="${2:?--control-plane-dns requires a value}"
            shift
            ;;
        --control-plane-dns=*) INSTALL_CHV_CONTROL_PLANE_DNS="${1#*=}" ;;
        --grpc-bind)
            INSTALL_CHV_GRPC_BIND="${2:?--grpc-bind requires a value}"
            INSTALL_CHV_GRPC_BIND_WAS_SET=1
            shift
            ;;
        --grpc-bind=*) INSTALL_CHV_GRPC_BIND="${1#*=}"; INSTALL_CHV_GRPC_BIND_WAS_SET=1 ;;
        --agent-bind)
            INSTALL_CHV_AGENT_BIND="${2:?--agent-bind requires a value}"
            INSTALL_CHV_AGENT_BIND_WAS_SET=1
            shift
            ;;
        --agent-bind=*) INSTALL_CHV_AGENT_BIND="${1#*=}"; INSTALL_CHV_AGENT_BIND_WAS_SET=1 ;;
        --jwt-secret-file)
            INSTALL_CHV_JWT_SECRET_FILE="${2:?--jwt-secret-file requires a value}"
            shift
            ;;
        --jwt-secret-file=*) INSTALL_CHV_JWT_SECRET_FILE="${1#*=}" ;;
        --rotate-jwt-secret) INSTALL_CHV_ROTATE_JWT_SECRET=1 ;;
        --confirm-clean-pki) INSTALL_CHV_CONFIRM_CLEAN_PKI=1 ;;
        --join-bundle)
            INSTALL_CHV_JOIN_BUNDLE="${2:?--join-bundle requires a value}"
            shift
            ;;
        --join-bundle=*) INSTALL_CHV_JOIN_BUNDLE="${1#*=}" ;;
        --join-token-env)
            INSTALL_CHV_JOIN_TOKEN_ENV="${2:?--join-token-env requires a value}"
            shift
            ;;
        --join-token-env=*) INSTALL_CHV_JOIN_TOKEN_ENV="${1#*=}" ;;
        --join-token-file)
            INSTALL_CHV_JOIN_TOKEN_FILE="${2:?--join-token-file requires a value}"
            shift
            ;;
        --join-token-file=*) INSTALL_CHV_JOIN_TOKEN_FILE="${1#*=}" ;;
        --join-token-stdin) INSTALL_CHV_JOIN_TOKEN_STDIN=1 ;;
        --ca-fingerprint)
            INSTALL_CHV_CA_FINGERPRINT="${2:?--ca-fingerprint requires a value}"
            shift
            ;;
        --ca-fingerprint=*) INSTALL_CHV_CA_FINGERPRINT="${1#*=}" ;;
        --)
            shift
            break
            ;;
        *)
            echo "install.sh: unknown argument: $1" >&2
            echo "usage: install.sh [--wipe|--fresh] [--role=all-in-one|control-plane|node] [role options]" >&2
            exit 2
            ;;
    esac
    shift
done

# ADR-029 P2.1 / cluster-1.0 E01: `--role` is a real installation shape.
# all-in-one remains the default and is byte-for-byte the qualified path below;
# control-plane and node write the multi-host trust-domain configuration
# described in docs/runbooks/multi-host-pki.md. Validation happens before any host
# mutation (and before the root check in main) so a bad role fails closed with
# exit 2 and no side effects.
case "$INSTALL_CHV_ROLE" in
    controlplane) INSTALL_CHV_ROLE="control-plane" ;;
esac

role_usage_error() {
    echo "install.sh: $*" >&2
    exit 2
}

# Parse-time network validation. These run before main() and before any host
# mutation, so a typo cannot stop a running deployment first.
is_ipv4_literal() {
    local ip="$1" octet
    local -a octets
    [[ "$ip" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || return 1
    IFS=. read -r -a octets <<< "$ip"
    for octet in "${octets[@]}"; do
        [ "$octet" -le 255 ] || return 1
    done
    return 0
}

is_ipv6_literal() {
    [[ "$1" == *:* && "$1" =~ ^[0-9A-Fa-f:.]+$ ]]
}

is_ip_literal() {
    is_ipv4_literal "$1" || is_ipv6_literal "$1"
}

is_dns_name() {
    local name="$1"
    [ -n "$name" ] && [ "${#name}" -le 253 ] \
        && [[ "$name" =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]]
}

is_bind_spec() {
    local spec="$1" host port
    [[ "$spec" == *:* ]] || return 1
    host="${spec%:*}"
    port="${spec##*:}"
    host="${host#[}"
    host="${host%]}"
    [ -n "$host" ] && is_ip_literal "$host" || return 1
    [[ "$port" =~ ^[0-9]+$ ]] && [ "$port" -ge 1 ] && [ "$port" -le 65535 ]
}

is_loopback_or_unspecified() {
    case "$1" in
        127.*|0.0.0.0|::1|::) return 0 ;;
        *) return 1 ;;
    esac
}

case "$INSTALL_CHV_ROLE" in
    all-in-one)
        for role_flag in \
            INSTALL_CHV_CONTROL_PLANE_URL INSTALL_CHV_NODE_ID \
            INSTALL_CHV_BOOTSTRAP_TOKEN INSTALL_CHV_BOOTSTRAP_TOKEN_FILE \
            INSTALL_CHV_BOOTSTRAP_CERT INSTALL_CHV_BOOTSTRAP_KEY \
            INSTALL_CHV_CONTROL_PLANE_CA_CERT INSTALL_CHV_CLIENT_CA_CERT \
            INSTALL_CHV_ADVERTISE_ADDR INSTALL_CHV_CONTROL_PLANE_ADDRESS \
            INSTALL_CHV_CONTROL_PLANE_DNS INSTALL_CHV_JWT_SECRET_FILE \
            INSTALL_CHV_JOIN_BUNDLE INSTALL_CHV_JOIN_TOKEN_ENV \
            INSTALL_CHV_JOIN_TOKEN_FILE INSTALL_CHV_CA_FINGERPRINT; do
            if [ -n "${!role_flag:-}" ]; then
                role_usage_error "role option ${role_flag} requires --role=control-plane or --role=node (all-in-one was selected)"
            fi
        done
        if [ "$INSTALL_CHV_JOIN_TOKEN_STDIN" = "1" ]; then
            role_usage_error "join options require --role=node (all-in-one was selected)"
        fi
        if [ "$INSTALL_CHV_GRPC_BIND_WAS_SET" = "1" ] || [ "$INSTALL_CHV_AGENT_BIND_WAS_SET" = "1" ]; then
            role_usage_error "--grpc-bind/--agent-bind require --role=control-plane or --role=node (all-in-one was selected)"
        fi
        if [ "$INSTALL_CHV_ROTATE_JWT_SECRET" = "1" ] || [ "$INSTALL_CHV_CONFIRM_CLEAN_PKI" = "1" ]; then
            role_usage_error "--rotate-jwt-secret/--confirm-clean-pki require a role install"
        fi
        ;;
    control-plane)
        for node_flag in \
            INSTALL_CHV_CONTROL_PLANE_URL INSTALL_CHV_NODE_ID \
            INSTALL_CHV_BOOTSTRAP_TOKEN INSTALL_CHV_BOOTSTRAP_TOKEN_FILE \
            INSTALL_CHV_BOOTSTRAP_CERT INSTALL_CHV_BOOTSTRAP_KEY \
            INSTALL_CHV_ADVERTISE_ADDR INSTALL_CHV_JWT_SECRET_FILE \
            INSTALL_CHV_JOIN_BUNDLE INSTALL_CHV_JOIN_TOKEN_ENV \
            INSTALL_CHV_JOIN_TOKEN_FILE INSTALL_CHV_CA_FINGERPRINT; do
            if [ -n "${!node_flag:-}" ]; then
                role_usage_error "node option ${node_flag} is not valid with --role=control-plane"
            fi
        done
        if [ "$INSTALL_CHV_JOIN_TOKEN_STDIN" = "1" ]; then
            role_usage_error "join options require --role=node (control-plane was selected)"
        fi
        if [ "$INSTALL_CHV_AGENT_BIND_WAS_SET" = "1" ]; then
            role_usage_error "--agent-bind is a node option and is not valid with --role=control-plane"
        fi
        if [ "$INSTALL_CHV_CONFIRM_CLEAN_PKI" = "1" ]; then
            role_usage_error "--confirm-clean-pki is a node option and is not valid with --role=control-plane"
        fi
        if [ -n "${INSTALL_CHV_CONTROL_PLANE_ADDRESS:-}" ]; then
            [ -n "${INSTALL_CHV_CONTROL_PLANE_ADDRESS// /}" ] \
                || role_usage_error "--control-plane-address must not be blank"
            is_ip_literal "$INSTALL_CHV_CONTROL_PLANE_ADDRESS" \
                || role_usage_error "--control-plane-address must be an IP literal (got '${INSTALL_CHV_CONTROL_PLANE_ADDRESS}')"
            is_loopback_or_unspecified "$INSTALL_CHV_CONTROL_PLANE_ADDRESS" \
                && role_usage_error "--control-plane-address must be a non-loopback management address (got '${INSTALL_CHV_CONTROL_PLANE_ADDRESS}')"
        fi
        if [ -n "${INSTALL_CHV_CONTROL_PLANE_DNS:-}" ]; then
            is_dns_name "$INSTALL_CHV_CONTROL_PLANE_DNS" \
                || role_usage_error "--control-plane-dns must be a DNS name (got '${INSTALL_CHV_CONTROL_PLANE_DNS}')"
        fi
        is_bind_spec "$INSTALL_CHV_GRPC_BIND" \
            || role_usage_error "--grpc-bind must be an IP:port socket address (got '${INSTALL_CHV_GRPC_BIND}')"
        ;;
    node)
        if [ "$INSTALL_CHV_GRPC_BIND_WAS_SET" = "1" ]; then
            role_usage_error "--grpc-bind is a control-plane option and is not valid with --role=node"
        fi
        if [ "$INSTALL_CHV_ROTATE_JWT_SECRET" = "1" ]; then
            role_usage_error "--rotate-jwt-secret is a control-plane option and is not valid with --role=node"
        fi
        for cp_flag in INSTALL_CHV_CONTROL_PLANE_ADDRESS INSTALL_CHV_CONTROL_PLANE_DNS; do
            if [ -n "${!cp_flag:-}" ]; then
                role_usage_error "control-plane option ${cp_flag} is not valid with --role=node"
            fi
        done

        join_bundle_set=0
        [ -n "$INSTALL_CHV_JOIN_BUNDLE" ] && join_bundle_set=1
        join_token_sources=0
        [ -n "$INSTALL_CHV_JOIN_TOKEN_ENV" ] && join_token_sources=$((join_token_sources + 1))
        [ -n "$INSTALL_CHV_JOIN_TOKEN_FILE" ] && join_token_sources=$((join_token_sources + 1))
        [ "$INSTALL_CHV_JOIN_TOKEN_STDIN" = "1" ] && join_token_sources=$((join_token_sources + 1))
        join_token_requested=0
        if [ "$join_token_sources" -gt 0 ] || [ -n "$INSTALL_CHV_CA_FINGERPRINT" ]; then
            join_token_requested=1
        fi
        if [ "$join_bundle_set" = "1" ] && [ "$join_token_requested" = "1" ]; then
            role_usage_error "--join-bundle is mutually exclusive with --join-token-env/--join-token-file/--join-token-stdin/--ca-fingerprint"
        fi

        if [ "$join_bundle_set" = "1" ] || [ "$join_token_requested" = "1" ]; then
            if [ "$INSTALL_CHV_WIPE" = "1" ]; then
                role_usage_error "join mode does not support --wipe/--fresh; it installs only onto a fresh host"
            fi
            if [ "$INSTALL_CHV_CONFIRM_CLEAN_PKI" = "1" ]; then
                role_usage_error "--confirm-clean-pki is not valid with join mode"
            fi
            for legacy_flag in \
                INSTALL_CHV_BOOTSTRAP_TOKEN INSTALL_CHV_BOOTSTRAP_TOKEN_FILE \
                INSTALL_CHV_BOOTSTRAP_CERT INSTALL_CHV_BOOTSTRAP_KEY \
                INSTALL_CHV_CONTROL_PLANE_CA_CERT INSTALL_CHV_CLIENT_CA_CERT \
                INSTALL_CHV_JWT_SECRET_FILE; do
                if [ -n "${!legacy_flag:-}" ]; then
                    role_usage_error "legacy node option ${legacy_flag} is mutually exclusive with join mode"
                fi
            done
            if [ -n "${CHV_BOOTSTRAP_TOKEN:-}" ] || [ -n "${CHV_JWT_SECRET:-}" ]; then
                role_usage_error "legacy node secrets (CHV_BOOTSTRAP_TOKEN/CHV_JWT_SECRET) are mutually exclusive with join mode"
            fi
            is_bind_spec "$INSTALL_CHV_AGENT_BIND" \
                || role_usage_error "--agent-bind must be an IP:port socket address (got '${INSTALL_CHV_AGENT_BIND}')"

            if [ "$join_bundle_set" = "1" ]; then
                for bundle_forbidden in \
                    INSTALL_CHV_CONTROL_PLANE_URL INSTALL_CHV_NODE_ID \
                    INSTALL_CHV_JOIN_TOKEN_ENV INSTALL_CHV_JOIN_TOKEN_FILE \
                    INSTALL_CHV_CA_FINGERPRINT; do
                    if [ -n "${!bundle_forbidden:-}" ]; then
                        role_usage_error "${bundle_forbidden} is not valid with --join-bundle (the bundle carries the node id and control-plane URL)"
                    fi
                done
                if [ "$INSTALL_CHV_JOIN_TOKEN_STDIN" = "1" ]; then
                    role_usage_error "--join-token-stdin is not valid with --join-bundle"
                fi
                if [ -n "$INSTALL_CHV_ADVERTISE_ADDR" ]; then
                    is_ip_literal "$INSTALL_CHV_ADVERTISE_ADDR" \
                        || role_usage_error "--advertise-addr must be an IP literal (got '${INSTALL_CHV_ADVERTISE_ADDR}')"
                    case "$INSTALL_CHV_ADVERTISE_ADDR" in
                        127.*|0.0.0.0|::1|::|fe80:*|ff*)
                            role_usage_error "--advertise-addr must be a unicast management address, not loopback/unspecified/link-local/multicast (got '${INSTALL_CHV_ADVERTISE_ADDR}')"
                            ;;
                    esac
                fi
            else
                if [ "$join_token_sources" -ne 1 ]; then
                    role_usage_error "--role=node token join requires exactly one of --join-token-env, --join-token-file, or --join-token-stdin"
                fi
                if [ -n "$INSTALL_CHV_JOIN_TOKEN_ENV" ] \
                    && [[ ! "$INSTALL_CHV_JOIN_TOKEN_ENV" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
                    role_usage_error "--join-token-env must be a shell environment variable name (got '${INSTALL_CHV_JOIN_TOKEN_ENV}')"
                fi
                [ -n "$INSTALL_CHV_CONTROL_PLANE_URL" ] \
                    || role_usage_error "--role=node token join requires --control-plane-url (the CP HTTPS endpoint, e.g. https://192.168.122.12:8443)"
                [ -n "$INSTALL_CHV_NODE_ID" ] \
                    || role_usage_error "--role=node token join requires --node-id"
                if [ "${#INSTALL_CHV_NODE_ID}" -gt 253 ] \
                    || [[ ! "$INSTALL_CHV_NODE_ID" =~ ^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$ ]]; then
                    role_usage_error "invalid --node-id '${INSTALL_CHV_NODE_ID}': expected 1-253 characters matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?"
                fi
                case "$INSTALL_CHV_CONTROL_PLANE_URL" in
                    https://?*) ;;
                    *) role_usage_error "--control-plane-url must be an https:// URL (got '${INSTALL_CHV_CONTROL_PLANE_URL}')" ;;
                esac
                [ -n "$INSTALL_CHV_ADVERTISE_ADDR" ] \
                    || role_usage_error "--role=node token join requires --advertise-addr (the unicast management address the control plane dials)"
                is_ip_literal "$INSTALL_CHV_ADVERTISE_ADDR" \
                    || role_usage_error "--advertise-addr must be an IP literal (got '${INSTALL_CHV_ADVERTISE_ADDR}')"
                case "$INSTALL_CHV_ADVERTISE_ADDR" in
                    127.*|0.0.0.0|::1|::|fe80:*|ff*)
                        role_usage_error "--advertise-addr must be a unicast management address, not loopback/unspecified/link-local/multicast (got '${INSTALL_CHV_ADVERTISE_ADDR}')"
                        ;;
                esac
                [ -n "$INSTALL_CHV_CA_FINGERPRINT" ] \
                    || role_usage_error "--role=node token join requires --ca-fingerprint (the CP server CA SHA-256 from chvctl node join-token create)"
                if [[ ! "$INSTALL_CHV_CA_FINGERPRINT" =~ ^[0-9A-Fa-f]{64}$ ]]; then
                    role_usage_error "--ca-fingerprint must be a 64-character SHA-256 hex digest"
                fi
            fi
        else
            [ -n "$INSTALL_CHV_CONTROL_PLANE_URL" ] \
                || role_usage_error "--role=node requires --control-plane-url (the CP HTTPS endpoint, e.g. https://192.168.122.12:8443)"
            [ -n "$INSTALL_CHV_NODE_ID" ] \
                || role_usage_error "--role=node requires --node-id"
            if [ "${#INSTALL_CHV_NODE_ID}" -gt 253 ] \
                || [[ ! "$INSTALL_CHV_NODE_ID" =~ ^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$ ]]; then
                role_usage_error "invalid --node-id '${INSTALL_CHV_NODE_ID}': expected 1-253 characters matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?"
            fi
            case "$INSTALL_CHV_CONTROL_PLANE_URL" in
                https://?*) ;;
                *) role_usage_error "--control-plane-url must be an https:// URL (got '${INSTALL_CHV_CONTROL_PLANE_URL}')" ;;
            esac
            [ -n "$INSTALL_CHV_ADVERTISE_ADDR" ] \
                || role_usage_error "--role=node requires --advertise-addr (the unicast management address the control plane dials)"
            is_ip_literal "$INSTALL_CHV_ADVERTISE_ADDR" \
                || role_usage_error "--advertise-addr must be an IP literal (got '${INSTALL_CHV_ADVERTISE_ADDR}')"
            case "$INSTALL_CHV_ADVERTISE_ADDR" in
                127.*|0.0.0.0|::1|::|fe80:*|ff*)
                    role_usage_error "--advertise-addr must be a unicast management address, not loopback/unspecified/link-local/multicast (got '${INSTALL_CHV_ADVERTISE_ADDR}')"
                    ;;
            esac
            is_bind_spec "$INSTALL_CHV_AGENT_BIND" \
                || role_usage_error "--agent-bind must be an IP:port socket address (got '${INSTALL_CHV_AGENT_BIND}')"
            if [ -z "$INSTALL_CHV_BOOTSTRAP_TOKEN" ] \
                && [ -z "$INSTALL_CHV_BOOTSTRAP_TOKEN_FILE" ] \
                && [ -z "${CHV_BOOTSTRAP_TOKEN:-}" ]; then
                role_usage_error "--role=node requires a bootstrap token (--bootstrap-token, --bootstrap-token-file, or CHV_BOOTSTRAP_TOKEN)"
            fi
            [ -n "$INSTALL_CHV_BOOTSTRAP_CERT" ] \
                || role_usage_error "--role=node requires --bootstrap-cert (minted on the control plane by scripts/mint-node-bootstrap.sh)"
            [ -n "$INSTALL_CHV_BOOTSTRAP_KEY" ] \
                || role_usage_error "--role=node requires --bootstrap-key"
            [ -n "$INSTALL_CHV_CONTROL_PLANE_CA_CERT" ] \
                || role_usage_error "--role=node requires --control-plane-ca-cert (cp-server-ca.crt from the control plane)"
            [ -n "$INSTALL_CHV_CLIENT_CA_CERT" ] \
                || role_usage_error "--role=node requires --client-ca-cert (cp-client-ca.crt from the control plane)"
        fi
        ;;
    *)
        role_usage_error "invalid --role value: ${INSTALL_CHV_ROLE} (expected all-in-one, control-plane, or node)"
        ;;
esac

# The bridge/default-network flags configure the all-in-one dev topology. A
# role install must never silently mix them in.
if [ "$INSTALL_CHV_ROLE" != "all-in-one" ]; then
    if [ "${INSTALL_CHV_NO_SEED:-0}" = "1" ]; then
        role_usage_error "INSTALL_CHV_NO_SEED is an all-in-one option and is not valid with --role=$INSTALL_CHV_ROLE"
    fi
    if [ "${INSTALL_CHV_NO_BRIDGE:-0}" = "1" ]; then
        role_usage_error "INSTALL_CHV_NO_BRIDGE is an all-in-one option and is not valid with --role=$INSTALL_CHV_ROLE"
    fi
    for bridge_var in INSTALL_CHV_BRIDGE_IFACE INSTALL_CHV_BRIDGE_NAME INSTALL_CHV_BRIDGE_CIDR; do
        if [ -n "${!bridge_var:-}" ]; then
            role_usage_error "${bridge_var} is an all-in-one option and is not valid with --role=$INSTALL_CHV_ROLE"
        fi
    done
fi

# Test hook: validate the role/flag combination and exit before any host
# mutation or root check. tests/scripts/install-role-negative.sh uses this to
# prove a role install parses without running it. This is parse-only: it must
# not read role input files, because those tests pass literal paths that need
# not exist. Normal installs validate and stage the files at the top of main()
# before wipe_deployment (#932).
if [ "${CHV_INSTALL_ROLE_VALIDATE_ONLY:-0}" = "1" ]; then
    printf 'role-ok: %s\n' "$INSTALL_CHV_ROLE"
    exit 0
fi

# Network defaults
INSTALL_CHV_BRIDGE_IFACE="${INSTALL_CHV_BRIDGE_IFACE:-ens19}"
INSTALL_CHV_BRIDGE_NAME="${INSTALL_CHV_BRIDGE_NAME:-chvbr0}"
INSTALL_CHV_BRIDGE_CIDR="${INSTALL_CHV_BRIDGE_CIDR:-10.200.0.1/24}"

CHV_USER="chv"
CHV_CONFIG_DIR="/etc/chv"
CHV_DATA_DIR="/var/lib/chv"
CHV_LOG_DIR="/var/log/chv"
CHV_RUN_DIR="/run/chv"
CHV_UI_DIR="/opt/chv/ui"
CHV_MIGRATIONS_DIR="/usr/local/share/chv/migrations"
CHV_MONITORING_MIGRATIONS_DIR="/usr/local/share/chv/monitoring-migrations"
CHV_DB_PATH="${CHV_DATA_DIR}/controlplane.db"
# Host configuration root for files CHV itself creates. Env-overridable so
# sandbox tests can redirect them; on a real host the default is /etc.
CHV_HOST_ETC="${CHV_HOST_ETC:-/etc}"
# Installed CHV binary directory. Env-overridable for sandbox tests; on a real
# host the default is /usr/bin.
CHV_BIN_DIR="${CHV_BIN_DIR:-/usr/bin}"
# Systemd vendor/tmpfiles locations are overridable so installer tests can
# exercise the real unit-install path without touching the host.
CHV_TMPFILES_DIR="${CHV_TMPFILES_DIR:-/usr/lib/tmpfiles.d}"
# nginx configuration root is overridable for the same sandbox test seam.
CHV_NGINX_DIR="${CHV_NGINX_DIR:-/etc/nginx}"

GITHUB_REPO="${GITHUB_REPO:-o3kio/chv}"

# Populated later
EXTRACT_DIR=""
CLEANUP_TMPDIR=""
RELEASE_GPG_HOME=""
JWT_SECRET=""
BOOTSTRAP_TOKEN=""
CHV_NODE_ID=""
# Populated by the role preflight before any teardown.
CP_ADDRESS=""
ROLE_STAGE_DIR=""
NODE_BOOTSTRAP_CERT_STAGED=""
NODE_BOOTSTRAP_KEY_STAGED=""
NODE_BOOTSTRAP_TOKEN_STAGED=""
NODE_CP_CA_STAGED=""
NODE_CLIENT_CA_STAGED=""
# Populated only by join-mode preflight/staging.
JOIN_MODE_KIND=""
JOIN_STAGE_DIR=""
JOIN_NODE_ID=""
JOIN_CONTROL_PLANE_URL=""
JOIN_ADVERTISE_ADDR=""
JOIN_AGENT_GRPC_PORT=""
JOIN_IDENTITY_GENERATION=""
ROLE_RELEASE_PREPARED=0
# Set only when this run temporarily clears the bootstrap admin's
# must_change_password flag. cleanup() must not mutate an existing deployment
# when a re-run refuses at the persistent-data guard.
ADMIN_FLAG_MANAGED=0

# -----------------------------------------------------------------------------
# Helpers
# -----------------------------------------------------------------------------
info() { echo "[INFO] $*"; }
warn() { echo "[WARN] $*" >&2; }
fatal() { echo "[ERROR] $*" >&2; exit 1; }
cmd_exists() { command -v "$1" &>/dev/null; }

## Print the sha256 of an already-open descriptor. /proc/self/fd/N is a
## fixed-shape pathname, so sha256sum cannot escape or backslash-prefix it.
sha256_fd() {
    local fd="$1" digest
    if ! digest=$(sha256sum "/proc/self/fd/$fd" 2>/dev/null); then
        return 1
    fi
    digest="${digest%% *}"
    [ -n "$digest" ] || return 1
    printf '%s' "$digest"
}

## Print the sha256 of a regular file by opening it once and hashing the held
## descriptor. Never parse a path-derived sha256sum line: GNU sha256sum
## prefixes a backslash and escapes backslash/newline in the filename, which
## would corrupt the first field of its normal output.
sha256_file() {
    local path="$1" fd digest
    if ! exec {fd}<"$path"; then
        return 1
    fi
    if ! digest=$(sha256_fd "$fd"); then
        exec {fd}<&-
        return 1
    fi
    exec {fd}<&-
    printf '%s' "$digest"
}

## Set TRUSTED_DIR_ERROR to an actionable reason and return 1 when $1 is not a
## real directory owned by the installer's effective user with no group/other
## write bits. main() refuses non-root invocations, so in production the owner
## must be root; sourcing tests run as their own uid against sandbox dirs.
## This never changes ownership or mode: an insecure directory fails closed
## instead of being silently "fixed".
TRUSTED_DIR_ERROR=""
trusted_install_dir_error() {
    local dir="$1" owner mode euid
    TRUSTED_DIR_ERROR=""
    if [ -L "$dir" ] || [ ! -d "$dir" ]; then
        TRUSTED_DIR_ERROR="${dir} is not a real directory"
        return 1
    fi
    if ! owner=$(stat -c '%u' -- "$dir" 2>/dev/null); then
        TRUSTED_DIR_ERROR="cannot inspect the owner of ${dir}"
        return 1
    fi
    if ! mode=$(stat -c '%a' -- "$dir" 2>/dev/null); then
        TRUSTED_DIR_ERROR="cannot inspect the mode of ${dir}"
        return 1
    fi
    euid="$(id -u)"
    if [ "$owner" != "$euid" ]; then
        TRUSTED_DIR_ERROR="${dir} is owned by uid ${owner}, not the installer (uid ${euid}); fix it with: chown root:root ${dir} && chmod 0755 ${dir}"
        return 1
    fi
    if (( (8#$mode & 8#022) != 0 )); then
        TRUSTED_DIR_ERROR="${dir} is group/other-writable (mode ${mode}); fix it with: chown root:root ${dir} && chmod 0755 ${dir}"
        return 1
    fi
    return 0
}

# Run sqlite3 as the CHV service user for every write to the live WAL
# database. The controlplane owns the database as ${CHV_USER}; a root-run
# sqlite3 leaves root-owned -wal/-shm files behind and the service then fails
# on them (issue #669). sudo -u is the historical idiom here; runuser covers
# minimal hosts without sudo.
chv_sqlite() {
    if cmd_exists sudo; then
        sudo -u "$CHV_USER" sqlite3 "$@"
    else
        runuser -u "$CHV_USER" -- sqlite3 "$@"
    fi
}

# Run sqlite3 against the control-plane database with chv-controlplane
# stopped, then bring the service back up.
#
# The sqlite3 CLI checkpoints and unlinks controlplane.db-wal/-shm when it is
# the last connection to close. When the control plane is already running,
# its pooled connections keep using the now-unlinked WAL inode: every write
# the API acknowledges after that point is lost when the process exits. That
# is exactly the v0.3.0/v0.4.0-rc.2 clean-install defect where a first-login
# password rotation and a created user vanished on the next restart.
#
# A second writer is only safe while the service is not running. Restarting
# afterwards reopens the database on the current path, so subsequent API
# writes land in a live WAL again.
chv_sqlite_offline() {
    local was_active=0 rc=0 attempt=1
    if systemctl is-active --quiet chv-controlplane 2>/dev/null; then
        was_active=1
        if ! systemctl stop chv-controlplane >/dev/null 2>&1; then
            warn "Failed to stop chv-controlplane before an offline database write."
            return 1
        fi
    fi

    chv_sqlite "$@" || rc=$?

    if [ "$was_active" -eq 1 ]; then
        if ! systemctl start chv-controlplane >/dev/null 2>&1; then
            warn "Failed to restart chv-controlplane after an offline database write."
            rc=1
        elif cmd_exists curl; then
            while [ $attempt -le 30 ]; do
                curl -sf "http://127.0.0.1:8080/health" &>/dev/null && break
                sleep 1
                ((attempt++))
            done
            if [ $attempt -gt 30 ]; then
                warn "chv-controlplane did not become healthy after an offline database write."
                rc=1
            fi
        fi
    fi

    return "$rc"
}

# Repair and then verify ownership of the control-plane DB and its WAL
# sidecars. Any root-owned sidecar left by an earlier tool is fixed here;
# a file that still is not owned by the service user is a hard error, never a
# silently accepted data-integrity risk.
ensure_chv_db_ownership() {
    local db_file owner
    for db_file in "$CHV_DB_PATH" "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm"; do
        [ -e "$db_file" ] || continue
        chown "$CHV_USER:$CHV_USER" "$db_file" 2>/dev/null || true
        owner="$(stat -c '%U' "$db_file" 2>/dev/null || echo unknown)"
        if [ "$owner" != "$CHV_USER" ]; then
            fatal "Database file ${db_file} is owned by '${owner}', not '${CHV_USER}'; refusing to continue with a root-owned SQLite WAL artifact."
        fi
    done
}

list_chv_processes() {
    ps -eo pid=,comm=,args= | awk '
        $2 == "chv-agent" ||
        $2 == "chv-stord" ||
        $2 == "chv-nwd" ||
        $2 == "chv-controlplane" ||
        $2 == "chv-controlplan" {
            print
        }
    '
}

list_chv_dnsmasq_processes() {
    ps -eo pid=,comm=,args= | awk '
        $2 == "dnsmasq" && $0 ~ /\/run\/chv\/nwd\/dnsmasq-/ {
            print
        }
    '
}

# VMMs are children of chv-agent but outlive it by design (the unit uses
# KillMode=process so a restart adopts them instead of killing them). An
# uninstall is not a restart: the agent is going away for good, so any
# surviving CHV-owned cloud-hypervisor must be stopped too, or the removal
# leaves orphaned guests, tap interfaces and nftables state behind. Match
# the truncated comm (TASK_COMM_LEN) plus the CHV VM api-socket path so an
# unrelated cloud-hypervisor on the host is never signalled. The path is the
# chv-config state-dir default (/var/lib/chv/agent/vms/); a custom
# CHV_DATA_DIR would need this matcher updated in lockstep.
list_chv_vmm_processes() {
    ps -eo pid=,comm=,args= | awk '
        ($2 == "cloud-hyperviso" || $2 == "cloud-hypervisor") &&
        $0 ~ /\/var\/lib\/chv\/agent\/vms\// {
            print
        }
    '
}

list_chv_runtime_processes() {
    list_chv_processes
    list_chv_dnsmasq_processes
    list_chv_vmm_processes
}

list_chv_socket_listeners() {
    if cmd_exists ss; then
        ss -xlpn | awk '/\/run\/chv\/(agent|stord|nwd)\/api\.sock/ { print }'
    fi
}

wait_for_chv_process_exit() {
    local attempt
    for attempt in {1..10}; do
        if [ -z "$(list_chv_runtime_processes)" ]; then
            return 0
        fi
        sleep 1
    done
    return 1
}

remove_running_chv_vmms() {
    local pids attempt
    mapfile -t pids < <(list_chv_vmm_processes | awk '{print $1}' | sort -u)
    if [ "${#pids[@]}" -eq 0 ]; then
        return 0
    fi

    warn "Terminating leftover CHV VM processes: ${pids[*]}"
    kill -TERM "${pids[@]}" 2>/dev/null || true
    for attempt in {1..10}; do
        if [ -z "$(list_chv_vmm_processes)" ]; then
            return 0
        fi
        sleep 1
    done
    mapfile -t pids < <(list_chv_vmm_processes | awk '{print $1}' | sort -u)
    if [ "${#pids[@]}" -gt 0 ]; then
        warn "Forcing leftover CHV VM processes to exit: ${pids[*]}"
        kill -KILL "${pids[@]}" 2>/dev/null || true
    fi
}

remove_running_chv_processes() {
    local pids
    mapfile -t pids < <(list_chv_runtime_processes | awk '{print $1}' | sort -u)
    if [ "${#pids[@]}" -eq 0 ]; then
        info "No CHV runtime processes remain."
        return 0
    fi

    warn "Terminating leftover CHV runtime processes: ${pids[*]}"
    kill -TERM "${pids[@]}" 2>/dev/null || true
    if ! wait_for_chv_process_exit; then
        mapfile -t pids < <(list_chv_runtime_processes | awk '{print $1}' | sort -u)
        if [ "${#pids[@]}" -gt 0 ]; then
            warn "Forcing leftover CHV runtime processes to exit: ${pids[*]}"
            kill -KILL "${pids[@]}" 2>/dev/null || true
        fi
    fi
}

# CHV-owned host network state does not live under /var/lib/chv: nwd
# materializes a bridge, a netns and an nft table per network (plus tap
# slaves). Package removal, purge, and a wipe never ask nwd to tear those down,
# so without this they outlive even the documented complete-removal procedure
# (field-plan section 6.9: network residue that survives documented cleanup is
# blocker-class). Derive the network ids from the deployment database while it
# is still readable AND from the CHV-owned nft tables / netns names, so a
# network whose DB row was already lost is still cleaned. Best-effort: removal
# must not fail because a tool is missing or one step finds nothing.
chv_bridge_name_for_network() {
    local id="$1"
    if [ "$id" = "default" ]; then
        printf 'chvbr0'
        return 0
    fi
    local candidate="br-${id}"
    if [ "${#candidate}" -le 15 ]; then
        printf '%s' "$candidate"
        return 0
    fi
    # Same FNV-1a name as chv_common::bridge_name_for_network: the kernel
    # device name is capped at 15 chars, so long ids keep an 8-char prefix and
    # a 4-hex hash.
    local h=$((0x811c9dc5)) prefix="${id:0:8}" i=0 b
    while [ "$i" -lt "${#id}" ]; do
        b=$(printf '%d' "'${id:$i:1}")
        h=$(( ((h * 0x01000193) & 0xffffffff) ^ b ))
        i=$((i + 1))
    done
    printf 'br-%s%04x' "$prefix" "$((h & 0xffff))"
}

chv_network_ids() {
    {
        if cmd_exists sqlite3 && [ -f "${CHV_DB_PATH}" ]; then
            # Read as the service user: a root sqlite3 open can leave
            # root-owned -wal/-shm sidecars that the chv user then cannot use
            # (issue #669). Fall back to plain sqlite3 only when the user or
            # sudo/runuser is gone (nothing will restart as chv then).
            if id -u "$CHV_USER" >/dev/null 2>&1 \
                && { cmd_exists runuser || cmd_exists sudo; }; then
                chv_sqlite "${CHV_DB_PATH}" \
                    "SELECT network_id FROM network_desired_state;" 2>/dev/null || true
                chv_sqlite "${CHV_DB_PATH}" \
                    "SELECT network_id FROM networks;" 2>/dev/null || true
            else
                sqlite3 "${CHV_DB_PATH}" \
                    "SELECT network_id FROM network_desired_state;" 2>/dev/null || true
                sqlite3 "${CHV_DB_PATH}" \
                    "SELECT network_id FROM networks;" 2>/dev/null || true
                # A root sqlite3 open can leave root-owned WAL sidecars.
                chown "$CHV_USER:$CHV_USER" \
                    "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm" 2>/dev/null || true
            fi
        fi
        if cmd_exists nft; then
            nft list tables 2>/dev/null \
                | sed -n 's/^table inet chv-\([A-Za-z0-9_.-][A-Za-z0-9_.-]*\)$/\1/p' || true
        fi
        if cmd_exists ip; then
            # A netns name alone is weaker evidence than a CHV nft table or
            # database row, so only the literal `default` network and legacy
            # hex ids are treated as ours from this source; custom ids come
            # from the two sources above. This keeps an unrelated `ns-<name>`
            # from being deleted.
            ip netns list 2>/dev/null \
                | awk '{print $1}' \
                | sed -n 's/^ns-\([0-9a-f][0-9a-f]*\|default\)$/\1/p' || true
        fi
    } | awk '/^[A-Za-z0-9_.-]+$/' | sort -u || true
}

chv_network_cidr() {
    # Best-effort recovery of a network's CIDR from the control-plane
    # database. It lets removal delete the current `! -d <cidr>` NAT form
    # when the bridge is already gone and no surviving rule names it.
    local net_id="$1" net_cidr=""
    if cmd_exists sqlite3 && [ -f "${CHV_DB_PATH}" ]; then
        if id -u "$CHV_USER" >/dev/null 2>&1 \
            && { cmd_exists runuser || cmd_exists sudo; }; then
            net_cidr="$(chv_sqlite "${CHV_DB_PATH}" \
                "SELECT cidr FROM network_desired_state WHERE network_id = '$net_id';" 2>/dev/null || true)"
        else
            net_cidr="$(sqlite3 "${CHV_DB_PATH}" \
                "SELECT cidr FROM network_desired_state WHERE network_id = '$net_id';" 2>/dev/null || true)"
            chown "$CHV_USER:$CHV_USER" \
                "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm" 2>/dev/null || true
        fi
    fi
    printf '%s\n' "$net_cidr" \
        | awk 'NF { print $1; exit }' \
        | grep -E '^[0-9a-fA-F:.]+/[0-9]{1,3}$' || true
}

# Remove one CHV bridge plus the host state that would recreate or outlive it:
# its CHV tap slaves, the exact CHV MASQUERADE rules (live and persisted), and
# the networkd/ifupdown drop-in. Never touches other slaves or other bridges:
# the uplink enslaved to chvbr0 must survive, and the persisted-rule match is
# exact.
remove_chv_bridge_and_nat() {
    local bridge="$1" hint="${2:-}" cidr cidrs tap f rules_file
    rules_file="${CHV_IPTABLES_RULES_V4:-${CHV_HOST_ETC}/iptables/rules.v4}"
    if cmd_exists ip; then
        # The kernel route carries the network CIDR without re-deriving it
        # from the address/prefix. `|| true`: ip exits 1 when the bridge is
        # already gone, and these scripts run with pipefail.
        cidr="$(ip -o -4 route show dev "$bridge" proto kernel scope link 2>/dev/null \
            | awk '{print $1; exit}' || true)"
        for tap in $(ip -o link show master "$bridge" 2>/dev/null \
            | awk -F': ' '{print $2}' | cut -d@ -f1 \
            | grep '^tap-[0-9a-f]\{8\}$' || true); do
            ip link del dev "$tap" 2>/dev/null || true
        done
        ip link set dev "$bridge" down 2>/dev/null || true
        ip link del dev "$bridge" 2>/dev/null || true
    fi

    # The bridge may already be gone (residue from a failed install/removal)
    # while its NAT rules survive. Collect every CIDR from a rule that still
    # names this bridge: knowing one CIDR also exposes the historical
    # `! -d <cidr>` form. A database hint covers a host whose only surviving
    # rule is the current `! -d` form, which does not name the bridge.
    cidrs="$(
        {
            if cmd_exists iptables; then
                iptables -t nat -S POSTROUTING 2>/dev/null \
                    | awk -v b="! -o $bridge " 'index($0, b) {
                        for (i = 1; i < NF; i++) if ($i == "-s") { print $(i + 1); break }
                    }' || true
            fi
            if [ -f "$rules_file" ]; then
                awk -v b="! -o $bridge " 'index($0, b) {
                    for (i = 1; i < NF; i++) if ($i == "-s") { print $(i + 1); break }
                }' "$rules_file" || true
            fi
            # Union, not a precedence chain: a stale `! -o` rule must not hide
            # the route or the database hint for the current `! -d` form.
            if [ -n "${cidr:-}" ]; then
                printf '%s\n' "$cidr"
            fi
            if [ -n "$hint" ]; then
                printf '%s\n' "$hint"
            fi
        } | sort -u || true
    )"

    for cidr in $cidrs; do
        if cmd_exists iptables; then
            while iptables -t nat -C POSTROUTING -s "$cidr" ! -d "$cidr" -j MASQUERADE 2>/dev/null; do
                iptables -t nat -D POSTROUTING -s "$cidr" ! -d "$cidr" -j MASQUERADE 2>/dev/null || break
            done
            while iptables -t nat -C POSTROUTING -s "$cidr" ! -o "$bridge" -j MASQUERADE 2>/dev/null; do
                iptables -t nat -D POSTROUTING -s "$cidr" ! -o "$bridge" -j MASQUERADE 2>/dev/null || break
            done
        fi

        if [ -f "$rules_file" ]; then
            if awk -v d="-A POSTROUTING -s $cidr ! -d $cidr -j MASQUERADE" \
                -v o="-A POSTROUTING -s $cidr ! -o $bridge -j MASQUERADE" \
                '$0 != d && $0 != o' "$rules_file" \
                > "${rules_file}.chv-clean" \
                && mv "${rules_file}.chv-clean" "$rules_file"; then
                :
            else
                rm -f "${rules_file}.chv-clean"
            fi
        fi
    done

    # Persistent bridge configuration: install.sh writes a networkd netdev/
    # network pair (plus an uplink Bridge= drop-in) or an ifupdown stanza.
    # Leaving these would recreate the bridge at the next boot.
    rm -f "${CHV_HOST_ETC}/systemd/network/10-${bridge}.netdev" \
          "${CHV_HOST_ETC}/systemd/network/11-${bridge}.network" 2>/dev/null || true
    for f in "${CHV_HOST_ETC}"/systemd/network/12-*.network; do
        [ -f "$f" ] || continue
        if grep -Fqx "Bridge=${bridge}" "$f" 2>/dev/null; then
            rm -f "$f" 2>/dev/null || true
        fi
    done
    if [ "$bridge" = "chvbr0" ]; then
        rm -f "${CHV_HOST_ETC}/network/interfaces.d/chvbr0" 2>/dev/null || true
    fi
}

delete_chv_network_state() {
    local id bridge table baseline_bridge baseline_cidr baseline_addr
    while IFS= read -r id; do
        [ -n "$id" ] || continue
        case "$id" in
            ''|*[!A-Za-z0-9_.-]*) continue ;;
        esac
        bridge="$(chv_bridge_name_for_network "$id")"
        remove_chv_bridge_and_nat "$bridge" "$(chv_network_cidr "$id")"
        if cmd_exists ip; then
            ip netns del "ns-$id" 2>/dev/null || true
        fi
        if cmd_exists nft; then
            nft delete table inet "chv-$id" 2>/dev/null || true
        fi
    done < <(chv_network_ids)

    # The baseline bridge can predate any network row, so it has no id to
    # derive from. Delete the configured name and the historical default; the
    # uplink stays up.
    baseline_bridge="${INSTALL_CHV_BRIDGE_NAME:-chvbr0}"
    baseline_cidr="$(chv_network_cidr default)"
    if [ -z "$baseline_cidr" ]; then
        # Mirror the bridge_net install.sh derives when it writes the rule, so
        # a bridge-gone host still has a CIDR for the current `! -d` form.
        baseline_addr="${INSTALL_CHV_BRIDGE_CIDR%/*}"
        baseline_cidr="${baseline_addr%.*}.0/${INSTALL_CHV_BRIDGE_CIDR#*/}"
    fi
    remove_chv_bridge_and_nat "$baseline_bridge" "$baseline_cidr"
    if [ "$baseline_bridge" != "chvbr0" ]; then
        remove_chv_bridge_and_nat chvbr0 "$baseline_cidr"
    fi
    rm -f "${CHV_HOST_ETC}/sysctl.d/99-chv-forward.conf" 2>/dev/null || true
    if cmd_exists netfilter-persistent; then
        netfilter-persistent save 2>/dev/null || true
    fi

    # Sweep any CHV-owned table whose id could not be derived above.
    if cmd_exists nft; then
        nft list tables 2>/dev/null \
            | sed -n 's/^table inet \(chv-[A-Za-z0-9_.-][A-Za-z0-9_.-]*\)$/\1/p' \
            | while IFS= read -r table; do
                nft delete table inet "$table" 2>/dev/null || true
            done || true
    fi

    # Durable nwd network state (rc.8): the bridge-only topology journal is
    # replayed at nwd start, and the DHCP hostsfile holds MAC→IP reservations.
    # Both are derived from the deployment being torn down; leaving them would
    # resurrect deleted bridges/reservations on a clean install (a `--wipe`
    # reinstall must not recover the previous run's networks).
    rm -rf "${CHV_DATA_DIR:-/var/lib/chv}/nwd"
}

validate_no_chv_processes() {
    local remaining
    remaining="$(list_chv_runtime_processes)"
    if [ -n "$remaining" ]; then
        fatal "CHV runtime processes are still running after cleanup:
$remaining"
    fi

    remaining="$(list_chv_socket_listeners)"
    if [ -n "$remaining" ]; then
        fatal "CHV runtime socket listeners are still active after cleanup:
$remaining"
    fi

    info "Validated no CHV processes or runtime socket listeners remain."
}

get_local_ip() {
    hostname -I 2>/dev/null | awk '{print $1}' || echo "127.0.0.1"
}

# -----------------------------------------------------------------------------
# Pre-flight checks
# -----------------------------------------------------------------------------
ARCH=$(uname -m)
case "$ARCH" in
    x86_64)
        CHV_ARCH="amd64"
        ;;
    aarch64|arm64)
        # Fail CLOSED before dependencies, downloads, or any install step
        # (#647). The release pipeline publishes linux-amd64 assets only;
        # constructing an amd64 URL on arm64 would download binaries that
        # cannot execute.
        fatal "arm64 is not supported: CHV release artifacts are published for x86_64 (linux-amd64) only. Use an x86_64 host."
        ;;
    *)
        fatal "Unsupported architecture: $ARCH. CHV release artifacts are published for x86_64 (linux-amd64) only."
        ;;
esac
info "Detected architecture: $ARCH (image suffix: $CHV_ARCH)"

# Detect if we are running from inside a release tarball directory.
# BASH_SOURCE[0] is unset when the script is piped into `bash -s` (the
# documented curl|bash path), so default it instead of tripping `set -u`.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-}")" && pwd)"
if [ -f "${SCRIPT_DIR}/bin/chv-controlplane" ] && [ -z "$INSTALL_CHV_TARBALL_PATH" ]; then
    info "Detected local release directory mode (binaries next to install.sh)"
    INSTALL_CHV_TARBALL_PATH="${SCRIPT_DIR}"
fi

# -----------------------------------------------------------------------------
# systemd unit layout (#1078)
# -----------------------------------------------------------------------------
# Tarball units belong in the vendor directory, exactly like the packages.
# /etc/systemd/system has higher precedence, so the historical tarball copies
# there permanently shadowed package upgrades. The shared helper installs to
# the vendor dir and removes only byte-identical legacy /etc copies.
CHV_SYSTEMD_ETC_DIR="${CHV_SYSTEMD_ETC_DIR:-${CHV_HOST_ETC}/systemd/system}"
export CHV_SYSTEMD_ETC_DIR CHV_TMPFILES_DIR
CHV_SYSTEMD_UNIT_LAYOUT_LIB=""

chv_load_systemd_unit_layout() {
    [ -n "$CHV_SYSTEMD_UNIT_LAYOUT_LIB" ] && return 0
    local candidate
    for candidate in \
        "${EXTRACT_DIR:+${EXTRACT_DIR}/lib/systemd-unit-layout.sh}" \
        "${SCRIPT_DIR}/lib/systemd-unit-layout.sh" \
        "${SCRIPT_DIR}/../packaging/scripts/lib/systemd-unit-layout.sh" \
        "${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}/systemd-unit-layout.sh"
    do
        [ -n "$candidate" ] || continue
        if [ -f "$candidate" ]; then
            CHV_SYSTEMD_UNIT_LAYOUT_LIB="$candidate"
            # shellcheck source=/dev/null
            . "$candidate"
            return 0
        fi
    done
    return 1
}

# Fallback for an older release tarball that predates the helper. It keeps
# the non-shadowing vendor layout and only removes /etc copies that exactly
# match the canonical units being installed (authenticated by the tarball).
# Fallback package-ownership check for an old tarball with no helper. Mirrors
# the helper's usrmerge handling so package-managed vendor units are not
# overwritten just because the release predates the shared library.
chv_path_owned_by_package_fallback() {
    local path="$1" candidate alt="" real=""
    case "$path" in
        /usr/lib/*) alt="/lib/${path#/usr/lib/}" ;;
        /lib/*) alt="/usr/lib/${path#/lib/}" ;;
        /usr/lib64/*) alt="/lib64/${path#/usr/lib64/}" ;;
        /lib64/*) alt="/usr/lib64/${path#/lib64/}" ;;
    esac
    if command -v readlink >/dev/null 2>&1; then
        real="$(readlink -f "$path" 2>/dev/null || true)"
    fi
    for candidate in "$path" "$alt" "$real"; do
        [ -n "$candidate" ] || continue
        if command -v dpkg-query >/dev/null 2>&1 \
            && dpkg-query -S "$candidate" >/dev/null 2>&1; then
            return 0
        fi
        if command -v rpm >/dev/null 2>&1 \
            && rpm -qf "$candidate" >/dev/null 2>&1; then
            return 0
        fi
    done
    return 1
}

chv_install_units_vendor_fallback() {
    local src="$1" unit vendor state vendor_path
    vendor="${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
    state="${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
    case "$state" in
        ""|/)
            warn "refusing to use unsafe state directory '${state}'"
            return 1
            ;;
    esac
    mkdir -p "$vendor" "$state" || return 1
    for unit in chv-controlplane chv-agent chv-stord chv-nwd; do
        [ -f "${src}/${unit}.service" ] || return 1
        install -m 0644 "${src}/${unit}.service" "${state}/${unit}.service" || return 1
        vendor_path="${vendor}/${unit}.service"
        if [ -L "$vendor_path" ]; then
            warn "${vendor_path} is a symlink; leaving it in place"
            continue
        fi
        if [ -e "$vendor_path" ] \
            && chv_path_owned_by_package_fallback "$vendor_path"; then
            info "leaving package-owned ${vendor_path} in place"
            continue
        fi
        install -m 0644 "${src}/${unit}.service" "$vendor_path" || return 1
    done
    return 0
}

chv_remove_legacy_etc_units_fallback() {
    local src="$1" unit etc path
    etc="${CHV_SYSTEMD_ETC_DIR:-/etc/systemd/system}"
    for unit in chv-controlplane chv-agent chv-stord chv-nwd; do
        path="${etc}/${unit}.service"
        [ -f "$path" ] || continue
        [ ! -L "$path" ] || continue
        if chv_path_owned_by_package_fallback "$path"; then
            warn "${path} is package-owned; leaving it in place"
            continue
        fi
        if [ -f "${src}/${unit}.service" ] && cmp -s "$path" "${src}/${unit}.service"; then
            rm -f "$path"
        else
            warn "${path} is not a pristine CHV unit; preserving the local unit (it overrides the packaged unit)"
        fi
    done
    return 0
}

chv_remove_state_dir_fallback() {
    local state="${1:-}"
    case "$state" in
        ""|/)
            warn "refusing to remove unsafe state directory '${state}'"
            return 0
            ;;
    esac
    rm -rf -- "$state" 2>/dev/null \
        || warn "could not remove ${state}"
}

# -----------------------------------------------------------------------------
# Install system dependencies
# -----------------------------------------------------------------------------
install_dependencies() {
    if [ "$INSTALL_CHV_SKIP_DEPS" = "1" ]; then
        info "Skipping dependency installation (INSTALL_CHV_SKIP_DEPS=1)"
        return
    fi

    info "Installing system dependencies..."
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq \
        nginx \
        qemu-kvm qemu-utils bridge-utils iproute2 iptables curl openssl \
        dnsmasq coreutils tar gzip sqlite3 genisoimage apache2-utils gnupg
}

# -----------------------------------------------------------------------------
# Create user and directories
# -----------------------------------------------------------------------------
## Create /etc/chv as root:root 0755 when absent, but never normalise a
## pre-existing directory: a chv-owned or group/other-writable /etc/chv would
## let the service user replace root-written config and the firmware audit
## record. Fail closed with remediation instead of a recursive chown.
ensure_chv_config_dir() {
    local dir="$1"
    if [ -L "$dir" ] || { [ -e "$dir" ] && [ ! -d "$dir" ]; }; then
        fatal "${dir} is not a real directory; refusing to use it for CHV configuration"
    fi
    if [ ! -d "$dir" ]; then
        if ! install -d -m 0755 -o root -g root -- "$dir"; then
            fatal "Failed to create ${dir} as root:root 0755"
        fi
    fi
    if ! trusted_install_dir_error "$dir"; then
        fatal "Refusing to use an insecure CHV configuration directory: ${TRUSTED_DIR_ERROR}. Config and the firmware provenance record must not be replaceable by another user."
    fi
}

setup_user_and_dirs() {
    info "Setting up user and directories..."

    if ! id -u "$CHV_USER" &>/dev/null; then
        useradd --system --no-create-home --shell /usr/sbin/nologin "$CHV_USER"
    fi

    if ! id -u "chv-stord" &>/dev/null; then
        useradd --system --no-create-home --shell /usr/sbin/nologin chv-stord
    fi

    usermod -aG kvm "$CHV_USER" 2>/dev/null || true
    usermod -aG disk chv-stord 2>/dev/null || true
    usermod -aG chv chv-stord 2>/dev/null || true
    usermod -aG chv-stord "$CHV_USER" 2>/dev/null || true

    ensure_chv_config_dir "$CHV_CONFIG_DIR"
    mkdir -p "$CHV_CONFIG_DIR"/certs
    mkdir -p "$CHV_DATA_DIR"/{cache,images,storage/localdisk,storage/lvm}
    # 0700 chv:chv matches the deb postinst and the packaged tmpfiles entry
    # (packaging/tmpfiles/chv-node.conf), which force-resets this mode on
    # every boot on deb installs — keep the surfaces from diverging.
    install -d -m 0700 -o "$CHV_USER" -g "$CHV_USER" "$CHV_DATA_DIR/agent"
    install -d -m 0775 -o "$CHV_USER" -g chv-stord "$CHV_DATA_DIR/agent/vms"
    install -d -m 0700 -o "$CHV_USER" -g "$CHV_USER" "$CHV_DATA_DIR/cache" "$CHV_RUN_DIR/core"
    install -d -m 0775 -o "$CHV_USER" -g "$CHV_USER" "$CHV_RUN_DIR/agent"
    mkdir -p "$CHV_LOG_DIR"
    mkdir -p "$CHV_RUN_DIR"/{controlplane,agent,stord,nwd}
    mkdir -p "$CHV_UI_DIR"
    mkdir -p "$CHV_MIGRATIONS_DIR"

    chown -R "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR"/cache "$CHV_DATA_DIR"/images "$CHV_LOG_DIR" "$CHV_RUN_DIR"/controlplane "$CHV_RUN_DIR"/agent "$CHV_RUN_DIR"/nwd "$CHV_RUN_DIR"/stord
    chown "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR/agent"
    chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/agent/vms"
    # Storage dirs must be writable by 'chv': chv-stord runs as the chv
    # service user (0600 API socket with chv-agent as the only client) and
    # cloud-hypervisor (as chv) reads/writes volume files. Group chv-stord
    # is kept as the seam for a future dedicated storage-user model.
    chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR"/storage
    chmod 750 "$CHV_DATA_DIR" "$CHV_LOG_DIR"
    chmod 700 "$CHV_DATA_DIR/agent"
    chmod 775 "$CHV_DATA_DIR/agent/vms"
    # Match the .deb postinst contract (#323): storage dirs chv:chv-stord 0770.
    chmod 770 "$CHV_DATA_DIR"/storage
    chmod 770 "$CHV_DATA_DIR"/storage/localdisk
    chmod 770 "$CHV_DATA_DIR"/storage/lvm
}

# -----------------------------------------------------------------------------
# Resolve version and download/locate release
# -----------------------------------------------------------------------------
# Alternatives shown when the from-GitHub path cannot work yet. Kept in one
# place so the two failure paths below (latest lookup, tarball download)
# give the same guidance (#440).
print_github_install_alternatives() {
    warn "Supported install alternatives today:"
    warn "  - nightly .deb/.rpm packages (development only):"
    warn "      https://github.com/${GITHUB_REPO}/releases/tag/nightly"
    warn "  - build from source and install from the local tarball:"
    warn "      make build-release"
    warn "      sudo INSTALL_CHV_TARBALL_PATH=dist/chv-<version>-linux-amd64.tar.gz ./scripts/install.sh"
    warn "See docs/install/from-github-release.md for details."
}

# Extract the tag version from a release directory or tarball name.
#
# Release artifacts are named `chv-<version>-linux-amd64` (directory) or
# `chv-<version>-linux-amd64.tar.gz` (tarball), so the name carries the RC
# suffix that the base `VERSION` file and the binaries' version banner do not.
# Returns nothing for any other shape.
version_from_release_dir() {
    local name
    name="$(basename "$1")"
    name="${name%.tar.gz}"
    case "$name" in
        chv-*-linux-amd64)
            name="${name#chv-}"
            printf '%s' "${name%-linux-amd64}"
            ;;
    esac
}

# A release directory that was renamed (custom extract dir, tar
# --strip-components) no longer carries the version in its name. Ask the
# shipped control-plane binary instead; it prints
# `chv-controlplane <version> (commit ...)`. The release layout puts it under
# `bin/`, but a locally built tree may have it at the directory root, so
# probe both. Returns nothing when the directory/binary is absent or the
# output is not a version, so callers can keep their existing fallback.
version_from_release_binary() {
    local dir="$1" output version binary
    [ -d "$dir" ] || return 0
    binary=""
    for candidate in "$dir/bin/chv-controlplane" "$dir/chv-controlplane"; do
        if [ -x "$candidate" ]; then
            binary="$candidate"
            break
        fi
    done
    [ -n "$binary" ] || return 0
    output="$(timeout 5 "$binary" --version 2>/dev/null)" || return 0
    version="$(printf '%s\n' "$output" | awk 'NR == 1 {print $2}')"
    if printf '%s' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-+.][0-9A-Za-z.-]+)?$'; then
        printf '%s' "$version"
    fi
}

resolve_version() {
    # Offline/air-gapped fallback pin: used ONLY when the GitHub API cannot be
    # reached or queried (never silently — every use is logged as a warning
    # naming the version, so an operator can tell a stale pin from a resolved
    # one). Keep in sync with the last *stable* release: an RC pre-release
    # (e.g. v0.4.0-rc.1) does not move this pin, because its artifacts are
    # published under the tag, not under the base version.
    local fallback_version="0.3.0"

    # A local tarball/directory needs no GitHub API lookup — and the 404
    # fail-fast below must not abort the documented local-tarball install
    # path while no stable release is published yet (#440, #454 review).
    if [ -n "$INSTALL_CHV_TARBALL_PATH" ] && [ "$INSTALL_CHV_VERSION" = "latest" ]; then
        local local_dir_version
        local_dir_version="$(version_from_release_dir "$INSTALL_CHV_TARBALL_PATH")"
        if [ -n "$local_dir_version" ]; then
            # The release directory is chv-<version>-linux-amd64. Reporting the
            # fallback pin here was wrong: run 3 of the rc.6 field clean
            # install printed "Version: 0.3.0" while installing 0.4.0-rc.6.
            INSTALL_CHV_VERSION="$local_dir_version"
            info "Local tarball mode: using ${INSTALL_CHV_VERSION} from the release directory name."
        else
            # A renamed custom extract dir (e.g. /tmp/chv-release) carries no
            # version. Ask the shipped binary rather than printing the stale
            # stable pin as if it were the artifact's version.
            local local_binary_version
            local_binary_version="$(version_from_release_binary "$INSTALL_CHV_TARBALL_PATH")"
            if [ -n "$local_binary_version" ]; then
                INSTALL_CHV_VERSION="$local_binary_version"
                info "Local tarball mode: release directory name carries no version; using ${INSTALL_CHV_VERSION} from the shipped binary."
            else
                INSTALL_CHV_VERSION="$fallback_version"
                warn "Local tarball mode with no version in the path and no readable release binary — falling back to ${INSTALL_CHV_VERSION}. Set INSTALL_CHV_VERSION to override."
            fi
        fi
    fi
    if [ "$INSTALL_CHV_VERSION" = "latest" ]; then
        if cmd_exists curl; then
            local latest_api="https://api.github.com/repos/${GITHUB_REPO}/releases/latest"
            local latest=""
            local api_body http_code
            api_body=$(mktemp)
            # -L: follow a repo/org rename redirect (301) instead of treating
            # the redirect body as the API response.
            http_code=$(curl -sSL -o "$api_body" -w '%{http_code}' "$latest_api" 2>/dev/null) || http_code="000"
            if [ "$http_code" = "200" ]; then
                latest=$(grep '"tag_name":' "$api_body" | head -n1 | sed -E 's/.*"v([^"]+)".*/\1/') || true
            fi
            rm -f "$api_body"
            if [ -n "$latest" ]; then
                INSTALL_CHV_VERSION="$latest"
            elif [ "$http_code" = "404" ]; then
                # Fail fast instead of cascading into the version fallback and
                # a cryptic tarball 404 below (#440): 404 from releases/latest
                # means no stable (non-prerelease) release exists yet — the
                # 'nightly' prerelease is ignored by this endpoint.
                warn "Lookup failed: ${latest_api} returned 404."
                warn "The from-GitHub install path needs the first stable GitHub"
                warn "Release to be published; none exists in ${GITHUB_REPO} yet."
                print_github_install_alternatives
                fatal "Cannot resolve 'latest' CHV version — no stable release published yet."
            else
                warn "Could not determine the latest version from the GitHub API"
                warn "(HTTP ${http_code}). Falling back to ${fallback_version} —"
                warn "an offline/air-gapped fallback pin, NOT the resolved latest release."
                warn "Pin explicitly with INSTALL_CHV_VERSION=<version> to silence this."
                INSTALL_CHV_VERSION="$fallback_version"
            fi
        else
            warn "curl is not available, so the latest release cannot be resolved."
            warn "Falling back to ${fallback_version} — an offline/air-gapped fallback"
            warn "pin, NOT the resolved latest release."
            INSTALL_CHV_VERSION="$fallback_version"
        fi
    fi
    info "Installing CHV version: $INSTALL_CHV_VERSION"
}

# Best-effort diagnostics for a failed from-GitHub tarball download: probe
# whether a GitHub Release exists for the requested tag so the operator gets
# an actionable message instead of a bare curl error (#440). Only called on
# the failure path.
print_tarball_download_diagnostics() {
    local tarball_url="$1"
    local release_api="https://api.github.com/repos/${GITHUB_REPO}/releases/tags/v${INSTALL_CHV_VERSION}"
    local http_code
    http_code=$(curl -sSL -o /dev/null -w '%{http_code}' "$release_api" 2>/dev/null) || http_code="000"

    if [ "$http_code" = "404" ]; then
        warn "No GitHub Release is published for tag v${INSTALL_CHV_VERSION} in ${GITHUB_REPO}."
        warn "A git tag alone carries no downloadable assets — a Release must be"
        warn "created from the tag (release.yml does this automatically for tags"
        warn "matching vX.Y.Z or vX.Y.Z-rc.N; any other tag needs a manual"
        warn "Release or a workflow_dispatch run)."
    elif [ "$http_code" = "200" ]; then
        warn "A GitHub Release exists for v${INSTALL_CHV_VERSION}, but it does not"
        warn "carry the expected tarball asset:"
        warn "  ${tarball_url}"
    else
        warn "Could not check release status via the GitHub API (HTTP ${http_code})."
    fi
    print_github_install_alternatives
}

# -----------------------------------------------------------------------------
# Release signature verification (#646)
#
# Trust contract: integrity alone is not authenticity. The release pipeline
# must publish a detached, ASCII-armored GnuPG signature of the tarball's
# checksum sidecar:
#   chv-<version>-linux-amd64.tar.gz.sha256.sig
# over:
#   chv-<version>-linux-amd64.tar.gz.sha256
# Operators supply the signing public key out of band via
# CHV_RELEASE_GPG_PUBKEY (armored text) or INSTALL_CHV_GPG_PUBKEY_FILE.
# A SHA256SUMS.sig fallback is accepted ONLY when that same SHA256SUMS file
# actually lists the tarball; today it lists packages only, so it is not a
# substitute for signing the tarball sidecar.
# -----------------------------------------------------------------------------
release_signature_configured() {
    [ -n "$CHV_RELEASE_GPG_PUBKEY" ] || [ -n "$INSTALL_CHV_GPG_PUBKEY_FILE" ]
}

release_gpg() {
    GNUPGHOME="$RELEASE_GPG_HOME" gpg --batch --no-tty "$@"
}

setup_release_gpg() {
    release_signature_configured || return 0

    if [ -n "$CHV_RELEASE_GPG_PUBKEY" ] && [ -n "$INSTALL_CHV_GPG_PUBKEY_FILE" ]; then
        fatal "Set only one of CHV_RELEASE_GPG_PUBKEY and INSTALL_CHV_GPG_PUBKEY_FILE, not both."
    fi
    if ! cmd_exists gpg; then
        fatal "GPG signature verification is configured, but gpg is not installed. Install gnupg or unset CHV_RELEASE_GPG_PUBKEY / INSTALL_CHV_GPG_PUBKEY_FILE (which downgrades to checksum-only, unsigned verification)."
    fi
    if [ -n "$INSTALL_CHV_GPG_PUBKEY_FILE" ] && [ ! -r "$INSTALL_CHV_GPG_PUBKEY_FILE" ]; then
        fatal "INSTALL_CHV_GPG_PUBKEY_FILE is not readable: $INSTALL_CHV_GPG_PUBKEY_FILE"
    fi

    RELEASE_GPG_HOME="$(mktemp -d)" || fatal "Failed to create a temporary GPG home."
    chmod 700 "$RELEASE_GPG_HOME"

    if [ -n "$INSTALL_CHV_GPG_PUBKEY_FILE" ]; then
        release_gpg --import "$INSTALL_CHV_GPG_PUBKEY_FILE" >/dev/null 2>&1 \
            || fatal "Failed to import the release GPG public key from $INSTALL_CHV_GPG_PUBKEY_FILE."
    else
        printf '%s\n' "$CHV_RELEASE_GPG_PUBKEY" | release_gpg --import >/dev/null 2>&1 \
            || fatal "Failed to import CHV_RELEASE_GPG_PUBKEY (expected an ASCII-armored public key)."
    fi

    # Reject a keyring whose only public key is expired/revoked/disabled: gpg
    # still lists it as `pub`, and (worse) `gpg --verify` exits 0 for a
    # signature made before expiry, so exit status alone cannot detect this.
    if ! release_gpg --list-keys --with-colons 2>/dev/null \
        | awk -F: '$1 == "pub" && $2 !~ /^[erdi]$/ { found = 1 } END { exit(found ? 0 : 1) }'; then
        fatal "The configured release GPG keyring contains no usable (non-expired, non-revoked) public key; cannot verify the release signature."
    fi
    info "Release GPG public key imported; signatures are REQUIRED for this install."
}

# Non-fatal primitive used by the negative test and the download path.
#
# `gpg --verify` exits 0 for a signature made by a key that has since expired
# or been revoked, so parse the machine-readable status instead. A signature is
# accepted only when gpg reports VALIDSIG and none of the expiry/revocation
# markers. This is the difference between "the bytes match a signature" and
# "the release is authentic under a currently-valid key".
verify_detached_signature() {
    local signature="$1"
    local signed_file="$2"
    local status
    [ -s "$signature" ] && [ -s "$signed_file" ] || return 1
    status="$(release_gpg --status-fd 1 --verify "$signature" "$signed_file" 2>/dev/null)" || return 1
    grep -q '^\[GNUPG:\] VALIDSIG ' <<< "$status" || return 1
    if grep -Eq '^\[GNUPG:\] (EXPKEYSIG|REVKEYSIG|EXPSIG|SIGEXPIRED|KEYEXPIRED)' <<< "$status"; then
        return 1
    fi
    return 0
}

tarball_sums_lists_asset() {
    local sums="$1"
    local asset="$2"
    awk -v n="$asset" '$2 == n { found = 1 } END { exit(found ? 0 : 1) }' "$sums"
}

verify_local_tarball_digest() {
    local tarball="$1"
    if [ -z "$INSTALL_CHV_TARBALL_SHA256" ]; then
        warn "INSTALL_CHV_TARBALL_SHA256 is not set: local tarball ${tarball}"
        warn "is used as-is, with NO integrity or authenticity verification."
        warn "Set INSTALL_CHV_TARBALL_SHA256=<64-hex-sha256> to verify it."
        return 0
    fi

    local expected actual
    expected="$(printf '%s' "$INSTALL_CHV_TARBALL_SHA256" | tr 'A-F' 'a-f')"
    if [ "${#expected}" -ne 64 ] || [ -n "${expected//[0-9a-f]/}" ]; then
        fatal "INSTALL_CHV_TARBALL_SHA256 must be exactly 64 hexadecimal characters."
    fi
    actual="$(sha256_file "$tarball")" || fatal "Failed to digest the local tarball ${tarball}."
    if [ "$actual" != "$expected" ]; then
        fatal "Local tarball checksum mismatch: expected ${expected}, got ${actual}. Refusing to install an unverified tarball."
    fi
    info "Verified local tarball sha256: ${actual}"
}

# Verify the downloaded tarball against its checksum sidecar AND (when a key
# is configured) the sidecar's detached signature. Fail closed on every
# missing/invalid signature once verification is configured.
verify_release_tarball() {
    local tarball_name="$1"
    local tarball_url="$2"
    local tmpdir="$3"
    local sidecar="${tarball_name}.sha256"
    local sidecar_path="${tmpdir}/${sidecar}"

    if ! release_signature_configured; then
        warn "Release signature verification is NOT configured (CHV_RELEASE_GPG_PUBKEY /"
        warn "INSTALL_CHV_GPG_PUBKEY_FILE unset). This install verifies the tarball"
        warn "CHECKSUM only; it does NOT establish release authenticity or prove who"
        warn "built the artifact. Configure a release public key to fail closed on"
        warn "missing or invalid signatures."
        ( cd "$tmpdir" && sha256sum -c --strict "$sidecar" ) \
            || fatal "Checksum mismatch for ${tarball_name} against the release sidecar; aborting install."
        return 0
    fi

    local sig_name="${sidecar}.sig"
    local sig_path="${tmpdir}/${sig_name}"
    local sig_url="${tarball_url}.sha256.sig"
    local code
    code="$(curl -sSL -o "$sig_path" -w '%{http_code}' "$sig_url" 2>/dev/null)" || code="000"

    if [ "$code" = "200" ]; then
        if ! verify_detached_signature "$sig_path" "$sidecar_path"; then
            fatal "GPG signature verification FAILED for ${sig_name} over ${sidecar}; the release may be tampered with. Aborting."
        fi
        info "Verified GPG signature ${sig_name} over ${sidecar}."
        ( cd "$tmpdir" && sha256sum -c --strict "$sidecar" ) \
            || fatal "Checksum mismatch for ${tarball_name} against the GPG-signed sidecar; aborting install."
        return 0
    fi

    warn "Preferred signature asset ${sig_name} is unavailable (HTTP ${code})."
    warn "Checking the SHA256SUMS.sig fallback; it is accepted only if the same"
    warn "SHA256SUMS file lists ${tarball_name}."

    local base_url="${tarball_url%/*}"
    local sums_path="${tmpdir}/SHA256SUMS"
    local sums_sig_path="${tmpdir}/SHA256SUMS.sig"
    code="$(curl -sSL -o "$sums_path" -w '%{http_code}' "${base_url}/SHA256SUMS" 2>/dev/null)" || code="000"
    if [ "$code" != "200" ]; then
        fatal "GPG verification is configured, but release v${INSTALL_CHV_VERSION} has no ${sig_name} and SHA256SUMS is unavailable (HTTP ${code}). Refusing an unsigned tarball."
    fi
    if ! tarball_sums_lists_asset "$sums_path" "$tarball_name"; then
        fatal "GPG verification is configured, but release v${INSTALL_CHV_VERSION} publishes no ${sig_name}, and SHA256SUMS.sig is NOT a usable fallback because SHA256SUMS does not list ${tarball_name}. The release pipeline must sign the tarball checksum sidecar (${sig_name})."
    fi
    code="$(curl -sSL -o "$sums_sig_path" -w '%{http_code}' "${base_url}/SHA256SUMS.sig" 2>/dev/null)" || code="000"
    if [ "$code" != "200" ]; then
        fatal "GPG verification is configured, but release v${INSTALL_CHV_VERSION} has neither ${sig_name} nor SHA256SUMS.sig (HTTP ${code}). Refusing an unsigned tarball."
    fi
    if ! verify_detached_signature "$sums_sig_path" "$sums_path"; then
        fatal "GPG signature verification FAILED for SHA256SUMS.sig; the release may be tampered with. Aborting."
    fi

    local count
    count="$(awk -v n="$tarball_name" '$2 == n' "$sums_path" | wc -l)"
    if [ "$count" -ne 1 ]; then
        fatal "SHA256SUMS.sig is valid but SHA256SUMS has ${count} entries for ${tarball_name}; refusing an ambiguous fallback."
    fi
    if ! ( cd "$tmpdir" \
            && awk -v n="$tarball_name" '$2 == n' "$sums_path" > local-tarball-SHA256SUMS \
            && sha256sum -c --strict local-tarball-SHA256SUMS ); then
        fatal "Checksum mismatch for ${tarball_name} against the GPG-signed SHA256SUMS; aborting install."
    fi
    info "Verified ${tarball_name} through the GPG-signed SHA256SUMS fallback."
}

download_release() {
    if [ -n "$INSTALL_CHV_TARBALL_PATH" ]; then
        if [ -d "$INSTALL_CHV_TARBALL_PATH" ]; then
            info "Using local release directory: $INSTALL_CHV_TARBALL_PATH"
            warn "Local release directory mode uses the files as-is; the installer"
            warn "cannot establish their authenticity. Only use a directory you built"
            warn "or verified yourself."
            if release_signature_configured; then
                warn "A release GPG key is configured, but local release directory mode"
                warn "does not fetch or verify a release signature."
            fi
            EXTRACT_DIR="$INSTALL_CHV_TARBALL_PATH"
        elif [ -f "$INSTALL_CHV_TARBALL_PATH" ]; then
            info "Using local release tarball: $INSTALL_CHV_TARBALL_PATH"
            if release_signature_configured; then
                warn "A release GPG key is configured, but local tarball mode does not"
                warn "fetch the published signature. Verification here is limited to"
                warn "INSTALL_CHV_TARBALL_SHA256."
            fi
            verify_local_tarball_digest "$INSTALL_CHV_TARBALL_PATH"
            local tmpdir
            tmpdir=$(mktemp -d)
            tar -xzf "$INSTALL_CHV_TARBALL_PATH" -C "$tmpdir"
            EXTRACT_DIR="$tmpdir/chv-${INSTALL_CHV_VERSION}-linux-amd64"
            CLEANUP_TMPDIR="$tmpdir"
        else
            fatal "Local tarball path not found: $INSTALL_CHV_TARBALL_PATH"
        fi
        return
    fi

    setup_release_gpg

    local tarball_name="chv-${INSTALL_CHV_VERSION}-linux-amd64.tar.gz"
    local tarball_url="https://github.com/${GITHUB_REPO}/releases/download/v${INSTALL_CHV_VERSION}/${tarball_name}"
    local tmpdir
    tmpdir=$(mktemp -d)
    local tarball="$tmpdir/${tarball_name}"
    local checksum="${tarball}.sha256"
    CLEANUP_TMPDIR="$tmpdir"

    info "Downloading release tarball..."
    if ! curl -fsSL "$tarball_url" -o "$tarball"; then
        print_tarball_download_diagnostics "$tarball_url"
        fatal "Failed to download release from $tarball_url"
    fi

    # The tarball carries root-installed binaries, units, UI assets, and
    # migrations, so TLS alone is not enough. The release pipeline publishes a
    # `.sha256` sidecar for every tarball; a missing or mismatched sidecar is
    # fail-closed (the same discipline quick-install.sh applies). When a GPG
    # public key is configured, the sidecar's detached signature is required
    # as well (#646).
    info "Verifying release tarball checksum and signature policy..."
    local checksum_code
    checksum_code=$(curl -sSL -o "$checksum" -w '%{http_code}' "${tarball_url}.sha256" 2>/dev/null) || checksum_code="000"
    if [ "$checksum_code" = "404" ]; then
        fatal "Release v${INSTALL_CHV_VERSION} has no published ${tarball_name}.sha256; refusing to install an unverified tarball."
    elif [ "$checksum_code" != "200" ]; then
        fatal "Failed to download ${tarball_name}.sha256 (HTTP ${checksum_code}); refusing to install an unverified tarball."
    fi
    verify_release_tarball "$tarball_name" "$tarball_url" "$tmpdir"

    info "Extracting release tarball..."
    tar -xzf "$tarball" -C "$tmpdir"
    EXTRACT_DIR="$tmpdir/chv-${INSTALL_CHV_VERSION}-linux-amd64"
}

# -----------------------------------------------------------------------------
# Install binaries and assets
# -----------------------------------------------------------------------------
install_binaries_and_assets() {
    info "Installing CHV binaries..."

    install -m 755 "${EXTRACT_DIR}/bin/chv-controlplane" /usr/bin/
    install -m 755 "${EXTRACT_DIR}/bin/chv-agent"        /usr/bin/
    install -m 755 "${EXTRACT_DIR}/bin/chv-stord"        /usr/bin/
    install -m 755 "${EXTRACT_DIR}/bin/chv-nwd"          /usr/bin/
    # The all-in-one tarball ships the operator CLI beside the daemons.
    # Install it in the same step, so an upgrade replaces the stale
    # /usr/bin/chvctl instead of leaving it behind (#1037). GNU install
    # replaces the destination in place, matching the daemon installs above.
    # Pre-chvctl tarballs must still install: warn and leave any existing
    # binary untouched.
    if [ -f "${EXTRACT_DIR}/bin/chvctl" ]; then
        install -m 755 "${EXTRACT_DIR}/bin/chvctl" /usr/bin/
    else
        warn "Release tarball carries no bin/chvctl; any existing /usr/bin/chvctl was left untouched."
    fi
    # Enrollment helper used by the add-host / join-token flow. Older
    # tarballs predate it; keep installing without failing.
    if [ -f "${EXTRACT_DIR}/bin/chv-node-join" ]; then
        install -m 755 "${EXTRACT_DIR}/bin/chv-node-join" /usr/bin/
    else
        warn "Release tarball carries no bin/chv-node-join; online node join is unavailable until upgraded."
    fi

    info "Installing Web UI assets..."
    # SC2115: the :? guard makes an empty/mis-set CHV_UI_DIR abort the script
    # instead of expanding to `rm -rf /*`.
    rm -rf "${CHV_UI_DIR:?}"/*
    cp -r "${EXTRACT_DIR}/ui/"* "$CHV_UI_DIR/"
    # Owned by the control plane user since #447: the binary serves the
    # tree ([webui] in controlplane.toml), not nginx. Files/dirs stay
    # world-readable (cp under the default umask), so any edge can
    # still read them too.
    chown -R "$CHV_USER:$CHV_USER" "$CHV_UI_DIR"

    info "Installing database migrations..."
    cp -r "${EXTRACT_DIR}/migrations/"* "$CHV_MIGRATIONS_DIR/"
    chown -R "$CHV_USER:$CHV_USER" "$CHV_MIGRATIONS_DIR"

    # Monitoring store migrations (ADR-027, #602): applied to the
    # separate disposable monitoring.db; failure to open that file only
    # degrades monitoring. Releases before v0.3.1 do not carry this
    # directory (the installer runs from main against the latest tarball),
    # so its absence must not abort an otherwise good install.
    mkdir -p "$CHV_MONITORING_MIGRATIONS_DIR" "$CHV_DATA_DIR/monitoring"
    if [ -d "${EXTRACT_DIR}/monitoring-migrations" ]; then
        cp -r "${EXTRACT_DIR}/monitoring-migrations/"* "$CHV_MONITORING_MIGRATIONS_DIR/"
        chown -R "$CHV_USER:$CHV_USER" "$CHV_MONITORING_MIGRATIONS_DIR"
    else
        warn "Release tarball carries no monitoring-migrations/; monitoring store stays degraded."
    fi
    chown -R "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR/monitoring"
}

# -----------------------------------------------------------------------------
# Install Cloud Hypervisor
# -----------------------------------------------------------------------------
install_cloud_hypervisor() {
    if [ "$INSTALL_CHV_SKIP_CLOUD_HV" = "1" ]; then
        info "Skipping Cloud Hypervisor installation (INSTALL_CHV_SKIP_CLOUD_HV=1)"
        return
    fi
    if [ "$CHV_ARCH" != "amd64" ]; then
        # The pinned static artifacts are the x86_64 ones. arm64 has no
        # published release tarball yet either; mirror quick-install and
        # fail softly rather than installing an unrunnable VMM.
        warn "Cloud Hypervisor install is only wired for amd64; skipping (VMs will not run until a VMM is installed)."
        return
    fi

    local chv_version="53.0"

    # Version gate: a host cloud-hypervisor is accepted only when its
    # major.minor matches the qualified pin. Any other version is replaced
    # with the pinned, digest-verified static binary below — the previous
    # "any version counts as installed" early return silently kept hosts on
    # the v43 branch the qualification campaign moved away from.
    local chv_pin_ok=0
    # Gate the binary the agent will actually exec (`chv_binary_path` is
    # /usr/bin/cloud-hypervisor), falling back to PATH only until that link
    # exists. Checking PATH alone would accept a pinned /usr/local/bin copy
    # while leaving a stale /usr/bin binary for the agent to run.
    local chv_bin=""
    if [ -x /usr/bin/cloud-hypervisor ]; then
        chv_bin="/usr/bin/cloud-hypervisor"
    elif cmd_exists cloud-hypervisor; then
        chv_bin="$(command -v cloud-hypervisor)"
        # A relative PATH entry makes `command -v` return a relative path;
        # normalize it so the /usr/bin link never depends on the installer's
        # working directory.
        case "$chv_bin" in
            /*) ;;
            *) chv_bin="$(cd "$(dirname "$chv_bin")" && pwd)/$(basename "$chv_bin")" ;;
        esac
    fi
    if [ -n "$chv_bin" ]; then
        local found_raw found_mm
        found_raw="$("$chv_bin" --version 2>/dev/null || true)"
        # Parse major.minor from e.g. "cloud-hypervisor v43.0.0". Comparing
        # major.minor (not the full string) lets v53.0.0 match the "53.0" pin.
        found_mm="$(printf '%s' "$found_raw" | grep -oE '[0-9]+\.[0-9]+' | head -n1 || true)"

        if [ "$found_mm" = "$chv_version" ]; then
            info "Cloud Hypervisor already installed at the qualified pin (${found_raw}); keeping it."
            if [ "$chv_bin" != "/usr/bin/cloud-hypervisor" ]; then
                ln -sf "$chv_bin" /usr/bin/cloud-hypervisor
            fi
            chv_pin_ok=1
        elif [ "${INSTALL_CHV_ALLOW_VMM_MISMATCH:-0}" = "1" ]; then
            warn "INSTALL_CHV_ALLOW_VMM_MISMATCH=1: keeping the host Cloud Hypervisor."
            warn "  found:    ${found_raw:-unparseable}"
            warn "  required: v${chv_version} (qualified pin)"
            warn "This install is OFF-PIN and UNQUALIFIED: VMs will run on a VMM the"
            warn "qualification campaign did not cover. Re-run without this override"
            warn "(and without INSTALL_CHV_SKIP_CLOUD_HV) to install the pinned binary."
            if [ "$chv_bin" != "/usr/bin/cloud-hypervisor" ]; then
                ln -sf "$chv_bin" /usr/bin/cloud-hypervisor
            fi
            chv_pin_ok=1
        else
            warn "Cloud Hypervisor version mismatch: found ${found_raw:-unparseable},"
            warn "but the qualified pin is v${chv_version}. Replacing the host binary"
            warn "with the pinned, digest-verified static build."
            warn "To keep the host binary instead (off-pin, unqualified), re-run with"
            warn "INSTALL_CHV_ALLOW_VMM_MISMATCH=1."
        fi
    fi

    # Qualified-pin digests — D6 option (b), #448 campaign
    # (docs/evidence/vmm-requalification/v53.0/). The download aborts on
    # mismatch; the pin and its digests move together, always.
    local chv_sha256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"
    local chv_remote_sha256="13f32ba952e6791fd901f2279be2055fbacc64005f96c42a8e90d58860df84a7"

    if [ "$chv_pin_ok" = "0" ]; then
        info "Downloading Cloud Hypervisor v${chv_version}..."
        local chv_tmp
        chv_tmp="$(mktemp)"
        curl -fsSL "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v${chv_version}/cloud-hypervisor-static" \
            -o "${chv_tmp}"
        if [ "$(sha256_file "${chv_tmp}")" != "${chv_sha256}" ]; then
            rm -f "${chv_tmp}"
            fatal "Cloud Hypervisor v${chv_version} digest mismatch (expected ${chv_sha256}); aborting install"
        fi
        install -m 0755 "${chv_tmp}" /usr/local/bin/cloud-hypervisor
        rm -f "${chv_tmp}"
        ln -sf /usr/local/bin/cloud-hypervisor /usr/bin/cloud-hypervisor
        info "Cloud Hypervisor installed: $(cloud-hypervisor --version)"
    fi

    # ch-remote is version-coupled to cloud-hypervisor; apply the same gate so
    # a stale host client is not left paired with the pinned VMM.
    local remote_pin_ok=0
    if cmd_exists ch-remote; then
        local remote_raw remote_mm
        remote_raw="$(ch-remote --version 2>/dev/null || true)"
        remote_mm="$(printf '%s' "$remote_raw" | grep -oE '[0-9]+\.[0-9]+' | head -n1 || true)"
        if [ "$remote_mm" = "$chv_version" ]; then
            info "ch-remote already installed at the qualified pin (${remote_raw}); keeping it."
            remote_pin_ok=1
        elif [ "${INSTALL_CHV_ALLOW_VMM_MISMATCH:-0}" = "1" ]; then
            warn "INSTALL_CHV_ALLOW_VMM_MISMATCH=1: keeping the host ch-remote (off-pin, unqualified)."
            remote_pin_ok=1
        else
            warn "ch-remote version mismatch: found ${remote_raw:-unparseable},"
            warn "but the qualified pin is v${chv_version}. Replacing it with the"
            warn "pinned, digest-verified static build."
        fi
    fi

    if [ "$remote_pin_ok" = "0" ]; then
        info "Downloading ch-remote v${chv_version}..."
        local chv_remote_tmp
        chv_remote_tmp="$(mktemp)"
        curl -fsSL "https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v${chv_version}/ch-remote-static" \
            -o "${chv_remote_tmp}"
        if [ "$(sha256_file "${chv_remote_tmp}")" != "${chv_remote_sha256}" ]; then
            rm -f "${chv_remote_tmp}"
            fatal "ch-remote v${chv_version} digest mismatch (expected ${chv_remote_sha256}); aborting install"
        fi
        install -m 0755 "${chv_remote_tmp}" /usr/local/bin/ch-remote
        rm -f "${chv_remote_tmp}"
        info "ch-remote installed: $(ch-remote --version 2>/dev/null || echo v${chv_version})"
    fi
}

# -----------------------------------------------------------------------------
# Base OS Image Download
# -----------------------------------------------------------------------------
BASE_IMAGE_URL="https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-${CHV_ARCH}.img"
BASE_IMAGE_PATH="${CHV_DATA_DIR}/images/ubuntu-noble-${CHV_ARCH}.img"

# Cloud Hypervisor edk2 UEFI firmware
#
# Firmware boot is the supported profile, and it boots stock UEFI cloud images
# (an EFI system partition plus a bootloader). Images that only carry a BIOS
# boot partition need direct-kernel boot instead; there is no silent fallback
# between the two modes. The release tag, asset names, sizes and digests move
# together.
FIRMWARE_ARCH="${ARCH}"
FIRMWARE_RELEASE="ch-97eeb7b09"
FIRMWARE_PATH="${CHV_DATA_DIR}/hypervisor-fw"
# Historical implicit override location. It is NEVER used implicitly: the
# installer only warns that it is being ignored. An operator must opt in with
# INSTALL_CHV_FIRMWARE_OVERRIDE. Kept as an assignable global so tests can
# point the implicit-ignore path at a temporary directory.
FIRMWARE_IMPLICIT_OVERRIDE_PATH="/root/CLOUDHV.fd"
# Audit provenance lives in root-owned config, not beside the chv-writable
# firmware image: /var/lib/chv is writable by the service user, so a record
# stored there could be replaced by the user whose firmware it describes.
FIRMWARE_PROVENANCE_PATH="${CHV_CONFIG_DIR}/firmware-provenance.json"
FIRMWARE_PROVENANCE_OWNER="root"
FIRMWARE_PROVENANCE_GROUP="root"
FIRMWARE_PROVENANCE_MODE="0644"
# Root-only staging, never TMPDIR. Tests may point this at a sandbox.
FIRMWARE_PROVENANCE_STAGE_ROOT="/root"
FIRMWARE_PROVENANCE_STAGE_DIR=""
FIRMWARE_PROVENANCE_STAGE_FILE=""
FIRMWARE_PROVENANCE_STAGE_SIZE=""
FIRMWARE_PROVENANCE_STAGE_SHA=""
# Set while a downloaded firmware temp file is on disk so every error/EXIT
# path can remove it. Only this exact path is ever removed.
FIRMWARE_DOWNLOAD_TMP=""
# Populated by the atomic writer and by firmware_keep_if_matching().
FIRMWARE_LAST_INODE=""
FIRMWARE_KEEP_SIZE=""
FIRMWARE_KEEP_SHA=""
FIRMWARE_KEEP_INODE=""
case "$FIRMWARE_ARCH" in
    x86_64)
        FIRMWARE_ASSET="CLOUDHV.fd"
        FIRMWARE_SHA256="dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624"
        FIRMWARE_SIZE=4194304
        ;;
    aarch64)
        FIRMWARE_ASSET="CLOUDHV_EFI.fd"
        FIRMWARE_SHA256="13cf4eddc44f3fac4e223b54bcf958de99539297fee8b61cca2605ab5b5009fb"
        FIRMWARE_SIZE=3145728
        ;;
    *)
        FIRMWARE_ASSET=""
        FIRMWARE_SHA256=""
        FIRMWARE_SIZE=""
        ;;
esac
FIRMWARE_URL="https://github.com/cloud-hypervisor/edk2/releases/download/${FIRMWARE_RELEASE}/${FIRMWARE_ASSET}"

download_base_image() {
    info "Checking for base OS image..."

    mkdir -p "${CHV_DATA_DIR}/images"
    chown "${CHV_USER}:${CHV_USER}" "${CHV_DATA_DIR}/images"

    verify_base_image_digest() {
        local image="$1"
        [ -n "$INSTALL_CHV_BASE_IMAGE_SHA256" ] || return 0

        local expected actual
        expected="$(printf '%s' "$INSTALL_CHV_BASE_IMAGE_SHA256" | tr 'A-F' 'a-f')"
        if [ "${#expected}" -ne 64 ] || [ -n "${expected//[0-9a-f]/}" ]; then
            fatal "INSTALL_CHV_BASE_IMAGE_SHA256 must be exactly 64 hexadecimal characters."
        fi
        actual="$(sha256_file "$image")" || fatal "Failed to digest the base image ${image}."
        if [ "$actual" != "$expected" ]; then
            fatal "Base image checksum mismatch for ${image}: expected ${expected}, got ${actual}. Refusing to use an unverified image."
        fi
        info "Verified base image sha256: ${actual}"
    }

    if [ -f "$BASE_IMAGE_PATH" ]; then
        verify_base_image_digest "$BASE_IMAGE_PATH"
        # Ensure existing image is raw (not qcow2)
        if cmd_exists qemu-img; then
            local img_fmt
            img_fmt=$(qemu-img info --output=json "$BASE_IMAGE_PATH" 2>/dev/null | grep -o '"format":"[^"]*"' | cut -d'"' -f4 || true)
            if [ "$img_fmt" = "qcow2" ]; then
                info "Converting existing qcow2 image to raw format..."
                local raw_path="${BASE_IMAGE_PATH}.raw"
                qemu-img convert -f qcow2 -O raw "$BASE_IMAGE_PATH" "$raw_path"
                mv "$raw_path" "$BASE_IMAGE_PATH"
                chown "${CHV_USER}:${CHV_USER}" "$BASE_IMAGE_PATH"
                info "Base image converted to raw -> ${BASE_IMAGE_PATH}"
            else
                info "Base image already exists at ${BASE_IMAGE_PATH}, skipping download."
            fi
        else
            info "Base image already exists at ${BASE_IMAGE_PATH}, skipping download."
        fi
        return
    fi

    # Check root-owned locations for a pre-downloaded image. `/tmp` was
    # deliberately removed (#667): any local user can plant a file there and
    # the installer runs as root. These `/root` candidates are only usable by
    # root, and when INSTALL_CHV_BASE_IMAGE_SHA256 is set they are verified
    # before use.
    for candidate in \
        "/root/noble-server-cloudimg-${CHV_ARCH}.img" \
        "/root/ubuntu-noble-${CHV_ARCH}.img"; do
        if [ -f "$candidate" ]; then
            info "Found pre-downloaded image at ${candidate}, copying..."
            if [ -z "$INSTALL_CHV_BASE_IMAGE_SHA256" ]; then
                warn "INSTALL_CHV_BASE_IMAGE_SHA256 is not set; trusting root-only pre-downloaded image ${candidate} without an out-of-band digest."
            fi
            verify_base_image_digest "$candidate"
            cp "$candidate" "$BASE_IMAGE_PATH"
            chown "${CHV_USER}:${CHV_USER}" "$BASE_IMAGE_PATH"
            chmod 644 "$BASE_IMAGE_PATH"
            # Convert qcow2 to raw if needed
            if cmd_exists qemu-img; then
                local img_fmt
                img_fmt=$(qemu-img info --output=json "$BASE_IMAGE_PATH" 2>/dev/null | grep -o '"format":"[^"]*"' | cut -d'"' -f4 || true)
                if [ "$img_fmt" = "qcow2" ]; then
                    info "Converting qcow2 image to raw format..."
                    local raw_path="${BASE_IMAGE_PATH}.raw"
                    qemu-img convert -f qcow2 -O raw "$BASE_IMAGE_PATH" "$raw_path"
                    mv "$raw_path" "$BASE_IMAGE_PATH"
                    chown "${CHV_USER}:${CHV_USER}" "$BASE_IMAGE_PATH"
                fi
            fi
            info "Base image ready -> ${BASE_IMAGE_PATH}"
            return
        fi
    done

    if [ -z "$INSTALL_CHV_BASE_IMAGE_SHA256" ]; then
        warn "INSTALL_CHV_BASE_IMAGE_SHA256 is not set: downloading the mutable"
        warn "Ubuntu noble/current image over TLS without an out-of-band digest."
        warn "That proves transport integrity to cloud-images.ubuntu.com, not that"
        warn "the image is the one the operator intended. Pin a sha256 for production."
    fi

    info "Downloading Ubuntu Noble base image for ${CHV_ARCH}..."
    info "URL: ${BASE_IMAGE_URL}"

    local tmp_image
    tmp_image="${BASE_IMAGE_PATH}.tmp"

    if curl -fsSL --retry 3 --retry-delay 5 "$BASE_IMAGE_URL" -o "$tmp_image"; then
        verify_base_image_digest "$tmp_image"
        # Ubuntu cloud images are qcow2; convert to raw for CHV firmware boot
        if cmd_exists qemu-img; then
            local img_fmt
            img_fmt=$(qemu-img info --output=json "$tmp_image" 2>/dev/null | grep -o '"format":"[^"]*"' | cut -d'"' -f4 || true)
            if [ "$img_fmt" = "qcow2" ]; then
                info "Converting qcow2 image to raw format..."
                qemu-img convert -f qcow2 -O raw "$tmp_image" "$BASE_IMAGE_PATH"
                rm -f "$tmp_image"
            else
                mv "$tmp_image" "$BASE_IMAGE_PATH"
            fi
        else
            warn "qemu-img not found; keeping image as-is (may be qcow2)."
            mv "$tmp_image" "$BASE_IMAGE_PATH"
        fi

        chown "${CHV_USER}:${CHV_USER}" "$BASE_IMAGE_PATH"
        chmod 644 "$BASE_IMAGE_PATH"
        local img_size
        img_size=$(du -h "$BASE_IMAGE_PATH" | cut -f1)
        info "Base image ready (${img_size}) -> ${BASE_IMAGE_PATH}"
    else
        warn "Failed to download base image from ${BASE_IMAGE_URL}"
        warn "A seeded install (the default) will fail without it; place the"
        warn "image at ${BASE_IMAGE_PATH} and re-run, or set INSTALL_CHV_NO_SEED=1"
    fi
}

# Set only after a successful explicit-override copy; download_firmware() then
# leaves the override (and its provenance) alone. Always reset here: an
# environment-supplied value must not skip firmware provisioning.
FIRMWARE_OVERRIDE_USED=0

## Reject a firmware destination that exists but is not a regular file
## (directory, symlink to a directory, broken symlink, device, socket).
## A symlink to a regular file is accepted: firmware_atomic_install() unlinks
## it and replaces the link itself, never its target.
firmware_reject_non_regular_destination() {
    local path="$1"
    if { [ -e "$path" ] || [ -L "$path" ]; } && [ ! -f "$path" ]; then
        fatal "Firmware destination ${path} exists but is not a regular file; refusing to replace it. Remove it or point it at a regular file."
    fi
}

## Descriptor-based atomic install. /var/lib/chv is owned and writable by the
## chv service user, so no path-based staging (mktemp directory, `$dest.new.$$`)
## is safe: the user can rename a root-owned path away and substitute a symlink.
## Instead unlink $dest, create it with an exclusive (O_EXCL via noclobber)
## descriptor, write the source through that descriptor, and verify/chown/chmod
## through /proc/self/fd so only the open inode is touched. expected_size and
## expected_sha (optional) are checked through the held descriptor before any
## privileged metadata operation; failure messages print only the expected
## value, never content read back from an attacker-swappable pathname. After
## closing, fail closed unless $dest is still the same regular non-symlink
## inode. remove_src=1 deletes a caller-owned download temp after it is valid.
firmware_atomic_install() {
    local src="$1" dest="$2" remove_src="${3:-0}"
    local expected_size="${4:-}" expected_sha="${5:-}"
    local owner="${6:-${CHV_USER}:${CHV_USER}}"
    local mode="${7:-0644}"
    local label="${8:-firmware}"
    local fd ino now actual had_noclobber

    FIRMWARE_LAST_INODE=""

    if { [ -e "$dest" ] || [ -L "$dest" ]; } && [ ! -f "$dest" ]; then
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        fatal "${label} destination ${dest} exists but is not a regular file; refusing to replace it. Remove it or point it at a regular file."
    fi

    # Replace a symlink or regular file by unlinking it; the exclusive create
    # below refuses anything an attacker recreates in the window.
    if [ -e "$dest" ] || [ -L "$dest" ]; then
        if ! rm -f -- "$dest"; then
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Failed to remove the existing ${label} at ${dest}; aborting install"
        fi
    fi

    case $- in
        *C*) had_noclobber=1 ;;
        *) had_noclobber=0; set -C ;;
    esac
    if ! exec {fd}>"$dest"; then
        [ "$had_noclobber" = "1" ] || set +C
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        fatal "Failed to create ${dest} exclusively (a file or symlink appeared); aborting install"
    fi
    [ "$had_noclobber" = "1" ] || set +C

    if ! cat -- "$src" >&"$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
        fatal "Failed to write ${label} to ${dest}; aborting install"
    fi

    # Verify through the held descriptor: the destination pathname can already
    # point somewhere else (a root-only victim), so never stat/hash it here.
    if [ -n "$expected_size" ]; then
        if ! actual=$(stat -Lc '%s' "/proc/self/fd/$fd"); then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Failed to stat the ${label} written to ${dest}; aborting install"
        fi
        if [ "$actual" -ne "$expected_size" ]; then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "${label} written to ${dest} does not match the expected ${expected_size}-byte artifact; aborting install"
        fi
    fi
    if [ -n "$expected_sha" ]; then
        if ! actual=$(sha256_fd "$fd"); then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "Failed to digest the ${label} written to ${dest}; aborting install"
        fi
        if [ "$actual" != "$expected_sha" ]; then
            exec {fd}>&-
            rm -f -- "$dest"
            if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi
            fatal "${label} written to ${dest} does not match the expected sha256 ${expected_sha}; aborting install"
        fi
    fi
    if [ "$remove_src" = "1" ]; then rm -f -- "$src"; fi

    if ! ino=$(stat -Lc '%d:%i' "/proc/self/fd/$fd"); then
        exec {fd}>&-
        rm -f -- "$dest"
        fatal "Failed to stat the open ${label} file for ${dest}; aborting install"
    fi
    if ! chown "${owner}" "/proc/self/fd/$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        fatal "Failed to set ${label} ownership ${owner} on ${dest}; aborting install"
    fi
    if ! chmod "${mode}" "/proc/self/fd/$fd"; then
        exec {fd}>&-
        rm -f -- "$dest"
        fatal "Failed to set ${label} mode ${mode} on ${dest}; aborting install"
    fi
    exec {fd}>&-

    # Fail closed if the destination was renamed/replaced while we wrote. Only
    # the inode identity is compared; with the content already verified through
    # the descriptor, do not reopen the pathname for size/digest.
    if [ -L "$dest" ] || [ ! -f "$dest" ]; then
        rm -f -- "$dest"
        fatal "${label} destination ${dest} was replaced during install; aborting"
    fi
    if ! now=$(stat -c '%d:%i' "$dest" 2>/dev/null); then
        rm -f -- "$dest"
        fatal "${label} destination ${dest} disappeared during install; aborting"
    fi
    if [ "$now" != "$ino" ]; then
        fatal "${label} destination ${dest} changed identity during install; aborting (inspect it manually)"
    fi
    FIRMWARE_LAST_INODE="$ino"
}

## Escape a value for the small JSON provenance document below. ASCII control
## bytes are emitted as JSON escapes so a hostile path cannot make the record
## invalid or ambiguous.
firmware_json_escape() {
    local value="$1" out="" ch code hex i
    value=${value//\\/\\\\}
    value=${value//\"/\\\"}
    for ((i = 0; i < ${#value}; i++)); do
        ch="${value:i:1}"
        printf -v code '%d' "'$ch"
        if [ "$code" -lt 32 ] || [ "$code" -eq 127 ]; then
            case "$code" in
                9) out+='\t' ;;
                10) out+='\n' ;;
                13) out+='\r' ;;
                *)
                    printf -v hex '%02X' "$code"
                    out+="\\u00${hex}"
                    ;;
            esac
        else
            out+="$ch"
        fi
    done
    printf '%s' "$out"
}

## Return 0 when $1 is valid UTF-8. The provenance record is JSON, so a
## non-UTF-8 byte in a path would make it unparseable. Prefer iconv, then a
## python decode, then an ASCII-only fallback; never emit invalid bytes.
firmware_value_is_utf8() {
    local value="$1"
    if cmd_exists iconv; then
        printf '%s' "$value" | iconv -f UTF-8 -t UTF-8 >/dev/null 2>&1
        return
    fi
    if cmd_exists python3; then
        printf '%s' "$value" | python3 -c 'import sys; sys.stdin.buffer.read().decode("utf-8")' >/dev/null 2>&1
        return
    fi
    # Dependency-light fallback: no validator available, so accept ASCII only.
    [ -z "$(printf '%s' "$value" | LC_ALL=C tr -d '\000-\177')" ]
}

## Reject a value that cannot be represented in the JSON audit record before
## the firmware it describes is replaced.
firmware_require_utf8() {
    local field="$1" value="$2"
    if ! firmware_value_is_utf8 "$value"; then
        firmware_provenance_fail "Firmware provenance ${field} is not valid UTF-8; refusing to replace firmware or write an unparseable audit record. Rename the path to valid UTF-8 and re-run install.sh"
    fi
}

## Remove the tracked firmware download temp, if any. The path is created by
## mktemp(), so remove exactly that path (rm -f unlinks a symlink rather than
## following it) and clear the tracker.
firmware_download_cleanup() {
    if [ -n "${FIRMWARE_DOWNLOAD_TMP:-}" ]; then
        rm -f -- "${FIRMWARE_DOWNLOAD_TMP}" 2>/dev/null || true
    fi
    FIRMWARE_DOWNLOAD_TMP=""
}

## Remove the root-only provenance stage, if any. Called on success and from the
## installer's EXIT cleanup so a fatal after staging cannot leak the payload.
firmware_provenance_stage_cleanup() {
    if [ -n "${FIRMWARE_PROVENANCE_STAGE_DIR:-}" ] && [ -d "${FIRMWARE_PROVENANCE_STAGE_DIR}" ]; then
        rm -rf -- "${FIRMWARE_PROVENANCE_STAGE_DIR}" 2>/dev/null || true
    fi
    FIRMWARE_PROVENANCE_STAGE_DIR=""
    FIRMWARE_PROVENANCE_STAGE_FILE=""
    FIRMWARE_PROVENANCE_STAGE_SIZE=""
    FIRMWARE_PROVENANCE_STAGE_SHA=""
}

## Abort without leaving a provenance record that could be mistaken for the
## firmware currently installed. Used for every provenance-stage/install error.
firmware_provenance_fail() {
    firmware_provenance_stage_cleanup
    firmware_download_cleanup
    if [ -L "${FIRMWARE_PROVENANCE_PATH}" ] || [ -e "${FIRMWARE_PROVENANCE_PATH}" ]; then
        rm -f -- "${FIRMWARE_PROVENANCE_PATH}" 2>/dev/null || true
    fi
    fatal "$*"
}

## Remove any existing provenance record before the firmware it describes is
## replaced. A directory at the record path is refused rather than removed.
firmware_provenance_discard() {
    local prov="${FIRMWARE_PROVENANCE_PATH}"
    if [ -L "$prov" ]; then
        if ! rm -f -- "$prov"; then
            firmware_provenance_fail "Failed to remove existing firmware provenance ${prov}; aborting install"
        fi
        return
    fi
    if [ -e "$prov" ]; then
        if [ -d "$prov" ]; then
            firmware_provenance_fail "Firmware provenance path ${prov} is a directory; refusing to continue"
        fi
        if ! rm -f -- "$prov"; then
            firmware_provenance_fail "Failed to remove existing firmware provenance ${prov}; aborting install"
        fi
    fi
}

## /etc/chv is root-owned; create it as root:root if this is the first record.
## An existing directory is validated, never normalised: a non-root owner or
## group/other-writable mode would let the audited user replace the record.
firmware_ensure_provenance_dir() {
    local dir
    dir=$(dirname -- "${FIRMWARE_PROVENANCE_PATH}")
    if [ -L "$dir" ] || { [ -e "$dir" ] && [ ! -d "$dir" ]; }; then
        firmware_provenance_fail "Firmware provenance directory ${dir} is not a directory; aborting install"
    fi
    if [ ! -d "$dir" ]; then
        if ! install -d -m 0755 -o "${FIRMWARE_PROVENANCE_OWNER}" -g "${FIRMWARE_PROVENANCE_GROUP}" -- "$dir"; then
            firmware_provenance_fail "Failed to create ${dir} for firmware provenance; aborting install"
        fi
    fi
    if ! trusted_install_dir_error "$dir"; then
        firmware_provenance_fail "Refusing to write firmware provenance in an insecure directory: ${TRUSTED_DIR_ERROR}. A non-root owner or group/other-writable directory would let another user replace the audit record"
    fi
}

## Build and fully validate the provenance payload in a root-only stage before
## any firmware or existing provenance is touched. The staged size/digest are
## what the atomic writer later verifies through its held descriptor.
firmware_stage_provenance() {
    local source="$1" source_path="$2" size="$3" sha="$4" pin_match="$5"
    local dir file actual_size actual_sha now
    firmware_provenance_stage_cleanup
    # Validate the destination directory and every interpolated string before
    # any firmware replacement. A chv-owned directory or a non-UTF-8 path must
    # abort now, not leave a new image with no trustworthy record.
    firmware_ensure_provenance_dir
    firmware_require_utf8 "source" "$source"
    firmware_require_utf8 "source_path" "$source_path"
    firmware_require_utf8 "firmware_path" "$FIRMWARE_PATH"
    firmware_require_utf8 "sha256" "$sha"
    firmware_require_utf8 "pinned_sha256" "$FIRMWARE_SHA256"
    firmware_require_utf8 "firmware_asset" "$FIRMWARE_ASSET"
    firmware_require_utf8 "firmware_release" "$FIRMWARE_RELEASE"
    firmware_require_utf8 "firmware_url" "$FIRMWARE_URL"
    if ! dir=$(mktemp -d "${FIRMWARE_PROVENANCE_STAGE_ROOT}/.chv-fwprov.XXXXXX"); then
        firmware_provenance_fail "Failed to create a root-only firmware provenance stage under ${FIRMWARE_PROVENANCE_STAGE_ROOT}; aborting install"
    fi
    FIRMWARE_PROVENANCE_STAGE_DIR="$dir"
    if ! chmod 0700 "$dir"; then
        firmware_provenance_fail "Failed to secure the firmware provenance stage ${dir}; aborting install"
    fi
    if ! now=$(date +%s); then
        firmware_provenance_fail "Failed to timestamp the firmware provenance record; aborting install"
    fi
    file="${dir}/provenance.json"
    if ! {
        printf '{\n'
        printf '  "source": "%s",\n' "$(firmware_json_escape "$source")"
        printf '  "source_path": "%s",\n' "$(firmware_json_escape "$source_path")"
        printf '  "firmware_path": "%s",\n' "$(firmware_json_escape "$FIRMWARE_PATH")"
        printf '  "size_bytes": %s,\n' "${size:-0}"
        printf '  "sha256": "%s",\n' "$(firmware_json_escape "$sha")"
        printf '  "pinned_sha256": "%s",\n' "$(firmware_json_escape "$FIRMWARE_SHA256")"
        printf '  "pin_match": %s,\n' "$pin_match"
        printf '  "firmware_asset": "%s",\n' "$(firmware_json_escape "$FIRMWARE_ASSET")"
        printf '  "firmware_release": "%s",\n' "$(firmware_json_escape "$FIRMWARE_RELEASE")"
        printf '  "firmware_url": "%s",\n' "$(firmware_json_escape "$FIRMWARE_URL")"
        printf '  "installed_at_unix": %s\n' "$now"
        printf '}\n'
    } > "$file"; then
        firmware_provenance_fail "Failed to write the firmware provenance payload; aborting install"
    fi
    if [ ! -f "$file" ]; then
        firmware_provenance_fail "Failed to write the firmware provenance payload; aborting install"
    fi
    if ! actual_size=$(stat -c%s "$file"); then
        firmware_provenance_fail "Failed to stat the firmware provenance payload; aborting install"
    fi
    if ! actual_sha=$(sha256_file "$file"); then
        firmware_provenance_fail "Failed to digest the firmware provenance payload; aborting install"
    fi
    FIRMWARE_PROVENANCE_STAGE_FILE="$file"
    FIRMWARE_PROVENANCE_STAGE_SIZE="$actual_size"
    FIRMWARE_PROVENANCE_STAGE_SHA="$actual_sha"
}

## Install the already-validated payload through the exclusive writer. The
## writer runs in a subshell so its fatal cannot bypass our cleanup: on any
## failure the old/new record is removed and the install aborts.
firmware_install_staged_provenance() {
    local prov="${FIRMWARE_PROVENANCE_PATH}"
    if [ -z "${FIRMWARE_PROVENANCE_STAGE_FILE:-}" ] || [ ! -f "${FIRMWARE_PROVENANCE_STAGE_FILE}" ]; then
        firmware_provenance_fail "Firmware provenance payload is not staged; aborting install"
    fi
    firmware_ensure_provenance_dir
    if ! ( firmware_atomic_install \
        "${FIRMWARE_PROVENANCE_STAGE_FILE}" "$prov" 1 \
        "${FIRMWARE_PROVENANCE_STAGE_SIZE}" "${FIRMWARE_PROVENANCE_STAGE_SHA}" \
        "${FIRMWARE_PROVENANCE_OWNER}:${FIRMWARE_PROVENANCE_GROUP}" \
        "${FIRMWARE_PROVENANCE_MODE}" "provenance" ); then
        firmware_provenance_fail "Failed to install firmware provenance ${prov}; aborting install"
    fi
    firmware_provenance_stage_cleanup
    info "Wrote firmware provenance -> ${prov}"
}

## Revalidate the exact firmware inode observed by the verifier/writer before
## recording provenance. A chv-writable /var/lib/chv means the pathname can be
## swapped after a successful read; a changed inode must abort the install.
firmware_assert_firmware_inode() {
    local path="$1" want="$2" now
    if [ -z "$want" ]; then
        firmware_provenance_fail "No verified firmware inode is available for ${path}; refusing to record provenance"
    fi
    if [ -L "$path" ] || [ ! -f "$path" ]; then
        firmware_provenance_fail "Firmware ${path} is no longer a regular file; refusing to record provenance"
    fi
    if ! now=$(stat -c '%d:%i' "$path" 2>/dev/null); then
        firmware_provenance_fail "Failed to stat firmware ${path}; refusing to record provenance"
    fi
    if [ "$now" != "$want" ]; then
        firmware_provenance_fail "Firmware ${path} changed identity after verification; refusing to record stale provenance"
    fi
}

## Stage before touching firmware, then invalidate the old record. If staging
## fails, firmware_provenance_fail removes the old record too: an aborted run
## must not leave a record that could be read as describing a later install.
firmware_prepare_provenance() {
    firmware_stage_provenance "$@"
    firmware_provenance_discard
}

## Revalidate the firmware inode, install the staged record, then revalidate
## again so a swap during the write also removes the misleading record.
firmware_commit_provenance() {
    local inode="$1"
    firmware_assert_firmware_inode "$FIRMWARE_PATH" "$inode"
    firmware_install_staged_provenance
    firmware_assert_firmware_inode "$FIRMWARE_PATH" "$inode"
}

## Pinned-existing keep path: use the size/digest/inode observed through the
## held descriptor, not constants, so a swap between keep and provenance fails.
firmware_record_existing_provenance() {
    local inode="$1"
    firmware_prepare_provenance "pinned-existing" "$FIRMWARE_PATH" "$FIRMWARE_KEEP_SIZE" "$FIRMWARE_KEEP_SHA" true
    firmware_commit_provenance "$inode"
}

## Explicit local firmware override. The path comes from
## INSTALL_CHV_FIRMWARE_OVERRIDE (or the optional test argument), never from a
## file merely present at /root/CLOUDHV.fd. download_firmware() leaves the
## installed override in place when FIRMWARE_OVERRIDE_USED=1. The override is
## hashed for provenance and compared with the pin, but a locally supplied file
## is not qualified even when its digest happens to match.
# shellcheck disable=SC2120  # install uses the env default; tests pass a path.
copy_firmware() {
    local override="${1-${INSTALL_CHV_FIRMWARE_OVERRIDE}}"
    local ov_size ov_sha pin_match=false

    if [ -n "$override" ]; then
        # Once the operator names an override, never silently install a
        # different image. A missing path, directory, symlink, or unreadable
        # file is a fatal configuration error, not a fallback to the pin.
        if [ -L "$override" ]; then
            fatal "Firmware override ${override} is a symbolic link; provide the firmware file itself, not a link"
        fi
        if [ ! -e "$override" ]; then
            fatal "Firmware override ${override} does not exist; unset INSTALL_CHV_FIRMWARE_OVERRIDE to use the pinned download"
        fi
        if [ ! -f "$override" ]; then
            fatal "Firmware override ${override} is not a regular file; provide the firmware image itself"
        fi
        if [ ! -r "$override" ]; then
            fatal "Firmware override ${override} is not readable; fix its permissions or unset INSTALL_CHV_FIRMWARE_OVERRIDE"
        fi
        info "Using explicit local firmware override ${override} -> ${FIRMWARE_PATH} (unchecked local override)"
        warn "The ${override} override is not the pinned ${FIRMWARE_ASSET} (${FIRMWARE_RELEASE}) artifact; custom firmware is unqualified."
        firmware_reject_non_regular_destination "$FIRMWARE_PATH"
        # The exclusive writer unlinks the destination before reading the
        # source. If both name the same inode, that unlink destroys the bytes
        # the writer is about to copy (and the post-write check then removes
        # the empty destination). Refuse before any destructive step.
        if [ "$override" -ef "$FIRMWARE_PATH" ]; then
            fatal "Firmware override ${override} is the installed firmware destination; refusing to replace the firmware with itself. Unset INSTALL_CHV_FIRMWARE_OVERRIDE to keep the existing firmware, or point it at a different file"
        fi
        if ! ov_size=$(stat -c%s "$override"); then
            fatal "Failed to stat the firmware override ${override}; aborting install"
        fi
        if ! ov_sha=$(sha256_file "$override"); then
            fatal "Failed to digest the firmware override ${override}; aborting install"
        fi
        if [ -n "$FIRMWARE_SHA256" ] && [ -n "$FIRMWARE_SIZE" ] \
            && [ "$ov_size" = "$FIRMWARE_SIZE" ] && [ "$ov_sha" = "$FIRMWARE_SHA256" ]; then
            pin_match=true
            info "Firmware override ${override} matches the pinned firmware (${FIRMWARE_SIZE} bytes, sha256 ${FIRMWARE_SHA256})."
        else
            warn "Firmware override ${override} is CUSTOM/UNVERIFIED: ${ov_size} bytes, sha256 ${ov_sha}."
            warn "Pinned ${FIRMWARE_ASSET:-firmware} (${FIRMWARE_RELEASE:-unpinned}) is ${FIRMWARE_SIZE:-<none>} bytes, sha256 ${FIRMWARE_SHA256:-<none>}; pinned-firmware qualification does not apply."
        fi
        # Stage and validate the provenance payload, and remove any old record,
        # BEFORE replacing the firmware it describes. If a later step fails,
        # the abort leaves no provenance rather than a stale claim.
        firmware_prepare_provenance "local-override" "$override" "$ov_size" "$ov_sha" "$pin_match"
        # Same atomic path as the pinned download: a symlink at the
        # destination is replaced as a link, never written through. Passing the
        # digest also makes the writer fail closed if the source changes
        # between hashing and copying.
        firmware_atomic_install "$override" "$FIRMWARE_PATH" 0 "$ov_size" "$ov_sha"
        FIRMWARE_OVERRIDE_USED=1
        firmware_commit_provenance "${FIRMWARE_LAST_INODE}"
        return
    fi

    if [ -e "$FIRMWARE_IMPLICIT_OVERRIDE_PATH" ] || [ -L "$FIRMWARE_IMPLICIT_OVERRIDE_PATH" ]; then
        warn "Ignoring the unchecked firmware file at ${FIRMWARE_IMPLICIT_OVERRIDE_PATH}: it is no longer used implicitly."
        warn "Set INSTALL_CHV_FIRMWARE_OVERRIDE=${FIRMWARE_IMPLICIT_OVERRIDE_PATH} to opt in to this custom firmware."
        warn "Custom firmware is NOT pin-verified; pinned-firmware qualification does not apply."
    else
        info "No explicit firmware override configured; using the pinned download."
    fi
}

## Descriptor-based keep path. Open the candidate once and verify type, size
## and digest through the held descriptor. A file is kept only when it already
## has the exact service metadata (`chv:chv 0644`), so this path performs no
## privileged chown/chmod at all: a matching but wrongly-owned/moded file is
## returned as "not kept" and the caller reinstalls through the exclusive
## writer, which normalises the new inode. A pathname swapped before/during the
## check fails the type, size, digest or metadata test; the post-close inode
## check rejects a swap after it. Symlinks are never kept.
firmware_keep_if_matching() {
    local path="$1" fd actual_size actual_sha ino now want_uid want_gid
    FIRMWARE_KEEP_SIZE=""
    FIRMWARE_KEEP_SHA=""
    FIRMWARE_KEEP_INODE=""
    [ -n "$FIRMWARE_SHA256" ] && [ -n "$FIRMWARE_SIZE" ] || return 1
    [ ! -L "$path" ] || return 1
    [ -f "$path" ] || return 1
    if ! exec {fd}<"$path"; then
        return 1
    fi
    if [ "$(stat -Lc '%F' "/proc/self/fd/$fd" 2>/dev/null)" != "regular file" ]; then
        exec {fd}<&-
        return 1
    fi
    if ! actual_size=$(stat -Lc '%s' "/proc/self/fd/$fd" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if [ "$actual_size" -ne "$FIRMWARE_SIZE" ]; then
        exec {fd}<&-
        return 1
    fi
    if ! actual_sha=$(sha256_fd "$fd" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if [ "$actual_sha" != "$FIRMWARE_SHA256" ]; then
        exec {fd}<&-
        return 1
    fi
    if ! ino=$(stat -Lc '%d:%i' "/proc/self/fd/$fd" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    # Metadata gate only; no chown/chmod from this pathname.
    if ! want_uid=$(id -u "$CHV_USER" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if ! want_gid=$(id -g "$CHV_USER" 2>/dev/null); then
        exec {fd}<&-
        return 1
    fi
    if [ "$(stat -Lc '%u:%g:%a' "/proc/self/fd/$fd" 2>/dev/null)" != "${want_uid}:${want_gid}:644" ]; then
        exec {fd}<&-
        return 1
    fi
    exec {fd}<&-
    # If the pathname was swapped while we held the file, do not claim a keep;
    # the caller reinstalls through the exclusive-descriptor writer.
    [ ! -L "$path" ] && [ -f "$path" ] || return 1
    if ! now=$(stat -c '%d:%i' "$path" 2>/dev/null); then
        return 1
    fi
    [ "$now" = "$ino" ] || return 1
    # Publish the values observed through the held descriptor. The caller
    # records these, not the architecture constants, so a later swap cannot be
    # mislabeled as a verified pinned artifact.
    FIRMWARE_KEEP_SIZE="$actual_size"
    FIRMWARE_KEEP_SHA="$actual_sha"
    FIRMWARE_KEEP_INODE="$ino"
    return 0
}


# -----------------------------------------------------------------------------
# Import Base Image into Control Plane
# -----------------------------------------------------------------------------
download_firmware() {
    info "Checking for cloud-hypervisor firmware..."

    if [ "${FIRMWARE_OVERRIDE_USED:-0}" = "1" ]; then
        info "Firmware came from the explicit local override; leaving it and its provenance at ${FIRMWARE_PATH}."
        return
    fi

    firmware_reject_non_regular_destination "$FIRMWARE_PATH"

    local replace_mismatch=0
    if [ -f "$FIRMWARE_PATH" ]; then
        if [ -z "$FIRMWARE_SHA256" ] || [ -z "$FIRMWARE_SIZE" ]; then
            warn "No pinned firmware digest/size for architecture ${FIRMWARE_ARCH};"
            warn "cannot verify the existing firmware at ${FIRMWARE_PATH}."
            warn "Leaving it in place; VMs that request firmware may fail to start."
            return
        fi
        if firmware_keep_if_matching "$FIRMWARE_PATH"; then
            info "Firmware at ${FIRMWARE_PATH} matches the pinned ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}); keeping it (${CHV_USER}:${CHV_USER} 0644)."
            firmware_record_existing_provenance "${FIRMWARE_KEEP_INODE}"
            return
        fi
        replace_mismatch=1
        warn "Firmware at ${FIRMWARE_PATH} is not the pinned ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) with ${CHV_USER}:${CHV_USER} 0644."
        warn "Expected ${FIRMWARE_SIZE} bytes with sha256 ${FIRMWARE_SHA256};"
        warn "replacing it with the verified pinned artifact."
    fi

    info "Downloading Cloud Hypervisor edk2 UEFI firmware for ${FIRMWARE_ARCH}..."
    info "URL: ${FIRMWARE_URL}"

    if [ -z "$FIRMWARE_SHA256" ] || [ -z "$FIRMWARE_SIZE" ]; then
        warn "No pinned firmware digest/size for architecture ${FIRMWARE_ARCH};"
        warn "skipping the download. VMs that request firmware will fail to start."
        return
    fi

    local fw_tmp
    if ! fw_tmp=$(mktemp); then
        fatal "Failed to create a temporary file for the firmware download; aborting install"
    fi
    FIRMWARE_DOWNLOAD_TMP="$fw_tmp"
    if curl -fsSL --retry 3 --retry-delay 5 "$FIRMWARE_URL" -o "$fw_tmp"; then
        local fw_bytes
        if ! fw_bytes=$(stat -c%s "$fw_tmp"); then
            firmware_download_cleanup
            fatal "Failed to stat the firmware download at ${fw_tmp}; aborting install"
        fi
        if [ "$fw_bytes" -ne "$FIRMWARE_SIZE" ]; then
            firmware_download_cleanup
            fatal "Firmware ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) size mismatch: expected ${FIRMWARE_SIZE} bytes, got ${fw_bytes}; aborting install"
        fi
        if [ "$(sha256_file "${fw_tmp}")" != "${FIRMWARE_SHA256}" ]; then
            firmware_download_cleanup
            fatal "Firmware ${FIRMWARE_RELEASE} (${FIRMWARE_ASSET}) digest mismatch (expected ${FIRMWARE_SHA256}); aborting install"
        fi
        # Stage and validate the provenance payload, and remove any old record,
        # BEFORE replacing the firmware it describes. If the firmware write or
        # the provenance install then fails, the install aborts with no record
        # rather than leaving the previous record beside a new image.
        firmware_prepare_provenance "pinned-download" "$FIRMWARE_URL" "$FIRMWARE_SIZE" "$FIRMWARE_SHA256" true
        # Exclusive descriptor write: expected size and digest are verified
        # through the held descriptor, and the download temp is removed after
        # the content is valid. The destination pathname is never reopened for
        # size/digest (it is chv-writable and could point at a root-only file).
        firmware_atomic_install "$fw_tmp" "$FIRMWARE_PATH" 1 "$FIRMWARE_SIZE" "$FIRMWARE_SHA256"
        FIRMWARE_DOWNLOAD_TMP=""
        if [ "$replace_mismatch" = "1" ]; then
            info "Mismatched firmware replaced with the verified pin (${FIRMWARE_SIZE} bytes) -> ${FIRMWARE_PATH}"
        else
            info "Firmware downloaded and verified (${FIRMWARE_SIZE} bytes) -> ${FIRMWARE_PATH}"
        fi
        firmware_commit_provenance "${FIRMWARE_LAST_INODE}"
    else
        firmware_download_cleanup
        if [ "$replace_mismatch" = "1" ]; then
            fatal "Failed to download the pinned firmware from ${FIRMWARE_URL}; the existing firmware at ${FIRMWARE_PATH} is not the pinned ${FIRMWARE_RELEASE} artifact and was left untouched. Fix network access and re-run install.sh"
        fi
        warn "Failed to download firmware from ${FIRMWARE_URL}"
        warn "No firmware will be present at ${FIRMWARE_PATH}: VMs that request"
        warn "firmware will fail to start with 'firmware not found: ${FIRMWARE_PATH}'."
        warn "Fix network access and re-run install.sh: it downloads to a root-only"
        warn "temporary file, verifies the pinned ${FIRMWARE_SIZE}-byte size and"
        warn "sha256, and installs through an exclusive descriptor."
    fi
}

import_base_image() {
    if [ ! -f "$BASE_IMAGE_PATH" ]; then
        info "No base image to import."
        return
    fi

    info "Importing base image via API..."

    local api_base="http://127.0.0.1:8080"

    # Wait for CP to be ready
    local attempt=1
    while [ $attempt -le 30 ]; do
        if curl -sf "${api_base}/health" &>/dev/null; then
            break
        fi
        sleep 1
        ((attempt++))
    done

    if [ $attempt -gt 30 ]; then
        warn "Control plane not available for image import."
        return
    fi

    # Login to get auth token. Read the bootstrap admin password from the
    # 0600 root-only file written by seed_admin_user(); never embed credentials.
    local admin_pw
    admin_pw=$(cat "${CHV_CONFIG_DIR}/initial_admin_password" 2>/dev/null) || {
        warn "Cannot read ${CHV_CONFIG_DIR}/initial_admin_password — skipping image import."
        return
    }
    if [ -z "$admin_pw" ]; then
        warn "Empty admin password file — skipping image import."
        return
    fi
    local login_response
    # Credentials go over stdin, never curl's argv.
    login_response=$(printf '{"username":"admin","password":"%s"}' "$admin_pw" \
        | curl -sf -X POST "${api_base}/api/v1/auth/login" \
            -H "Content-Type: application/json" \
            --data-binary @- 2>/dev/null || true)
    if [ -z "$login_response" ]; then
        warn "Failed to login for image import."
        return
    fi

    local token
    token=$(echo "$login_response" | grep -o '"token":"[^"]*"' | head -1 | sed 's/"token":"//;s/"//' || true)
    if [ -z "$token" ]; then
        warn "Failed to extract auth token for image import."
        return
    fi

    # Import the image via BFF API. The bearer header is read from stdin
    # (`-H @-`) so the token is never visible in the process argv.
    local import_response
    import_response=$(printf 'Authorization: Bearer %s\n' "$token" \
        | curl -sf -X POST "${api_base}/v1/images/import" \
            -H "Content-Type: application/json" \
            -H @- \
            -d "{
                \"name\": \"ubuntu-noble\",
                \"source_url\": \"${BASE_IMAGE_PATH}\",
                \"format\": \"raw\",
                \"os\": \"ubuntu\"
            }" 2>/dev/null || true)

    if [ -n "$import_response" ]; then
        local image_id
        image_id=$(echo "$import_response" | grep -o '"image_id":"[^"]*"' | head -1 | sed 's/"image_id":"//;s/"//' || true)
        info "Base image imported via API (image_id: ${image_id})."
    else
        info "Base image import skipped (may already exist)."
    fi
}

# rc.6 blocker B3: exactly one interface may own the default gateway. Two
# owners (the legacy chvbr0 and nwd's bridge) make the kernel route guest
# traffic to the dead device, so this is a hard install failure, not a warn.
assert_single_gateway_owner() {
    local gateway_ip="$1" wait_seconds="${2:-60}" attempt owners count
    owners=""
    for ((attempt = 1; attempt <= wait_seconds; attempt++)); do
        # `|| true` keeps a failing `ip` (pipefail) from exiting with no
        # message; an empty owner set then reaches the fatal below.
        owners=$(ip -o -4 addr show 2>/dev/null \
            | awk -v gw="${gateway_ip}/" 'index($4, gw) == 1 { print $2 }' \
            | sort -u || true)
        [ -n "$owners" ] && break
        sleep 1
    done
    count=$(printf '%s\n' "$owners" | sed '/^$/d' | wc -l)
    if [ "$count" -eq 0 ]; then
        fatal "Expected exactly one interface to own the default gateway ${gateway_ip}, found 0 (none).
The seeded default network was not materialized by chv-nwd. dev-vm-1 was
created, so the attach was accepted but the agent never ensured the NIC (or
the dispatch is still retrying). Inspect:
  journalctl -u chv-agent -n 100
  journalctl -u chv-nwd -n 100
  ip -o -4 addr show
Re-run with --wipe once the control plane and agent are healthy."
    fi
    if [ "$count" -ne 1 ]; then
        fatal "Expected exactly one interface to own the default gateway ${gateway_ip}, found ${count} (${owners}).
The seeded default network must be the only owner: the legacy
${INSTALL_CHV_BRIDGE_NAME} bridge must not also carry that address. Remove the
legacy bridge and its persisted networkd/ifupdown config, then re-run the
installer (a plain re-run refuses while persistent data exists; use --wipe
only if the deployment is expendable)."
    fi
    info "Verified exactly one owner of the default gateway ${gateway_ip} (${owners})."
}

# -----------------------------------------------------------------------------
# Seed Dev Resources (default network + test VM)
# -----------------------------------------------------------------------------
seed_dev_resources() {
    local api_base="http://127.0.0.1:8080"

    if [ "$INSTALL_CHV_NO_BRIDGE" = "1" ]; then
        warn "Seeding the default network with INSTALL_CHV_NO_BRIDGE=1: the legacy"
        warn "host bridge/NAT bootstrap was skipped, so guests on the seeded network"
        warn "will have no external connectivity unless forwarding is provided out of band."
    fi

    info "Seeding dev resources via API..."

    # Wait for API to be healthy
    local attempt=1
    while [ $attempt -le 30 ]; do
        if curl -sf "${api_base}/health" &>/dev/null; then
            break
        fi
        sleep 1
        ((attempt++))
    done
    if [ $attempt -gt 30 ]; then
        fatal "Control plane API ${api_base} was not healthy within 30s, so the default network and test VM could not be seeded.
Seeding is part of the documented install: without it the host has no
default network. Check the service and re-run with --wipe:
  systemctl status chv-controlplane
  journalctl -u chv-controlplane -n 100"
    fi

    # Login as admin to get JWT token. Read the bootstrap password from the
    # 0600 root-only file written by seed_admin_user(); never embed credentials.
    local admin_pw
    admin_pw=$(cat "${CHV_CONFIG_DIR}/initial_admin_password" 2>/dev/null) || {
        fatal "Cannot read ${CHV_CONFIG_DIR}/initial_admin_password, so the default network and test VM could not be seeded.
The bootstrap admin password is written by seed_admin_user(); check the
installer log above and re-run with --wipe."
    }
    if [ -z "$admin_pw" ]; then
        fatal "${CHV_CONFIG_DIR}/initial_admin_password is empty, so the default network and test VM could not be seeded.
Check the installer log above and re-run with --wipe."
    fi
    local login_response
    # Credentials go over stdin, never curl's argv.
    login_response=$(printf '{"username":"admin","password":"%s"}' "$admin_pw" \
        | curl -sf -X POST "${api_base}/api/v1/auth/login" \
            -H "Content-Type: application/json" \
            --data-binary @- 2>/dev/null || true)
    if [ -z "$login_response" ]; then
        fatal "Failed to login as admin (${api_base}/api/v1/auth/login), so the default network and test VM could not be seeded.
Check that chv-controlplane is serving and re-run with --wipe:
  systemctl status chv-controlplane
  journalctl -u chv-controlplane -n 100"
    fi

    local token
    token=$(echo "$login_response" | grep -o '"token":"[^"]*"' | head -1 | sed 's/"token":"//;s/"//' || true)
    if [ -z "$token" ]; then
        fatal "Login succeeded but no session token was returned, so the default network and test VM could not be seeded.
Response: ${login_response}
Re-run with --wipe; if it recurs, file a bug with this response."
    fi

    # Derive network CIDR from bridge CIDR
    local bridge_ip="${INSTALL_CHV_BRIDGE_CIDR%/*}"
    local bridge_prefix="${INSTALL_CHV_BRIDGE_CIDR#*/}"
    local network_cidr="${bridge_ip%.*}.0/${bridge_prefix}"
    local gateway_ip="${bridge_ip}"

    # --- Create default network via API ---
    #
    # Every path that reaches this function has an empty control-plane database:
    # clean_previous_install() refuses a plain re-run while persistent data
    # exists, and --wipe removes the database. A failed create is therefore a
    # hard error. Falling back to the name "default" (the old behaviour) made
    # POST /v1/vms/create take its implicit-network branch: a node-scoped
    # network named "default" on the legacy chvbr0 bridge with the built-in
    # CIDR instead of the configured one. That either fails the gateway gate
    # with a misleading message or, when the CIDRs happen to coincide, passes
    # it while installing a network nobody asked for.
    local net_response net_id
    net_response=$(printf 'Authorization: Bearer %s\n' "$token" \
        | curl -sS -X POST "${api_base}/v1/networks/create" \
            -H "Content-Type: application/json" \
            -H @- \
            -d "{
                \"name\": \"default\",
                \"cidr\": \"${network_cidr}\",
                \"gateway\": \"${gateway_ip}\",
                \"dhcp_enabled\": true,
                \"ipam_mode\": \"internal\",
                \"is_default\": true
            }" 2>&1 || true)
    net_id=$(echo "$net_response" | grep -o '"network_id":"[^"]*"' | head -1 | sed 's/"network_id":"//;s/"//' || true)
    if [ -z "$net_id" ]; then
        fatal "Failed to create the seeded default network (${network_cidr}, gateway ${gateway_ip}).
Response: ${net_response}
Nothing was seeded, so this install is incomplete. Fix the control plane and
re-run with --wipe (a plain re-run refuses while the failed install's
database exists)."
    fi
    info "Default network created via API (id=${net_id}, ${network_cidr}, gateway ${gateway_ip})."

    # --- Create test VM via API ---
    #
    # A BFF-created network is fleet-wide (networks.node_id IS NULL) and has
    # no standalone materialization path: chv-nwd builds br-<id> and assigns
    # the gateway when a VM attaches, or when the agent replays VM-attached
    # topologies at startup. The attach below is therefore what creates the
    # seeded network's topology, so the rc.6 B3 single-owner gate runs after
    # it. (It used to run above, before any attach: on a fresh seed no owner
    # could exist yet, so every seeding install aborted with "found 0
    # (none)".) Each failure before the attach is fatal with its own cause,
    # because the alternative is an install that reports success with a
    # default network nothing serves.
    if [ ! -f "$BASE_IMAGE_PATH" ]; then
        fatal "Base image is missing at ${BASE_IMAGE_PATH}, so the test VM that attaches the seeded default network cannot be created.
Seeding cannot continue: the network would have no serving owner. The
download step above warned; check connectivity to ${BASE_IMAGE_URL}, place
the image at ${BASE_IMAGE_PATH} or /root/noble-server-cloudimg-${CHV_ARCH}.img,
then re-run with --wipe (or set INSTALL_CHV_NO_SEED=1 to skip seeding)."
    fi

    # Wait for node to reach TenantReady before attempting VM placement
    info "Waiting for node to reach TenantReady (up to 60s)..."
    attempt=1
    while [ $attempt -le 60 ]; do
        local nodes_json
        nodes_json=$(printf 'Authorization: Bearer %s\n' "$token" \
            | curl -sf -X POST "${api_base}/v1/nodes" \
                -H "Content-Type: application/json" \
                -H @- \
                -d '{}' 2>/dev/null || echo "")
        if echo "$nodes_json" | grep -q '"state":"TenantReady"'; then
            info "Node is TenantReady, proceeding with VM creation."
            break
        fi
        sleep 1
        ((attempt++))
    done
    if [ $attempt -gt 60 ]; then
        fatal "No node reached TenantReady within 60s, so the test VM that attaches the seeded default network was not created.
The network has no serving owner and this install is incomplete. Check:
  systemctl status chv-agent chv-nwd chv-stord
  journalctl -u chv-agent -n 100
Re-run with --wipe once the node reports TenantReady."
    fi

    local vm_response vm_id
    vm_response=$(printf 'Authorization: Bearer %s\n' "$token" \
        | curl -sS -X POST "${api_base}/v1/vms/create" \
            -H "Content-Type: application/json" \
            -H @- \
            -d "{
                \"display_name\": \"dev-vm-1\",
                \"cpu_count\": 1,
                \"memory_mb\": 512,
                \"image_ref\": \"${BASE_IMAGE_PATH}\",
                \"network_id\": \"${net_id}\",
                \"volume_size_gb\": 10,
                \"requested_by\": \"dev-install\"
            }" 2>&1 || true)
    vm_id=$(echo "$vm_response" | grep -o '"vm_id":"[^"]*"' | head -1 | sed 's/"vm_id":"//;s/"//' || true)
    if [ -z "$vm_id" ]; then
        fatal "Failed to create the test VM that attaches the seeded default network.
Response: ${vm_response}
Without the attach chv-nwd never materializes br-<id>/gateway, so this
install is incomplete. Fix the control plane and re-run with --wipe."
    fi
    info "Test VM created via API (id=${vm_id}, 1 CPU, 512 MB, 10 GB disk)."

    # rc.6 B3: fail the install if the gateway is owned twice (or never).
    # The attach above materializes the seeded network, but POST /v1/vms/create
    # only commits an accepted operation: the orchestrator dispatches on a 2 s
    # tick (up to three retries with 10/20/40 s backoff and a 30 s RPC timeout
    # each), and the agent seeds the 10 GB volume before it ensures the NIC.
    # The 300 s budget covers that chain on slow storage.
    assert_single_gateway_owner "${gateway_ip}" 300
}

# -----------------------------------------------------------------------------
# Node identity
# -----------------------------------------------------------------------------
# EnrollNode binds the inventory's asserted node_id to the mTLS peer identity
# (crates/chv-controlplane-service/src/server.rs). The installer's enrollment
# client certificate is therefore minted with CN/SAN = this node id, not the
# old shared CN=chv-agent value. Resolve the id before cert minting and reuse
# any id already recorded by a previous install so a reinstall/upgrade does
# not silently become a different node.
#
# Node ids are embedded in the certificate subject and DNS SAN. Accept the
# same contract as scripts/gen-node-bootstrap-cert.sh so a hand-minted
# bootstrap credential and an installer-minted one cannot disagree. The id
# must also fit one DNS SAN (<= 253 bytes).
valid_node_id() {
    local node_id="$1"
    [ -n "$node_id" ] && [ "${#node_id}" -le 253 ] || return 1
    [[ "$node_id" =~ ^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$ ]]
}

resolve_node_id() {
    local recorded=""
    if [ -n "$CHV_NODE_ID" ]; then
        valid_node_id "$CHV_NODE_ID" \
            || fatal "invalid node id '${CHV_NODE_ID}': expected 1-253 characters matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?"
        return 0
    fi

    if [ -f "$CHV_CONFIG_DIR/agent.toml" ]; then
        recorded="$(sed -n 's/^[[:space:]]*node_id[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' \
            "$CHV_CONFIG_DIR/agent.toml" | head -n1)"
    fi
    if [ -z "$recorded" ] && [ -f "$CHV_CONFIG_DIR/node-id" ]; then
        recorded="$(head -n1 "$CHV_CONFIG_DIR/node-id" | tr -d '[:space:]')"
    fi

    if [ -n "$recorded" ]; then
        CHV_NODE_ID="$recorded"
    else
        CHV_NODE_ID=$(uuidgen 2>/dev/null || cat /proc/sys/kernel/random/uuid 2>/dev/null || openssl rand -hex 16)
    fi
    [ -n "$CHV_NODE_ID" ] || fatal "could not determine or generate a node id"
    valid_node_id "$CHV_NODE_ID" \
        || fatal "invalid recorded node id '${CHV_NODE_ID}': expected 1-253 characters matching [A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?; fix $CHV_CONFIG_DIR/node-id or agent.toml"
    info "Node ID: ${CHV_NODE_ID}"

    # Persist it before any certificate is minted. The file survives the
    # config removal in clean_previous_install; --wipe removes /etc/chv as a
    # whole and therefore starts a genuinely new identity.
    ensure_chv_config_dir "$CHV_CONFIG_DIR"
    printf '%s\n' "$CHV_NODE_ID" > "$CHV_CONFIG_DIR/node-id"
    chmod 0644 "$CHV_CONFIG_DIR/node-id"
    chown root:"$CHV_USER" "$CHV_CONFIG_DIR/node-id" 2>/dev/null || true
}

# Print the identity the control plane will derive from a certificate: the
# first DNS SAN, falling back to the Subject CN. This mirrors node_id_from_cert()
# in crates/chv-controlplane-service/src/peer_identity.rs. Do not use
# `openssl x509 -checkhost`: on OpenSSL 3.0.13 it prints "does NOT match
# certificate" but still exits 0.
agent_client_cert_effective_node_id() {
    local cert="$1" identity=""
    identity="$(openssl x509 -in "$cert" -noout -ext subjectAltName 2>/dev/null \
        | tr ',' '\n' \
        | sed -n 's/^[[:space:]]*DNS:[[:space:]]*//p' \
        | head -n1)"
    if [ -z "$identity" ]; then
        identity="$(openssl x509 -in "$cert" -noout -subject -nameopt RFC2253 2>/dev/null \
            | sed 's/^subject=//' \
            | tr ',' '\n' \
            | sed -n 's/^CN=//p' \
            | head -n1)"
    fi
    [ -n "$identity" ] || return 1
    printf '%s\n' "$identity"
}

# True when the existing enrollment client cert names this node.
agent_client_cert_matches_node_id() {
    local cert="$1" node_id="$2" actual=""
    [ -s "$cert" ] || return 1
    actual="$(agent_client_cert_effective_node_id "$cert")" || return 1
    [ "$actual" = "$node_id" ]
}

# True when an existing bootstrap pair can be reused: it authenticates as this
# node, the private key belongs to the certificate, the certificate is inside
# its validity window, and (when available) it chains to the installed CA.
agent_client_cert_pair_reusable() {
    local cert="$1" key="$2" ca="$3" node_id="$4"
    local cert_pub="" key_pub="" cert_digest="" key_digest=""
    [ -s "$cert" ] && [ -s "$key" ] || return 1
    agent_client_cert_matches_node_id "$cert" "$node_id" || return 1
    openssl x509 -in "$cert" -noout -checkend 0 >/dev/null 2>&1 || return 1
    cert_pub="$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null)" || return 1
    key_pub="$(openssl pkey -in "$key" -pubout 2>/dev/null)" || return 1
    [ -n "$cert_pub" ] && [ -n "$key_pub" ] || return 1
    cert_digest="$(printf '%s\n' "$cert_pub" | openssl dgst -sha256 2>/dev/null)" || return 1
    key_digest="$(printf '%s\n' "$key_pub" | openssl dgst -sha256 2>/dev/null)" || return 1
    [ "$cert_digest" = "$key_digest" ] || return 1
    if [ -n "$ca" ]; then
        [ -s "$ca" ] || return 1
        openssl verify -CAfile "$ca" "$cert" >/dev/null 2>&1 || return 1
    fi
}

# -----------------------------------------------------------------------------
# Web UI/API edge TLS (D7): HTTPS on :443 by default, explicit plaintext opt-out
# -----------------------------------------------------------------------------
# edge_tls_enabled — true unless the operator explicitly opted out of the
# default TLS edge with INSTALL_CHV_PLAINTEXT_HTTP=1.
edge_tls_enabled() {
    [ "${INSTALL_CHV_PLAINTEXT_HTTP:-0}" != "1" ]
}

# edge_cert_san_value — host-facing SAN set: localhost/loopback plus this
# host's short hostname and primary local IP when valid.
edge_cert_san_value() {
    local san="DNS:localhost,IP:127.0.0.1" host local_ip
    host="$(hostname -s 2>/dev/null || hostname 2>/dev/null || true)"
    if [ -n "$host" ] && [ "$host" != "localhost" ] && is_dns_name "$host"; then
        san="${san},DNS:${host}"
    fi
    local_ip="$(get_local_ip 2>/dev/null || true)"
    if [ -n "$local_ip" ] && [ "$local_ip" != "127.0.0.1" ] && is_ip_literal "$local_ip"; then
        san="${san},IP:${local_ip}"
    fi
    printf '%s' "$san"
}

# _edge_cert_key_match CERT KEY — true when the certificate and private key
# are a matching pair (public-key DER digests agree).
_edge_cert_key_match() {
    local cert="$1" key="$2" cert_pub key_pub
    cert_pub="$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null \
        | openssl pkey -pubin -outform DER 2>/dev/null | sha256sum | awk '{print $1}')"
    key_pub="$(openssl pkey -in "$key" -pubout -outform DER 2>/dev/null \
        | sha256sum | awk '{print $1}')"
    [ -n "$cert_pub" ] && [ "$cert_pub" = "$key_pub" ]
}

# _edge_cert_time_valid CERT — unexpired and already valid (notBefore <= now).
_edge_cert_time_valid() {
    local cert="$1" start start_ts now
    openssl x509 -in "$cert" -noout -checkend 0 >/dev/null 2>&1 || return 1
    start="$(openssl x509 -in "$cert" -noout -startdate 2>/dev/null | sed 's/^notBefore=//')"
    [ -n "$start" ] || return 1
    start_ts="$(date -d "$start" +%s 2>/dev/null)" || return 1
    now="$(date +%s 2>/dev/null)" || return 1
    [ "$start_ts" -le "$now" ]
}

# validate_supplied_edge_tls — fail closed on operator-supplied edge cert/key:
# readable regular files, parseable PEM, unexpired/currently-valid certificate,
# matching pair, and a private key that is not world-readable. Never logs
# material.
validate_supplied_edge_tls() {
    local cert="$INSTALL_CHV_TLS_CERT" key="$INSTALL_CHV_TLS_KEY" key_mode
    command -v openssl >/dev/null 2>&1 \
        || fatal "openssl is required to validate INSTALL_CHV_TLS_CERT/INSTALL_CHV_TLS_KEY; install openssl and re-run"
    if [ -z "$cert" ] || [ -z "$key" ]; then
        fatal "INSTALL_CHV_TLS_CERT and INSTALL_CHV_TLS_KEY must be supplied together"
    fi
    if [ ! -f "$cert" ] || [ ! -r "$cert" ]; then
        fatal "INSTALL_CHV_TLS_CERT must be a readable regular file: ${cert}"
    fi
    if [ ! -f "$key" ] || [ ! -r "$key" ]; then
        fatal "INSTALL_CHV_TLS_KEY must be a readable regular file: ${key}"
    fi
    key_mode="$(stat -L -c '%a' "$key" 2>/dev/null || true)"
    case "$key_mode" in
        ''|*[!0-7]*) fatal "could not determine the mode of INSTALL_CHV_TLS_KEY: ${key}" ;;
        *) ;;
    esac
    if [ $(( 8#$key_mode & 0004 )) -ne 0 ]; then
        fatal "INSTALL_CHV_TLS_KEY must not be world-readable (mode ${key_mode}): ${key}"
    fi
    openssl x509 -in "$cert" -noout >/dev/null 2>&1 \
        || fatal "INSTALL_CHV_TLS_CERT is not a valid PEM certificate: ${cert}"
    openssl pkey -in "$key" -noout >/dev/null 2>&1 \
        || fatal "INSTALL_CHV_TLS_KEY is not a valid PEM private key: ${key}"
    _edge_cert_time_valid "$cert" \
        || fatal "INSTALL_CHV_TLS_CERT is expired or not yet valid: ${cert}"
    if ! _edge_cert_key_match "$cert" "$key"; then
        fatal "INSTALL_CHV_TLS_CERT and INSTALL_CHV_TLS_KEY do not match"
    fi
}

# ensure_edge_cert — produce /etc/chv/certs/edge.{crt,key} for the TLS edge.
# Operator-supplied material is validated then copied to installer-managed
# restricted paths (cert 0644 root, key 0600 root). Otherwise reuse a valid
# managed pair or mint one (signed by the CHV CA when present, self-signed
# otherwise). Material values are never logged.
ensure_edge_cert() {
    edge_tls_enabled || return 0

    local cert_dir="${CHV_CONFIG_DIR}/certs"
    local cert="${cert_dir}/edge.crt"
    local key="${cert_dir}/edge.key"

    mkdir -p "$cert_dir"
    chmod 750 "$cert_dir"
    chown root:"$CHV_USER" "$cert_dir" 2>/dev/null || true

    if [ -n "$INSTALL_CHV_TLS_CERT" ] || [ -n "$INSTALL_CHV_TLS_KEY" ]; then
        validate_supplied_edge_tls
        local tmp_crt="${cert}.new.$$" tmp_key="${key}.new.$$"
        (umask 077; install -m 0600 -o root -g root "$INSTALL_CHV_TLS_KEY" "$tmp_key") \
            || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to copy INSTALL_CHV_TLS_KEY to ${key}"; }
        install -m 0644 -o root -g root "$INSTALL_CHV_TLS_CERT" "$tmp_crt" \
            || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to copy INSTALL_CHV_TLS_CERT to ${cert}"; }
        mv -f "$tmp_crt" "$cert" || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to install ${cert}"; }
        mv -f "$tmp_key" "$key" || { rm -f "$tmp_crt" "$tmp_key"; fatal "failed to install ${key}"; }
        chmod 0644 "$cert"
        chmod 0600 "$key"
        chown root:root "$cert" "$key" 2>/dev/null || true
        info "Installed operator-supplied Web UI TLS certificate at ${cert} (key ${key}, mode 0600)."
        return 0
    fi

    if [ -s "$cert" ] && [ -s "$key" ] \
        && openssl x509 -in "$cert" -noout >/dev/null 2>&1 \
        && openssl pkey -in "$key" -noout >/dev/null 2>&1 \
        && _edge_cert_time_valid "$cert" \
        && _edge_cert_key_match "$cert" "$key"; then
        chmod 0644 "$cert"
        chmod 0600 "$key"
        chown root:root "$cert" "$key" 2>/dev/null || true
        info "Preserving existing Web UI TLS certificate at ${cert}."
        return 0
    fi

    info "Generating Web UI TLS certificate for the nginx edge..."
    local san ext_dir
    san="$(edge_cert_san_value)"
    ext_dir="$(mktemp -d "${TMPDIR:-/tmp}/chv-edge-cert.XXXXXX")" \
        || fatal "could not create a temporary directory for edge certificate generation"
    printf 'subjectAltName=%s\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' \
        "$san" > "${ext_dir}/edge.ext"

    if ! (umask 077; openssl genrsa -out "${ext_dir}/edge.key" 2048 2>/dev/null); then
        rm -rf "$ext_dir"
        fatal "failed to generate the Web UI TLS private key"
    fi

    # Sign with the host's CHV CA: all-in-one keeps it in certs/ca.crt; the
    # multi-host control-plane role keeps its server CA in pki/cp-server-ca.crt.
    local sign_ca="" sign_key=""
    if [ -s "${cert_dir}/ca.crt" ] && [ -s "${cert_dir}/ca.key" ]; then
        sign_ca="${cert_dir}/ca.crt"
        sign_key="${cert_dir}/ca.key"
    elif [ -s "${CHV_CONFIG_DIR}/pki/cp-server-ca.crt" ] \
        && [ -s "${CHV_CONFIG_DIR}/pki/cp-server-ca.key" ]; then
        sign_ca="${CHV_CONFIG_DIR}/pki/cp-server-ca.crt"
        sign_key="${CHV_CONFIG_DIR}/pki/cp-server-ca.key"
    fi

    if [ -n "$sign_ca" ]; then
        openssl req -new -key "${ext_dir}/edge.key" \
            -out "${ext_dir}/edge.csr" \
            -subj "/O=CHV/CN=chv-edge" 2>/dev/null
        if ! openssl x509 -req -in "${ext_dir}/edge.csr" \
            -CA "$sign_ca" -CAkey "$sign_key" \
            -CAserial "${ext_dir}/edge.srl" -CAcreateserial \
            -out "${ext_dir}/edge.crt" \
            -days 825 -sha256 \
            -extfile "${ext_dir}/edge.ext" 2>/dev/null; then
            rm -rf "$ext_dir"
            fatal "failed to sign the Web UI TLS certificate with the CHV CA"
        fi
    else
        if ! openssl req -x509 -new -nodes -key "${ext_dir}/edge.key" \
            -sha256 -days 825 -out "${ext_dir}/edge.crt" \
            -subj "/O=CHV/CN=chv-edge" \
            -addext "basicConstraints=critical,CA:FALSE" \
            -addext "keyUsage=critical,digitalSignature,keyEncipherment" \
            -addext "extendedKeyUsage=serverAuth" \
            -addext "subjectAltName=${san}" 2>/dev/null; then
            rm -rf "$ext_dir"
            fatal "failed to generate the self-signed Web UI TLS certificate"
        fi
    fi

    install -m 0644 -o root -g root "${ext_dir}/edge.crt" "$cert" \
        || { rm -rf "$ext_dir"; fatal "failed to install ${cert}"; }
    (umask 077; install -m 0600 -o root -g root "${ext_dir}/edge.key" "$key") \
        || { rm -rf "$ext_dir"; fatal "failed to install ${key}"; }
    rm -rf "$ext_dir"
    chmod 0644 "$cert"
    chmod 0600 "$key"
    chown root:root "$cert" "$key" 2>/dev/null || true
    info "Generated Web UI TLS certificate at ${cert} (SAN: ${san})."
}

# configure_webui_env — /etc/chv/webui.env is loaded by the optional
# EnvironmentFile in chv-controlplane.service. Under TLS it pins
# CHV_COOKIE_SECURE=1 so session/hint cookies carry Secure; under the explicit
# plaintext opt-out the file is removed so cookies are not forced Secure over
# HTTP.
configure_webui_env() {
    local env_file="${CHV_CONFIG_DIR}/webui.env"
    if edge_tls_enabled; then
        (
            umask 027
            printf 'CHV_COOKIE_SECURE=1\n' > "$env_file"
        )
        chmod 0640 "$env_file"
        chown root:"$CHV_USER" "$env_file" 2>/dev/null || true
    else
        rm -f "$env_file"
    fi
}

# -----------------------------------------------------------------------------
# TLS Certificate Generation
# -----------------------------------------------------------------------------
generate_certs() {
    info "Generating TLS certificates..."

    # Write extension files to a real temp directory. Process substitution
    # (`-extfile <(...)`) is not safe here: when the installer re-execs through
    # sudo, sudo closes inherited descriptors >=3, so openssl would read an
    # already-closed /dev/fd path and silently mint a v1 or extension-less cert.
    local ext_dir
    ext_dir="$(mktemp -d "${TMPDIR:-/tmp}/chv-certs.XXXXXX")" \
        || fatal "could not create a temporary directory for certificate extensions"
    printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' \
        > "${ext_dir}/server.ext"
    printf 'keyUsage=digitalSignature\nextendedKeyUsage=clientAuth\nsubjectAltName=DNS:%s\n' \
        "$CHV_NODE_ID" > "${ext_dir}/agent.ext"

    chown root:"$CHV_USER" "$CHV_CONFIG_DIR"/certs
    chmod 750 "$CHV_CONFIG_DIR"/certs

    if [ ! -f "$CHV_CONFIG_DIR/certs/ca.key" ]; then
        openssl genrsa -out "$CHV_CONFIG_DIR/certs/ca.key" 4096 2>/dev/null
        openssl req -x509 -new -nodes -key "$CHV_CONFIG_DIR/certs/ca.key" \
            -sha256 -days 3650 -out "$CHV_CONFIG_DIR/certs/ca.crt" \
            -subj "/O=CHV/CN=chv-ca" \
            -addext "basicConstraints=critical,CA:TRUE" \
            -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null
        chmod 640 "$CHV_CONFIG_DIR/certs/ca.key"
        chmod 644 "$CHV_CONFIG_DIR/certs/ca.crt"
        chown root:"$CHV_USER" "$CHV_CONFIG_DIR/certs/ca.key" "$CHV_CONFIG_DIR/certs/ca.crt"
    fi

    if [ ! -f "$CHV_CONFIG_DIR/certs/server.key" ]; then
        openssl genrsa -out "$CHV_CONFIG_DIR/certs/server.key" 2048 2>/dev/null
        openssl req -new -key "$CHV_CONFIG_DIR/certs/server.key" \
            -out "$CHV_CONFIG_DIR/certs/server.csr" \
            -subj "/O=CHV/CN=chv-controlplane" 2>/dev/null
        openssl x509 -req -in "$CHV_CONFIG_DIR/certs/server.csr" \
            -CA "$CHV_CONFIG_DIR/certs/ca.crt" -CAkey "$CHV_CONFIG_DIR/certs/ca.key" \
            -CAcreateserial -out "$CHV_CONFIG_DIR/certs/server.crt" \
            -days 825 -sha256 \
            -extfile "${ext_dir}/server.ext" 2>/dev/null
        rm -f "$CHV_CONFIG_DIR/certs/server.csr"
        chmod 640 "$CHV_CONFIG_DIR/certs/server.key"
        chmod 644 "$CHV_CONFIG_DIR/certs/server.crt"
        chown root:"$CHV_USER" "$CHV_CONFIG_DIR/certs/server.key" "$CHV_CONFIG_DIR/certs/server.crt"
    fi

    # Agent client certificate (for mTLS to control plane). The bootstrap
    # credential must name the node id the inventory asserts; replace an old
    # CN=chv-agent cert on upgrade instead of leaving every enrollment to fail
    # closed at the peer/inventory binding check.
    local agent_crt="$CHV_CONFIG_DIR/certs/agent-client.crt"
    local agent_key="$CHV_CONFIG_DIR/certs/agent-client.key"
    if ! agent_client_cert_pair_reusable \
        "$agent_crt" "$agent_key" "$CHV_CONFIG_DIR/certs/ca.crt" "$CHV_NODE_ID"; then
        rm -f "$agent_crt" "$agent_key" "$CHV_CONFIG_DIR/certs/agent-client.csr"
        openssl genrsa -out "$agent_key" 2048 2>/dev/null
        openssl req -new -key "$agent_key" \
            -out "$CHV_CONFIG_DIR/certs/agent-client.csr" \
            -subj "/O=CHV/CN=${CHV_NODE_ID}" 2>/dev/null
        openssl x509 -req -in "$CHV_CONFIG_DIR/certs/agent-client.csr" \
            -CA "$CHV_CONFIG_DIR/certs/ca.crt" -CAkey "$CHV_CONFIG_DIR/certs/ca.key" \
            -CAcreateserial -out "$agent_crt" \
            -days 825 -sha256 \
            -extfile "${ext_dir}/agent.ext" 2>/dev/null
        rm -f "$CHV_CONFIG_DIR/certs/agent-client.csr"
        chmod 640 "$agent_key"
        chmod 644 "$agent_crt"
        chown root:"$CHV_USER" "$agent_key" "$agent_crt"
    fi
    rm -rf "$ext_dir"

    # Host-facing Web UI/API edge certificate (D7). All-in-one has the CHV CA
    # above; roles call ensure_edge_cert again from install_nginx.
    if edge_tls_enabled; then
        ensure_edge_cert
    fi
}

# -----------------------------------------------------------------------------
# Bridge and NAT network setup
# -----------------------------------------------------------------------------
# Guest egress needs forwarding and source NAT regardless of which device owns
# the default gateway. Extracted so the legacy bridge path and the
# chv-nwd-managed default network share one implementation.
enable_guest_forwarding() {
    local bridge_net="$1"

    # Enable IP forwarding
    sysctl -qw net.ipv4.ip_forward=1
    mkdir -p "${CHV_HOST_ETC}/sysctl.d"
    echo "net.ipv4.ip_forward=1" > "${CHV_HOST_ETC}/sysctl.d/99-chv-forward.conf"

    # NAT outbound traffic from the guest subnet
    if ! iptables -t nat -C POSTROUTING -s "${bridge_net}" ! -d "${bridge_net}" -j MASQUERADE 2>/dev/null; then
        iptables -t nat -A POSTROUTING -s "${bridge_net}" ! -d "${bridge_net}" -j MASQUERADE
    fi

    # Persist iptables rules (iptables-persistent / netfilter-persistent)
    if cmd_exists netfilter-persistent; then
        netfilter-persistent save 2>/dev/null || true
    elif cmd_exists iptables-save; then
        mkdir -p "${CHV_HOST_ETC}/iptables"
        iptables-save > "${CHV_HOST_ETC}/iptables/rules.v4"
    fi
}

setup_network() {
    # The legacy dev bootstrap: pre-create chvbr0 + NAT so the seeded default
    # network has external connectivity. Qualified networks are created via
    # the API and managed by chv-nwd (br-<id>, hashed past 15 chars); hosts
    # that do not want this convenience bridge can skip it with
    # INSTALL_CHV_NO_BRIDGE=1.
    if [ "$INSTALL_CHV_NO_BRIDGE" = "1" ]; then
        warn "Skipping legacy bridge/NAT bootstrap (INSTALL_CHV_NO_BRIDGE=1)."
        return 0
    fi

    local bridge_ip="${INSTALL_CHV_BRIDGE_CIDR%/*}"
    local bridge_prefix="${INSTALL_CHV_BRIDGE_CIDR#*/}"
    local bridge_net="${bridge_ip%.*}.0/${bridge_prefix}"

    # rc.6 blocker B3: the seeded default network is materialized by chv-nwd
    # on its own bridge with this exact gateway address. Creating the legacy
    # bridge here as well gives the host two owners of the /24 and routes
    # guest traffic to the dead one. Keep forwarding + NAT (nwd's bridge has
    # no uplink port of its own) and let chv-nwd own the gateway.
    if [ "${INSTALL_CHV_NO_SEED:-0}" != "1" ]; then
        info "Default network is seeded via the API: chv-nwd will own ${bridge_ip}; skipping the legacy ${INSTALL_CHV_BRIDGE_NAME} bridge/IP."
        # A re-run, or a host installed by rc.6 or earlier, may still carry the
        # legacy bridge, its persisted networkd/ifupdown config, and its NAT
        # rules. Remove all of it so the bridge does not return at the next
        # boot; forwarding + NAT are re-added below for nwd's bridge.
        remove_chv_bridge_and_nat "${INSTALL_CHV_BRIDGE_NAME}" "${bridge_net}"
        enable_guest_forwarding "${bridge_net}"
        return 0
    fi

    info "Setting up bridge network ${INSTALL_CHV_BRIDGE_NAME} (${INSTALL_CHV_BRIDGE_CIDR}) on ${INSTALL_CHV_BRIDGE_IFACE}..."

    # Create bridge if absent
    if ! ip link show "${INSTALL_CHV_BRIDGE_NAME}" &>/dev/null; then
        ip link add name "${INSTALL_CHV_BRIDGE_NAME}" type bridge
    fi
    ip link set "${INSTALL_CHV_BRIDGE_NAME}" up

    # Assign gateway IP to the bridge (idempotent)
    if ! ip addr show "${INSTALL_CHV_BRIDGE_NAME}" | grep -q "${bridge_ip}"; then
        ip addr add "${INSTALL_CHV_BRIDGE_CIDR}" dev "${INSTALL_CHV_BRIDGE_NAME}"
    fi

    # Attach host interface to the bridge if it exists and is not already a member
    if ip link show "${INSTALL_CHV_BRIDGE_IFACE}" &>/dev/null; then
        local current_master
        current_master=$(ip link show "${INSTALL_CHV_BRIDGE_IFACE}" | grep -o "master [^ ]*" | awk '{print $2}' || true)
        if [ "$current_master" != "${INSTALL_CHV_BRIDGE_NAME}" ]; then
            ip link set "${INSTALL_CHV_BRIDGE_IFACE}" master "${INSTALL_CHV_BRIDGE_NAME}"
            ip link set "${INSTALL_CHV_BRIDGE_IFACE}" up
        fi
    else
        warn "Interface ${INSTALL_CHV_BRIDGE_IFACE} not found — bridge created without upstream port."
        warn "Set INSTALL_CHV_BRIDGE_IFACE to an existing interface if you need external connectivity."
    fi

    # Forwarding and NAT are shared with the seeded-network path above.
    enable_guest_forwarding "${bridge_net}"

    # Persist bridge via systemd-networkd or a simple netplan/ifupdown snippet
    # We use a drop-in under ${CHV_HOST_ETC}/network/interfaces.d (ifupdown) if available,
    # otherwise write a systemd.network unit (networkd).
    if [ -d "${CHV_HOST_ETC}/network/interfaces.d" ]; then
        cat > "${CHV_HOST_ETC}/network/interfaces.d/chvbr0" <<EOF
auto ${INSTALL_CHV_BRIDGE_NAME}
iface ${INSTALL_CHV_BRIDGE_NAME} inet static
    address ${INSTALL_CHV_BRIDGE_CIDR}
    bridge_ports ${INSTALL_CHV_BRIDGE_IFACE}
    bridge_stp off
    bridge_fd 0
EOF
    else
        mkdir -p "${CHV_HOST_ETC}/systemd/network"
        cat > "${CHV_HOST_ETC}/systemd/network/10-${INSTALL_CHV_BRIDGE_NAME}.netdev" <<EOF
[NetDev]
Name=${INSTALL_CHV_BRIDGE_NAME}
Kind=bridge
EOF
        cat > "${CHV_HOST_ETC}/systemd/network/11-${INSTALL_CHV_BRIDGE_NAME}.network" <<EOF
[Match]
Name=${INSTALL_CHV_BRIDGE_NAME}

[Network]
Address=${INSTALL_CHV_BRIDGE_CIDR}
IPForward=yes
EOF
        cat > "${CHV_HOST_ETC}/systemd/network/12-${INSTALL_CHV_BRIDGE_IFACE}.network" <<EOF
[Match]
Name=${INSTALL_CHV_BRIDGE_IFACE}

[Network]
Bridge=${INSTALL_CHV_BRIDGE_NAME}
EOF
    fi

    info "Bridge ${INSTALL_CHV_BRIDGE_NAME} ready (${INSTALL_CHV_BRIDGE_CIDR}), NAT via ${INSTALL_CHV_BRIDGE_IFACE}."
}

# -----------------------------------------------------------------------------
# Configuration Files
# -----------------------------------------------------------------------------
install_configs() {
    info "Installing configuration files..."

    # The id was resolved and persisted before cert minting; keep it stable
    # across reinstall/upgrade. This is a no-op when already set.
    resolve_node_id

    JWT_SECRET=$(openssl rand -base64 32 | tr -d '=+/')

    cat > "$CHV_CONFIG_DIR/controlplane.toml" <<EOF
grpc_bind = "127.0.0.1:8443"
http_bind = "127.0.0.1:8080"
# Dedicated Prometheus listener (unauthenticated, loopback).
metrics_bind = "127.0.0.1:9103"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "${JWT_SECRET}"

[database]
url = "sqlite://${CHV_DB_PATH}"
migrations_dir = "${CHV_MIGRATIONS_DIR}"
max_connections = 4
min_connections = 1
acquire_timeout_secs = 5

[monitoring]
enabled = true
database_url = "sqlite://${CHV_DATA_DIR}/monitoring/monitoring.db"
migrations_dir = "${CHV_MONITORING_MIGRATIONS_DIR}"

[tls]
ca_cert_path = "${CHV_CONFIG_DIR}/certs/ca.crt"
ca_key_path = "${CHV_CONFIG_DIR}/certs/ca.key"
server_cert_path = "${CHV_CONFIG_DIR}/certs/server.crt"
server_key_path = "${CHV_CONFIG_DIR}/certs/server.key"
client_ca_path = "${CHV_CONFIG_DIR}/certs/ca.crt"

# Web UI static serving (#447, D3 target): the control plane serves
# the UI itself; nginx (install_nginx below) is a proxy-only edge.
[webui]
enabled = true
dir = "${CHV_UI_DIR}"
EOF
    chmod 640 "$CHV_CONFIG_DIR/controlplane.toml"
    chown root:"$CHV_USER" "$CHV_CONFIG_DIR/controlplane.toml"

    cat > "$CHV_CONFIG_DIR/agent.toml" <<EOF
socket_path = "/run/chv/agent/api.sock"
runtime_dir = "${CHV_DATA_DIR}/agent"
log_level = "info"
control_plane_addr = "https://127.0.0.1:8443"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "${CHV_DATA_DIR}/cache/agent-cache.json"
authority_mode = "core-managed"
core_store_path = "${CHV_DATA_DIR}/agent/core.db"
core_api_socket_path = "${CHV_RUN_DIR}/core/core-v1.sock"
core_archive_path = "${CHV_DATA_DIR}/agent/node-cache-v1.archive"
node_id = "${CHV_NODE_ID}"
metrics_bind = "127.0.0.1:9901"
storage_base_dir = "${CHV_DATA_DIR}/storage"
bootstrap_token_path = "${CHV_CONFIG_DIR}/bootstrap.token"
tls_cert_path = "/run/chv/agent/agent.crt"
tls_key_path = "/run/chv/agent/agent.key"
ca_cert_path = "${CHV_CONFIG_DIR}/certs/ca.crt"
console_bind = "127.0.0.1:8444"
jwt_secret = "${JWT_SECRET}"

# #376: preserve stord's path confinement across agent-supervisor
# respawns — mirrors stord.toml's path_allowlist below so a respawned
# stord keeps the operator's posture instead of running allow-all.
stord_path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]

# #385: respawn config fidelity — when the agent's supervisor has to
# respawn a dead stord, exec it with the operator's stord.toml below
# (validated: same socket) instead of generating a lossy config, so
# runtime_dir, backend_type, device_allowlist and [migration] survive
# the respawn. The agent user reads it via the chv-stord group.
stord_config_path = "${CHV_CONFIG_DIR}/stord.toml"

# #504: nwd respawn config fidelity — same pass-through for nwd: a
# respawned chv-nwd runs with the operator's nwd.toml below (validated:
# same socket) instead of a lossy generated config, so the [overlay],
# [ebpf] and [fabric] blocks survive the respawn. The agent user can
# read that file (it is installed root:chv 0640 below).
nwd_config_path = "${CHV_CONFIG_DIR}/nwd.toml"
EOF
    chmod 640 "$CHV_CONFIG_DIR/agent.toml"
    chown root:"$CHV_USER" "$CHV_CONFIG_DIR/agent.toml"

    cat > "$CHV_CONFIG_DIR/stord.toml" <<EOF
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "${CHV_DATA_DIR}/storage/localdisk"
log_level = "info"
# Dedicated Prometheus listener (unauthenticated, loopback).
metrics_bind = "127.0.0.1:9101"
path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]
device_allowlist = ["/dev/dm-*", "/dev/mapper/*"]
EOF
    chmod 640 "$CHV_CONFIG_DIR/stord.toml"
    chown root:chv-stord "$CHV_CONFIG_DIR/stord.toml"

    cat > "$CHV_CONFIG_DIR/nwd.toml" <<EOF
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"
# Dedicated Prometheus listener (unauthenticated, loopback).
metrics_bind = "127.0.0.1:9102"
# Bridge topology (bridge name, CIDR, upstream interface) is configured at
# runtime via gRPC topology specs from the control plane, not in this config
# file. The dev-resource seeder creates the default network via the API using
# INSTALL_CHV_BRIDGE_CIDR; nothing here reads the old bridge_* keys.
EOF
    chmod 640 "$CHV_CONFIG_DIR/nwd.toml"
    chown root:"$CHV_USER" "$CHV_CONFIG_DIR/nwd.toml"
}

# -----------------------------------------------------------------------------
# Credential Encryption Key (#335 / #336 / report finding H-7)
# -----------------------------------------------------------------------------
# The control plane derives an AES-256-GCM key from a dedicated 64-hex-char
# secret to encrypt S3/NetBox credentials at rest. The preferred source is
# /etc/chv/encryption.key (mode 0600, owned by the service user); the env file
# is only a compatibility shim pointing at it. Mint once and NEVER regenerate
# on reinstall: existing encrypted credentials would become unrecoverable.
# Legacy hosts with only CHV_ENCRYPTION_KEY=... in encryption.env are migrated
# by copying that value into the key file before rewriting the env file.

# Install a freshly minted key without clobbering a concurrent install: write a
# complete temp file (0600) and hard-link it into place. link(2) fails with
# EEXIST if another installer won the race, so the loser reads the winner's
# complete key instead of replacing it with a different one.
_chv_install_key_exclusive() {
    local key_file="$1" key="$2" tmp dir
    dir="${key_file%/*}"
    [ "$dir" != "$key_file" ] || dir="."
    # Sweep stale temps from an install killed between mktemp and link. Only
    # old files are removed so a concurrent live install's temp is untouched.
    find "$dir" -maxdepth 1 -type f -name 'encryption.key.tmp.*' -mmin +60 \
        -delete 2>/dev/null || true
    if ! tmp="$(mktemp "${key_file}.tmp.XXXXXX" 2>/dev/null)"; then
        fatal "failed to create a temporary credential encryption key file next to ${key_file}"
    fi
    if ! (
        umask 077
        printf '%s\n' "$key" > "$tmp"
    ); then
        rm -f "$tmp"
        fatal "failed to write the credential encryption key"
    fi
    if ln "$tmp" "$key_file" 2>/dev/null; then
        rm -f "$tmp"
        return 0
    fi
    rm -f "$tmp"
    if grep -qE '^[[:space:]]*[0-9a-fA-F]{64}[[:space:]]*$' "$key_file" 2>/dev/null; then
        info "Preserving credential encryption key file created by a concurrent install."
        return 0
    fi
    fatal "failed to install the credential encryption key at ${key_file} without overwriting an existing file; re-run the installer"
}

create_encryption_env() {
    _chv_key_file="$CHV_CONFIG_DIR/encryption.key"
    _chv_env_file="$CHV_CONFIG_DIR/encryption.env"

    if [ -f "$_chv_key_file" ]; then
        # Never regenerate — but validate what we are preserving: an empty or
        # malformed key file leaves credential writes fail-closed.
        if grep -qE '^[[:space:]]*[0-9a-fA-F]{64}[[:space:]]*$' "$_chv_key_file"; then
            info "Preserving existing credential encryption key file."
        else
            warn "Existing ${_chv_key_file} is empty or malformed;"
            warn "S3 credentials will be rejected (fail-closed) until it is fixed"
            warn "(write a 64-hex-char key, chmod 0600, restart chv-controlplane)."
        fi
    elif [ -f "$_chv_env_file" ]; then
        # Upgrade path: reuse the legacy env key verbatim so existing
        # ciphertexts remain readable, then switch the env file to a pointer.
        _chv_legacy_key="$(sed -n 's/^CHV_ENCRYPTION_KEY=\([0-9a-fA-F]\{64\}\)$/\1/p' \
            "$_chv_env_file" 2>/dev/null | head -n 1)"
        if [ -n "$_chv_legacy_key" ]; then
            info "Migrating existing credential encryption key to ${_chv_key_file}..."
            _chv_install_key_exclusive "$_chv_key_file" "$_chv_legacy_key"
        else
            warn "Existing ${_chv_env_file} is empty or malformed;"
            warn "S3 credentials will be rejected (fail-closed) until it is fixed"
            warn "(write a 64-hex-char key to ${_chv_key_file}, chmod 0600, restart chv-controlplane)."
            chmod 0600 "$_chv_env_file" 2>/dev/null || true
            return 0
        fi
    elif [ -n "${CHV_ENCRYPTION_KEY:-}" ]; then
        # Do not mint when an environment key is present but malformed: that
        # would silently re-key credentials encrypted under the original key.
        # The value is not copied to a key file; the daemon may still derive a
        # cipher from it (or reject credential writes), so old ciphertext stays
        # unreadable unless this is the key that wrote it.
        if ! printf '%s' "$CHV_ENCRYPTION_KEY" | grep -qE '^[0-9a-fA-F]{64}$'; then
            warn "CHV_ENCRYPTION_KEY is set but is not a 64-hex-char key;"
            warn "refusing to mint a new key, and the value is not written to"
            warn "${_chv_key_file}. The daemon may keep using the environment value"
            warn "(or reject credential writes), and stored credentials stay unreadable"
            warn "unless this is the key they were encrypted with. Supply the correct"
            warn "64-hex key, or unset CHV_ENCRYPTION_KEY for a genuinely new install."
            return 0
        fi
        info "Importing credential encryption key from CHV_ENCRYPTION_KEY..."
        _chv_install_key_exclusive "$_chv_key_file" "$CHV_ENCRYPTION_KEY"
    else
        info "Generating credential encryption key..."
        _chv_key="$(openssl rand -hex 32 2>/dev/null || true)"
        # Fail closed: command substitution swallows openssl's failure and
        # yields an empty string. Writing that would poison the key file — the
        # create-if-absent guard above would then preserve the empty key on
        # every future run, silently disabling encryption forever.
        if ! printf '%s' "$_chv_key" | grep -qE '^[0-9a-f]{64}$'; then
            fatal "failed to generate the credential encryption key (openssl rand -hex 32); refusing to write an empty key — S3 credentials would be rejected with no warning"
        fi
        _chv_install_key_exclusive "$_chv_key_file" "$_chv_key"
    fi

    chmod 0600 "$_chv_key_file"
    # The service user must be able to read the 0600 file. The restrictive
    # mode (no group/world bits) is required by CredentialEncryption.
    chown "$CHV_USER:$CHV_USER" "$_chv_key_file" 2>/dev/null || true

    # Compatibility shim: chv-controlplane.service loads this file via
    # EnvironmentFile. It contains only a path, never key material, and the
    # store's precedence (file > env) keeps legacy env-key hosts working until
    # this migration runs.
    (
        umask 077
        printf 'CHV_ENCRYPTION_KEY_FILE=%s\n' "$_chv_key_file" > "$_chv_env_file"
    )
    chmod 0600 "$_chv_env_file"
}

# -----------------------------------------------------------------------------
# Bootstrap Token (written to file; control plane reads it on startup)
# -----------------------------------------------------------------------------
create_bootstrap_token() {
    info "Creating bootstrap token..."

    BOOTSTRAP_TOKEN=$(openssl rand -hex 32)
    printf '%s' "$BOOTSTRAP_TOKEN" > "$CHV_CONFIG_DIR/bootstrap.token"
    chmod 640 "$CHV_CONFIG_DIR/bootstrap.token"
    chown root:"$CHV_USER" "$CHV_CONFIG_DIR/bootstrap.token"
}

# -----------------------------------------------------------------------------
# systemd Services
# -----------------------------------------------------------------------------
install_systemd_services() {
    info "Installing systemd services..."

    # Install the canonical unit files verbatim — the same content the .deb
    # packages ship (packaging/systemd/, mirrored into docs/examples/systemd/
    # and the release tarball's systemd/). This is deliberately a copy from a
    # single source of truth: install.sh previously embedded its own unit
    # definitions, which drifted into the stale pre-#323/#328 model (stord as
    # the isolated chv-stord user with legacy capabilities, nwd as root with
    # no hardening) and shadowed the packaged units in /etc/systemd/system.
    local unit_src=""
    if [ -f "${EXTRACT_DIR}/systemd/chv-agent.service" ]; then
        unit_src="${EXTRACT_DIR}/systemd"
    elif [ -f "${SCRIPT_DIR}/../packaging/systemd/chv-agent.service" ]; then
        # Running from a repository checkout (dev mode).
        unit_src="${SCRIPT_DIR}/../packaging/systemd"
    else
        fatal "canonical systemd units not found (looked in ${EXTRACT_DIR}/systemd and ${SCRIPT_DIR}/../packaging/systemd); refusing to fall back to stale embedded copies"
    fi
    info "Installing systemd units from: ${unit_src}"

    # Install into the vendor directory (the same path the packages use) and
    # stage a tarball-owned copy so package removal can restore a standalone
    # install. Then clear pristine legacy /etc copies left by older
    # installers; operator-modified units are preserved and reported.
    if chv_load_systemd_unit_layout; then
        chv_install_tarball_units "$unit_src" "$CHV_SYSTEMD_UNIT_LAYOUT_LIB" \
            || fatal "failed to install canonical systemd units into ${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
        chv_remove_legacy_etc_units || true
    else
        warn "systemd unit layout helper not found; using the non-shadowing vendor layout"
        chv_install_units_vendor_fallback "$unit_src" \
            || fatal "failed to install canonical systemd units into ${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
        chv_remove_legacy_etc_units_fallback "$unit_src"
    fi

    # Same tmpfiles entry the .deb ships (#324): creates /run/netns with the
    # ownership/mode the hardened chv-nwd unit requires. Install the config
    # so it survives reboots, then apply it immediately so the units can
    # start without one. Fail closed like the units above: without this
    # entry the chv-nwd unit cannot start (ReadWritePaths=/run/netns).
    local tmpfiles_src=""
    if [ -f "${EXTRACT_DIR}/tmpfiles/chv-node.conf" ]; then
        tmpfiles_src="${EXTRACT_DIR}/tmpfiles/chv-node.conf"
    elif [ -f "${SCRIPT_DIR}/../packaging/tmpfiles/chv-node.conf" ]; then
        tmpfiles_src="${SCRIPT_DIR}/../packaging/tmpfiles/chv-node.conf"
    fi
    if [ -n "$tmpfiles_src" ]; then
        mkdir -p "$CHV_TMPFILES_DIR"
        install -m 0644 "$tmpfiles_src" "${CHV_TMPFILES_DIR}/chv-node.conf"
        # Fail closed on invocation/config errors (previously
        # '2>/dev/null || true' swallowed even those). Caveat:
        # systemd-tmpfiles can exit 0 while skipping individual entries
        # for some failure classes — the qual legs' /run/netns mode/owner
        # assertions bound that residual gap.
        if ! systemd-tmpfiles --create "${CHV_TMPFILES_DIR}/chv-node.conf" \
            >/dev/null 2>&1; then
            fatal "systemd-tmpfiles --create failed for chv-node.conf; the chv-nwd unit cannot start without /run/netns"
        fi
    else
        fatal "canonical tmpfiles entry not found (looked in ${EXTRACT_DIR}/tmpfiles and ${SCRIPT_DIR}/../packaging/tmpfiles); the chv-nwd unit cannot start without /run/netns"
    fi

    if command -v systemctl >/dev/null 2>&1; then
        systemctl daemon-reload
    fi
}

# -----------------------------------------------------------------------------
# nginx Setup (proxy-only edge: forwards UI/API + proxies /ws/)
# -----------------------------------------------------------------------------
install_nginx() {
    info "Configuring nginx..."

    if edge_tls_enabled; then
        ensure_edge_cert
        configure_webui_env
    else
        warn "INSECURE: INSTALL_CHV_PLAINTEXT_HTTP=1 — serving the Web UI/API over plaintext HTTP on :80; TLS, HSTS, and Secure cookies are disabled."
        configure_webui_env
    fi

    mkdir -p "${CHV_NGINX_DIR}/conf.d" \
        "${CHV_NGINX_DIR}/sites-available" \
        "${CHV_NGINX_DIR}/sites-enabled"
    chmod 0755 "${CHV_NGINX_DIR}/conf.d" \
        "${CHV_NGINX_DIR}/sites-available" \
        "${CHV_NGINX_DIR}/sites-enabled"

    cat > "${CHV_NGINX_DIR}/conf.d/chv-websocket-map.conf" <<'EOF'
map $http_upgrade $connection_upgrade {
    default upgrade;
    '' close;
}
EOF
    chmod 0644 "${CHV_NGINX_DIR}/conf.d/chv-websocket-map.conf"

    # LEGACY create-once drop-in: old direct-to-agent console map.
    #
    # The managed console/boot-log path proxies /ws/vms/... unchanged to the
    # BFF on 127.0.0.1:8080 and routes over the existing agent mTLS gRPC/UDS
    # channel; it does NOT reference $ws_backend or require per-node :8444
    # entries. This file is still created only when absent and preserved on
    # installer reruns so operators who still rely on legacy direct-agent
    # routing do not lose mappings. Marked deprecated: remove it once no
    # legacy mapping depends on it. Keep exactly one map block here (valid in
    # nginx http context) so legacy configurations remain syntactically valid.
    local console_backends_conf="${CHV_NGINX_DIR}/conf.d/chv-console-backends.conf"
    if [ ! -e "$console_backends_conf" ] && [ ! -L "$console_backends_conf" ]; then
        cat > "$console_backends_conf" <<'EOF'
# CHV LEGACY serial-console backend map for nginx (managed by install.sh).
# DEPRECATED: the managed /ws/vms/... path now proxies to the BFF at
# 127.0.0.1:8080 and routes to the owning agent over the existing mTLS/UDS
# gRPC channel. This create-once file is preserved across installer reruns
# for legacy direct-agent compatibility only; it is not referenced by the
# managed site, is not required, and no per-node IP:8444 entries are required.
# Remove it once no legacy mapping depends on it.
#
# Old direct mode routes /ws/vms/{node_id}/... to that node's agent console
# backend. The default remains the single-host loopback agent. For legacy
# multi-host setups, add one regex entry per compute node using its
# nodes.node_id value and a console endpoint reachable from this nginx host.
#
# Map values MUST be IP:port literals (for example 192.168.1.10:8444).
# proxy_pass http://$ws_backend has no nginx resolver configured, so a
# hostname value fails at request time with 502 "no resolver defined".
#
# Map keys are PCRE regexes matched against the raw $request_uri (path plus
# query string), evaluated top-to-bottom. Node ids accepted by the installers
# and minted by scripts/gen-node-bootstrap-cert.sh match
# ^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$; among those characters only '.'
# is a PCRE metacharacter, so escape it as '\.' (for example node\.1). The
# control-plane NodeId/enrollment path does not enforce that character set:
# for an existing or hand-minted node id containing other PCRE
# metacharacters, escape every PCRE metacharacter in the map key and validate
# with nginx -t. Use canonical unencoded node ids in URLs:
# percent-encoded variants (for example node%2D1) do not match and fall
# through to default.
#
# Security (ADR-029): console_bind remains 127.0.0.1:8444 by default and must
# never be exposed on untrusted networks. Legacy direct-agent routing requires
# explicit default-off `console_legacy_direct_enabled = true` opt-in plus
# operator firewall/TLS work and is discouraged; the managed path uses only
# the existing management mTLS port (:9443, restricted to the
# control-plane/management network) or the single-host Unix socket.
map $request_uri $ws_backend {
    default 127.0.0.1:8444;

    # Legacy per-node examples (uncomment and adapt; values are IP:port literals):
    # ~^/ws/vms/node-1/ 192.168.1.10:8444;
    # ~^/ws/vms/node-2/ 192.168.1.11:8444;
    # ~^/ws/vms/node\.3/ 192.168.1.12:8444;
}
EOF
        chmod 0644 "$console_backends_conf"
        if [ "$(id -u)" -eq 0 ]; then
            chown root:root "$console_backends_conf"
        fi
    else
        info "Preserving existing legacy console backend map: ${console_backends_conf}"
    fi
    if [ "$(id -u)" -eq 0 ]; then
        chown root:root "${CHV_NGINX_DIR}/conf.d/chv-websocket-map.conf"
    fi

    # D3 target (#447): the control plane binary serves the UI itself
    # ([webui] enabled in the generated controlplane.toml), so nginx is
    # a PROXY-ONLY edge — the static root, try_files/SPA fallback, and
    # Cache-Control locations now live in the binary
    # (crates/chv-controlplane-service/src/api/router.rs). The same-origin
    # /ws/vms/... browser route is also served by the BFF on the existing
    # HTTP listener and bridged to the owning agent over the existing mTLS
    # gRPC (:9443) or single-host Unix socket — no new node port and no
    # per-node :8444 map is needed on the managed path.
    #
    # D7 default: TLS terminates here on :443 with the installer-managed
    # edge certificate; :80 only redirects to HTTPS. The explicit plaintext
    # opt-out serves the same proxy-only site on :80 without TLS/HSTS.
    if edge_tls_enabled; then
        sed -e "s|__CHV_EDGE_CERT__|${CHV_CONFIG_DIR}/certs/edge.crt|g" \
            -e "s|__CHV_EDGE_KEY__|${CHV_CONFIG_DIR}/certs/edge.key|g" \
            > "${CHV_NGINX_DIR}/sites-available/chv" <<'EOF'
server {
    listen 80;
    server_name _;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl;
    server_name _;

    ssl_certificate __CHV_EDGE_CERT__;
    ssl_certificate_key __CHV_EDGE_KEY__;
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_prefer_server_ciphers off;
    # HSTS is emitted only when the TLS edge is active.
    add_header Strict-Transport-Security "max-age=31536000" always;

    # Internal control-plane management routes (for example
    # /internal/bootstrap-token) are unauthenticated and protected only by a
    # handler-side loopback check. Proxying them would make nginx the peer, so
    # the loopback check would pass for any remote caller. Never expose them
    # through the edge.
    location ^~ /internal/ {
        return 404;
    }

    # Everything (UI + BFF/API) from the control plane binary.
    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # Same-origin WebSocket bridge for the VM serial console (wss:// through
    # this TLS edge). The BFF returns /ws/vms/{node_id}/{vm_id}/console and
    # carries the short-lived single-use node-scoped ticket in the
    # Sec-WebSocket-Protocol header (#660), never in the URL. Forward the URI
    # UNCHANGED to the BFF on the existing HTTP listener: do not rewrite or
    # strip the node id, and do not route directly to agent :8444. The BFF
    # validates the ticket and VM ownership, resolves the owning node, and
    # streams to the agent over the existing mTLS gRPC (:9443, restricted to
    # the control-plane/management network) or single-host Unix socket.
    # console_bind remains 127.0.0.1:8444 by default and must never be
    # exposed; the legacy chv-console-backends.conf map is not used here.
    location ~ ^/ws/vms/[^/]+/[^/]+/console$ {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }

    gzip on;
    gzip_types text/plain text/css application/json application/javascript text/xml application/xml+rss text/javascript;
}
EOF
    else
        cat > "${CHV_NGINX_DIR}/sites-available/chv" <<'EOF'
server {
    listen 80;
    server_name _;

    # Internal control-plane management routes (for example
    # /internal/bootstrap-token) are unauthenticated and protected only by a
    # handler-side loopback check. Proxying them would make nginx the peer, so
    # the loopback check would pass for any remote caller. Never expose them
    # through the edge.
    location ^~ /internal/ {
        return 404;
    }

    # Everything (UI + BFF/API) from the control plane binary.
    location / {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }

    # Same-origin WebSocket bridge for the VM serial console. The BFF returns
    # /ws/vms/{node_id}/{vm_id}/console and carries the short-lived single-use
    # node-scoped ticket in Sec-WebSocket-Protocol (#660), never in the URL.
    # Forward the URI UNCHANGED to the BFF on the existing HTTP listener; do
    # not rewrite/strip the node id or route directly to agent :8444. The BFF
    # validates ticket/ownership and streams to the owning agent over the
    # existing mTLS gRPC (:9443) or single-host Unix socket. console_bind
    # remains 127.0.0.1:8444 by default and must never be exposed; the legacy
    # chv-console-backends.conf map is not used here.
    location ~ ^/ws/vms/[^/]+/[^/]+/console$ {
        proxy_pass http://127.0.0.1:8080;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }

    gzip on;
    gzip_types text/plain text/css application/json application/javascript text/xml application/xml+rss text/javascript;
}
EOF
    fi

    rm -f "${CHV_NGINX_DIR}/sites-enabled/default"
    ln -sf "${CHV_NGINX_DIR}/sites-available/chv" "${CHV_NGINX_DIR}/sites-enabled/chv"

    nginx -t || fatal "nginx configuration test failed"
    systemctl restart nginx
}

# -----------------------------------------------------------------------------
# Start Services and Wait for Enrollment
# -----------------------------------------------------------------------------
start_services() {
    info "Enabling and starting CHV services..."

    # Phase 1: Start controlplane briefly to run migrations and create schema
    systemctl enable --now chv-controlplane

    info "Waiting for control plane to apply database migrations (up to 30s)..."
    local attempt=1
    while [ $attempt -le 30 ]; do
        if curl -sf "http://127.0.0.1:8080/health" &>/dev/null; then
            info "Control plane API is up (migrations applied)."
            break
        fi
        sleep 1
        ((attempt++))
    done
    if [ $attempt -gt 30 ]; then
        fatal "Control plane did not become healthy within 30s. Check: journalctl -u chv-controlplane -n 50"
    fi

    # Phase 2: Seed bootstrap token via HTTP API (no restart needed).
    # This avoids WAL contention between system sqlite3 and the bundled SQLite
    # in the controlplane process (which caused SQLITE_IOERR_SHORT_READ error 522).
    info "Seeding bootstrap token via API..."
    local seed_response
    # Pipe the one-time token body on stdin: never put it in curl's argv.
    seed_response=$(printf '{"token": "%s", "description": "All-in-one installer", "one_time_use": true}' \
        "$BOOTSTRAP_TOKEN" \
        | curl -sf -X POST "http://127.0.0.1:8080/internal/bootstrap-token" \
            -H "Content-Type: application/json" \
            --data-binary @- 2>/dev/null) || true

    if echo "$seed_response" | grep -q '"status":"ok"'; then
        info "Bootstrap token seeded via API successfully."
    else
        # Fallback: stop controlplane, use sqlite3 CLI, then restart.
        # This path handles older controlplane builds that lack the /internal/bootstrap-token endpoint.
        warn "API seeding failed (response: ${seed_response:-empty}), falling back to sqlite3 CLI..."
        systemctl stop chv-controlplane
        sleep 1

        info "Inserting bootstrap token into database via sqlite3..."
        local token_hash
        token_hash=$(printf '%s' "$BOOTSTRAP_TOKEN" | sha256sum | awk '{print $1}')
        local expires
        expires=$(date -u -d "+1 hour" '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null \
                  || date -u -v+1H '+%Y-%m-%dT%H:%M:%SZ' 2>/dev/null \
                  || echo "")
        if ! cmd_exists sqlite3; then
            fatal "sqlite3 is required to seed bootstrap tokens. Install sqlite3 or rerun without INSTALL_CHV_SKIP_DEPS=1."
        fi
        # The sqlite3 CLI has no positional `?` binding: placeholders are left
        # unbound and the statement aborts. Both values are generated locally
        # and constrained (sha256 hex, fixed timestamp format), so inline them
        # as SQL literals after validating the shapes.
        if [ "${#token_hash}" -ne 64 ] || [ -n "${token_hash//[0-9a-f]/}" ]; then
            fatal "Internal error: bootstrap token hash is not a 64-character hex digest."
        fi
        case "$expires" in
            ""|????-??-??T??:??:??Z) ;;
            *) fatal "Internal error: unexpected bootstrap token expiry '${expires}'." ;;
        esac
        chv_sqlite "${CHV_DB_PATH}" \
            "INSERT OR REPLACE INTO bootstrap_tokens
             (token_hash, description, one_time_use, used_at, expires_at, created_at, updated_at)
             VALUES ('${token_hash}', 'All-in-one installer', 1, NULL,
                     NULLIF('${expires}', ''),
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'),
                     strftime('%Y-%m-%dT%H:%M:%SZ','now'));"

        local seeded_tokens
        seeded_tokens=$(chv_sqlite "${CHV_DB_PATH}" \
            "SELECT COUNT(*) FROM bootstrap_tokens WHERE token_hash='${token_hash}';" 2>/dev/null || echo "0")
        if [ "${seeded_tokens}" -lt 1 ] 2>/dev/null; then
            fatal "Failed to seed bootstrap token in ${CHV_DB_PATH}."
        fi
        ensure_chv_db_ownership

        # Restart controlplane after sqlite3 seeding
        info "Restarting control plane..."
        systemctl start chv-controlplane
        attempt=1
        while [ $attempt -le 30 ]; do
            if curl -sf "http://127.0.0.1:8080/health" &>/dev/null; then
                info "Control plane API is up."
                break
            fi
            sleep 1
            ((attempt++))
        done
        if [ $attempt -gt 30 ]; then
            fatal "Control plane did not become healthy after restart. Check: journalctl -u chv-controlplane -n 50"
        fi
    fi

    # Delete only the legacy enrollment cache. Core prerequisites, core.db, and
    # its persistent runtime lease are deliberately retained.
    rm -f "${CHV_DATA_DIR}/cache/agent-cache.json"

    # Pre-place agent client cert so mTLS works immediately
    mkdir -p /run/chv/agent
    cp "$CHV_CONFIG_DIR/certs/agent-client.crt" /run/chv/agent/agent.crt
    cp "$CHV_CONFIG_DIR/certs/agent-client.key" /run/chv/agent/agent.key
    cp "$CHV_CONFIG_DIR/certs/ca.crt" /run/chv/agent/ca.crt
    chown "$CHV_USER":"$CHV_USER" /run/chv/agent/agent.crt /run/chv/agent/agent.key /run/chv/agent/ca.crt
    chmod 640 /run/chv/agent/agent.key

    # Ensure storage directory ownership is correct before starting stord.
    # stord runs as the 'chv' service user (see the packaged
    # chv-stord.service): its API socket is 0600 with chv-agent as the only
    # client, and cloud-hypervisor (spawned by the agent as 'chv') must
    # read/write volume files. The chv:chv-stord 0770 contract matches
    # setup_user_and_dirs() and the .deb postinst (#323).
    if [ -d "$CHV_DATA_DIR/storage" ]; then
        chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/storage" 2>/dev/null || true
        chmod 770 "$CHV_DATA_DIR/storage" "$CHV_DATA_DIR/storage/localdisk" "$CHV_DATA_DIR/storage/lvm" 2>/dev/null || true
    fi
    mkdir -p "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true
    chown "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR/agent" 2>/dev/null || true
    chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true
    chmod 700 "$CHV_DATA_DIR/agent" 2>/dev/null || true
    chmod 775 "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true

    systemctl enable --now chv-stord chv-nwd
    systemctl enable --now chv-agent

    # We intentionally do NOT wait for enrollment or TenantReady here.
    # start_services() runs before seed_admin_user(), so the admin password
    # file does not exist yet and we have no way to authenticate with the
    # BFF.  seed_dev_resources() performs its own TenantReady wait (60s)
    # before attempting VM creation, which is sufficient.
    info "Agent started.  Giving it a few seconds to begin enrollment..."
    sleep 5
}

# -----------------------------------------------------------------------------
# Seed the bootstrap admin user with a randomly-generated password.
#
# As of CHV 0.2.x, the SQL migrations no longer ship a default 'admin/admin'
# credential. This function:
#   1. Generates a 24-char URL-safe random password (openssl).
#   2. Bcrypts it at cost 12 (matching the cost used historically in 0008).
#   3. Inserts a single 'admin' row into the users table with
#      must_change_password=1 (see migration 0044).
#   4. Writes the plaintext to /etc/chv/initial_admin_password (mode 0600,
#      root-owned) and prints it ONCE in a stdout banner.
#
# Idempotent: if the admin user already exists in the DB, this is a no-op.
# Hard-fails if no bcrypt implementation is available; never falls back to
# a known/weak password.
# -----------------------------------------------------------------------------
seed_admin_user() {
    local pw_file="${CHV_CONFIG_DIR}/initial_admin_password"
    local db_path="${CHV_DB_PATH}"

    info "Seeding bootstrap admin user..."

    if ! cmd_exists sqlite3; then
        fatal "sqlite3 not available — cannot seed admin user. Install sqlite3 package."
    fi

    # Idempotency: if the admin user already exists, do nothing. We talk to the
    # SQLite DB directly because the API requires authentication (the very
    # thing we're bootstrapping). Reads and writes run as the service user and
    # with the control plane stopped (see chv_sqlite_offline) so SQLite never
    # leaves root-owned WAL sidecars (#669) or unlinks the WAL the running
    # service still has open.
    if [ -f "$db_path" ] && \
       [ "$(chv_sqlite_offline "$db_path" "SELECT COUNT(*) FROM users WHERE username = 'admin';" 2>/dev/null)" = "1" ]; then
        info "Admin user already exists — skipping seed."
        return 0
    fi

    # 18 bytes of entropy → 24 chars after base64; replace '+/' with '-_' for
    # URL-safety so operators can paste the password into URL query strings.
    local plaintext_pw
    plaintext_pw=$(openssl rand -base64 18 | tr -d '\n' | tr '+/' '-_')
    if [ -z "$plaintext_pw" ]; then
        fatal "Failed to generate random password (openssl rand failed)."
    fi

    # Bcrypt cost 12 matches the hashes that earlier migrations shipped, so
    # password verification cost stays consistent across upgrades.
    local hashed_pw=""
    if python3 -c 'import bcrypt' 2>/dev/null; then
        hashed_pw=$(printf '%s\n' "$plaintext_pw" | python3 -c '
import bcrypt, sys
pw = sys.stdin.buffer.readline().rstrip(b"\n")
print(bcrypt.hashpw(pw, bcrypt.gensalt(rounds=12)).decode("utf-8"))
')
    elif cmd_exists htpasswd; then
        # htpasswd emits '$2y$' which bcrypt verifiers accept identically to '$2b$'.
        # Password goes over stdin (-i), never the process argv.
        hashed_pw=$(printf '%s\n' "$plaintext_pw" | htpasswd -niBC 12 admin | sed 's/^admin://')
    else
        fatal "Neither python3-bcrypt nor htpasswd available — cannot bcrypt admin password. Install one of: 'pip3 install bcrypt' or 'apt install apache2-utils' (Debian/Ubuntu) / 'dnf install httpd-tools' (RHEL/Fedora)."
    fi

    if [ -z "$hashed_pw" ]; then
        fatal "Bcrypt produced empty hash — refusing to seed admin user."
    fi

    # Fixed user_id for predictability across reinstalls (matches the value
    # historically used by migration 0008).
    local admin_user_id="00000000-0000-0000-0000-000000000001"

    # The SQL is delivered via heredoc with the surrounding shell expanding
    # ${admin_user_id} and ${hashed_pw}. The bcrypt hash contains '$' but those
    # are protected by the surrounding single quotes inside the SQL itself
    # (heredoc expands shell vars but the SQL parser sees the literal string).
    if ! chv_sqlite_offline "$db_path" <<SQL
INSERT INTO users (user_id, username, password_hash, role, display_name, must_change_password, created_at, updated_at)
VALUES ('${admin_user_id}', 'admin', '${hashed_pw}', 'admin', 'Administrator', 1,
        strftime('%Y-%m-%dT%H:%M:%SZ','now'),
        strftime('%Y-%m-%dT%H:%M:%SZ','now'));
SQL
    then
        fatal "Failed to insert bootstrap admin row into ${db_path}."
    fi
    ensure_chv_db_ownership

    # Atomically create the credential file with strict perms BEFORE writing
    # the plaintext, so there is no window where the file exists with permissive
    # default umask perms.
    install -m 0600 -o root -g root /dev/null "$pw_file"
    printf '%s\n' "$plaintext_pw" > "$pw_file"
    chmod 0600 "$pw_file"

    cat <<BANNER

================================================================================
  CHV Bootstrap Admin Credentials
================================================================================
  Username:      admin
  Password:      ${plaintext_pw}
  Stored at:     ${pw_file} (mode 0600, root only)
  Rotation:      Required on first login (must_change_password=1).

  RECORD THIS PASSWORD NOW. It will not be displayed again.
================================================================================

BANNER
}

# -----------------------------------------------------------------------------
# Wipe Deployment (--wipe flag: full teardown, including authority state)
# -----------------------------------------------------------------------------
# rc.6 blocker B5: `--wipe` deletes /etc/chv/agent.toml and install_configs
# mints a fresh node_id, but the Core store is keyed to the node_id it was
# created with. Retaining core.db made the new agent crash-loop on
# Identity(Conflict). Remove the whole identity-bound authority namespace
# after every process is stopped so a wiped deployment starts coherent.
# (Normal stop/restart paths must never call this while Core is live.)
remove_agent_authority_state() {
    local agent_dir="${CHV_DATA_DIR}/agent"
    rm -f "${agent_dir}/core.db" \
          "${agent_dir}/core.db-wal" \
          "${agent_dir}/core.db-shm" \
          "${agent_dir}/core.db-journal" \
          "${agent_dir}/.core.db.cellhv-runtime-authority.lease" \
          "${agent_dir}/node-cache-v1.archive" \
          "${agent_dir}/.node-cache-v1.archive.cellhv-authority.lock"
    # The managed enrollment identity is identity-bound authority state.
    # Keeping it across `--wipe` made the agent adopt the retired generation
    # (and its old node CA) instead of redeeming the fresh bootstrap
    # credential, so enrollment failed closed. A wipe discards /etc/chv and
    # regenerates the node identity; the cached managed generation must go
    # with it.
    rm -rf "${agent_dir}/identity"
}

wipe_deployment() {
    info "Wiping previous CHV deployment (--wipe)..."
    # Stop the control plane and the agent first so nothing reconciles the VMs
    # back to life, terminate the VMMs the agent leaves running (KillMode=process
    # deliberately lets them outlive it), and only then take storage/network
    # down. The trailing remove_running_chv_processes catches any daemon that
    # ignored its stop.
    for svc in chv-controlplane chv-agent; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done
    remove_running_chv_vmms
    for svc in chv-stord chv-nwd; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done
    remove_running_chv_processes
    delete_chv_network_state
    # Every Core writer is stopped now; the node identity is about to be
    # regenerated, so the old authority namespace must go with it (B5).
    remove_agent_authority_state
    # Remove systemd units. Tarball-owned vendor units and staged copies go
    # first; pristine legacy /etc copies are removed only when they match a
    # CHV-shipped unit, so an operator-modified local unit survives a wipe.
    if chv_load_systemd_unit_layout; then
        chv_remove_tarball_units || true
        chv_remove_legacy_etc_units || true
    else
        local unit unit_path
        for unit in chv-controlplane chv-agent chv-stord chv-nwd; do
            unit_path="${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}/${unit}.service"
            [ -f "$unit_path" ] || continue
            [ ! -L "$unit_path" ] || continue
            if chv_path_owned_by_package_fallback "$unit_path"; then
                warn "${unit_path} is package-owned; leaving it in place"
                continue
            fi
            rm -f "$unit_path"
        done
        chv_remove_state_dir_fallback \
            "${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
    fi
    if command -v systemctl >/dev/null 2>&1; then
        systemctl daemon-reload
        systemctl reset-failed chv-controlplane chv-agent chv-stord chv-nwd \
            2>/dev/null || true
    fi
    # Remove replaceable deployment state. This includes the identity-bound
    # Core authority state (see remove_agent_authority_state): --wipe
    # deliberately discards the node identity, so retaining the old database
    # would conflict with the regenerated one (B5). The monitoring store is
    # disposable telemetry keyed to that same retired identity (#797), so it
    # goes with cache/storage rather than surviving an otherwise-clean wipe.
    rm -rf "${CHV_CONFIG_DIR}"
    rm -rf "${CHV_DATA_DIR}/cache" "${CHV_DATA_DIR}/storage" "${CHV_DATA_DIR}/monitoring"
    # VM runtime state and any legacy agent-staged disk images are workload
    # state that a full teardown destroys; leaving `agent/vms` behind made the
    # next agent start fail closed with ArchiveMismatch (E01 role lane).
    rm -rf "${CHV_DATA_DIR}/agent/vms"
    rm -f "${CHV_DATA_DIR}/agent/"*.img
    rm -f "${CHV_DATA_DIR}/agent/agent.crt" "${CHV_DATA_DIR}/agent/agent.key" "${CHV_DATA_DIR}/agent/ca.crt"
    rm -f "${CHV_DATA_DIR}/controlplane.db"*
    rm -rf "${CHV_RUN_DIR}"
    rm -rf "${CHV_LOG_DIR}"
    rm -rf "${CHV_UI_DIR}"
    rm -rf "${CHV_MIGRATIONS_DIR}" "${CHV_MONITORING_MIGRATIONS_DIR}"
    # Remove binaries
    rm -f /usr/bin/chv-controlplane /usr/bin/chv-agent \
          /usr/bin/chv-stord /usr/bin/chv-nwd /usr/bin/chv-node-join
    # Remove nginx config, websocket/console maps, and installer-managed Web UI TLS flags
    rm -f "${CHV_NGINX_DIR}/sites-available/chv" "${CHV_NGINX_DIR}/sites-enabled/chv" \
          "${CHV_NGINX_DIR}/conf.d/chv-websocket-map.conf" \
          "${CHV_NGINX_DIR}/conf.d/chv-console-backends.conf" \
          "${CHV_CONFIG_DIR}/webui.env"
    # Remove the tmpfiles entry installed with the units (#324). /run/netns
    # itself is left in place: it is tmpfs (emptied at boot anyway) and other
    # tooling may reference the directory.
    rm -f /usr/lib/tmpfiles.d/chv-node.conf
    # Remove iptables NAT rules (the bridge/NIC/tap and nftables teardown
    # already ran in delete_chv_network_state).
    local bridge_subnet
    bridge_subnet=$(echo "${INSTALL_CHV_BRIDGE_CIDR}" | sed 's|/[0-9]*$||' | sed 's|\.[0-9]*$|.0/24|')
    iptables -t nat -D POSTROUTING -s "${bridge_subnet}" ! -o "${INSTALL_CHV_BRIDGE_NAME}" -j MASQUERADE 2>/dev/null || true
    info "Wipe complete; agent authority state was removed so the fresh node identity starts coherent."
}

# -----------------------------------------------------------------------------
# Cleanup
# -----------------------------------------------------------------------------
reset_must_change_password() {
    # Only undo a flag this run actually cleared. A plain re-run over
    # persistent data must fail closed without changing the live deployment;
    # resetting the flag here would revoke the operator's current session
    # (403 PASSWORD_CHANGE_REQUIRED) even though the re-run did nothing.
    [ "$ADMIN_FLAG_MANAGED" = "1" ] || return 0
    # Ensure the bootstrap admin is flagged for rotation on first login even
    # if we temporarily cleared it during install to allow API seeding.
    # chv_sqlite_offline stops the control plane for the write and restarts
    # it afterwards, so the operator's post-install API writes land in a WAL
    # bound to the current database path.
    if [ -f "${CHV_DB_PATH}" ] && cmd_exists sqlite3; then
        if ! chv_sqlite_offline "${CHV_DB_PATH}" \
            "UPDATE users SET must_change_password = 1 WHERE username = 'admin';" 2>/dev/null; then
            warn "CRITICAL: Failed to reset must_change_password flag. Admin may not be forced to rotate password on first login."
        fi
        # Subshell: a fatal ownership verdict must not change the cleanup
        # exit status after a successful install. Capture the verdict instead
        # of discarding it: a root-owned WAL artifact makes the control plane
        # fail to open the database, so the operator must see the reason.
        local ownership_error
        if ! ownership_error="$( ( ensure_chv_db_ownership ) 2>&1 )"; then
            warn "CRITICAL: failed to restore database ownership: ${ownership_error:-unknown error}"
        fi
    fi
}

cleanup() {
    if [ -n "${CLEANUP_TMPDIR:-}" ] && [ -d "$CLEANUP_TMPDIR" ]; then
        rm -rf "$CLEANUP_TMPDIR"
    fi
    if [ -n "${ROLE_STAGE_DIR:-}" ] && [ -d "$ROLE_STAGE_DIR" ]; then
        rm -rf "$ROLE_STAGE_DIR"
    fi
    if [ -n "${RELEASE_GPG_HOME:-}" ] && [ -d "$RELEASE_GPG_HOME" ]; then
        rm -rf "$RELEASE_GPG_HOME"
    fi
    firmware_provenance_stage_cleanup
    firmware_download_cleanup
    reset_must_change_password
}

# -----------------------------------------------------------------------------
# Main
# -----------------------------------------------------------------------------
# -----------------------------------------------------------------------------
# Multi-host role install (cluster-1.0 E01)
# -----------------------------------------------------------------------------
# These functions are shared with tests/scripts/role-install-config-contract.sh.
# They write configuration only; the caller owns ownership, services and
# startup. Keep the emitted keys in sync with docs/runbooks/multi-host-pki.md.

# Render the multi-host control-plane TOML. Paths come from the installer's
# globals so a role install and an all-in-one install cannot disagree about
# where the database, migrations and PKI live.
render_controlplane_multihost_config() {
    local out="$1" grpc_bind="$2" jwt_secret="$3"
    local cp_address="${4:-${CP_ADDRESS:-}}"
    local pki_dir="${CHV_CONFIG_DIR}/pki"
    local enrollment_block=""
    if [ -n "$cp_address" ]; then
        local grpc_port="${grpc_bind##*:}"
        local url_host="$cp_address"
        case "$cp_address" in
            *:*) [[ "$cp_address" == \[* ]] || url_host="[${cp_address}]" ;;
        esac
        enrollment_block="
[node_enrollment]
public_url = \"https://${url_host}:${grpc_port}\"
"
        if edge_tls_enabled; then
            enrollment_block+="installer_base_url = \"https://${url_host}\"
"
        fi
        enrollment_block+="cp_server_ca_cert_path = \"${pki_dir}/cp-server-ca.crt\"
cp_client_ca_cert_path = \"${pki_dir}/cp-client-ca.crt\"
"
    fi

    mkdir -p "$(dirname "$out")"
    write_role_config "$out" 0640 "$CHV_USER" <<EOF
deployment.topology = "multi-host"

grpc_bind = "${grpc_bind}"
http_bind = "127.0.0.1:8080"
# Dedicated Prometheus listener (unauthenticated, loopback).
metrics_bind = "127.0.0.1:9103"
log_level = "info"
runtime_dir = "/run/chv/controlplane"
jwt_secret = "${jwt_secret}"

[database]
url = "sqlite://${CHV_DB_PATH}"
migrations_dir = "${CHV_MIGRATIONS_DIR}"
max_connections = 4
min_connections = 1
acquire_timeout_secs = 5

[monitoring]
enabled = true
database_url = "sqlite://${CHV_DATA_DIR}/monitoring/monitoring.db"
migrations_dir = "${CHV_MONITORING_MIGRATIONS_DIR}"

[tls]
server_cert_path = "${pki_dir}/cp-server.crt"
server_key_path  = "${pki_dir}/cp-server.key"
client_ca_path   = "${pki_dir}/node-ca.crt"
ca_cert_path     = "${pki_dir}/node-ca.crt"
ca_key_path      = "${pki_dir}/node-ca.key"

[agent_transport]
mode = "tcp"

[agent_transport.tls]
client_cert_path = "${pki_dir}/cp-client.crt"
client_key_path  = "${pki_dir}/cp-client.key"
ca_cert_path     = "${pki_dir}/node-ca.crt"

[migration]
ca_cert_path = "${pki_dir}/migration-ca.crt"
ca_key_path  = "${pki_dir}/migration-ca.key"
${enrollment_block}
[webui]
enabled = true
dir = "${CHV_UI_DIR}"
EOF
}

# Render the multi-host agent TOML. The node never receives a CA key; the
# bootstrap pair and the two public CP CAs are the only PKI files copied here.
render_agent_multihost_config() {
    local out="$1" cp_url="$2" node_id="$3" jwt_secret="$4"
    local agent_bind="$5" advertise_addr="$6"
    local bootstrap_crt="$7" bootstrap_key="$8"
    local pki_dir="${CHV_CONFIG_DIR}/pki"

    mkdir -p "$(dirname "$out")"
    write_role_config "$out" 0640 "$CHV_USER" <<EOF
deployment.topology = "multi-host"

socket_path = "/run/chv/agent/api.sock"
runtime_dir = "${CHV_DATA_DIR}/agent"
log_level = "info"
control_plane_addr = "${cp_url}"
control_plane_ca_cert_path = "${pki_dir}/cp-server-ca.crt"
node_id = "${node_id}"
metrics_bind = "127.0.0.1:9901"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "${CHV_DATA_DIR}/cache/agent-cache.json"
authority_mode = "core-managed"
core_store_path = "${CHV_DATA_DIR}/agent/core.db"
core_api_socket_path = "/run/chv/core/core-v1.sock"
core_archive_path = "${CHV_DATA_DIR}/agent/node-cache-v1.archive"
storage_base_dir = "${CHV_DATA_DIR}/storage"
bootstrap_token_path = "${CHV_CONFIG_DIR}/bootstrap.token"
tls_cert_path = "${bootstrap_crt}"
tls_key_path = "${bootstrap_key}"
console_bind = "127.0.0.1:8444"
jwt_secret = "${jwt_secret}"

stord_path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]
stord_config_path = "${CHV_CONFIG_DIR}/stord.toml"
nwd_config_path = "${CHV_CONFIG_DIR}/nwd.toml"

[agent.grpc]
bind = "${agent_bind}"
allow_wildcard_bind = true
advertise_addr = "${advertise_addr}"
port = 9443
client_ca_path = "${pki_dir}/cp-client-ca.crt"
allowed_client_identity = "chv-controlplane-client"
EOF
}

# Render the multi-host agent TOML for a joined node. Joined nodes never
# receive the fleet-wide jwt.secret; the console is explicitly disabled until
# per-node console trust exists (ADR-029 section 6.1). Bundle joins carry the
# one-time bootstrap cert/key/token paths; token joins are already enrolled and
# start from the staged managed identity generation (bootstrap paths omitted).
render_agent_join_config() {
    local out="$1" cp_url="$2" node_id="$3"
    local agent_bind="$4" advertise_addr="$5"
    local bootstrap_crt="${6:-}" bootstrap_key="${7:-}"
    local pki_dir="${CHV_CONFIG_DIR}/pki"
    local agent_port="${agent_bind##*:}"
    local bootstrap_block=""
    if [ -n "$bootstrap_crt" ]; then
        bootstrap_block="bootstrap_token_path = \"${CHV_CONFIG_DIR}/bootstrap.token\"
tls_cert_path = \"${bootstrap_crt}\"
tls_key_path = \"${bootstrap_key}\"
"
    fi

    mkdir -p "$(dirname "$out")"
    write_role_config "$out" 0640 "$CHV_USER" <<EOF
deployment.topology = "multi-host"

socket_path = "/run/chv/agent/api.sock"
runtime_dir = "${CHV_DATA_DIR}/agent"
log_level = "info"
control_plane_addr = "${cp_url}"
control_plane_ca_cert_path = "${pki_dir}/cp-server-ca.crt"
node_id = "${node_id}"
metrics_bind = "127.0.0.1:9901"
stord_socket = "/run/chv/stord/api.sock"
nwd_socket = "/run/chv/nwd/api.sock"
chv_binary_path = "/usr/bin/cloud-hypervisor"
stord_binary_path = "/usr/bin/chv-stord"
nwd_binary_path = "/usr/bin/chv-nwd"
cache_path = "${CHV_DATA_DIR}/cache/agent-cache.json"
authority_mode = "core-managed"
core_store_path = "${CHV_DATA_DIR}/agent/core.db"
core_api_socket_path = "/run/chv/core/core-v1.sock"
core_archive_path = "${CHV_DATA_DIR}/agent/node-cache-v1.archive"
storage_base_dir = "${CHV_DATA_DIR}/storage"
console_enabled = false
${bootstrap_block}
stord_path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]
stord_config_path = "${CHV_CONFIG_DIR}/stord.toml"
nwd_config_path = "${CHV_CONFIG_DIR}/nwd.toml"

[agent.grpc]
bind = "${agent_bind}"
allow_wildcard_bind = true
advertise_addr = "${advertise_addr}"
port = ${agent_port}
client_ca_path = "${pki_dir}/cp-client-ca.crt"
allowed_client_identity = "chv-controlplane-client"
EOF
}

# Install only the payload the role runs. A control-plane-only host has no
# agent/stord/nwd; a node has no control plane, UI, or migrations.
install_role_binaries() {
    case "$INSTALL_CHV_ROLE" in
        control-plane)
            info "Installing control-plane binaries and assets..."
            install -m 755 "${EXTRACT_DIR}/bin/chv-controlplane" /usr/bin/
            if [ -f "${EXTRACT_DIR}/bin/chvctl" ]; then
                install -m 755 "${EXTRACT_DIR}/bin/chvctl" /usr/bin/
            fi
            rm -rf "${CHV_UI_DIR:?}"/*
            cp -r "${EXTRACT_DIR}/ui/"* "$CHV_UI_DIR/"
            chown -R "$CHV_USER:$CHV_USER" "$CHV_UI_DIR"
            mkdir -p "$CHV_MIGRATIONS_DIR"
            cp -r "${EXTRACT_DIR}/migrations/"* "$CHV_MIGRATIONS_DIR/"
            chown -R "$CHV_USER:$CHV_USER" "$CHV_MIGRATIONS_DIR"
            mkdir -p "$CHV_MONITORING_MIGRATIONS_DIR" "$CHV_DATA_DIR/monitoring"
            if [ -d "${EXTRACT_DIR}/monitoring-migrations" ]; then
                cp -r "${EXTRACT_DIR}/monitoring-migrations/"* "$CHV_MONITORING_MIGRATIONS_DIR/"
            else
                warn "Release tarball carries no monitoring-migrations/; monitoring store stays degraded."
            fi
            chown -R "$CHV_USER:$CHV_USER" "$CHV_MONITORING_MIGRATIONS_DIR" "$CHV_DATA_DIR/monitoring"
            ;;
        node)
            info "Installing node binaries..."
            install -m 755 "${EXTRACT_DIR}/bin/chv-agent" /usr/bin/
            install -m 755 "${EXTRACT_DIR}/bin/chv-stord" /usr/bin/
            install -m 755 "${EXTRACT_DIR}/bin/chv-nwd"   /usr/bin/
            if [ -f "${EXTRACT_DIR}/bin/chv-node-join" ]; then
                install -m 755 "${EXTRACT_DIR}/bin/chv-node-join" /usr/bin/
            elif is_node_join_mode; then
                fatal "release tarball is missing bin/chv-node-join, required for node join"
            fi
            ;;
        *)
            fatal "install_role_binaries called with role ${INSTALL_CHV_ROLE}"
            ;;
    esac
}

# Locate scripts/gen-multi-host-pki.sh. A repository checkout has it beside
# install.sh (scripts/); a v0.4.0-rc.19+ release tarball has install.sh at the
# root and the helpers under scripts/. Fail closed with the manual fallback.
locate_multi_host_pki_script() {
    local candidate
    for candidate in \
        "${SCRIPT_DIR}/gen-multi-host-pki.sh" \
        "${SCRIPT_DIR}/../scripts/gen-multi-host-pki.sh" \
        "${SCRIPT_DIR}/scripts/gen-multi-host-pki.sh"; do
        if [ -x "$candidate" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

# Directory that holds the shipped role helpers for printed instructions.
# Repository checkout: <repo>/scripts; tarball: <extracted>/scripts.
locate_role_scripts_dir() {
    if [ -x "${SCRIPT_DIR}/mint-node-bootstrap.sh" ]; then
        printf '%s\n' "$SCRIPT_DIR"
    else
        printf '%s\n' "${SCRIPT_DIR}/scripts"
    fi
}

# Atomically replace a config/credential file: write a same-directory temp
# file, apply mode/ownership, then rename. A failed role re-run therefore leaves
# the previous working file in place instead of truncating it first.
write_role_config() {
    local out="$1" mode="$2" group="$3" tmp
    mkdir -p "$(dirname "$out")"
    tmp="$(mktemp "${out}.tmp.XXXXXX")" \
        || fatal "could not create a temporary file beside ${out}"
    if ! cat > "$tmp"; then
        rm -f "$tmp"
        fatal "could not write ${out}"
    fi
    chmod "$mode" "$tmp"
    chown root:"$group" "$tmp" 2>/dev/null || true
    mv -f "$tmp" "$out" || {
        rm -f "$tmp"
        fatal "could not install ${out}"
    }
}

# Final installed modes for the multi-host PKI. The generator intentionally
# writes transient 0600 keys in a root-owned staging directory; the control
# plane runs as User=chv, so the installed set is root:chv with 0640 keys and
# 0644 certificates. Keep the runbook and the contract test in sync with this.
secure_multi_host_pki_modes() {
    local pki_dir="$1"
    mkdir -p "$pki_dir"
    chmod 0750 "$pki_dir"
    chown root:"$CHV_USER" "$pki_dir" 2>/dev/null || true
    chown root:"$CHV_USER" "${pki_dir}"/*.key "${pki_dir}"/*.crt 2>/dev/null || true
    chmod 0640 "${pki_dir}"/*.key 2>/dev/null || true
    chmod 0644 "${pki_dir}"/*.crt 2>/dev/null || true
}

cert_has_ip_san() {
    local cert="$1" address="$2"
    openssl x509 -in "$cert" -noout -ext subjectAltName 2>/dev/null \
        | grep -Fq "IP Address:${address}"
}

# A present file is not a usable identity: the leaf must still chain to its
# issuing CA and the private key must match the certificate. Both properties are
# safe to restore by reissuing only the control-plane leaves.
leaf_chains_to_ca() {
    local cert="$1" ca="$2"
    openssl verify -CAfile "$ca" "$cert" >/dev/null 2>&1
}

cert_key_match() {
    local cert="$1" key="$2" cert_pub key_pub
    cert_pub="$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null \
        | openssl pkey -pubin -outform DER 2>/dev/null | sha256sum | awk '{print $1}')"
    key_pub="$(openssl pkey -in "$key" -pubout -outform DER 2>/dev/null \
        | sha256sum | awk '{print $1}')"
    [ -n "$cert_pub" ] && [ "$cert_pub" = "$key_pub" ]
}

cert_has_dns_san() {
    local cert="$1" dns="$2"
    openssl x509 -in "$cert" -noout -ext subjectAltName 2>/dev/null \
        | grep -Fq "DNS:${dns}"
}

warn_if_cert_expires_soon() {
    local cert="$1" label="$2"
    if ! openssl x509 -in "$cert" -noout -checkend $((30 * 24 * 60 * 60)) >/dev/null 2>&1; then
        warn "${label} expires within 30 days: ${cert}"
    fi
}

# Reuse a complete PKI set instead of rotating it on rerun. Rotation is not
# idempotent: enrolled nodes pin the node CA, so a rerun must never replace it.
# Only the two control-plane leaves may be safely reissued from the existing
# CAs when they are missing or no longer cover the configured address/DNS.
ensure_multi_host_pki() {
    local pki_dir="$1" cp_address="$2" cp_dns="${3:-}" pki_script
    local ca_files=(node-ca.crt node-ca.key cp-server-ca.crt cp-server-ca.key \
        cp-client-ca.crt cp-client-ca.key)
    local migration_ca_files=(migration-ca.crt migration-ca.key)
    local leaf_files=(cp-server.crt cp-server.key cp-client.crt cp-client.key)
    local f present=0 missing_ca=0 missing_leaf=0 missing_migration_ca=0 need_refresh=0

    mkdir -p "$pki_dir"
    chmod 0750 "$pki_dir"
    chown root:"$CHV_USER" "$pki_dir" 2>/dev/null || true

    for f in "${ca_files[@]}" "${migration_ca_files[@]}" "${leaf_files[@]}"; do
        [ -s "${pki_dir}/${f}" ] && present=$((present + 1))
    done
    for f in "${ca_files[@]}"; do
        [ -s "${pki_dir}/${f}" ] || missing_ca=1
    done
    for f in "${leaf_files[@]}"; do
        [ -s "${pki_dir}/${f}" ] || missing_leaf=1
    done
    for f in "${migration_ca_files[@]}"; do
        [ -s "${pki_dir}/${f}" ] || missing_migration_ca=1
    done

    if [ "$present" -eq 0 ]; then
        pki_script="$(locate_multi_host_pki_script)" || {
            fatal "multi-host PKI helper not found. Reinstall from a v0.4.0-rc.19+ tarball (scripts/gen-multi-host-pki.sh), run from a repository checkout, or generate the PKI manually as described in docs/runbooks/multi-host-pki.md §2."
        }
        info "Generating the multi-host PKI (node, CP server/client, migration CAs) in ${pki_dir}..."
        if [ -n "$cp_dns" ]; then
            "$pki_script" "$pki_dir" "$cp_address" "$cp_dns"
        else
            "$pki_script" "$pki_dir" "$cp_address"
        fi
    elif [ "$missing_ca" -eq 1 ]; then
        fatal "the multi-host PKI in ${pki_dir} is incomplete: a CA certificate or CA private key is missing. Restore the missing file from backup, or rotate the whole PKI with --wipe and re-enroll every node. Refusing to rotate the node CA in place."
    else
        if [ "$missing_migration_ca" -eq 1 ]; then
            # A partial migration CA pair is not safe to regenerate over; an
            # absent pair on a legacy PKI is safe to add without touching
            # node/CP CAs.
            local migration_pair_present=0
            for f in "${migration_ca_files[@]}"; do
                [ -e "${pki_dir}/${f}" ] && migration_pair_present=$((migration_pair_present + 1))
            done
            if [ "$migration_pair_present" -ne 0 ]; then
                fatal "the multi-host PKI in ${pki_dir} has an incomplete migration CA pair (migration-ca.crt/migration-ca.key). Restore the missing file from backup, or rotate the whole PKI with --wipe and re-enroll every node."
            fi
            warn "multi-host PKI lacks the migration CA (ADR-056); generating it from the existing CAs without rotating enrolled identities."
            need_refresh=1
        fi
        if [ "$missing_leaf" -eq 1 ]; then
            warn "multi-host PKI is missing a control-plane leaf; reissuing the leaves from the existing CAs (enrolled nodes keep their trust)."
            need_refresh=1
        elif ! cert_has_ip_san "${pki_dir}/cp-server.crt" "$cp_address"; then
            warn "cp-server.crt has no SAN for ${cp_address}; reissuing the control-plane leaves from the existing CAs."
            need_refresh=1
        elif [ -n "$cp_dns" ] && ! cert_has_dns_san "${pki_dir}/cp-server.crt" "$cp_dns"; then
            warn "cp-server.crt has no SAN for ${cp_dns}; reissuing the control-plane leaves from the existing CAs."
            need_refresh=1
        elif ! leaf_chains_to_ca "${pki_dir}/cp-server.crt" "${pki_dir}/cp-server-ca.crt"; then
            warn "cp-server.crt does not chain to cp-server-ca.crt; reissuing the control-plane leaves from the existing CAs."
            need_refresh=1
        elif ! leaf_chains_to_ca "${pki_dir}/cp-client.crt" "${pki_dir}/cp-client-ca.crt"; then
            warn "cp-client.crt does not chain to cp-client-ca.crt; reissuing the control-plane leaves from the existing CAs."
            need_refresh=1
        elif ! cert_key_match "${pki_dir}/cp-server.crt" "${pki_dir}/cp-server.key"; then
            warn "cp-server.key does not match cp-server.crt; reissuing the control-plane leaves from the existing CAs."
            need_refresh=1
        elif ! cert_key_match "${pki_dir}/cp-client.crt" "${pki_dir}/cp-client.key"; then
            warn "cp-client.key does not match cp-client.crt; reissuing the control-plane leaves from the existing CAs."
            need_refresh=1
        fi

        if [ "$need_refresh" -eq 1 ]; then
            pki_script="$(locate_multi_host_pki_script)" || {
                fatal "multi-host PKI helper not found; cannot reissue the control-plane leaves. Restore ${pki_dir} or use --wipe."
            }
            if [ -n "$cp_dns" ]; then
                "$pki_script" --refresh-leaves "$pki_dir" "$cp_address" "$cp_dns"
            else
                "$pki_script" --refresh-leaves "$pki_dir" "$cp_address"
            fi
        else
            info "Reusing the existing multi-host PKI in ${pki_dir} (not rotating enrolled identities)."
        fi
    fi

    secure_multi_host_pki_modes "$pki_dir"
    warn_if_cert_expires_soon "${pki_dir}/cp-server.crt" "control-plane server certificate"
}

# Role preflight: validate and stage every input BEFORE any destructive
# teardown. These functions run after setup_user_and_dirs and before
# prepare_role_reinstall.
#
# Side-effect-free control-plane checks. Runs before --wipe so a bad shared
# secret aborts before the existing deployment is destroyed. PKI generation
# stays post-wipe because it writes into the config root the wipe removes.
validate_control_plane_jwt_inputs() {
    local candidate="${CHV_JWT_SECRET:-}" existing=""

    if [ "$INSTALL_CHV_ROTATE_JWT_SECRET" = "1" ] && [ -z "$candidate" ]; then
        fatal "--rotate-jwt-secret requires a new secret in CHV_JWT_SECRET; refusing to rotate to the existing value"
    fi
    if [ -n "$candidate" ] && [ "${#candidate}" -lt 32 ]; then
        fatal "the shared JWT secret is shorter than 32 characters; refusing to write a weak control-plane secret"
    fi

    # --wipe removes ${CHV_CONFIG_DIR}/jwt.secret, so a weak or foreign
    # existing secret must not block a rebuild: resolve_control_plane_jwt_secret
    # generates a fresh one after the wipe.
    if [ "$INSTALL_CHV_WIPE" != "1" ] && [ -s "${CHV_CONFIG_DIR}/jwt.secret" ]; then
        existing="$(tr -d '[:space:]' < "${CHV_CONFIG_DIR}/jwt.secret")"
        if [ -n "$existing" ] && [ -n "$candidate" ] \
            && [ "$candidate" != "$existing" ] \
            && [ "$INSTALL_CHV_ROTATE_JWT_SECRET" != "1" ]; then
            fatal "${CHV_CONFIG_DIR}/jwt.secret already exists and CHV_JWT_SECRET differs. Re-run with --rotate-jwt-secret to replace it deliberately, or unset CHV_JWT_SECRET to reuse the existing secret."
        fi
        if [ -z "$candidate" ] && [ "${#existing}" -lt 32 ]; then
            fatal "the shared JWT secret in ${CHV_CONFIG_DIR}/jwt.secret is shorter than 32 characters; refusing to reuse a weak control-plane secret"
        fi
    fi
}

preflight_control_plane_role() {
    # Resolve and validate the management address without generating PKI.
    if edge_tls_enabled && { [ -n "$INSTALL_CHV_TLS_CERT" ] || [ -n "$INSTALL_CHV_TLS_KEY" ]; }; then
        validate_supplied_edge_tls
    fi
    CP_ADDRESS="${INSTALL_CHV_CONTROL_PLANE_ADDRESS}"
    if [ -z "$CP_ADDRESS" ]; then
        CP_ADDRESS="$(get_local_ip)"
    fi
    is_ip_literal "$CP_ADDRESS" \
        || fatal "--role=control-plane needs an IP literal management address; pass --control-plane-address (got '${CP_ADDRESS}')"
    is_loopback_or_unspecified "$CP_ADDRESS" \
        && fatal "--role=control-plane needs a non-loopback management address; pass --control-plane-address (got '${CP_ADDRESS}')"

    validate_control_plane_jwt_inputs
}

resolve_control_plane_jwt_secret() {
    validate_control_plane_jwt_inputs

    local existing="" candidate="${CHV_JWT_SECRET:-}"

    if [ "$INSTALL_CHV_ROTATE_JWT_SECRET" = "1" ] && [ -z "$candidate" ]; then
        fatal "--rotate-jwt-secret requires a new secret in CHV_JWT_SECRET; refusing to rotate to the existing value"
    fi

    if [ -s "${CHV_CONFIG_DIR}/jwt.secret" ]; then
        existing="$(tr -d '[:space:]' < "${CHV_CONFIG_DIR}/jwt.secret")"
    fi

    if [ -n "$existing" ]; then
        if [ -n "$candidate" ] && [ "$candidate" != "$existing" ]; then
            if [ "$INSTALL_CHV_ROTATE_JWT_SECRET" = "1" ]; then
                JWT_SECRET="$candidate"
                warn "Rotating the shared JWT secret (--rotate-jwt-secret); every node must receive the new ${CHV_CONFIG_DIR}/jwt.secret and re-enroll."
            else
                fatal "${CHV_CONFIG_DIR}/jwt.secret already exists and CHV_JWT_SECRET differs. Re-run with --rotate-jwt-secret to replace it deliberately, or unset CHV_JWT_SECRET to reuse the existing secret."
            fi
        else
            JWT_SECRET="$existing"
            info "Reusing the existing shared JWT secret."
        fi
    elif [ -n "$candidate" ]; then
        JWT_SECRET="$candidate"
    else
        JWT_SECRET="$(openssl rand -base64 32 | tr -d '=+/')"
    fi

    [ "${#JWT_SECRET}" -ge 32 ] \
        || fatal "the shared JWT secret is shorter than 32 characters; refusing to write a weak control-plane secret"
}

prepare_control_plane_role() {
    CP_ADDRESS="${CP_ADDRESS:-$INSTALL_CHV_CONTROL_PLANE_ADDRESS}"
    if [ -z "$CP_ADDRESS" ]; then
        CP_ADDRESS="$(get_local_ip)"
    fi
    is_ip_literal "$CP_ADDRESS" \
        || fatal "--role=control-plane needs an IP literal management address; pass --control-plane-address (got '${CP_ADDRESS}')"
    is_loopback_or_unspecified "$CP_ADDRESS" \
        && fatal "--role=control-plane needs a non-loopback management address; pass --control-plane-address (got '${CP_ADDRESS}')"

    ensure_multi_host_pki "${CHV_CONFIG_DIR}/pki" "$CP_ADDRESS" "$INSTALL_CHV_CONTROL_PLANE_DNS"
    resolve_control_plane_jwt_secret
}

install_control_plane_role() {
    local cp_address="$CP_ADDRESS"
    local cp_port="${INSTALL_CHV_GRPC_BIND##*:}"

    info "Installing multi-host control plane (agents dial ${cp_address})..."

    write_role_config "${CHV_CONFIG_DIR}/jwt.secret" 0640 "$CHV_USER" \
        <<< "$JWT_SECRET"

    render_controlplane_multihost_config \
        "${CHV_CONFIG_DIR}/controlplane.toml" \
        "$INSTALL_CHV_GRPC_BIND" "$JWT_SECRET" "$cp_address"

    create_encryption_env
    install_systemd_services
    install_nginx

    systemctl enable --now chv-controlplane
    local attempt=1
    while [ $attempt -le 30 ]; do
        if curl -sf "http://127.0.0.1:8080/health" &>/dev/null; then
            info "Control plane API is up (migrations applied)."
            break
        fi
        sleep 1
        ((attempt++))
    done
    if [ $attempt -gt 30 ]; then
        fatal "Control plane did not become healthy within 30s. Check: journalctl -u chv-controlplane -n 50"
    fi

    seed_admin_user || fatal "Failed to seed bootstrap admin user."

    local role_scripts_dir
    role_scripts_dir="$(locate_role_scripts_dir)"

    cat <<EOF

===============================================
  CHV Multi-Host Control Plane Ready
===============================================

Version:        ${INSTALL_CHV_VERSION}
Topology:       multi-host
gRPC bind:      ${INSTALL_CHV_GRPC_BIND}
Agents dial:    ${cp_address}:${cp_port}
Web UI:         $(edge_tls_enabled && printf 'https' || printf 'http')://${cp_address}/
$(if edge_tls_enabled; then echo "TLS edge:       :443 (HTTP :80 redirects to HTTPS; cert ${CHV_CONFIG_DIR}/certs/edge.crt)"; else echo "TLS edge:       DISABLED (plaintext :80 via INSTALL_CHV_PLAINTEXT_HTTP=1 — INSECURE)"; fi)
$(if edge_tls_enabled && [ -z "$INSTALL_CHV_TLS_CERT" ]; then echo "TLS trust CA:   ${CHV_CONFIG_DIR}/pki/cp-server-ca.crt (signs edge.crt; also the node --control-plane-ca-cert)"; elif edge_tls_enabled; then echo "TLS trust CA:   issuer of the operator-supplied edge cert (INSTALL_CHV_TLS_CERT)"; else echo "Node trust CA:  ${CHV_CONFIG_DIR}/pki/cp-server-ca.crt (node --control-plane-ca-cert)"; fi)
Console:        /ws/vms/... -> BFF 127.0.0.1:8080 through the TLS edge,
                bridged over the existing agent mTLS gRPC :9443 (no new node port;
                restrict :9443 to the control-plane/management network
                firewall). console_bind stays 127.0.0.1:8444 loopback-only;
                never expose :8444. Legacy map
                ${CHV_NGINX_DIR}/conf.d/chv-console-backends.conf is created
                once/preserved but deprecated and not required. Multi-host
                console/boot-log bridge is [CODE-SUPPORTED, UNQUALIFIED]
                pending live qualification (ADR-029, #1348).
Database:       ${CHV_DB_PATH}
PKI:            ${CHV_CONFIG_DIR}/pki
Shared secret:  ${CHV_CONFIG_DIR}/jwt.secret (legacy manual node flow only; never copy to join-mode nodes)

Next: add nodes with the online join flow (WebUI Add host, or
chvctl node join-token create). Join-mode nodes are written with
console_enabled = false, never receive jwt.secret, and do not materialize it.

Legacy manual bootstrap flow (still supported): mint one bootstrap credential
and token per node, then install the node. The helper paths below are absolute,
so they work from this release tarball or a repository checkout alike.

  ${role_scripts_dir}/mint-node-bootstrap.sh ${CHV_CONFIG_DIR}/pki <node-id> /root/<node-id>-bootstrap

That prints the certificate/key paths, a one-time token, and the exact SQLite
insert for this control plane. For the legacy manual flow, copy these to the node:

  cp-server-ca.crt   cp-client-ca.crt
  bootstrap-<node-id>.crt
  bootstrap-<node-id>.key
  jwt.secret

Then on the node, run:

  sudo ${SCRIPT_DIR}/install.sh --role=node \\
    --control-plane-url https://${cp_address}:${cp_port} \\
    --node-id <node-id> \\
    --advertise-addr <node-management-ip> \\
    --bootstrap-token-file /root/bootstrap.token \\
    --bootstrap-cert /root/bootstrap-<node-id>.crt \\
    --bootstrap-key  /root/bootstrap-<node-id>.key \\
    --control-plane-ca-cert /root/cp-server-ca.crt \\
    --client-ca-cert /root/cp-client-ca.crt \\
    --jwt-secret-file /root/jwt.secret

Verify from this host: chvctl node list   # status TenantReady before placement
Docs: docs/runbooks/multi-host-pki.md

EOF
}

ensure_role_stage_dir() {
    if [ -n "${ROLE_STAGE_DIR:-}" ]; then
        return 0
    fi
    # Role inputs are validated and staged BEFORE --wipe can remove
    # ${CHV_RUN_DIR}, so the staging directory cannot live under ${CHV_RUN_DIR}.
    # /run is tmpfs: staging the bootstrap private key and one-time token there
    # keeps them out of a disk-backed /tmp. The directory is root-owned and
    # 0700, so only the installer can swap the staged bytes after validation.
    # Tests redirect this through CHV_ROLE_INSTALL_STAGE_ROOT because they run
    # unprivileged; production always uses /run and does not honor TMPDIR.
    local stage_root="${CHV_ROLE_INSTALL_STAGE_ROOT:-/run}"
    ROLE_STAGE_DIR="$(mktemp -d "${stage_root}/chv-role-install.XXXXXX")" \
        || fatal "could not create a role input staging directory under ${stage_root}"
    chmod 0700 "$ROLE_STAGE_DIR"
}

role_stage_input() {
    local src="$1" dest="$2"
    [ -s "$src" ] || fatal "required role input is missing or empty: ${src}"
    install -m 0600 "$src" "$dest" \
        || fatal "could not stage role input ${src}"
}

# A node must never inherit control-plane authority. A host converted from
# control-plane (or all-in-one) can still carry the node CA key, the CP client
# key, or the all-in-one CA key; the chv agent user can read them. Refuse until
# the operator either confirms removal or performs a full wipe.
refuse_control_plane_keys_on_node() {
    local found=() f
    for f in \
        "${CHV_CONFIG_DIR}/pki/node-ca.key" \
        "${CHV_CONFIG_DIR}/pki/cp-server.key" \
        "${CHV_CONFIG_DIR}/pki/cp-client.key" \
        "${CHV_CONFIG_DIR}/pki/migration-ca.key"; do
        [ -e "$f" ] && found+=("$f")
    done
    for f in "${CHV_CONFIG_DIR}"/certs/*.key; do
        [ -e "$f" ] || continue
        found+=("$f")
    done
    [ "${#found[@]}" -gt 0 ] || return 0

    if [ "$INSTALL_CHV_WIPE" = "1" ]; then
        return 0
    fi
    if [ "$INSTALL_CHV_CONFIRM_CLEAN_PKI" != "1" ]; then
        fatal "this host still carries control-plane/all-in-one private keys that a node install must not keep: ${found[*]}. Re-run with --confirm-clean-pki to delete them (destructive), or --wipe for a clean host. A node role never receives CA authority."
    fi

    warn "Deleting control-plane/all-in-one private keys before the node install: ${found[*]}"
    rm -f "${found[@]}"
    rm -f "${CHV_CONFIG_DIR}/pki/cp-server.crt" "${CHV_CONFIG_DIR}/pki/cp-client.crt"
}

# True when --role=node selected one of the online join input contracts.
is_node_join_mode() {
    [ "$INSTALL_CHV_ROLE" = "node" ] || return 1
    [ -n "$INSTALL_CHV_JOIN_BUNDLE" ] \
        || [ -n "$INSTALL_CHV_JOIN_TOKEN_ENV" ] \
        || [ -n "$INSTALL_CHV_JOIN_TOKEN_FILE" ] \
        || [ "$INSTALL_CHV_JOIN_TOKEN_STDIN" = "1" ]
}

# Online join is new-host-only: refuse to touch a host that already runs CHV,
# carries CHV identity/config/database/workload state, or has CHV processes.
# This runs before any download, package install, config write, service stop,
# or network change so a refusal is completely side-effect-free.
node_join_fresh_host_preflight() {
    local active=() existing=() svc procs
    for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
        if systemctl is-active --quiet "$svc" 2>/dev/null; then
            active+=("$svc")
        fi
    done
    if [ "${#active[@]}" -gt 0 ]; then
        fatal "node join requires a fresh host: CHV service(s) already active: ${active[*]}. Decommission the existing deployment before joining this host."
    fi

    procs="$(list_chv_runtime_processes)"
    if [ -n "$procs" ]; then
        fatal "node join requires a fresh host: CHV runtime process(es) already running:
${procs}"
    fi

    # Same persistent-state contract as persistent_data_present(), inlined
    # because this preflight runs before main() reaches the nested helper
    # definitions later in the file.
    if { [ -d "${CHV_DATA_DIR}/agent/vms" ] \
            && [ -n "$(ls -A "${CHV_DATA_DIR}/agent/vms" 2>/dev/null)" ]; } \
        || { [ -d "${CHV_DATA_DIR}/storage/localdisk" ] \
            && [ -n "$(ls -A "${CHV_DATA_DIR}/storage/localdisk" 2>/dev/null)" ]; } \
        || { [ -d "${CHV_DATA_DIR}/images" ] \
            && [ -n "$(find "${CHV_DATA_DIR}/images" -mindepth 1 -maxdepth 1 \
                ! -name "ubuntu-noble-${CHV_ARCH}.img" \
                ! -name "ubuntu-noble-${CHV_ARCH}.img.tmp" -print -quit 2>/dev/null)" ]; } \
        || [ -f "$CHV_DB_PATH" ] \
        || ls "${CHV_DATA_DIR}/agent/"*.img >/dev/null 2>&1; then
        fatal "node join requires a fresh host: existing CHV workload or database state was found under ${CHV_DATA_DIR} or ${CHV_DB_PATH}. Decommission or wipe the existing deployment explicitly before joining this host."
    fi

    for f in \
        "${CHV_CONFIG_DIR}/agent.toml" "${CHV_CONFIG_DIR}/controlplane.toml" \
        "${CHV_CONFIG_DIR}/stord.toml" "${CHV_CONFIG_DIR}/nwd.toml" \
        "${CHV_CONFIG_DIR}/jwt.secret" "${CHV_CONFIG_DIR}/jwt_secret" \
        "${CHV_CONFIG_DIR}/bootstrap.token" \
        "${CHV_CONFIG_DIR}/pki/node-ca.key" "${CHV_CONFIG_DIR}/pki/cp-server.key" \
        "${CHV_CONFIG_DIR}/pki/cp-client.key"; do
        [ -e "$f" ] && existing+=("$f")
    done
    for d in "${CHV_CONFIG_DIR}/pki" "${CHV_CONFIG_DIR}/certs"; do
        if [ -d "$d" ] && [ -n "$(ls -A "$d" 2>/dev/null)" ]; then
            existing+=("$d")
        fi
    done
    if [ -d "${CHV_DATA_DIR}/agent/identity" ] \
        && [ -n "$(ls -A "${CHV_DATA_DIR}/agent/identity" 2>/dev/null)" ]; then
        existing+=("${CHV_DATA_DIR}/agent/identity")
    fi

    # A prior package/tarball install can leave CHV systemd units or binaries
    # behind even after services are stopped and config/state are removed.
    # Treat those as an existing deployment so join never overwrites them.
    local unit_dir candidate
    local unit_dirs=(
        "${CHV_SYSTEMD_ETC_DIR:-${CHV_HOST_ETC}/systemd/system}"
        "${CHV_SYSTEMD_VENDOR_DIR:-/usr/lib/systemd/system}"
        "${CHV_SYSTEMD_LEGACY_LIB_DIR:-/lib/systemd/system}"
        "${CHV_SYSTEMD_STATE_DIR:-/usr/local/share/chv/systemd}"
    )
    for unit_dir in "${unit_dirs[@]}"; do
        [ -d "$unit_dir" ] || continue
        for candidate in "$unit_dir"/chv-*.service; do
            if [ -e "$candidate" ] || [ -L "$candidate" ]; then
                existing+=("$candidate")
            fi
        done
    done
    for candidate in "${CHV_BIN_DIR}"/chv-* "${CHV_BIN_DIR}/chvctl"; do
        if [ -e "$candidate" ] || [ -L "$candidate" ]; then
            existing+=("$candidate")
        fi
    done
    if [ "${#existing[@]}" -gt 0 ]; then
        fatal "node join requires a fresh host: existing CHV configuration, keys, identity, unit files, or binaries found: ${existing[*]}. Decommission the existing deployment before joining this host."
    fi
}

# Run the compiled helper to strictly validate and stage the bundle or perform
# token-only CSR enrollment into a root-only tmpfs directory. This happens
# before any package install, config write, service change, or network change.
# The helper prints only safe error text and writes all secrets to 0600 files.
stage_node_join_inputs() {
    local join_stage="${ROLE_STAGE_DIR}/join"
    local helper="${EXTRACT_DIR}/bin/chv-node-join"
    local agent_port="${INSTALL_CHV_AGENT_BIND##*:}"
    local join_err=""

    [ -x "$helper" ] \
        || fatal "release tarball is missing executable bin/chv-node-join, required for node join"

    if [ -n "$INSTALL_CHV_JOIN_BUNDLE" ]; then
        JOIN_MODE_KIND="bundle"
        local bundle_cmd=("$helper" bundle --bundle "$INSTALL_CHV_JOIN_BUNDLE" --out-dir "$join_stage")
        if [ -n "$INSTALL_CHV_ADVERTISE_ADDR" ]; then
            bundle_cmd+=(--advertise-addr "$INSTALL_CHV_ADVERTISE_ADDR")
        fi
        if join_err="$("${bundle_cmd[@]}" 2>&1)"; then
            :
        else
            fatal "join bundle validation failed before any host change: ${join_err}"
        fi
    else
        JOIN_MODE_KIND="token"
        local token_args=()
        if [ -n "$INSTALL_CHV_JOIN_TOKEN_ENV" ]; then
            token_args=(--token-env "$INSTALL_CHV_JOIN_TOKEN_ENV")
        elif [ -n "$INSTALL_CHV_JOIN_TOKEN_FILE" ]; then
            token_args=(--token-file "$INSTALL_CHV_JOIN_TOKEN_FILE")
        else
            token_args=(--token-stdin)
        fi
        local token_cmd=("$helper" token
            --control-plane-url "$INSTALL_CHV_CONTROL_PLANE_URL"
            --ca-fingerprint "$INSTALL_CHV_CA_FINGERPRINT"
            --node-id "$INSTALL_CHV_NODE_ID"
            --advertise-addr "$INSTALL_CHV_ADVERTISE_ADDR"
            --agent-grpc-port "$agent_port"
            "${token_args[@]}"
            --out-dir "$join_stage")
        if join_err="$("${token_cmd[@]}" 2>&1)"; then
            :
        else
            fatal "join token enrollment failed before any host change: ${join_err}"
        fi
    fi
    JOIN_STAGE_DIR="$join_stage"

    # Read only the helper's public metadata outputs (never secrets) and
    # re-validate them before they are interpolated into TOML or messages.
    local staged_node_id staged_url staged_advertise staged_port
    staged_node_id="$(tr -d '\r\n' < "${join_stage}/node_id" 2>/dev/null)" \
        || fatal "join staging did not produce node_id metadata"
    staged_url="$(tr -d '\r\n' < "${join_stage}/control_plane_url" 2>/dev/null)" \
        || fatal "join staging did not produce control_plane_url metadata"
    staged_advertise="$(tr -d '\r\n' < "${join_stage}/advertise_addr" 2>/dev/null)" \
        || fatal "join staging did not produce advertise_addr metadata"
    staged_port="$(tr -d '\r\n' < "${join_stage}/agent_grpc_port" 2>/dev/null)" \
        || fatal "join staging did not produce agent_grpc_port metadata"

    valid_node_id "$staged_node_id" \
        || fatal "join staging produced an invalid node_id"
    case "$staged_url" in
        https://?*) ;;
        *) fatal "join staging produced a non-HTTPS control_plane_url" ;;
    esac
    is_ip_literal "$staged_advertise" \
        || fatal "join staging produced an invalid advertise_addr"
    is_loopback_or_unspecified "$staged_advertise" \
        && fatal "join staging produced a loopback/unspecified advertise_addr"
    [[ "$staged_port" =~ ^[0-9]+$ ]] && [ "$staged_port" -ge 1 ] && [ "$staged_port" -le 65535 ] \
        || fatal "join staging produced an invalid agent_grpc_port"

    JOIN_NODE_ID="$staged_node_id"
    JOIN_CONTROL_PLANE_URL="$staged_url"
    JOIN_ADVERTISE_ADDR="$staged_advertise"
    JOIN_AGENT_GRPC_PORT="$staged_port"
    CHV_NODE_ID="$JOIN_NODE_ID"
    INSTALL_CHV_NODE_ID="$JOIN_NODE_ID"
    INSTALL_CHV_CONTROL_PLANE_URL="$JOIN_CONTROL_PLANE_URL"
    INSTALL_CHV_ADVERTISE_ADDR="$JOIN_ADVERTISE_ADDR"
    info "Join inputs validated for node ${JOIN_NODE_ID} (${JOIN_MODE_KIND}); staged before any host change."
}

prepare_node_join_role() {
    node_join_fresh_host_preflight
    resolve_version
    download_release
    ROLE_RELEASE_PREPARED=1
    ensure_role_stage_dir
    stage_node_join_inputs
}

# Copy the helper-staged managed identity generation plus its durable enrollment
# marker into the agent runtime dir, owned by the unprivileged agent user.
install_join_token_identity() {
    local src="${JOIN_STAGE_DIR}/identity"
    local dst="${CHV_DATA_DIR}/agent/identity"
    local gen_count=0 gen_dir gen_name file mode

    [ -d "$src" ] && [ ! -L "$src" ] \
        || fatal "token join staging is missing the identity directory"
    [ -f "${src}/.enrollment-in-progress" ] && [ ! -L "${src}/.enrollment-in-progress" ] \
        || fatal "token join staging is missing the enrollment marker"

    install -d -m 0700 -o "$CHV_USER" -g "$CHV_USER" "$dst"
    for gen_dir in "$src"/g*; do
        [ -d "$gen_dir" ] && [ ! -L "$gen_dir" ] \
            || fatal "token join staging contains an invalid identity generation entry"
        gen_name="${gen_dir##*/}"
        [[ "$gen_name" =~ ^g[0-9]{13}-[0-9a-f]{12}$ ]] \
            || fatal "token join staging contains a malformed identity generation name"
        gen_count=$((gen_count + 1))
        install -d -m 0700 -o "$CHV_USER" -g "$CHV_USER" "${dst}/${gen_name}"
        for spec in \
            client.crt:0644 client.key:0600 ca.crt:0644 \
            server.crt:0644 server.key:0600 \
            enrollment.json:0644 node-credential.json:0600; do
            file="${spec%%:*}"
            mode="${spec##*:}"
            [ -f "${gen_dir}/${file}" ] && [ ! -L "${gen_dir}/${file}" ] \
                || fatal "token join staging identity generation is missing ${file}"
            install -m "$mode" -o "$CHV_USER" -g "$CHV_USER" \
                "${gen_dir}/${file}" "${dst}/${gen_name}/${file}"
        done
    done
    [ "$gen_count" -eq 1 ] \
        || fatal "token join staging must contain exactly one identity generation"
    install -m 0600 -o "$CHV_USER" -g "$CHV_USER" \
        "${src}/.enrollment-in-progress" "${dst}/.enrollment-in-progress"
    JOIN_IDENTITY_GENERATION="${gen_name}"
}

install_node_join_role() {
    local node_id="$JOIN_NODE_ID"
    local pki_dir="${CHV_CONFIG_DIR}/pki"
    local bootstrap_crt="" bootstrap_key=""

    info "Installing joined multi-host node ${node_id} (${JOIN_MODE_KIND})..."
    mkdir -p "$pki_dir"
    chmod 0750 "$pki_dir"
    chown root:"$CHV_USER" "$pki_dir" 2>/dev/null || true

    write_role_config "${pki_dir}/cp-server-ca.crt" 0644 "$CHV_USER" < "${JOIN_STAGE_DIR}/cp-server-ca.pem"
    write_role_config "${pki_dir}/cp-client-ca.crt" 0644 "$CHV_USER" < "${JOIN_STAGE_DIR}/cp-client-ca.pem"
    write_role_config "${pki_dir}/node-ca.crt" 0644 "$CHV_USER" < "${JOIN_STAGE_DIR}/node-ca.pem"

    if [ "$JOIN_MODE_KIND" = "bundle" ]; then
        bootstrap_crt="${pki_dir}/bootstrap-${node_id}.crt"
        bootstrap_key="${pki_dir}/bootstrap-${node_id}.key"
        write_role_config "$bootstrap_crt" 0644 "$CHV_USER" < "${JOIN_STAGE_DIR}/bootstrap.crt"
        write_role_config "$bootstrap_key" 0640 "$CHV_USER" < "${JOIN_STAGE_DIR}/bootstrap.key"
        write_role_config "${CHV_CONFIG_DIR}/bootstrap.token" 0640 "$CHV_USER" < "${JOIN_STAGE_DIR}/bootstrap.token"
    else
        install_join_token_identity
    fi

    # Joined nodes never receive the fleet-wide jwt.secret. The console is
    # explicitly disabled until per-node console trust exists (ADR-029 6.1).
    render_agent_join_config \
        "${CHV_CONFIG_DIR}/agent.toml" \
        "$JOIN_CONTROL_PLANE_URL" "$node_id" \
        "$INSTALL_CHV_AGENT_BIND" "$JOIN_ADVERTISE_ADDR" \
        "$bootstrap_crt" "$bootstrap_key"

    write_role_config "${CHV_CONFIG_DIR}/stord.toml" 0640 chv-stord <<EOF
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "${CHV_DATA_DIR}/storage/localdisk"
log_level = "info"
metrics_bind = "127.0.0.1:9101"
path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]
device_allowlist = ["/dev/dm-*", "/dev/mapper/*"]
EOF

    write_role_config "${CHV_CONFIG_DIR}/nwd.toml" 0640 "$CHV_USER" <<EOF
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"
metrics_bind = "127.0.0.1:9102"
EOF

    install_systemd_services

    if [ -d "$CHV_DATA_DIR/storage" ]; then
        chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/storage" 2>/dev/null || true
        chmod 770 "$CHV_DATA_DIR/storage" "$CHV_DATA_DIR/storage/localdisk" "$CHV_DATA_DIR/storage/lvm" 2>/dev/null || true
    fi
    mkdir -p "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true
    chown "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR/agent" 2>/dev/null || true
    chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true
    chmod 700 "$CHV_DATA_DIR/agent" 2>/dev/null || true
    chmod 775 "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true

    # New host only: start the compute-node services; never nginx or chv-controlplane.
    systemctl enable --now chv-stord chv-nwd
    systemctl enable --now chv-agent

    cat <<EOF

===============================================
  CHV Joined Node Ready (${JOIN_MODE_KIND})
===============================================

Version:        ${INSTALL_CHV_VERSION}
Node ID:        ${node_id}
Control plane:  ${JOIN_CONTROL_PLANE_URL}
Advertise:      ${JOIN_ADVERTISE_ADDR}:${JOIN_AGENT_GRPC_PORT}
Console:        disabled/unavailable (no per-node console trust; no /etc/chv/jwt.secret written)
$(if [ "$JOIN_MODE_KIND" = "bundle" ]; then
    printf 'Bootstrap files: %s / %s / %s\n' "$bootstrap_crt" "$bootstrap_key" "${CHV_CONFIG_DIR}/bootstrap.token"
    printf 'Join bundle:     %s\n' "$INSTALL_CHV_JOIN_BUNDLE"
else
    printf 'Enrollment:      completed via token-only CSR; staged generation %s\n' "$JOIN_IDENTITY_GENERATION"
fi)

Verify on the control plane (no existing service was restarted):

  chvctl node list
  # or the Hosts page in the Web UI (status Ready/TenantReady before placement)

Watch this node:

  journalctl -u chv-agent -f
$(if [ "$JOIN_MODE_KIND" = "bundle" ]; then
    printf '\nAfter the node is Ready, remove the join bundle and the bootstrap files above.\n'
fi)

Docs: docs/runbooks/multi-host-pki.md

EOF
}

prepare_node_role() {
    local node_id="$CHV_NODE_ID"
    local cert_identity cert_pub key_pub eku jwt_secret="" bootstrap_token=""

    ensure_role_stage_dir

    NODE_BOOTSTRAP_CERT_STAGED="${ROLE_STAGE_DIR}/bootstrap.crt"
    NODE_BOOTSTRAP_KEY_STAGED="${ROLE_STAGE_DIR}/bootstrap.key"
    NODE_BOOTSTRAP_TOKEN_STAGED="${ROLE_STAGE_DIR}/bootstrap.token"
    NODE_CP_CA_STAGED="${ROLE_STAGE_DIR}/cp-server-ca.crt"
    NODE_CLIENT_CA_STAGED="${ROLE_STAGE_DIR}/cp-client-ca.crt"

    role_stage_input "$INSTALL_CHV_BOOTSTRAP_CERT" "$NODE_BOOTSTRAP_CERT_STAGED"
    role_stage_input "$INSTALL_CHV_BOOTSTRAP_KEY" "$NODE_BOOTSTRAP_KEY_STAGED"
    role_stage_input "$INSTALL_CHV_CONTROL_PLANE_CA_CERT" "$NODE_CP_CA_STAGED"
    role_stage_input "$INSTALL_CHV_CLIENT_CA_CERT" "$NODE_CLIENT_CA_STAGED"

    # Token and JWT inputs are validated before the openssl check so that a
    # missing/unreadable token or JWT source (or a short secret) names the
    # actual bad input even on a host without openssl.
    if [ -n "$INSTALL_CHV_BOOTSTRAP_TOKEN_FILE" ]; then
        role_stage_input "$INSTALL_CHV_BOOTSTRAP_TOKEN_FILE" "$NODE_BOOTSTRAP_TOKEN_STAGED"
    else
        bootstrap_token="${INSTALL_CHV_BOOTSTRAP_TOKEN:-${CHV_BOOTSTRAP_TOKEN:-}}"
        [ -n "$bootstrap_token" ] \
            || fatal "--role=node requires a bootstrap token (--bootstrap-token, --bootstrap-token-file, or CHV_BOOTSTRAP_TOKEN)"
        printf '%s' "$bootstrap_token" > "$NODE_BOOTSTRAP_TOKEN_STAGED"
        chmod 0600 "$NODE_BOOTSTRAP_TOKEN_STAGED"
    fi

    # Resolve the shared secret into memory before any teardown; only the
    # credential file set is staged. Guard the reads so an unreadable file
    # cannot exit via set -e without naming the input.
    if [ -n "$INSTALL_CHV_JWT_SECRET_FILE" ]; then
        [ -s "$INSTALL_CHV_JWT_SECRET_FILE" ] \
            || fatal "JWT secret file not found: ${INSTALL_CHV_JWT_SECRET_FILE}"
        if ! jwt_secret="$(tr -d '[:space:]' < "$INSTALL_CHV_JWT_SECRET_FILE")"; then
            fatal "JWT secret file is not readable: ${INSTALL_CHV_JWT_SECRET_FILE}"
        fi
    elif [ -n "${CHV_JWT_SECRET:-}" ]; then
        jwt_secret="$CHV_JWT_SECRET"
    elif [ -s "${CHV_CONFIG_DIR}/jwt.secret" ]; then
        if ! jwt_secret="$(tr -d '[:space:]' < "${CHV_CONFIG_DIR}/jwt.secret")"; then
            fatal "could not read the shared JWT secret from ${CHV_CONFIG_DIR}/jwt.secret"
        fi
        if [ "$INSTALL_CHV_WIPE" = "1" ]; then
            warn "Reusing the control plane shared secret from ${CHV_CONFIG_DIR}/jwt.secret before --wipe removes it. The rebuilt node will keep the destroyed deployment's secret; pass --jwt-secret-file or CHV_JWT_SECRET to use the current control plane's secret explicitly."
        else
            warn "Reusing the control plane shared secret from ${CHV_CONFIG_DIR}/jwt.secret. Pass --jwt-secret-file or CHV_JWT_SECRET to be explicit."
        fi
    else
        fatal "--role=node requires the control plane's shared secret (--jwt-secret-file, CHV_JWT_SECRET, or ${CHV_CONFIG_DIR}/jwt.secret)"
    fi
    [ "${#jwt_secret}" -ge 32 ] \
        || fatal "the shared JWT secret is shorter than 32 characters; copy ${CHV_CONFIG_DIR}/jwt.secret from the control plane"
    JWT_SECRET="$jwt_secret"

    # Keep the openssl prerequisite immediately before the first openssl
    # invocation. This runs before install_dependencies and before --wipe, so
    # openssl may not have been installed by the installer yet.
    cmd_exists openssl \
        || fatal "openssl is required to validate node role certificates before any teardown; install openssl and retry"

    openssl x509 -in "$NODE_CP_CA_STAGED" -noout 2>/dev/null \
        || fatal "control-plane CA certificate is not a valid PEM certificate: ${INSTALL_CHV_CONTROL_PLANE_CA_CERT}"
    openssl x509 -in "$NODE_CLIENT_CA_STAGED" -noout 2>/dev/null \
        || fatal "client CA certificate is not a valid PEM certificate: ${INSTALL_CHV_CLIENT_CA_CERT}"
    openssl x509 -in "$NODE_BOOTSTRAP_CERT_STAGED" -noout 2>/dev/null \
        || fatal "bootstrap certificate is not a valid PEM certificate: ${INSTALL_CHV_BOOTSTRAP_CERT}"
    openssl pkey -in "$NODE_BOOTSTRAP_KEY_STAGED" -noout 2>/dev/null \
        || fatal "bootstrap key is not a valid PEM private key: ${INSTALL_CHV_BOOTSTRAP_KEY}"

    cert_pub="$(openssl x509 -in "$NODE_BOOTSTRAP_CERT_STAGED" -noout -pubkey 2>/dev/null \
        | openssl pkey -pubin -outform DER 2>/dev/null | sha256sum | awk '{print $1}')"
    key_pub="$(openssl pkey -in "$NODE_BOOTSTRAP_KEY_STAGED" -pubout -outform DER 2>/dev/null \
        | sha256sum | awk '{print $1}')"
    if [ -z "$cert_pub" ] || [ "$cert_pub" != "$key_pub" ]; then
        fatal "bootstrap certificate and private key do not match: ${INSTALL_CHV_BOOTSTRAP_CERT} / ${INSTALL_CHV_BOOTSTRAP_KEY}"
    fi

    eku="$(openssl x509 -in "$NODE_BOOTSTRAP_CERT_STAGED" -noout -ext extendedKeyUsage 2>/dev/null)"
    case "$eku" in
        *"TLS Web Client Authentication"*|*clientAuth*) ;;
        *) fatal "bootstrap certificate lacks the clientAuth EKU required for enrollment: ${INSTALL_CHV_BOOTSTRAP_CERT}" ;;
    esac

    # The bootstrap credential must name this node: enrollment binds the
    # asserted inventory node_id to the mTLS peer before the token is used.
    cert_identity="$(openssl x509 -in "$NODE_BOOTSTRAP_CERT_STAGED" -noout -ext subjectAltName 2>/dev/null \
        | tr ',' '\n' | sed -n 's/^[[:space:]]*DNS:[[:space:]]*//p' | head -n1)"
    if [ -z "$cert_identity" ]; then
        cert_identity="$(openssl x509 -in "$NODE_BOOTSTRAP_CERT_STAGED" -noout -subject -nameopt RFC2253 2>/dev/null \
            | sed 's/^subject=//' | tr ',' '\n' | sed -n 's/^CN=//p' | head -n1)"
    fi
    [ "$cert_identity" = "$node_id" ] \
        || fatal "bootstrap certificate identity '${cert_identity}' does not match --node-id '${node_id}'"

    info "Role inputs validated; node ${node_id} will be installed after the release is staged."
}

install_node_role() {
    local node_id="$CHV_NODE_ID"
    local pki_dir="${CHV_CONFIG_DIR}/pki"
    local bootstrap_crt="${pki_dir}/bootstrap-${node_id}.crt"
    local bootstrap_key="${pki_dir}/bootstrap-${node_id}.key"

    info "Installing multi-host node ${node_id}..."
    mkdir -p "$pki_dir"
    chmod 0750 "$pki_dir"
    chown root:"$CHV_USER" "$pki_dir" 2>/dev/null || true

    write_role_config "${pki_dir}/cp-server-ca.crt" 0644 "$CHV_USER" < "$NODE_CP_CA_STAGED"
    write_role_config "${pki_dir}/cp-client-ca.crt" 0644 "$CHV_USER" < "$NODE_CLIENT_CA_STAGED"
    write_role_config "$bootstrap_crt" 0644 "$CHV_USER" < "$NODE_BOOTSTRAP_CERT_STAGED"
    write_role_config "$bootstrap_key" 0640 "$CHV_USER" < "$NODE_BOOTSTRAP_KEY_STAGED"
    write_role_config "${CHV_CONFIG_DIR}/bootstrap.token" 0640 "$CHV_USER" < "$NODE_BOOTSTRAP_TOKEN_STAGED"

    render_agent_multihost_config \
        "${CHV_CONFIG_DIR}/agent.toml" \
        "$INSTALL_CHV_CONTROL_PLANE_URL" "$node_id" "$JWT_SECRET" \
        "$INSTALL_CHV_AGENT_BIND" "$INSTALL_CHV_ADVERTISE_ADDR" \
        "$bootstrap_crt" "$bootstrap_key"

    write_role_config "${CHV_CONFIG_DIR}/stord.toml" 0640 chv-stord <<EOF
socket_path = "/run/chv/stord/api.sock"
runtime_dir = "${CHV_DATA_DIR}/storage/localdisk"
log_level = "info"
metrics_bind = "127.0.0.1:9101"
path_allowlist = ["${CHV_DATA_DIR}/storage/localdisk", "${CHV_DATA_DIR}/storage/lvm", "${CHV_DATA_DIR}/agent/vms"]
device_allowlist = ["/dev/dm-*", "/dev/mapper/*"]
EOF

    write_role_config "${CHV_CONFIG_DIR}/nwd.toml" 0640 "$CHV_USER" <<EOF
socket_path = "/run/chv/nwd/api.sock"
runtime_dir = "/run/chv/nwd"
log_level = "info"
metrics_bind = "127.0.0.1:9102"
EOF

    install_systemd_services

    if [ -d "$CHV_DATA_DIR/storage" ]; then
        chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/storage" 2>/dev/null || true
        chmod 770 "$CHV_DATA_DIR/storage" "$CHV_DATA_DIR/storage/localdisk" "$CHV_DATA_DIR/storage/lvm" 2>/dev/null || true
    fi
    mkdir -p "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true
    chown "$CHV_USER:$CHV_USER" "$CHV_DATA_DIR/agent" 2>/dev/null || true
    chown -R "$CHV_USER:chv-stord" "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true
    chmod 700 "$CHV_DATA_DIR/agent" 2>/dev/null || true
    chmod 775 "$CHV_DATA_DIR/agent/vms" 2>/dev/null || true

    systemctl enable --now chv-stord chv-nwd
    systemctl enable --now chv-agent

    cat <<EOF

===============================================
  CHV Multi-Host Node Ready
===============================================

Version:        ${INSTALL_CHV_VERSION}
Node ID:        ${node_id}
Control plane:  ${INSTALL_CHV_CONTROL_PLANE_URL}
Advertise:      ${INSTALL_CHV_ADVERTISE_ADDR}:9443
Bootstrap pair: ${bootstrap_crt} (remove it after enrollment)

The agent is starting and will enroll with the one-time token. Watch it with:

  journalctl -u chv-agent -f
  # on the control plane: chvctl node list   (status TenantReady)

Docs: docs/runbooks/multi-host-pki.md

EOF
}

# Role re-runs must never tear down running workloads. A node with VMs is a
# production host, not a config refresh. The control-plane database is expected
# on a CP re-run and is preserved; only workload state (VMs, volumes, images)
# on that host is treated as destructive. --wipe remains the explicit override.
role_workload_state_present() {
    if [ -d "${CHV_DATA_DIR}/agent/vms" ] && [ -n "$(ls -A "${CHV_DATA_DIR}/agent/vms" 2>/dev/null)" ]; then
        return 0
    fi
    if [ -d "${CHV_DATA_DIR}/storage/localdisk" ] && [ -n "$(ls -A "${CHV_DATA_DIR}/storage/localdisk" 2>/dev/null)" ]; then
        return 0
    fi
    if [ -d "${CHV_DATA_DIR}/images" ] && [ -n "$(find "${CHV_DATA_DIR}/images" -mindepth 1 -maxdepth 1 ! -name "ubuntu-noble-${CHV_ARCH}.img" ! -name "ubuntu-noble-${CHV_ARCH}.img.tmp" -print -quit 2>/dev/null)" ]; then
        return 0
    fi
    if ls "${CHV_DATA_DIR}/agent/"*.img >/dev/null 2>&1; then
        return 0
    fi
    return 1
}

role_reinstall_guard() {
    [ "$INSTALL_CHV_WIPE" = "1" ] && return 0

    if [ -n "$(list_chv_vmm_processes)" ]; then
        fatal "CHV VMs are running on this host. A role re-run would stop the agent and can leave the VMs down. Drain/remove the VMs first, or rerun with --wipe to destroy them deliberately."
    fi

    case "$INSTALL_CHV_ROLE" in
        node)
            if persistent_data_present; then
                fatal "Persistent CHV node data exists (${CHV_DATA_DIR}/agent/vms, ${CHV_DATA_DIR}/agent/*.img, ${CHV_DATA_DIR}/storage/localdisk, ${CHV_DATA_DIR}/images, or ${CHV_DB_PATH}). Refusing to overwrite a working node on a re-run; drain it and rerun with --wipe to destroy the data deliberately."
            fi
            ;;
        control-plane)
            if role_workload_state_present; then
                fatal "This control-plane host also holds CHV workload state (VM disks or images). Refusing to stop the agent on a CP re-run; drain/remove the workloads or rerun with --wipe to destroy them deliberately."
            fi
            ;;
    esac
}

# Replace role binaries/configs without deleting the configs or credentials the
# current run already validated. The role installers write the replacements
# atomically after this returns.
prepare_role_reinstall() {
    role_reinstall_guard
    info "Preparing role reinstall (persistent state and validated inputs are preserved)..."

    for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done
    remove_running_chv_processes
    validate_no_chv_processes
    systemctl reset-failed chv-controlplane chv-agent chv-stord chv-nwd \
        2>/dev/null || true
    delete_chv_network_state
    rm -f "${CHV_RUN_DIR}/agent/api.sock" "${CHV_RUN_DIR}/stord/api.sock" "${CHV_RUN_DIR}/nwd/api.sock"
    rm -f "${CHV_RUN_DIR}"/nwd/dnsmasq-*.conf "${CHV_RUN_DIR}"/nwd/dnsmasq-*.hosts "${CHV_RUN_DIR}"/nwd/dnsmasq-*.pid "${CHV_RUN_DIR}"/nwd/dnsmasq-*.leases
    # Replaceable agent-dir artifacts only; configs, bootstrap.token and the
    # database stay until the role installers atomically replace/write them.
    rm -f "${CHV_DATA_DIR}/agent/agent.crt" "${CHV_DATA_DIR}/agent/agent.key" \
          "${CHV_DATA_DIR}/agent/ca.crt" \
          "${CHV_DATA_DIR}/agent/chv-nwd.toml" "${CHV_DATA_DIR}/agent/chv-stord.toml"
    rm -f "${CHV_DATA_DIR}/cache/agent-cache.json"
    info "Previous role services stopped; validated inputs preserved."
}

main() {
    if [ "$(id -u)" -ne 0 ]; then
        fatal "This installer must be run as root. Try: sudo ./scripts/install.sh"
    fi

    trap cleanup EXIT

    # Validate every role input BEFORE any destructive step. A --wipe run must
    # not destroy the existing deployment and only then abort because a
    # credential path or shared secret was wrong (#932). Node inputs are staged
    # in a pre-wipe-safe tmpfs directory and validated as the exact copy the
    # install later consumes; control-plane JWT inputs are checked
    # side-effect-free while PKI generation stays post-wipe.
    case "$INSTALL_CHV_ROLE" in
        node)
            CHV_NODE_ID="$INSTALL_CHV_NODE_ID"
            if is_node_join_mode; then
                prepare_node_join_role
            else
                prepare_node_role
            fi
            ;;
        control-plane)
            preflight_control_plane_role
            ;;
        all-in-one)
            if edge_tls_enabled \
                && { [ -n "$INSTALL_CHV_TLS_CERT" ] || [ -n "$INSTALL_CHV_TLS_KEY" ]; }; then
                validate_supplied_edge_tls
            fi
            ;;
    esac

    if [ "$INSTALL_CHV_WIPE" = "1" ]; then
        wipe_deployment
    fi

    install_dependencies
    setup_user_and_dirs
    # Resolve and persist the node identity BEFORE clean_previous_install
    # removes agent.toml and before generate_certs mints the enrollment client
    # certificate. That certificate's CN/SAN must name the same node id the
    # inventory asserts; EnrollNode rejects a peer cert that names another id.
    #
    # A control-plane-only host has no node identity; a node role must use the
    # operator-supplied --node-id so its bootstrap credential and inventory
    # row agree.
    if [ "$INSTALL_CHV_ROLE" != "control-plane" ]; then
        resolve_node_id
    fi

# Clean up previous installation artifacts
#
# Persistent state (VM runtime data, VM disk images, and the control-plane
# database) is only ever removed when the operator explicitly opts in via
# INSTALL_CHV_WIPE=1 (or --wipe/--fresh). A plain re-run must never silently
# destroy running VMs or the control-plane database, so it refuses to proceed
# when persistent data is present and otherwise only replaces the replaceable
# artifacts (sockets, configs, binaries, UI assets, caches).
persistent_data_present() {
    if [ -d "${CHV_DATA_DIR}/agent/vms" ] && [ -n "$(ls -A "${CHV_DATA_DIR}/agent/vms" 2>/dev/null)" ]; then
        return 0
    fi
    # Real volume files live in stord's localdisk runtime dir
    # (runtime_dir = "${CHV_DATA_DIR}/storage/localdisk" in the generated
    # stord config), not under agent/.
    if [ -d "${CHV_DATA_DIR}/storage/localdisk" ] && [ -n "$(ls -A "${CHV_DATA_DIR}/storage/localdisk" 2>/dev/null)" ]; then
        return 0
    fi
    # User-imported images share the images dir with the base image the
    # script manages itself (BASE_IMAGE_PATH); any other file there is
    # persistent data a plain re-run must not destroy.
    if [ -d "${CHV_DATA_DIR}/images" ] && [ -n "$(find "${CHV_DATA_DIR}/images" -mindepth 1 -maxdepth 1 ! -name "ubuntu-noble-${CHV_ARCH}.img" ! -name "ubuntu-noble-${CHV_ARCH}.img.tmp" -print -quit 2>/dev/null)" ]; then
        return 0
    fi
    if [ -f "${CHV_DB_PATH}" ]; then
        return 0
    fi
    if ls "${CHV_DATA_DIR}/agent/"*.img >/dev/null 2>&1; then
        return 0
    fi
    return 1
}

clean_previous_install() {
    if [ "$INSTALL_CHV_WIPE" = "1" ]; then
        info "INSTALL_CHV_WIPE=1: persistent VM and control-plane database state will be wiped."
    elif [ "$INSTALL_CHV_ROLE" = "all-in-one" ] && persistent_data_present; then
        fatal "Persistent CHV data exists (${CHV_DATA_DIR}/agent/vms, ${CHV_DATA_DIR}/agent/*.img, ${CHV_DATA_DIR}/storage/localdisk, ${CHV_DATA_DIR}/images, or ${CHV_DB_PATH}).
Refusing to overwrite it on a re-run. To destroy existing VMs and the control-plane
database, rerun with INSTALL_CHV_WIPE=1 (or --wipe/--fresh)."
    fi

    info "Cleaning previous installation..."
    # Stop the control plane and the agent first so nothing reconciles the
    # VMs back, terminate any VMM that outlived the agent, then take storage
    # and network down (same order as wipe_deployment and package removal).
    for svc in chv-controlplane chv-agent; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done
    remove_running_chv_vmms
    for svc in chv-stord chv-nwd; do
        systemctl stop "$svc" 2>/dev/null || true
        systemctl disable "$svc" 2>/dev/null || true
    done
    remove_running_chv_processes
    validate_no_chv_processes
    systemctl reset-failed chv-controlplane chv-agent chv-stord chv-nwd \
        2>/dev/null || true
    delete_chv_network_state
    rm -f "${CHV_RUN_DIR}/agent/api.sock" "${CHV_RUN_DIR}/stord/api.sock" "${CHV_RUN_DIR}/nwd/api.sock"
    rm -f "${CHV_RUN_DIR}"/nwd/dnsmasq-*.conf "${CHV_RUN_DIR}"/nwd/dnsmasq-*.hosts "${CHV_RUN_DIR}"/nwd/dnsmasq-*.pid "${CHV_RUN_DIR}"/nwd/dnsmasq-*.leases
    # Remove old configs (will be regenerated)
    rm -f "${CHV_CONFIG_DIR}/agent.toml" "${CHV_CONFIG_DIR}/controlplane.toml" \
          "${CHV_CONFIG_DIR}/stord.toml" "${CHV_CONFIG_DIR}/nwd.toml" \
          "${CHV_CONFIG_DIR}/bootstrap.token" "${CHV_CONFIG_DIR}/webui.env"
    # Remove replaceable agent-dir artifacts (certs and daemon configs are
    # re-created from /etc/chv at startup).
    rm -f "${CHV_DATA_DIR}/agent/agent.crt" "${CHV_DATA_DIR}/agent/agent.key" \
          "${CHV_DATA_DIR}/agent/ca.crt" \
          "${CHV_DATA_DIR}/agent/chv-nwd.toml" "${CHV_DATA_DIR}/agent/chv-stord.toml"
    # Persistent VM/volume/database state: gated on the explicit wipe flag.
    if [ "$INSTALL_CHV_WIPE" = "1" ]; then
        rm -rf "${CHV_DATA_DIR}/agent/vms" "${CHV_DATA_DIR}/agent/"*.img
        rm -f "${CHV_DB_PATH}" "${CHV_DB_PATH}-wal" "${CHV_DB_PATH}-shm" "${CHV_DB_PATH}-journal"
        # Same disposable monitoring state as wipe_deployment (#797); calling
        # it twice is harmless, but keeping it here makes the store removal
        # hold even if the caller skips wipe_deployment.
        rm -rf "${CHV_DATA_DIR}/monitoring"
        remove_agent_authority_state
    fi
    # Remove old cache
    rm -f "${CHV_DATA_DIR}/cache/agent-cache.json"
    info "Previous installation cleaned."
}

# cluster-1.0 E01: role installs validate and stage every input, and stage the
# release, BEFORE any destructive teardown. A node's file inputs are staged and
# validated at the top of main(), before --wipe; the control-plane PKI is
# generated here because it needs the post-wipe config root. The service stop
# happens only after the role guard proves no workloads are running. all-in-one
# keeps the qualified path below unchanged.
if [ "$INSTALL_CHV_ROLE" != "all-in-one" ]; then
    case "$INSTALL_CHV_ROLE" in
        control-plane) prepare_control_plane_role ;;
        # A node install staged and validated its inputs at the top of main(),
        # before wipe_deployment. Re-staging here would re-read the caller's
        # paths and reintroduce the swap-after-validation window (#932).
        node) ;;
        *) fatal "unhandled role ${INSTALL_CHV_ROLE}" ;;
    esac

    if [ "$ROLE_RELEASE_PREPARED" != "1" ]; then
        resolve_version
        download_release
    fi
    if is_node_join_mode; then
        # Online join is new-host-only and already passed its fresh-host
        # preflight. Never call the legacy reinstall/teardown path.
        install_role_binaries
        install_cloud_hypervisor
        copy_firmware        # explicit INSTALL_CHV_FIRMWARE_OVERRIDE wins if set
        download_firmware    # otherwise fetch the pinned firmware into ${FIRMWARE_PATH}
        install_node_join_role
        return 0
    fi
    # Key removal is destructive but is the explicit conversion contract; check
    # the workload guard first so a refused re-run cannot cost the old keys.
    if [ "$INSTALL_CHV_ROLE" = "node" ]; then
        role_reinstall_guard
        refuse_control_plane_keys_on_node
    fi
    prepare_role_reinstall
    install_role_binaries

    case "$INSTALL_CHV_ROLE" in
        control-plane)
            # The control plane registers the configured firmware artifact's
            # content identity for v1 boot admission; provision the same pinned
            # firmware as node roles so a clean control-plane-only install does
            # not start without boot_firmware_artifacts and fail VM creates
            # closed with BOOT_ARTIFACT_UNAVAILABLE.
            copy_firmware        # explicit INSTALL_CHV_FIRMWARE_OVERRIDE wins if set
            download_firmware    # otherwise fetch the pinned firmware into ${FIRMWARE_PATH}
            install_control_plane_role
            ;;
        node)
            install_cloud_hypervisor
            copy_firmware        # explicit INSTALL_CHV_FIRMWARE_OVERRIDE wins if set
            download_firmware    # otherwise fetch the pinned firmware into ${FIRMWARE_PATH}
            install_node_role
            ;;
    esac
    return 0
fi

clean_previous_install

resolve_version
download_release
install_binaries_and_assets
install_cloud_hypervisor
download_base_image
copy_firmware        # explicit INSTALL_CHV_FIRMWARE_OVERRIDE wins if set
download_firmware    # otherwise fetch the pinned firmware into ${FIRMWARE_PATH}
generate_certs
setup_network
install_configs
create_encryption_env
create_bootstrap_token
install_systemd_services
install_nginx
start_services

# Seed bootstrap admin (must run before import_base_image which authenticates).
seed_admin_user || fatal "Failed to seed bootstrap admin user."

# Temporarily clear must_change_password so the install script's own API calls
# (image import, network + VM creation) are not blocked by the password-rotation
# middleware.  The flag is restored to 1 in cleanup() / reset_must_change_password()
# so the operator is still forced to rotate on first UI login.
info "Temporarily clearing must_change_password for install-time API seeding..."
# Record the intent before the write: the SQL may have committed even when
# the helper reports a restart/health failure, and cleanup must still restore
# the flag.
ADMIN_FLAG_MANAGED=1
chv_sqlite_offline "${CHV_DB_PATH}" \
    "UPDATE users SET must_change_password = 0 WHERE username = 'admin';" \
    || warn "Failed to clear must_change_password; API seeding may be blocked."
ensure_chv_db_ownership

import_base_image

if [ "${INSTALL_CHV_NO_SEED:-0}" != "1" ]; then
    seed_dev_resources
fi

LOCAL_IP=$(get_local_ip)

cat <<EOF

===============================================
  CHV All-in-One Installation Complete!
===============================================

Version:        ${INSTALL_CHV_VERSION}
Node ID:        ${CHV_NODE_ID}
Web UI:         $(edge_tls_enabled && printf 'https' || printf 'http')://${LOCAL_IP}/
API:            http://127.0.0.1:8080/ (loopback)
$(if edge_tls_enabled; then echo "TLS edge:       :443 (HTTP :80 redirects to HTTPS; HSTS + Secure cookies enabled)"; else echo "TLS edge:       DISABLED (plaintext :80 via INSTALL_CHV_PLAINTEXT_HTTP=1 — INSECURE)"; fi)
Console:        /ws/vms/... -> BFF 127.0.0.1:8080 through the TLS edge,
                bridged over the existing single-host agent Unix socket (no new node port).
                console_bind stays 127.0.0.1:8444 loopback-only;
                never expose :8444. Legacy map
                ${CHV_NGINX_DIR}/conf.d/chv-console-backends.conf is created
                once/preserved but deprecated and not required. Restrict the
                existing management mTLS :9443 to the control-plane/management network
                firewall (ADR-029, #1348).
Database:       ${CHV_DB_PATH}
EOF
    if [ "$INSTALL_CHV_NO_BRIDGE" = "1" ]; then
        cat <<EOF2
Bridge:         skipped (INSTALL_CHV_NO_BRIDGE=1; networks are created via
                the API and managed by chv-nwd)
EOF2
    elif [ "${INSTALL_CHV_NO_SEED:-0}" != "1" ]; then
        cat <<EOF2
Network:        default (${INSTALL_CHV_BRIDGE_CIDR}) on a chv-nwd br-<id>
Upstream iface: ${INSTALL_CHV_BRIDGE_IFACE} (NAT enabled; legacy ${INSTALL_CHV_BRIDGE_NAME} skipped)
EOF2
    else
        cat <<EOF2
Bridge:         ${INSTALL_CHV_BRIDGE_NAME} (${INSTALL_CHV_BRIDGE_CIDR})
Upstream iface: ${INSTALL_CHV_BRIDGE_IFACE} (NAT enabled)
EOF2
    fi
    cat <<EOF

Services:
  systemctl status chv-controlplane
  systemctl status chv-agent
  systemctl status nginx

Logs:
  journalctl -u chv-controlplane -f
  journalctl -u chv-agent -f

Defaults:
  Admin login:   admin / (see /etc/chv/initial_admin_password)
                 The bootstrap password is in that file (mode 0600 root).
                 You will be required to rotate it on first login.
  Bootstrap token: one-time; delete it after the node enrolls.
                 The API seeding path leaves its expiry unset; the
                 sqlite fallback sets one hour.

EOF
}

# Allow sourcing for the signature negative test without running the installer.
# stdin execution (curl | sudo bash -s) leaves BASH_SOURCE empty; a file
# execution has BASH_SOURCE[0] == $0; a sourcing has BASH_SOURCE[0] != $0.
if [ -z "${BASH_SOURCE[0]:-}" ] || [ "${BASH_SOURCE[0]:-}" = "$0" ]; then
    main "$@"
fi

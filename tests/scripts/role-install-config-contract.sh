#!/usr/bin/env bash
# Render the multi-host role-install TOMLs without touching the host.
#
# Sources scripts/install.sh (which only parses arguments at source time) and
# calls the same renderer functions the role installer uses. The Rust contract
# test crates/chv-config/tests/role_install_configs.rs loads these files through
# chv_config::load_controlplane_config / load_agent_config.
#
# Usage: role-install-config-contract.sh <out-dir>
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
OUT="${1:-}"

if [[ -z $OUT ]]; then
    echo "usage: $0 <out-dir>" >&2
    exit 1
fi
mkdir -p "$OUT/pki"

# Source the installer without invoking main. Keep a clean argument list so
# the embedded role validation sees the default all-in-one shape.
set --
# shellcheck source=/dev/null
source "${REPO_ROOT}/scripts/install.sh" >/dev/null

CHV_CONFIG_DIR="$OUT"
CHV_DATA_DIR="$OUT/data"
CHV_UI_DIR="$OUT/ui"
CHV_MIGRATIONS_DIR="$OUT/migrations"
# shellcheck disable=SC2034
CHV_MONITORING_MIGRATIONS_DIR="$OUT/monitoring-migrations"
# shellcheck disable=SC2034
CHV_DB_PATH="$OUT/data/controlplane.db"
JWT_SECRET="test-role-install-shared-secret-0123456789abcdef"

render_controlplane_multihost_config \
    "$OUT/controlplane.toml" "0.0.0.0:8443" "$JWT_SECRET" "192.0.2.12"

render_agent_multihost_config \
    "$OUT/agent.toml" "https://192.0.2.12:8443" "node-a" "$JWT_SECRET" \
    "0.0.0.0:9443" "192.0.2.11" \
    "$OUT/pki/bootstrap-node-a.crt" "$OUT/pki/bootstrap-node-a.key"

render_agent_join_config \
    "$OUT/agent-join-bundle.toml" "https://192.0.2.12:8443" "node-a" \
    "0.0.0.0:9443" "192.0.2.11" \
    "$OUT/pki/bootstrap-node-a.crt" "$OUT/pki/bootstrap-node-a.key"

render_agent_join_config \
    "$OUT/agent-join-token.toml" "https://192.0.2.12:8443" "node-a" \
    "0.0.0.0:9443" "192.0.2.11"

printf 'rendered %s, %s, %s, and %s\n' \
    "$OUT/controlplane.toml" "$OUT/agent.toml" \
    "$OUT/agent-join-bundle.toml" "$OUT/agent-join-token.toml"

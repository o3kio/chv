#!/usr/bin/env bash
# lib.sh — shared helpers for the prompt-04 qualification harness
# (scripts/integration/qual/).
#
# Sourced by env-preflight.sh, deploy.sh and the per-milestone scenario
# scripts. Provides logging, hard/soft assertions, wait loops, a hermetic
# chvctl wrapper, and forbidden-outcome residue checks.
#
# Conventions:
# - A scenario FAILS on the first hard assertion (die); soft assertions
#   (error/pass) accumulate in ERRORS and fail the run at the end.
# - Forbidden-outcome assertions are first-class: every destructive or
#   recovery scenario must assert what must NOT exist/process/state remain,
#   not merely eventual success.
# - Nothing here uses CHV_ALLOW_INSECURE; a production build refuses it
#   anyway (prompt 03 / #233 + the agent gate).

# ---------------------------------------------------------------------------
# Logging
# ---------------------------------------------------------------------------
QUAL_ERRORS=0
QUAL_WARNINGS=0

qual_info() { echo "[QUAL][INFO] $*" >&2; }
qual_pass() { echo "[QUAL][PASS] $*" >&2; }
qual_warn() { echo "[QUAL][WARN] $*" >&2; QUAL_WARNINGS=$((QUAL_WARNINGS + 1)); }
qual_error() {
    echo "[QUAL][FAIL] $*" >&2
    QUAL_ERRORS=$((QUAL_ERRORS + 1))
    if [ -n "${QUAL_FAIL_FAST:-}" ]; then
        exit 1
    fi
}
qual_die() { echo "[QUAL][FATAL] $*" >&2; exit 1; }

qual_summary() {
    local label="$1"
    echo "" >&2
    echo "[QUAL] ===== $label =====" >&2
    echo "[QUAL] errors=$QUAL_ERRORS warnings=$QUAL_WARNINGS" >&2
    [ "$QUAL_ERRORS" -eq 0 ] || return 1
}

# ---------------------------------------------------------------------------
# Assertions
# ---------------------------------------------------------------------------
assert_cmd_ok() {
    local desc="$1"
    shift
    if "$@" >/dev/null 2>&1; then
        qual_pass "$desc"
    else
        qual_error "$desc (command failed: $*)"
        return 1
    fi
}

assert_contains() {
    local desc="$1" haystack="$2" needle="$3"
    if printf '%s' "$haystack" | grep -qF -- "$needle"; then
        qual_pass "$desc"
    else
        qual_error "$desc (missing: '$needle')"
        return 1
    fi
}

assert_not_contains() {
    local desc="$1" haystack="$2" needle="$3"
    if printf '%s' "$haystack" | grep -qF -- "$needle"; then
        qual_error "$desc (forbidden content present: '$needle')"
        return 1
    fi
    qual_pass "$desc"
}

assert_file_exists() {
    local desc="$1" path="$2"
    if [ -e "$path" ]; then
        qual_pass "$desc"
    else
        qual_error "$desc (missing: $path)"
        return 1
    fi
}

assert_file_contains() {
    local desc="$1" path="$2" needle="$3"
    if [ ! -e "$path" ]; then
        qual_error "$desc (file missing: $path)"
        return 1
    fi
    if grep -qF -- "$needle" "$path" 2>/dev/null; then
        qual_pass "$desc"
    else
        qual_error "$desc ('$needle' not in $path)"
        return 1
    fi
}

assert_process_alive() {
    local desc="$1" pid="$2"
    if kill -0 "$pid" 2>/dev/null; then
        qual_pass "$desc"
    else
        qual_error "$desc (pid $pid not alive)"
        return 1
    fi
}

# ---------------------------------------------------------------------------
# Wait loops
# ---------------------------------------------------------------------------
# wait_for DESC TIMEOUT_SECS CMD... — poll CMD until it exits 0.
wait_for() {
    local desc="$1" timeout="$2"
    shift 2
    local waited=0
    while ! "$@" >/dev/null 2>&1; do
        sleep 2
        waited=$((waited + 2))
        if [ "$waited" -ge "$timeout" ]; then
            qual_error "$desc (timed out after ${timeout}s)"
            return 1
        fi
    done
    qual_pass "$desc"
}

# wait_vm_guest_stopped VM [TIMEOUT] — wait for a graceful `vm stop` to
# reach a terminal GUEST state. Under the --no-shutdown contract the VMM
# is deliberately retained after the guest shuts down; DeleteVm is what
# explicitly stops it. Waiting for the CH process to exit here is wrong
# (it burns the full timeout and mislabels a correct stop as a failure).
# The VM's VMM must still be alive; only its API state tells us the guest
# is down. A live process whose API socket never answers for 3 strikes is
# the known #345 wedge and gets the documented SIGKILL remediation
# (WARN, not error — the operator path). Sets VM_LAST_STOP_WEDGED=1 when
# that remediation fires so perf accounting can annotate the sample.
wait_vm_guest_stopped() {
    local vm="$1" timeout="${2:-${STOP_TIMEOUT:-240}}" waited=0 strikes=0 pid
    local sock="${VMS_DIR}/${vm}/vm.sock" info state
    while :; do
        if ! pgrep -f "(^|/)cloud-hypervisor( |$).*vms/${vm}" >/dev/null 2>&1; then
            qual_pass "vm ${vm}: guest down (VMM exited)"
            return 0
        fi
        info="$(curl -sg --max-time 2 --unix-socket "$sock" \
            http://localhost/api/v1/vm.info 2>/dev/null || true)"
        state="$(printf '%s' "$info" | python3 -c '
import json, sys
try:
    print(json.load(sys.stdin).get("state", ""))
except Exception:
    print("")' 2>/dev/null || true)"
        case "$state" in
            Shutdown|Created)
                qual_pass "vm ${vm}: guest reached terminal state ${state}; VMM retained per --no-shutdown"
                return 0
                ;;
            "")
                strikes=$((strikes + 1))
                if [ "$strikes" -ge 3 ]; then
                    pid="$(pgrep -f "(^|/)cloud-hypervisor( |$).*vms/${vm}" | head -1)"
                    VM_LAST_STOP_WEDGED=1
                    qual_warn "wait_vm_guest_stopped(${vm}): known #345 wedge — CH ${pid:-?} alive with a dead API after the graceful stop; remediating with SIGKILL (the documented operator path)"
                    [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null || true
                    strikes=0
                fi
                ;;
            *) strikes=0 ;;
        esac
        sleep 2
        waited=$((waited + 2))
        if [ "$waited" -ge "$timeout" ]; then
            qual_error "wait_vm_guest_stopped(${vm}): guest did not reach a terminal state within ${timeout}s"
            return 1
        fi
    done
}

# ---------------------------------------------------------------------------
# Forbidden-outcome residue checks (used by every teardown)
# ---------------------------------------------------------------------------
# count_cloud_hypervisor_processes — number of running cloud-hypervisor
# processes on the host (excluding grep itself). pgrep exits 1 when none
# match (the desired state) — must not trip pipefail.
#
# NOTE: pgrep -x cannot be used here — /proc/<pid>/comm is truncated to
# 15 chars and "cloud-hypervisor" is 16, so an exact-name match never
# fires and the count is always 0 (found by M4.3 run 3; until then no
# leg ever ran a CH, so the residue checks, while vacuous, never
# recorded a false PASS). Match the executable in the full command line
# instead.
count_cloud_hypervisor_processes() {
    { pgrep -f '(^|/)cloud-hypervisor( |$)' 2>/dev/null || true; } | wc -l | tr -d ' '
}

# assert_no_ch_residue DESC — no cloud-hypervisor processes remain.
assert_no_ch_residue() {
    local desc="$1"
    local n
    n="$(count_cloud_hypervisor_processes)"
    if [ "$n" -eq 0 ]; then
        qual_pass "$desc (no cloud-hypervisor processes)"
    else
        qual_error "$desc (FORBIDDEN: $n cloud-hypervisor process(es) remain)"
        pgrep -af '(^|/)cloud-hypervisor( |$)' >&2 || true
        return 1
    fi
}

# assert_no_tap_residue DESC PREFIX — no tap interfaces with PREFIX remain.
assert_no_tap_residue() {
    local desc="$1" prefix="$2"
    local taps
    taps="$(ip -o link show 2>/dev/null | awk -F': ' '{print $2}' | grep -E "^${prefix}" || true)"
    if [ -z "$taps" ]; then
        qual_pass "$desc (no tap residue)"
    else
        qual_error "$desc (FORBIDDEN: tap interfaces remain: $(echo "$taps" | tr '\n' ' '))"
        return 1
    fi
}

# ---------------------------------------------------------------------------
# Hermetic chvctl wrapper
# ---------------------------------------------------------------------------
# qual_chvctl — runs chvctl with the deployment's server URL and isolated
# credential storage. Requires QUAL_CHVCTL, QUAL_BFF_URL and
# QUAL_CHVCTL_CONFIG_DIR to be set by the sourcing script.
qual_chvctl() {
    [ -n "${QUAL_CHVCTL:-}" ] || qual_die "QUAL_CHVCTL not set (path to chvctl binary)"
    [ -n "${QUAL_BFF_URL:-}" ] || qual_die "QUAL_BFF_URL not set"
    [ -n "${QUAL_CHVCTL_CONFIG_DIR:-}" ] || qual_die "QUAL_CHVCTL_CONFIG_DIR not set"
    XDG_CONFIG_HOME="$QUAL_CHVCTL_CONFIG_DIR" \
        "$QUAL_CHVCTL" --server "$QUAL_BFF_URL" "$@"
}

# node_is_tenant_ready — the control plane's observed state for QUAL_NODE_ID is
# TenantReady, which placement requires. Killing a supervised child (nwd/stord),
# or restarting the agent while a supervised child is stopping/starting (Leg G
# stops both), makes the agent report Degraded on the health probe that fails —
# on an agent restart, that is its first tick, when the replacement child is not
# ready yet. A bare agent restart that adopts live child sockets stays healthy.
# The state returns to TenantReady on a later tick (5 s cadence). Scenarios that
# create a VM right after such a restart must poll this, not socket liveness or
# the inventory row: both can be current while the observed state is still
# Degraded, and placement then refuses with `lifecycle state is Degraded`. The
# 2026-12-12 lanes hit this at m4.4/m4.5 Leg C (run 48903981698) and m4.5 Leg G
# (run 48913210110).
node_is_tenant_ready() {
    [ -n "${QUAL_NODE_ID:-}" ] || return 1
    qual_chvctl --output json node list 2>/dev/null \
        | python3 -c 'import json,sys
nodes = json.load(sys.stdin)
target = sys.argv[1]
raise SystemExit(0 if any(n.get("node_id") == target and n.get("state") == "TenantReady" for n in nodes) else 1)' \
            "$QUAL_NODE_ID"
}

# ---------------------------------------------------------------------------
# Migration authorization (issue #663)
# ---------------------------------------------------------------------------
# mint_migration_authorization VOLUME_ID SIZE_BYTES [DEST_NODE] [SOURCE_NODE] [TTL_S]
#
# Mints the control-plane-issued token that a migration receiver requires
# before it creates a receiving volume. Must stay byte-compatible with
# `chv_common::migration_auth::MigrationTokenCodec`:
#
#   key       = HMAC-SHA256(secret, "chv/stord/migration-authorization/key/v1")
#   payload   = canonical JSON of the claims, in declaration order:
#               version, source_node, destination_node, volume_id,
#               size_bytes, issued_at_unix_ms, expires_at_unix_ms, nonce
#   signature = HMAC-SHA256(key, "chv/stord/migration-authorization/token/v1\0" || payload)
#   token     = "v1." || hex(payload) || "." || hex(signature)
#
# The harness mints these itself because scenario stords are triggered
# directly over gRPC, bypassing the control plane that would normally mint
# the token at MigrateVm dispatch. Python3 is already a harness requirement;
# using it (rather than shell string building) keeps the JSON escaping and
# raw-byte HMAC exact.
mint_migration_authorization() {
    local volume_id="$1" size_bytes="$2"
    local dest="${3:-${QUAL_MIGRATION_DEST_NODE_ID:-qual-migration-dst}}"
    local source="${4:-${QUAL_NODE_ID:-qual-migration-src}}"
    local ttl="${5:-300}"
    local secret_file="${QUAL_MIGRATION_SECRET_FILE:-}"

    [ -n "$volume_id" ] || qual_die "mint_migration_authorization: volume id is required"
    [ -n "$size_bytes" ] || qual_die "mint_migration_authorization: size_bytes is required"
    [ -n "$secret_file" ] || qual_die "mint_migration_authorization: QUAL_MIGRATION_SECRET_FILE is not set"
    [ -r "$secret_file" ] || qual_die "mint_migration_authorization: secret file is not readable: ${secret_file}"

    python3 - "$secret_file" "$volume_id" "$size_bytes" "$dest" "$source" "$ttl" <<'PYEOF'
import hashlib
import hmac
import json
import secrets
import sys
import time

secret_file, volume_id, size_bytes, dest, source, ttl = sys.argv[1:7]

with open(secret_file, "r", encoding="utf-8") as f:
    # Rust trims the file contents; mirror that exactly.
    secret = f.read().strip().encode("utf-8")
if len(secret) < 32:
    sys.exit(f"migration signing secret is shorter than 32 bytes ({len(secret)})")

key = hmac.new(
    secret,
    b"chv/stord/migration-authorization/key/v1",
    hashlib.sha256,
).digest()

now_ms = int(time.time() * 1000)
ttl_ms = int(ttl) * 1000
claims = {
    "version": 1,
    "source_node": source,
    "destination_node": dest,
    "volume_id": volume_id,
    "size_bytes": int(size_bytes),
    "issued_at_unix_ms": now_ms,
    "expires_at_unix_ms": now_ms + ttl_ms,
    "nonce": secrets.token_hex(16),
}
# separators=(',', ':') matches serde_json::to_vec (no whitespace).
payload = json.dumps(claims, separators=(",", ":")).encode("utf-8")
signature = hmac.new(
    key,
    b"chv/stord/migration-authorization/token/v1\0" + payload,
    hashlib.sha256,
).hexdigest()
print(f"v1.{payload.hex()}.{signature}")
PYEOF
}

# ---------------------------------------------------------------------------
# Misc helpers
# ---------------------------------------------------------------------------
sha256_of() { sha256sum "$1" | awk '{print $1}'; }

# sqlite_exec DB SQL — execute SQL against a sqlite DB (python3 stdlib; the
# sqlite3 CLI is not guaranteed on qualification hosts).
sqlite_exec() {
    local db="$1" sql="$2"
    python3 - "$db" "$sql" <<'PYEOF'
import sqlite3, sys
db, sql = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(db)
conn.execute(sql)
conn.commit()
conn.close()
PYEOF
}

# sqlite_query DB SQL — print rows (pipe-separated) from a sqlite DB.
# CRITICAL: live reads of a database the control-plane has open MUST use a
# read-only URI — a read-write python connection that closes while the CP's
# pool connections are idle acquires the exclusive lock, checkpoints, and
# UNLINKS the -wal/-shm sidecars; the CP's open connections then write new
# commits into the unlinked WAL inode (silent data loss). Verified
# empirically with strace (M4.1 evidence §4).
sqlite_query() {
    local db="$1" sql="$2"
    python3 - "$db" "$sql" <<'PYEOF'
import sqlite3, sys
db, sql = sys.argv[1], sys.argv[2]
conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
for row in conn.execute(sql):
    print("|".join(str(c) if c is not None else "" for c in row))
conn.close()
PYEOF
}

# bcrypt_hash PASSWORD — print a bcrypt hash (htpasswd from apache2-utils;
# installed by env-preflight.sh).
bcrypt_hash() {
    htpasswd -bnBC 10 "" "$1" 2>/dev/null | tr -d ':\n' | sed 's/^\$2y\$/\$2b\$/'
}

# ---------------------------------------------------------------------------
# nwd durable-journal isolation
# ---------------------------------------------------------------------------
# nwd hardcodes its durable state roots to /var/lib/chv/nwd/{topologies,
# policies,exposures,dhcp} (chv-nwd-core topology_store.rs/policy_store.rs/
# exposure_store.rs/dhcp.rs) and replays every journaled topology on startup
# (handlers.rs recover_topologies; log line "recovering journaled network
# topologies"). That path is host-global — not
# part of CHV_QUAL_ROOT or the per-deployment test dir — so a journal left by
# one deployment is replayed by the next: it recreates that network's bridge
# and gateway route. When two networks share the qualification CIDR, Linux
# routes through the FIRST bridge, so every host→guest assertion fails for a
# reason unrelated to the candidate (run 46392935101: 30 routes for
# 10.200.0.0/24 after four weeks of leaked journals).
#
# The nightly lane clears these roots in its preflight sweep, and each
# deployment snapshots/removes only the entries it created. CHV_NWD_STATE_ROOT
# exists so the offline invariant test can point the helpers at a temp dir;
# every qualification invocation uses the candidate's real path.
NWD_STATE_ROOT="${CHV_NWD_STATE_ROOT:-/var/lib/chv/nwd}"
NWD_STATE_SUBDIRS="topologies policies exposures dhcp"
# Deliberately NOT swept: the fabric ownership journal and host WireGuard key
# under /var/lib/chv/nwd/fabric (chv-nwd-core fabric.rs, chv-config lib.rs).
# The qualification nwd.toml never enables [fabric], so the lane cannot write
# it, and deleting it would destroy a real fabric install's identity. The
# invariant test asserts this exclusion stays in sync with the source.
# shellcheck disable=SC2034  # consumed by tests/scripts/qual-harness-invariants.sh
NWD_STATE_EXCLUDED_SUBDIRS="fabric"

# nwd_state_entries SUBDIR — print every entry name, including hidden and
# dangling-symlink entries. `ls -A` counts those too, so enumeration must
# agree with is_empty or a sweep can deadlock forever on an entry it can see
# but never delete.
nwd_state_entries() {
    local d="$1"
    [ -d "${NWD_STATE_ROOT}/${d}" ] || return 0
    find "${NWD_STATE_ROOT}/${d}" -mindepth 1 -maxdepth 1 -printf '%f\n' 2>/dev/null
}

# nwd_state_snapshot OUTDIR — record the current entry names per subdir.
nwd_state_snapshot() {
    local out="$1" d
    mkdir -p "$out" || return 1
    for d in $NWD_STATE_SUBDIRS; do
        mkdir -p "${NWD_STATE_ROOT}/${d}" || return 1
        # A failed listing must not leave an empty .before: every pre-existing
        # entry would then look new and teardown would delete it.
        nwd_state_entries "$d" > "${out}/${d}.before" || return 1
    done
}

# nwd_state_list — print "subdir/entry " for every durable entry.
nwd_state_list() {
    local d entry entries
    for d in $NWD_STATE_SUBDIRS; do
        entries="$(nwd_state_entries "$d")" || continue
        while IFS= read -r entry; do
            [ -n "$entry" ] || continue
            printf '%s/%s ' "$d" "$entry"
        done <<< "$entries"
    done
}

# nwd_state_is_empty — success only when every subdir has no entries.
nwd_state_is_empty() {
    local d entries
    for d in $NWD_STATE_SUBDIRS; do
        entries="$(nwd_state_entries "$d")" || return 1
        [ -z "$entries" ] || return 1
    done
    return 0
}

# nwd_state_new_entries SNAPSHOT — print entries absent from SNAPSHOT.
nwd_state_new_entries() {
    local before="$1" d entry entries
    for d in $NWD_STATE_SUBDIRS; do
        entries="$(nwd_state_entries "$d")" || return 1
        while IFS= read -r entry; do
            [ -n "$entry" ] || continue
            grep -Fxq -- "$entry" "${before}/${d}.before" 2>/dev/null && continue
            printf '%s/%s ' "$d" "$entry"
        done <<< "$entries"
    done
}

# nwd_state_remove_new SNAPSHOT — delete entries absent from SNAPSHOT.
nwd_state_remove_new() {
    local before="$1" d entry entries
    for d in $NWD_STATE_SUBDIRS; do
        entries="$(nwd_state_entries "$d")" || return 1
        while IFS= read -r entry; do
            [ -n "$entry" ] || continue
            grep -Fxq -- "$entry" "${before}/${d}.before" 2>/dev/null && continue
            rm -rf -- "${NWD_STATE_ROOT:?}/${d:?}/${entry:?}"
        done <<< "$entries"
    done
}

# nwd_state_clear — remove every durable entry (nightly preflight sweep).
nwd_state_clear() {
    local d
    for d in $NWD_STATE_SUBDIRS; do
        [ -d "${NWD_STATE_ROOT}/${d}" ] || continue
        find "${NWD_STATE_ROOT}/${d}" -mindepth 1 -maxdepth 1 \
            -exec rm -rf -- {} + 2>/dev/null || return 1
    done
}

# nwd network-namespace isolation. Every topology ensure creates
# `ns-<network_id>` and only network delete / last-detach removes it, so a
# passing lane still accumulates one namespace per deployment. They carry no
# host route (unlike the journals) but they are the same host-global residue
# class and nothing else sweeps them. `default` is the literal id of the
# implicit default network (chv-common bridge_name_for_network).
NWD_NETNS_PATTERN='^ns-([0-9a-f]{8,}|default)$'

# nwd_netns_list — print the CHV-owned namespace names, sorted. A failed
# enumeration returns non-zero so callers can fail closed instead of treating
# "no output" as "no residue".
nwd_netns_list() {
    local out
    out="$(ip netns list 2>/dev/null)" || return 1
    printf '%s\n' "$out" | awk 'NF {print $1}' \
        | grep -E "$NWD_NETNS_PATTERN" | sort -u || true
}

# nwd_netns_snapshot FILE — record the current CHV-owned namespaces.
nwd_netns_snapshot() { nwd_netns_list > "$1"; }

# nwd_netns_new SNAPSHOT — print namespaces absent from SNAPSHOT.
nwd_netns_new() {
    local before="$1" current
    current="$(nwd_netns_list)" || return 1
    [ -n "$current" ] || return 0
    comm -13 "$before" <(printf '%s\n' "$current") 2>/dev/null || true
}

# nwd_netns_remove_new SNAPSHOT — delete namespaces absent from SNAPSHOT.
nwd_netns_remove_new() {
    local before="$1" ns
    for ns in $(nwd_netns_new "$before"); do
        ip netns del "$ns" 2>/dev/null || true
    done
}

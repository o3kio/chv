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

# qual_refuse_if_window_host — fail closed when this host is reserved for the
# Stage C window (marker present, including a dangling symlink or directory)
# or when the marker path itself is invalid/ambiguous or crosses a symlinked
# parent component. The guard CLI performs the same fd-relative, no-symlink
# path walk used by claim/release/assert. Lab and qualification runs must use
# a separate host while the marker exists.
qual_refuse_if_window_host() {
    local marker="${CHV_WINDOW_HOST_MARKER-/run/chv/window-host.lock}"
    local lib_dir guard output rc=0
    lib_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
    guard="${lib_dir}/../../labs/window-host-guard.py"
    if [ ! -f "$guard" ]; then
        qual_die "refusing to run on host reserved for the Stage C window (cannot validate marker ${marker}: missing ${guard}); lab/qualification runs must use a separate host"
    fi
    output="$(python3 -B "$guard" assert-lab-allowed --marker "$marker" 2>&1)" || rc=$?
    if [ "$rc" -ne 0 ]; then
        qual_die "refusing to run on host reserved for the Stage C window (marker path ${marker}); lab/qualification runs must use a separate host: ${output}"
    fi
}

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

# path_ofd_write_lock_free PATH — no OFD lock would block Cloud Hypervisor's
# exclusive byte-range write lock on PATH. CH uses Linux open-file-description
# locks, which `flock(1)`/`lslocks` cannot reliably identify: query the same
# F_OFD_GETLK view CH uses. The fd must be O_RDWR because the probe asks about
# a write lock. Used before out-of-band writes to a stopped VM's block device.
path_ofd_write_lock_free() {
    local path="$1"
    python3 - "$path" <<'PYEOF' 2>/dev/null
import fcntl
import os
import struct
import sys

path = sys.argv[1]
F_OFD_GETLK = 36
F_RDLCK = 0
F_WRLCK = 1
F_UNLCK = 2
# Native struct flock: short l_type, short l_whence, off_t l_start,
# off_t l_len, pid_t l_pid, followed by tail padding to the 8-byte
# alignment of off_t. The qualification runners are Linux x86_64.
flock_fmt = "hhqqi4x"
try:
    fd = os.open(path, os.O_RDWR | os.O_CLOEXEC | os.O_NONBLOCK)
except OSError:
    raise SystemExit(1)
try:
    request = struct.pack(flock_fmt, F_WRLCK, os.SEEK_SET, 0, 0, 0)
    result = fcntl.fcntl(fd, F_OFD_GETLK, request)
    lock_type = struct.unpack(flock_fmt, result)[0]
    raise SystemExit(0 if lock_type == F_UNLCK else 1)
except OSError:
    raise SystemExit(1)
finally:
    os.close(fd)
PYEOF
}

# wait_vm_guest_stopped VM [TIMEOUT] — wait for an explicit `vm stop` to
# converge: the guest reaches a terminal state, then the agent terminates the
# VMM itself (`vmm.shutdown`, verified process death, identity-checked kill
# fallback) and removes the runtime entry (#1079). `--no-shutdown` only keeps
# the VMM alive for a GUEST-initiated poweroff; explicit Stop is complete only
# when the CH process is gone. A `Shutdown`/`Created` API state while the
# process still lives is a transient step on that path, not completion.
#
# A live process whose API socket never answers for 3 strikes is the known
# #345 wedge. The agent's own stop path should kill it; the harness keeps the
# documented SIGKILL remediation (WARN, not error) so a regression cannot burn
# the full timeout and hide the actual failure. Sets VM_LAST_STOP_WEDGED=1
# when that remediation fires so perf accounting can annotate the sample.
wait_vm_guest_stopped() {
    local vm="$1" timeout="${2:-${STOP_TIMEOUT:-240}}" waited=0 strikes=0 pid
    local sock="${VMS_DIR}/${vm}/vm.sock" info state
    while :; do
        if ! pgrep -f "(^|/)cloud-hypervisor( |$).*vms/${vm}/" >/dev/null 2>&1; then
            qual_pass "vm ${vm}: explicit stop released the VMM (process gone)"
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
                # Guest is down; the agent still has to tear down the VMM.
                strikes=0
                ;;
            "")
                strikes=$((strikes + 1))
                if [ "$strikes" -ge 3 ]; then
                    pid="$(pgrep -f "(^|/)cloud-hypervisor( |$).*vms/${vm}/" | head -1)"
                    VM_LAST_STOP_WEDGED=1
                    qual_warn "wait_vm_guest_stopped(${vm}): CH ${pid:-?} alive with a dead API during explicit stop; remediating with SIGKILL (the agent should have done this itself)"
                    [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null || true
                    strikes=0
                fi
                ;;
            *) strikes=0 ;;
        esac
        sleep 2
        waited=$((waited + 2))
        if [ "$waited" -ge "$timeout" ]; then
            qual_error "wait_vm_guest_stopped(${vm}): VMM did not exit within ${timeout}s"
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
# Qualification-tree trust boundary (issue #1033)
# ---------------------------------------------------------------------------
# Root-run qualification artifacts must not live in a tree the unprivileged
# `chv` service user can rename or write. `chv` owns /var/lib/chv (0750), so
# the historical default qualification root under /var/lib/chv let that
# account swap a staged daemon before deploy.sh executed it as root (root code
# execution) and swap cached images/firmware before root consumed them
# (root-only file disclosure). The default root is now /var/lib/chv-qual, and
# every root-run path is checked component by component before use.

# qual_component_unsafe_reason UID GID MODE TYPE CHV_UID [CHV_GID...]
#
# Pure decision helper: no filesystem or user-database access, so the unsafe
# owner/group/mode matrix is unit-testable without a chv account. Prints the
# reason a path component is unsafe and returns 0; prints nothing and returns
# 1 when safe. TYPE is stat(1)'s %F ("directory", "symbolic link", ...); MODE
# is the octal permission string (e.g. 755 or 0755).
#
# Unsafe when:
#   - the component is not a directory (symlink, file, FIFO, ...)
#   - the owner is not root (uid 0); a chv-owned component is called out by
#     name because chv can `chmod u+w` even when the current mode looks
#     unwritable
#   - any group-write bit is set (a group containing chv is the named threat;
#     other group-writable ancestors are refused too because root-run
#     artifacts must stay 0755 and group members can rename content)
#   - any other-write bit is set
qual_component_unsafe_reason() {
    local uid="$1" gid="$2" mode="$3" type="$4" chv_uid="$5"
    shift 5
    local bits g

    if [ "$type" != "directory" ]; then
        printf '%s, not a directory' "$type"
        return 0
    fi
    case "$mode" in
        '' | *[!0-7]*)
            printf 'unparseable mode %s' "$mode"
            return 0
            ;;
    esac
    # Every component of a root-run qualification tree must be root-owned. A
    # non-root owner can chmod its own entry, so a currently non-writable chv
    # component is still attacker-controlled.
    if [ "$uid" != "0" ]; then
        if [ -n "$chv_uid" ] && [ "$uid" = "$chv_uid" ]; then
            printf 'owned by non-root chv (uid %s, mode %s)' "$uid" "$mode"
        else
            printf 'owned by non-root uid %s (mode %s)' "$uid" "$mode"
        fi
        return 0
    fi
    # 8#$mode keeps a leading zero (0755) from being read as decimal.
    bits=$((8#$mode))
    if ((bits & 8#0020)); then
        for g in "$@"; do
            if [ "$gid" = "$g" ]; then
                printf 'group %s contains chv and is group-writable (mode %s)' "$gid" "$mode"
                return 0
            fi
        done
        printf 'group-writable (gid %s, mode %s)' "$gid" "$mode"
        return 0
    fi
    if ((bits & 8#0002)); then
        printf 'other-writable (mode %s)' "$mode"
        return 0
    fi
    return 1
}

# qual_component_is_safe UID GID MODE TYPE CHV_UID [CHV_GID...] — 0 if safe.
qual_component_is_safe() {
    if qual_component_unsafe_reason "$@" >/dev/null; then
        return 1
    fi
    return 0
}

# qual_chv_identity — populate QUAL_CHV_UID/QUAL_CHV_GIDS from the account
# database. Returns 1 (leaving both empty) when the chv user is absent.
qual_chv_identity() {
    QUAL_CHV_UID=""
    QUAL_CHV_GIDS=""
    if ! QUAL_CHV_UID="$(id -u chv 2>/dev/null)"; then
        QUAL_CHV_UID=""
        return 1
    fi
    QUAL_CHV_GIDS="$(id -G chv 2>/dev/null || id -g chv 2>/dev/null || true)"
    return 0
}

# qual_check_path TARGET [LABEL] — walk every ancestor from / to TARGET and
# die on the first unsafe component. Every existing component must be
# root-owned; a not-yet-created TARGET stops at its nearest existing ancestor
# (the remaining components are created by qual_ensure_root_dir as root).
# Pathnames are never resolved through symlinks: realpath would follow exactly
# the links this check exists to reject, so components are lstat'ed from / and
# a symlink component is fatal.
qual_check_path() {
    local target="$1" label="${2:-qualification path}"
    local chv_uid="" chv_gids="" rest comp prefix type uid gid mode reason

    [ -n "$target" ] || qual_die "${label} is empty"
    case "$target" in
        /*) ;;
        *) qual_die "${label} '${target}' must be an absolute path" ;;
    esac
    case "/${target}/" in
        *'/./'* | *'/../'*)
            qual_die "${label} '${target}' is not a normalised path ('.'/'..' components are refused)"
            ;;
    esac

    if qual_chv_identity; then
        chv_uid="$QUAL_CHV_UID"
        chv_gids="$QUAL_CHV_GIDS"
    fi

    rest="${target#/}"
    prefix=""
    while [ -n "$rest" ]; do
        comp="${rest%%/*}"
        if [ "$comp" = "$rest" ]; then
            rest=""
        else
            rest="${rest#*/}"
        fi
        [ -n "$comp" ] || continue
        prefix="${prefix}/${comp}"
        uid="" gid="" mode=""
        if [ -L "$prefix" ]; then
            type="symbolic link"
        elif [ ! -e "$prefix" ]; then
            break
        else
            if ! read -r uid gid mode type <<< "$(stat -c '%u %g %a %F' -- "$prefix" 2>/dev/null)"; then
                qual_die "cannot stat ${label} component '${prefix}'"
            fi
        fi
        # Keep the call in an `if` condition: the helper returns 1 for a safe
        # component, and a bare assignment would abort every `set -e`
        # entrypoint at the first safe ancestor.
        # shellcheck disable=SC2086  # chv_gids is deliberately a gid list
        if reason="$(qual_component_unsafe_reason "$uid" "$gid" "$mode" "$type" "$chv_uid" $chv_gids)"; then
            qual_die "refusing ${label} '${target}': component '${prefix}' is unsafe (${reason}); use a root-owned path outside /var/lib/chv"
        fi
    done
}

# qual_ensure_root_dir DIR [LABEL] [MODE] — fail closed on a symlink or a
# pre-existing directory with a non-root owner, then create it with
# `install -d -m MODE -o root -g root` (default 0755) and re-assert
# root:root MODE after creation (a pathname can be swapped between mkdir and
# chmod). The full existing path is checked again after creation so parents
# created by `install -d` are covered too.
qual_ensure_root_dir() {
    local dir="$1" label="${2:-qualification directory}" mode="${3:-0755}"
    local want_mode uid gid actual_mode type

    [ "$(id -u)" -eq 0 ] || qual_die "qual_ensure_root_dir(${dir}) must run as root"
    [ -n "$dir" ] || qual_die "${label} path is empty"
    case "$mode" in
        '' | *[!0-7]*) qual_die "${label} mode '${mode}' is not octal" ;;
    esac
    want_mode="$(printf '%o' "$((8#$mode))")"
    if [ -z "$want_mode" ]; then
        qual_die "${label} mode '${mode}' is not a usable directory mode"
    fi
    if [ -L "$dir" ]; then
        qual_die "refusing ${label} '${dir}': it is a symlink"
    fi
    if [ -e "$dir" ]; then
        [ -d "$dir" ] || qual_die "refusing ${label} '${dir}': it exists and is not a directory"
        if ! read -r uid gid actual_mode type <<< "$(stat -c '%u %g %a %F' -- "$dir" 2>/dev/null)"; then
            qual_die "cannot stat ${label} '${dir}'"
        fi
        if [ "$uid" != "0" ]; then
            qual_die "refusing ${label} '${dir}': pre-existing directory is not root-owned (uid ${uid})"
        fi
    fi
    qual_check_path "$dir" "$label"
    if [ ! -d "$dir" ]; then
        install -d -m "$mode" -o root -g root -- "$dir" \
            || qual_die "failed to create ${label} '${dir}' as root:root ${want_mode}"
    fi
    if [ -L "$dir" ] || [ ! -d "$dir" ]; then
        qual_die "${label} '${dir}' was replaced while it was created"
    fi
    chown root:root -- "$dir" \
        || qual_die "failed to assert root:root ownership on ${label} '${dir}'"
    chmod "$mode" -- "$dir" \
        || qual_die "failed to assert mode ${want_mode} on ${label} '${dir}'"
    qual_check_path "$dir" "$label"
    if ! read -r uid gid actual_mode type <<< "$(stat -c '%u %g %a %F' -- "$dir" 2>/dev/null)"; then
        qual_die "cannot stat ${label} '${dir}' after creation"
    fi
    if [ "${uid}:${gid}:${actual_mode}:${type}" != "0:0:${want_mode}:directory" ]; then
        qual_die "${label} '${dir}' is not root:root ${want_mode} directory after creation (got ${uid}:${gid} ${actual_mode} ${type})"
    fi
}

# qual_assert_private_dir DIR [LABEL] [MODE] — assert/re-assert a directory
# that was created atomically by mktemp (default 0700) in a parent the caller
# has already validated. Unlike qual_ensure_root_dir this does not walk
# ancestors, so it is only safe for a freshly-created unique leaf: deploy's
# default test dir under the root-owned ${CHV_QUAL_ROOT}/deployments tree.
# The deployment root must be created/validated first with
# qual_ensure_root_dir; caller-supplied paths must go through qual_check_path
# + qual_ensure_root_dir.
qual_assert_private_dir() {
    local dir="$1" label="${2:-private directory}" mode="${3:-0700}"
    local want_mode uid gid actual_mode type

    [ "$(id -u)" -eq 0 ] || qual_die "qual_assert_private_dir(${dir}) must run as root"
    [ -n "$dir" ] || qual_die "${label} path is empty"
    case "$mode" in
        '' | *[!0-7]*) qual_die "${label} mode '${mode}' is not octal" ;;
    esac
    want_mode="$(printf '%o' "$((8#$mode))")"
    if [ -L "$dir" ] || [ ! -d "$dir" ]; then
        qual_die "refusing ${label} '${dir}': not a directory (symlink or missing)"
    fi
    chown root:root -- "$dir" \
        || qual_die "failed to assert root:root ownership on ${label} '${dir}'"
    chmod "$mode" -- "$dir" \
        || qual_die "failed to assert mode ${want_mode} on ${label} '${dir}'"
    if ! read -r uid gid actual_mode type <<< "$(stat -c '%u %g %a %F' -- "$dir" 2>/dev/null)"; then
        qual_die "cannot stat ${label} '${dir}' after creation"
    fi
    if [ "${uid}:${gid}:${actual_mode}:${type}" != "0:0:${want_mode}:directory" ]; then
        qual_die "${label} '${dir}' is not root:root ${want_mode} directory (got ${uid}:${gid} ${actual_mode} ${type})"
    fi
}

# qual_assert_root_owned_file FILE [LABEL] — a root-run artifact must be a
# regular file (not a symlink/special file), root-owned, not group/other
# writable, and must not sit under a chv-writable ancestor.
qual_assert_root_owned_file() {
    local file="$1" label="${2:-root-run artifact}"
    local uid _gid mode type parent

    if [ -L "$file" ] || [ ! -f "$file" ]; then
        qual_die "refusing ${label} '${file}': not a regular file (symlink or special file)"
    fi
    if ! read -r uid _gid mode type <<< "$(stat -c '%u %g %a %F' -- "$file" 2>/dev/null)"; then
        qual_die "cannot stat ${label} '${file}'"
    fi
    if [ "$uid" != "0" ]; then
        qual_die "refusing ${label} '${file}': not root-owned (uid ${uid})"
    fi
    case "$mode" in
        '' | *[!0-7]*) qual_die "refusing ${label} '${file}': unparseable mode ${mode}" ;;
    esac
    if ((8#$mode & 8#0022)); then
        qual_die "refusing ${label} '${file}': group/other-writable (mode ${mode})"
    fi
    parent="$(dirname -- "$file")"
    qual_check_path "$parent" "${label} parent"
}

# qual_assert_tree_root_owned DIR [LABEL] [GROUP_WRITABLE_SUBTREE] —
# recursively validate a directory tree that root is about to write into (an
# existing/reused --test-dir or artifact root). Every entry must be root-owned,
# not group/other-writable, and no entry may be a symlink. `find` does not
# follow symlinks, so a planted `deployment.map -> victim` or `certs -> victim`
# is reported as the symlink it is instead of being traversed.
#
# Policy for root-created subdirectories (certs/, logs/, agent/, controlplane/,
# stord/, nwd/, evidence dirs): there is no symlink allowlist. A clean
# root-created tree (root-owned dirs/files, no group/other write) passes and
# may be reused; anything else is refused and must be rebuilt by root. This is
# intentionally recursive because a leaf-only check cannot see a planted entry
# inside a directory that was later chowned to root.
#
# GROUP_WRITABLE_SUBTREE is the one documented exception: deploy passes
# `${TEST_DIR}/agent/vms`, where the candidate agent chmods each VM runtime dir
# to root:chv-stord 0775 by design (crates/chv-agent-core/src/reconcile.rs).
# Legitimate reuse would otherwise be refused. Symlinks, foreign ownership, and
# other-writable entries are still refused inside that subtree; the harness
# never writes its own outputs there.
qual_assert_tree_root_owned() {
    local dir="$1" label="${2:-root-owned tree}" group_ok="${3:-}" bad pattern=""

    if [ -L "$dir" ] || [ ! -d "$dir" ]; then
        qual_die "refusing ${label} '${dir}': not a directory (symlink or missing)"
    fi
    qual_check_path "$dir" "$label"
    if ! bad="$(find "$dir" -mindepth 1 -type l -print -quit 2>/dev/null)"; then
        qual_die "cannot inspect ${label} '${dir}'"
    fi
    if [ -n "$bad" ]; then
        qual_die "refusing ${label} '${dir}': entry '${bad}' is a symlink"
    fi
    if ! bad="$(find "$dir" -mindepth 1 ! -user 0 -print -quit 2>/dev/null)"; then
        qual_die "cannot inspect ${label} '${dir}'"
    fi
    if [ -n "$bad" ]; then
        qual_die "refusing ${label} '${dir}': entry '${bad}' is not root-owned"
    fi
    if ! bad="$(find "$dir" -mindepth 1 -perm /002 -print -quit 2>/dev/null)"; then
        qual_die "cannot inspect ${label} '${dir}'"
    fi
    if [ -n "$bad" ]; then
        qual_die "refusing ${label} '${dir}': entry '${bad}' is other-writable"
    fi
    if [ -n "$group_ok" ]; then
        # Escape find glob metacharacters so the operator-controlled path is
        # matched literally (worst case it fails closed and refuses a clean
        # tree rather than silently widening the exception).
        pattern="$group_ok"
        pattern="${pattern//\\/\\\\}"
        pattern="${pattern//\*/\\*}"
        pattern="${pattern//\?/\\?}"
        pattern="${pattern//\[/\\[}"
        pattern="${pattern//\]/\\]}"
        if ! bad="$(find "$dir" -mindepth 1 -perm /020 \
            ! -path "$pattern" ! -path "${pattern}/*" -print -quit 2>/dev/null)"; then
            qual_die "cannot inspect ${label} '${dir}'"
        fi
    elif ! bad="$(find "$dir" -mindepth 1 -perm /020 -print -quit 2>/dev/null)"; then
        qual_die "cannot inspect ${label} '${dir}'"
    fi
    if [ -n "$bad" ]; then
        qual_die "refusing ${label} '${dir}': entry '${bad}' is group-writable"
    fi
}

# qual_unlink_output FILE [LABEL] — remove a pre-existing output path before
# the caller truncates/creates it. `rm -f` removes a symlink itself, never the
# target, so a surviving `summary.md -> victim` cannot redirect a root write.
# A directory where a file is expected is refused rather than removed.
qual_unlink_output() {
    local path="$1" label="${2:-output}"

    [ -n "$path" ] || qual_die "${label} path is empty"
    if [ -L "$path" ]; then
        rm -f -- "$path" || qual_die "failed to remove symlink ${label} '${path}'"
        return 0
    fi
    if [ -e "$path" ]; then
        [ ! -d "$path" ] || qual_die "refusing ${label} '${path}': expected a file but found a directory"
        rm -f -- "$path" || qual_die "failed to remove ${label} '${path}'"
    fi
}

# qual_write_root_file FILE CONTENT [MODE] — write a root-owned regular file
# (default 0644) without following a pre-planted symlink (noclobber => O_EXCL),
# then assert the ownership/mode. The parent must already be a root-owned tree.
# MODE=0600 is used for secrets (admin/bootstrap/token files).
qual_write_root_file() {
    local dest="$1" content="$2" mode="${3:-0644}" want_mode

    [ "$(id -u)" -eq 0 ] || qual_die "qual_write_root_file(${dest}) must run as root"
    case "$mode" in
        '' | *[!0-7]*) qual_die "qual_write_root_file(${dest}) mode '${mode}' is not octal" ;;
    esac
    want_mode="$(printf '%o' "$((8#$mode))")"
    rm -f -- "$dest" || qual_die "failed to clear ${dest}"
    if ! (set -C && printf '%s\n' "$content" > "$dest"); then
        qual_die "failed to create ${dest} exclusively"
    fi
    chown root:root -- "$dest" || qual_die "failed to set root:root on ${dest}"
    chmod "$mode" -- "$dest" || qual_die "failed to set mode ${want_mode} on ${dest}"
    if [ "$(stat -c '%u:%g:%a' -- "$dest" 2>/dev/null)" != "0:0:${want_mode}" ]; then
        qual_die "${dest} is not root:root ${want_mode} after creation"
    fi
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

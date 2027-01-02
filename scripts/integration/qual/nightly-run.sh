#!/usr/bin/env bash
# nightly-run.sh — scheduled qualification driver for the real-KVM M4.3–M4.8
# scenarios (#659).
#
# Runs on the self-hosted [self-hosted, linux, x64, chv-kvm] runner only. A
# GitHub-hosted runner cannot provide /dev/kvm, root, cloud-hypervisor, or the
# guest image, so this driver FAILS LOUDLY rather than skipping to a green
# status. If the self-hosted runner is offline the workflow stays queued —
# GitHub shows that state; it is never reported as a pass.
#
# Per scenario it writes a full run log under QUAL_ARTIFACT_ROOT/logs, copies
# the scenario's own evidence directory (m4.N-artifacts), and appends a row to
# results.tsv. The workflow uploads that directory as an artifact on every
# outcome (success or failure).
#
# Usage (root):
#   sudo env "PATH=$PATH" CHV_QUAL_ROOT=/var/lib/chv-qual \
#     QUAL_ARTIFACT_ROOT=/var/lib/chv-qual/ci-artifacts/run-123 \
#     ./nightly-run.sh --scenarios "m4.7-faults"
#
# Environment:
#   CHV_QUAL_ROOT       persistent qual root (default /var/lib/chv-qual; must
#                       not be under a chv-writable ancestor)
#   QUAL_ARTIFACT_ROOT  artifact/log root (default: ./qual-artifacts)
#   STOCK_GUEST_IMAGE   stock seed used to build the patched image
#                       (default: noble-server-cloudimg-amd64.img)

set -uo pipefail
# Files created as root must still be readable by the runner-user artifact
# upload step; do not inherit a restrictive root umask.
umask 022

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"
CHV_QUAL_ROOT="${CHV_QUAL_ROOT:-/var/lib/chv-qual}"
# deploy.sh creates default test dirs and failed-run post-mortem trees here.
QUAL_DEPLOY_ROOT="${CHV_QUAL_ROOT}/deployments"
QUAL_ARTIFACT_ROOT="${QUAL_ARTIFACT_ROOT:-${PWD}/qual-artifacts}"
SCENARIOS=""

export CHV_QUAL_ROOT

# The self-hosted workspace is owned by the runner user while this driver runs
# as root; git otherwise refuses with "detected dubious ownership" and
# env-preflight cannot record the candidate SHA.
if [ -n "${GITHUB_WORKSPACE:-}" ] && [ -d "${GITHUB_WORKSPACE}" ]; then
    export GIT_CONFIG_COUNT=1
    export GIT_CONFIG_KEY_0=safe.directory
    export GIT_CONFIG_VALUE_0="${GITHUB_WORKSPACE}"
fi

while [ $# -gt 0 ]; do
    case "$1" in
        --scenarios) SCENARIOS="${2:?--scenarios requires a space-separated list}"; shift 2 ;;
        --artifact-root) QUAL_ARTIFACT_ROOT="${2:?--artifact-root requires a path}"; shift 2 ;;
        -h|--help) sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "::error::nightly-run: unknown argument: $1" >&2; exit 2 ;;
    esac
done

qual_refuse_if_window_host

case "$QUAL_ARTIFACT_ROOT" in
    /*) ;;
    *) QUAL_ARTIFACT_ROOT="${PWD}/${QUAL_ARTIFACT_ROOT}" ;;
esac

LOG_DIR="${QUAL_ARTIFACT_ROOT}/logs"
RESULT_FILE="${QUAL_ARTIFACT_ROOT}/results.tsv"
SUMMARY_FILE="${QUAL_ARTIFACT_ROOT}/summary.md"
[ "$(id -u)" -eq 0 ] \
    || { echo "::error::nightly-run: must run as root on the self-hosted KVM runner" >&2; exit 1; }
# Issue #1033: every root-written output root must itself be in a root-owned
# tree with no group/other write. This covers the default qual root, a custom
# CHV_QUAL_ROOT, and the artifact/log root (a custom QUAL_ARTIFACT_ROOT used to
# be created with `mkdir -p` before any check). Validate before the first
# results/log/summary write.
qual_check_path "$CHV_QUAL_ROOT" "CHV_QUAL_ROOT"
qual_check_path "$QUAL_ARTIFACT_ROOT" "QUAL_ARTIFACT_ROOT"
# A pre-existing artifact root may have been chowned to root after a run in
# which chv could write it, leaving chv-planted symlinks/files. Tighten the
# leaf to root:root 0700 first, then recursively refuse any planted entry
# before an output path is truncated; a clean root-created artifact tree still
# passes.
artifact_root_existed=false
if [ -d "$QUAL_ARTIFACT_ROOT" ]; then
    artifact_root_existed=true
fi
qual_ensure_root_dir "$CHV_QUAL_ROOT" "qualification root"
qual_ensure_root_dir "$QUAL_DEPLOY_ROOT" "deployment root"
qual_ensure_root_dir "$QUAL_ARTIFACT_ROOT" "artifact root"
if [ "$artifact_root_existed" = true ]; then
    qual_assert_tree_root_owned "$QUAL_ARTIFACT_ROOT" "artifact root"
fi
qual_ensure_root_dir "${QUAL_ARTIFACT_ROOT}/failed" "failed-artifact root"
# results/summary and the per-run log directory are regenerated every lane.
# Unlink the fixed output files and replace logs/ so a surviving symlink can
# never redirect the first root write.
qual_unlink_output "$RESULT_FILE" "results file"
qual_unlink_output "$SUMMARY_FILE" "summary file"
rm -rf -- "$LOG_DIR"
qual_ensure_root_dir "$LOG_DIR" "artifact log dir"

write_summary() {
    local status="$1"
    {
        echo "# Nightly KVM qualification: ${status}"
        echo ""
        echo "- root: \`${CHV_QUAL_ROOT}\`"
        echo "- artifacts: \`${QUAL_ARTIFACT_ROOT}\`"
        echo "- candidate: \`$(git -C "$SCRIPT_DIR" rev-parse HEAD 2>/dev/null || echo unknown)\`"
        echo ""
        if [ -s "$RESULT_FILE" ]; then
            echo '```'
            column -t -s $'\t' "$RESULT_FILE" 2>/dev/null || cat "$RESULT_FILE"
            echo '```'
        fi
    } > "$SUMMARY_FILE"
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        cat "$SUMMARY_FILE" >> "$GITHUB_STEP_SUMMARY"
    fi
    # The driver runs as root; the artifact-upload step runs as the runner
    # user. Make the evidence readable regardless of root's umask.
    chmod -R a+rX "$QUAL_ARTIFACT_ROOT" 2>/dev/null || true
}

# Best-effort readability even when a preflight check exits early. A hard
# timeout cannot run traps, but every normal failure path still leaves the
# logs/results readable for the upload.
trap 'chmod -R a+rX "$QUAL_ARTIFACT_ROOT" 2>/dev/null || true' EXIT

fail() {
    echo "::error::nightly-run: $*" >&2
    # Append, do not truncate: if a later preflight/scenario check fails we
    # still want the rows already collected in results.tsv.
    if [ ! -s "$RESULT_FILE" ]; then
        printf 'scenario\tstatus\trc\tduration_s\tlog\tevidence\n' > "$RESULT_FILE"
    fi
    printf 'preflight\tblocked\t1\t0\t\t%s\n' "$*" >> "$RESULT_FILE"
    write_summary "BLOCKED"
    exit 1
}

# --- Runner hygiene and failure observability ------------------------------
# The self-hosted runner is dedicated to this lane. A lane that dies
# mid-scenario can leave chv daemons/VMMs holding 8443/8080/9100-9103 and
# deployment trees under ${CHV_QUAL_ROOT}/deployments behind; the next lane
# then fails for reasons that have nothing to do with the candidate ("Address
# already in use", CP→agent auth against a stale process). Sweep before
# preflight, scoped by argv[0] and the qualification roots so nothing else on
# the host is touched. /tmp is not a qualification root: its only remaining
# use is the short-lived firmware/guest staging dirs.
qual_daemon_pattern="(^|/)(cloud-hypervisor|chv-controlplane|chv-agent|chv-stord|chv-nwd)( |\$).*${CHV_QUAL_ROOT}"
qual_harness_pattern='(^|/)(nightly-run|deploy)\.sh( |$)|(^| )\./m4\.[0-9][^ ]*\.sh( |$)'

# Kill orphaned HARNESS scripts, not just their daemons. A canceled workflow
# does not reap the self-hosted job's children: an orphaned nightly-run.sh
# keeps iterating scenarios and starts a *new* stack (a new deployment tree)
# after the daemon sweep — observed in run 41905691606 as a fresh
# control plane holding :9103 two minutes after the sweep had passed. Match
# the qualification scripts by argv (absolute path for nightly-run/deploy,
# `./m4.N-*.sh` for scenario children) and by the qual script cwd, and
# never touch this invocation or its ancestors.
sweep_orphaned_harness() {
    local pid cmd cwd
    local -a p_kill=()
    while IFS= read -r pid; do
        [ -n "$pid" ] || continue
        case " ${protected_pids} " in *" ${pid} "*) continue ;; esac
        # Scope by cwd: the harness always runs from this directory, so a
        # same-named deploy.sh/nightly-run.sh from another project on the
        # runner is never touched.
        cwd="$(readlink "/proc/${pid}/cwd" 2>/dev/null || true)"
        [ "$cwd" = "$SCRIPT_DIR" ] || continue
        cmd="$(tr '\0' ' ' < "/proc/${pid}/cmdline" 2>/dev/null || true)"
        printf '%s' "$cmd" | grep -Eq "$qual_harness_pattern" || continue
        p_kill+=("$pid")
    done < <(ls -1 /proc 2>/dev/null | grep -E '^[0-9]+$')
    if [ "${#p_kill[@]}" -gt 0 ]; then
        echo "::warning::nightly-run: killing orphaned qualification harness scripts (a canceled lane does not reap its children): ${p_kill[*]}" >&2
        ps -o pid,ppid,etime,args -p "$(IFS=,; echo "${p_kill[*]}")" >&2 2>/dev/null || true
        kill -TERM "${p_kill[@]}" 2>/dev/null || true
        sleep 2
        kill -KILL "${p_kill[@]}" 2>/dev/null || true
    fi
}

sweep_stale_qual_state() {
    local found
    # Protect self and ancestors: this script's own argv matches the pattern.
    protected_pids="$$"
    local p=$$
    while [ "$p" -gt 1 ]; do
        p="$(ps -o ppid= -p "$p" 2>/dev/null | tr -d ' ')"
        [ -n "$p" ] && [ "$p" -gt 1 ] || break
        protected_pids="${protected_pids} ${p}"
    done
    sweep_orphaned_harness
    found="$(pgrep -af "$qual_daemon_pattern" 2>/dev/null || true)"
    if [ -n "$found" ]; then
        echo "::warning::nightly-run: killing stale qualification processes from a previous lane:" >&2
        printf '%s\n' "$found" >&2
        pkill -f "$qual_daemon_pattern" 2>/dev/null || true
        sleep 2
        pkill -9 -f "$qual_daemon_pattern" 2>/dev/null || true
        sleep 1
    fi
    # A daemon restarted by an orphan just before it died can still be
    # shutting down; retry the daemon kill once after the harness is gone.
    pkill -9 -f "$qual_daemon_pattern" 2>/dev/null || true
    sleep 1
    # Only the throwaway trees: the persistent root holds staged binaries,
    # firmware, and guest images and must survive. Default deployment and
    # failed-run trees live under the validated root-owned deployment root.
    # Never touch the artifact root, even when a manual invocation puts it
    # under the deployment root. Both sweeps are restricted to real,
    # non-symlink, root-owned, exactly-0700 directories; anything else is left
    # for inspection rather than recursively removed. The documented /tmp
    # exception is limited to the short-lived firmware/guest staging dirs; no
    # /tmp path is ever treated as failed-test evidence.
    local d
    for d in "${QUAL_DEPLOY_ROOT}"/chv-qual-*; do
        [ -d "$d" ] && [ ! -L "$d" ] || continue
        [ "$(stat -c '%u:%a' "$d" 2>/dev/null)" = "0:700" ] || continue
        case "${QUAL_ARTIFACT_ROOT}/" in "$d"/*) continue ;; esac
        case "$d/" in "${QUAL_ARTIFACT_ROOT}"/*) continue ;; esac
        rm -rf -- "$d"
    done
    for d in /tmp/chv-qual-fw.* /tmp/chv-qual-guest.*; do
        [ -d "$d" ] && [ ! -L "$d" ] || continue
        [ "$(stat -c '%u:%a' "$d" 2>/dev/null)" = "0:700" ] || continue
        case "${QUAL_ARTIFACT_ROOT}/" in "$d"/*) continue ;; esac
        case "$d/" in "${QUAL_ARTIFACT_ROOT}"/*) continue ;; esac
        rm -rf -- "$d"
    done
    # nwd hardcodes its dnsmasq runtime here; a killed nwd can leave it behind.
    # Kill its dnsmasq children first: removing the runtime dir does not stop
    # a daemon that still references the deleted config file.
    pkill -9 -f 'dnsmasq .*--conf-file=/run/chv/nwd/' 2>/dev/null || true
    rm -rf /run/chv/nwd 2>/dev/null || true

    # Orphaned HOST state (links, nft tables) from a lane killed before its
    # teardown. This is not cosmetic: a stale `br-<network>` keeps a route
    # for the network CIDR, and Linux picks the first route — run
    # 41926076717's m4.4 could not reach any guest because a DOWN bridge
    # from a previous lane still owned 10.200.0.0/24, so every ping/ARP
    # looked like a policy failure. Names are CHV-specific (`br-`/`tap-`
    # plus hex, `chvbr0` for the implicit default, `chv-<network_id>` or
    # `chv-default` tables, `ns-<network_id>` namespaces) and the lane holds the
    # single-lane lock, so nothing else on this dedicated runner owns them.
    local stale_links stale_tables stale_netns l t ns
    stale_links="$(ip -o link show 2>/dev/null | awk -F': ' '{print $2}' \
        | awk '{print $1}' \
        | grep -E '^(br-|tap-)[0-9a-f]{8,}$|^chvbr[0-9]+$' || true)"
    if [ -n "$stale_links" ]; then
        echo "::warning::nightly-run: removing orphaned CHV host links from a previous lane: $(echo "$stale_links" | tr '\n' ' ')" >&2
        for l in $stale_links; do ip link delete "$l" 2>/dev/null || true; done
    fi
    stale_tables="$(nft list tables 2>/dev/null \
        | awk '($2=="inet" && ($3 ~ /^chv-[0-9a-f]{16,}$/ || $3 == "chv-default")) {print $3}' || true)"
    if [ -n "$stale_tables" ]; then
        echo "::warning::nightly-run: removing orphaned CHV nft tables from a previous lane: $(echo "$stale_tables" | tr '\n' ' ')" >&2
        for t in $stale_tables; do nft delete table inet "$t" 2>/dev/null || true; done
    fi
    # nwd creates one namespace per topology and removes it only on network
    # delete / last-detach; they are host-global and nothing else cleans them.
    stale_netns="$(nwd_netns_list)" \
        || fail "cannot enumerate network namespaces for the sweep"
    if [ -n "$stale_netns" ]; then
        echo "::warning::nightly-run: removing orphaned CHV network namespaces from a previous lane: $(echo "$stale_netns" | tr '\n' ' ')" >&2
        for ns in $stale_netns; do ip netns del "$ns" 2>/dev/null || true; done
    fi

    # nwd's durable journals are host-global and replayed on every startup
    # (lib.sh nwd durable-journal isolation). Deleting the links above is not
    # enough: the next nwd recreates the same bridges from the journals, so
    # every deployment would see the previous deployment's qualification-CIDR
    # route. Clear the journals as part of the same sweep.
    if ! nwd_state_is_empty; then
        echo "::warning::nightly-run: clearing stale nwd journal state from a previous lane: $(nwd_state_list)" >&2
        nwd_state_clear
    fi

    # Fail closed: the scenarios below assert real host connectivity, so a
    # residual CHV link or qualification-CIDR route makes every result
    # meaningless. Never let the lane proceed on a dirty host.
    local residual_links residual_netns residual_routes
    local qual_cidr="${QUAL_NETWORK_CIDR:-10.200.0.0/24}"
    residual_links="$(ip -o link show 2>/dev/null | awk -F': ' '{print $2}' \
        | awk '{print $1}' \
        | grep -E '^(br-|tap-)[0-9a-f]{8,}$|^chvbr[0-9]+$' || true)"
    if [ -n "$residual_links" ]; then
        fail "stale CHV links survived the sweep: $(echo "$residual_links" | tr '\n' ' ')"
    fi
    residual_netns="$(nwd_netns_list)" \
        || fail "cannot enumerate network namespaces after the sweep"
    if [ -n "$residual_netns" ]; then
        fail "stale CHV network namespaces survived the sweep: $(echo "$residual_netns" | tr '\n' ' ')"
    fi
    residual_routes="$(ip -o route show 2>/dev/null \
        | awk -v c="$qual_cidr" '$1 == c {print}' || true)"
    if [ -n "$residual_routes" ]; then
        fail "a ${qual_cidr} route survived the sweep: $(echo "$residual_routes" | tr '\n' ' ')"
    fi
    if ! nwd_state_is_empty; then
        fail "nwd journal entries survived the sweep: $(nwd_state_list)"
    fi
}

require_qual_ports_free() {
    local ports="8080 8443 8444 9100 9101 9102 9103 51052 51053 51062 51063"
    local busy attempt
    # SIGKILL is immediate, but a process that was mid-restart can take a
    # moment to lose its listeners. Retry before declaring the runner dirty.
    for attempt in $(seq 1 15); do
        busy="$(ss -ltnH 2>/dev/null | awk -v want="$ports" \
            'BEGIN { split(want, a, " "); for (i in a) w[a[i]] = 1 }
             { n = split($4, p, ":"); if (p[n] in w) print $4 }')"
        [ -z "$busy" ] && return 0
        sleep 1
    done
    fail "qualification ports still in use after the stale-state sweep: $(echo "$busy" | tr '\n' ' ') — inspect with: ss -ltnp"
}

snapshot_host_state() {
    local out="$1"
    {
        date -u
        hostname
        echo "--- listeners"
        ss -ltnp 2>/dev/null | grep -E ':(8080|8443|8444|9100|9101|9102|9103|5105[0-9]|5106[0-9])\b' || true
        echo "--- qual processes"
        ps -eo pid,ppid,etime,rss,args 2>/dev/null \
            | grep -E 'cloud-hypervisor|chv-(agent|stord|nwd|controlplane)' \
            | grep -v grep || true
        echo "--- memory/disk"
        free -h 2>/dev/null || true
        df -h / /tmp 2>/dev/null || true
        echo "--- kernel"
        dmesg 2>/dev/null | tail -n 50 || true
    } > "$out" 2>&1
}

# Only root-owned, exactly-0700 directory entries directly under the
# validated root-owned deployment root are candidates. A chv-supplied tree
# cannot appear there; the per-entry owner/mode filter and `-type d` (which
# does not follow symlinks) remain as defence in depth. Nothing under the
# chv-writable /tmp namespace is ever treated as failed-test evidence. This is
# the same filter used for the before/after snapshots.
list_failed_dirs() {
    local root="${QUAL_DEPLOY_ROOT:-${CHV_QUAL_ROOT:-/var/lib/chv-qual}/deployments}"
    [ -d "$root" ] || return 0
    find "$root" -maxdepth 1 -type d -name 'chv-qual-failed-*' \
        -user 0 -perm 0700 -printf '%p\n' 2>/dev/null
}

# Copy the log/state files from each NEWLY preserved failed test tree into the
# uploaded artifact. The deploy teardown keeps those trees under the
# root-owned deployment root for post-mortem, but the workflow artifact only
# carries QUAL_ARTIFACT_ROOT, so without this the per-VM console and daemon
# logs that explain a boot or volume failure never leave the runner. Text
# files only, capped per file.
#
# The selector below is an allowlist of non-secret diagnostics. `deployment.map`
# (ADMIN_PASSWORD) and `*.toml` (shared JWT secret) are deliberately absent.
# A copy-site denylist rejects secret-bearing names anyway, so a future selector
# cannot reintroduce them into the world-readable artifact (nightly chmods the
# artifact a+rX for the upload step).
preserve_failed_dirs() {
    local before="$1" scenario="$2" d f rel out dest
    while IFS= read -r d; do
        [ -n "$d" ] || continue
        if [ -n "$before" ] && printf '%s\n' "$before" | grep -Fxq -- "$d"; then
            continue
        fi
        # The destination base must be under the verified root-owned artifact
        # tree, and a pre-existing symlink/foreign-owned destination is
        # refused (qual_ensure_root_dir) rather than written through. Clear
        # root-owned stale content only after that ownership check.
        dest="${QUAL_ARTIFACT_ROOT}/failed/${scenario}/$(basename "$d")"
        qual_ensure_root_dir "$dest" "failed test tree destination"
        rm -rf -- "$dest"
        qual_ensure_root_dir "$dest" "failed test tree destination"
        while IFS= read -r f; do
            [ -n "$f" ] || continue
            # Copy-site denylist: never publish credentials/key material even
            # if a future selector (or a crafted filename) asks for it.
            case "$(basename "$f")" in
                deployment.map | *.toml | *.key | *.pem | *.crt | *.p12 | \
                    id_* | *secret* | *token*)
                    continue
                    ;;
            esac
            rel="${f#"$d"/}"
            out="${dest}/${rel}"
            mkdir -p "$(dirname "$out")"
            # Source f is a regular file inside a verified root:root 0700
            # tree; `find -type f` does not follow symlinks.
            head -c 2097152 "$f" > "$out" 2>/dev/null || true
        done < <(find "$d" -type f \
            \( -name '*.log' -o -name 'pids.current' \
               -o -name 'host-state.txt' -o -name '*.jsonl' \) \
            -print 2>/dev/null)
        echo "::warning::nightly-run: preserved failed test tree for ${scenario}: ${dest}" >&2
    done < <(list_failed_dirs)
}

[ "$(id -u)" -eq 0 ] || fail "must run as root on the self-hosted KVM runner"
[ -e /dev/kvm ] || fail "/dev/kvm is absent on this runner — real-KVM qualification cannot run (this is a failure, not a skip)"
[ -n "$SCENARIOS" ] || fail "no scenarios requested (use --scenarios)"
command -v python3 >/dev/null 2>&1 || fail "python3 is required by the qualification harness"
command -v curl >/dev/null 2>&1 || fail "curl is required by the qualification harness"

printf 'scenario\tstatus\trc\tduration_s\tlog\tevidence\n' > "$RESULT_FILE"

# --- Single-lane lock --------------------------------------------------------
# The workflow concurrency group serializes GitHub jobs but cannot see a
# canceled job's orphaned children (the sweep below kills those). This lock
# makes a second *live* lane fail fast instead of letting its sweep kill the
# first lane's daemons mid-run.
qual_ensure_root_dir "$CHV_QUAL_ROOT" "qualification root"
LANE_LOCK="${CHV_QUAL_ROOT}/.nightly-run.lock"
# Do not unlink the lock: an active lane holds fd 9 on this inode and removing
# it would defeat mutual exclusion. Refuse a pre-existing symlink/special file
# instead (the parent is root-owned, so a non-root writer cannot swap it after
# this check).
if [ -L "$LANE_LOCK" ] || { [ -e "$LANE_LOCK" ] && [ ! -f "$LANE_LOCK" ]; }; then
    fail "lane lock ${LANE_LOCK} is a symlink or not a regular file"
fi
if [ -e "$LANE_LOCK" ]; then
    qual_assert_root_owned_file "$LANE_LOCK" "lane lock file"
fi
if command -v flock >/dev/null 2>&1; then
    exec 9>>"$LANE_LOCK"
    if ! flock -n 9; then
        holder="$(tr -d '\n' < "$LANE_LOCK" 2>/dev/null || true)"
        fail "another qualification lane holds ${LANE_LOCK}${holder:+ (${holder})}; refusing to run two lanes concurrently"
    fi
    printf 'pid=%s started=%s\n' "$$" "$(date -u +%FT%TZ)" > "$LANE_LOCK"
else
    echo "::warning::nightly-run: flock not available; cannot assert a single active lane" >&2
fi

# deploy.sh resolves the --exec command relative to its caller's working
# directory (the documented usage is `cd qual && ./deploy.sh --exec ./m4.x.sh`).
cd "$SCRIPT_DIR" || fail "cannot cd to ${SCRIPT_DIR}"

echo "[qual-nightly] sweeping stale qualification state from a previous lane"
sweep_stale_qual_state
require_qual_ports_free

# All recorded M4.3–M4.8 evidence used the patched image, so the nightly lane
# builds and uses it too, for continuity. The patch is qualification
# scaffolding (root=/dev/vda1, no initrd); since #1002 the shipped profile is
# Cloud Hypervisor edk2 UEFI (ch-97eeb7b09), which can boot the stock image,
# and the image keeps its ESP either way. Keep the stock name in one variable
# so preflight downloads (L1) and the patch step use the same file.
STOCK_GUEST_IMAGE="${STOCK_GUEST_IMAGE:-noble-server-cloudimg-amd64.img}"

# Provision/verify the host (cloud-hypervisor, firmware, guest image, host
# tools) and stage release binaries from the checked-out candidate. A dirty
# checkout is a hard failure by design: evidence must name the candidate SHA.
echo "[qual-nightly] host preflight + binary staging"
if ! GUEST_IMAGE="$STOCK_GUEST_IMAGE" ./env-preflight.sh --stage-binaries > "${LOG_DIR}/env-preflight.log" 2>&1; then
    fail "env-preflight.sh failed; see ${LOG_DIR}/env-preflight.log"
fi

echo "[qual-nightly] preparing patched guest image"
if ! GUEST_IMAGE="$STOCK_GUEST_IMAGE" ./patch-guest-image.sh > "${LOG_DIR}/patch-guest-image.log" 2>&1; then
    fail "patch-guest-image.sh failed; see ${LOG_DIR}/patch-guest-image.log"
fi
export GUEST_IMAGE="noble-qual-patched.img"

RC=0
for scenario in $SCENARIOS; do
    script="${SCRIPT_DIR}/${scenario}.sh"
    scenario_log="${LOG_DIR}/${scenario}.log"
    evidence_name="${scenario%%-*}-artifacts"
    evidence_src="${CHV_QUAL_ROOT}/${evidence_name}"
    evidence_dst="${QUAL_ARTIFACT_ROOT}/${evidence_name}"

    if [ ! -f "$script" ]; then
        fail "scenario script not found: ${script}"
    fi

    # EVIDENCE_DIR lives under the persistent CHV_QUAL_ROOT, so without
    # this a run inherits the previous lane's screenshots/nft dumps and the
    # uploaded artifact cannot be read as one run's evidence (observed in
    # 41926076717: three runs' snapshots in one host-state.txt).
    rm -rf -- "$evidence_src"

    echo "[qual-nightly] running ${scenario}"
    started="$(date +%s)"
    failed_before="$(list_failed_dirs)"
    # Do NOT let the scenario/deploy tree inherit the lane lock (fd 9). A
    # canceled job can leave deploy.sh + daemons alive; if they held the lock
    # the next lane could never acquire it and could not sweep them. Closing
    # the fd here keeps the lock owned by this script alone, which the orphan
    # sweep below is allowed to kill.
    if "${SCRIPT_DIR}/deploy.sh" --exec "./${scenario}.sh" 9>&- > "$scenario_log" 2>&1; then
        status="pass"
        scenario_rc=0
    else
        scenario_rc=$?
        status="fail"
        RC=1
        echo "::error::nightly-run: ${scenario} failed (rc=${scenario_rc}); log artifact: ${scenario_log}"
    fi
    duration="$(( $(date +%s) - started ))"

    preserve_failed_dirs "$failed_before" "$scenario"
    if [ "$status" = "fail" ]; then
        snapshot_host_state "${LOG_DIR}/${scenario}-host-state.txt"
    fi

    if [ -d "$evidence_src" ]; then
        rm -rf "$evidence_dst"
        if ! cp -a "$evidence_src" "$evidence_dst"; then
            echo "::error::nightly-run: failed to copy evidence ${evidence_src} -> ${evidence_dst}" >&2
            status="fail"
            RC=1
        fi
    else
        echo "::warning::nightly-run: scenario ${scenario} produced no evidence directory: ${evidence_src}" >&2
    fi

    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$scenario" "$status" "$scenario_rc" "$duration" \
        "logs/${scenario}.log" "$( [ -d "$evidence_dst" ] && echo "$evidence_name" || echo '')" \
        >> "$RESULT_FILE"

    # Make this scenario's logs/evidence readable now, not only when the
    # whole loop finishes: a timeout or hang must not lose earlier evidence.
    # preserve_failed_dirs only copied non-secret diagnostics (logs/jsonl/
    # state); deployment.map and *.toml credentials are never published here.
    chmod -R a+rX "$QUAL_ARTIFACT_ROOT" 2>/dev/null || true

    # Keep the tail in the job log so a failure is visible without opening
    # the artifact first (full log remains in the uploaded artifact).
    tail -n 20 "$scenario_log" || true
done

write_summary "$( [ "$RC" -eq 0 ] && echo PASS || echo FAIL )"
exit "$RC"

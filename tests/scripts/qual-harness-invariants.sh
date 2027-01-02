#!/usr/bin/env bash
# qual-harness-invariants.sh — offline guards for the self-hosted KVM
# qualification harness (#659).
#
# The nightly lane is the only real-KVM gate, so a harness regression used to
# surface only as a red schedule hours later. These are the two concrete
# regressions that made every scenario fail after #687/#693:
#
#   1. deploy.sh gave the control plane a `jwt_secret` but not the agent, so
#      the agent minted its own and every CP→agent RPC failed closed with
#      "invalid agent authentication token".
#   2. the two-stord scenarios omitted `metrics_bind`; after #687 each stord
#      binds 127.0.0.1:9101 by default, so the extra stords collided with the
#      deployed stord (and with each other) and aborted at startup.
#   3. the scenarios predate #663: a migration receiver now refuses to start
#      without `node_id` + a signing secret, and refuses every stream without
#      a control-plane authorization token. The harness mints those tokens
#      itself (it drives stord directly, bypassing the CP minter).
#
# Plus the runner-hygiene/observability hooks that keep a failed lane from
# poisoning the next one. This script is deliberately offline (no root, KVM,
# or network): CI runs it, and it fails loudly if one of the guards is
# deleted.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
QUAL="${REPO_ROOT}/scripts/integration/qual"
rc=0

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    rc=1
}

pass() {
    printf 'ok: %s\n' "$*"
}

# ---------------------------------------------------------------------------
# 1. deploy.sh: one agent-auth master, written to BOTH configs
# ---------------------------------------------------------------------------
deploy="${QUAL}/deploy.sh"
grep -q '^JWT_SECRET="qual-' "$deploy" \
    && pass "deploy.sh generates one shared JWT_SECRET" \
    || fail "deploy.sh no longer defines a single shared JWT_SECRET"

shared_lines="$(grep -c '^jwt_secret = "${JWT_SECRET}"$' "$deploy" || true)"
if [ "$shared_lines" -ge 2 ]; then
    pass "controlplane.toml and agent.toml both use the shared JWT_SECRET"
else
    fail "expected jwt_secret = \"\${JWT_SECRET}\" in both deploy configs, found ${shared_lines}"
fi

if grep -q 'jwt_secret = "qual-\$(openssl rand' "$deploy"; then
    fail "deploy.sh still mints a per-config jwt_secret (breaks the shared agent-auth derivation)"
else
    pass "no per-config jwt_secret generation remains"
fi

# The runtime guard must stay next to config generation.
grep -q 'agent-auth master mismatch between controlplane.toml and agent.toml' "$deploy" \
    && pass "deploy.sh keeps the runtime agent-auth equality guard" \
    || fail "deploy.sh lost the runtime agent-auth equality guard"

# ---------------------------------------------------------------------------
# 2. deployed daemons: explicit metrics ports
# ---------------------------------------------------------------------------
grep -q '^metrics_bind = "127.0.0.1:9101"$' "$deploy" \
    && pass "deployed stord metrics_bind is explicit (9101)" \
    || fail "deployed stord.toml lacks metrics_bind = 127.0.0.1:9101"
grep -q '^metrics_bind = "127.0.0.1:9102"$' "$deploy" \
    && pass "deployed nwd metrics_bind is explicit (9102)" \
    || fail "deployed nwd.toml lacks metrics_bind = 127.0.0.1:9102"

# ---------------------------------------------------------------------------
# 3. scenario stords: never inherit the shared default port
# ---------------------------------------------------------------------------
check_scenario_metrics() {
    local file="$1" minimum="$2" found
    found="$(grep -c '^metrics_bind = "127.0.0.1:0"$' "$file" || true)"
    if [ "$found" -ge "$minimum" ]; then
        pass "$(basename "$file") sets an ephemeral metrics_bind on ${found} stord config(s)"
    else
        fail "$(basename "$file") sets metrics_bind on ${found} config(s), expected >= ${minimum}"
    fi
}
# m4.6 writes SRC + DST + two N1b startup-failure configs.
check_scenario_metrics "${QUAL}/m4.6-migration.sh" 4
# m4.7/m4.8 write SRC + DST.
check_scenario_metrics "${QUAL}/m4.7-faults.sh" 2
check_scenario_metrics "${QUAL}/m4.8-perf-soak.sh" 2

# ---------------------------------------------------------------------------
# 3b. migration authorization (issue #663)
# ---------------------------------------------------------------------------
# The CP mints tokens from a dedicated secret; every receiver verifies with
# the same file. A drift here fails closed at dispatch/stream time, which
# used to surface only as a red nightly run.
grep -q '^MIGRATION_SIGNING_SECRET_FILE=' "$deploy" \
    && pass "deploy.sh generates a dedicated migration-signing secret" \
    || fail "deploy.sh no longer generates a migration-signing secret"
grep -q '^signing_secret_file = "${MIGRATION_SIGNING_SECRET_FILE}"$' "$deploy" \
    && pass "controlplane.toml points at the migration-signing secret" \
    || fail "controlplane.toml lost [migration].signing_secret_file"
grep -q 'QUAL_MIGRATION_SECRET_FILE="$MIGRATION_SIGNING_SECRET_FILE"' "$deploy" \
    && pass "deploy.sh hands the signing secret to scenarios" \
    || fail "deploy.sh no longer exports QUAL_MIGRATION_SECRET_FILE"
grep -q '^mint_migration_authorization()' "${QUAL}/lib.sh" \
    && pass "lib.sh provides the migration-authorization minter" \
    || fail "lib.sh lost mint_migration_authorization"

for scenario in m4.6-migration.sh m4.7-faults.sh m4.8-perf-soak.sh; do
    file="${QUAL}/${scenario}"
    grep -q 'QUAL_MIGRATION_SECRET_FILE not set' "$file" \
        && pass "${scenario} refuses to run without the migration-signing secret" \
        || fail "${scenario} no longer requires QUAL_MIGRATION_SECRET_FILE"
    grep -q 'node_id = "${QUAL_MIGRATION_DEST_NODE_ID}"' "$file" \
        && pass "${scenario} binds the receiver node id" \
        || fail "${scenario} DST config lost migration.node_id"
    grep -q 'signing_secret_file = "${QUAL_MIGRATION_SECRET_FILE}"' "$file" \
        && pass "${scenario} gives the receiver the signing secret" \
        || fail "${scenario} DST config lost migration.signing_secret_file"
    grep -q 'migrationAuthorization' "$file" \
        && pass "${scenario} attaches a fresh authorization to every trigger" \
        || fail "${scenario} no longer attaches migrationAuthorization"
done

if grep -rn 'allow_insecure_unauthenticated *= *true' "$QUAL" >/dev/null 2>&1; then
    fail "a qualification scenario enables the insecure migration bypass"
else
    pass "no qualification scenario enables the insecure migration bypass"
fi

# ---------------------------------------------------------------------------
# 3c. F7 stop/delete contract and the documented session residue
# ---------------------------------------------------------------------------
m47="${QUAL}/m4.7-faults.sh"
grep -q 'wait_vm_guest_stopped "\$F2_VM"' "$m47" \
    && pass "m4.7 waits for a terminal guest state after a graceful stop" \
    || fail "m4.7 no longer uses wait_vm_guest_stopped for the F7 stop"
grep -q 'vm_id IS NOT NULL AND vm_id !=' "$m47" \
    && pass "m4.7 fails the final sweep on any still-attached stord session" \
    || fail "m4.7 lost the attached-session final-sweep gate"
grep -q 'unexpected on the #711-fixed candidate' "$m47" \
    && pass "m4.7 records leftover detached sessions as an unexpected residual" \
    || fail "m4.7 no longer discloses the post-#711 detached-session expectation"

# ---------------------------------------------------------------------------
# 4. teardown and lane hygiene
# ---------------------------------------------------------------------------
for bin in chv-agent chv-stord chv-controlplane; do
    grep -q "\"${bin}|" "$deploy" \
        && pass "deploy teardown pattern-kills stale ${bin}" \
        || fail "deploy teardown lost the ${bin} pattern-kill"
done

nightly="${QUAL}/nightly-run.sh"
grep -q '^sweep_stale_qual_state$' "$nightly" \
    && pass "nightly lane sweeps stale qualification processes before preflight" \
    || fail "nightly lane no longer sweeps stale qualification state"
grep -q '^require_qual_ports_free$' "$nightly" \
    && pass "nightly lane fails loudly if qualification ports are still held" \
    || fail "nightly lane no longer asserts qualification ports are free"
grep -q 'preserve_failed_dirs "\$failed_before"' "$nightly" \
    && pass "nightly lane copies preserved failed trees into the uploaded artifact" \
    || fail "nightly lane no longer preserves failed test trees into the artifact"
grep -q 'snapshot_host_state "\${LOG_DIR}' "$nightly" \
    && pass "nightly lane captures host state on scenario failure" \
    || fail "nightly lane no longer captures host state on failure"

# A canceled workflow leaves the job's children alive; an orphaned
# nightly-run/deploy keeps starting new stacks after the daemon sweep.
grep -q '^sweep_orphaned_harness()' "$nightly" \
    && pass "nightly lane kills orphaned harness scripts, not just daemons" \
    || fail "nightly lane no longer kills orphaned harness scripts"
grep -q '^    sweep_orphaned_harness$' "$nightly" \
    && pass "the orphaned-harness sweep runs inside the stale-state sweep" \
    || fail "orphaned-harness sweep is not invoked"

# The stale-tree sweep must stay scoped to the validated deployment root and
# the two documented /tmp staging prefixes. Reverting to a broad
# /tmp/chv-qual-* sweep would trust chv-writable pathnames again.
sweep_fn="$(sed -n '/^sweep_stale_qual_state()/,/^}/p' "$nightly")"
deploy_sweep="$(printf '%s\n' "$sweep_fn" \
    | sed -n '/for d in "${QUAL_DEPLOY_ROOT}"\/chv-qual-\*; do/,/^[[:space:]]*done$/p')"
tmp_sweep="$(printf '%s\n' "$sweep_fn" \
    | sed -n '/for d in \/tmp\/chv-qual-fw\.\* \/tmp\/chv-qual-guest\.\*; do/,/^[[:space:]]*done$/p')"
if [ -n "$sweep_fn" ] && [ -n "$deploy_sweep" ] && [ -n "$tmp_sweep" ]; then
    pass "nightly stale-tree sweep has separate deployment-root and /tmp staging loops"
else
    fail "nightly stale-tree sweep lost the deployment-root or restricted /tmp loop"
fi
if printf '%s\n' "$sweep_fn" | grep -qF 'for d in /tmp/chv-qual-*'; then
    fail "nightly still has a broad /tmp/chv-qual-* stale-tree sweep"
else
    pass "nightly stale-tree sweep is not a broad /tmp/chv-qual-* glob"
fi
check_stale_sweep_guards() {
    local label="$1" chunk="$2" type_line mode_line rm_line
    type_line="$(printf '%s\n' "$chunk" \
        | grep -nF '[ -d "$d" ] && [ ! -L "$d" ] || continue' \
        | head -1 | cut -d: -f1)"
    mode_line="$(printf '%s\n' "$chunk" \
        | grep -nF '[ "$(stat -c '\''%u:%a'\'' "$d" 2>/dev/null)" = "0:700" ] || continue' \
        | head -1 | cut -d: -f1)"
    rm_line="$(printf '%s\n' "$chunk" \
        | grep -nF 'rm -rf -- "$d"' | head -1 | cut -d: -f1)"
    if [ -n "$type_line" ] && [ -n "$mode_line" ] && [ -n "$rm_line" ] \
        && [ "$type_line" -lt "$mode_line" ] && [ "$mode_line" -lt "$rm_line" ]; then
        pass "${label} sweep refuses symlinks and non-root/non-0700 dirs before rm -rf"
    else
        fail "${label} sweep lacks the owner/type/mode guard before rm -rf"
    fi
}
if [ -n "$deploy_sweep" ]; then
    check_stale_sweep_guards "deployment-root" "$deploy_sweep"
    if printf '%s\n' "$deploy_sweep" | grep -qF '/tmp'; then
        fail "deployment-root stale-tree sweep still references /tmp"
    else
        pass "deployment-root stale-tree sweep never touches /tmp"
    fi
fi
if [ -n "$tmp_sweep" ]; then
    check_stale_sweep_guards "/tmp staging" "$tmp_sweep"
fi
grep -q 'nightly-run.lock' "$nightly" \
    && pass "nightly lane holds a single-lane lock" \
    || fail "nightly lane lost its single-lane lock"
grep -q 'for attempt in \$(seq 1 15)' "$nightly" \
    && pass "port assertion retries while a killed daemon releases listeners" \
    || fail "port assertion no longer tolerates a dying daemon"
grep -q 'deploy.sh" --exec "./\${scenario}.sh" 9>&-' "$nightly" \
    && pass "scenario children do not inherit the lane lock" \
    || fail "scenario children may inherit and leak the lane lock"

# ---------------------------------------------------------------------------
# 4. graceful stop vs delete contract (--no-shutdown)
# ---------------------------------------------------------------------------
# A graceful stop keeps the VMM alive until DeleteVm; only the guest
# reaches a terminal state. Scenarios that stop and then restart a VM must
# wait for that terminal state. run 41912418366 failed m4.4/m4.5/m4.8
# because they still waited for CH exit after `vm stop` (240 s each).
grep -q '^wait_vm_guest_stopped()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the shared terminal-guest stop wait" \
    || fail "lib.sh lost wait_vm_guest_stopped (graceful-stop contract)"
for f in m4.4-network m4.5-storage m4.8-perf-soak; do
    grep -q 'wait_vm_guest_stopped "' "${QUAL}/${f}.sh" \
        && pass "${f} waits for terminal guest state after stop" \
        || fail "${f} does not use the terminal-guest stop wait"
done
grep -q 'wait_no_ch_process "Leg F CH process reaped after delete"' "${QUAL}/m4.3-lifecycle.sh" \
    && pass "m4.3 waits for the VMM to be reaped after delete" \
    || fail "m4.3 delete absence assertion races the async VMM reaping"
grep -q 'no migration client identity' "${QUAL}/m4.6-migration.sh" \
    && pass "m4.6 accepts the synchronous no-client-identity refusal" \
    || fail "m4.6 only accepts the older async migration-refusal shape"

# Targeted re-qualification without the soak (manual dispatch).
grep -q 'QUAL_SCENARIOS' .github/workflows/nightly-kvm-qualification.yml \
    && pass "workflow exposes a manual scenario-subset input" \
    || fail "workflow lost the manual scenario-subset input"

# A prior root build in the workspace blocks actions/checkout (run 41932222532
# failed at Checkout on a root-owned target/). Both lanes must restore the
# workspace ownership before checkout.
[ "$(grep -c 'name: Restore workspace ownership' .github/workflows/nightly-kvm-qualification.yml)" -eq 2 ] \
    && pass "both lanes restore workspace ownership before checkout" \
    || fail "a lane can fail checkout on root-owned residue"

# ---------------------------------------------------------------------------
# 4b. rc.22 exact-tag harness corrections (#1036 create-time boot / #1057)
# ---------------------------------------------------------------------------
# m4.5 Leg G must serialize the asynchronous create-time boot, explicit stop,
# OFD lock-free proof, and only then the out-of-band seed. The rc.22 failure
# was a qemu-img/CH lock race, not a storage-data-path result.
m45="${QUAL}/m4.5-storage.sh"
m46="${QUAL}/m4.6-migration.sh"
m47="${QUAL}/m4.7-faults.sh"
line_of() {
    grep -n -F -- "$2" "$1" 2>/dev/null | head -1 | cut -d: -f1
}
create_line="$(line_of "$m45" 'VM3_ID="$(create_vm_lvm qual-stor-lvm')"
effect_wait_line="$(line_of "$m45" 'VM3_CREATE_DEADLINE=')"
task_line="$(line_of "$m45" 'qual_chvctl task watch "$VM3_CREATE_TASK" --timeout "$CREATE_TASK_TIMEOUT"')"
stop_line="$(line_of "$m45" 'wait_vm_guest_stopped "$VM3_ID" "$STOP_TIMEOUT"')"
lock_line="$(line_of "$m45" '"$DISPATCH_TIMEOUT" path_ofd_write_lock_free "$VOL3_LV"')"
seed_line="$(line_of "$m45" 'qemu-img convert -O raw "$GUEST_IMAGE_PATH" "$VOL3_LV"')"
start_line="$(line_of "$m45" 'qual_chvctl vm start "$VM3_ID"')"
if [ -n "$create_line" ] && [ -n "$effect_wait_line" ] && [ -n "$task_line" ] \
    && [ -n "$stop_line" ] && [ -n "$lock_line" ] && [ -n "$seed_line" ] \
    && [ -n "$start_line" ] \
    && [ "$create_line" -lt "$effect_wait_line" ] \
    && [ "$effect_wait_line" -lt "$task_line" ] \
    && [ "$task_line" -lt "$stop_line" ] \
    && [ "$stop_line" -lt "$lock_line" ] && [ "$lock_line" -lt "$seed_line" ] \
    && [ "$seed_line" -lt "$start_line" ]; then
    pass "m4.5 Leg G waits for the corrected create effect, stops the VMM, proves OFD lock-free, then seeds"
else
    fail "m4.5 Leg G lost the corrected-create/stop/lock-free/seed ordering (create=${create_line} effect_wait=${effect_wait_line} task=${task_line} stop=${stop_line} lock=${lock_line} seed=${seed_line} start=${start_line})"
fi
# CreateVm is marked Succeeded at submit-level ack before the Core effect.
# `task watch` exits on that first terminal status, so accepting it would let
# the harness seed while create is still running. The blank-LV gate must poll
# the corrected durable row and accept only Failed/BOOT_DID_NOT_EXECUTE.
grep -qF 'VM3_CREATE_DEADLINE=' "$m45" \
    && grep -qF 'Failed\|*) break' "$m45" \
    && ! grep -qF 'if qual_chvctl task watch "$VM3_CREATE_TASK"' "$m45" \
    && ! grep -qF 'qual_pass "lvm-class create task settled Succeeded' "$m45" \
    && pass "m4.5 Leg G cannot pass on submit-level Succeeded" \
    || fail "m4.5 Leg G still accepts the submit-level create acknowledgement"
grep -qF 'Status:[[:space:]]+Failed' "$m45" \
    && grep -qF 'Cause:[[:space:]]+BOOT_DID_NOT_EXECUTE([[:space:]]|$)' "$m45" \
    && ! grep -qF 'Cause:.*BOOT_DID_NOT_EXECUTE' "$m45" \
    && pass "m4.5 Leg G accepts only the exact blank-LV boot verdict" \
    || fail "m4.5 Leg G does not pin the exact blank-LV boot verdict"

# The lock probe must use the same OFD namespace as Cloud Hypervisor, and it
# must fail closed when a write or shared-read lock is present.
grep -q '^path_ofd_write_lock_free()' "${QUAL}/lib.sh" \
    && pass "lib.sh provides the Cloud-Hypervisor-compatible OFD lock probe" \
    || fail "lib.sh lost path_ofd_write_lock_free"
if command -v python3 >/dev/null 2>&1; then
    # shellcheck source=/dev/null
    source "${QUAL}/lib.sh"
    lock_tmp="$(mktemp -d)"
    lock_file="${lock_tmp}/disk.raw"
    truncate -s 1M "$lock_file"
    for lock_kind in write read; do
        ready="${lock_tmp}/${lock_kind}.ready"
        timeout 15s python3 - "$lock_file" "$ready" "$lock_kind" <<'PYEOF' &
import fcntl
import os
import struct
import sys
import time

path, ready, kind = sys.argv[1:4]
F_OFD_SETLK = 37
lock_type = 1 if kind == "write" else 0
fd = os.open(path, os.O_RDWR | os.O_CLOEXEC)
try:
    fcntl.fcntl(fd, F_OFD_SETLK, struct.pack("hhqqi4x", lock_type, os.SEEK_SET, 0, 0, 0))
    with open(ready, "w") as f:
        f.write("ready")
    time.sleep(10)
finally:
    os.close(fd)
PYEOF
        holder=$!
        for _ in $(seq 1 50); do
            [ -e "$ready" ] && break
            sleep 0.1
        done
        if [ ! -e "$ready" ]; then
            fail "OFD lock probe test could not acquire its ${lock_kind} lock"
        elif path_ofd_write_lock_free "$lock_file"; then
            fail "OFD lock probe missed a held ${lock_kind} lock"
        else
            pass "OFD lock probe rejects a held ${lock_kind} lock"
        fi
        kill "$holder" 2>/dev/null || true
        wait "$holder" 2>/dev/null || true
        if path_ofd_write_lock_free "$lock_file"; then
            pass "OFD lock probe accepts the unlocked file after ${lock_kind}-lock release"
        else
            fail "OFD lock probe still reports ${lock_kind} lock after release"
        fi
    done
    rm -rf -- "$lock_tmp"
else
    fail "python3 is required for the OFD lock-probe behavior test"
fi

# m4.6 N9 must follow #1057: restart recovery removes the stord-created
# Receiving partial and its journal; the harness must retry without the old
# refusing-to-truncate expectation or an operator rm of a retry artifact.
grep -qF 'restart recovery: destroyed interrupted destination volume and cleared journal record' "$m46" \
    && pass "m4.6 N9 asserts #1057 restart-recovery behavior" \
    || fail "m4.6 N9 does not assert the #1057 recovery outcome"
grep -qF 'N9_DST_JOURNAL="${DST_DIR}/migrations/destination-${VOL9_ID}.json"' "$m46" \
    && pass "m4.6 N9 checks the destination journal was cleared" \
    || fail "m4.6 N9 lost the destination-journal recovery assertion"
grep -qF 'refusing to truncate' "$m46" \
    && fail "m4.6 N9 still expects the pre-#1057 refusing-to-truncate behavior" \
    || pass "m4.6 N9 no longer expects the obsolete create_new refusal"
grep -qF 'rm -f "${DST_DIR}/${VOL9_ID}.img"' "$m46" \
    && fail "m4.6 N9 still deletes a retry-created destination artifact" \
    || pass "m4.6 N9 leaves post-recovery retry artifacts to stord"
grep -qF 'N9_RECOVERY_PRECONDITION=true' "$m46" \
    && grep -qF '[ -f "$N9_DST_JOURNAL" ] && [ -s "$N9_DST_JOURNAL" ]' "$m46" \
    && grep -qF 'if [ "$N9_RECOVERY_PRECONDITION" = true ]; then' "$m46" \
    && pass "m4.6 N9 proves the journal and partial existed before asserting cleanup" \
    || fail "m4.6 N9 cleanup assertions can pass vacuously"
# A connectable stord UDS does not prove the TCP receiver has bound. Wait on
# the daemon log evidence instead of racing it (rc.22 m4.6), including the
# post-SIGKILL restart path.
grep -qF 'wait_for "DST logged the receiver listener bound (mTLS, client auth required)" 20' "$m46" \
    && grep -qF 'storage migration receiver listening on 127.0.0.1:${DST_PORT} (mTLS, client auth required)' "$m46" \
    && pass "m4.6 waits for the receiver listener instead of racing its log" \
    || fail "m4.6 can still race the receiver-listener log"
grep -qF 'wait_for "N9: restarted DST re-bound the receiver listener"' "$m46" \
    && grep -qF 'grep -qF "storage migration receiver listening on 127.0.0.1:${DST_PORT} (mTLS, client auth required)" "$N9_DST_LOG"' "$m46" \
    && ! grep -qF 'assert_file_contains "N9: restarted DST re-bound the receiver listener"' "$m46" \
    && pass "m4.6 N9 restart waits for the receiver listener instead of racing its log" \
    || fail "m4.6 N9 restart still races the receiver-listener log"
grep -qF 'wait_for "F5/F6: DST receiver listener bound (mTLS, client auth required)" 20' "$m47" \
    && grep -qF 'storage migration receiver listening on 127.0.0.1:${DST_PORT} (mTLS, client auth required)' "$m47" \
    && pass "m4.7 F5/F6 waits for the mTLS receiver listener instead of racing its log" \
    || fail "m4.7 F5/F6 can still race the receiver-listener log"

# m4.7 F2 must resolve the durable InspectRequired start before retrying it.
# rc.22's blind retry was accepted by the CP but correctly quarantined by
# Core, leaving a non-terminal start and a wedged serial console.
grep -q '^core_inspect_required_op()' "$m47" \
    && grep -q 'operation_recovery_assessments' "$m47" \
    && pass "m4.7 F2 discovers InspectRequired through the recovery-assessment journal" \
    || fail "m4.7 F2 does not distinguish InspectRequired from an in-flight operation"
grep -q 'chv.controlplane.node.v1.LifecycleService/ResolveInspectRequiredOperation' "$m47" \
    && grep -q -- '-proto control-plane-node.proto' "$m47" \
    && grep -q 'unix://${QUAL_AGENT_DIR}/api.sock' "$m47" \
    && pass "m4.7 F2 uses the documented node-local resolution RPC over unix://" \
    || fail "m4.7 F2 lost the working node-local resolution transport"
start_line="$(grep -n '^start_agent$' "$m47" 2>/dev/null | head -1 | cut -d: -f1)"
resolve_line="$(line_of "$m47" '"$F2_VM" "$F2_INSPECT_OP" "$F2_DISPOSITION" "$F2_RESOLUTION_NOTE"')"
retry_line="$(line_of "$m47" 'F2_RETRY_OUT="$(qual_chvctl vm start "$F2_VM"')"
logind_line="$(line_of "$m47" 'count_logind_gt "$F2_VM" "$F2_LOGIND_BASE"')"
if [ -n "$start_line" ] && [ -n "$resolve_line" ] && [ -n "$retry_line" ] \
    && [ -n "$logind_line" ] \
    && [ "$start_line" -lt "$resolve_line" ] \
    && [ "$resolve_line" -lt "$retry_line" ] \
    && [ "$retry_line" -lt "$logind_line" ]; then
    pass "m4.7 F2 resolves InspectRequired before retry and gates on advancing userspace"
else
    fail "m4.7 F2 lost resolution/retry/boot-gate ordering (start=${start_line} resolve=${resolve_line} retry=${retry_line} logind=${logind_line})"
fi
grep -q 'F2_DISPOSITION="succeeded"' "$m47" \
    && grep -q 'F2_DISPOSITION="failed"' "$m47" \
    && pass "m4.7 F2 derives the resolution disposition from observed state" \
    || fail "m4.7 F2 hardcodes a resolution disposition"
grep -q '^f2_start_effect_present()' "$m47" \
    && grep -q '\[ "$(vm_state "$vm")" = "Running" \]' "$m47" \
    && grep -q 'api/v1/vm.info' "$m47" \
    && pass "m4.7 F2 verifies VMM/API/CP state before recording the inspection" \
    || fail "m4.7 F2 resolves InspectRequired without a health inspection"
grep -q 'F2_OBSERVED_CP_STATE=' "$m47" \
    && grep -q 'F2_OBSERVED_LOGIND=' "$m47" \
    && grep -q 'the interrupted start effect is present' "$m47" \
    && pass "m4.7 F2 records factual health evidence in the resolution note" \
    || fail "m4.7 F2 lost the factual resolution evidence"
grep -q 'F2_LOGIND_BASE=' "$m47" \
    && ! grep -q 'wait_for "F2: guest logind (boot complete)".*console_has' "$m47" \
    && pass "m4.7 F2 cannot pass on pre-crash console bytes" \
    || fail "m4.7 F2 still accepts stale console evidence"
f2_baseline_line="$(line_of "$m47" 'F2_LOGIND_BASE="$(count_logind "$F2_VM")"')"
f2_kill_line="$(line_of "$m47" 'kill -9 "$AGENT_PID"')"
f2_boot_window_line="$(line_of "$m47" 'F2_BOOT_WINDOW=missed')"
if [ "$(grep -cF 'F2_LOGIND_BASE="$(count_logind "$F2_VM")"' "$m47")" -eq 1 ] \
    && [ -n "$f2_boot_window_line" ] && [ -n "$f2_baseline_line" ] \
    && [ -n "$f2_kill_line" ] \
    && [ "$f2_boot_window_line" -lt "$f2_baseline_line" ] \
    && [ "$f2_baseline_line" -lt "$f2_kill_line" ]; then
    pass "m4.7 F2 captures its logind baseline at the agent-crash boundary"
else
    fail "m4.7 F2 logind baseline is not captured before the crash (boot_window=${f2_boot_window_line} baseline=${f2_baseline_line} kill=${f2_kill_line})"
fi

# m4.7 F5 follows the same #1057 contract from the source-death direction:
# the surviving destination cleans a transport-aborted partial, the source
# rehydrates the interrupted task as terminal Failed, and retry needs no
# operator deletion.
grep -qF 'recovered interrupted disk migration as Failed after stord restart' "$m47" \
    && grep -q 'phase_is "$SRC_SOCK" "$F5_MID" "FAILED"' "$m47" \
    && pass "m4.7 F5 asserts durable source-task FAILED rehydration" \
    || fail "m4.7 F5 still expects the pre-#1057 in-memory/not-found behavior"
grep -q 'F5_ZOMBIE' "$m47" \
    && fail "m4.7 F5 still keys on the obsolete migration-not-found zombie check" \
    || pass "m4.7 F5 accepts the durable terminal task record"
grep -qF 'destroyed local volume file' "$m47" \
    && grep -q 'F5_DST_JOURNAL=' "$m47" \
    && pass "m4.7 F5 asserts destination transport-abort cleanup and journal clearing" \
    || fail "m4.7 F5 lost destination cleanup assertions"
grep -qF 'F5_CLEANUP_PRECONDITION=true' "$m47" \
    && grep -qF '[ -f "$F5_DST_JOURNAL" ] && [ -s "$F5_DST_JOURNAL" ]' "$m47" \
    && grep -qF 'if [ "$F5_CLEANUP_PRECONDITION" = true ]; then' "$m47" \
    && pass "m4.7 F5 proves the journal and partial existed before asserting cleanup" \
    || fail "m4.7 F5 cleanup assertions can pass vacuously"
grep -qF 'refusing to truncate' "$m47" \
    && fail "m4.7 F5 still expects the obsolete create_new refusal" \
    || pass "m4.7 F5 no longer expects the create_new refusal"
grep -qF 'rm -f "${DST_DIR}/${F5_VOL}.img"' "$m47" \
    && fail "m4.7 F5 still deletes a retry-created destination artifact" \
    || pass "m4.7 F5 leaves destination cleanup to stord"
grep -qF 'f5_source_session_durable()' "$m47" \
    && grep -qF 'hydrated sessions from SQLite' "$m47" \
    && grep -qF 'F5: recovery re-trigger accepted with the hydrated session handle' "$m47" \
    && pass "m4.7 F5 requires the pre-restart session handle to survive" \
    || fail "m4.7 F5 can pass after losing session hydration"
grep -qF 'qual_error "F5: hydrated session handle was refused after restart' "$m47" \
    && ! grep -qF 'qual_warn "F5: the hydrated handle was refused' "$m47" \
    && pass "m4.7 F5 fallback re-open cannot hide a hydration regression" \
    || fail "m4.7 F5 fallback re-open can mask a hydration failure"
cleanup_line="$(line_of "$m47" 'if [ "$F5_CLEANUP_PRECONDITION" = true ]; then')"
source_recovery_line="$(line_of "$m47" 'F5: interrupted source task rehydrated FAILED')"
retry_line="$(line_of "$m47" 'F5_MIDC="$(try_trigger_migration')"
if [ -n "$cleanup_line" ] && [ -n "$source_recovery_line" ] \
    && [ -n "$retry_line" ] \
    && [ "$cleanup_line" -lt "$source_recovery_line" ] \
    && [ "$source_recovery_line" -lt "$retry_line" ]; then
    pass "m4.7 F5 proves destination cleanup and source rehydration before retry"
else
    fail "m4.7 F5 lost cleanup/rehydration/retry ordering (cleanup=${cleanup_line} source=${source_recovery_line} retry=${retry_line})"
fi

# ---------------------------------------------------------------------------
# 5. second-round full-lane lessons (run 41926076717)
# ---------------------------------------------------------------------------
# m4.6's negative TLS legs now fail synchronously at TriggerDiskMigration
# (the sender dials inside the RPC); the harness must accept that shape as
# well as the older accepted-then-FAILED task.
grep -q 'synchronous trigger refusal is a transport-level mTLS failure' "${QUAL}/m4.6-migration.sh" \
    && pass "m4.6 accepts the synchronous TLS-refusal shape" \
    || fail "m4.6 only accepts the async migration-refusal shape"
grep -q 'synchronous refusal' "${QUAL}/m4.6-migration.sh" \
    && pass "m4.6 records the synchronous N8 refusal in the evidence" \
    || fail "m4.6 drops the synchronous N8 refusal evidence"
# tracing quotes string fields: backend_type="lvm", not backend_type=lvm.
grep -q 'backend_type\.\*"lvm"' "${QUAL}/m4.5-storage.sh" \
    && pass "m4.5 matches the quoted backend_type log field" \
    || fail "m4.5 greps a log form tracing never emits"
# Explicit stop must reap an adopted VMM and assert process absence (#1079).
grep -q 'assert_no_ch_process "Leg F after explicit stop"' "${QUAL}/m4.3-lifecycle.sh" \
    && pass "m4.3 requires explicit stop to reap the adopted VMM" \
    || fail "m4.3 accepts an adopted VMM left alive after explicit stop"
# m4.4 tap residue must be scoped to this deployment's taps, not the host.
grep -q 'TAPS_UNDER_TEST' "${QUAL}/m4.4-network.sh" \
    && pass "m4.4 scopes tap residue to the scenario's own taps" \
    || fail "m4.4 counts every host tap (stale lanes become false failures)"
grep -q 'orphaned bridge from a previous lane' "${QUAL}/m4.4-network.sh" \
    && pass "m4.4 diagnoses a stale bridge holding the network route" \
    || fail "m4.4 cannot distinguish a stale route from a policy defect"
# Lane hygiene: orphaned links/tables from a killed run, and per-run evidence.
grep -q 'orphaned CHV host links' "${QUAL}/nightly-run.sh" \
    && pass "nightly lane sweeps orphaned CHV host links" \
    || fail "nightly lane leaves stale bridges/taps from a killed run"
grep -q 'orphaned CHV nft tables' "${QUAL}/nightly-run.sh" \
    && pass "nightly lane sweeps orphaned CHV nft tables" \
    || fail "nightly lane leaves stale nft tables from a killed run"
grep -q 'rm -rf -- "\$evidence_src"' "${QUAL}/nightly-run.sh" \
    && pass "nightly lane clears per-run scenario evidence" \
    || fail "nightly lane mixes evidence from previous runs"

# ---------------------------------------------------------------------------
# 6. fresh-host lane (#666 install/upgrade/uninstall + #556 quick-install)
# ---------------------------------------------------------------------------
# The gate is demonstrated by one driver, one workflow, and one evidence
# template. These guards keep the lane from silently losing a leg, floating
# the quick-install ref, or overstating the container as bare metal.
fresh="${QUAL}/fresh-host.sh"
fresh_workflow="${REPO_ROOT}/.github/workflows/fresh-host-qualification.yml"
fresh_report="${REPO_ROOT}/docs/evidence/production-readiness/v0.4.0-rc1/fresh-host-qualification.md"

if [ -x "$fresh" ]; then
    pass "fresh-host driver exists and is executable"
else
    fail "fresh-host driver is missing or not executable: ${fresh}"
fi

grep -q 'INSTALL_CHV_TARBALL_PATH=' "$fresh" \
    && pass "fresh-host install leg uses a candidate tarball path" \
    || fail "fresh-host install leg no longer drives INSTALL_CHV_TARBALL_PATH"
for guard in INSTALL_CHV_NO_SEED=1 INSTALL_CHV_NO_BRIDGE=1; do
    grep -q "$guard" "$fresh" \
        && pass "fresh-host sets ${guard} (container constraints)" \
        || fail "fresh-host lost ${guard}"
done

grep -q 'Persistent CHV data exists' "$fresh" \
    && pass "fresh-host upgrade leg asserts the persistent-data fail-closed guard" \
    || fail "fresh-host may silently overwrite persistent state on upgrade"
grep -q 'PACKAGE_UPGRADE_RC' "$fresh" \
    && pass "fresh-host upgrade leg exercises the package upgrade path" \
    || fail "fresh-host has no supported in-place upgrade path with --packages"

grep -q 'main|master|HEAD|latest' "$fresh" \
    && pass "fresh-host refuses floating quick-install refs" \
    || fail "fresh-host no longer rejects a floating quick-install ref"
grep -Fq 'QUICK_REF="${QUICK_REF:-}"' "$fresh" \
    && pass "fresh-host has no default quick-install ref" \
    || fail "fresh-host could default to a floating quick-install ref"
grep -q 'raw.githubusercontent.com/.*scripts/quick-install.sh' "$fresh" \
    && pass "fresh-host fetches quick-install.sh at the pinned ref" \
    || fail "fresh-host does not fetch the pinned quick-install.sh"
grep -q 'check_bringup candidate http://127.0.0.1/' "$fresh" \
    && pass "fresh-host asserts the preserved nginx edge after a config-preserving upgrade" \
    || fail "fresh-host would claim the candidate WebUI listener on a preserved v0.3.0 config"
if grep -q 'METRICS controlplane=not-configured' "$fresh"; then
    fail "fresh-host weakens the upgrade metrics check despite the binary's loopback default"
else
    pass "fresh-host keeps the documented default control-plane metrics listener asserted"
fi
grep -Fq 'expected_bin_version="${expected_bin_version%-rc.*}"' "$fresh" \
    && pass "fresh-host compares RC binaries against their base VERSION" \
    || fail "fresh-host can fail an RC quick leg because binaries report the base version"
grep -q 'quick_install_version' "$fresh_workflow" \
    && pass "fresh-host workflow can pin the quick leg to the published RC" \
    || fail "fresh-host workflow cannot exercise the quick installer against the RC"
grep -q 'QUICK_INSTALL_VERSION:-' "$fresh_workflow" \
    && pass "fresh-host workflow defaults the quick leg to the previous release" \
    || fail "fresh-host workflow has no quick-install version fallback"

quick_installer="${REPO_ROOT}/scripts/quick-install.sh"
grep -q 'QUICK_INSTALL_MIN_VERSION="0.4.0"' "$quick_installer" \
    && pass "quick installer declares its minimum supported release" \
    || fail "quick installer can install a release without the WebUI serving shape"
grep -q 'require_supported_release' "$quick_installer" \
    && pass "quick installer refuses releases older than its serving shape" \
    || fail "quick installer silently installs a pre-0.4.0 host with no WebUI"
grep -q '^ensure_runtime_contract()' "$quick_installer" \
    && pass "quick installer applies the cross-leg runtime contract" \
    || fail "quick installer can leave stord/nwd unable to start on the deb leg"
grep -q 'usermod -aG chv-stord "\$CHV_USER"' "$quick_installer" \
    && pass "quick installer grants chv the chv-stord group on both legs" \
    || fail "quick installer writes a stord.toml the service user cannot read"
grep -q 'systemd-tmpfiles --create "\$tmpfiles"' "$quick_installer" \
    && pass "quick installer applies the tmpfiles entry that creates /run/netns" \
    || fail "quick installer relies on a reboot before chv-nwd can start"
grep -q '^chv_sqlite_offline()' "$quick_installer" \
    && pass "quick installer has an offline SQLite write helper" \
    || fail "quick installer can unlink the WAL of a live control plane (#722)"
grep -q 'chv_sqlite_offline "${CHV_DB_PATH}" <<SQL' "$quick_installer" \
    && pass "quick installer seeds the admin with the control plane stopped" \
    || fail "quick installer seeds the admin against the live WAL"
grep -qF '${copy}/controlplane.db' "$quick_installer" \
    && pass "quick installer checks enrollment against a database snapshot" \
    || fail "quick installer polls the live WAL for enrollment"
grep -qF 'chv_sqlite_offline "${CHV_DB_PATH}" "SELECT COUNT(*) FROM users' "$quick_installer" \
    && pass "quick installer checks admin existence with the control plane stopped" \
    || fail "quick installer reads the admin row from the live WAL"
# The agent makes exactly one enrollment attempt at startup. Starting it
# before seed_admin_user's offline stops kills that attempt with a transport
# error, and the node never enrolls (the rc.4 quick-install defect).
if grep -qF 'systemctl start chv-stord chv-nwd' "$quick_installer" \
    && ! grep -qF 'systemctl start chv-stord chv-nwd chv-agent' "$quick_installer"; then
    pass "quick installer starts the agent after the offline admin writes"
else
    fail "quick installer starts the agent before the control plane is stopped for admin seeding"
fi
if awk '/^main\(\)/{m=1} m && /^        start_agent$/ && !a {a=NR} m && /seed_admin_user \|\| fatal/{s=NR} END {exit !(s && a && s < a)}' "$quick_installer"; then
    pass "quick installer starts the agent after seeding the admin in the fresh path"
else
    fail "quick installer can start the agent before admin seeding (enrollment race)"
fi
# A re-run over a healthy install must preserve the enrolled identity: the
# documented upgrade path is "re-run this script", and the one-time bootstrap
# token is already consumed. Deleting the cache makes the agent re-enroll with
# that dead token and never connect.
grep -q '^agent_identity_usable()' "$quick_installer" \
    && pass "quick installer can recognise a usable enrolled agent identity" \
    || fail "quick installer cannot tell an enrolled identity from a stale cache"
grep -qF 'elif agent_identity_usable; then' "$quick_installer" \
    && grep -qF 'info "Existing install: enrolled agent identity preserved' "$quick_installer" \
    && pass "quick installer preserves a healthy enrolled identity on re-run" \
    || fail "quick installer deletes a healthy enrollment cache on re-run"
# Since rc.6, the agent's RuntimeDirectory is chv/agent, so a stop no longer
# removes /run/chv; staging in start_agent (after the stop) remains the safe
# order and is pinned so the certs are in place before the new process runs.
start_services_body="$(awk '/^start_services\(\)/{f=1} f{print} f && /^}/{exit}' "$quick_installer")"
start_agent_body="$(awk '/^start_agent\(\)/{f=1} f{print} f && /^}/{exit}' "$quick_installer")"
if grep -qF 'cp "${CHV_CONFIG_DIR}/certs/agent-client.crt" /run/chv/agent/agent.crt' <<<"$start_services_body"; then
    fail "quick installer stages the agent cert before the restart that wipes /run/chv"
else
    pass "quick installer no longer stages the agent cert before the restart"
fi
if grep -qF 'systemctl stop chv-agent' <<<"$start_agent_body" \
    && grep -qF 'cp "${CHV_CONFIG_DIR}/certs/agent-client.crt" /run/chv/agent/agent.crt' <<<"$start_agent_body" \
    && grep -qF 'systemctl start chv-agent' <<<"$start_agent_body"; then
    pass "quick installer stages the agent cert after the stop and before the start"
else
    fail "quick installer restarts the agent after staging certs into a directory the stop removes"
fi
grep -q '^wait_for_daemon_sockets()' "$quick_installer" \
    && grep -Eq '^[[:space:]]+wait_for_daemon_sockets$' "$quick_installer" \
    && pass "quick installer waits for stord/nwd sockets before starting the agent" \
    || fail "quick installer can start the agent before stord/nwd listen"
# The quick installer still stops the agent before restarting stord/nwd.
# The nested RuntimeDirectory (since rc.6) means the sockets now survive the stop, but
# the ordering remains harmless and is pinned as defense in depth.
if awk '/systemctl stop chv-agent/{s=NR} /systemctl restart chv-stord chv-nwd/{r=NR} END {exit !(s && r && s < r)}' <<<"$start_agent_body"; then
    pass "quick installer stops the agent before restarting stord/nwd"
else
    fail "quick installer wipes the stord/nwd sockets before restarting them"
fi

# Exercise the real version gate, not just its presence: source the installer
# (its B1 guard makes that side-effect free) and assert the boundary plus a
# clean stderr. A malformed comparison (e.g. comparing a minor against a
# full "4.0" string) still "refuses" but prints an integer-expression error,
# which this catches.
quick_version_matrix="$(source_path="$quick_installer" bash -c '
    set +u
    # shellcheck disable=SC1090
    source "$source_path" >/dev/null 2>&1
    for v in 0.3.0 0.3.9 0.4.0 0.4.0-rc.1 0.4.0-rc.9 0.10.0 1.0.0; do
        if release_supported "$v"; then
            printf "%s supported\n" "$v"
        else
            printf "%s refused\n" "$v"
        fi
    done
' 2>&1)"
if printf '%s\n' "$quick_version_matrix" | grep -q 'integer expression expected'; then
    fail "quick installer version gate compares a malformed minor version"
else
    pass "quick installer version gate runs without integer-expression errors"
fi
for expect in '0.3.0 refused' '0.3.9 refused' '0.4.0 supported' \
    '0.4.0-rc.1 supported' '0.4.0-rc.9 supported' '0.10.0 supported' \
    '1.0.0 supported'; do
    printf '%s\n' "$quick_version_matrix" | grep -qxF "$expect" \
        && pass "quick installer version gate: ${expect}" \
        || fail "quick installer version gate: expected '${expect}'"
done

postinst="${REPO_ROOT}/packaging/scripts/postinstall.sh"
grep -q '^sync_legacy_migrations()' "$postinst" \
    && pass "postinstall synchronizes migrations into a preserved install.sh tree" \
    || fail "package upgrade over an install.sh deployment can keep a stale schema"
grep -q 'systemd-tmpfiles --create /usr/lib/tmpfiles.d/chv-node.conf' "$postinst" \
    && pass "postinstall applies the tmpfiles entry on a live host" \
    || fail "package install can leave /run/netns missing until reboot"

grep -q 'results.tsv' "$fresh" \
    && pass "fresh-host writes the required results.tsv marker" \
    || fail "fresh-host no longer writes results.tsv"
grep -q 'UNINSTALL_RESIDUE=' "$fresh" \
    && pass "fresh-host records uninstall residue instead of passing it" \
    || fail "fresh-host hides install.sh-layout uninstall residue"
grep -q 'POST http://127.0.0.1:8080/v1/auth/change-password' "$fresh" \
    && pass "fresh-host rotates the bootstrap password through the API" \
    || fail "fresh-host clears PASSWORD_CHANGE_REQUIRED with a live database write"
grep -q 'rotate_admin_password || true' "$fresh" \
    && pass "fresh-host calls the API rotation before login/node checks" \
    || fail "fresh-host can leave the rotation flag set and fail the node check"
grep -q 'check_credential_persistence' "$fresh" \
    && pass "fresh-host asserts clean-install writes survive a restart" \
    || fail "fresh-host would miss the unlinked-WAL data-loss regression"
grep -q 'controlplane.db-wal (deleted)' "$fresh" \
    && pass "fresh-host checks for an unlinked database WAL" \
    || fail "fresh-host would not diagnose an unlinked database WAL"
grep -q 'CHV_ENCRYPTION_KEY is deprecated' "$fresh" \
    && pass "fresh-host detects the deprecated env-key warning in both releases" \
    || fail "fresh-host encryption check can pass on the deprecated env key"
grep -q 'failed to enable the one-shot service' "$fresh" \
    && pass "fresh-host records a row when the one-shot service cannot be enabled" \
    || fail "fresh-host can drop a leg without a results row"
grep -q 'state_lines" -eq 3' "$fresh" \
    && pass "fresh-host asserts all three upgrade state files were hashed" \
    || fail "fresh-host upgrade state hash set can shrink silently"
grep -q 'cached base extract failed' "$fresh" \
    && pass "fresh-host records a failed cached-base extract instead of exiting" \
    || fail "fresh-host mid-run base failure can lose leg accounting"
grep -q 'documented fail-closed guard did not fire' "$fresh" \
    && pass "fresh-host fails the upgrade leg when the candidate re-runs over persistent data" \
    || fail "fresh-host can pass the upgrade leg without exercising the fail-closed guard"
grep -q 'runuser -u chv -- sqlite3' "$fresh" \
    && fail "fresh-host writes to the live database from a second process" \
    || pass "fresh-host never writes to the live database from a second process"
grep -Fq '$copy/controlplane.db' "$fresh" \
    && pass "fresh-host diagnoses a database snapshot, not the live file" \
    || fail "fresh-host may inspect the live WAL database"
grep -qF 'journalctl -u "$u" -n 80 --no-pager' "$fresh" \
    && pass "fresh-host records a failing unit's journal tail in the evidence" \
    || fail "fresh-host failures are not diagnosable from the uploaded evidence"
grep -q 'export GITHUB_REPO=' "$fresh" \
    && pass "fresh-host exports GITHUB_REPO to the in-container child" \
    || fail "fresh-host in-container quick installer falls back to o3kio/chv"
grep -q 'command -v ss' "$fresh" \
    && pass "fresh-host requires ss for the shared-netns port preflight" \
    || fail "fresh-host port preflight can pass vacuously without ss"
grep -q 'partial —' "$fresh" \
    && pass "fresh-host summary marks a run with skipped legs as partial" \
    || fail "fresh-host summary can headline PASS with skipped legs"

[ -f "$fresh_workflow" ] \
    && pass "fresh-host workflow exists" \
    || fail "fresh-host workflow is missing"
grep -q 'workflow_dispatch' "$fresh_workflow" \
    && pass "fresh-host workflow is manually dispatched" \
    || fail "fresh-host workflow is not manually dispatched"
grep -Fq '[self-hosted, linux, x64, chv-kvm]' "$fresh_workflow" \
    && pass "fresh-host workflow targets the self-hosted chv-kvm fleet" \
    || fail "fresh-host workflow lost the self-hosted runner labels"
grep -q 'apt_run install gettext-base debootstrap systemd-container' "$fresh_workflow" \
    && pass "fresh-host workflow installs the container driver prerequisites" \
    || fail "fresh-host workflow cannot stage debootstrap/systemd-nspawn"
grep -q 'NEEDRESTART_SUSPEND=1' "$fresh_workflow" \
    && pass "fresh-host workflow keeps apt and needrestart non-interactive" \
    || fail "fresh-host workflow can block on an interactive apt/kernel prompt"
grep -q 'releases/download' "$fresh_workflow" \
    && pass "fresh-host workflow downloads the previous release" \
    || fail "fresh-host workflow does not stage the previous release"
grep -q 'sha256sum -c' "$fresh_workflow" \
    && pass "fresh-host workflow verifies the previous release checksum" \
    || fail "fresh-host workflow consumes the previous release without verifying its checksum"
grep -q 'sudo cp .*candidate-digests' "$fresh_workflow" \
    && pass "fresh-host workflow stages the digest file as root" \
    || fail "fresh-host workflow cannot write the digest into the root-owned evidence dir"
grep -q 'results.tsv' "$fresh_workflow" \
    && pass "fresh-host workflow requires the results marker" \
    || fail "fresh-host workflow does not require results.tsv"
grep -q 'if-no-files-found: error' "$fresh_workflow" \
    && pass "fresh-host workflow fails when results.tsv is missing" \
    || fail "fresh-host workflow tolerates a missing results marker"

[ -f "$fresh_report" ] \
    && pass "fresh-host evidence template exists" \
    || fail "fresh-host evidence template is missing"
grep -q 'shares the \*\*host kernel\*\*' "$fresh_report" \
    && pass "fresh-host report labels the shared host kernel honestly" \
    || fail "fresh-host report does not disclose the shared host kernel"
grep -q 'no `/dev/kvm`' "$fresh_report" \
    && pass "fresh-host report discloses the missing /dev/kvm" \
    || fail "fresh-host report hides the missing /dev/kvm"
grep -q 'not a bare-metal host and not a cloud VM' "$fresh_report" \
    && pass "fresh-host report refuses the bare-metal/cloud-VM claim" \
    || fail "fresh-host report overstates the container as a real host"
# The report is evidence only after the post-publication run; it must be
# filled from a green artifact, not left as a template.
if grep -q '_pending_' "$fresh_report"; then
    fail "fresh-host evidence report is still a pending template"
else
    pass "fresh-host evidence report is filled from the qualification run"
fi
grep -q 'Fresh-host qualification: PASS' "$fresh_report" \
    && pass "fresh-host evidence report records a passing run" \
    || fail "fresh-host evidence report does not record a passing run"
grep -q 'actions/runs/[0-9]\+' "$fresh_report" \
    && pass "fresh-host evidence report links the qualification run" \
    || fail "fresh-host evidence report has no run link"

# The in-container marker and the host-side assertion are one contract; a
# wording change on either side silently makes the leg unable to pass.
install_sh_leg="${QUAL}/install-sh-leg.sh"
encmarker='ENCKEY-LOADED (no plaintext/no-key/deprecated warning in CP journal)'
marker_count="$(grep -cF "$encmarker" "$install_sh_leg" 2>/dev/null || true)"
[ "${marker_count:-0}" -ge 2 ] \
    && pass "install-sh leg asserts the exact encryption success marker it emits" \
    || fail "install-sh leg's encryption marker and host assertion have drifted"
grep -q 'no credential encryption key is configured' "$install_sh_leg" \
    && pass "install-sh leg treats a no-key control plane as a failure" \
    || fail "install-sh leg can pass while the control plane loaded no encryption key"
grep -q 'QUICK_VERSION" = "$CANDIDATE_VERSION' "$fresh" \
    && pass "fresh-host quick leg uses candidate-mode checks when installing the candidate" \
    || fail "fresh-host quick leg weakens candidate checks unconditionally"
grep -q -- '--quick-install-candidate' "$fresh" \
    && pass "fresh-host can force candidate-mode checks for a released RC" \
    || fail "fresh-host treats the candidate RC as an older release"
grep -q 'QUICK_INSTALL_CANDIDATE:-0' "$fresh" \
    && pass "fresh-host gates the persistence check on the candidate-release flag" \
    || fail "fresh-host drops the candidate-release persistence check"
grep -q 'quick_is_candidate=1' "$fresh_workflow" \
    && pass "fresh-host workflow marks the published RC quick leg as the candidate" \
    || fail "fresh-host workflow weakens the published RC quick leg"

# ---------------------------------------------------------------------------
# 6b. D7 default TLS edge (#1055)
# ---------------------------------------------------------------------------
# Every install path serves HTTPS by default; plaintext requires an explicit
# opt-out. These offline guards keep the qualification harness, installers,
# examples, and smoke contract from silently falling back to plaintext.
grep -Eq 'HOST_PORTS="[^"]*\b443\b' "$fresh" \
    && pass "fresh-host port preflight covers the default TLS edge :443" \
    || fail "fresh-host port preflight omits :443"
grep -q 'check_tls_edge() {' "$fresh" \
    && pass "fresh-host defines the shared TLS edge assertion helper" \
    || fail "fresh-host lost check_tls_edge"
for needle in \
    'cert=/etc/chv/certs/edge.crt key=/etc/chv/certs/edge.key ca=/etc/chv/certs/ca.crt' \
    'openssl verify -CAfile "$ca" "$cert"' \
    'DNS:localhost' \
    'Strict-Transport-Security' \
    'chv_session=.*; Secure' \
    'HttpOnly' \
    'SameSite=Strict' \
    'TLS listener active on :443' \
    'https://127.0.0.1/v1/auth/login' \
    'return 301 https://$host$request_uri;' \
    'proxy_set_header Connection $connection_upgrade;' \
    'CHV_COOKIE_SECURE=1' \
    'http_bind = "0.0.0.0:443"'; do
    grep -Fq -- "$needle" "$fresh" \
        && pass "fresh-host TLS edge checks ${needle}" \
        || fail "fresh-host TLS edge check lost: ${needle}"
done
grep -q 'check_tls_edge nginx' "$fresh" \
    && pass "fresh-host install-tarball leg asserts the nginx TLS edge" \
    || fail "fresh-host install-tarball leg does not call check_tls_edge nginx"
grep -q 'check_tls_edge quick' "$fresh" \
    && pass "fresh-host candidate quick leg asserts the binary TLS edge" \
    || fail "fresh-host candidate quick leg does not call check_tls_edge quick"
grep -q 'detect_api_mode_from_config' "$fresh" \
    && pass "fresh-host derives the loopback API scheme from controlplane.toml" \
    || fail "fresh-host assumes plaintext loopback for every install path"
grep -qF 'QUICK_TLS_EDGE=previous-release (D7 default introduced by candidate; not asserted for ${QUICK_VERSION})' "$fresh" \
    && pass "fresh-host discloses the previous-release quick TLS boundary" \
    || fail "fresh-host hides the previous-release quick TLS expectation"
grep -q 'args+=(--cacert "$API_CACERT")' "$fresh" \
    && pass "fresh-host verifies HTTPS bootstrap calls against the CHV CA" \
    || fail "fresh-host HTTPS bootstrap calls skip CA verification"
if grep -Eq 'curl[^\n]*(^|[[:space:]])(-k|--insecure)([[:space:]]|$)' "$fresh"; then
    fail "fresh-host disables TLS verification with curl -k/--insecure"
else
    pass "fresh-host never disables TLS verification"
fi
grep -q 'for port in 80 443; do' "$install_sh_leg" \
    && pass "install-sh-leg preflight checks host ports 80 and 443" \
    || fail "install-sh-leg preflight omits the TLS edge ports"
for marker in \
    'TLS-EDGE-CERT-STAT 644 root:root' \
    'TLS-EDGE-KEY-STAT 600 root:root' \
    'TLS-EDGE-CERT-CA-OK' \
    'TLS-EDGE-CERT-SAN-OK' \
    'WEBUI-ENV-OK' \
    'TLS-EDGE-HTTPS-UI-OK' \
    'TLS-EDGE-HSTS-OK' \
    'TLS-EDGE-COOKIE-SECURE-OK' \
    'TLS-EDGE-REDIRECT-OK' \
    'TLS-EDGE-NGINX-TLS-OK' \
    'TLS-EDGE-WSS-PROXY-OK'; do
    count="$(grep -cF -- "$marker" "$install_sh_leg" || true)"
    case "$marker" in
        TLS-EDGE-CERT-STAT*|TLS-EDGE-KEY-STAT*)
            # The in-container emitter uses stat -c '%a %U:%G'; the literal
            # expectation appears once on the host assertion side.
            [ "$count" -ge 1 ] ;;
        *)
            [ "$count" -ge 2 ] ;;
    esac \
        && pass "install-sh-leg emits and asserts ${marker}" \
        || fail "install-sh-leg TLS marker/assertion drifted: ${marker}"
done
installer="${REPO_ROOT}/scripts/install.sh"
quick_installer="${REPO_ROOT}/scripts/quick-install.sh"
for script in "$installer" "$quick_installer"; do
    name="$(basename "$script")"
    for needle in \
        'INSTALL_CHV_PLAINTEXT_HTTP="${INSTALL_CHV_PLAINTEXT_HTTP:-0}"' \
        'INSTALL_CHV_TLS_CERT="${INSTALL_CHV_TLS_CERT:-}"' \
        'INSTALL_CHV_TLS_KEY="${INSTALL_CHV_TLS_KEY:-}"' \
        'ensure_edge_cert() {' \
        'configure_webui_env() {' \
        'CHV_COOKIE_SECURE=1' \
        'rm -f "$env_file"'; do
        grep -Fq -- "$needle" "$script" \
            && pass "${name} implements ${needle}" \
            || fail "${name} lost TLS default/opt-out logic: ${needle}"
    done
    if grep -Eq 'curl[^\n]*(^|[[:space:]])(-k|--insecure)([[:space:]]|$)' "$script"; then
        fail "${name} disables TLS verification with curl -k/--insecure"
    else
        pass "${name} never disables TLS verification"
    fi
done
for needle in \
    'listen 443 ssl;' \
    'ssl_protocols TLSv1.2 TLSv1.3;' \
    'add_header Strict-Transport-Security "max-age=31536000" always;' \
    'return 301 https://$host$request_uri;' \
    'location ~ ^/ws/vms/[^/]+/[^/]+/console$ {' \
    'proxy_pass http://127.0.0.1:8080;' \
    'proxy_set_header Upgrade $http_upgrade;' \
    'proxy_set_header Connection $connection_upgrade;' \
    'proxy_read_timeout 3600s;' \
    'proxy_send_timeout 3600s;' \
    'chv-console-backends.conf' \
    'DEPRECATED' \
    'proxy_set_header X-Forwarded-Proto $scheme;'; do
    grep -Fq -- "$needle" "$installer" \
        && pass "install.sh nginx edge emits ${needle}" \
        || fail "install.sh nginx edge lost: ${needle}"
done
if grep -Fq 'proxy_pass http://127.0.0.1:8444' "$installer" \
    || grep -Fq 'proxy_pass http://$ws_backend;' "$installer" \
    || grep -Fq 'rewrite ^/ws/vms/' "$installer"; then
    fail "install.sh nginx edge still routes console directly to an agent/legacy map"
else
    pass "install.sh nginx edge routes /ws/vms/ unchanged to the BFF on 127.0.0.1:8080"
fi
grep -Fq 'http_bind="0.0.0.0:443"' "$quick_installer" \
    && pass "quick-install.sh default config binds [http_tls] on :443" \
    || fail "quick-install.sh default config no longer binds :443"
grep -Fq 'args+=(--cacert "$ca")' "$quick_installer" \
    && pass "quick-install.sh verifies its HTTPS bootstrap/health calls" \
    || fail "quick-install.sh HTTPS calls skip CA verification"
grep -q 'quick_config_has_http_tls' "$quick_installer" \
    && pass "quick-install.sh follows preserved config [http_tls] on reruns" \
    || fail "quick-install.sh ignores preserved plaintext/TLS config on reruns"
grep -Fq '443' "$fresh_workflow" \
    && grep -Eiq 'ports?.*(80/443|443)' "$fresh_workflow" \
    && pass "fresh-host workflow prerequisites document the :443 edge" \
    || fail "fresh-host workflow prerequisites omit :443"
for conf in "${REPO_ROOT}/packaging/nginx/chv-example.conf" \
    "${REPO_ROOT}/docs/examples/nginx/chv-ui.conf"; do
    name="${conf#"${REPO_ROOT}/"}"
    grep -Fq 'listen 443 ssl;' "$conf" \
        && grep -Fq 'ssl_certificate /etc/chv/certs/edge.crt;' "$conf" \
        && grep -Fq 'ssl_certificate_key /etc/chv/certs/edge.key;' "$conf" \
        && grep -Fq 'add_header Strict-Transport-Security "max-age=31536000" always;' "$conf" \
        && grep -Fq 'return 301 https://$host$request_uri;' "$conf" \
        && pass "${name} defaults to TLS :443 with :80 redirect and HSTS" \
        || fail "${name} still serves plaintext :80 by default"
    if ! grep -Eq '^[[:space:]]*map[[:space:]]+\$request_uri[[:space:]]+\$ws_backend[[:space:]]*\{' "$conf" \
        && grep -Fq 'location ~ ^/ws/vms/[^/]+/[^/]+/console$ {' "$conf" \
        && grep -Fq 'proxy_pass http://127.0.0.1:8080;' "$conf" \
        && ! grep -Fq 'proxy_pass http://127.0.0.1:8444' "$conf" \
        && ! grep -Fq 'rewrite ^/ws/vms/' "$conf" \
        && ! grep -Fq 'proxy_pass http://$ws_backend;' "$conf" \
        && grep -Fq 'proxy_set_header Upgrade $http_upgrade;' "$conf" \
        && grep -Fq 'proxy_set_header Connection $connection_upgrade;' "$conf"; then
        pass "${name} routes /ws/vms/ unchanged to the BFF (no agent map rewrite)"
    else
        fail "${name} lost the managed BFF console proxy contract"
    fi
    if grep -Fq 'proxy_pass http://127.0.0.1:8080;' "$conf" \
        && ! grep -Eq '^[[:space:]]*(root|try_files)[[:space:]]' "$conf" \
        && ! grep -Eq '^[[:space:]]*(proxy_hide_header|add_header)[[:space:]]+Content-Security-Policy' "$conf"; then
        pass "${name} is proxy-only (binary owns UI serving and CSP)"
    else
        fail "${name} serves static files or overrides Content-Security-Policy"
    fi
done
smoke_webui="${REPO_ROOT}/scripts/package/smoke-webui.sh"
for needle in \
    'EDGE_URL="https://127.0.0.1"' \
    '--cacert /etc/chv/certs/ca.crt' \
    'strict-transport-security' \
    'WEBUI_SMOKE_TLS_PORT' \
    'CSP_SCRIPT_SRC' \
    'webui-browser-smoke.mjs' \
    'WEBUI_SMOKE_URL='; do
    grep -Fq -- "$needle" "$smoke_webui" \
        && pass "smoke-webui.sh asserts TLS edge contract (${needle})" \
        || fail "smoke-webui.sh lost TLS edge assertion: ${needle}"
done
grep -Fq -- 'securitypolicyviolation' "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs" \
    && pass "webui-browser-smoke.mjs fails on CSP violations" \
    || fail "webui-browser-smoke.mjs lost the CSP-violation guard"
if grep -Fq -- 'new WebSocket(' "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs" \
    && grep -Fq -- '/ws/vms/' "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs" \
    && grep -Fq -- 'isConnectSrcViolation' "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs" \
    && grep -Fq -- 'console WebSocket connect-src CSP violations:' "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs" \
    && grep -Fq -- 'unexpectedly opened with an invalid ticket' "${REPO_ROOT}/scripts/package/webui-browser-smoke.mjs"; then
    pass "webui-browser-smoke.mjs probes same-origin console WSS under connect-src"
else
    fail "webui-browser-smoke.mjs lost the console WSS CSP probe"
fi
grep -Fq 'chv_session=.*; Secure' "$smoke_webui" \
    && pass "smoke-webui.sh asserts the Secure session cookie" \
    || fail "smoke-webui.sh no longer checks the Secure cookie attribute"

# Credential values must not travel in curl/container argv (#1055 review).
for secret_arg in \
    '--data-binary "{\"username\"' \
    '--data-binary "{\"current_password\"' \
    '--data-binary "{\"token\"' \
    '-d "{\"username\"' \
    '-d "{\"current_password\"' \
    '-d "{\"token\"' \
    '-H "Authorization: Bearer' \
    '-H "$auth_header"' \
    'htpasswd -nbBC 12 admin "$plaintext_pw"' \
    'htpasswd -nbBC 12 admin "${ADMIN_PASSWORD}"' \
    'pw = sys.argv[1].encode("utf-8")'; do
    if grep -RFq -- "$secret_arg" "$fresh" "$install_sh_leg" "$smoke_webui" "$installer" "$quick_installer"; then
        fail "credential still passed in curl argv pattern: ${secret_arg}"
    else
        pass "no credential argv pattern in touched scripts: ${secret_arg}"
    fi
done
for needle in \
    'make_auth_header_file() {' \
    '--data-binary @-' \
    '-H "@${auth_file}"' \
    '-H @-'; do
    grep -Fq -- "$needle" "$fresh" \
        && pass "fresh-host keeps credentials out of curl argv (${needle})" \
        || fail "fresh-host lost credential-safe curl form: ${needle}"
done
grep -Fq -- '--data-binary @-' "$install_sh_leg" \
    && pass "install-sh-leg pipes password body on stdin" \
    || fail "install-sh-leg lost stdin password body"
for needle in '--data-binary @-' '-H @-'; do
    grep -Fq -- "$needle" "$installer" \
        && pass "install.sh keeps credentials out of curl argv (${needle})" \
        || fail "install.sh lost credential-safe curl form: ${needle}"
done
grep -Fq -- '--data-binary @-' "$quick_installer" \
    && pass "quick-install.sh pipes bootstrap token body on stdin" \
    || fail "quick-install.sh lost stdin bootstrap token body"
for needle in \
    'edge_request_secret() {' \
    '--env-file "${ADMIN_ENV}"' \
    '--data-binary "@$body_file"' \
    '-H "@$hdr_file"'; do
    grep -Fq -- "$needle" "$smoke_webui" \
        && pass "smoke-webui.sh keeps secrets off process argv (${needle})" \
        || fail "smoke-webui.sh lost secret-safe request form: ${needle}"
done
if grep -Eq -- '-e[[:space:]]+"?CHV_SMOKE_ADMIN_PASSWORD' "$smoke_webui"; then
    fail "smoke-webui.sh passes the admin password via container argv"
else
    pass "smoke-webui.sh passes the admin password via --env-file"
fi
grep -Fq -- 'htpasswd -niBC 12 admin' "$installer" \
    && grep -Fq -- 'htpasswd -niBC 12 admin' "$quick_installer" \
    && grep -Fq -- 'htpasswd -niBC 12 admin' "${REPO_ROOT}/packaging/container/webui-smoke-entrypoint.sh" \
    && pass "password hashing reads seeds from stdin, not argv" \
    || fail "htpasswd still receives the seed password in argv"
grep -Fq -- '-CAserial "${ext_dir}/edge.srl" -CAcreateserial' "$quick_installer" \
    && pass "quick-install.sh edge signing uses a temporary CA serial file" \
    || fail "quick-install.sh can write /etc/chv/certs/ca.srl"
grep -Fq -- 'TLS trust CA:   ${CHV_CONFIG_DIR}/pki/cp-server-ca.crt' "$installer" \
    && pass "install.sh control-plane banner prints the role-specific trust CA" \
    || fail "install.sh control-plane banner lost the role trust CA"
grep -Fq -- '/etc/chv/pki/cp-server-ca.crt' "${REPO_ROOT}/docs/DEPLOYMENT.md" \
    && grep -Fq -- '/etc/chv/pki/cp-server-ca.crt' "${REPO_ROOT}/docs/install/troubleshooting.md" \
    && pass "role-specific control-plane trust CA is documented" \
    || fail "role install docs still imply /etc/chv/certs/ca.crt is the role trust CA"

# ---------------------------------------------------------------------------
# Release packaging: every nfpm package's binary must reach the Package job.
# ---------------------------------------------------------------------------
# The Package job runs `build-packages.sh --skip-build` on the
# `release-binaries` artifact, so a binary that nfpm packages but the Build
# job never uploads fails packaging outright (Release run 42018658104:
# chv-monitor-agent). Likewise upload-artifact drops mode bits, so the
# restore-permissions step must name that binary or it ships non-executable.
release_workflow="${REPO_ROOT}/.github/workflows/release.yml"
upload_block="$(awk '
    /name: release-binaries/ { capture = 1 }
    capture && /^      - name:/ && !/name: release-binaries/ { exit }
    capture { print }
' "$release_workflow")"
chmod_block="$(awk '
    /Restore binary executable permissions/ { capture = 1 }
    capture && /^      - name:/ && !/Restore binary executable permissions/ { exit }
    capture { print }
' "$release_workflow")"
[ -n "$upload_block" ] \
    && pass "release workflow declares the release-binaries upload list" \
    || fail "release workflow no longer uploads a release-binaries artifact"
[ -n "$chmod_block" ] \
    && pass "release workflow restores packaged binary mode bits" \
    || fail "release workflow no longer restores binary executable permissions"
for pkg_yaml in "${REPO_ROOT}"/packaging/nfpm/*.yaml; do
    [ -e "$pkg_yaml" ] || continue
    while IFS= read -r bin; do
        [ -n "$bin" ] || continue
        printf '%s\n' "$upload_block" | grep -q "target/release/${bin}\$" \
            && pass "release-binaries uploads packaged binary ${bin}" \
            || fail "release-binaries omits packaged binary ${bin} (packaging will fail)"
        printf '%s\n' "$chmod_block" | grep -q "target/release/${bin}" \
            && pass "release workflow restores mode bits on ${bin}" \
            || fail "release workflow leaves ${bin} non-executable in packages"
    done < <(sed -n 's|^[[:space:]]*-[[:space:]]*src:[[:space:]]*target/release/\([^[:space:]]*\)$|\1|p' "$pkg_yaml")
done

# ---------------------------------------------------------------------------
# Release assets: GitHub sanitizes filenames, so package files must be
# emitted with the same name the release page will serve. GitHub replaces
# characters outside [A-Za-z0-9._-] with '.', which turned a published
# `~rc.1` package into `.rc.1` while SHA256SUMS and the quick installer
# still named the `~` form (run 42023294265).
# ---------------------------------------------------------------------------
build_packages="${REPO_ROOT}/scripts/build-packages.sh"
check_package_files="${REPO_ROOT}/scripts/package/check-package-files.sh"
grep -q 'safe_asset_name' "$build_packages" \
    && pass "build-packages.sh derives a GitHub-safe asset filename" \
    || fail "build-packages.sh emits filenames GitHub will rewrite"
grep -q "tr -c 'A-Za-z0-9._-'" "$build_packages" \
    && pass "build-packages.sh uses GitHub's character-replacement rule" \
    || fail "build-packages.sh sanitization does not match GitHub's rule"
grep -q 'ASSET_VERSION' "$check_package_files" \
    && pass "check-package-files.sh validates the published asset name" \
    || fail "check-package-files.sh validates a filename the release never serves"
smoke_webui="${REPO_ROOT}/scripts/package/smoke-webui.sh"
grep -q 'asset_version' "$smoke_webui" \
    && pass "smoke-webui.sh selects the published asset name" \
    || fail "smoke-webui.sh selects a '~' filename the build no longer emits"
grep -q "tr -c 'A-Za-z0-9._-'" "$smoke_webui" \
    && pass "smoke-webui.sh applies GitHub's filename sanitization" \
    || fail "smoke-webui.sh filename sanitization drifted from GitHub's rule"

# The lifecycle upgrade test installs a synthetic 0.0.1 build. The workflows
# copy it to dist/packages-old and then rebuild the real version into the same
# dist/packages directory; without a clean in between, the 0.0.1 probe
# packages were published as release assets and listed in SHA256SUMS
# (observed on v0.3.0 and v0.4.0-rc.1).
for wf in "$release_workflow" "${REPO_ROOT}/.github/workflows/package-nightly.yml"; do
    wf_name="$(basename "$wf")"
    ordered_clean="$(awk '
        /cp dist\/packages\/\* dist\/packages-old\// { copied = NR }
        /rm -rf dist\/packages[[:space:]]*$/ && !/packages-old/ { cleaned = NR }
        END { if (copied && cleaned && cleaned > copied) print "ok" }
    ' "$wf")"
    [ "$ordered_clean" = "ok" ] \
        && pass "${wf_name} removes 0.0.1 probe packages before the real build" \
        || fail "${wf_name} would publish the 0.0.1 lifecycle probe packages"
    grep -q 'Refusing to publish package' "$wf" \
        && pass "${wf_name} fails closed on a foreign staged package version" \
        || fail "${wf_name} has no runtime guard against publishing a foreign version"
    # version.sh prints a trailing newline; piping it straight into tr -c
    # turns that newline into a trailing '.', which makes every package look
    # foreign. Strip first via command substitution, then sanitize.
    grep -q 'RAW_VERSION="$(./scripts/version.sh --deb)"' "$wf" \
        && pass "${wf_name} strips the version newline before sanitizing" \
        || fail "${wf_name} sanitizes a newline-terminated version"
    if grep -q 'version.sh --deb | tr -c' "$wf"; then
        fail "${wf_name} pipes a newline into the asset-version sanitizer"
    else
        pass "${wf_name} does not pipe a newline into the asset-version sanitizer"
    fi
    grep -Fq 'case "$base" in' "$wf" \
        && grep -Fq '*-"${ASSET_VERSION}"-*.rpm' "$wf" \
        && pass "${wf_name} matches the staged version with delimiters" \
        || fail "${wf_name} accepts a package version by prefix (rc.1 vs rc.10)"
done

nightly_workflow="${REPO_ROOT}/.github/workflows/package-nightly.yml"
grep -Fq 'ASSET_VERSION_DEB=' "$nightly_workflow" \
    && grep -Fq 'chv-controlplane_${ASSET_VERSION_DEB}_amd64.deb' "$nightly_workflow" \
    && grep -Fq 'chv-controlplane-${ASSET_VERSION_RPM}-1.x86_64.rpm' "$nightly_workflow" \
    && pass "nightly install notes use the published asset names" \
    || fail "nightly install notes name '~' assets the release never serves"

# Release-note install snippets must name the published (sanitized) asset,
# not the internal '~' version GitHub rewrites.
if grep -q 'pkg_version }}_amd64.deb\|pkg_version }}-1.x86_64.rpm' "$release_workflow"; then
    fail "release notes publish an install command for a '~' asset name"
else
    pass "release notes use the published asset version in install commands"
fi
grep -q 'ASSET_VERSION=' "$release_workflow" \
    && pass "release workflow derives the asset version for release notes" \
    || fail "release workflow has no asset-version derivation for release notes"

quick_deb_assets="$(source_path="$quick_installer" bash -c '
    set +u
    # shellcheck disable=SC1090
    source "$source_path" >/dev/null 2>&1
    PKG_KIND=deb
    DEB_ARCH=amd64
    ASSET_VERSION="$(package_asset_version "0.4.0~rc.1")"
    expected_assets
' 2>&1)"
printf '%s\n' "$quick_deb_assets" | grep -qxF 'chv-controlplane_0.4.0.rc.1_amd64.deb' \
    && pass "quick installer looks for the published (dot) RC asset name" \
    || fail "quick installer looks for an RC asset name GitHub never serves"
if printf '%s\n' "$quick_deb_assets" | grep -q '~'; then
    fail "quick installer still expects a literal '~' release asset"
else
    pass "quick installer no longer constructs a '~' release asset name"
fi
[ "$(source_path="$quick_installer" bash -c '
    set +u
    # shellcheck disable=SC1090
    source "$source_path" >/dev/null 2>&1
    package_asset_version "0.4.0~rc.1"
' 2>/dev/null)" = "0.4.0.rc.1" ] \
    && pass "package_asset_version maps 0.4.0~rc.1 to the published 0.4.0.rc.1" \
    || fail "package_asset_version does not match GitHub's filename sanitization"

# ---------------------------------------------------------------------------
# nwd durable-journal isolation (run 46392935101)
# ---------------------------------------------------------------------------
# A full lane failed m4.4 with 30 routes for 10.200.0.0/24: every deployment
# replayed nwd's host-global journal, so prior networks' bridges outranked the
# current one and every host→guest ping looked like a policy failure. Keep the
# sweep, the per-deployment teardown, and the fatal precondition in place.
nightly="${QUAL}/nightly-run.sh"
grep -q 'nwd_state_clear' "$nightly" \
    && pass "nightly sweep clears stale nwd durable journals" \
    || fail "nightly sweep no longer clears nwd durable journals"
grep -q 'route survived the sweep' "$nightly" \
    && pass "nightly sweep fails closed on a surviving qualification route" \
    || fail "nightly sweep does not fail closed on a surviving qualification route"
grep -q 'QUAL_NETWORK_CIDR:-10.200.0.0/24' "$nightly" \
    && pass "nightly sweep checks the configured qualification CIDR, not a hardcoded one" \
    || fail "nightly sweep ignores QUAL_NETWORK_CIDR overrides"
grep -q 'nwd_state_is_empty' "$nightly" \
    && pass "nightly sweep verifies the journal dirs are empty" \
    || fail "nightly sweep does not verify the journal dirs are empty"
grep -q 'nwd_netns_list' "$nightly" \
    && pass "nightly sweep removes stale CHV network namespaces" \
    || fail "nightly sweep leaves stale CHV network namespaces behind"
grep -q 'stale CHV network namespaces survived' "$nightly" \
    && pass "nightly sweep fails closed on residual CHV namespaces" \
    || fail "nightly sweep does not fail closed on residual CHV namespaces"

grep -q 'nwd_state_snapshot' "$deploy" \
    && pass "deploy.sh snapshots nwd durable state before starting nwd" \
    || fail "deploy.sh does not snapshot nwd durable state"
grep -q 'nwd_state_remove_new' "$deploy" \
    && pass "deploy.sh teardown removes only its own nwd journals" \
    || fail "deploy.sh teardown leaves nwd journals behind"
grep -q 'nwd durable state under' "$deploy" \
    && pass "deploy.sh refuses a dirty nwd journal before starting nwd" \
    || fail "deploy.sh starts nwd on a dirty journal"
# #1035: the `users` table exists before the CP gRPC listener accepts. The
# agent must not start (and burn its enrollment attempt) until 127.0.0.1:8443
# is listening, after both the first CP start and the seeded restart.
if awk '
    /^cp_grpc_listener_ready\(\)/ { definition = NR }
    /control-plane gRPC listener up on 127\.0\.0\.1:8443 \(first pass\)/ { first_wait = NR }
    /control-plane gRPC listener up on 127\.0\.0\.1:8443 after seeding/ { seeded_wait = NR }
    /starting chv-agent/ { agent_start = NR }
    END {
        exit !(definition && first_wait && seeded_wait && agent_start \
            && definition < first_wait && first_wait < seeded_wait \
            && seeded_wait < agent_start)
    }
' "$deploy"; then
    pass "deploy.sh waits for the CP gRPC listener before starting the agent"
else
    fail "deploy.sh can start the agent before the CP gRPC listener accepts"
fi
if grep -qF 'ss -ltnpH' "$deploy" \
    && grep -qF 'pid="$CP_PID"' "$deploy" \
    && ! grep -qF '/dev/tcp/127.0.0.1/8443' "$deploy"; then
    pass "deploy.sh binds the listener gate to the CP PID, not a foreign listener"
else
    fail "deploy.sh listener gate can pass on a foreign process (or probes with /dev/tcp)"
fi
grep -q 'nwd_netns_remove_new' "$deploy" \
    && pass "deploy.sh teardown removes only its own CHV network namespaces" \
    || fail "deploy.sh teardown leaves CHV network namespaces behind"
grep -q 'no new CHV network namespaces remain' "$deploy" \
    && pass "deploy.sh asserts no new CHV namespaces survive teardown" \
    || fail "deploy.sh never checks for leaked CHV namespaces"

grep -q 'invalid runner state: .* host routes' "${QUAL}/m4.4-network.sh" \
    && pass "m4.4 aborts on an ambiguous qualification route (no false policy failures)" \
    || fail "m4.4 keeps running after a duplicate qualification route"

# The helper list must track the candidate's hardcoded durable-state dirs. If a
# future nwd stores a new journal root, a silent miss would recreate the exact
# cross-deployment replay this fix exists to prevent. Scan every source file,
# not a hand-picked list, so a new store file cannot hide.
declared_dirs="$(grep -rho '/var/lib/chv/nwd/[a-z_]*' \
    "${REPO_ROOT}/crates/chv-nwd-core/src" \
    "${REPO_ROOT}/crates/chv-config/src" 2>/dev/null \
    | sed 's|.*/||' | sort -u | tr '\n' ' ')"
lib_dirs="$(
    {
        sed -n 's/^NWD_STATE_SUBDIRS="\(.*\)"$/\1/p' "${QUAL}/lib.sh"
        sed -n 's/^NWD_STATE_EXCLUDED_SUBDIRS="\(.*\)"$/\1/p' "${QUAL}/lib.sh"
    } | tr ' ' '\n' | sort -u | tr '\n' ' '
)"
if [ -n "$declared_dirs" ] && [ "$declared_dirs" = "$lib_dirs" ]; then
    pass "lib.sh journal subdirs + documented exclusions match nwd's durable-state roots"
else
    fail "lib.sh journal dirs ('${lib_dirs}') drifted from nwd's state roots ('${declared_dirs}')"
fi
grep -q '^NWD_STATE_ROOT="${CHV_NWD_STATE_ROOT:-/var/lib/chv/nwd}"$' "${QUAL}/lib.sh" \
    && pass "lib.sh journal root defaults to the candidate's /var/lib/chv/nwd" \
    || fail "lib.sh journal root no longer defaults to the candidate's state root"

# Functional test of the shared helpers: snapshot/remove-new must be scoped,
# or teardown could delete a real install's journals.
journal_tmp="$(mktemp -d)"
(
    export CHV_NWD_STATE_ROOT="${journal_tmp}/nwd"
    # shellcheck disable=SC1090
    source "${QUAL}/lib.sh"
    mkdir -p "${CHV_NWD_STATE_ROOT}/topologies" "${CHV_NWD_STATE_ROOT}/dhcp"
    : > "${CHV_NWD_STATE_ROOT}/topologies/foreign.pb"
    : > "${CHV_NWD_STATE_ROOT}/dhcp/foreign.hosts"
    nwd_state_snapshot "${journal_tmp}/before" || exit 1
    nwd_state_is_empty && exit 1
    : > "${CHV_NWD_STATE_ROOT}/topologies/ours.pb"
    [ "$(nwd_state_new_entries "${journal_tmp}/before")" = "topologies/ours.pb " ] || exit 1
    nwd_state_remove_new "${journal_tmp}/before" || exit 1
    [ -f "${CHV_NWD_STATE_ROOT}/topologies/foreign.pb" ] || exit 1
    [ ! -e "${CHV_NWD_STATE_ROOT}/topologies/ours.pb" ] || exit 1
    [ "$(nwd_state_new_entries "${journal_tmp}/before")" = "" ] || exit 1
    nwd_state_clear || exit 1
    nwd_state_is_empty || exit 1
)
if [ "$?" -eq 0 ]; then
    pass "nwd journal helpers isolate new entries and preserve pre-existing state"
else
    fail "nwd journal helpers are not deployment-scoped"
fi
rm -rf "$journal_tmp"

# Dangling symlinks count as entries for is_empty (ls -A) but are skipped by
# `[ -e ]`; the helpers must still enumerate and clear them or the fail-closed
# sweep can never empty the root.
link_tmp="$(mktemp -d)"
(
    export CHV_NWD_STATE_ROOT="${link_tmp}/nwd"
    # shellcheck disable=SC1090
    source "${QUAL}/lib.sh"
    mkdir -p "${CHV_NWD_STATE_ROOT}/topologies"
    ln -s /nonexistent "${CHV_NWD_STATE_ROOT}/topologies/dangling.pb"
    nwd_state_snapshot "${link_tmp}/before" || exit 1
    [ "$(nwd_state_new_entries "${link_tmp}/before")" = "" ] || exit 1
    nwd_state_remove_new "${link_tmp}/before" || exit 1
    [ -L "${CHV_NWD_STATE_ROOT}/topologies/dangling.pb" ] || exit 1
    nwd_state_clear || exit 1
    nwd_state_is_empty || exit 1
)
if [ "$?" -eq 0 ]; then
    pass "nwd journal helpers handle dangling symlinks without deadlocking the sweep"
else
    fail "a dangling symlink can permanently block the fail-closed journal sweep"
fi
rm -rf "$link_tmp"

# Hidden entries are invisible to a `*` glob but visible to `ls -A`; if
# enumeration and clearing disagree, the fail-closed sweep can never empty the
# root. Snapshot/new/remove/clear must all agree on dotfiles.
hidden_tmp="$(mktemp -d)"
(
    export CHV_NWD_STATE_ROOT="${hidden_tmp}/nwd"
    # shellcheck disable=SC1090
    source "${QUAL}/lib.sh"
    mkdir -p "${CHV_NWD_STATE_ROOT}/topologies"
    printf 'pre-existing\n' > "${CHV_NWD_STATE_ROOT}/topologies/.keep"
    nwd_state_snapshot "${hidden_tmp}/before" || exit 1
    [ "$(nwd_state_new_entries "${hidden_tmp}/before")" = "" ] || exit 1
    nwd_state_remove_new "${hidden_tmp}/before" || exit 1
    [ -f "${CHV_NWD_STATE_ROOT}/topologies/.keep" ] || exit 1
    printf 'new\n' > "${CHV_NWD_STATE_ROOT}/topologies/.new"
    [ "$(nwd_state_new_entries "${hidden_tmp}/before")" = "topologies/.new " ] || exit 1
    nwd_state_remove_new "${hidden_tmp}/before" || exit 1
    [ ! -e "${CHV_NWD_STATE_ROOT}/topologies/.new" ] || exit 1
    [ -f "${CHV_NWD_STATE_ROOT}/topologies/.keep" ] || exit 1
    nwd_state_clear || exit 1
    nwd_state_is_empty || exit 1
)
if [ "$?" -eq 0 ]; then
    pass "nwd journal helpers enumerate and clear hidden entries"
else
    fail "a hidden nwd journal entry can permanently block the fail-closed sweep"
fi
rm -rf "$hidden_tmp"

# Functional test of the namespace helpers with a fake `ip`: only CHV-owned
# names are selected, and remove-new never touches a pre-existing namespace.
netns_tmp="$(mktemp -d)"
mkdir -p "${netns_tmp}/bin"
cat > "${netns_tmp}/bin/ip" <<'FAKE_IP'
#!/usr/bin/env bash
if [ "$1 $2" = "netns list" ]; then
    printf 'ns-31cdf066fe1cc0cb7d9807d66446f51e\nns-default\nns-notours\nlo\n'
    exit 0
fi
if [ "$1 $2" = "netns del" ]; then
    printf '%s\n' "$3" >> "${FAKE_NETNS_LOG:?}"
    exit 0
fi
exit 1
FAKE_IP
chmod +x "${netns_tmp}/bin/ip"
(
    export PATH="${netns_tmp}/bin:${PATH}"
    export FAKE_NETNS_LOG="${netns_tmp}/deleted.log"
    # shellcheck disable=SC1090
    source "${QUAL}/lib.sh"
    [ "$(nwd_netns_list | tr '\n' ' ')" = "ns-31cdf066fe1cc0cb7d9807d66446f51e ns-default " ] || exit 1
    printf 'ns-default\n' > "${netns_tmp}/before"
    [ "$(nwd_netns_new "${netns_tmp}/before")" = "ns-31cdf066fe1cc0cb7d9807d66446f51e" ] || exit 1
    nwd_netns_remove_new "${netns_tmp}/before" || exit 1
    [ "$(cat "${FAKE_NETNS_LOG}")" = "ns-31cdf066fe1cc0cb7d9807d66446f51e" ] || exit 1
)
if [ "$?" -eq 0 ]; then
    pass "nwd namespace helpers select CHV names and spare pre-existing namespaces"
else
    fail "nwd namespace helpers are not scoped to CHV-owned new namespaces"
fi
rm -rf "$netns_tmp"

# ---------------------------------------------------------------------------
# Enrollment bootstrap identity (#895)
# ---------------------------------------------------------------------------
# EnrollNode binds the inventory's asserted node_id to the mTLS peer. The
# shipped bootstrap credential must therefore carry CN/SAN = that node id;
# a shared CN=chv-agent or CN=qual-enroll makes every fresh install and the
# nightly prelude fail closed. Enrollment also publishes the issued identity
# under runtime_dir/identity/<generation>/, so the harness must resolve the
# client cert through agent-cache.json instead of waiting on the flat
# runtime_dir/agent.crt legacy fallback.
grep -qF -- '-subj "/O=CHV Qualification/CN=${NODE_ID}"' "$deploy" \
    && pass "deploy.sh mints the enrollment client cert for the asserted node id" \
    || fail "deploy.sh enrollment client cert is not CN=\${NODE_ID}"
grep -qF -- 'subjectAltName = DNS:${NODE_ID}' "$deploy" \
    && pass "deploy.sh enrollment client cert carries DNS:\${NODE_ID}" \
    || fail "deploy.sh enrollment client cert lost the node-id subjectAltName"
if grep -qF -- 'test -s "${agent_dir}/agent.crt"' "$deploy"; then
    fail "deploy.sh waits on the flat legacy agent.crt instead of the published generation"
else
    pass "deploy.sh no longer waits on the flat legacy agent.crt"
fi
grep -qF 'agent-cache.json' "$deploy" \
    && grep -qF 'certificate_path' "$deploy" \
    && pass "deploy.sh resolves the issued client cert through agent-cache.json" \
    || fail "deploy.sh cannot resolve certificate_path from agent-cache.json"

INSTALL="${REPO_ROOT}/scripts/install.sh"
QUICK="${REPO_ROOT}/scripts/quick-install.sh"
for script in "$INSTALL" "$QUICK"; do
    name="$(basename "$script")"
    grep -qF -- '-subj "/O=CHV/CN=${CHV_NODE_ID}"' "$script" \
        && pass "${name} mints agent-client with CN = the resolved node id" \
        || fail "${name} agent-client cert is not CN=\${CHV_NODE_ID}"
    grep -qF -- 'subjectAltName=DNS:%s' "$script" \
        && grep -qF -- '"$CHV_NODE_ID"' "$script" \
        && pass "${name} agent-client cert carries DNS:\${CHV_NODE_ID}" \
        || fail "${name} agent-client cert lost the node-id subjectAltName"
    if grep -qF -- '-subj "/O=CHV/CN=chv-agent"' "$script"; then
        fail "${name} still mints the shared CN=chv-agent bootstrap identity"
    else
        pass "${name} no longer mints the shared CN=chv-agent identity"
    fi
    grep -q '^resolve_node_id()' "$script" \
        && pass "${name} provides resolve_node_id" \
        || fail "${name} lost resolve_node_id"
    grep -q '^valid_node_id()' "$script" \
        && pass "${name} validates the node id before embedding it in a cert" \
        || fail "${name} lost node-id validation"
    grep -qF 'if ! agent_client_cert_pair_reusable' "$script" \
        && pass "${name} reuses a bootstrap pair only through the pair predicate" \
        || fail "${name} still reuses a bootstrap pair from the key/subject alone"
    resolve_line="$(awk '/^main\(\) \{/{in_main=1} in_main && /^[[:space:]]*resolve_node_id$/{print NR; exit}' "$script")"
    generate_line="$(awk '/^main\(\) \{/{in_main=1} in_main && /^[[:space:]]*generate_certs$/{print NR; exit}' "$script")"
    if [ -n "$resolve_line" ] && [ -n "$generate_line" ] && [ "$resolve_line" -lt "$generate_line" ]; then
        pass "${name} resolves the node id before cert minting"
    else
        fail "${name} does not resolve the node id before generate_certs"
    fi
done

# --test-dir reuse must not satisfy the enrollment wait with a previous run's
# certificate. The generation name embeds the mint time, so the harness can
# bind evidence to this run without weakening the hard wait.
grep -qF -- '--reuse-test-dir' "$deploy" \
    && pass "deploy.sh exposes an explicit --reuse-test-dir opt-in" \
    || fail "deploy.sh cannot reuse a test dir explicitly"
grep -qF 'test directory ${TEST_DIR} is not empty' "$deploy" \
    && pass "deploy.sh refuses a non-empty --test-dir by default" \
    || fail "deploy.sh can reuse stale state without an explicit opt-in"
grep -qF 'RUN_START_MS' "$deploy" \
    && grep -qF '[ "$generation_ms" -ge "$RUN_START_MS" ]' "$deploy" \
    && pass "deploy.sh rejects enrollment generations older than this run" \
    || fail "deploy.sh can accept a previous run's enrollment generation"
grep -qF 'enrollment_complete' "$deploy" \
    && grep -qF 'cached_node_id' "$deploy" \
    && pass "deploy.sh checks enrollment_complete and the cached node id" \
    || fail "deploy.sh accepts a partial or foreign enrollment cache"
grep -qF 'must not be a symlink' "$deploy" \
    && pass "deploy.sh refuses a symlinked --test-dir before writing or cleaning" \
    || fail "deploy.sh can follow a symlinked --test-dir"

# sudo closes inherited descriptors >=3, so `-extfile <(...)` can hand openssl
# an unreadable /dev/fd path. Both installers must write a real extfile.
if grep -nE '^[^#]*-extfile <\(' "${REPO_ROOT}/scripts/install.sh" "${REPO_ROOT}/scripts/quick-install.sh"; then
    fail "an installer still passes a process substitution to openssl -extfile"
else
    pass "installers use real certificate extension files (sudo-safe)"
fi

# Execute the real reuse predicates from both installers against generated
# certificates (CN-only, wrong first SAN, multi-SAN, key/CA/validity).
bootstrap_cert_test="${REPO_ROOT}/tests/scripts/bootstrap-cert-identity.sh"
if [ ! -x "$bootstrap_cert_test" ]; then
    fail "bootstrap certificate identity test is missing or not executable"
elif bootstrap_out="$("$bootstrap_cert_test" 2>&1)"; then
    pass "installer bootstrap-cert identity/reuse predicates reject impostors"
else
    fail "installer bootstrap-cert identity/reuse predicates are unsafe"
    printf '%s\n' "$bootstrap_out" >&2
fi

# ---------------------------------------------------------------------------
# Firmware pin: the real-KVM lane must test the shipped UEFI firmware (#1002)
# ---------------------------------------------------------------------------
# env-preflight.sh used to cache and install rust-hypervisor-firmware 0.5.0,
# overwriting the installer's pin with the 134536-byte artifact that reports
# Running without booting the stock cloud image. Pin the edk2 UEFI artifact
# and require the size/digest gates so the lane cannot silently regress.
preflight="${QUAL}/env-preflight.sh"

# The VMM itself is root code execution: never install/execute it from the
# chv-writable qual tree. Pin the static digest and require a root-only temp as
# the source for root-owned /usr/bin/cloud-hypervisor.
grep -q '^CHV_STATIC_SHA256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"$' "$preflight" \
    && pass "env-preflight pins the cloud-hypervisor v53.0 static digest" \
    || fail "env-preflight no longer pins the cloud-hypervisor static digest"
grep -q '^qual_install_cloud_hypervisor()' "$preflight" \
    && pass "env-preflight defines a verified cloud-hypervisor installer" \
    || fail "env-preflight has no verified cloud-hypervisor installer"
grep -qF 'tmp="$(mktemp /tmp/chv-qual-ch.XXXXXXXX)"' "$preflight" \
    && grep -qF 'install -m 0755 "$tmp" /usr/bin/cloud-hypervisor' "$preflight" \
    && pass "env-preflight installs cloud-hypervisor from a root-only temp" \
    || fail "env-preflight does not install cloud-hypervisor from a root-only temp"
grep -qF 'cloud-hypervisor ${CHV_VERSION} digest mismatch: expected ${CHV_STATIC_SHA256}' "$preflight" \
    && grep -qF 'sha256_of "$tmp"' "$preflight" \
    && pass "env-preflight verifies the cloud-hypervisor digest before installing" \
    || fail "env-preflight can install an unverified cloud-hypervisor"
if grep -qF '${CHV_QUAL_ROOT}/bin/cloud-hypervisor' "$preflight"; then
    fail "env-preflight still uses the chv-writable cache as a cloud-hypervisor source"
else
    pass "env-preflight never uses the chv-writable cache as a cloud-hypervisor source"
fi
if grep -qE 'install -m 0[0-9]+ "?[^ ]*CHV_QUAL_ROOT[^ ]*cloud-hypervisor' "$preflight"; then
    fail "env-preflight still copies cloud-hypervisor from the chv-writable tree"
else
    pass "env-preflight does not copy cloud-hypervisor from the chv-writable tree"
fi

# Behavioural check: the cloud-hypervisor installer must feed /usr/bin from the
# root-only temp and remove the temp, and must refuse a wrong digest.
chv_install_fn="$(sed -n '/^qual_install_cloud_hypervisor()/,/^}/p' "$preflight")"
if [ -z "$chv_install_fn" ]; then
    fail "could not extract qual_install_cloud_hypervisor()"
else
    chv_case="$(mktemp -d)"
    set +e
    chv_out="$(CHV_CASE="${chv_case}" bash -c '
        set -euo pipefail
        CHV_URL="https://example.invalid/cloud-hypervisor-static"
        CHV_VERSION="v53.0"
        CHV_STATIC_SHA256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"
        qual_info() { :; }
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        mktemp() { printf "%s\n" "${CHV_CASE}/chv.tmp"; : > "${CHV_CASE}/chv.tmp"; }
        curl() {
            local out=""
            while [ "$#" -gt 0 ]; do
                case "$1" in
                    -o) out="$2"; shift 2 ;;
                    *) shift ;;
                esac
            done
            printf "binary\n" > "$out"
        }
        sha256_of() { printf "%s\n" "${CHV_STATIC_SHA256}"; }
        install() { printf "%s\n" "$*" > "${CHV_CASE}/install.args"; }
        eval "$1"
        qual_install_cloud_hypervisor
        [ ! -e "${CHV_CASE}/chv.tmp" ] || { echo "temp leaked" >&2; exit 9; }
    ' _ "$chv_install_fn" 2>&1)"
    chv_rc=$?
    set -e
    [ "$chv_rc" -eq 0 ] \
        && pass "qual_install_cloud_hypervisor installs from the root temp and removes it" \
        || fail "qual_install_cloud_hypervisor failed: ${chv_out}"
    grep -qF -- '-m 0755 ' "${chv_case}/install.args" 2>/dev/null \
        && grep -qF "/usr/bin/cloud-hypervisor" "${chv_case}/install.args" 2>/dev/null \
        && grep -qF "${chv_case}/chv.tmp" "${chv_case}/install.args" 2>/dev/null \
        && pass "qual_install_cloud_hypervisor installs the root temp to /usr/bin" \
        || fail "qual_install_cloud_hypervisor did not install the root temp"

    set +e
    chv_bad_out="$(CHV_CASE="${chv_case}" bash -c '
        set -euo pipefail
        CHV_URL="https://example.invalid/cloud-hypervisor-static"
        CHV_VERSION="v53.0"
        CHV_STATIC_SHA256="448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc"
        qual_info() { :; }
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        mktemp() { printf "%s\n" "${CHV_CASE}/chv-bad.tmp"; : > "${CHV_CASE}/chv-bad.tmp"; }
        curl() {
            local out=""
            while [ "$#" -gt 0 ]; do
                case "$1" in
                    -o) out="$2"; shift 2 ;;
                    *) shift ;;
                esac
            done
            printf "binary\n" > "$out"
        }
        sha256_of() { printf "%s\n" "0000000000000000000000000000000000000000000000000000000000000000"; }
        install() { printf "%s\n" "$*" > "${CHV_CASE}/bad-install.args"; }
        eval "$1"
        qual_install_cloud_hypervisor
    ' _ "$chv_install_fn" 2>&1)"
    chv_bad_rc=$?
    set -e
    [ "$chv_bad_rc" -ne 0 ] \
        && pass "qual_install_cloud_hypervisor refuses a wrong digest" \
        || fail "qual_install_cloud_hypervisor accepted a wrong digest: ${chv_bad_out}"
    [ ! -e "${chv_case}/chv-bad.tmp" ] \
        && pass "qual_install_cloud_hypervisor removes the temp on digest failure" \
        || fail "qual_install_cloud_hypervisor leaked the temp on digest failure"
    [ ! -e "${chv_case}/bad-install.args" ] \
        && pass "qual_install_cloud_hypervisor installs nothing on digest failure" \
        || fail "qual_install_cloud_hypervisor installed a wrong-digest binary"
    rm -rf -- "$chv_case"
fi

grep -q '^FW_RELEASE="ch-97eeb7b09"$' "$preflight" \
    && pass "env-preflight pins the Cloud Hypervisor edk2 release" \
    || fail "env-preflight no longer pins ch-97eeb7b09"
grep -q '^FW_ASSET="CLOUDHV.fd"$' "$preflight" \
    && pass "env-preflight pins the x86_64 CLOUDHV.fd asset" \
    || fail "env-preflight no longer pins CLOUDHV.fd"
grep -q '^FW_SIZE=4194304$' "$preflight" \
    && pass "env-preflight pins the 4194304-byte firmware size" \
    || fail "env-preflight no longer pins the firmware size"
grep -q '^FW_SHA256="dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624"$' "$preflight" \
    && pass "env-preflight pins the edk2 firmware sha256" \
    || fail "env-preflight no longer pins the edk2 firmware sha256"
grep -qF 'https://github.com/cloud-hypervisor/edk2/releases/download/${FW_RELEASE}/${FW_ASSET}' "$preflight" \
    && pass "env-preflight downloads from the Cloud Hypervisor edk2 release" \
    || fail "env-preflight firmware URL is not the Cloud Hypervisor edk2 release"
if grep -q 'rust-hypervisor-firmware/releases' "$preflight"; then
    fail "env-preflight still downloads the legacy rust-hypervisor-firmware"
else
    pass "env-preflight no longer downloads rust-hypervisor-firmware"
fi
if grep -q '4a0a1e97' "$preflight"; then
    fail "env-preflight still asserts the stale M2.5 firmware digest prefix"
else
    pass "env-preflight dropped the stale M2.5 firmware digest assertion"
fi
grep -q '^qual_stage_cached_firmware()' "$preflight" \
    && pass "env-preflight re-verifies an existing firmware cache" \
    || fail "env-preflight lacks the idempotent firmware match check"
grep -q '^qual_reset_fw_tmp()' "$preflight" \
    && grep -qF 'truncate -s 0 -- "$dest"' "$preflight" \
    && pass "env-preflight truncates the cached-firmware temp in place" \
    || fail "env-preflight has no in-place reset for the cached-firmware temp"
if sed -n '/^qual_stage_cached_firmware()/,/^}/p' "$preflight" \
    | grep -qF 'rm -f -- "$dest"'; then
    fail "env-preflight unlinks the mktemp inode instead of preserving its 0600 mode"
else
    pass "env-preflight never unlinks the mktemp inode on a cache failure"
fi
grep -q 'firmware size mismatch' "$preflight" \
    && grep -q 'firmware digest mismatch' "$preflight" \
    && pass "env-preflight fails closed on firmware size/digest mismatch" \
    || fail "env-preflight can accept an unverified firmware download"
if grep -qE 'got \$\{FW_BYTES\}|got \$\{FW_SHA\}' "$preflight"; then
    fail "env-preflight prints cache-derived size/digest values in mismatch messages"
else
    pass "env-preflight mismatch messages print expected values only"
fi
grep -q '^qual_atomic_install()' "$preflight" \
    && pass "env-preflight defines an exclusive-descriptor firmware writer" \
    || fail "env-preflight lacks the safe exclusive firmware writer"
grep -qF 'FW_TMP="$(mktemp /tmp/chv-qual-fw.XXXXXXXX)"' "$preflight" \
    && grep -qF 'trap '\''rm -f -- "${FW_TMP:-}"; [ -z "${GUEST_TMP_DIR:-}" ] || rm -rf -- "${GUEST_TMP_DIR}"'\'' EXIT' "$preflight" \
    && pass "env-preflight stages firmware in a root-only temp removed on exit" \
    || fail "env-preflight has no root-only firmware source temp"
if grep -oE '\$\(mktemp[^)]*\)' "$preflight" | grep -vE '\$\(mktemp .*/tmp/' | grep -q .; then
    fail "env-preflight uses a TMPDIR-dependent mktemp without an explicit /tmp template"
else
    pass "env-preflight uses explicit /tmp mktemp templates only"
fi
grep -qF 'timeout "${QUAL_FW_OPEN_TIMEOUT:-10}" bash -c' "$preflight" \
    && grep -qF 'head -c "$2" "/proc/self/fd/$fd"' "$preflight" \
    && pass "env-preflight opens and reads the cache in a timeout-bounded child" \
    || fail "env-preflight can block root on a racing FIFO cache"
if grep -qF 'cat -- "$FW_PATH" > "$FW_TMP"' "$preflight" \
    || grep -qF 'sha256_of "$FW_PATH"' "$preflight"; then
    fail "env-preflight reopens the chv-writable cache pathname after the check"
else
    pass "env-preflight never reopens the chv-writable cache pathname after the check"
fi
grep -qF 'qual_atomic_install "$FW_TMP" "$FW_PATH" 0 "$FW_SIZE" "$FW_SHA256"' "$preflight" \
    && grep -qF 'qual_atomic_install "$FW_TMP" /var/lib/chv/hypervisor-fw 1 "$FW_SIZE" "$FW_SHA256"' "$preflight" \
    && pass "env-preflight installs both the cache and /var/lib/chv/hypervisor-fw from the root-only temp" \
    || fail "env-preflight firmware installs do not both use the root-only temp"
if grep -qF 'qual_atomic_install "$FW_PATH" /var/lib/chv/hypervisor-fw' "$preflight"; then
    fail "env-preflight copies the chv-writable cache into /var/lib/chv/hypervisor-fw"
else
    pass "env-preflight never copies the chv-writable cache into the system firmware path"
fi
grep -qF 'does not match the expected ${expected_size}-byte artifact' "$preflight" \
    && grep -qF 'does not match the expected sha256 ${expected_sha}' "$preflight" \
    && pass "env-preflight verifies firmware through the writer's held descriptor" \
    || fail "env-preflight does not verify firmware through the writer's descriptor"
if grep -qE 'INSTALLED_FW_SHA|cached firmware digest mismatch after install' "$preflight" \
    || grep -qF 'sha256_of "$FW_PATH"' "$preflight"; then
    fail "env-preflight reopens an installed/cache pathname for size/digest"
else
    pass "env-preflight does not re-hash an installed/cache pathname after the write"
fi
if grep -qF 'FW_PATH}.part' "$preflight"; then
    fail "env-preflight still uses the predictable chv-writable .part temp"
else
    pass "env-preflight does not use a predictable .part temp in the chv-writable tree"
fi
if grep -qE 'install -m 0[0-9]+ "?\$FW_PATH"?' "$preflight"; then
    fail "env-preflight still copies firmware with install instead of the exclusive writer"
else
    pass "env-preflight does not copy firmware with a path-based install"
fi
grep -qF 'exec {fd}>"$dest"' "$preflight" \
    && grep -qF '/proc/self/fd/$fd' "$preflight" \
    && pass "env-preflight writes/chmods the open inode, not a swappable path" \
    || fail "env-preflight firmware write is path-based"

# Behavioural check: the cache stager must verify through a timeout-bounded
# child, return 2 without printing cache-derived values on a mismatch, keep the
# mktemp 0600 inode for the fallback download, and ignore a cache pathname
# swapped after the read.
cache_fn="$(sed -n '/^qual_reset_fw_tmp()/,/^}/p; /^qual_stage_cached_firmware()/,/^}/p' "$preflight")"
if [ -z "$cache_fn" ]; then
    fail "could not extract qual_stage_cached_firmware()"
else
    cache_case="$(mktemp -d)"
    head -c 64 /dev/zero > "${cache_case}/src"
    cache_size="$(stat -c%s "${cache_case}/src")"
    cache_sha="$(sha256sum "${cache_case}/src" | awk '{print $1}')"
    install -m 0600 /dev/null "${cache_case}/dest"
    set +e
    cache_out="$(bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        eval "$1"
        FW_SIZE="$4"
        FW_SHA256="$5"
        qual_stage_cached_firmware "$2" "$3"
    ' _ "$cache_fn" "${cache_case}/src" "${cache_case}/dest" "$cache_size" "$cache_sha" 2>&1)"
    cache_rc=$?
    set -e
    [ "$cache_rc" -eq 0 ] \
        && pass "qual_stage_cached_firmware stages a pinned cache through its descriptor" \
        || fail "qual_stage_cached_firmware failed on a pinned cache: ${cache_out}"
    [ "$(sha256sum "${cache_case}/dest" | awk '{print $1}')" = "$cache_sha" ] \
        && pass "qual_stage_cached_firmware copied the verified body" \
        || fail "qual_stage_cached_firmware staged the wrong body"

    printf 'short' > "${cache_case}/short"
    install -m 0600 /dev/null "${cache_case}/short-dest"
    short_ino="$(stat -c '%d:%i' "${cache_case}/short-dest")"
    set +e
    cache_short_out="$(bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        eval "$1"
        FW_SIZE="$4"
        FW_SHA256="$5"
        qual_stage_cached_firmware "$2" "$3"
    ' _ "$cache_fn" "${cache_case}/short" "${cache_case}/short-dest" "$cache_size" "$cache_sha" 2>&1)"
    cache_short_rc=$?
    set -e
    if [ "$cache_short_rc" -eq 2 ] && [ -e "${cache_case}/short-dest" ] \
        && [ ! -L "${cache_case}/short-dest" ] \
        && [ "$(stat -c '%a' "${cache_case}/short-dest")" = "600" ] \
        && [ "$(stat -c '%d:%i' "${cache_case}/short-dest")" = "$short_ino" ] \
        && [ -z "$cache_short_out" ]; then
        if [ "$(id -u)" -eq 0 ] \
            && [ "$(stat -c '%u:%g' "${cache_case}/short-dest")" != "0:0" ]; then
            fail "qual_stage_cached_firmware changed the root ownership of the wrong-size temp"
        else
            pass "qual_stage_cached_firmware keeps the 0600 temp inode after a wrong-size cache"
        fi
    else
        fail "qual_stage_cached_firmware mishandled a wrong-size cache: ${cache_short_out}"
    fi

    head -c 64 /dev/zero | tr '\0' 'x' > "${cache_case}/wrong"
    install -m 0600 /dev/null "${cache_case}/wrong-dest"
    wrong_ino="$(stat -c '%d:%i' "${cache_case}/wrong-dest")"
    set +e
    cache_wrong_out="$(bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        eval "$1"
        FW_SIZE="$4"
        FW_SHA256="$5"
        qual_stage_cached_firmware "$2" "$3"
    ' _ "$cache_fn" "${cache_case}/wrong" "${cache_case}/wrong-dest" "$cache_size" "$cache_sha" 2>&1)"
    cache_wrong_rc=$?
    set -e
    if [ "$cache_wrong_rc" -eq 2 ] && [ -e "${cache_case}/wrong-dest" ] \
        && [ ! -L "${cache_case}/wrong-dest" ] \
        && [ "$(stat -c '%a' "${cache_case}/wrong-dest")" = "600" ] \
        && [ "$(stat -c '%d:%i' "${cache_case}/wrong-dest")" = "$wrong_ino" ] \
        && [ -z "$cache_wrong_out" ]; then
        if [ "$(id -u)" -eq 0 ] \
            && [ "$(stat -c '%u:%g' "${cache_case}/wrong-dest")" != "0:0" ]; then
            fail "qual_stage_cached_firmware changed the root ownership of the wrong-digest temp"
        else
            pass "qual_stage_cached_firmware keeps the 0600 temp inode after a wrong-digest cache"
        fi
    else
        fail "qual_stage_cached_firmware disclosed a wrong-digest cache: ${cache_wrong_out}"
    fi

    printf 'victim content\n' > "${cache_case}/victim"
    victim_before="$(stat -c '%U:%G:%a:%s' "${cache_case}/victim")"
    install -m 0600 /dev/null "${cache_case}/swap-dest"
    set +e
    cache_swap_out="$(SRC="${cache_case}/src" VICTIM="${cache_case}/victim" SWAPPED="${cache_case}/swapped" bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        eval "$1"
        FW_SIZE="$4"
        FW_SHA256="$5"
        sha256sum() {
            command sha256sum "$@"
            if [ ! -e "$SWAPPED" ]; then
                : > "$SWAPPED"
                rm -f -- "$SRC"
                ln -s "$VICTIM" "$SRC"
            fi
        }
        qual_stage_cached_firmware "$2" "$3"
    ' _ "$cache_fn" "${cache_case}/src" "${cache_case}/swap-dest" "$cache_size" "$cache_sha" 2>&1)"
    cache_swap_rc=$?
    set -e
    [ "$cache_swap_rc" -eq 0 ] \
        && pass "qual_stage_cached_firmware survives a cache pathname swap after verification" \
        || fail "qual_stage_cached_firmware failed after a cache pathname swap: ${cache_swap_out}"
    [ "$(sha256sum "${cache_case}/swap-dest" | awk '{print $1}')" = "$cache_sha" ] \
        && pass "qual_stage_cached_firmware copied the verified body, not the swapped pathname" \
        || fail "qual_stage_cached_firmware copied the swapped cache pathname"
    [ "$(cat "${cache_case}/victim")" = "victim content" ] \
        && [ "$(stat -c '%U:%G:%a:%s' "${cache_case}/victim")" = "$victim_before" ] \
        && pass "qual_stage_cached_firmware leaves the swapped victim untouched" \
        || fail "qual_stage_cached_firmware modified the swapped victim"

    # A chv-owned FIFO with no writer must be rejected by the fast-path stat
    # without blocking, and the 0600 temp must survive for the fallback.
    mkfifo "${cache_case}/fifo"
    install -m 0600 /dev/null "${cache_case}/fifo-dest"
    fifo_ino="$(stat -c '%d:%i' "${cache_case}/fifo-dest")"
    set +e
    cache_fifo_out="$(timeout 3 bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        eval "$1"
        FW_SIZE="$4"
        FW_SHA256="$5"
        qual_stage_cached_firmware "$2" "$3"
    ' _ "$cache_fn" "${cache_case}/fifo" "${cache_case}/fifo-dest" "$cache_size" "$cache_sha" 2>&1)"
    cache_fifo_rc=$?
    set -e
    [ "$cache_fifo_rc" -eq 2 ] && [ -e "${cache_case}/fifo-dest" ] \
        && [ "$(stat -c '%a' "${cache_case}/fifo-dest")" = "600" ] \
        && [ "$(stat -c '%d:%i' "${cache_case}/fifo-dest")" = "$fifo_ino" ] \
        && [ -z "$cache_fifo_out" ] \
        && pass "qual_stage_cached_firmware rejects a FIFO without blocking and keeps the temp" \
        || fail "qual_stage_cached_firmware blocked on or accepted a FIFO (rc=${cache_fifo_rc}): ${cache_fifo_out}"

    # Racing symlink-to-FIFO: the fake stat lies only for the source pathname,
    # so the child reaches its /proc/self/fd type check. A writer keeps the FIFO
    # open so the open returns; the descriptor check must reject it quickly,
    # well before the timeout (no 124-style hang).
    real_stat="$(command -v stat)"
    mkdir -p "${cache_case}/bin"
    cat > "${cache_case}/bin/stat" <<EOF
#!/usr/bin/env bash
if [ "\$1" = "-Lc" ] && [ "\$2" = "%F" ] && [ "\$3" = "\$FAKE_SOURCE" ]; then
    printf 'regular file\n'
    exit 0
fi
exec "${real_stat}" "\$@"
EOF
    chmod 0755 "${cache_case}/bin/stat"
    mkfifo "${cache_case}/race-fifo"
    ( sleep 30 > "${cache_case}/race-fifo" ) &
    race_writer=$!
    install -m 0600 /dev/null "${cache_case}/race-dest"
    race_ino="$(stat -c '%d:%i' "${cache_case}/race-dest")"
    race_start="$(date +%s%N)"
    set +e
    cache_race_out="$(FAKE_SOURCE="${cache_case}/race-fifo" PATH="${cache_case}/bin:${PATH}" QUAL_FW_OPEN_TIMEOUT=5 timeout 15 bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        eval "$1"
        FW_SIZE="$4"
        FW_SHA256="$5"
        qual_stage_cached_firmware "$2" "$3"
    ' _ "$cache_fn" "${cache_case}/race-fifo" "${cache_case}/race-dest" "$cache_size" "$cache_sha" 2>&1)"
    cache_race_rc=$?
    set -e
    kill "$race_writer" 2>/dev/null || true
    wait "$race_writer" 2>/dev/null || true
    race_elapsed_ms=$(( ( $(date +%s%N) - race_start ) / 1000000 ))
    [ "$cache_race_rc" -eq 2 ] && [ "$cache_race_rc" -ne 124 ] \
        && [ "$race_elapsed_ms" -lt 4000 ] \
        && [ -e "${cache_case}/race-dest" ] \
        && [ "$(stat -c '%a' "${cache_case}/race-dest")" = "600" ] \
        && [ "$(stat -c '%d:%i' "${cache_case}/race-dest")" = "$race_ino" ] \
        && [ -z "$cache_race_out" ] \
        && pass "qual_stage_cached_firmware rejects an opened FIFO via the descriptor check" \
        || fail "qual_stage_cached_firmware did not exercise the descriptor check (rc=${cache_race_rc}, ${race_elapsed_ms}ms): ${cache_race_out}"
    rm -rf -- "$cache_case"
fi

# Behavioural check: qual_atomic_install() must remove the caller-owned root
# temp even when the destination is rejected (directory or symlink to a
# directory) before any write, so a failed preflight leaks no verified copy.
atomic_fn="$(sed -n '/^qual_atomic_install()/,/^}/p' "$preflight")"
if [ -z "$atomic_fn" ]; then
    fail "could not extract qual_atomic_install() for the cleanup check"
else
    for kind in dir link; do
        case_dir="$(mktemp -d)"
        printf 'caller temp\n' > "${case_dir}/src"
        if [ "$kind" = "dir" ]; then
            mkdir "${case_dir}/dest"
        else
            mkdir "${case_dir}/real"
            ln -s real "${case_dir}/dest"
        fi
        set +e
        atomic_out="$(bash -c '
            set -euo pipefail
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            eval "$1"
            qual_atomic_install "$2" "$3" 1
        ' _ "$atomic_fn" "${case_dir}/src" "${case_dir}/dest" 2>&1)"
        atomic_rc=$?
        set -e
        [ "$atomic_rc" -ne 0 ] \
            || fail "qual_atomic_install accepted a ${kind} destination"
        case "$atomic_out" in
            *"not a regular file"*) ;;
            *) fail "qual_atomic_install ${kind} rejection did not explain itself: ${atomic_out}" ;;
        esac
        if [ -e "${case_dir}/src" ]; then
            fail "qual_atomic_install left the root source temp behind after a ${kind} rejection"
        else
            pass "qual_atomic_install removes the root source temp after a ${kind} rejection"
        fi
        rm -rf -- "$case_dir"
    done
fi

# The fresh-host lane must exercise the installer's pinned download. The bare
# /root/CLOUDHV.fd is now ignored by install.sh, but staging it would leave a
# misleading file and the lane must still not use it as an implicit override.
if grep -nE '^[[:space:]]*[^#[:space:]].*root/CLOUDHV\.fd' "$fresh" >/dev/null 2>&1; then
    fail "fresh-host stages /root/CLOUDHV.fd instead of exercising the pinned firmware download"
else
    pass "fresh-host does not stage the ignored /root/CLOUDHV.fd override"
fi

# deploy.sh may use the qualification cache only as an input: the verified
# firmware must be staged in a dedicated root-only mktemp -d directory under
# sticky /tmp and the VMM config must point there, never at the chv-writable
# cache pathname or a caller-supplied test directory.
grep -q '^QUAL_FIRMWARE_SIZE=4194304$' "$deploy" \
    && grep -q '^QUAL_FIRMWARE_SHA256="dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624"$' "$deploy" \
    && pass "deploy.sh pins the qualification firmware size and digest" \
    || fail "deploy.sh would accept an unverified qualification firmware cache"
grep -q '^QUAL_FIRMWARE_STAGE_DIR="$(mktemp -d /tmp/chv-qual-fw.XXXXXXXX)"$' "$deploy" \
    && pass "deploy.sh creates a dedicated root-only /tmp firmware stage dir" \
    || fail "deploy.sh has no dedicated root-only firmware stage dir"
grep -q '^QUAL_FIRMWARE_STAGED_PATH="${QUAL_FIRMWARE_STAGE_DIR}/hypervisor-fw"$' "$deploy" \
    && pass "deploy.sh stages firmware under the root-only stage dir" \
    || fail "deploy.sh does not stage firmware under the root-only stage dir"
if grep -qF 'QUAL_FIRMWARE_STAGED_PATH="${TEST_DIR}/' "$deploy"; then
    fail "deploy.sh still stages firmware inside the caller-supplied test dir"
else
    pass "deploy.sh does not stage firmware inside the caller-supplied test dir"
fi
grep -qF 'rm -rf -- "$QUAL_FIRMWARE_STAGE_DIR"' "$deploy" \
    && pass "deploy.sh removes the firmware stage dir on cleanup" \
    || fail "deploy.sh leaks the firmware stage dir"
deploy_cleanup_fn="$(sed -n '/^cleanup()/,/^}/p' "$deploy")"
cleanup_skip_line="$(grep -n 'SKIP_CLEANUP" = true' <<< "$deploy_cleanup_fn" | head -1 | cut -d: -f1)"
cleanup_rm_line="$(grep -n 'rm -rf -- "$QUAL_FIRMWARE_STAGE_DIR"' <<< "$deploy_cleanup_fn" | head -1 | cut -d: -f1)"
if [ -n "$cleanup_skip_line" ] && [ -n "$cleanup_rm_line" ] \
    && [ "$cleanup_skip_line" -lt "$cleanup_rm_line" ]; then
    pass "deploy.sh preserves the firmware stage dir on --skip-cleanup"
else
    fail "deploy.sh removes the firmware stage dir out from under a --skip-cleanup stack"
fi
grep -qF 'firmware_path = "${QUAL_FIRMWARE_STAGED_PATH}"' "$deploy" \
    && pass "deploy.sh points the VMM config at the staged firmware" \
    || fail "deploy.sh does not configure the staged firmware path"
if grep -qF 'firmware_path = "${CHV_QUAL_ROOT}/hypervisor-fw"' "$deploy"; then
    fail "deploy.sh configures the chv-writable cache as the VMM firmware path"
else
    pass "deploy.sh never configures the chv-writable cache as the VMM firmware path"
fi
grep -q '^qual_stage_deploy_firmware()' "$deploy" \
    && grep -qF 'timeout "${QUAL_FW_OPEN_TIMEOUT:-10}" bash -c' "$deploy" \
    && grep -qF 'head -c "$2" "/proc/self/fd/$fd"' "$deploy" \
    && pass "deploy.sh opens and reads the cache in a timeout-bounded child" \
    || fail "deploy.sh can block root on a racing FIFO cache"
if grep -qF 'exec {src_fd}<"$src"' "$deploy"; then
    fail "deploy.sh has an unbounded pathname open of the chv-writable cache"
else
    pass "deploy.sh has no unbounded pathname open of the chv-writable cache"
fi
grep -qF '>&"$dest_fd"' "$deploy" \
    && grep -qF 'chown root:root "/proc/self/fd/$dest_fd"' "$deploy" \
    && grep -qF 'chmod 0644 "/proc/self/fd/$dest_fd"' "$deploy" \
    && pass "deploy.sh streams into the exclusive descriptor and normalises the staged file through it" \
    || fail "deploy.sh stages firmware through a swappable pathname"
if grep -qF 'sha256_of "$QUAL_FIRMWARE_PATH"' "$deploy" \
    || grep -qF 'stat -c%s "$QUAL_FIRMWARE_PATH"' "$deploy"; then
    fail "deploy.sh still relies on a path-based firmware preflight"
else
    pass "deploy.sh does not rely on a path-based firmware preflight"
fi

# Behavioural check: the deploy stager must copy/verify through descriptors,
# remove the staged file on a digest mismatch, and reject a destination swapped
# after the write without touching the victim.
deploy_stage_fn="$(sed -n '/^qual_stage_deploy_firmware()/,/^}/p' "$deploy")"
if [ -z "$deploy_stage_fn" ]; then
    fail "could not extract qual_stage_deploy_firmware()"
else
    deploy_case="$(mktemp -d)"
    mkdir -p -- "${deploy_case}/firmware"
    head -c 64 /dev/zero > "${deploy_case}/src"
    deploy_size="$(stat -c%s "${deploy_case}/src")"
    deploy_sha="$(sha256sum "${deploy_case}/src" | awk '{print $1}')"
    set +e
    deploy_out="$(bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        chown() { :; }
        eval "$1"
        qual_stage_deploy_firmware "$2" "$3" "$4" "$5"
    ' _ "$deploy_stage_fn" "${deploy_case}/src" "${deploy_case}/firmware/hypervisor-fw" "$deploy_size" "$deploy_sha" 2>&1)"
    deploy_rc=$?
    set -e
    [ "$deploy_rc" -eq 0 ] \
        && pass "qual_stage_deploy_firmware stages a pinned cache" \
        || fail "qual_stage_deploy_firmware failed on a pinned cache: ${deploy_out}"
    [ "$(sha256sum "${deploy_case}/firmware/hypervisor-fw" | awk '{print $1}')" = "$deploy_sha" ] \
        && pass "qual_stage_deploy_firmware copied the verified body" \
        || fail "qual_stage_deploy_firmware staged the wrong body"

    wrong_sha="$(printf 'not-the-pin' | sha256sum | awk '{print $1}')"
    rm -f -- "${deploy_case}/firmware/hypervisor-fw"
    set +e
    deploy_bad_out="$(bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        chown() { :; }
        eval "$1"
        qual_stage_deploy_firmware "$2" "$3" "$4" "$5"
    ' _ "$deploy_stage_fn" "${deploy_case}/src" "${deploy_case}/firmware/hypervisor-fw" "$deploy_size" "$wrong_sha" 2>&1)"
    deploy_bad_rc=$?
    set -e
    [ "$deploy_bad_rc" -ne 0 ] \
        && pass "qual_stage_deploy_firmware refuses a wrong digest" \
        || fail "qual_stage_deploy_firmware accepted a wrong digest"
    [ ! -e "${deploy_case}/firmware/hypervisor-fw" ] \
        && pass "qual_stage_deploy_firmware removes the staged file on a digest mismatch" \
        || fail "qual_stage_deploy_firmware left a wrong-digest staged file"
    grep -qF "expected sha256 ${wrong_sha}" <<< "$deploy_bad_out" \
        && pass "qual_stage_deploy_firmware reports the expected digest" \
        || fail "qual_stage_deploy_firmware did not report the expected digest: ${deploy_bad_out}"
    if grep -qF "$deploy_sha" <<< "$deploy_bad_out"; then
        fail "qual_stage_deploy_firmware printed the cache-derived digest"
    fi

    printf 'victim untouched\n' > "${deploy_case}/victim"
    victim_before="$(stat -c '%U:%G:%a:%s' "${deploy_case}/victim")"
    set +e
    deploy_swap_out="$(DEST="${deploy_case}/firmware/hypervisor-fw" VICTIM="${deploy_case}/victim" bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        chown() {
            rm -f -- "$DEST"
            ln -s "$VICTIM" "$DEST"
        }
        eval "$1"
        qual_stage_deploy_firmware "$2" "$3" "$4" "$5"
    ' _ "$deploy_stage_fn" "${deploy_case}/src" "${deploy_case}/firmware/hypervisor-fw" "$deploy_size" "$deploy_sha" 2>&1)"
    deploy_swap_rc=$?
    set -e
    [ "$deploy_swap_rc" -ne 0 ] \
        && pass "qual_stage_deploy_firmware rejects a post-writer destination swap" \
        || fail "qual_stage_deploy_firmware accepted a post-writer destination swap: ${deploy_swap_out}"
    [ "$(cat "${deploy_case}/victim")" = "victim untouched" ] \
        && [ "$(stat -c '%U:%G:%a:%s' "${deploy_case}/victim")" = "$victim_before" ] \
        && pass "qual_stage_deploy_firmware leaves the swapped victim untouched" \
        || fail "qual_stage_deploy_firmware modified the swapped victim"

    # A chv-owned FIFO with no writer must be rejected before the open, or root
    # blocks forever. Timeout-bounded so a regression fails instead of hanging.
    mkfifo "${deploy_case}/fifo"
    set +e
    deploy_fifo_out="$(timeout 3 bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        chown() { :; }
        eval "$1"
        qual_stage_deploy_firmware "$2" "$3" "$4" "$5"
    ' _ "$deploy_stage_fn" "${deploy_case}/fifo" "${deploy_case}/firmware/fifo-fw" "$deploy_size" "$deploy_sha" 2>&1)"
    deploy_fifo_rc=$?
    set -e
    [ "$deploy_fifo_rc" -ne 0 ] && [ "$deploy_fifo_rc" -ne 124 ] \
        && pass "qual_stage_deploy_firmware rejects a FIFO without blocking" \
        || fail "qual_stage_deploy_firmware blocked on a FIFO (rc=${deploy_fifo_rc})"
    grep -qF "not a regular file" <<< "$deploy_fifo_out" \
        && pass "qual_stage_deploy_firmware explains the FIFO rejection" \
        || fail "qual_stage_deploy_firmware FIFO rejection did not explain itself: ${deploy_fifo_out}"
    [ ! -e "${deploy_case}/firmware/fifo-fw" ] \
        && pass "qual_stage_deploy_firmware writes nothing for a FIFO cache" \
        || fail "qual_stage_deploy_firmware staged a FIFO cache"

    # Racing symlink-to-FIFO: the fake stat lies only for the source pathname,
    # so the child reaches its /proc/self/fd type check. A writer keeps the FIFO
    # open so the open returns; the descriptor check must reject it quickly,
    # well before the timeout (no 124-style hang).
    real_stat="$(command -v stat)"
    mkdir -p "${deploy_case}/race-bin"
    cat > "${deploy_case}/race-bin/stat" <<EOF
#!/usr/bin/env bash
if [ "\$1" = "-Lc" ] && [ "\$2" = "%F" ] && [ "\$3" = "\$FAKE_SOURCE" ]; then
    printf 'regular file\n'
    exit 0
fi
exec "${real_stat}" "\$@"
EOF
    chmod 0755 "${deploy_case}/race-bin/stat"
    mkfifo "${deploy_case}/race-fifo"
    ( sleep 30 > "${deploy_case}/race-fifo" ) &
    race_writer=$!
    race_start="$(date +%s%N)"
    set +e
    deploy_race_out="$(FAKE_SOURCE="${deploy_case}/race-fifo" PATH="${deploy_case}/race-bin:${PATH}" QUAL_FW_OPEN_TIMEOUT=5 timeout 15 bash -c '
        set -euo pipefail
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        chown() { :; }
        eval "$1"
        qual_stage_deploy_firmware "$2" "$3" "$4" "$5"
    ' _ "$deploy_stage_fn" "${deploy_case}/race-fifo" "${deploy_case}/firmware/race-fw" "$deploy_size" "$deploy_sha" 2>&1)"
    deploy_race_rc=$?
    set -e
    kill "$race_writer" 2>/dev/null || true
    wait "$race_writer" 2>/dev/null || true
    race_elapsed_ms=$(( ( $(date +%s%N) - race_start ) / 1000000 ))
    [ "$deploy_race_rc" -ne 0 ] && [ "$deploy_race_rc" -ne 124 ] \
        && [ "$race_elapsed_ms" -lt 4000 ] \
        && [ ! -e "${deploy_case}/firmware/race-fw" ] \
        && grep -qF "failed to copy the firmware cache" <<< "$deploy_race_out" \
        && pass "qual_stage_deploy_firmware rejects an opened FIFO via the descriptor check" \
        || fail "qual_stage_deploy_firmware did not exercise the descriptor check (rc=${deploy_race_rc}, ${race_elapsed_ms}ms): ${deploy_race_out}"
    rm -rf -- "$deploy_case"
fi

# ---------------------------------------------------------------------------
# Qualification-tree trust boundary (#1033)
# ---------------------------------------------------------------------------
# Root-run artifacts used to live under /var/lib/chv/qual. /var/lib/chv is
# chv:chv 0750, so that account could rename the qual tree and swap a staged
# daemon before deploy.sh executed it as root (root code execution), or swap a
# cached image/firmware before root consumed it (file disclosure). The default
# is now /var/lib/chv-qual, every root-run path is checked component by
# component, and staged artifacts are installed root-owned.
expected_root="/var/lib/chv-qual"

for f in env-preflight.sh deploy.sh nightly-run.sh clean-install.sh fresh-host.sh \
    install-sh-leg.sh patch-guest-image.sh host-safety.sh; do
    grep -qF "CHV_QUAL_ROOT=\"\${CHV_QUAL_ROOT:-${expected_root}}\"" "${QUAL}/${f}" \
        && pass "${f} defaults CHV_QUAL_ROOT to ${expected_root}" \
        || fail "${f} does not default CHV_QUAL_ROOT to ${expected_root}"
done
for f in m4.3-lifecycle.sh m4.4-network.sh m4.5-storage.sh m4.6-migration.sh \
    m4.7-faults.sh m4.8-perf-soak.sh; do
    grep -qF "\${CHV_QUAL_ROOT:-${expected_root}}" "${QUAL}/${f}" \
        && pass "${f} resolves its evidence/guest paths under ${expected_root}" \
        || fail "${f} still resolves a path against the old/default-without-relocation root"
done
for wf in nightly-kvm-qualification.yml fresh-host-qualification.yml; do
    grep -q "CHV_QUAL_ROOT: ${expected_root}$" "${REPO_ROOT}/.github/workflows/${wf}" \
        && pass "${wf} sets CHV_QUAL_ROOT=${expected_root}" \
        || fail "${wf} does not set CHV_QUAL_ROOT=${expected_root}"
done
old_root_hits="$(grep -rnE '\$\{CHV_QUAL_ROOT:-/var/lib/chv/qual\}|CHV_QUAL_ROOT: /var/lib/chv/qual|CHV_QUAL_ROOT=/var/lib/chv/qual' \
    "$QUAL" "${REPO_ROOT}/.github/workflows/nightly-kvm-qualification.yml" \
    "${REPO_ROOT}/.github/workflows/fresh-host-qualification.yml" 2>/dev/null || true)"
if [ -n "$old_root_hits" ]; then
    fail "a normative script/workflow still defaults to /var/lib/chv/qual: ${old_root_hits}"
else
    pass "no normative qual script or workflow defaults to /var/lib/chv/qual"
fi

grep -q '^qual_component_unsafe_reason()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the pure unsafe-owner decision helper" \
    || fail "lib.sh lacks qual_component_unsafe_reason"
grep -q '^qual_check_path()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the ancestor path checker" \
    || fail "lib.sh lacks qual_check_path"
grep -q '^qual_ensure_root_dir()' "${QUAL}/lib.sh" \
    && grep -qF 'install -d -m "$mode" -o root -g root -- "$dir"' "${QUAL}/lib.sh" \
    && grep -qF 'chown root:root -- "$dir"' "${QUAL}/lib.sh" \
    && grep -qF 'chmod "$mode" -- "$dir"' "${QUAL}/lib.sh" \
    && grep -qF 'qual_check_path "$dir" "$label"' "${QUAL}/lib.sh" \
    && pass "qual_ensure_root_dir creates/re-asserts root:root MODE and rechecks the path" \
    || fail "qual_ensure_root_dir does not create/re-assert root:root MODE"
grep -q '^qual_assert_private_dir()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the mktemp/sticky-parent private-dir assertion" \
    || fail "lib.sh lacks qual_assert_private_dir"
grep -q '^qual_assert_root_owned_file()' "${QUAL}/lib.sh" \
    && grep -qF 'qual_check_path "$parent" "${label} parent"' "${QUAL}/lib.sh" \
    && pass "qual_assert_root_owned_file checks the file and its ancestors" \
    || fail "lib.sh lacks the root-owned executable assertion"

# Unit-test the pure decision helper with synthetic identities (no chv account
# needed). 0 = unsafe with a reason; 1 = safe with no output.
unit_fn="$(sed -n '/^qual_component_unsafe_reason()/,/^}/p' "${QUAL}/lib.sh")"
if [ -z "$unit_fn" ]; then
    fail "could not extract qual_component_unsafe_reason for the unit matrix"
else
    run_component() {
        bash -c '
            set -u
            eval "$1"
            shift
            qual_component_unsafe_reason "$@"
        ' _ "$unit_fn" "$@"
    }
    expect_unsafe() {
        local desc="$1" out rc
        shift
        if out="$(run_component "$@" 2>&1)"; then
            rc=0
        else
            rc=$?
        fi
        if [ "$rc" -eq 0 ] && [ -n "$out" ]; then
            pass "component decision: ${desc} is unsafe (${out})"
        else
            fail "component decision: ${desc} was accepted (rc=${rc}, output='${out}')"
        fi
    }
    expect_safe() {
        local desc="$1" out rc
        shift
        if out="$(run_component "$@" 2>&1)"; then
            rc=0
        else
            rc=$?
        fi
        if [ "$rc" -eq 1 ] && [ -z "$out" ]; then
            pass "component decision: ${desc} is safe"
        else
            fail "component decision: ${desc} was rejected (rc=${rc}, output='${out}')"
        fi
    }
    expect_unsafe "chv owner 0550 (non-root owner)" 997 997 0550 directory 997 997
    expect_unsafe "chv owner 0555 (non-root owner)" 997 997 0555 directory 997 997
    expect_unsafe "chv owner 0000 (non-root owner)" 997 997 0000 directory 997 997
    expect_unsafe "nobody owner 0755 (non-root owner)" 65534 65534 0755 directory 997
    expect_unsafe "group-write via a chv group" 0 997 0775 directory 997 997
    expect_unsafe "other-write" 0 0 0757 directory 997
    expect_safe "root-owned 0755 directory" 0 0 0755 directory 997 997
    expect_unsafe "root-owned 0775 group-write" 0 0 0775 directory 997
    expect_unsafe "symlink component" 0 0 0777 "symbolic link" 997

    # Policy messages must name the owner and call out chv specifically.
    chv_msg="$(run_component 997 997 0555 directory 997 997 2>&1 || true)"
    case "$chv_msg" in
        *'non-root chv'*) pass "component decision names a non-root chv owner" ;;
        *) fail "component decision did not name a non-root chv owner: ${chv_msg}" ;;
    esac
    other_msg="$(run_component 65534 65534 0755 directory 997 2>&1 || true)"
    case "$other_msg" in
        *'non-root uid 65534'*) pass "component decision names a non-root owner uid" ;;
        *) fail "component decision did not name a non-root owner uid: ${other_msg}" ;;
    esac
fi

# Regression for the #1033 review blocker: qual_check_path used to assign the
# helper's output in a bare command substitution. The helper returns 1 for a
# SAFE component, so every `set -e` entrypoint aborted silently at the first
# safe ancestor. Source the real library under `set -euo pipefail` and walk a
# known root-owned path; it must survive.
if set_e_out="$(bash -euo pipefail -c '
        set -e
        source "$1"
        qual_check_path /var/lib "set-e safe probe"
    ' _ "${QUAL}/lib.sh" 2>&1)"; then
    pass "qual_check_path survives a safe component under set -euo pipefail"
else
    set_e_rc=$?
    fail "qual_check_path aborted on a safe component under set -euo pipefail (rc=${set_e_rc}): ${set_e_out}"
fi

# Integration-test the path checker against the real filesystem. With the
# root-owner policy a runner-owned temp dir (GitHub-hosted uid 1001) must be
# refused as non-root-owned; only a root-owned 0755 dir may pass. A
# nobody-owned 0755/0777 dir must also fail when running as root.
path_fn="$(sed -n '/^qual_component_unsafe_reason()/,/^}/p; /^qual_chv_identity()/,/^}/p; /^qual_check_path()/,/^}/p' "${QUAL}/lib.sh")"
if [ -z "$path_fn" ]; then
    fail "could not extract qual_check_path for the integration check"
else
    check_path() {
        bash -c '
            set -u
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            eval "$1"
            qual_check_path "$2" "test path"
        ' _ "$path_fn" "$1" 2>&1
    }
    good_dir="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    chmod 0755 "$good_dir"
    set +e
    good_out="$(check_path "$good_dir")"
    good_rc=$?
    set -e
    owner_uid="$(stat -c '%u' "$good_dir")"
    if [ "$owner_uid" = "0" ]; then
        if [ "$good_rc" -eq 0 ]; then
            pass "path checker accepts a root-owned 0755 temp dir"
        else
            fail "path checker rejected a root-owned 0755 dir ${good_dir}: ${good_out}"
        fi
    elif [ "$good_rc" -ne 0 ] \
        && printf '%s' "$good_out" | grep -qE 'non-root (chv|uid)'; then
        # GitHub-hosted runners have no chv account and run the harness as a
        # non-root uid. The runner-owned temp dir must be refused by the
        # root-owner rule, not accepted as "non-chv 0755".
        pass "path checker fails closed for a runner-owned non-root 0755 dir"
    else
        fail "path checker did not refuse a runner-owned non-root dir (rc=${good_rc}): ${good_out}"
    fi
    rm -rf -- "$good_dir"

    # Entrypoint-level smoke: the extracted function must also survive a safe
    # path under plain `bash -e` (no harness `if` wrapper hiding the status).
    if smoke_out="$(bash -e -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            eval "$1"
            qual_check_path /var/lib "set-e entrypoint smoke"
        ' _ "$path_fn" 2>&1)"; then
        pass "extracted qual_check_path survives a safe path under bash -e"
    else
        smoke_rc=$?
        fail "extracted qual_check_path aborted on a safe path under bash -e (rc=${smoke_rc}): ${smoke_out}"
    fi

    if [ "$(id -u)" -eq 0 ] && id nobody >/dev/null 2>&1; then
        bad_dir="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
        chown nobody:nogroup "$bad_dir" 2>/dev/null || chown nobody:nobody "$bad_dir"
        chmod 0755 "$bad_dir"
        set +e
        bad_out="$(check_path "$bad_dir")"
        bad_rc=$?
        set -e
        if [ "$bad_rc" -ne 0 ] && printf '%s' "$bad_out" | grep -q 'non-root uid'; then
            pass "path checker refuses a nobody-owned 0755 dir even though it is not writable"
        else
            fail "path checker accepted a nobody-owned 0755 dir (rc=${bad_rc}): ${bad_out}"
        fi
        # qual_ensure_root_dir must also refuse to adopt a pre-existing
        # wrong-owner dir (the exact --test-dir/evidence-dir regression).
        set +e
        ensure_out="$(bash -c '
                qual_die() { printf "%s\n" "$*" >&2; exit 1; }
                source "$1"
                qual_ensure_root_dir "$2" "pre-existing dir test" 0700
            ' _ "${QUAL}/lib.sh" "$bad_dir" 2>&1)"
        ensure_rc=$?
        set -e
        if [ "$ensure_rc" -ne 0 ] \
            && printf '%s' "$ensure_out" | grep -q 'pre-existing directory is not root-owned'; then
            pass "qual_ensure_root_dir refuses a pre-existing wrong-owner dir"
        else
            fail "qual_ensure_root_dir adopted a pre-existing wrong-owner dir (rc=${ensure_rc}): ${ensure_out}"
        fi
        rm -rf -- "$bad_dir"
    else
        printf 'skip: nobody-owned wrong-owner legs require root (current uid %s)\n' "$(id -u)" >&2
    fi
fi

# Every root-run script that creates the qual tree (or a subdir) must use the
# checked/root-owned creator, and the scenarios must create evidence the same
# way.
for f in env-preflight.sh nightly-run.sh clean-install.sh fresh-host.sh \
    install-sh-leg.sh patch-guest-image.sh; do
    grep -qF 'qual_ensure_root_dir "$CHV_QUAL_ROOT" "qualification root"' "${QUAL}/${f}" \
        && pass "${f} creates the qual root through qual_ensure_root_dir" \
        || fail "${f} creates the qual root without the root-owned invariant"
done
grep -qF 'qual_ensure_root_dir "${CHV_QUAL_ROOT}/bin" "qualification bin dir"' "$preflight" \
    && grep -qF 'qual_ensure_root_dir "${CHV_QUAL_ROOT}/images" "qualification images dir"' "$preflight" \
    && grep -qF 'qual_ensure_root_dir "${CHV_QUAL_ROOT}/target" "qualification target dir"' "$preflight" \
    && pass "env-preflight root-owns bin, images, and target before staging" \
    || fail "env-preflight does not root-own bin/images/target"
for f in m4.3-lifecycle.sh m4.4-network.sh m4.5-storage.sh m4.6-migration.sh \
    m4.7-faults.sh m4.8-perf-soak.sh; do
    grep -qF 'qual_ensure_root_dir "$EVIDENCE_DIR" "scenario evidence dir"' "${QUAL}/${f}" \
        && pass "${f} creates its evidence dir root-owned" \
        || fail "${f} creates its evidence dir with a bare mkdir"
done

# deploy.sh must check BINARY_DIR and each staged binary before execution.
grep -qF 'qual_check_path "$CHV_QUAL_ROOT" "CHV_QUAL_ROOT"' "$deploy" \
    && grep -qF 'qual_check_path "$BINARY_DIR" "BINARY_DIR"' "$deploy" \
    && pass "deploy.sh path-checks CHV_QUAL_ROOT and BINARY_DIR before start" \
    || fail "deploy.sh does not path-check the qual/binary roots"
check_line="$(grep -n 'qual_check_path "$BINARY_DIR"' "$deploy" | head -1 | cut -d: -f1)"
first_exec_line="$(grep -n '^"\${BINARY_DIR}/chv-controlplane"' "$deploy" | head -1 | cut -d: -f1)"
if [ -n "$check_line" ] && [ -n "$first_exec_line" ] && [ "$check_line" -lt "$first_exec_line" ]; then
    pass "deploy.sh checks BINARY_DIR before the first candidate exec"
else
    fail "deploy.sh can exec a candidate before checking BINARY_DIR"
fi
assert_calls="$(grep -c 'qual_assert_root_owned_file' "$deploy" || true)"
if [ "$assert_calls" -ge 6 ]; then
    pass "deploy.sh asserts root ownership before staged-binary execution (${assert_calls} call sites)"
else
    fail "deploy.sh has only ${assert_calls} root-owned binary assertions"
fi
grep -qF 'install -m 0755 -o root -g root "${CHV_QUAL_ROOT}/target/release/${b}"' "$preflight" \
    && grep -qF 'qual_write_root_file "${CHV_QUAL_ROOT}/bin/CANDIDATE_SHA" "$REPO_SHA"' "$preflight" \
    && pass "env-preflight installs candidates and CANDIDATE_SHA root-owned" \
    || fail "env-preflight staging is not root-owned"

# Guest image: no predictable .part under the qual tree; download in a
# root-only mktemp -d and install through the exclusive-descriptor writer.
if grep -qF 'GUEST_PATH}.part' "$preflight"; then
    fail "env-preflight still stages the guest image at a predictable .part path"
else
    pass "env-preflight no longer uses a predictable guest-image .part path"
fi
grep -qF 'GUEST_TMP_DIR="$(mktemp -d /tmp/chv-qual-guest.XXXXXXXX)"' "$preflight" \
    && grep -qF 'chmod 0700 "$GUEST_TMP_DIR"' "$preflight" \
    && pass "env-preflight downloads the guest image into a root-only 0700 temp dir" \
    || fail "env-preflight has no root-only guest-image temp dir"
grep -qF 'qual_atomic_install "$GUEST_TMP" "$GUEST_PATH" 1 "" "$GUEST_SHA"' "$preflight" \
    && pass "env-preflight installs the verified guest image through the exclusive writer" \
    || fail "env-preflight does not install the guest image through the exclusive writer"
if grep -qE 'curl .*-o "\$GUEST_PATH"' "$preflight"; then
    fail "env-preflight lets curl write the guest image directly"
else
    pass "env-preflight never lets curl write the final guest image path"
fi
grep -qF 'GUEST_SHA256="${GUEST_SHA256:-}"' "$preflight" \
    && grep -qF 'guest seed image digest mismatch: expected ${GUEST_SHA256}' "$preflight" \
    && pass "env-preflight supports an optional GUEST_SHA256 pin" \
    || fail "env-preflight lacks the optional guest-image digest pin"


# quick-install.sh is a supported install path and must provision the same pin
# instead of leaving firmware to the (warning-only) package postinstall.
grep -q '^install_firmware()' "$quick_installer" \
    && pass "quick install defines install_firmware()" \
    || fail "quick install does not provision the pinned firmware"
grep -qE '^[[:space:]]*install_firmware$' "$quick_installer" \
    && pass "quick install calls install_firmware()" \
    || fail "quick install never calls install_firmware()"
grep -q '^FIRMWARE_RELEASE="ch-97eeb7b09"$' "$quick_installer" \
    && grep -q '^FIRMWARE_SIZE=4194304$' "$quick_installer" \
    && grep -q '^FIRMWARE_SHA256="dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624"$' "$quick_installer" \
    && pass "quick install pins the same edk2 firmware release/size/digest" \
    || fail "quick install firmware pin diverges from the shipped installer"
if grep -q 'rust-hypervisor-firmware/releases' "$quick_installer"; then
    fail "quick install still downloads rust-hypervisor-firmware"
else
    pass "quick install does not download rust-hypervisor-firmware"
fi

# ---------------------------------------------------------------------------
# Review hardening (#1044): root-owner policy, output roots, cache inputs
# ---------------------------------------------------------------------------
# Blocker: qual_component_unsafe_reason returns 1 for a SAFE component. A bare
# `reason=$(...)` assignment aborts every `set -e` entrypoint at the first safe
# ancestor, which is exactly what happened to env-preflight.sh. Only the
# if-wrapped form is allowed.
if grep -qE '^[[:space:]]*reason="\$\(qual_component_unsafe_reason' "${QUAL}/lib.sh"; then
    fail "qual_check_path still assigns the safe-returning helper outside an if (set -e abort)"
else
    pass "qual_check_path has no bare safe-returning helper assignment"
fi
grep -q 'if reason="$(qual_component_unsafe_reason' "${QUAL}/lib.sh" \
    && pass "qual_check_path keeps the helper call in an if condition" \
    || fail "qual_check_path lost the if-wrapped helper call"

# The policy is now owner-based: a non-root owner is unsafe no matter what the
# mode says, because the owner can chmod its own entry.
grep -qF 'if [ "$uid" != "0" ]; then' "${QUAL}/lib.sh" \
    && pass "component policy refuses every non-root owner regardless of mode" \
    || fail "component policy still permits a non-root owner"

# Major: failed-test evidence must only come from root-owned 0700 dirs directly
# under the validated root-owned deployment root; never from chv-writable /tmp.
grep -q '^list_failed_dirs()' "$nightly" \
    && grep -qF 'find "$root" -maxdepth 1 -type d -name '\''chv-qual-failed-*'\''' "$nightly" \
    && grep -qF -- '-user 0 -perm 0700 -printf' "$nightly" \
    && grep -qF 'QUAL_DEPLOY_ROOT:-${CHV_QUAL_ROOT:-/var/lib/chv-qual}/deployments' "$nightly" \
    && pass "nightly failed-evidence discovery is limited to root-owned 0700 dirs under CHV_QUAL_ROOT/deployments" \
    || fail "nightly failed-evidence discovery lost the root-owned deployment-root filter"
if grep -qF 'find /tmp' "$nightly" || grep -qF '/tmp/chv-qual-failed' "$nightly"; then
    fail "nightly still discovers failed trees through chv-writable /tmp"
else
    pass "nightly never discovers or preserves failed trees from /tmp"
fi
if grep -qF 'ls -1d /tmp/chv-qual-failed-*' "$nightly"; then
    fail "nightly still globs /tmp/chv-qual-failed-* with ls"
else
    pass "nightly never lists attacker-plantable /tmp/chv-qual-failed-* names"
fi
grep -qF 'failed_before="$(list_failed_dirs)"' "$nightly" \
    && pass "nightly before-snapshot uses the same verified failed-dir filter" \
    || fail "nightly before-snapshot bypasses the failed-dir filter"
[ "$(grep -cF 'qual_ensure_root_dir "$dest" "failed test tree destination"' "$nightly" || true)" -ge 2 ] \
    && pass "nightly refuses a foreign/symlinked failed-artifact destination before and after clearing" \
    || fail "nightly does not re-verify the failed-artifact destination"
grep -qF 'qual_check_path "$QUAL_ARTIFACT_ROOT" "QUAL_ARTIFACT_ROOT"' "$nightly" \
    && grep -qF 'qual_ensure_root_dir "$QUAL_ARTIFACT_ROOT" "artifact root"' "$nightly" \
    && grep -qF 'qual_ensure_root_dir "${QUAL_ARTIFACT_ROOT}/failed" "failed-artifact root"' "$nightly" \
    && pass "nightly validates/creates the artifact root and failed dir root-owned" \
    || fail "nightly creates a custom QUAL_ARTIFACT_ROOT without the root-owned check"
artifact_check_line="$(grep -n 'qual_check_path "$QUAL_ARTIFACT_ROOT"' "$nightly" | head -1 | cut -d: -f1)"
first_result_write="$(grep -n '> "$RESULT_FILE"' "$nightly" | head -1 | cut -d: -f1)"
if [ -n "$artifact_check_line" ] && [ -n "$first_result_write" ] \
    && [ "$artifact_check_line" -lt "$first_result_write" ]; then
    pass "nightly validates the artifact root before the first results write"
else
    fail "nightly can write results before validating QUAL_ARTIFACT_ROOT"
fi

# Major: deploy's test dir is a root-written identity/config tree. The default
# is an atomically-created 0700 leaf under the validated root-owned deployment
# root; a custom --test-dir (including --reuse-test-dir) is path-checked and
# re-created root-owned.
grep -qF 'QUAL_DEPLOY_ROOT="${CHV_QUAL_ROOT}/deployments"' "$deploy" \
    && pass "deploy places default test dirs under CHV_QUAL_ROOT/deployments" \
    || fail "deploy does not define the root-owned deployment root"
grep -qF 'qual_ensure_root_dir "$QUAL_DEPLOY_ROOT" "deployment root" 0755' "$deploy" \
    && pass "deploy validates/creates the deployment root before use" \
    || fail "deploy uses the deployment root without the root-owned invariant"
grep -qF 'TEST_DIR="$(mktemp -d "${QUAL_DEPLOY_ROOT}/chv-qual-XXXXXX")"' "$deploy" \
    && pass "deploy creates the default test dir atomically under the deployment root" \
    || fail "deploy default test dir is not an atomic mktemp under CHV_QUAL_ROOT"
if grep -qF 'mktemp -d /tmp/chv-qual-XXXXXX' "$deploy"; then
    fail "deploy still creates the default test dir under /tmp"
else
    pass "deploy no longer creates the default test dir under /tmp"
fi
deploy_root_line="$(grep -n 'qual_ensure_root_dir "$QUAL_DEPLOY_ROOT"' "$deploy" | head -1 | cut -d: -f1)"
default_mktemp_line="$(grep -n 'mktemp -d "${QUAL_DEPLOY_ROOT}/chv-qual-XXXXXX"' "$deploy" | head -1 | cut -d: -f1)"
if [ -n "$deploy_root_line" ] && [ -n "$default_mktemp_line" ] \
    && [ "$deploy_root_line" -lt "$default_mktemp_line" ]; then
    pass "deploy validates the deployment root before creating the default test dir"
else
    fail "deploy creates the default test dir before validating the deployment root"
fi
grep -qF 'NWD_SNAPSHOT="${TEST_DIR}/nwd-state-before"' "$deploy" \
    && grep -qF 'qual_ensure_root_dir "$NWD_SNAPSHOT" "nwd state baseline dir" 0700' "$deploy" \
    && pass "deploy creates the nwd baseline through the strict root-owned path model" \
    || fail "deploy nwd baseline no longer uses the strict root-owned path model"

# Behavioural regression for the nightly m4.7 pre-execution abort: the default
# test dir used to be under /tmp, so the nwd baseline's strict ancestor walk
# rejected /tmp (mode 1777) before the scenario ran. Build a real
# deployments/chv-qual-probe/nwd-state-before chain so the walk reaches the
# baseline leaf. Hosted CI cannot create root-owned dirs, so the safe-path
# unit probe uses a stat shim that presents the existing chain as root-owned;
# a second run marks only the nwd leaf group-writable and must name that leaf.
# The old /tmp negative control below uses the real stat and needs no writes:
# qual_check_path rejects the /tmp ancestor before it reaches a missing leaf.
path_probe_suffix="$$.${RANDOM:-0}"
path_probe_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants-nwd.XXXXXX")"
safe_nwd_probe="${path_probe_base}/deployments/chv-qual-probe/nwd-state-before"
mkdir -p "$safe_nwd_probe"
if path_out="$(NWD_PROBE="$safe_nwd_probe" bash -c '
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        stat() {
            if [ "$1" = "-c" ] && [ "$2" = "%u %g %a %F" ]; then
                if [ "${UNSAFE_NWD_LEAF:-0}" = 1 ] \
                    && [ "${4:-}" = "$NWD_PROBE" ]; then
                    printf "0 0 770 directory\n"
                else
                    printf "0 0 755 directory\n"
                fi
                return 0
            fi
            command stat "$@"
        }
        source "$1"
        qual_check_path "$2" "nwd state baseline dir"
    ' _ "${QUAL}/lib.sh" "$safe_nwd_probe" 2>&1)"; then
    pass "the strict path walk accepts a root-owned CHV_QUAL_ROOT/deployments/nwd-state-before chain"
else
    fail "the strict path walk rejected the safe nwd baseline chain (rc=$?): ${path_out}"
fi
if path_out="$(NWD_PROBE="$safe_nwd_probe" UNSAFE_NWD_LEAF=1 bash -c '
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        stat() {
            if [ "$1" = "-c" ] && [ "$2" = "%u %g %a %F" ]; then
                if [ "${UNSAFE_NWD_LEAF:-0}" = 1 ] \
                    && [ "${4:-}" = "$NWD_PROBE" ]; then
                    printf "0 0 770 directory\n"
                else
                    printf "0 0 755 directory\n"
                fi
                return 0
            fi
            command stat "$@"
        }
        source "$1"
        qual_check_path "$2" "nwd state baseline dir"
    ' _ "${QUAL}/lib.sh" "$safe_nwd_probe" 2>&1)"; then
    fail "the strict path walk did not inspect the nwd-state-before leaf"
elif printf '%s' "$path_out" | grep -Fq "component '${safe_nwd_probe}' is unsafe"; then
    pass "the strict path walk reaches and checks the nwd-state-before leaf"
else
    fail "the nwd baseline leaf was rejected for an unexpected reason: ${path_out}"
fi
rm -rf -- "$path_probe_base"
old_nwd_probe="/tmp/chv-qual-invariants-${path_probe_suffix}/nwd-state-before"
if path_out="$(bash -c '
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        source "$1"
        qual_check_path "$2" "nwd state baseline dir"
    ' _ "${QUAL}/lib.sh" "$old_nwd_probe" 2>&1)"; then
    fail "the old /tmp nwd baseline path unexpectedly passes the strict path model"
elif printf '%s' "$path_out" | grep -q "component '/tmp' is unsafe"; then
    pass "the old /tmp nwd baseline path is rejected by the strict path model"
else
    fail "the old /tmp nwd baseline path failed for an unexpected reason: ${path_out}"
fi
grep -qF 'qual_assert_private_dir "$TEST_DIR" "test directory" 0700' "$deploy" \
    && pass "deploy asserts the default mktemp test dir root:root 0700" \
    || fail "deploy trusts the default mktemp test dir without asserting ownership"
grep -qF 'qual_check_path "$TEST_DIR" "test directory"' "$deploy" \
    && grep -qF 'qual_ensure_root_dir "$TEST_DIR" "test directory" 0700' "$deploy" \
    && pass "deploy path-checks and root-creates a custom test dir" \
    || fail "deploy creates a custom test dir without the root-owned invariant"
if grep -qF 'if [ "$REUSE_TEST_DIR" = true ]' "$deploy"; then
    fail "deploy lets --reuse-test-dir bypass the test-dir ownership check"
else
    pass "deploy does not exempt --reuse-test-dir from ownership checks"
fi
if grep -qF 'chmod 0700 "$TEST_DIR"' "$deploy"; then
    fail "deploy still relies on a bare chmod for the test dir"
else
    pass "deploy no longer relies on a bare chmod for the test dir"
fi
grep -qF 'kept="${QUAL_DEPLOY_ROOT}/chv-qual-failed-$(basename "$TEST_DIR")"' "$deploy" \
    && pass "deploy preserves failed trees under the root-owned deployment root" \
    || fail "deploy failed-tree preservation is not under the deployment root"
if grep -qF 'kept="/tmp/chv-qual-failed-' "$deploy"; then
    fail "deploy still preserves failed trees under /tmp"
else
    pass "deploy no longer preserves failed trees under /tmp"
fi
grep -qF 'if [ -e "$kept" ] || [ -L "$kept" ]; then' "$deploy" \
    && pass "deploy refuses a pre-existing failed-test destination instead of writing through it" \
    || fail "deploy can write through a pre-existing failed-test destination"

# Major: fresh-host must validate a custom --evidence-dir before the first
# results write, and every base tarball extraction is root-owned.
grep -qF 'qual_check_path "$EVIDENCE_DIR" "evidence dir"' "$fresh" \
    && grep -qF 'qual_ensure_root_dir "$EVIDENCE_DIR" "evidence dir"' "$fresh" \
    && pass "fresh-host path-checks and root-creates the evidence dir" \
    || fail "fresh-host accepts an arbitrary --evidence-dir"
evidence_check_line="$(grep -n 'qual_check_path "$EVIDENCE_DIR"' "$fresh" | head -1 | cut -d: -f1)"
first_results_write="$(grep -n '> "$RESULTS"' "$fresh" | head -1 | cut -d: -f1)"
if [ -n "$evidence_check_line" ] && [ -n "$first_results_write" ] \
    && [ "$evidence_check_line" -lt "$first_results_write" ]; then
    pass "fresh-host validates the evidence dir before the first results write"
else
    fail "fresh-host writes results before validating --evidence-dir"
fi
if grep -qF 'mkdir -p "$EVIDENCE_DIR"' "$fresh"; then
    fail "fresh-host still creates --evidence-dir with a bare mkdir"
else
    pass "fresh-host never creates --evidence-dir with a bare mkdir"
fi
fresh_asserts="$(grep -cF 'qual_assert_root_owned_file "$BASE_TARBALL"' "$fresh" || true)"
if [ "$fresh_asserts" -ge 3 ]; then
    pass "fresh-host asserts the cached base tarball before every tar read/extract"
else
    fail "fresh-host has only ${fresh_asserts} cached-base assertions"
fi
clean_asserts="$(grep -cF 'qual_assert_root_owned_file "$BASE_TARBALL"' "${QUAL}/clean-install.sh" || true)"
if [ "$clean_asserts" -ge 2 ]; then
    pass "clean-install asserts the cached base tarball after creating and before extracting it"
else
    fail "clean-install has only ${clean_asserts} cached-base assertions"
fi
grep -qF 'qual_assert_root_owned_file "$BASE_TARBALL" "cached base tarball"' "${QUAL}/install-sh-leg.sh" \
    && grep -qF 'tar -C "$ROOT" -xzf "$BASE_TARBALL"' "${QUAL}/install-sh-leg.sh" \
    && pass "install-sh-leg asserts the cached base tarball before extraction" \
    || fail "install-sh-leg extracts the cached base tarball without an ownership check"
grep -qF 'qual_assert_root_owned_file "${ROOT}/root/${TARBALL_BASE}" "staged release tarball"' "${QUAL}/install-sh-leg.sh" \
    && grep -qF 'tar -xzf "${ROOT}/root/${TARBALL_BASE}" -C "$tmpdir"' "${QUAL}/install-sh-leg.sh" \
    && pass "install-sh-leg extracts the root-owned staged release tarball for parity" \
    || fail "install-sh-leg extracts an operator path as root for the parity check"

# Major: host-safety's --dump and CANDIDATE_SHA inputs.
host_safety="${QUAL}/host-safety.sh"
grep -qF 'DUMP_DIR="$(dirname -- "$DUMP_PATH")"' "$host_safety" \
    && grep -qF 'qual_check_path "$DUMP_DIR" "host-safety dump dir"' "$host_safety" \
    && grep -qF 'qual_ensure_root_dir "$DUMP_DIR" "host-safety evidence dir" 0755' "$host_safety" \
    && pass "host-safety validates and root-creates a custom dump directory" \
    || fail "host-safety creates a custom --dump directory without validation"
grep -qF 'qual_assert_root_owned_file "$DUMP_PATH" "host-safety dump"' "$host_safety" \
    && grep -qF 'qual_write_root_file "$DUMP_PATH" ""' "$host_safety" \
    && pass "host-safety refuses a foreign dump file and writes it root-owned" \
    || fail "host-safety writes a pre-existing --dump path directly"
grep -qF 'qual_assert_root_owned_file "${CHV_QUAL_ROOT}/bin/CANDIDATE_SHA" "candidate SHA marker"' "$host_safety" \
    && pass "host-safety asserts the CANDIDATE_SHA marker root-owned before reading it" \
    || fail "host-safety reads CANDIDATE_SHA without an ownership check"
if grep -qF 'mkdir -p "$(dirname "$DUMP_PATH")"' "$host_safety"; then
    fail "host-safety still creates the dump dir with a bare mkdir"
else
    pass "host-safety never creates the dump dir with a bare mkdir"
fi

# Minor: the patched guest image is root-written from a root-owned seed.
patch_script="${QUAL}/patch-guest-image.sh"
grep -qF 'qual_assert_root_owned_file "$SEED" "stock seed image"' "$patch_script" \
    && grep -qF 'qual_assert_root_owned_file "$OUT" "patched guest image"' "$patch_script" \
    && pass "patch-guest-image asserts the seed and reused output root-owned" \
    || fail "patch-guest-image consumes a seed/output without an ownership check"
[ "$(grep -cF 'qual_assert_root_owned_file "$OUT" "patched guest image"' "$patch_script" || true)" -ge 3 ] \
    && pass "patch-guest-image re-asserts the output after writing it" \
    || fail "patch-guest-image does not re-assert the written output"

# Nit: the staging comment must describe the new cache-input guarantee.
if grep -qF 'the pre-existing' "$fresh" && grep -qF 'deferred to #1033' "$fresh"; then
    fail "fresh-host still claims the qual-tree staging exposure is deferred"
else
    pass "fresh-host staging comment no longer defers the cache-input exposure"
fi
grep -qF 'cache input' "$fresh" \
    && pass "fresh-host comment describes the root-owned cache-input boundary" \
    || fail "fresh-host comment does not describe the cache-input boundary"

# Docs/CHANGELOG must state the owner-based policy and the cache caveat.
grep -qF 'not root-owned' "${REPO_ROOT}/CHANGELOG.md" \
    && pass "CHANGELOG records that any non-root-owned component is refused" \
    || fail "CHANGELOG still describes only chv-owned/chv-writable components"
grep -qF 'not owned by root' "${REPO_ROOT}/docs/release/self-hosted-runner-requirements.md" \
    && grep -qF 'does' "${REPO_ROOT}/docs/release/self-hosted-runner-requirements.md" \
    && grep -qF 'not** make previously `chv`-controlled bytes trustworthy' "${REPO_ROOT}/docs/release/self-hosted-runner-requirements.md" \
    && pass "runner requirements document the owner policy and non-trustworthy migrated caches" \
    || fail "runner requirements do not document the cache-ownership caveat"

# Behavioural check: list_failed_dirs must only discover root-owned exact-0700
# children of the validated deployment root. A root-owned 0700 decoy under
# chv-writable /tmp must be ignored, not treated as failed-test evidence.
list_fn="$(sed -n '/^list_failed_dirs()/,/^}/p' "$nightly")"
if [ -z "$list_fn" ]; then
    fail "could not extract list_failed_dirs for the behavioural check"
else
    probe_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    probe_root="${probe_base}/deployments"
    mkdir -m 0755 "$probe_root"
    probe="chv-qual-failed-invariants-$$-${RANDOM:-0}"
    probe_dir="${probe_root}/${probe}"
    mkdir -m 0700 "$probe_dir"
    # The old implementation searched /tmp with -user 0, so a meaningful
    # compatibility decoy must be root-owned. Hosted non-root CI cannot create
    # one; root-guard that leg instead of claiming a runner-owned decoy proves
    # anything about the /tmp trust boundary.
    tmp_decoy=""
    if [ "$(id -u)" -eq 0 ]; then
        tmp_decoy="$(mktemp -d "/tmp/${probe}.XXXXXXXX")"
        chown root:root "$tmp_decoy"
        chmod 0700 "$tmp_decoy"
        if [ "$(stat -c '%u:%a' "$tmp_decoy" 2>/dev/null)" != "0:700" ]; then
            fail "could not set up a root-owned 0700 /tmp decoy"
            rm -rf -- "$tmp_decoy"
            tmp_decoy=""
        fi
    fi
    list_out="$(QUAL_DEPLOY_ROOT="$probe_root" bash -c 'eval "$1"; list_failed_dirs' _ "$list_fn" 2>/dev/null)"
    if [ "$(stat -c '%u' "$probe_dir" 2>/dev/null)" = "0" ]; then
        if printf '%s\n' "$list_out" | grep -Fxq -- "$probe_dir"; then
            pass "failed-dir discovery accepts a root-owned 0700 directory under the deployment root"
        else
            fail "failed-dir discovery ignored a root-owned 0700 directory under the deployment root"
        fi
        chmod 0755 "$probe_dir"
        list_out="$(QUAL_DEPLOY_ROOT="$probe_root" bash -c 'eval "$1"; list_failed_dirs' _ "$list_fn" 2>/dev/null)"
        printf '%s\n' "$list_out" | grep -Fxq -- "$probe_dir" \
            && fail "failed-dir discovery accepted a root-owned 0755 directory" \
            || pass "failed-dir discovery refuses a root-owned directory with extra access"
    else
        if printf '%s\n' "$list_out" | grep -Fxq -- "$probe_dir"; then
            fail "failed-dir discovery accepted a runner-owned directory"
        else
            pass "failed-dir discovery refuses a runner-owned directory"
        fi
    fi
    if [ -n "$tmp_decoy" ]; then
        if printf '%s\n' "$list_out" | grep -Fxq -- "$tmp_decoy"; then
            fail "failed-dir discovery trusts a root-owned 0700 decoy under /tmp"
        else
            pass "failed-dir discovery ignores a root-owned 0700 decoy under /tmp"
        fi
    else
        printf 'skip: root-owned /tmp decoy leg requires root\n' >&2
    fi
    ln -s /etc/passwd "${probe_dir}.link" 2>/dev/null || true
    list_out="$(QUAL_DEPLOY_ROOT="$probe_root" bash -c 'eval "$1"; list_failed_dirs' _ "$list_fn" 2>/dev/null)"
    if printf '%s\n' "$list_out" | grep -Fq -- "${probe_dir}.link"; then
        fail "failed-dir discovery followed a symlink"
    else
        pass "failed-dir discovery never follows a symlink entry"
    fi
    rm -rf -- "$probe_base"
    [ -z "$tmp_decoy" ] || rm -rf -- "$tmp_decoy"
fi

# Behavioural check: preserve_failed_dirs must keep non-secret diagnostics but
# never publish deployment.map (ADMIN_PASSWORD), *.toml (JWT secret), or key
# material into the world-readable artifact. The copy filter runs against a
# user-owned temp tree by stubbing list_failed_dirs/qual_ensure_root_dir, so it
# is exercised in hosted CI (uid 1001) as well as on the root runner.
preserve_fn="$(sed -n '/^preserve_failed_dirs()/,/^}/p' "$nightly")"
if [ -z "$preserve_fn" ]; then
    fail "could not extract preserve_failed_dirs for the secret-exclusion check"
else
    preserve_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    failed_tree="${preserve_base}/chv-qual-failed-probe"
    preserve_artifacts="${preserve_base}/artifacts"
    mkdir -p "$failed_tree" "$preserve_artifacts"
    printf 'ADMIN_PASSWORD=TOPSECRET\n' > "$failed_tree/deployment.map"
    printf 'jwt_secret=SECRET\n' > "$failed_tree/controlplane.toml"
    printf 'vm boot log\n' > "$failed_tree/vm.log"
    printf '{"result":"ok"}\n' > "$failed_tree/results.jsonl"
    printf 'state\n' > "$failed_tree/host-state.txt"
    # Denylist probes that would match the selector by extension but must be
    # filtered by the copy-site name check regardless of the selector.
    printf 'denylisted-secret-log\n' > "$failed_tree/secret.log"
    printf 'denylisted-token-jsonl\n' > "$failed_tree/agent-token.jsonl"
    printf 'denylisted-id-log\n' > "$failed_tree/id_ed25519.log"
    printf 'key\n' > "$failed_tree/tls.key"
    printf 'pem\n' > "$failed_tree/client.pem"
    printf 'cert\n' > "$failed_tree/client.crt"
    printf 'p12\n' > "$failed_tree/bundle.p12"
    bash -c '
        eval "$1"
        failed_dir="$2"
        QUAL_ARTIFACT_ROOT="$3"
        list_failed_dirs() { printf "%s\n" "$failed_dir"; }
        qual_ensure_root_dir() { mkdir -p -- "$1"; }
        preserve_failed_dirs "" "probe"
    ' _ "$preserve_fn" "$failed_tree" "$preserve_artifacts" >/dev/null 2>&1
    preserve_dest="${preserve_artifacts}/failed/probe/$(basename "$failed_tree")"
    if [ -f "$preserve_dest/vm.log" ] \
        && grep -qx 'vm boot log' "$preserve_dest/vm.log" \
        && [ -f "$preserve_dest/results.jsonl" ] \
        && grep -q '"result":"ok"' "$preserve_dest/results.jsonl" \
        && [ -f "$preserve_dest/host-state.txt" ]; then
        pass "failed-tree preservation keeps non-secret logs/state"
    else
        fail "failed-tree preservation dropped non-secret logs/state"
    fi
    if [ -e "$preserve_dest/deployment.map" ] \
        || find "$preserve_artifacts" \
            \( -name 'deployment.map' -o -name '*.toml' \) -print -quit 2>/dev/null \
            | grep -q . \
        || grep -Rq 'TOPSECRET' "$preserve_artifacts" 2>/dev/null \
        || grep -Rq 'jwt_secret=SECRET' "$preserve_artifacts" 2>/dev/null; then
        fail "failed-tree preservation published deployment.map/TOML secrets"
    else
        pass "failed-tree preservation excludes deployment.map/TOML secrets"
    fi
    preserve_leak=false
    for secret_name in tls.key client.pem client.crt bundle.p12 id_ed25519.log \
        secret.log agent-token.jsonl; do
        if [ -e "$preserve_dest/$secret_name" ]; then
            preserve_leak=true
            fail "failed-tree preservation published key/secret material ${secret_name}"
        fi
    done
    if grep -Rq -- 'denylisted-' "$preserve_artifacts" 2>/dev/null; then
        preserve_leak=true
        fail "failed-tree copy-site denylist accepted a secret-named selector match"
    fi
    if [ "$preserve_leak" = false ]; then
        pass "failed-tree copy-site denylist excludes key/token/secret names"
    fi
    rm -rf -- "$preserve_base"
fi

# Behavioural check: qual_assert_root_owned_file refuses a wrong-owner file, a
# symlink, and a group/other-writable file.
if [ "$(id -u)" -eq 0 ] && id nobody >/dev/null 2>&1; then
    assert_probe="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    bad_file="${assert_probe}/foreign"
    : > "$bad_file"
    chown nobody:nogroup "$bad_file" 2>/dev/null || chown nobody:nobody "$bad_file"
    chmod 0644 "$bad_file"
    set +e
    assert_out="$(bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_assert_root_owned_file "$2" "probe"
        ' _ "${QUAL}/lib.sh" "$bad_file" 2>&1)"
    assert_rc=$?
    set -e
    if [ "$assert_rc" -ne 0 ] && printf '%s' "$assert_out" | grep -q 'not root-owned'; then
        pass "root-owned artifact assertion refuses a foreign-owned file"
    else
        fail "root-owned artifact assertion accepted a foreign-owned file (rc=${assert_rc}): ${assert_out}"
    fi
    ln -s /etc/passwd "${assert_probe}/link"
    set +e
    assert_out="$(bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_assert_root_owned_file "$2" "probe"
        ' _ "${QUAL}/lib.sh" "${assert_probe}/link" 2>&1)"
    assert_rc=$?
    set -e
    if [ "$assert_rc" -ne 0 ] && printf '%s' "$assert_out" | grep -q 'not a regular file'; then
        pass "root-owned artifact assertion refuses a symlink"
    else
        fail "root-owned artifact assertion accepted a symlink (rc=${assert_rc}): ${assert_out}"
    fi
    good_file="${assert_probe}/root-file"
    : > "$good_file"
    chmod 0644 "$good_file"
    set +e
    assert_out="$(bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_assert_root_owned_file "$2" "probe"
        ' _ "${QUAL}/lib.sh" "$good_file" 2>&1)"
    assert_rc=$?
    set -e
    if [ "$assert_rc" -eq 0 ] && [ -z "$assert_out" ]; then
        pass "root-owned artifact assertion accepts a root:root 0644 file in a root-owned tree"
    else
        fail "root-owned artifact assertion rejected a valid root-owned file (rc=${assert_rc}): ${assert_out}"
    fi
    rm -rf -- "$assert_probe"
else
    printf 'skip: foreign-owner/symlink artifact legs require root and a nobody account\n' >&2
fi

# Behavioural check: qual_ensure_root_dir creates the whole missing chain
# root:root with the requested mode and rejects a symlink leaf.
if [ "$(id -u)" -eq 0 ]; then
    ensure_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    set +e
    ensure_out="$(bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_ensure_root_dir "$2" "probe chain" 0700
        ' _ "${QUAL}/lib.sh" "${ensure_base}/a/b" 2>&1)"
    ensure_rc=$?
    set -e
    parent_mode="$(stat -c '%a' "${ensure_base}/a" 2>/dev/null || true)"
    if [ "$ensure_rc" -eq 0 ] \
        && [ "$(stat -c '%u' "${ensure_base}/a")" = "0" ] \
        && [ -n "$parent_mode" ] && (( (8#$parent_mode & 8#022) == 0 )) \
        && [ "$(stat -c '%u:%g:%a' "${ensure_base}/a/b")" = "0:0:700" ]; then
        pass "qual_ensure_root_dir creates root-owned non-writable parents and a root:root 0700 leaf"
    else
        fail "qual_ensure_root_dir chain creation failed (rc=${ensure_rc}): ${ensure_out}"
    fi
    ln -s /etc "${ensure_base}/link"
    set +e
    ensure_out="$(bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_ensure_root_dir "$2" "probe symlink" 0700
        ' _ "${QUAL}/lib.sh" "${ensure_base}/link" 2>&1)"
    ensure_rc=$?
    set -e
    if [ "$ensure_rc" -ne 0 ] && printf '%s' "$ensure_out" | grep -q 'symlink'; then
        pass "qual_ensure_root_dir refuses a symlink leaf"
    else
        fail "qual_ensure_root_dir accepted a symlink leaf (rc=${ensure_rc}): ${ensure_out}"
    fi
    rm -rf -- "$ensure_base"
else
    printf 'skip: root:root chain-creation leg requires root\n' >&2
fi

# ---------------------------------------------------------------------------
# Re-review (#1044 round 3): reused-dir symlink write-through, artifact roots,
# dangling base-tarball symlinks
# ---------------------------------------------------------------------------
grep -q '^qual_assert_tree_root_owned()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the recursive root-owned tree assertion" \
    || fail "lib.sh lacks qual_assert_tree_root_owned"
grep -q '^qual_unlink_output()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the unlink-before-write output helper" \
    || fail "lib.sh lacks qual_unlink_output"
grep -qF 'local dest="$1" content="$2" mode="${3:-0644}"' "${QUAL}/lib.sh" \
    && pass "qual_write_root_file supports a caller-selected mode (0600 secrets)" \
    || fail "qual_write_root_file cannot write a 0600 secret"

# deploy.sh must recursively validate a pre-existing custom TEST_DIR before the
# non-empty/reuse check and before any output is written.
grep -qF 'qual_assert_tree_root_owned "$TEST_DIR" "test directory"' "$deploy" \
    && pass "deploy recursively validates an existing/reused test dir" \
    || fail "deploy trusts an existing/reused test dir with planted entries"
tree_line="$(grep -n 'qual_assert_tree_root_owned "$TEST_DIR"' "$deploy" | head -1 | cut -d: -f1)"
reuse_line="$(grep -n 'if \[ -d "$TEST_DIR" \] && \[ "$REUSE_TEST_DIR" != true \]' "$deploy" | head -1 | cut -d: -f1)"
baseline_line="$(grep -n 'qual_unlink_output "${TEST_DIR}/links.before"' "$deploy" | head -1 | cut -d: -f1)"
if [ -n "$tree_line" ] && [ -n "$reuse_line" ] && [ -n "$baseline_line" ] \
    && [ "$tree_line" -lt "$reuse_line" ] && [ "$tree_line" -lt "$baseline_line" ]; then
    pass "deploy tree validation precedes the reuse check and the first output write"
else
    fail "deploy can reuse/write a test dir before the recursive validation"
fi

# Root-generated files are unlinked before the first truncating write.
deploy_unlinks="deployment.map controlplane.toml agent.toml stord.toml nwd.toml \
links.before nft-tables.before nwd-runtime-dir.before netns.before"
if grep -qF 'qual_unlink_output "$MAP_FILE" "deployment map"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/controlplane.toml" "control-plane config"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/agent.toml" "agent config"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/stord.toml" "stord config"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/nwd.toml" "nwd config"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/links.before" "links baseline"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/nft-tables.before" "nft baseline"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/nwd-runtime-dir.before" "nwd runtime-dir baseline"' "$deploy" \
    && grep -qF 'qual_unlink_output "${TEST_DIR}/netns.before" "netns baseline"' "$deploy"; then
    pass "deploy unlinks every fixed-name root output before writing it (${deploy_unlinks})"
else
    fail "deploy can truncate a pre-existing symlink at a fixed output path"
fi
grep -qF 'rm -rf -- "$certs_dir" "$logs_dir"' "$deploy" \
    && grep -qF 'qual_ensure_root_dir "$certs_dir" "certificate dir" 0755' "$deploy" \
    && grep -qF 'qual_ensure_root_dir "$logs_dir" "log dir" 0755' "$deploy" \
    && pass "deploy recreates certs/logs root-owned instead of writing through leftovers" \
    || fail "deploy writes certs/logs into a pre-existing directory"
grep -qF 'qual_write_root_file "${agent_dir}/bootstrap-token" "$BOOTSTRAP_TOKEN" 0600' "$deploy" \
    && grep -qF 'qual_write_root_file "$MIGRATION_SIGNING_SECRET_FILE"' "$deploy" \
    && pass "deploy writes bootstrap/migration secrets exclusively as root 0600" \
    || fail "deploy still writes a secret through a pre-existing path"
grep -qF 'qual_assert_root_owned_file "$MAP_FILE" "deployment map"' "$deploy" \
    && pass "deploy asserts the final deployment map root-owned 0600" \
    || fail "deploy does not assert the deployment map after writing"
grep -qF 'rm -rf -- "$QUAL_CHVCTL_CONFIG_DIR"' "$deploy" \
    && grep -qF 'qual_ensure_root_dir "$QUAL_CHVCTL_CONFIG_DIR" "chvctl config dir" 0700' "$deploy" \
    && pass "deploy replaces the chvctl credential store root-owned 0700" \
    || fail "deploy reuses a pre-existing chvctl credential store"

# nightly-run.sh: recursive artifact-root validation + unlink/recreate outputs.
grep -qF 'qual_assert_tree_root_owned "$QUAL_ARTIFACT_ROOT" "artifact root"' "$nightly" \
    && pass "nightly recursively validates an existing artifact root" \
    || fail "nightly trusts an existing artifact root with planted entries"
nightly_tree_line="$(grep -n 'qual_assert_tree_root_owned "$QUAL_ARTIFACT_ROOT"' "$nightly" | head -1 | cut -d: -f1)"
nightly_results_line="$(grep -n 'qual_unlink_output "$RESULT_FILE"' "$nightly" | head -1 | cut -d: -f1)"
if [ -n "$nightly_tree_line" ] && [ -n "$nightly_results_line" ] \
    && [ "$nightly_tree_line" -lt "$nightly_results_line" ]; then
    pass "nightly validates the artifact tree before unlinking/writing outputs"
else
    fail "nightly writes an artifact output before the recursive tree check"
fi
grep -qF 'qual_unlink_output "$RESULT_FILE" "results file"' "$nightly" \
    && grep -qF 'qual_unlink_output "$SUMMARY_FILE" "summary file"' "$nightly" \
    && grep -qF 'rm -rf -- "$LOG_DIR"' "$nightly" \
    && grep -qF 'qual_ensure_root_dir "$LOG_DIR" "artifact log dir"' "$nightly" \
    && pass "nightly unlinks results/summary and recreates logs before writing" \
    || fail "nightly can truncate planted results/summary/log entries"
grep -qF 'if [ -L "$LANE_LOCK" ] || { [ -e "$LANE_LOCK" ] && [ ! -f "$LANE_LOCK" ]; }; then' "$nightly" \
    && grep -qF 'qual_assert_root_owned_file "$LANE_LOCK" "lane lock file"' "$nightly" \
    && pass "nightly refuses a symlinked/special lane lock without unlinking the live lock" \
    || fail "nightly follows a pre-existing lane-lock symlink"

# Cached base tarball: assert any existing entry (including empty/dangling)
# before the create branch, and unlink before the create itself.
for f in clean-install.sh fresh-host.sh; do
    grep -qF 'if [ -e "$BASE_TARBALL" ] || [ -L "$BASE_TARBALL" ]; then' "${QUAL}/${f}" \
        && grep -qF 'qual_assert_root_owned_file "$BASE_TARBALL" "cached base tarball"' "${QUAL}/${f}" \
        && pass "${f} asserts an empty/dangling cached base tarball before creating" \
        || fail "${f} gates the base-tarball assertion on [ -s ]"
    grep -qF 'qual_unlink_output "$BASE_TARBALL" "cached base tarball"' "${QUAL}/${f}" \
        && pass "${f} unlinks the cached base path before tar creates it" \
        || fail "${f} can create the cached base through a planted symlink"
    grep -qF 'rm -rf -- "${CHV_QUAL_ROOT}/nspawn-base"' "${QUAL}/${f}" \
        && pass "${f} clears the debootstrap staging tree before writing it" \
        || fail "${f} can debootstrap through a planted nspawn-base entry"
done

# Behavioural: recursive tree validation refuses planted deployment.map/certs
# symlinks, and unlink-before-write never touches the victim.
if [ "$(id -u)" -eq 0 ]; then
    tree_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    victim="${tree_base}/victim"
    printf 'do-not-touch\n' > "$victim"
    tree_dir="${tree_base}/reused"
    mkdir -p "$tree_dir/certs-root" "$tree_dir/guide"
    : > "$tree_dir/certs-root/ca.crt"
    : > "$tree_dir/links.before"
    chmod 0644 "$tree_dir/certs-root/ca.crt" "$tree_dir/links.before"
    run_tree_check() {
        bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_assert_tree_root_owned "$2" "reused test dir"
        ' _ "${QUAL}/lib.sh" "$1" 2>&1
    }
    if run_tree_check "$tree_dir" >/dev/null 2>&1; then
        pass "recursive tree check accepts a clean root-owned reused deployment tree"
    else
        fail "recursive tree check rejected a clean root-owned deployment tree"
    fi
    ln -s "$victim" "$tree_dir/deployment.map"
    set +e
    tree_out="$(run_tree_check "$tree_dir")"
    tree_rc=$?
    set -e
    if [ "$tree_rc" -ne 0 ] && printf '%s' "$tree_out" | grep -q 'deployment.map.*symlink'; then
        pass "recursive tree check refuses a reused-dir deployment.map symlink"
    else
        fail "recursive tree check accepted a deployment.map symlink (rc=${tree_rc}): ${tree_out}"
    fi
    rm -f "$tree_dir/deployment.map"
    ln -s "$victim" "$tree_dir/certs"
    set +e
    tree_out="$(run_tree_check "$tree_dir")"
    tree_rc=$?
    set -e
    if [ "$tree_rc" -ne 0 ] && printf '%s' "$tree_out" | grep -q 'certs.*symlink'; then
        pass "recursive tree check refuses a reused-dir certs symlink"
    else
        fail "recursive tree check accepted a certs symlink (rc=${tree_rc}): ${tree_out}"
    fi
    rm -f "$tree_dir/certs"
    : > "$tree_dir/group-writable"
    chmod 0664 "$tree_dir/group-writable"
    set +e
    tree_out="$(run_tree_check "$tree_dir")"
    tree_rc=$?
    set -e
    if [ "$tree_rc" -ne 0 ] && printf '%s' "$tree_out" | grep -q 'group-writable'; then
        pass "recursive tree check refuses a group-writable reused-dir entry"
    else
        fail "recursive tree check accepted a group-writable entry (rc=${tree_rc}): ${tree_out}"
    fi
    rm -f "$tree_dir/group-writable"
    : > "$tree_dir/other-writable"
    chmod 0646 "$tree_dir/other-writable"
    set +e
    tree_out="$(run_tree_check "$tree_dir")"
    tree_rc=$?
    set -e
    if [ "$tree_rc" -ne 0 ] && printf '%s' "$tree_out" | grep -q 'other-writable'; then
        pass "recursive tree check refuses an other-writable reused-dir entry"
    else
        fail "recursive tree check accepted an other-writable entry (rc=${tree_rc}): ${tree_out}"
    fi
    rm -f "$tree_dir/other-writable"
    # Candidate-owned VM runtime dirs are root:chv-stord 0775 by design. The
    # documented agent/vms exception keeps legitimate reuse working while
    # still refusing symlinks inside it.
    run_candidate_tree_check() {
        bash -c '
            qual_die() { printf "%s\n" "$*" >&2; exit 1; }
            source "$1"
            qual_assert_tree_root_owned "$2" "reused test dir" "$3"
        ' _ "${QUAL}/lib.sh" "$1" "$2" 2>&1
    }
    mkdir -p "$tree_dir/agent/vms/vm-1"
    chmod 0775 "$tree_dir/agent/vms/vm-1"
    set +e
    tree_out="$(run_tree_check "$tree_dir")"
    tree_rc=$?
    set -e
    if [ "$tree_rc" -ne 0 ]; then
        pass "strict tree check still refuses a group-writable candidate VM dir"
    else
        fail "strict tree check accepted a group-writable candidate VM dir"
    fi
    if run_candidate_tree_check "$tree_dir" "${tree_dir}/agent/vms" >/dev/null 2>&1; then
        pass "documented agent/vms exception accepts a clean root:chv-stord 0775 VM dir"
    else
        fail "documented agent/vms exception rejected a legitimate candidate VM dir"
    fi
    ln -s "$victim" "$tree_dir/agent/vms/vm-1/disk.img"
    set +e
    tree_out="$(run_candidate_tree_check "$tree_dir" "${tree_dir}/agent/vms")"
    tree_rc=$?
    set -e
    if [ "$tree_rc" -ne 0 ] && printf '%s' "$tree_out" | grep -q 'symlink'; then
        pass "agent/vms exception still refuses a symlink inside the VM dir"
    else
        fail "agent/vms exception accepted a symlink (rc=${tree_rc}): ${tree_out}"
    fi
    rm -f "$tree_dir/agent/vms/vm-1/disk.img"
    rm -rf "$tree_dir/agent"
    if id nobody >/dev/null 2>&1; then
        : > "$tree_dir/foreign"
        chown nobody:nogroup "$tree_dir/foreign" 2>/dev/null || chown nobody:nobody "$tree_dir/foreign"
        chmod 0644 "$tree_dir/foreign"
        set +e
        tree_out="$(run_tree_check "$tree_dir")"
        tree_rc=$?
        set -e
        if [ "$tree_rc" -ne 0 ] && printf '%s' "$tree_out" | grep -q 'not root-owned'; then
            pass "recursive tree check refuses a foreign-owned reused-dir entry"
        else
            fail "recursive tree check accepted a foreign-owned entry (rc=${tree_rc}): ${tree_out}"
        fi
        rm -f "$tree_dir/foreign"
    fi
    if [ "$(cat "$victim")" = "do-not-touch" ]; then
        pass "recursive tree refusal never writes through the planted symlinks"
    else
        fail "recursive tree refusal modified the symlink victim"
    fi
    rm -rf -- "$tree_base"
else
    printf 'skip: recursive reused-tree behavioural legs require root\n' >&2
fi

# Behavioural: unlink-before-write and the 0600 writer never follow a symlink.
out_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
out_victim="${out_base}/victim"
printf 'victim-original\n' > "$out_victim"
out_link="${out_base}/summary.md"
ln -s "$out_victim" "$out_link"
set +e
bash -c '
    qual_die() { printf "%s\n" "$*" >&2; exit 1; }
    source "$1"
    qual_unlink_output "$2" "summary file"
' _ "${QUAL}/lib.sh" "$out_link" 2>/dev/null
unlink_rc=$?
set -e
printf '# new summary\n' > "$out_link"
if [ "$unlink_rc" -eq 0 ] && [ ! -L "$out_link" ] \
    && [ "$(cat "$out_victim")" = "victim-original" ] \
    && grep -q 'new summary' "$out_link"; then
    pass "unlinking summary.md before writing leaves a symlink victim untouched"
else
    fail "unlink-before-write followed the summary.md symlink victim (rc=${unlink_rc})"
fi
mkdir -p "${out_base}/dir-output"
set +e
bash -c '
    qual_die() { printf "%s\n" "$*" >&2; exit 1; }
    source "$1"
    qual_unlink_output "$2" "dir output"
' _ "${QUAL}/lib.sh" "${out_base}/dir-output" >/dev/null 2>&1
dir_rc=$?
set -e
if [ "$dir_rc" -ne 0 ]; then
    pass "unlink-before-write refuses a directory where a file is expected"
else
    fail "unlink-before-write accepted a directory output path"
fi
rm -rf -- "$out_base"

if [ "$(id -u)" -eq 0 ]; then
    secret_base="$(mktemp -d "${REPO_ROOT}/.qual-invariants.XXXXXX")"
    secret_path="${secret_base}/token"
    bash -c '
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        source "$1"
        qual_write_root_file "$2" "s3cret" 0600
    ' _ "${QUAL}/lib.sh" "$secret_path" || fail "qual_write_root_file 0600 failed"
    if [ "$(stat -c '%u:%g:%a' "$secret_path" 2>/dev/null)" = "0:0:600" ] \
        && [ "$(cat "$secret_path")" = "s3cret" ]; then
        pass "qual_write_root_file writes a root:root 0600 secret"
    else
        fail "qual_write_root_file did not produce a root:root 0600 secret"
    fi
    # Dangling cached-base symlink: assert refuses instead of following/creating
    # the target.
    dangling_victim="${secret_base}/missing-victim"
    ln -s "$dangling_victim" "${secret_base}/base.tar.gz"
    set +e
    bash -c '
        qual_die() { printf "%s\n" "$*" >&2; exit 1; }
        source "$1"
        qual_assert_root_owned_file "$2" "cached base tarball"
    ' _ "${QUAL}/lib.sh" "${secret_base}/base.tar.gz" >/dev/null 2>&1
    dangling_rc=$?
    set -e
    if [ "$dangling_rc" -ne 0 ] && [ ! -e "$dangling_victim" ]; then
        pass "a dangling cached-base symlink is refused and its target is not created"
    else
        fail "a dangling cached-base symlink was accepted or its target was created"
    fi
    rm -rf -- "$secret_base"
else
    printf 'skip: 0600 writer/dangling-symlink legs require root\n' >&2
fi

# ---------------------------------------------------------------------------
# 7. Stage C window-host ownership refusal
# ---------------------------------------------------------------------------
# A host claimed for the Stage C window must be refused by the qualification
# entry points before any mutation. Keep the shared helper (delegating to the
# guard CLI's fd-relative, no-symlink path walk), strict env/default handling,
# and all three entry-point calls pinned.
grep -q '^qual_refuse_if_window_host()' "${QUAL}/lib.sh" \
    && pass "lib.sh defines the shared window-host refusal helper" \
    || fail "lib.sh lost qual_refuse_if_window_host"
grep -q 'CHV_WINDOW_HOST_MARKER-/run/chv/window-host.lock' "${QUAL}/lib.sh" \
    && pass "qual window-host helper honors CHV_WINDOW_HOST_MARKER (empty override fail-closed) with the default marker" \
    || fail "qual window-host helper lost the env override or default marker"
grep -q 'window-host-guard.py' "${QUAL}/lib.sh" \
    && grep -q 'assert-lab-allowed' "${QUAL}/lib.sh" \
    && grep -qF -- '--marker "$marker"' "${QUAL}/lib.sh" \
    && pass "qual window-host helper delegates to the guard CLI fd-relative path validation" \
    || fail "qual window-host helper lost guard-CLI path validation delegation"
if grep -Fq '[ -e "$marker" ] || [ -L "$marker" ]' "${QUAL}/lib.sh"; then
    fail "qual window-host helper reverted to path-based -e/-L inspection"
else
    pass "qual window-host helper does not use path-based -e/-L inspection"
fi
grep -q 'host reserved for the Stage C window' "${QUAL}/lib.sh" \
    && grep -q 'must use a separate host' "${QUAL}/lib.sh" \
    && pass "qual window-host refusal message names the Stage C window and separate-host requirement" \
    || fail "qual window-host refusal message lost its Stage C/separate-host wording"
for entry in nightly-run.sh deploy.sh env-preflight.sh; do
    grep -q '^qual_refuse_if_window_host$' "${QUAL}/${entry}" \
        && pass "${entry} refuses a claimed window host" \
        || fail "${entry} lost the qual_refuse_if_window_host call"
done

qual_refusal_tmp="$(mktemp -d "${TMPDIR:-/tmp}/qual-window-host.XXXXXX")"
trap 'rm -rf -- "$qual_refusal_tmp"' EXIT
printf '{}\n' > "${qual_refusal_tmp}/window-host.lock"
ln -s "${qual_refusal_tmp}/missing-target" "${qual_refusal_tmp}/broken-window-host.lock"
mkdir "${qual_refusal_tmp}/dir-window-host.lock"
mkdir "${qual_refusal_tmp}/real-parent"
ln -s "${qual_refusal_tmp}/real-parent" "${qual_refusal_tmp}/link-parent"
run_qual_refusal() {
    local marker="$1" err="$2"
    bash -c '
        source "$1"
        qual_die() { printf "DIE:%s\n" "$*" >&2; exit 1; }
        CHV_WINDOW_HOST_MARKER="$2" qual_refuse_if_window_host
    ' _ "${QUAL}/lib.sh" "$marker" >/dev/null 2>"$err"
}
assert_qual_refusal() {
    local label="$1" marker="$2"
    local err="${qual_refusal_tmp}/${label}.err"
    if run_qual_refusal "$marker" "$err"; then
        fail "qual window-host helper accepted ${label} marker path"
    elif grep -q 'Stage C window' "$err" \
        && grep -q 'separate host' "$err"; then
        pass "qual window-host helper refuses ${label} marker path"
    else
        fail "qual window-host helper did not refuse ${label} marker path clearly"
    fi
}
assert_qual_refusal present "${qual_refusal_tmp}/window-host.lock"
assert_qual_refusal dangling-symlink "${qual_refusal_tmp}/broken-window-host.lock"
assert_qual_refusal directory "${qual_refusal_tmp}/dir-window-host.lock"
assert_qual_refusal relative "relative/window-host.lock"
assert_qual_refusal double-slash "${qual_refusal_tmp}//window-host.lock"
assert_qual_refusal dotdot "${qual_refusal_tmp}/../$(basename "$qual_refusal_tmp")/window-host.lock"
assert_qual_refusal symlink-parent "${qual_refusal_tmp}/link-parent/window-host.lock"
assert_qual_refusal empty-env ""
if run_qual_refusal "${qual_refusal_tmp}/absent.lock" "${qual_refusal_tmp}/absent.err" \
    && [ ! -s "${qual_refusal_tmp}/absent.err" ]; then
    pass "qual window-host helper allows a host with no marker"
else
    fail "qual window-host helper refused a host with no marker"
fi

exit "$rc"

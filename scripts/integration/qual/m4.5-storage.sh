#!/usr/bin/env bash
# ---------------------------------------------------------------------------
# M4.5 — Storage qualification on real KVM (nested)
#
# The prompt's reusable storage contract
#   validate → provision/consume → attach → guest write/read →
#   restart/interruption → recover → detach → cleanup → repeat
# for the two DECLARED storage profiles:
#
#   local file  — the VM-integrated path (the only profile an operator
#                 can reach today): BFF vm create seeds the boot volume
#                 (qcow2 → raw conversion), stord opens/attaches it,
#                 cloud-init writes a marker from inside the guest, a
#                 stop/start cycle proves the bytes survived (read-back
#                 on the next boot), a stord SIGKILL proves the running
#                 VM survives the daemon's death and the supervisor's
#                 replacement serves NEW provisioning, snapshot/clone
#                 assert the E04 truth (ACCEPTED on core-managed nodes:
#                 the CP journals SnapshotVolume/CloneVolume, the agent
#                 translates them to Core operations, the executor runs
#                 the stord prepare call, and the artifact materializes;
#                 restore/delete-snapshot remain refused pre-journal),
#                 and VM delete closes the stord session.
#
#   LVM         — TWO legs since #379:
#                 (stord layer, Leg F) the LVMBackend's real contract
#                 (open/export, block write/read, COW snapshot, clone,
#                 resize, read-only policy, health, and — new in #379
#                 DP2 — create-on-open provisioning of an absent LV)
#                 via the root-gated integration tests in
#                 crates/chv-stord-backends/tests/lvm_real.rs (the
#                 host-safety pattern: harness provisions the VG, runs
#                 the built test binary, asserts no residue);
#                 (VM-integrated, Leg G) the node's stord flips to
#                 backend_type=lvm (operator stord.toml via the #385
#                 stord_config_path pass-through, agent restarted so it
#                 re-parses the same file — DP4 inventory + DP5 locator
#                 shaping), a storage_class=lvm VM create provisions its
#                 boot LV via DP2 create-on-open. Create requests Running
#                 (#1036), so the harness settles that task, explicitly
#                 stops the create-time VMM, proves the LV has no OFD lock,
#                 and only then seeds it out-of-band (qemu-img convert onto
#                 the LV — LVM has no seed path by design). The guest then
#                 boots/writes/persists through the dm-path locator the
#                 device_allowlist admits.
#
# Layer truths this scenario records (not works around):
#   - The VM-integrated LVM path exists since #379 (DP1/DP2/DP5): a
#     class-carrying disk dispatches to the LVM backend, the open
#     locator is shaped /dev/mapper/{vg}-{vid} (the device_allowlist's
#     dm-path shape), and LVMBackend::open provisions an absent LV when
#     the open carries size_bytes. LVM remains SEED-LESS: image seeding
#     is out-of-band (qemu-img convert onto the LV — the documented
#     operator model, docs/OPERATIONS.md), and LV reclamation on VM
#     delete is out-of-band too (stord closes the session but never
#     lvremoves — Leg G asserts and cleans up).
#   - VM create makes exactly ONE boot volume (no data volumes, no
#     standalone volume-create API) — the contract's "guest write/read"
#     is proven on the boot volume (vda).
#   - Snapshot/clone of a RUNNING VM's volume has no guest freeze; this
#     scenario snapshots a STOPPED VM (deterministic content). The
#     running-VM consistency question is recorded, not claimed. (At the
#     LVM layer both snapshot and clone are `lvcreate -s` COW snapshots
#     — point-in-time INDEPENDENT views, not full block copies; the
#     lvm_real tests pin the independence, not a copy mechanism.)
#
# Non-claims (inherited): Ceph RBD and iSCSI are declared non-scope
# (declaration §3). Coexistence residue beyond this scenario's own
# artifacts is not claimed.
#
# Run via deploy.sh --exec (as root, on the qualification host):
#   sudo env "PATH=$PATH" GUEST_IMAGE=noble-qual-patched.img \
#     ./scripts/integration/qual/deploy.sh --exec \
#     ./scripts/integration/qual/m4.5-storage.sh
# ---------------------------------------------------------------------------

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "${SCRIPT_DIR}/lib.sh"

# --- deployment map (set by deploy.sh --exec) ---
for var in QUAL_TEST_DIR QUAL_NODE_ID QUAL_AGENT_DIR QUAL_LOGS_DIR \
    QUAL_BINARY_DIR QUAL_BFF_URL QUAL_CHVCTL QUAL_CHVCTL_CONFIG_DIR \
    QUAL_CP_PID QUAL_STORD_PID QUAL_NWD_PID QUAL_AGENT_PID \
    QUAL_DB QUAL_NETWORK_CIDR; do
    [ -n "${!var:-}" ] || qual_die "${var} not set — run via deploy.sh --exec"
done

VMS_DIR="${QUAL_AGENT_DIR}/vms"
STORD_DIR="${QUAL_TEST_DIR}/stord"          # deploy's stord runtime_dir
STORD_DB="${STORD_DIR}/stord.db"
CORE_DB="${QUAL_AGENT_DIR}/core.db"         # Core authority journal (E04)
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
DEFAULT_NET="default"                       # network REFERENCE for vm create
GUEST_IMAGE_PATH="${QUAL_GUEST_IMAGE_PATH:-/var/lib/chv-qual/images/noble-qual-patched.img}"

BOOT_TIMEOUT=420        # kernel banner after vm start (nested-virt margin)
CREATE_TASK_TIMEOUT=900 # BFF create is async and now includes the #1036 boot
LOGIND_TIMEOUT=180      # logind lines after the banner
STOP_TIMEOUT=240        # graceful stop
STORD_RESTART_TIMEOUT=90  # agent supervisor restart of a killed stord
DISPATCH_TIMEOUT=60     # journaled intent → observable host effect
E04_ARTIFACT_TIMEOUT=600 # snapshot/clone copy → artifact on disk (full raw
                         # boot-volume copy; lab-lane convergence bound)
LVM_VG="chvqual-m45"    # disposable VG for the LVM leg (FIXED name: single-
                        # run assumption — two concurrent scenarios on one
                        # host would collide on vgcreate/lvcreate and a
                        # dying run's vgremove could tear down the other's
                        # VG. The fixed name doubles as stale-VG recovery:
                        # a leftover chvqual-m45 from an aborted run is
                        # removed by this run's cleanup.)
LVM_BACKING_MB=256      # loopback PV size (sparse file)
LVM_VG_G="chvqual-m45g" # Leg G's OWN VG (distinct from Leg F's so neither
                        # leg's teardown can touch the other's; same
                        # fixed-name/single-run reasoning as LVM_VG)
LVM_BACKING_GB_G=6      # Leg G loopback PV size (sparse): the guest image's
                        # VIRTUAL size is 3.5 GiB, so the LV must be ≥ 4 GiB
                        # for the out-of-band raw convert to fit

# Persistent evidence artifacts (deploy.sh removes TEST_DIR on success).
EVIDENCE_DIR="${CHV_QUAL_ROOT:-/var/lib/chv-qual}/m4.5-artifacts"
qual_ensure_root_dir "$EVIDENCE_DIR" "scenario evidence dir"

# Unique per-run marker the guest writes and reads back.
M45_MARKER="m45-$$-persist"

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------
pids_current() {
    cat > "${QUAL_TEST_DIR}/pids.current" <<EOF
CP_PID=${QUAL_CP_PID}
STORD_PID=${QUAL_STORD_PID}
NWD_PID=${QUAL_NWD_PID}
AGENT_PID=${QUAL_AGENT_PID}
EOF
}

# stord_socket_live — the stord api socket accepts connections.
stord_socket_live() {
    python3 - "$STORD_DIR/api.sock" <<'PYEOF' 2>/dev/null
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
try:
    s.connect(sys.argv[1])
    raise SystemExit(0)
except Exception:
    raise SystemExit(1)
finally:
    s.close()
PYEOF
}

vm_state() {
    qual_chvctl --output json vm list 2>/dev/null \
        | CHV_VM_ID="$1" python3 -c '
import json, os, sys
try:
    data = json.load(sys.stdin)
    if not isinstance(data, list):
        data = data.get("items", [])
    for item in data:
        if item.get("vm_id") == os.environ["CHV_VM_ID"]:
            print(item.get("power_state", ""))
            break
except Exception:
    print("")'
}

vm_ch_gone() {
    ! pgrep -f "(^|/)cloud-hypervisor( |$).*vms/$1" >/dev/null 2>&1
}

wait_vm_stopped() {
    local vm="$1" waited=0 strikes=0 pid
    while ! vm_ch_gone "$vm"; do
        if curl -sg --max-time 2 --unix-socket "${VMS_DIR}/${vm}/vm.sock" \
            http://localhost/api/v1/vm.info >/dev/null 2>&1; then
            strikes=0
        else
            strikes=$((strikes + 1))
            if [ "$strikes" -ge 3 ]; then
                pid="$(cat "${VMS_DIR}/${vm}/ch.pid" 2>/dev/null || true)"
                qual_error "wait_vm_stopped(${vm}): #345 wedge — CH ${pid} alive with a dead API; remediating with SIGKILL"
                [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null || true
            fi
        fi
        sleep 2
        waited=$((waited + 2))
        if [ "$waited" -ge "$STOP_TIMEOUT" ]; then
            qual_error "wait_vm_stopped(${vm}): guest did not stop within ${STOP_TIMEOUT}s"
            return 1
        fi
    done
    qual_pass "vm ${vm}: guest down (CH process exited)"
    return 0
}

vm_console_log() { echo "${VMS_DIR}/$1/console.log"; }

console_has() { grep -aq "$2" "$(vm_console_log "$1")" 2>/dev/null; }

console_count() {
    local f
    f="$(vm_console_log "$1")"
    if [ -f "$f" ]; then
        grep -ac "$2" "$f" || true
    else
        echo 0
    fi
}

count_boots() {
    local f
    f="$(vm_console_log "$1")"
    if [ -f "$f" ]; then
        grep -ac 'Linux version' "$f" || true
    else
        echo 0
    fi
}

boot_count_gt() {
    [ "$(count_boots "$1")" -gt "$2" ]
}

save_console_evidence() {
    local vm="$1" label="$2" live rotated
    live="$(vm_console_log "$vm")"
    rotated="${live}.last"
    if [ -f "$live" ]; then
        cp "$live" "${EVIDENCE_DIR}/console-${vm}-${label}.log" 2>/dev/null \
            || qual_warn "no console.log to save for ${vm}/${label}"
    elif [ -f "$rotated" ]; then
        # Explicit stop rotates the completed session's evidence aside.
        cp "$rotated" "${EVIDENCE_DIR}/console-${vm}-${label}.log" 2>/dev/null \
            || qual_warn "no console.log.last to save for ${vm}/${label}"
    else
        qual_warn "no console.log or console.log.last to save for ${vm}/${label}"
    fi
}

wait_boot() {
    local vm="$1" banner_before
    banner_before="$(count_boots "$vm")"
    wait_for "vm ${vm}: kernel banner in console.log" "$BOOT_TIMEOUT" \
        boot_count_gt "$vm" "$banner_before" \
        || return 1
    wait_for "vm ${vm}: systemd-logind lines (boot complete)" "$LOGIND_TIMEOUT" \
        console_has "$vm" "systemd-logind" \
        || return 1
}

# volume_id_of VM_ID — the boot volume bound to this VM (CP DB).
volume_id_of() {
    sqlite_query "$QUAL_DB" \
        "SELECT volume_id FROM volume_desired_state WHERE attached_vm_id='$1'" 2>/dev/null | head -1
}

# volume_field VOLUME_ID FIELD — from the CP DB's volumes table.
volume_field() {
    sqlite_query "$QUAL_DB" \
        "SELECT $2 FROM volumes WHERE volume_id='$1'" 2>/dev/null | head -1
}

# stord_sessions VOLUME_ID — open session rows for the volume in the LIVE
# stord's stord.db. #385 truth: with stord_config_path set, the
# supervisor-respawned stord runs the OPERATOR config — runtime_dir stays
# the deploy's stord dir. Resolve the CURRENT stord's config (its argv)
# per call so the query always targets the live daemon's DB; fall back to
# the deploy's path (unresolvable).
stord_pid() {
    pgrep -f "(^|/)chv-stord( |$).*${QUAL_TEST_DIR}" 2>/dev/null | head -1
}
stord_runtime_dir() {
    local pid cfg
    pid="$(stord_pid)"
    if [ -n "$pid" ] && [ -r "/proc/${pid}/cmdline" ]; then
        cfg="$(tr '\0' '\n' < "/proc/${pid}/cmdline" | tail -1)"
        if [ -f "$cfg" ] && grep -q '^runtime_dir' "$cfg" 2>/dev/null; then
            awk -F'"' '/^runtime_dir/ { print $2; exit }' "$cfg"
            return 0
        fi
    fi
    echo "$STORD_DIR"
}
stord_db() {
    echo "$(stord_runtime_dir)/stord.db"
}
stord_sessions() {
    sqlite_query "$(stord_db)" \
        "SELECT COUNT(*) FROM sessions WHERE volume_id='$1'" 2>/dev/null | head -1
}

# volume_backing VM_ID — the boot volume's backing FILE on the host
# (discovered, not assumed: the agent derives the path at reconcile).
volume_backing() {
    find "${VMS_DIR}/$1" -maxdepth 1 -name '*.img' -type f 2>/dev/null | head -1
}

# create_vm_userdata NAME CPU MEM_MB → VM_ID on stdout (empty on failure).
# Raw BFF POST (chvctl cannot carry cloud_init_userdata): the userdata
# writes the per-run marker on first boot (runcmd, per-instance) and
# reads it back on EVERY boot (bootcmd) — the guest-visible write/read
# proof of the storage contract.
create_vm_userdata() {
    local name="$1" cpu="$2" mem="$3" payload http
    payload="$(python3 - "$name" "$cpu" "$mem" "$M45_MARKER" <<'PYEOF'
import json, sys
name, cpu, mem, marker = sys.argv[1:5]
userdata = (
    "#cloud-config\n"
    "bootcmd:\n"
    "  - [ sh, -c, 'if [ -f /var/lib/m45.marker ]; then "
    "echo \"M45-MARKER-READBACK:$(cat /var/lib/m45.marker)\" > /dev/console; fi' ]\n"
    "runcmd:\n"
    "  - [ sh, -c, "
    f"'echo \"{marker}\" > /var/lib/m45.marker; "
    "echo \"M45-MARKER-WRITTEN:$(cat /var/lib/m45.marker)\" > /dev/console' ]\n"
)
print(json.dumps({
    "name": name,
    "cpu_count": int(cpu),
    "memory_mb": int(mem),
    "image_ref": "ubuntu-noble",
    "network_id": "default",
    "cloud_init_userdata": userdata,
}))
PYEOF
)" || { qual_error "could not build vm-create payload for ${name}"; return 1; }
    http="$(curl -s -o "${EVIDENCE_DIR}/vm-create-${name}.json" -w '%{http_code}' \
        -X POST "${QUAL_BFF_URL}/v1/vms/create" \
        -H "Authorization: Bearer $(bff_token)" -H "Content-Type: application/json" \
        -d "$payload")"
    [ "$http" = "200" ] \
        || { qual_error "BFF vm create ${name} failed (HTTP ${http}): $(cat "${EVIDENCE_DIR}/vm-create-${name}.json" 2>/dev/null)"; return 1; }
    python3 -c '
import json, sys
data = json.load(open(sys.argv[1]))
print(data.get("vm_id") or data.get("id") or "")' "${EVIDENCE_DIR}/vm-create-${name}.json"
}

# create_vm NAME CPU MEM_MB → VM_ID via chvctl (no userdata; the M4.3/M4.4
# shape, used where guest write/read is not the point). NOTE: chvctl's
# --memory takes a SIZE STRING (parse_size_bytes: bare numbers are BYTES
# — run-5 finding: --memory 1024 created a VM with 1024 BYTES of RAM,
# which CH accepts but can never boot) — always suffix with M here.
create_vm() {
    local name="$1" cpu="$2" mem="$3" out vm_id
    out="$(qual_chvctl --output json vm create "$name" \
        --cpu "$cpu" --memory "${mem}M" --image "$GUEST_IMAGE_PATH" \
        --network "$DEFAULT_NET" 2>&1)" \
        || { qual_error "vm create ${name} failed: ${out}"; return 1; }
    vm_id="$(printf '%s\n' "$out" | python3 -c '
import json, sys
raw = sys.stdin.read()
start = raw.find("{")
try:
    data = json.loads(raw[start:])
    print(data.get("vm_id") or data.get("id") or "")
except Exception:
    print("")')"
    [ -n "$vm_id" ] || { qual_error "could not parse vm_id for ${name}: ${out}"; return 1; }
    echo "$vm_id"
}

# bff_post_json PATH BODY_FILE → HTTP code (response saved to stdout).
bff_post_json() {
    curl -s -o "${EVIDENCE_DIR}/bff-$(basename "$1").json" -w '%{http_code}' \
        -X POST "${QUAL_BFF_URL}$1" \
        -H "Authorization: Bearer $(bff_token)" -H "Content-Type: application/json" \
        -d @"$2"
}

# bff_token — the JWT chvctl stored (admin), for raw BFF probes.
bff_token() { cat "${QUAL_CHVCTL_CONFIG_DIR}/chvctl/credentials" 2>/dev/null; }

save_evidence() {
    # $1 = phase label; captures storage-relevant host + DB state.
    local label="$1"
    {
        echo "### m4.5 evidence snapshot: ${label} ($(date -u +%FT%TZ))"
        echo "--- vm dirs and volume backings:"
        find "$VMS_DIR" -maxdepth 2 -name '*.img' -printf '%p %s bytes\n' 2>/dev/null || true
        echo "--- stord runtime dir (deploy's):"
        ls -la "$STORD_DIR" 2>/dev/null || true
        echo "--- stord sessions (deploy's stord.db):"
        sqlite_query "$STORD_DB" \
            "SELECT volume_id, vm_id, runtime_status FROM sessions" 2>/dev/null || true
        # #385: with stord_config_path set the respawned stord runs the
        # operator config — same runtime_dir as deploy's. Capture the live
        # dir's DB too when a config ever relocates it again.
        if [ "$(stord_db)" != "$STORD_DB" ]; then
            echo "--- live stord runtime_dir ($(stord_runtime_dir)):"
            ls -la "$(stord_runtime_dir)" 2>/dev/null || true
            echo "--- stord sessions (live stord.db):"
            sqlite_query "$(stord_db)" \
                "SELECT volume_id, vm_id, runtime_status FROM sessions" 2>/dev/null || true
        fi
        echo "--- CP volumes:"
        sqlite_query "$QUAL_DB" \
            "SELECT volume_id, node_id, capacity_bytes FROM volumes" 2>/dev/null || true
        echo "--- CP volume_desired_state:"
        sqlite_query "$QUAL_DB" \
            "SELECT volume_id, attached_vm_id, snapshot_op, snapshot_name, clone_source_volume_id FROM volume_desired_state" 2>/dev/null || true
        echo
    } >> "${EVIDENCE_DIR}/host-state.txt"
}

qual_info "=== M4.5 storage qualification start (node ${QUAL_NODE_ID}) ==="
qual_info "candidate: $(cat "${QUAL_BINARY_DIR}/CANDIDATE_SHA" 2>/dev/null || echo unknown)"
pids_current
save_evidence "start"

# ---------------------------------------------------------------------------
# Leg A — local file: provision (seed → raw) → attach → boot → guest WRITE
# ---------------------------------------------------------------------------
qual_info "--- Leg A: vm create (seeded boot volume) → host materialization → boot → guest writes the marker"

VM1_ID="$(create_vm_userdata qual-stor-1 2 1024)" || qual_die "aborting"
qual_pass "vm created: qual-stor-1 (${VM1_ID}) with cloud_init_userdata (marker ${M45_MARKER})"

VOL1_ID="$(volume_id_of "$VM1_ID")"
[ -n "$VOL1_ID" ] \
    && qual_pass "boot volume bound in CP DB (${VOL1_ID})" \
    || qual_die "no volume in volume_desired_state for ${VM1_ID}"

VOL1_CAPACITY="$(volume_field "$VOL1_ID" capacity_bytes)"
[ -n "$VOL1_CAPACITY" ] && [ "$VOL1_CAPACITY" -gt 0 ] \
    && qual_pass "volume row carries capacity (${VOL1_CAPACITY} bytes)" \
    || qual_warn "volume capacity missing/zero in CP DB: '${VOL1_CAPACITY}'"

# NOTE: wait_for evaluates its args ONCE — the backing discovery must
# re-run per poll, hence the function (the m4.4-documented trap). The
# wait gates on CONVERSION COMPLETION, not file existence: the local
# backend materializes the backing as an intermediate qcow2 copy first
# (smaller than capacity) and only reaches full size after the
# qcow2→raw conversion + set_len (run-2 finding).
vm_volume_ready() {
    local p
    p="$(volume_backing "$1")"
    [ -n "$p" ] && [ "$(stat -c %s "$p" 2>/dev/null || echo 0)" -ge "$2" ]
}
wait_for "volume backing materialized + seed conversion complete (full size)" \
    "$DISPATCH_TIMEOUT" \
    vm_volume_ready "$VM1_ID" "${VOL1_CAPACITY:-1}" \
    || qual_die "no volume backing file under ${VMS_DIR}/${VM1_ID}"
VOL1_PATH="$(volume_backing "$VM1_ID")"
qual_pass "volume backing materialized on host: ${VOL1_PATH}"

# The seed conversion contract: the backing must be RAW (the qcow2 seed
# was converted — a lingering qcow2 would still boot via CH but breaks
# the local backend's snapshot/clone, which reject qcow2 explicitly).
if qemu-img info "$VOL1_PATH" 2>/dev/null | grep -q 'file format: raw'; then
    qual_pass "seeded volume is RAW (qcow2 → raw conversion ran)"
else
    qual_warn "volume backing is not raw per qemu-img: $(qemu-img info "$VOL1_PATH" 2>/dev/null | grep 'file format' || echo 'qemu-img unavailable')"
fi

VOL1_SIZE="$(stat -c %s "$VOL1_PATH" 2>/dev/null || echo 0)"
[ "$VOL1_SIZE" -ge "${VOL1_CAPACITY:-0}" ] \
    && qual_pass "backing size ${VOL1_SIZE} ≥ requested capacity ${VOL1_CAPACITY}" \
    || qual_warn "backing size ${VOL1_SIZE} < requested capacity ${VOL1_CAPACITY}"

# stord opened a session for the volume (the agent↔stord attach path).
stord_session_open() { [ "$(stord_sessions "$VOL1_ID")" -ge 1 ]; }
wait_for "stord session open for the volume (live stord.db)" "$DISPATCH_TIMEOUT" \
    stord_session_open \
    || qual_error "no stord session row for ${VOL1_ID}"

save_evidence "leg-a provisioned"

qual_chvctl vm start "$VM1_ID" >/dev/null || qual_die "vm start failed for ${VM1_ID}"
wait_boot "$VM1_ID" || qual_die "guest did not boot (Leg A)"

# THE guest write: cloud-init runcmd wrote the marker to the boot volume.
wait_for "guest wrote the marker to the boot volume (console)" "$LOGIND_TIMEOUT" \
    console_has "$VM1_ID" "M45-MARKER-WRITTEN:${M45_MARKER}" \
    || qual_die "marker write never appeared in the guest console (Leg A)"
qual_pass "guest WROTE the marker (vda): ${M45_MARKER}"
save_console_evidence "$VM1_ID" leg-a
save_evidence "leg-a booted"

# ---------------------------------------------------------------------------
# Leg B — stop/start → the SAME bytes read back (persistence across the
# attach/detach cycle of the boot volume)
# ---------------------------------------------------------------------------
qual_info "--- Leg B: stop → start → guest reads the SAME marker back"

M45_CONSOLE_LIVE="$(vm_console_log "$VM1_ID")"
qual_chvctl vm stop "$VM1_ID" >/dev/null || qual_error "vm stop failed for ${VM1_ID}"
# Explicit stop powers the guest off, then terminates the VMM and rotates
# the completed session's console evidence (#1079).
wait_vm_guest_stopped "$VM1_ID" || qual_die "vm did not stop (Leg B)"
if [ ! -e "$M45_CONSOLE_LIVE" ] && [ -f "${M45_CONSOLE_LIVE}.last" ] \
    && grep -q "M45-MARKER-WRITTEN:${M45_MARKER}" "${M45_CONSOLE_LIVE}.last"; then
    qual_pass "stop rotated boot 1's console evidence to console.log.last"
else
    qual_error "stop did not rotate the completed console evidence"
fi

# At rest: the backing persists, unchanged (data survives the stop).
[ -f "$VOL1_PATH" ] && [ "$(stat -c %s "$VOL1_PATH" 2>/dev/null)" = "$VOL1_SIZE" ] \
    && qual_pass "volume backing persists at stop (size unchanged, ${VOL1_SIZE})" \
    || qual_error "volume backing changed/disappeared at stop: ${VOL1_PATH}"

# The stord session survives the stop (the volume stays open agent-side).
[ "$(stord_sessions "$VOL1_ID")" -ge 1 ] \
    && qual_pass "stord session survives the stop (volume stays open)" \
    || qual_warn "stord session for ${VOL1_ID} gone at stop (re-open on start would be the truth to record)"

qual_chvctl vm start "$VM1_ID" >/dev/null || qual_die "vm re-start failed for ${VM1_ID}"

# Boot detection on the SECOND boot cannot count kernel banners in the old
# session's log: explicit stop ROTATES console.log to console.log.last and
# the agent re-spawns CH with a fresh writer, so the live log starts empty
# and may already contain boot 2's banner when a snapshot is taken. Wait for
# boot-2 evidence directly: logind lines in the fresh log, then THE contract
# — the readback, which only a boot with the persisted marker file can print.
wait_for "vm ${VM1_ID}: re-booted (logind lines in the fresh console)" \
    "$LOGIND_TIMEOUT" \
    console_has "$VM1_ID" "systemd-logind" \
    || qual_die "guest did not re-boot (Leg B)"

# THE guest read: bootcmd (every boot) cats the marker the FIRST boot
# wrote — proving the bytes survived the stop/start cycle on the same
# volume. This cannot false-positive: boot 1's bootcmd ran before the
# marker existed, and boot 1's console was rotated out of the live log — a
# READBACK line in the current log can only come from boot 2 reading
# the persisted file. It also proves start did NOT re-seed the volume
# (a re-seed would delete the marker file).
wait_for "guest read the marker back (console)" "$LOGIND_TIMEOUT" \
    console_has "$VM1_ID" "M45-MARKER-READBACK:${M45_MARKER}" \
    || qual_die "marker read-back never appeared in the guest console (Leg B)"
qual_pass "guest READ BACK the same marker after restart: ${M45_MARKER}"

# runcmd is per-instance: boot 2 must NOT have re-written the marker
# (its console is fresh post-rotation, so zero WRITTEN lines is the
# expected shape; any WRITTEN line means runcmd re-ran or the fresh
# console was not used — either way worth recording).
WRITTEN_ON_BOOT2="$(console_count "$VM1_ID" "M45-MARKER-WRITTEN")"
if [ "$WRITTEN_ON_BOOT2" -eq 0 ]; then
    qual_pass "runcmd did not re-run on the second boot (per-instance; no re-seed)"
else
    qual_warn "M45-MARKER-WRITTEN appeared ${WRITTEN_ON_BOOT2}x in the second boot's console — runcmd re-ran (per-instance violation?) or the console was not rotated"
fi
save_console_evidence "$VM1_ID" leg-b
save_evidence "leg-b restarted"

# ---------------------------------------------------------------------------
# Leg C — interruption: stord SIGKILL under a running VM → data plane
# unaffected → supervisor recovery → NEW provisioning works (repeat)
# ---------------------------------------------------------------------------
qual_info "--- Leg C: stord SIGKILL (VM running) → recovery → fresh provisioning"

STORD_PID_BEFORE="$(stord_pid)"
[ -n "$STORD_PID_BEFORE" ] || qual_die "no stord process found (Leg C)"
kill -9 "$STORD_PID_BEFORE"
qual_info "stord (pid ${STORD_PID_BEFORE}) SIGKILLed"

# The running VM is unaffected: CH holds the disk fd; the data plane is
# kernel state (the M4.4-proven shape, now for storage).
sleep 3
[ "$(vm_state "$VM1_ID")" = "Running" ] && ! vm_ch_gone "$VM1_ID" \
    && qual_pass "running VM unaffected by stord death (CH alive, power_state Running)" \
    || qual_error "VM ${VM1_ID} disturbed by stord SIGKILL (state: $(vm_state "$VM1_ID"))"

# The agent supervisor restarts stord (like nwd — the same supervisor).
# Run-6 trap: the pid comparison must require a NON-EMPTY new pid — the
# old form (anything != old pid) passed on EMPTY output during the
# dead-old/not-yet-spawned-new window, and the follow-up /proc read of
# an empty pid resolved to /proc/cmdline (the HOST kernel's cmdline).
stord_restarted() {
    local now
    now="$(stord_pid)"
    [ -n "$now" ] && [ "$now" != "$STORD_PID_BEFORE" ]
}
wait_for "agent supervisor restarted stord" "$STORD_RESTART_TIMEOUT" \
    stord_restarted \
    || qual_die "stord was not restarted by the supervisor (Leg C)"
STORD_PID_AFTER="$(stord_pid)"
qual_pass "stord restarted by the agent supervisor (pid ${STORD_PID_BEFORE} → ${STORD_PID_AFTER})"
wait_for "restarted stord socket live" 20 stord_socket_live \
    || qual_error "restarted stord socket not accepting"

# #385/#379 truth, asserted: with deploy.sh's agent.toml setting
# stord_config_path to the operator's stord.toml, the supervisor
# respawns stord by exec'ing THAT FILE directly (the #385 pass-through)
# — runtime_dir stays the deploy's stord dir and the sessions DB does
# NOT relocate (the pre-#385 generated-config respawn relocated both;
# recorded in the evidence doc). The respawned daemon therefore keeps
# every operator key by construction; the assertions below pin the
# pass-through itself plus the confinement keys that matter
# (#376 path_allowlist, #379 device_allowlist).
# (Guarded pid → config resolution: an unguarded empty pid reads
# /proc/cmdline — the HOST kernel cmdline, run-6 finding.)
stord_config_path() {
    local pid cfg
    pid="$(stord_pid)"
    if [ -n "$pid" ] && [ -r "/proc/${pid}/cmdline" ]; then
        cfg="$(tr '\0' '\n' < "/proc/${pid}/cmdline" | tail -1)"
        if [ -f "$cfg" ]; then
            echo "$cfg"
            return 0
        fi
    fi
    echo ""
}
STORD_CFG_AFTER="$(stord_config_path)"
qual_info "respawned stord config: ${STORD_CFG_AFTER:-unresolved} (runtime_dir: $(stord_runtime_dir))"
if [ "$STORD_CFG_AFTER" = "${QUAL_TEST_DIR}/stord.toml" ]; then
    qual_pass "respawned stord execs the OPERATOR config (#385 pass-through: ${STORD_CFG_AFTER})"
    grep -E '^(path_allowlist|device_allowlist)' "$STORD_CFG_AFTER" \
        >> "${EVIDENCE_DIR}/respawned-stord-config.txt" 2>/dev/null || true
    grep -q '^path_allowlist' "$STORD_CFG_AFTER" \
        && qual_pass "respawned stord keeps path confinement (#376 fix: path_allowlist present)" \
        || qual_warn "operator stord.toml has NO path_allowlist (#376: the daemon runs allow-all after restart)"
    grep -q '^device_allowlist' "$STORD_CFG_AFTER" \
        && qual_pass "respawned stord keeps device confinement (#379: device_allowlist present)" \
        || qual_warn "operator stord.toml has NO device_allowlist (#379: device opens are unconfined)"
else
    qual_warn "respawned stord is NOT running the operator config (${STORD_CFG_AFTER:-unresolved}) — the #385 pass-through did not engage (generated-config fallback?)"
fi
# The sessions DB must stay at the deploy's stord dir (no relocation).
if [ "$(stord_runtime_dir)" = "$STORD_DIR" ]; then
    qual_pass "respawned stord runtime_dir unchanged (no DB relocation: $(stord_db))"
else
    qual_warn "respawned stord runtime_dir moved to $(stord_runtime_dir) — sessions DB relocated from ${STORD_DB}"
fi

# Recovery must serve NEW provisioning (the repeat of the contract): a
# fresh VM create goes through the restarted stord's open/attach.
#
# Placement refuses a Degraded node, and the health tick that saw the killed
# stord reported Degraded. The agent returns to TenantReady on a later 5 s
# tick; the socket/config checks above prove recovery of the daemon, not
# schedulability. The 2026-12-12 full lane (run 48903981698) created inside
# that window and was refused with `lifecycle state is Degraded`.
wait_for "node returned to TenantReady after stord restart" 60 node_is_tenant_ready \
    || qual_die "node stayed Degraded after stord restart (placement would refuse)"
VM2_ID="$(create_vm qual-stor-2 2 1024)" || qual_die "fresh provisioning failed after stord restart (Leg C)"
qual_pass "fresh vm create accepted after stord restart (qual-stor-2: ${VM2_ID})"
VOL2_ID="$(volume_id_of "$VM2_ID")"
VM2_session_open() { [ "$(stord_sessions "$VOL2_ID")" -ge 1 ]; }
[ -n "$VOL2_ID" ] && wait_for "restarted stord opened the new volume (session row present)" \
    "$DISPATCH_TIMEOUT" VM2_session_open \
    && qual_pass "restarted stord opened the new volume (session row present)" \
    || qual_error "no stord session for the new volume ${VOL2_ID}"
qual_chvctl vm start "$VM2_ID" >/dev/null || qual_die "vm start failed for ${VM2_ID}"
wait_boot "$VM2_ID" || qual_die "guest did not boot (Leg C repeat)"
save_console_evidence "$VM2_ID" leg-c

# VM-1 is still healthy through all of this.
[ "$(vm_state "$VM1_ID")" = "Running" ] \
    && qual_pass "vm-1 still Running across the whole interruption" \
    || qual_error "vm-1 state drifted during Leg C: $(vm_state "$VM1_ID")"

# Detach/close on delete (VM-2's teardown): the stord session row must
# be gone after VM delete (close_volume deletes the session row).
qual_chvctl vm delete "$VM2_ID" >/dev/null || qual_error "vm delete failed for ${VM2_ID}"
wait_vm_stopped "$VM2_ID" || qual_error "vm ${VM2_ID} did not stop for delete"
wait_for "vm ${VM2_ID}: CH gone" 30 vm_ch_gone "$VM2_ID" || true
vm2_session_closed() { [ "$(stord_sessions "$VOL2_ID")" = "0" ]; }
wait_for "stord session for ${VOL2_ID} closed on delete" "$DISPATCH_TIMEOUT" \
    vm2_session_closed \
    && qual_pass "stord session closed on VM delete (detach/close contract)" \
    || qual_error "stord session for ${VOL2_ID} NOT closed on VM delete"
save_evidence "leg-c recovered"

# ---------------------------------------------------------------------------
# Leg D — snapshot + clone of the (stopped) boot volume: the E04 contract.
#
# On a core-managed node snapshot-create and clone are ACCEPTED:
#   chvctl → BFF → CP lifecycle journals SnapshotVolume / CloneVolume and
#   returns an accept ack → orchestrator dispatches the legacy RPC → the
#   agent translates it into a Core operation and acks → the Core executor
#   runs stord's prepare_snapshot / prepare_clone, which copies the raw
#   boot backing into the live stord runtime_dir.
#
# This leg asserts the merged E04 boundary:
#   - snapshot/clone are accepted (no accept-time refusal);
#   - the CP operation row reaches terminal success;
#   - the agent's Core operation reaches terminal success;
#   - the artifact exists in the live stord runtime_dir after convergence;
#   - the snapshot intent (volume_desired_state.snapshot_op='create') is
#     observed while the operation is genuinely in flight, and m11 clears it
#     on the terminal ack (no permanent migration block);
#   - no "… is unsupported in core-managed mode" dispatch-refusal line;
#   - restore and delete-snapshot are still refused PRE-JOURNAL (E04 did
#     not move them), leaving no operation row and no new snapshot intent.
#
# The CP operation flips Succeeded on the agent's journal-only ack (the
# same semantics as core-managed CreateVm/StartVm); the Core journal row
# is the truthful execution record. Both are asserted below. These are
# lab-lane assertions: they need the live agent + Core executor, so this
# script qual_die's if the deployment's core.db is absent rather than
# silently skipping the execution half.
# ---------------------------------------------------------------------------
qual_info "--- Leg D: snapshot + clone accepted and executed on core-managed nodes (E04)"

# The snapshot/clone destination is the LIVE stord's runtime_dir (after
# Leg C's restart: the deploy's stord dir, #385 pass-through).
STORD_LIVE_DIR="$(stord_runtime_dir)"
qual_info "live stord runtime_dir: ${STORD_LIVE_DIR}"

# E04 execution is agent-side; without the Core journal there is no
# executor to materialize the artifact. Fail loudly (never skip) so a
# legacy-mode or half-deployed lab cannot produce a false pass.
[ -f "$CORE_DB" ] \
    || qual_die "Leg D requires a core-managed agent+executor (missing ${CORE_DB})"

# --- Leg-D-only journal helpers -------------------------------------------
# CP operations: resource_kind='volume', resource_id = snapshot volume /
# clone target, CamelCase status. The Core journal is volume-subject:
# volume_id (source for snapshot, target for clone), snake_case status.
cp_volume_op_status() {
    sqlite_query "$QUAL_DB" \
        "SELECT status FROM operations WHERE resource_kind='volume' AND resource_id='$1' AND operation_type='$2' ORDER BY requested_at DESC LIMIT 1" 2>/dev/null | head -1
}
cp_volume_op_succeeded() {
    [ "$(cp_volume_op_status "$1" "$2")" = "Succeeded" ]
}
core_volume_op_row() {
    sqlite_query "$CORE_DB" \
        "SELECT kind || ':' || status FROM operations WHERE volume_id='$1' ORDER BY accepted_at DESC LIMIT 1" 2>/dev/null | head -1
}
core_volume_op_succeeded() {
    [ "$(core_volume_op_row "$1")" = "$2:succeeded" ]
}
volume_snapshot_op() {
    sqlite_query "$QUAL_DB" \
        "SELECT snapshot_op FROM volume_desired_state WHERE volume_id='$1'" 2>/dev/null | head -1
}
# m11: terminal success clears the in-flight marker, so "cleared" is the
# post-success contract. sqlite_query renders SQL NULL as an empty line.
volume_snapshot_intent_cleared() {
    [ -z "$(volume_snapshot_op "$1")" ]
}
# A CP operation whose status can still change (Pending/Accepted/Running/
# RetryPending) is not terminal; an absent row is not terminal success either.
cp_volume_op_terminal() {
    local status
    status="$(cp_volume_op_status "$1" "$2")"
    [ -n "$status" ] || return 1
    case "$status" in
        Pending|Accepted|Running|RetryPending) return 1 ;;
        *) return 0 ;;
    esac
}
cp_log_has() { grep -aq "$1" "${QUAL_LOGS_DIR}/controlplane.log"; }
# --------------------------------------------------------------------------

qual_chvctl vm stop "$VM1_ID" >/dev/null || qual_error "vm stop failed for ${VM1_ID}"
wait_vm_guest_stopped "$VM1_ID" || qual_die "vm did not stop (Leg D)"

# Snapshot: ACCEPTED, journaled, executed. chvctl prints "Snapshot created."
# and exits 0 (the E04 contract); a non-zero exit with a core-managed
# refusal is the merged-away pre-E04 shape and fails the leg.
SNAP_NAME="m45snap"
SNAP_OUT="$(qual_chvctl volume snapshot "$VOL1_ID" --name "$SNAP_NAME" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 0 ]; then
    qual_pass "chvctl volume snapshot ACCEPTED on a core-managed node (${VOL1_ID} → ${SNAP_NAME}): ${SNAP_OUT}"
else
    qual_error "chvctl volume snapshot REFUSED on a core-managed node — E04 must accept it: ${SNAP_OUT}"
fi

# Prove the intent was journaled while it is genuinely in flight. The
# lifecycle writes snapshot_op='create' BEFORE it returns the accept ack, so
# this sample is not racy for a real boot-volume copy. m11 then clears the
# marker when the operation is terminal, so a poll can legitimately miss the
# in-flight window; a missed sample on an already-terminal operation is
# informational, not a failure (the cleared assertion below is authoritative).
SNAP_OP_SEEN=""
SNAP_INTENT_WAIT=0
while :; do
    SNAP_OP_SEEN="$(volume_snapshot_op "$VOL1_ID")"
    [ "$SNAP_OP_SEEN" = "create" ] && break
    cp_volume_op_terminal "$VOL1_ID" "SnapshotVolume" && break
    [ "$SNAP_INTENT_WAIT" -ge "$DISPATCH_TIMEOUT" ] && break
    sleep 1
    SNAP_INTENT_WAIT=$((SNAP_INTENT_WAIT + 1))
done
if [ "$SNAP_OP_SEEN" = "create" ]; then
    qual_pass "snapshot create intent journaled while in flight (volume_desired_state.snapshot_op=create for ${VOL1_ID})"
elif cp_volume_op_terminal "$VOL1_ID" "SnapshotVolume"; then
    qual_info "snapshot create intent not sampled: CP SnapshotVolume already terminal ($(cp_volume_op_status "$VOL1_ID" SnapshotVolume)) before the poll; the terminal-clear assertion below is authoritative"
else
    qual_error "snapshot create intent NOT journaled (snapshot_op='${SNAP_OP_SEEN}', CP SnapshotVolume status='$(cp_volume_op_status "$VOL1_ID" SnapshotVolume)') — E04 must accept+journal"
fi

wait_for "CP SnapshotVolume operation reaches Succeeded" "$E04_ARTIFACT_TIMEOUT" \
    cp_volume_op_succeeded "$VOL1_ID" "SnapshotVolume" \
    || qual_error "CP SnapshotVolume did not reach Succeeded (status='$(cp_volume_op_status "$VOL1_ID" SnapshotVolume)')"

wait_for "Core snapshot_volume operation reaches succeeded" "$E04_ARTIFACT_TIMEOUT" \
    core_volume_op_succeeded "$VOL1_ID" "snapshot_volume" \
    || qual_error "Core snapshot_volume did not reach succeeded (row='$(core_volume_op_row "$VOL1_ID")')"

# m11: a terminal snapshot operation clears the durable in-flight marker.
# After success the row must be NULL again, or the volume would stay
# permanently blocked from migration (preflight refuses a set snapshot_op).
wait_for "snapshot intent cleared after terminal success (m11: snapshot_op is NULL — no permanent migration block)" \
    "$DISPATCH_TIMEOUT" volume_snapshot_intent_cleared "$VOL1_ID" \
    || qual_error "snapshot_op still '$(volume_snapshot_op "$VOL1_ID")' after SnapshotVolume Succeeded — m11 must clear the in-flight marker"

# The executor must actually materialize the artifact (stord's local
# snapshot name is `{volume_id}-{snapshot_name}.img`).
SNAP_FILE="${STORD_LIVE_DIR}/${VOL1_ID}-${SNAP_NAME}.img"
wait_for "snapshot artifact materialized on the host" "$E04_ARTIFACT_TIMEOUT" \
    test -f "$SNAP_FILE" \
    || qual_error "snapshot artifact MISSING after convergence: ${SNAP_FILE}"

# Clone: the target is a NEW volume id (the #372 contract) materialized on
# the SOURCE's placement node. NOTE: the CP's ResourceId caps ids at 16
# BYTES (lifecycle.rs parse_volume_id) — keep the id short.
CLONE_ID="clone$$"
CLONE_OUT="$(qual_chvctl volume clone "$VOL1_ID" --name "$CLONE_ID" 2>&1)" && RC=0 || RC=$?
if [ "$RC" -eq 0 ]; then
    qual_pass "chvctl volume clone ACCEPTED on a core-managed node (${VOL1_ID} → ${CLONE_ID}): ${CLONE_OUT}"
else
    qual_error "chvctl volume clone REFUSED on a core-managed node — E04 must accept it: ${CLONE_OUT}"
fi

wait_for "CP CloneVolume operation reaches Succeeded" "$E04_ARTIFACT_TIMEOUT" \
    cp_volume_op_succeeded "$CLONE_ID" "CloneVolume" \
    || qual_error "CP CloneVolume did not reach Succeeded (status='$(cp_volume_op_status "$CLONE_ID" CloneVolume)')"

wait_for "Core clone_volume operation reaches succeeded" "$E04_ARTIFACT_TIMEOUT" \
    core_volume_op_succeeded "$CLONE_ID" "clone_volume" \
    || qual_error "Core clone_volume did not reach succeeded (row='$(core_volume_op_row "$CLONE_ID")')"

# The clone target volume row + desired-state row now exist (the CP
# materializes them; the pre-E04 leg asserted their absence).
CLONE_VOL_ROW="$(sqlite_query "$QUAL_DB" \
    "SELECT COUNT(*) FROM volumes WHERE volume_id='${CLONE_ID}'" 2>/dev/null | head -1)"
CLONE_DS_ROW="$(sqlite_query "$QUAL_DB" \
    "SELECT COUNT(*) FROM volume_desired_state WHERE volume_id='${CLONE_ID}'" 2>/dev/null | head -1)"
if [ "${CLONE_VOL_ROW:-0}" -ge 1 ] && [ "${CLONE_DS_ROW:-0}" -ge 1 ]; then
    qual_pass "clone target materialized in the CP (volumes='${CLONE_VOL_ROW}', volume_desired_state='${CLONE_DS_ROW}')"
else
    qual_error "clone target rows missing after an accepted clone (volumes='${CLONE_VOL_ROW}', volume_desired_state='${CLONE_DS_ROW}')"
fi

# The executor must actually materialize the clone (stord's local clone
# name is `{target_id}.img`).
CLONE_FILE="${STORD_LIVE_DIR}/${CLONE_ID}.img"
wait_for "clone artifact materialized on the host" "$E04_ARTIFACT_TIMEOUT" \
    test -f "$CLONE_FILE" \
    || qual_error "clone artifact MISSING after convergence: ${CLONE_FILE}"

# The agent must never have answered the E04 surfaces with its old
# fail-closed Unimplemented line: that would mean the request reached the
# agent but was refused instead of journaled.
if cp_log_has "snapshot_volume is unsupported in core-managed mode" \
    || cp_log_has "clone_volume is unsupported in core-managed mode"; then
    qual_error "dispatch-refusal line in the CP log — the agent refused an E04 snapshot/clone instead of journaling it"
else
    qual_pass "no core-managed dispatch-refusal line for snapshot/clone in the CP log"
fi

# Restore and delete-snapshot did NOT move to the Core path in E04: both
# still refuse PRE-JOURNAL on a core-managed node (HTTP 400 with the CP
# message, no operations row, no new snapshot intent). chvctl has no verb
# for either; drive the BFF routes directly (the response body is saved by
# bff_post_json as bff-<basename>.json).
RESTORE_BODY="$(mktemp "${QUAL_TEST_DIR}/m45-restore-snap.XXXXXX")"
echo "{\"volume_id\":\"${VOL1_ID}\",\"snapshot_name\":\"${SNAP_NAME}\"}" > "$RESTORE_BODY"
RESTORE_CODE="$(bff_post_json "/v1/volumes/restore-snapshot" "$RESTORE_BODY")"
rm -f "$RESTORE_BODY"
if [ "$RESTORE_CODE" = "400" ] && grep -q "volume restore is not supported on core-managed nodes" \
        "${EVIDENCE_DIR}/bff-restore-snapshot.json" 2>/dev/null; then
    qual_pass "BFF restore-snapshot still refused pre-journal on a core-managed node (HTTP ${RESTORE_CODE})"
else
    qual_error "BFF restore-snapshot not refused as contracted (HTTP ${RESTORE_CODE}): $(cat "${EVIDENCE_DIR}/bff-restore-snapshot.json" 2>/dev/null)"
fi

DELETE_BODY="$(mktemp "${QUAL_TEST_DIR}/m45-del-snap.XXXXXX")"
echo "{\"volume_id\":\"${VOL1_ID}\",\"snapshot_name\":\"${SNAP_NAME}\"}" > "$DELETE_BODY"
HTTP_CODE="$(bff_post_json "/v1/volumes/delete-snapshot" "$DELETE_BODY")"
rm -f "$DELETE_BODY"
if [ "$HTTP_CODE" = "400" ] && grep -q "volume snapshot deletion is not supported on core-managed nodes" \
        "${EVIDENCE_DIR}/bff-delete-snapshot.json" 2>/dev/null; then
    qual_pass "BFF delete-snapshot still refused pre-journal on a core-managed node (HTTP ${HTTP_CODE})"
else
    qual_error "BFF delete-snapshot not refused as contracted (HTTP ${HTTP_CODE}): $(cat "${EVIDENCE_DIR}/bff-delete-snapshot.json" 2>/dev/null)"
fi

# DB trail, not just the HTTP code: the refused restore/delete must leave
# NO operation row and must not re-set the snapshot intent. The successful
# snapshot above cleared snapshot_op (m11), so the stable post-refusal value
# is NULL — a 'restore'/'delete' value would mean the refusal happened after
# journaling.
sleep 5
RESTORE_OPS="$(sqlite_query "$QUAL_DB" \
    "SELECT COUNT(*) FROM operations WHERE resource_id='${VOL1_ID}' AND operation_type='RestoreVolume'" 2>/dev/null | head -1)"
DELETE_OPS="$(sqlite_query "$QUAL_DB" \
    "SELECT COUNT(*) FROM operations WHERE resource_id='${VOL1_ID}' AND operation_type='DeleteVolumeSnapshot'" 2>/dev/null | head -1)"
if [ "${RESTORE_OPS:-x}" = "0" ] && [ "${DELETE_OPS:-x}" = "0" ]; then
    qual_pass "no operation row for the refused restore/delete-snapshot (the refusals are pre-journal)"
else
    qual_error "refused restore/delete-snapshot journaled an operation row (RestoreVolume='${RESTORE_OPS}', DeleteVolumeSnapshot='${DELETE_OPS}') — the rejection was NOT pre-journal"
fi
SNAP_OP_AFTER_DEL="$(volume_snapshot_op "$VOL1_ID")"
if [ -z "${SNAP_OP_AFTER_DEL}" ]; then
    qual_pass "refused restore/delete did not set a snapshot intent (snapshot_op stays NULL for ${VOL1_ID})"
else
    qual_error "snapshot_op='${SNAP_OP_AFTER_DEL}' after the refused restore/delete-snapshot — the rejection was NOT pre-journal"
fi
[ -e "${SNAP_FILE}" ] \
    && qual_pass "snapshot artifact still present after the refused delete (no side effect)" \
    || qual_error "snapshot artifact vanished after delete-snapshot: ${SNAP_FILE}"
save_evidence "leg-d snapshot+clone executed; restore+delete refused"

# ---------------------------------------------------------------------------
# Leg E — cleanup: VM delete → stord session closed → residue assertions
# ---------------------------------------------------------------------------
qual_info "--- Leg E: vm delete → session closed → no residue"

qual_chvctl vm delete "$VM1_ID" >/dev/null || qual_error "vm delete failed for ${VM1_ID}"
wait_vm_stopped "$VM1_ID" || qual_error "vm ${VM1_ID} did not stop for delete"
wait_for "vm ${VM1_ID}: CH gone" 30 vm_ch_gone "$VM1_ID" || true

vm1_session_closed() { [ "$(stord_sessions "$VOL1_ID")" = "0" ]; }
wait_for "stord session for ${VOL1_ID} closed on delete" "$DISPATCH_TIMEOUT" \
    vm1_session_closed \
    && qual_pass "stord session closed on VM delete" \
    || qual_error "stord session for ${VOL1_ID} NOT closed on VM delete"

# The volume row: cascade or retention — record the truth.
VOL1_ROW="$(sqlite_query "$QUAL_DB" \
    "SELECT COUNT(*) FROM volumes WHERE volume_id='${VOL1_ID}'" 2>/dev/null | head -1)"
[ "$VOL1_ROW" = "0" ] \
    && qual_pass "volume row removed with the VM (cascade)" \
    || qual_warn "volume row retained after VM delete (${VOL1_ROW} row) — M2.5 residual class"

# The volume backing: the M2.5 residual was retention. Record the truth.
if [ -f "$VOL1_PATH" ]; then
    qual_warn "volume backing RETAINED on VM delete (known M2.5 residual): ${VOL1_PATH}"
elif [ -d "${VMS_DIR}/${VM1_ID}" ]; then
    qual_pass "volume backing removed on VM delete (vm dir retained: $(ls "${VMS_DIR}/${VM1_ID}" 2>/dev/null | tr '\n' ' '))"
else
    qual_pass "vm dir fully removed on delete"
fi

# Forbidden outcomes: no CH processes, no leaked conversion processes,
# no stray stord sessions at all.
[ -z "$(pgrep -f "(^|/)cloud-hypervisor( |$).*vms/" 2>/dev/null)" ] \
    && qual_pass "no CH processes remain" \
    || qual_error "CH processes remain: $(pgrep -af cloud-hypervisor | head -3)"
[ -z "$(pgrep -x qemu-img 2>/dev/null)" ] \
    && qual_pass "no leaked qemu-img conversion processes" \
    || qual_error "qemu-img still running: $(pgrep -a qemu-img)"
STORD_SESSIONS_LEFT="$(sqlite_query "$(stord_db)" \
    "SELECT COUNT(*) FROM sessions" 2>/dev/null | head -1)"
# No ':-0' default here (review of #382): an empty result (DB read
# failure, relocated DB) must NOT read as "zero sessions" — that would
# be a vacuous pass. Empty fails loud.
if [ "${STORD_SESSIONS_LEFT}" = "0" ]; then
    qual_pass "no stord sessions remain"
elif [ -z "${STORD_SESSIONS_LEFT}" ]; then
    qual_error "could not read the live stord sessions DB ($(stord_db)) — residue state unknown"
else
    qual_warn "stord sessions remain (${STORD_SESSIONS_LEFT}): $(sqlite_query "$(stord_db)" 'SELECT volume_id, runtime_status FROM sessions' 2>/dev/null | head -3)"
fi
save_evidence "leg-e cleaned"

# ---------------------------------------------------------------------------
# Leg F — LVM profile (stord layer): real-LVM contract via the root-gated
# integration tests, on a harness-provisioned loopback VG
# ---------------------------------------------------------------------------
qual_info "--- Leg F: LVM (stord layer) — loopback PV → VG → LV, real-LVM backend contract"

for tool in losetup pvcreate vgcreate lvcreate blockdev lvs cargo; do
    command -v "$tool" >/dev/null 2>&1 \
        || qual_die "LVM leg needs ${tool} on the qualification host"
done

# Identity guard (host-safety pattern): building the tests from THIS tree
# only tests the deployed build if chv-stord-backends is identical.
CANDIDATE_SHA="$(cat "${QUAL_BINARY_DIR}/CANDIDATE_SHA" 2>/dev/null || true)"
if [ -n "$CANDIDATE_SHA" ]; then
    if git -C "$REPO_ROOT" diff --quiet "$CANDIDATE_SHA" HEAD -- crates/chv-stord-backends; then
        qual_pass "candidate identity: crates/chv-stord-backends identical at ${CANDIDATE_SHA:0:8} and HEAD"
    else
        qual_die "crates/chv-stord-backends DIFFERS between candidate ${CANDIDATE_SHA:0:8} and HEAD — building from this tree would not test the candidate"
    fi
else
    qual_warn "no candidate sha available — identity check skipped; results apply to THIS tree only"
fi

# Baseline for the residue assertions.
LOOPS_BEFORE="$(losetup -a 2>/dev/null | cut -d: -f1 | sort)"

# Build the test binary (host-safety pattern). NOTE: the pipeline's
# non-zero status relies on `set -o pipefail` (line ~55) — without it
# `tail -5` would mask a cargo failure and the find below could pick a
# STALE test binary from a previous build. Do not remove pipefail.
qual_info "building chv-stord-backends test binaries (cargo test --no-run)..."
if ! (cd "$REPO_ROOT" && cargo test -p chv-stord-backends --no-run 2>&1 | tail -5); then
    qual_die "cargo test --no-run failed for chv-stord-backends"
fi
TEST_BIN="$(find "${REPO_ROOT}/target/debug/deps" -maxdepth 1 -name 'lvm_real-*' -type f -executable -printf '%T@ %p\n' 2>/dev/null | sort -nr | head -1 | cut -d' ' -f2-)"
[ -n "$TEST_BIN" ] || qual_die "could not locate the lvm_real test binary under target/debug/deps"
qual_info "test binary: ${TEST_BIN}"

# Provision the disposable VG (the operator model: stord consumes
# pre-provisioned volumes; provisioning is out-of-band by design).
# Interrupt safety (review of #382): from loop attach until the explicit
# teardown below, an INT/TERM must not leak the loop device + VG + backing
# file — the residue assertions only run on normal completion. The cleanup
# is idempotent and best-effort (nothing here can touch host LVM state:
# the VG name is uniquely ours).
LVM_BACKING="${QUAL_TEST_DIR}/m45-lvm-backing.img"
LVM_LOOP=""
# Idempotent, best-effort cleanup — safe on ANY exit path and safe to run
# twice. Nothing here can touch host LVM state: the VG name is uniquely
# ours (see the LVM_VG comment above).
lvm_leg_cleanup() {
    vgremove -f "${LVM_VG}" >/dev/null 2>&1 || true
    [ -n "${LVM_LOOP}" ] && losetup -d "${LVM_LOOP}" >/dev/null 2>&1 || true
    rm -f "${LVM_BACKING}" 2>/dev/null || true
}
# From backing-file creation until the explicit teardown below, ANY exit —
# a provisioning qual_die (no free loop, pvcreate/vgcreate failure), an
# INT/TERM, or a later failure — must not leak the backing file, loop
# device, or a half-built VG. The EXIT trap owns cleanup on every exit
# path; INT/TERM route through `exit 1` so it fires exactly once.
# (Comprehensive-review follow-up: the previous INT/TERM-only trap missed
# the qual_die provisioning failures — exactly where residue is created,
# and a half-failed vgcreate left the FIXED VG name behind, poisoning the
# next run's vgcreate.)
trap lvm_leg_cleanup EXIT
trap 'exit 1' INT TERM
truncate -s "${LVM_BACKING_MB}M" "$LVM_BACKING"
LVM_LOOP="$(losetup -f --show "$LVM_BACKING")"
[ -n "$LVM_LOOP" ] || qual_die "no free loop device"
pvcreate -f "$LVM_LOOP" >/dev/null 2>&1 || qual_die "pvcreate failed"
vgcreate "$LVM_VG" "$LVM_LOOP" >/dev/null 2>&1 || qual_die "vgcreate failed"
qual_pass "loopback VG provisioned: ${LVM_LOOP} → ${LVM_VG} ($(vgs "$LVM_VG" --noheadings -o vg_size 2>/dev/null | tr -d ' '))"

# Run the real-LVM contract tests serially (snapshots claim 100%FREE).
# The three #379 DP2 tests (create-on-open + its two refusals) run with
# the contract suite — they are the new provisioning contract.
LVM_TESTS="lvm_real_open_export_and_block_roundtrip lvm_real_open_rejects_wrong_class \
lvm_real_open_provisions_absent_lv_with_size lvm_real_open_refuses_absent_lv_without_size \
lvm_real_open_rejects_seed_from lvm_real_snapshot_is_copy_on_write lvm_real_clone_copies_data \
lvm_real_resize_grows_volume lvm_real_read_only_policy_blocks_writes lvm_real_health_reflects_existence"
LVM_FAILED=0
for test_name in $LVM_TESTS; do
    qual_info "running ${test_name} (ignored/root-gated real-LVM test)..."
    if CHV_LVM_TEST_VG="$LVM_VG" "$TEST_BIN" --ignored --exact --nocapture "$test_name" \
        > "${EVIDENCE_DIR}/lvm-${test_name}.log" 2>&1; then
        qual_pass "lvm-real: ${test_name}"
    else
        qual_error "lvm-real: ${test_name} FAILED (see ${EVIDENCE_DIR}/lvm-${test_name}.log)"
        LVM_FAILED=1
    fi
done

# Teardown + residue assertions (forbidden outcomes).
vgremove -f "$LVM_VG" >/dev/null 2>&1 || qual_error "vgremove failed"
pvremove "$LVM_LOOP" >/dev/null 2>&1 || qual_error "pvremove failed"
losetup -d "$LVM_LOOP" 2>/dev/null || qual_error "losetup -d failed"
rm -f "$LVM_BACKING"
trap - INT TERM EXIT   # explicit teardown done — no exit path needs the LVM cleanup anymore

[ -z "$(vgs --noheadings -o vg_name 2>/dev/null | grep -x "$LVM_VG")" ] \
    && qual_pass "no VG residue (${LVM_VG} removed)" \
    || qual_error "VG ${LVM_VG} still present"
[ -z "$(lvs --noheadings -o lv_name,vg_name 2>/dev/null | grep "$LVM_VG")" ] \
    && qual_pass "no LV residue in ${LVM_VG}" \
    || qual_error "LVs remain in ${LVM_VG}: $(lvs "$LVM_VG" --noheadings 2>/dev/null)"
losetup "$LVM_LOOP" >/dev/null 2>&1 \
    && qual_error "loop device ${LVM_LOOP} still attached" \
    || qual_pass "loop device ${LVM_LOOP} detached"
LOOPS_AFTER="$(losetup -a 2>/dev/null | cut -d: -f1 | sort)"
NEW_LOOPS="$(comm -13 <(printf '%s\n' "$LOOPS_BEFORE") <(printf '%s\n' "$LOOPS_AFTER") | grep -v '^$' || true)"
[ -z "$NEW_LOOPS" ] \
    && qual_pass "no new loop devices remain" \
    || qual_error "new loop devices remain: ${NEW_LOOPS}"
[ ! -f "$LVM_BACKING" ] \
    && qual_pass "loopback backing file removed" \
    || qual_error "backing file remains: ${LVM_BACKING}"

[ "$LVM_FAILED" = "0" ] \
    && qual_pass "LVM backend contract proven on real LVM (10 root-gated tests)" \
    || qual_error "LVM backend contract has failures"

save_evidence "leg-f lvm done"

# ---------------------------------------------------------------------------
# Leg G — LVM profile (VM-integrated, #379): node backend flip → lvm-class
# VM create (DP2 create-on-open) → out-of-band seed → boot → persist →
# teardown. The agent restart is the m4.3-proven shape and is REQUIRED
# here: the agent parses stord_config_path at startup (DP4 inventory
# reporting + DP5 locator shaping), so flipping stord alone would leave
# the agent reporting/shaping against a backend class it no longer
# serves. Seeding is out-of-band (qemu-img convert onto the LV) — LVM
# has no seed path by design (DP2 scope cut, documented in
# docs/OPERATIONS.md); LV reclamation on VM delete is out-of-band too
# (stord closes the session but never lvremoves).
# ---------------------------------------------------------------------------
qual_info "--- Leg G: LVM (VM-integrated) — backend flip → lvm-class vm create → out-of-band seed → boot/persist"

command -v qemu-img >/dev/null 2>&1 \
    || qual_die "Leg G needs qemu-img on the qualification host"

# stop_daemon PID — SIGTERM, wait up to 10 s, then SIGKILL (m4.3's shape).
stop_daemon() {
    local pid="$1"
    kill "$pid" 2>/dev/null || true
    for _ in $(seq 1 50); do
        kill -0 "$pid" 2>/dev/null || return 0
        sleep 0.2
    done
    kill -9 "$pid" 2>/dev/null || true
}

# 1. Provision Leg G's OWN loopback VG FIRST — stord's DP2 fail-closed
#    startup guard (verify_volume_group) aborts the daemon when
#    backend_type=lvm names a VG that does not exist; provisioning the
#    VG before the flip keeps the respawn thrash-free.
LVM_BACKING_G="${QUAL_TEST_DIR}/m45-lvm-g-backing.img"
LVM_LOOP_G=""
VOL3_ID=""
VOL3_LV=""
LOOPS_BEFORE_G="$(losetup -a 2>/dev/null | cut -d: -f1 | sort)"
# Idempotent, best-effort cleanup on ANY exit path (Leg F's pattern).
lvm_g_cleanup() {
    [ -n "$VOL3_LV" ] && lvremove -f "$VOL3_LV" >/dev/null 2>&1 || true
    vgremove -f "${LVM_VG_G}" >/dev/null 2>&1 || true
    [ -n "${LVM_LOOP_G}" ] && losetup -d "${LVM_LOOP_G}" >/dev/null 2>&1 || true
    rm -f "${LVM_BACKING_G}" 2>/dev/null || true
}
trap lvm_g_cleanup EXIT
trap 'exit 1' INT TERM
truncate -s "${LVM_BACKING_GB_G}G" "$LVM_BACKING_G"
LVM_LOOP_G="$(losetup -f --show "$LVM_BACKING_G")"
[ -n "$LVM_LOOP_G" ] || qual_die "no free loop device (Leg G)"
pvcreate -f "$LVM_LOOP_G" >/dev/null 2>&1 || qual_die "pvcreate failed (Leg G)"
vgcreate "$LVM_VG_G" "$LVM_LOOP_G" >/dev/null 2>&1 || qual_die "vgcreate failed (Leg G)"
qual_pass "Leg G loopback VG provisioned: ${LVM_LOOP_G} → ${LVM_VG_G}"

# 2. Flip the operator stord.toml to the LVM shape (backup first). The
#    flip only APPENDS backend_type/lvm_volume_group, so every deploy
#    key survives into the LVM daemon by construction — including the
#    #376 path_allowlist and the #379 device_allowlist the Leg G open
#    must pass.
STORD_TOML="${QUAL_TEST_DIR}/stord.toml"
cp "$STORD_TOML" "${QUAL_TEST_DIR}/stord.toml.local-backup"
printf '\n# m4.5 Leg G (#379): LVM flip, appended on top of the deploy shape\nbackend_type = "lvm"\nlvm_volume_group = "%s"\n' \
    "$LVM_VG_G" >> "$STORD_TOML"
qual_pass "operator stord.toml flipped to backend_type=lvm (vg ${LVM_VG_G}; backup: stord.toml.local-backup)"

# 3. Restart the agent: its shutdown kills the supervised stord, and its
#    startup respawns stord from stord_config_path — now the LVM shape,
#    through the DP2 vgs guard — while the agent itself re-parses the
#    same file (DP4 inventory + DP5 locator shaping). A still-listening
#    stord is stopped explicitly: the supervisor ADOPTS a live socket
#    and would otherwise keep the local-class daemon serving.
AGENT_PID_G_BEFORE="$QUAL_AGENT_PID"
stop_daemon "$QUAL_AGENT_PID"
STORD_PID_G="$(stord_pid)"
[ -z "$STORD_PID_G" ] || stop_daemon "$STORD_PID_G"
rm -f "${STORD_DIR}/api.sock" "${QUAL_AGENT_DIR}/api.sock" "${QUAL_AGENT_DIR}/core.sock"
"${QUAL_BINARY_DIR}/chv-agent" "${QUAL_TEST_DIR}/agent.toml" \
    >> "${QUAL_LOGS_DIR}/agent.log" 2>&1 &
QUAL_AGENT_PID=$!
pids_current
wait_for "agent gRPC socket up after LVM restart" 60 \
    test -S "${QUAL_AGENT_DIR}/api.sock" \
    || qual_die "agent did not come back (Leg G) — log: $(tail -30 "${QUAL_LOGS_DIR}/agent.log")"
wait_for "stord respawned from the LVM config (DP2 vgs guard passed)" \
    "$STORD_RESTART_TIMEOUT" stord_socket_live \
    || qual_die "stord did not come back on the LVM config (Leg G) — agent log: $(tail -30 "${QUAL_LOGS_DIR}/agent.log")"
qual_pass "agent + stord restarted on the LVM config (agent pid ${AGENT_PID_G_BEFORE} → ${QUAL_AGENT_PID})"

# The respawned stord must exec the operator config and run the LVM
# backend (its startup line lands in agent.log via inherited stdio —
# supervisor.rs M4.4 lesson).
STORD_CFG_G="$(stord_config_path)"
[ "$STORD_CFG_G" = "$STORD_TOML" ] \
    && qual_pass "LVM stord execs the operator config (${STORD_CFG_G})" \
    || qual_error "LVM stord is NOT the operator config: ${STORD_CFG_G:-unresolved}"
# tracing renders a string field as backend_type="lvm" and interleaves ANSI
# escapes around the key/value, so match the quoted value with a wildcard
# rather than the literal backend_type=lvm form (which never matches).
grep -aqE 'backend_type.*"lvm"' "${QUAL_LOGS_DIR}/agent.log" \
    && qual_pass "stord initialized the LVM backend (backend_type=\"lvm\" in agent.log)" \
    || qual_error "no backend_type=\"lvm\" startup line in agent.log — the respawned stord is not the LVM daemon"

# DP4: the node's inventory must report the REAL backend class.
node_reports_lvm() {
    [ "$(sqlite_query "$QUAL_DB" \
        "SELECT storage_classes FROM node_inventory WHERE node_id='${QUAL_NODE_ID}'" 2>/dev/null | head -1)" = '["lvm"]' ]
}
wait_for "node inventory reports storage_classes=[\"lvm\"] (DP4)" 180 node_reports_lvm \
    && qual_pass "node inventory reports the real backend class (DP4: [\"lvm\"])" \
    || qual_error "node inventory never reported lvm (DP4): $(sqlite_query "$QUAL_DB" "SELECT storage_classes FROM node_inventory WHERE node_id='${QUAL_NODE_ID}'" 2>/dev/null | head -1)"
save_evidence "leg-g backend flipped"

# Placement refuses a Degraded node. The agent restart above reported
# TenantReady → Degraded on the tick that saw the supervised stord down, and
# DP4's inventory row lands on the agent's FIRST tick (#913), before the agent
# has climbed back to TenantReady. The 2026-12-12 full lane (run 48913210110)
# created inside that window and was refused with `lifecycle state is
# Degraded`; wait for the observed state, exactly as Legs C and the m4.7
# retries do.
wait_for "node returned to TenantReady after the LVM restart" 60 node_is_tenant_ready \
    || qual_die "node stayed Degraded after the LVM restart (placement would refuse)"

# 4. lvm-class VM create: storage_class=lvm boot volume, image_ref
#    "default" (NO seed — the LVM contract has none), volume_size_gb
#    sized above the guest image's 3.5 GiB virtual size.
create_vm_lvm() {
    local name="$1" cpu="$2" mem="$3" size_gb="$4" payload http
    payload="$(python3 - "$name" "$cpu" "$mem" "$size_gb" "$M45_MARKER" <<'PYEOF'
import json, sys
name, cpu, mem, size_gb, marker = sys.argv[1:6]
userdata = (
    "#cloud-config\n"
    "bootcmd:\n"
    "  - [ sh, -c, 'if [ -f /var/lib/m45.marker ]; then "
    "echo \"M45-MARKER-READBACK:$(cat /var/lib/m45.marker)\" > /dev/console; fi' ]\n"
    "runcmd:\n"
    "  - [ sh, -c, "
    f"'echo \"{marker}\" > /var/lib/m45.marker; "
    "echo \"M45-MARKER-WRITTEN:$(cat /var/lib/m45.marker)\" > /dev/console' ]\n"
)
print(json.dumps({
    "name": name,
    "cpu_count": int(cpu),
    "memory_mb": int(mem),
    "image_ref": "default",
    "network_id": "default",
    "storage_class": "lvm",
    "volume_size_gb": int(size_gb),
    "cloud_init_userdata": userdata,
}))
PYEOF
)" || { qual_error "could not build lvm vm-create payload for ${name}"; return 1; }
    http="$(curl -s -o "${EVIDENCE_DIR}/vm-create-${name}.json" -w '%{http_code}' \
        -X POST "${QUAL_BFF_URL}/v1/vms/create" \
        -H "Authorization: Bearer $(bff_token)" -H "Content-Type: application/json" \
        -d "$payload")"
    [ "$http" = "200" ] \
        || { qual_error "BFF vm create ${name} failed (HTTP ${http}): $(cat "${EVIDENCE_DIR}/vm-create-${name}.json" 2>/dev/null)"; return 1; }
    python3 -c '
import json, sys
data = json.load(open(sys.argv[1]))
print(data.get("vm_id") or data.get("id") or "")' "${EVIDENCE_DIR}/vm-create-${name}.json"
}

VM3_ID="$(create_vm_lvm qual-stor-lvm 2 1024 4)" || qual_die "lvm-class vm create failed (Leg G)"
qual_pass "lvm-class vm created: qual-stor-lvm (${VM3_ID})"
# BFF create is asynchronous and requests Running; #1036 makes the create
# operation include the guest boot. The fresh LV is intentionally blank until
# the operator seed below, so the expected create-time boot verdict is the
# durable correction to Failed/BOOT_DID_NOT_EXECUTE. The original CreateVm row
# is first marked Succeeded at submit-level ack, before the Core effect runs;
# `task watch` exits on that false success. Wait for the corrected row, then
# render it through task watch for evidence. Never touch the LV on the
# submit-level acknowledgement.
VM3_CREATE_TASK="$(python3 -c '
import json, sys
try:
    print(json.load(open(sys.argv[1])).get("task_id") or "")
except Exception:
    print("")' "${EVIDENCE_DIR}/vm-create-qual-stor-lvm.json")"
[ -n "$VM3_CREATE_TASK" ] || qual_die "lvm-class vm create returned no task_id (Leg G)"
VM3_CREATE_TASK_LOG="${EVIDENCE_DIR}/vm-create-qual-stor-lvm.task.log"
VM3_CREATE_ROW=""
VM3_CREATE_DEADLINE=$((SECONDS + CREATE_TASK_TIMEOUT))
while :; do
    VM3_CREATE_ROW="$(sqlite_query "$QUAL_DB" \
        "SELECT status || '|' || COALESCE(error_code, '') FROM operations WHERE operation_id='${VM3_CREATE_TASK}'")"
    case "$VM3_CREATE_ROW" in
        Failed\|*) break ;;
    esac
    if [ "$SECONDS" -ge "$VM3_CREATE_DEADLINE" ]; then
        qual_chvctl task watch "$VM3_CREATE_TASK" --timeout 1 \
            > "$VM3_CREATE_TASK_LOG" 2>&1 || true
        qual_die "lvm-class create task ${VM3_CREATE_TASK} never left submit-level Succeeded for the corrected effect outcome (CP row: ${VM3_CREATE_ROW:-missing}, Leg G): $(tail -20 "$VM3_CREATE_TASK_LOG" 2>/dev/null)"
    fi
    sleep 2
done
qual_pass "lvm-class create effect reached terminal Failed; submit-level Succeeded is no longer masking the outcome"
qual_chvctl task watch "$VM3_CREATE_TASK" --timeout "$CREATE_TASK_TIMEOUT" \
    > "$VM3_CREATE_TASK_LOG" 2>&1 || true
if grep -Eq '^[[:space:]]*Status:[[:space:]]+Failed[[:space:]]*$' "$VM3_CREATE_TASK_LOG" \
    && grep -Eq '^[[:space:]]*Cause:[[:space:]]+BOOT_DID_NOT_EXECUTE([[:space:]]|$)' "$VM3_CREATE_TASK_LOG"; then
    qual_pass "lvm-class create task settled with the expected blank-LV boot verdict (task ${VM3_CREATE_TASK})"
else
    qual_die "lvm-class create task ${VM3_CREATE_TASK} failed with an unexpected create-effect verdict (CP row: ${VM3_CREATE_ROW}, Leg G): $(tail -20 "$VM3_CREATE_TASK_LOG" 2>/dev/null)"
fi
VOL3_ID="$(volume_id_of "$VM3_ID")"
[ -n "$VOL3_ID" ] || qual_die "no volume in volume_desired_state for ${VM3_ID} (Leg G)"
VOL3_CLASS="$(volume_field "$VOL3_ID" storage_class)"
[ "$VOL3_CLASS" = "lvm" ] \
    && qual_pass "boot volume carries storage_class=lvm in the CP DB (${VOL3_ID})" \
    || qual_error "boot volume storage_class is '${VOL3_CLASS:-NULL}', expected lvm"

# 5. DP2 create-on-open: the reconcile dispatch carries size_bytes and
#    the LVM backend provisions the ABSENT LV (lvcreate). The block
#    device appearing IS the proof — no operator pre-provisioning ran.
VOL3_LV="/dev/${LVM_VG_G}/${VOL3_ID}"
lv_provisioned() { [ -b "$VOL3_LV" ]; }
wait_for "boot LV provisioned via DP2 create-on-open (${VOL3_LV})" \
    "$DISPATCH_TIMEOUT" lv_provisioned \
    && qual_pass "boot LV provisioned by create-on-open: ${VOL3_LV}" \
    || qual_die "LV never materialized (DP2 create-on-open): ${VOL3_LV}"
LV3_SIZE_BYTES="$(blockdev --getsize64 "$VOL3_LV" 2>/dev/null || echo 0)"
[ "$LV3_SIZE_BYTES" -ge 4294967296 ] \
    && qual_pass "LV size honors the requested capacity (${LV3_SIZE_BYTES} bytes ≥ 4 GiB)" \
    || qual_warn "LV size ${LV3_SIZE_BYTES} < requested 4 GiB"

# The stord session: the open went through the dm-path locator
# (/dev/mapper/{vg}-{vid}, DP5) and the device_allowlist admitted it —
# a denied locator would have failed the open (and the LV would never
# have been provisioned).
stord_session_open_g() { [ "$(stord_sessions "$VOL3_ID")" -ge 1 ]; }
wait_for "stord session open for the LV volume (DP5 locator passed the device_allowlist)" \
    "$DISPATCH_TIMEOUT" stord_session_open_g \
    && qual_pass "stord session open (dm-path locator admitted by device_allowlist)" \
    || qual_error "no stord session row for ${VOL3_ID}"
{
    echo "### leg-g lvs ($(date -u +%FT%TZ))"
    lvs "$LVM_VG_G" --noheadings 2>/dev/null || true
} >> "${EVIDENCE_DIR}/host-state.txt"
save_evidence "leg-g lvm volume provisioned"

# 6. Out-of-band seeding (the documented operator model). The create-time
#    boot above must be stopped first: CH holds an exclusive OFD write lock
#    while running, and a concurrent qemu-img writer can also hold a shared
#    lock that makes CH's boot fail. Wait for the VMM to be reaped, then
#    prove the LV is lock-free before writing the seed. qemu-img convert
#    respects the target's bounds — the 4 GiB LV holds the image's 3.5 GiB
#    virtual size.
qual_chvctl vm stop "$VM3_ID" >/dev/null \
    || qual_die "vm stop failed after create-time boot for ${VM3_ID} (Leg G)"
wait_vm_guest_stopped "$VM3_ID" "$STOP_TIMEOUT" \
    || qual_die "create-time VMM did not stop before out-of-band seeding (Leg G)"
wait_for "boot LV is OFD-lock-free before out-of-band seed (${VOL3_LV})" \
    "$DISPATCH_TIMEOUT" path_ofd_write_lock_free "$VOL3_LV" \
    || qual_die "LV still has an OFD lock; refusing to seed under a live writer (Leg G)"
qemu-img convert -O raw "$GUEST_IMAGE_PATH" "$VOL3_LV" \
    || qual_die "out-of-band seed (qemu-img convert) failed onto ${VOL3_LV}"
qual_pass "boot LV seeded out-of-band (qemu-img convert → ${VOL3_LV})"

# 7. Boot from the LV + guest WRITE (the marker, on vda = the LV).
qual_chvctl vm start "$VM3_ID" >/dev/null || qual_die "vm start failed for ${VM3_ID} (Leg G)"
wait_boot "$VM3_ID" || qual_die "guest did not boot from the LVM boot volume (Leg G)"
wait_for "guest wrote the marker on the LVM boot volume (console)" "$LOGIND_TIMEOUT" \
    console_has "$VM3_ID" "M45-MARKER-WRITTEN:${M45_MARKER}" \
    || qual_die "marker write never appeared in the guest console (Leg G)"
qual_pass "guest WROTE the marker on the LVM boot volume: ${M45_MARKER}"
save_console_evidence "$VM3_ID" leg-g

# 8. stop → start → the SAME bytes read back (LV persistence across the
#    attach/detach cycle).
qual_chvctl vm stop "$VM3_ID" >/dev/null || qual_error "vm stop failed for ${VM3_ID} (Leg G)"
wait_vm_guest_stopped "$VM3_ID" || qual_die "vm did not stop (Leg G)"
qual_chvctl vm start "$VM3_ID" >/dev/null || qual_die "vm re-start failed for ${VM3_ID} (Leg G)"
wait_for "vm ${VM3_ID}: re-booted (logind lines in the fresh console)" \
    "$LOGIND_TIMEOUT" \
    console_has "$VM3_ID" "systemd-logind" \
    || qual_die "guest did not re-boot (Leg G)"
wait_for "guest read the marker back (LVM console)" "$LOGIND_TIMEOUT" \
    console_has "$VM3_ID" "M45-MARKER-READBACK:${M45_MARKER}" \
    || qual_die "marker read-back never appeared in the guest console (Leg G)"
qual_pass "guest READ BACK the same marker after restart on the LV: ${M45_MARKER}"
save_console_evidence "$VM3_ID" leg-g-restart

# 9. Delete → session closed; the LV itself REMAINS (stord never
#    lvremoves — the out-of-band reclamation model; asserted, then
#    cleaned up with the VG below).
qual_chvctl vm delete "$VM3_ID" >/dev/null || qual_error "vm delete failed for ${VM3_ID} (Leg G)"
wait_vm_stopped "$VM3_ID" || qual_error "vm ${VM3_ID} did not stop for delete (Leg G)"
wait_for "vm ${VM3_ID}: CH gone" 30 vm_ch_gone "$VM3_ID" || true
vm3_session_closed() { [ "$(stord_sessions "$VOL3_ID")" = "0" ]; }
wait_for "stord session for ${VOL3_ID} closed on delete" "$DISPATCH_TIMEOUT" \
    vm3_session_closed \
    && qual_pass "stord session closed on VM delete (LVM)" \
    || qual_error "stord session for ${VOL3_ID} NOT closed on VM delete"
[ -b "$VOL3_LV" ] \
    && qual_pass "LV retained on VM delete (out-of-band reclamation: operator lvremoves)" \
    || qual_warn "LV disappeared on VM delete (unexpected — stord does not remove LVs)"
save_evidence "leg-g lvm vm deleted"

# 10. Restore the local shape and restart the agent (the flip's mirror;
#     leaves the deployment in the state the Summary and deploy teardown
#     expect: local backend, operator config restored byte-for-byte).
cp "${QUAL_TEST_DIR}/stord.toml.local-backup" "$STORD_TOML"
rm -f "${QUAL_TEST_DIR}/stord.toml.local-backup"
stop_daemon "$QUAL_AGENT_PID"
STORD_PID_G="$(stord_pid)"
[ -z "$STORD_PID_G" ] || stop_daemon "$STORD_PID_G"
rm -f "${STORD_DIR}/api.sock" "${QUAL_AGENT_DIR}/api.sock" "${QUAL_AGENT_DIR}/core.sock"
"${QUAL_BINARY_DIR}/chv-agent" "${QUAL_TEST_DIR}/agent.toml" \
    >> "${QUAL_LOGS_DIR}/agent.log" 2>&1 &
QUAL_AGENT_PID=$!
pids_current
wait_for "agent gRPC socket up after restore" 60 \
    test -S "${QUAL_AGENT_DIR}/api.sock" \
    || qual_die "agent did not come back (Leg G restore) — log: $(tail -30 "${QUAL_LOGS_DIR}/agent.log")"
wait_for "stord respawned on the restored local config" \
    "$STORD_RESTART_TIMEOUT" stord_socket_live \
    || qual_die "stord did not come back on the restored config (Leg G)"
node_reports_local() {
    [ "$(sqlite_query "$QUAL_DB" \
        "SELECT storage_classes FROM node_inventory WHERE node_id='${QUAL_NODE_ID}'" 2>/dev/null | head -1)" = '["local"]' ]
}
wait_for "node inventory back to storage_classes=[\"local\"]" 180 node_reports_local \
    && qual_pass "node inventory restored to [\"local\"]" \
    || qual_error "node inventory did not return to local after restore: $(sqlite_query "$QUAL_DB" "SELECT storage_classes FROM node_inventory WHERE node_id='${QUAL_NODE_ID}'" 2>/dev/null | head -1)"
qual_pass "deployment restored to the local backend (agent pid → ${QUAL_AGENT_PID})"

# 11. Teardown Leg G's VG + residue assertions (Leg F's pattern).
lvremove -f "$VOL3_LV" >/dev/null 2>&1 || qual_error "lvremove failed for ${VOL3_LV}"
vgremove -f "$LVM_VG_G" >/dev/null 2>&1 || qual_error "vgremove failed (Leg G)"
pvremove "$LVM_LOOP_G" >/dev/null 2>&1 || qual_error "pvremove failed (Leg G)"
losetup -d "$LVM_LOOP_G" 2>/dev/null || qual_error "losetup -d failed (Leg G)"
rm -f "$LVM_BACKING_G"
trap - INT TERM EXIT   # explicit teardown done

[ -z "$(vgs --noheadings -o vg_name 2>/dev/null | grep -x "$LVM_VG_G")" ] \
    && qual_pass "no Leg G VG residue (${LVM_VG_G} removed)" \
    || qual_error "VG ${LVM_VG_G} still present"
[ -z "$(lvs --noheadings -o lv_name,vg_name 2>/dev/null | grep "$LVM_VG_G")" ] \
    && qual_pass "no Leg G LV residue in ${LVM_VG_G}" \
    || qual_error "LVs remain in ${LVM_VG_G}: $(lvs "$LVM_VG_G" --noheadings 2>/dev/null)"
losetup "$LVM_LOOP_G" >/dev/null 2>&1 \
    && qual_error "loop device ${LVM_LOOP_G} still attached" \
    || qual_pass "loop device ${LVM_LOOP_G} detached"
LOOPS_AFTER_G="$(losetup -a 2>/dev/null | cut -d: -f1 | sort)"
NEW_LOOPS_G="$(comm -13 <(printf '%s\n' "$LOOPS_BEFORE_G") <(printf '%s\n' "$LOOPS_AFTER_G") | grep -v '^$' || true)"
[ -z "$NEW_LOOPS_G" ] \
    && qual_pass "no new loop devices remain (Leg G)" \
    || qual_error "new loop devices remain (Leg G): ${NEW_LOOPS_G}"
[ ! -f "$LVM_BACKING_G" ] \
    && qual_pass "Leg G loopback backing file removed" \
    || qual_error "Leg G backing file remains: ${LVM_BACKING_G}"
save_evidence "leg-g lvm-vm done"

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
pids_current
if [ "$QUAL_ERRORS" -gt 0 ]; then
    qual_error "M4.5 scenario finished with ${QUAL_ERRORS} error(s)"
    if [ -n "${QUAL_PRESERVE_DIR:-}" ]; then
        qual_error "test dir preserved for post-mortem: ${QUAL_PRESERVE_DIR}"
    else
        qual_info "test dir: ${QUAL_TEST_DIR} (deploy keeps it on failure)"
    fi
    exit 1
fi
qual_pass "M4.5 storage scenario complete: local file (VM-integrated) + LVM (stord layer + VM-integrated) qualified"
exit 0

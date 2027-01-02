#!/usr/bin/env bash
# nested-lab-invariants.sh — offline guardrails for the #480 nested-lab harness.
#
# Deliberately offline: no root, /dev/kvm, network mutation, libvirt, or VM
# launch. Every host command is either never invoked (render/provision refusal)
# or a stubbed read-only probe (deprovision/cleanup dry-run plan) whose argv is
# asserted below. Fails loudly if a safety guard is removed.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HARNESS="${REPO_ROOT}/scripts/labs/nested-lab/nested_lab.py"
TOPOLOGY="${REPO_ROOT}/scripts/labs/nested-lab/topology.json"
SCENARIOS="${REPO_ROOT}/scripts/labs/nested-lab/scenarios.json"
MATRIX_DOC="${REPO_ROOT}/docs/labs/nested-lab-matrix.md"
PYTHON="${PYTHON:-python3}"
rc=0

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    rc=1
}

pass() {
    printf 'ok: %s\n' "$*"
}

# ---------------------------------------------------------------------------
# 1. Static guardrail and non-claim invariants
# ---------------------------------------------------------------------------
if [ -x "$HARNESS" ]; then
    pass "nested-lab harness exists and is executable"
else
    fail "missing executable nested-lab harness: $HARNESS"
fi

if [ -f "$TOPOLOGY" ]; then
    pass "topology definition exists"
else
    fail "missing topology definition: $TOPOLOGY"
fi

if [ -f "$SCENARIOS" ]; then
    pass "scenario manifest exists"
else
    fail "missing scenario manifest: $SCENARIOS"
fi

if [ -f "$MATRIX_DOC" ] \
    && grep -qi 'No live' "$MATRIX_DOC" \
    && grep -q 'declared — unrun' "$MATRIX_DOC" \
    && grep -qi 'no qualification claim' "$MATRIX_DOC"; then
    pass "scenario/failure matrix declares rows unrun with explicit non-claims"
else
    fail "matrix doc lost its unrun/no-live/non-claim disclosure"
fi

required_source_guards=(
    'refusing to provision without --execute'
    'nested=on,profile=host'
    'refusing to remove lab root while owned resources remain'
    'refusing deprovision while recorded PID ownership is unresolved'
    'lab state topology does not match the shipped topology definition'
    'lab ownership state on disk no longer matches the loaded lab state'
    'planned lab link .* is a protected host interface'
    'must have mode'
    'must not be hard-linked'
    'unsafe lab root parent'
    "ambiguous '//' anchor"
    'executable identity'
    'fd-relative validated identity required'
    'require_lab_link'
    'ownership_nonce'
    'chv-nested-lab-scenario-manifest-v1'
    'chv-nested-lab-scenario-plan-v1'
    'chv-nested-lab-run-record-v1'
    'failure preservation'
    'offline-dry-run'
    'executes_scenarios'
    'unknown scenario id'
    'unknown scenario profile'
    'duplicate object key'
    'timestamp must be a valid UTC date/time'
    'refusing to reuse existing bundle dir'
    'offline-skeleton'
    'chv-nested-lab-run-bundle-seal-v1'
    'chv-nested-lab-run-bundle-validate-v1'
    'refusing to overwrite existing SHA256SUMS'
    'missing SHA256SUMS'
    'invalid run bundle'
    'run bundle contains symlink'
    'run bundle contains unreferenced file'
    'run bundle contains non-regular file'
    'whitespace, control, or backslash'
    'must be valid UTF-8'
    'unsafe run bundle dir'
    'O_NONBLOCK'
    'normalised relative path'
    'SHA-256 mismatch'
    'seal-run-bundle'
    'validate-run-bundle'
    'CHV_WINDOW_HOST_MARKER'
    '/run/chv/window-host.lock'
    'def refuse_if_window_host_reserved'
    'os.lstat'
    'O_NOFOLLOW'
    'invalid marker path'
    'refusing to run on host reserved for the Stage C window'
    'lab/qualification runs must use a separate host'
)
for guard in "${required_source_guards[@]}"; do
    if grep -Eq -- "$guard" "$HARNESS"; then
        pass "harness keeps guard: ${guard}"
    else
        fail "harness lost guard: ${guard}"
    fi
done

if grep -q 'sysctl -w' "$HARNESS"; then
    fail "harness must not change host sysctl state (found sysctl -w)"
else
    pass "harness never writes host sysctl state"
fi

if grep -q 'statvfs(Path("/tmp"))' "$HARNESS"; then
    fail "harness must size the requested lab root filesystem, not hardcode /tmp"
else
    pass "harness disk preflight targets the requested lab root filesystem"
fi

if grep -Eq '/etc/chv|/var/lib/chv' "$HARNESS"; then
    fail "harness must not touch installed CHV host state (/etc/chv or /var/lib/chv)"
else
    pass "harness does not touch installed CHV host state"
fi

if "$PYTHON" -B - "$TOPOLOGY" <<'PY'
import json
import sys

topology = json.load(open(sys.argv[1], encoding="utf-8"))
assert topology["schema"] == "chv-nested-lab-topology-v1"
assert topology["profiles"]["3-node"]["node_count"] == 3
assert topology["profiles"]["5-node"]["node_count"] == 5
assert "eth0" in topology["protected"]["interfaces"]
assert "10.1.199.0/24" in topology["protected"]["cidrs"]
assert topology["networks"]["management"]["host_cidr"] == "192.168.122.0/24"
assert topology["networks"]["storage"]["host_cidr"] == "192.168.123.0/24"
assert topology["networks"]["migration"]["host_cidr"] == "10.77.0.0/24"
PY
then
    pass "topology JSON pins 3/5-node profiles and protected host boundaries"
else
    fail "topology JSON failed schema/protected-boundary validation"
fi

# ---------------------------------------------------------------------------
# 2. Topology CLI is deterministic and 5-node is parameterization only
# ---------------------------------------------------------------------------
out3="$("$PYTHON" -B "$HARNESS" topology --profile 3-node 2>&1)"
rc3=$?
out5="$("$PYTHON" -B "$HARNESS" topology --profile 5-node 2>&1)"
rc5=$?
if [ "$rc3" -eq 0 ] \
    && printf '%s' "$out3" | grep -q 'profile=3-node nodes=3 control_plane=node2 enrolled_agents=2 vcpus=18 memory_gb=24 disk_gb=36' \
    && printf '%s' "$out3" | grep -q 'node1 role=agent mgmt=192.168.122.11/24 storage=192.168.123.11/24 migration=10.77.0.11/24' \
    && printf '%s' "$out3" | grep -q 'node2 role=control-plane mgmt=192.168.122.12/24'; then
    pass "3-node topology CLI matches the documented lab addresses/roles"
else
    fail "3-node topology CLI output changed (rc=${rc3})"
fi
if [ "$rc5" -eq 0 ] \
    && printf '%s' "$out5" | grep -q 'profile=5-node nodes=5 control_plane=node2 enrolled_agents=4 vcpus=30 memory_gb=40 disk_gb=60' \
    && printf '%s' "$out5" | grep -q 'node5 role=agent mgmt=192.168.122.15/24'; then
    pass "5-node topology CLI is parameterized without implying live coverage"
else
    fail "5-node topology CLI output changed (rc=${rc5})"
fi

if [ -f "$SCENARIOS" ] \
    && "$PYTHON" -B "$HARNESS" validate-scenarios --manifest "$SCENARIOS" >/dev/null 2>&1; then
    pass "scenario manifest validates offline against the declared matrix contract"
else
    fail "scenario manifest failed offline validation"
fi

# ---------------------------------------------------------------------------
# 3. Offline render/provision/cleanup behavior with stubbed host commands
# ---------------------------------------------------------------------------
tmp="$(mktemp -d "${TMPDIR:-/tmp}/nested-lab-invariants.XXXXXX")"
trap 'rm -rf -- "$tmp"' EXIT
fake_bin="${tmp}/fake-bin"
host_log="${tmp}/host-commands.log"
mkdir -p "$fake_bin"
: > "$host_log"
cat > "${fake_bin}/ip" <<'EOF'
#!/bin/sh
printf 'ip %s\n' "$*" >> "${FAKE_HOST_LOG:?}"
if [ "${1:-}" = link ] && [ "${2:-}" = show ]; then
    exit 0
fi
exit 1
EOF
cat > "${fake_bin}/iptables" <<'EOF'
#!/bin/sh
printf 'iptables %s\n' "$*" >> "${FAKE_HOST_LOG:?}"
if [ "${1:-}" = -t ] && [ "${2:-}" = nat ] && [ "${3:-}" = -C ]; then
    exit 0
fi
exit 1
EOF
for command in qemu-img cloud-localds ssh ssh-keygen; do
    cat > "${fake_bin}/${command}" <<'EOF'
#!/bin/sh
printf '%s %s\n' "$(basename "$0")" "$*" >> "${FAKE_HOST_LOG:?}"
exit 1
EOF
    chmod +x "${fake_bin}/${command}"
done
chmod +x "${fake_bin}/ip" "${fake_bin}/iptables"
export FAKE_HOST_LOG="$host_log"
run_offline() {
    PATH="${fake_bin}:${PATH}" "$PYTHON" -B "$HARNESS" "$@"
}

fixture="${tmp}/fixture"
mkdir -p "$fixture"
printf 'raw fixture\n' > "${fixture}/base.raw"
printf 'kernel fixture\n' > "${fixture}/vmlinuz"
printf 'initrd fixture\n' > "${fixture}/initrd.img"
printf '#!/bin/sh\necho cloud-hypervisor v55.0\n' > "${fixture}/cloud-hypervisor"
chmod +x "${fixture}/cloud-hypervisor"
printf 'private fixture\n' > "${fixture}/id_lab"
printf 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIfixture fixture@example.invalid\n' > "${fixture}/id_lab.pub"

# Offline scenario plan/dry-run must be deterministic, resolve declared fields,
# fail closed on unknown rows/profiles/malformed manifests, and invoke zero
# host commands.
: > "$host_log"
plan_json_1="${tmp}/scenario-plan-1.json"
plan_json_2="${tmp}/scenario-plan-2.json"
plan_text="${tmp}/scenario-plan.txt"
if run_offline scenario-plan --profile 3-node --scenario NL-E1 --json >"$plan_json_1" 2>&1 \
    && run_offline scenario-plan --profile 3-node --scenario NL-E1 --json >"$plan_json_2" 2>&1 \
    && cmp -s "$plan_json_1" "$plan_json_2" \
    && grep -q '"schema": "chv-nested-lab-scenario-plan-v1"' "$plan_json_1" \
    && grep -q '"mode": "offline-dry-run"' "$plan_json_1" \
    && grep -q '"executes_scenarios": false' "$plan_json_1" \
    && grep -q '"host_access": false' "$plan_json_1" \
    && grep -q '"NL-E1"' "$plan_json_1" \
    && grep -q '"prerequisites"' "$plan_json_1" \
    && grep -q '"expected_evidence"' "$plan_json_1" \
    && grep -q '"stop_conditions"' "$plan_json_1" \
    && [ ! -s "$host_log" ]; then
    pass "scenario-plan resolves declared rows deterministically with zero host commands"
else
    fail "scenario-plan failed or invoked host commands"
fi
if run_offline scenario-plan --profile 3-node --scenario NL-E1 >"$plan_text" 2>&1 \
    && grep -q 'offline dry-run (no host access, no scenario execution)' "$plan_text" \
    && grep -q 'required prerequisites:' "$plan_text" \
    && grep -q 'forbidden outcomes:' "$plan_text" \
    && grep -q 'expected evidence/artifacts:' "$plan_text" \
    && grep -q 'stop conditions:' "$plan_text" \
    && [ ! -s "$host_log" ]; then
    pass "scenario-plan text output prints prerequisites, assertions, evidence, and stop conditions"
else
    fail "scenario-plan text output is incomplete"
fi
plan_err="${tmp}/scenario-plan-unknown.err"
if run_offline scenario-plan --profile 3-node --scenario NL-Z9 >/dev/null 2>"$plan_err"; then
    fail "scenario-plan accepted an unknown scenario id"
elif grep -q 'unknown scenario id' "$plan_err" && [ ! -s "$host_log" ]; then
    pass "scenario-plan fails closed on unknown scenario ids without host commands"
else
    fail "scenario-plan did not fail closed on an unknown scenario id"
fi
if run_offline scenario-plan --profile 5-node --scenario NL-M5 >/dev/null 2>"$plan_err"; then
    fail "scenario-plan accepted a row not declared for the profile"
elif grep -q 'not declared for topology profile 5-node' "$plan_err" && [ ! -s "$host_log" ]; then
    pass "scenario-plan fails closed on rows not declared for the selected profile"
else
    fail "scenario-plan did not fail closed on a row outside the selected profile"
fi
malformed_manifest="${tmp}/malformed-scenarios.json"
printf '%s\n' '{"schema":"chv-nested-lab-scenario-manifest-v1","profiles":["3-node"],"scenarios":[]}' >"$malformed_manifest"
if run_offline scenario-plan --profile 3-node --scenario NL-E1 --manifest "$malformed_manifest" >/dev/null 2>"$plan_err"; then
    fail "scenario-plan accepted a malformed manifest"
elif grep -q 'invalid scenario manifest' "$plan_err" && [ ! -s "$host_log" ]; then
    pass "scenario-plan fails closed on a malformed manifest without host commands"
else
    fail "scenario-plan did not fail closed on a malformed manifest"
fi

lab_root="${tmp}/lab-three"
if run_offline render --profile 3-node \
    --lab-root "$lab_root" \
    --lab-key "${fixture}/id_lab" \
    --base-image "${fixture}/base.raw" \
    --ch-binary "${fixture}/cloud-hypervisor" \
    --kernel "${fixture}/vmlinuz" \
    --initramfs "${fixture}/initrd.img" >/dev/null 2>&1; then
    pass "render completes without invoking any host command"
else
    fail "offline render failed"
fi
if [ ! -s "$host_log" ]; then
    pass "render invoked zero host commands"
else
    fail "render invoked host commands: $(tr '\n' ';' < "$host_log")"
fi

if [ -f "${lab_root}/lab-state.json" ] \
    && [ -f "${lab_root}/net-setup.sh" ] \
    && [ -f "${lab_root}/launch-nodes.sh" ] \
    && [ -f "${lab_root}/verify-nodes.sh" ] \
    && [ -f "${lab_root}/node3/network-config" ]; then
    pass "render produced state, scripts, and three node cloud-init dirs"
else
    fail "render output is incomplete"
fi

rendered_syntax=1
for script in "${lab_root}"/*.sh; do
    if ! bash -n "$script"; then
        rendered_syntax=0
    fi
done
if [ "$rendered_syntax" -eq 1 ]; then
    pass "all rendered shell scripts pass bash -n"
else
    fail "a rendered shell script failed bash -n"
fi

if [ "$(grep -c 'nested=on,profile=host' "${lab_root}/launch-nodes.sh")" -eq 3 ] \
    && [ "$(grep -c -- '^--net\|    --net' "${lab_root}/launch-nodes.sh")" -eq 9 ] \
    && ! grep -q 'eth0' "${lab_root}/net-setup.sh" \
    && ! grep -q 'sysctl -w' "${lab_root}/net-setup.sh" \
    && grep -q 'iptables -t nat -A POSTROUTING -s 192.168.122.0/24 ! -d 192.168.122.0/24 -j MASQUERADE' "${lab_root}/net-setup.sh" \
    && [ "$(grep -c 'KVM_CREATE_VM_OK' "${lab_root}/verify-nodes.sh")" -eq 1 ]; then
    pass "rendered scripts keep nested flags, nine taps, scoped NAT, and no eth0/sysctl mutation"
else
    fail "rendered scripts lost a required network/nested-KVM guard"
fi

# Generated net-setup must refuse to mutate a pre-existing foreign link.
net_fake_bin="${tmp}/fake-net-bin"
net_host_log="${tmp}/net-host-commands.log"
mkdir -p "$net_fake_bin"
: > "$net_host_log"
real_cat="$(command -v cat)"
cat > "${net_fake_bin}/cat" <<EOF
#!/bin/sh
if [ "\${1:-}" = /proc/sys/net/ipv4/ip_forward ]; then
    printf '1\n'
    exit 0
fi
exec ${real_cat} "\$@"
EOF
cat > "${net_fake_bin}/ip" <<'EOF'
#!/bin/sh
printf 'ip %s\n' "$*" >> "${NET_HOST_LOG:?}"
case "$*" in
    "link show dev br-lab-mgmt") exit 0 ;;
    "-d -j link show dev br-lab-mgmt")
        printf '%s\n' '[{"ifname":"br-lab-mgmt","ifalias":"foreign-alias","linkinfo":{"info_kind":"bridge"}}]'
        exit 0
        ;;
    *) exit 1 ;;
esac
EOF
chmod +x "${net_fake_bin}/cat" "${net_fake_bin}/ip"
net_err="${tmp}/net-setup-foreign.err"
if PATH="${net_fake_bin}:${PATH}" NET_HOST_LOG="$net_host_log"     bash "${lab_root}/net-setup.sh" >/dev/null 2>"$net_err"; then
    fail "net-setup mutated or accepted a pre-existing foreign link"
elif ! grep -q 'not a lab-owned bridge' "$net_err"; then
    fail "net-setup failed without refusing the foreign link explicitly"
elif awk '
    /^ip link show dev br-lab-mgmt$/ { next }
    /^ip -d -j link show dev br-lab-mgmt$/ { next }
    { bad = 1; print }
    END { exit bad ? 1 : 0 }
' "$net_host_log"; then
    pass "net-setup refuses a pre-existing foreign link without mutating it"
else
    fail "net-setup issued a mutation against a foreign link"
fi

state_hash="$(sha256sum "${lab_root}/lab-state.json" | awk '{print $1}')"
if run_offline render --profile 3-node \
    --lab-root "$lab_root" \
    --lab-key "${fixture}/id_lab" \
    --base-image "${fixture}/base.raw" \
    --ch-binary "${fixture}/cloud-hypervisor" \
    --kernel "${fixture}/vmlinuz" \
    --initramfs "${fixture}/initrd.img" >/dev/null 2>&1; then
    fail "render reused an existing lab root"
elif [ "$(sha256sum "${lab_root}/lab-state.json" | awk '{print $1}')" = "$state_hash" ]; then
    pass "render refuses to reuse an existing lab root without rewriting state"
else
    fail "failed render mutated existing lab state"
fi

real_dir="${tmp}/real-dir"
mkdir -p "$real_dir"
ln -s "$real_dir" "${tmp}/link-dir"
if run_offline render --profile 3-node \
    --lab-root "${tmp}/link-dir/nested-lab" \
    --lab-key "${fixture}/id_lab" \
    --base-image "${fixture}/base.raw" \
    --ch-binary "${fixture}/cloud-hypervisor" \
    --kernel "${fixture}/vmlinuz" \
    --initramfs "${fixture}/initrd.img" >/dev/null 2>&1 \
    || [ -e "${real_dir}/nested-lab" ]; then
    fail "render accepted a symlink component in the lab root"
else
    pass "render refuses a symlinked lab root and writes nothing through it"
fi

# Provision without --execute must fail before any host command/root creation.
: > "$host_log"
fresh_root="${tmp}/lab-never-created"
if run_offline provision --profile 3-node \
    --lab-root "$fresh_root" \
    --lab-key "${fixture}/id_lab" \
    --base-image "${fixture}/base.raw" \
    --ch-binary "${fixture}/cloud-hypervisor" \
    --kernel "${fixture}/vmlinuz" \
    --initramfs "${fixture}/initrd.img" >/dev/null 2>&1; then
    fail "provision succeeded without --execute"
elif [ -e "$fresh_root" ] || [ -s "$host_log" ]; then
    fail "provision without --execute created a lab root or invoked host commands"
else
    pass "provision requires --execute and touches nothing without it"
fi

# Offline run-record validation accepts a valid record, rejects a hidden
# failure, and invokes no host command.
record_good="${tmp}/run-record-good.json"
record_bad="${tmp}/run-record-bad.json"
"$PYTHON" -B - "$record_good" "$record_bad" <<'PY'
import json
import sys

record = {
    "schema": "chv-nested-lab-run-record-v1",
    "run_id": "2026-12-30T120000Z-3-node-53b1fa2",
    "topology_profile": "3-node",
    "commit": "53b1fa23",
    "host_facts": {
        "nested_kvm": True,
        "kernel": "fixture",
        "cloud_hypervisor": "cloud-hypervisor v55.0",
    },
    "inputs": {
        key: {"path": f"/lab/{key}", "sha256": "a" * 64}
        for key in ("base_image", "ch_binary", "kernel", "initramfs")
    },
    "package_versions": {"chv-node": "0.4.0"},
    "rows": [
        {"id": "NL-S1", "status": "pass", "artifacts": ["artifacts/nl-s1.log"]}
    ],
    "not_run": [],
    "non_claims": ["fixture only; no qualification claim"],
    "overall_status": "pass",
}
with open(sys.argv[1], "w", encoding="utf-8") as handle:
    json.dump(record, handle)
bad = dict(record)
bad["rows"] = [
    {
        "id": "NL-S1",
        "status": "fail",
        "failure_reason": "retained failure",
        "artifacts": ["artifacts/nl-s1.log"],
    }
]
with open(sys.argv[2], "w", encoding="utf-8") as handle:
    json.dump(bad, handle)
PY
: > "$host_log"
if run_offline validate-run-record --record "$record_good" >/dev/null 2>&1 \
    && [ ! -s "$host_log" ]; then
    pass "validate-run-record accepts a valid record with zero host commands"
else
    fail "validate-run-record rejected a valid record or invoked host commands"
fi
record_err="${tmp}/run-record-bad.err"
if run_offline validate-run-record --record "$record_bad" >/dev/null 2>"$record_err"; then
    fail "validate-run-record accepted a hidden failure as overall pass"
elif grep -q 'failure preservation' "$record_err" && [ ! -s "$host_log" ]; then
    pass "validate-run-record rejects hidden failures without host commands"
else
    fail "validate-run-record did not fail closed on a hidden failure"
fi

# Offline run-bundle skeleton initializer: succeeds with zero host commands,
# produces a skeleton validate-run-record must reject, and refuses to reuse
# an existing bundle without mutating it or invoking host commands.
: > "$host_log"
init_bundle="${tmp}/run-bundle-3-node"
init_run_id="2026-12-30T120000Z-3-node-53b1fa2"
init_summary="${tmp}/run-bundle-init.json"
if run_offline init-run-bundle --profile 3-node --commit 53b1fa23 \
    --run-id "$init_run_id" --bundle-dir "$init_bundle" --json >"$init_summary" 2>&1 \
    && [ ! -s "$host_log" ] \
    && [ -f "${init_bundle}/run-record.json" ] \
    && [ -d "${init_bundle}/artifacts" ] \
    && [ "$(stat -c '%a' "$init_bundle")" = 700 ] \
    && [ "$(stat -c '%a' "${init_bundle}/artifacts")" = 700 ] \
    && [ "$(stat -c '%a' "${init_bundle}/run-record.json")" = 600 ] \
    && grep -q '"mode": "offline-skeleton"' "$init_summary" \
    && grep -q '"is_evidence": false' "$init_summary" \
    && grep -q '"offline": true' "$init_summary" \
    && grep -q '"skeleton": true' "$init_summary" \
    && grep -q '"not_run_count": 23' "$init_summary"; then
    pass "init-run-bundle creates a fail-closed offline skeleton with zero host commands"
else
    fail "init-run-bundle failed or invoked host commands"
fi
: > "$host_log"
if run_offline validate-run-record --record "${init_bundle}/run-record.json" \
    --artifact-base "${init_bundle}/artifacts" >/dev/null 2>"$plan_err"; then
    fail "validate-run-record accepted the unfilled run-bundle skeleton"
elif grep -q 'invalid run record' "$plan_err" && [ ! -s "$host_log" ]; then
    pass "validate-run-record rejects the unfilled run-bundle skeleton"
else
    fail "validate-run-record did not reject the skeleton fail-closed"
fi
init_record_hash="$(sha256sum "${init_bundle}/run-record.json" | awk '{print $1}')"
: > "$host_log"
if run_offline init-run-bundle --profile 3-node --commit 53b1fa23 \
    --run-id "$init_run_id" --bundle-dir "$init_bundle" >/dev/null 2>"$plan_err"; then
    fail "init-run-bundle reused an existing bundle dir"
elif grep -q 'refusing to reuse existing bundle dir' "$plan_err" \
    && [ "$(sha256sum "${init_bundle}/run-record.json" | awk '{print $1}')" = "$init_record_hash" ] \
    && [ ! -s "$host_log" ]; then
    pass "init-run-bundle refuses an existing bundle without mutation or host commands"
else
    fail "failed init-run-bundle mutated the existing bundle or invoked host commands"
fi

# Offline run-bundle sealing/integrity validation: seals an initialized bundle
# without host commands, validates its GNU-style SHA256SUMS, detects tampering,
# and refuses to overwrite an existing SHA256SUMS without mutation.
sealed_bundle="${tmp}/sealed-run-bundle"
mkdir -p "${sealed_bundle}/artifacts"
cp "$record_good" "${sealed_bundle}/run-record.json"
printf 'fixture artifact log\n' > "${sealed_bundle}/artifacts/nl-s1.log"
: > "$host_log"
seal_summary="${tmp}/run-bundle-seal.json"
if run_offline seal-run-bundle --bundle-dir "$sealed_bundle" --json >"$seal_summary" 2>&1 \
    && [ ! -s "$host_log" ] \
    && [ -f "${sealed_bundle}/SHA256SUMS" ] \
    && [ "$(stat -c '%a' "${sealed_bundle}/SHA256SUMS")" = 600 ] \
    && grep -q '"schema": "chv-nested-lab-run-bundle-seal-v1"' "$seal_summary" \
    && grep -q '"mode": "offline-seal"' "$seal_summary" \
    && grep -q '"offline": true' "$seal_summary" \
    && grep -q '"is_evidence": false' "$seal_summary" \
    && grep -q '"entry_count": 2' "$seal_summary" \
    && [ "$(wc -l < "${sealed_bundle}/SHA256SUMS")" -eq 2 ] \
    && head -n 1 "${sealed_bundle}/SHA256SUMS" \
        | grep -Eq '^[0-9a-f]{64}  artifacts/nl-s1\.log$' \
    && tail -n 1 "${sealed_bundle}/SHA256SUMS" \
        | grep -Eq '^[0-9a-f]{64}  run-record\.json$' \
    && (cd "$sealed_bundle" && sha256sum -c --strict SHA256SUMS >/dev/null 2>&1); then
    pass "seal-run-bundle writes deterministic GNU SHA256SUMS with zero host commands"
else
    fail "seal-run-bundle failed or invoked host commands"
fi
: > "$host_log"
validate_summary="${tmp}/run-bundle-validate.json"
if run_offline validate-run-bundle --bundle-dir "$sealed_bundle" --json \
    >"$validate_summary" 2>&1 \
    && [ ! -s "$host_log" ] \
    && grep -q '"schema": "chv-nested-lab-run-bundle-validate-v1"' "$validate_summary" \
    && grep -q '"mode": "offline-validate"' "$validate_summary" \
    && grep -q '"offline": true' "$validate_summary" \
    && grep -q '"is_evidence": false' "$validate_summary" \
    && grep -q '"entry_count": 2' "$validate_summary"; then
    pass "validate-run-bundle accepts a sealed bundle with zero host commands"
else
    fail "validate-run-bundle failed on a sealed bundle or invoked host commands"
fi

tampered_bundle="${tmp}/tampered-run-bundle"
cp -a "$sealed_bundle" "$tampered_bundle"
printf 'tampered\n' >> "${tampered_bundle}/artifacts/nl-s1.log"
: > "$host_log"
if run_offline validate-run-bundle --bundle-dir "$tampered_bundle" \
    >/dev/null 2>"$plan_err"; then
    fail "validate-run-bundle accepted tampered artifacts"
elif grep -q 'SHA-256 mismatch' "$plan_err" && [ ! -s "$host_log" ]; then
    pass "validate-run-bundle rejects tampered artifacts without host commands"
else
    fail "validate-run-bundle did not reject tampered artifacts fail-closed"
fi

sealed_sums_hash="$(sha256sum "${sealed_bundle}/SHA256SUMS" | awk '{print $1}')"
sealed_record_hash="$(sha256sum "${sealed_bundle}/run-record.json" | awk '{print $1}')"
: > "$host_log"
if run_offline seal-run-bundle --bundle-dir "$sealed_bundle" \
    >/dev/null 2>"$plan_err"; then
    fail "seal-run-bundle overwrote an existing SHA256SUMS"
elif grep -q 'refusing to overwrite existing SHA256SUMS' "$plan_err" \
    && [ "$(sha256sum "${sealed_bundle}/SHA256SUMS" | awk '{print $1}')" = "$sealed_sums_hash" ] \
    && [ "$(sha256sum "${sealed_bundle}/run-record.json" | awk '{print $1}')" = "$sealed_record_hash" ] \
    && [ ! -s "$host_log" ]; then
    pass "seal-run-bundle refuses an existing SHA256SUMS without mutation or host commands"
else
    fail "failed seal-run-bundle mutated the existing bundle or invoked host commands"
fi

# A FIFO at run-record.json must fail closed promptly rather than blocking any
# opening path, for both seal-run-bundle and validate-run-bundle.
if command -v mkfifo >/dev/null 2>&1 && command -v timeout >/dev/null 2>&1; then
    fifo_bundle="${tmp}/fifo-run-bundle"
    mkdir -p "${fifo_bundle}/artifacts"
    mkfifo "${fifo_bundle}/run-record.json"
    printf 'fixture artifact log\n' > "${fifo_bundle}/artifacts/nl-s1.log"
    : > "$host_log"
    PATH="${fake_bin}:${PATH}" timeout 5 "$PYTHON" -B "$HARNESS" \
        seal-run-bundle --bundle-dir "$fifo_bundle" \
        >/dev/null 2>"$plan_err"
    fifo_rc=$?
    if [ "$fifo_rc" -eq 124 ]; then
        fail "seal-run-bundle blocked on FIFO run-record.json"
    elif [ "$fifo_rc" -ne 0 ] && grep -q 'not a regular file' "$plan_err" \
        && [ ! -s "$host_log" ]; then
        pass "seal-run-bundle rejects FIFO run-record.json promptly without host commands"
    else
        fail "seal-run-bundle did not fail closed promptly on FIFO run-record.json"
    fi

    printf '%s  run-record.json\n' \
        '0000000000000000000000000000000000000000000000000000000000000000' \
        > "${fifo_bundle}/SHA256SUMS"
    : > "$host_log"
    PATH="${fake_bin}:${PATH}" timeout 5 "$PYTHON" -B "$HARNESS" \
        validate-run-bundle --bundle-dir "$fifo_bundle" \
        >/dev/null 2>"$plan_err"
    fifo_rc=$?
    if [ "$fifo_rc" -eq 124 ]; then
        fail "validate-run-bundle blocked on FIFO run-record.json"
    elif [ "$fifo_rc" -ne 0 ] && grep -q 'not a regular file' "$plan_err" \
        && [ ! -s "$host_log" ]; then
        pass "validate-run-bundle rejects FIFO run-record.json promptly without host commands"
    else
        fail "validate-run-bundle did not fail closed promptly on FIFO run-record.json"
    fi
else
    fail "mkfifo/timeout unavailable to verify FIFO fail-closed behavior"
fi

# Deprovision/cleanup dry-runs may only issue read-only probes (ip link show,
# iptables -t nat -C) against the stubbed host commands.
: > "$host_log"
dry_out="${tmp}/deprovision-dry.out"
if run_offline deprovision --lab-root "$lab_root" >"$dry_out" 2>&1; then
    pass "deprovision dry-run prints a plan without --execute"
else
    fail "deprovision dry-run failed"
fi
if grep -q 'plan (no mutation; pass --execute to apply)' "$dry_out" \
    && grep -q 'delete bridge br-lab-mgmt' "$dry_out" \
    && [ -d "$lab_root" ]; then
    pass "deprovision dry-run plan lists owned bridges and preserves the lab root"
else
    fail "deprovision dry-run plan is incomplete or removed the lab root"
fi
if awk '
    /^ip link show / { next }
    /^iptables -t nat -C / { next }
    { bad = 1; print }
    END { exit bad ? 1 : 0 }
' "$host_log"; then
    pass "deprovision dry-run issued only read-only host probes (no del/addr/tuntap/NAT mutation)"
else
    fail "deprovision dry-run issued a mutating or unexpected host command"
fi

: > "$host_log"
cleanup_out="${tmp}/cleanup-dry.out"
if run_offline cleanup --lab-root "$lab_root" >"$cleanup_out" 2>&1; then
    pass "cleanup dry-run prints a plan without --execute"
else
    fail "cleanup dry-run failed"
fi
if grep -q "remove lab root ${lab_root}" "$cleanup_out" \
    && [ -d "$lab_root" ] \
    && [ "$(sha256sum "${lab_root}/lab-state.json" | awk '{print $1}')" = "$state_hash" ]; then
    pass "cleanup dry-run preserves the lab root and ownership state"
else
    fail "cleanup dry-run removed or mutated the lab root"
fi
if awk '
    /^ip link show / { next }
    /^iptables -t nat -C / { next }
    { bad = 1; print }
    END { exit bad ? 1 : 0 }
' "$host_log"; then
    pass "cleanup dry-run issued only read-only host probes and no deletion"
else
    fail "cleanup dry-run issued a mutating or unexpected host command"
fi

# A claimed Stage C window host reserves the host: every host-interacting
# command must refuse before writing lab assets or invoking host commands.
reserved_marker="${tmp}/window-host.lock"
printf '%s\n' '{"schema":"chv-window-host-claim-v1"}' > "$reserved_marker"
reserved_root="${tmp}/lab-reserved-never-created"
assert_reserved_refusal() {
    local label="$1"
    shift
    local err="${tmp}/reserved-${label}.err"
    if CHV_WINDOW_HOST_MARKER="$reserved_marker" PATH="${fake_bin}:${PATH}" \
        "$PYTHON" -B "$HARNESS" "$@" >/dev/null 2>"$err"; then
        fail "${label} ran on a claimed window host"
    elif grep -q 'reserved for the Stage C window' "$err" \
        && grep -q 'separate host' "$err"; then
        pass "${label} refuses a claimed window host"
    else
        fail "${label} did not refuse a claimed window host clearly"
    fi
}
: > "$host_log"
assert_reserved_refusal preflight preflight --profile 3-node \
    --lab-root "$reserved_root" --ch-binary "${fixture}/cloud-hypervisor"
assert_reserved_refusal render render --profile 3-node \
    --lab-root "$reserved_root" \
    --lab-key "${fixture}/id_lab" \
    --base-image "${fixture}/base.raw" \
    --ch-binary "${fixture}/cloud-hypervisor" \
    --kernel "${fixture}/vmlinuz" \
    --initramfs "${fixture}/initrd.img"
assert_reserved_refusal provision provision --profile 3-node \
    --lab-root "$reserved_root" \
    --lab-key "${fixture}/id_lab" \
    --base-image "${fixture}/base.raw" \
    --ch-binary "${fixture}/cloud-hypervisor" \
    --kernel "${fixture}/vmlinuz" \
    --initramfs "${fixture}/initrd.img"
assert_reserved_refusal deprovision deprovision --lab-root "$lab_root"
assert_reserved_refusal cleanup cleanup --lab-root "$lab_root"
if [ ! -e "$reserved_root" ] && [ ! -s "$host_log" ] \
    && [ -d "$lab_root" ] \
    && [ "$(sha256sum "${lab_root}/lab-state.json" | awk '{print $1}')" = "$state_hash" ]; then
    pass "window-host refusal prevents lab writes and host commands"
else
    fail "window-host refusal still created lab assets or invoked host commands"
fi
if CHV_WINDOW_HOST_MARKER="$reserved_marker" PATH="${fake_bin}:${PATH}" \
    "$PYTHON" -B "$HARNESS" topology --profile 3-node >/dev/null 2>&1 \
    && [ ! -s "$host_log" ]; then
    pass "offline topology remains usable while the window-host marker is present"
else
    fail "offline topology was affected by the window-host marker"
fi

# Every non-regular marker entry, invalid/ambiguous marker path, or symlinked
# parent component must also fail closed before host-command work.
dangling_marker="${tmp}/window-host-dangling.lock"
ln -s "${tmp}/missing-window-host-target" "$dangling_marker"
directory_marker="${tmp}/window-host-directory.lock"
mkdir "$directory_marker"
real_parent="${tmp}/window-host-real-parent"
mkdir "$real_parent"
link_parent="${tmp}/window-host-link-parent"
ln -s "$real_parent" "$link_parent"
assert_marker_path_refusal() {
    local label="$1" value="$2"
    local err="${tmp}/marker-path-${label}.err"
    if CHV_WINDOW_HOST_MARKER="$value" PATH="${fake_bin}:${PATH}" \
        "$PYTHON" -B "$HARNESS" preflight --profile 3-node \
        --lab-root "$reserved_root" --ch-binary "${fixture}/cloud-hypervisor" \
        >/dev/null 2>"$err"; then
        fail "${label} marker path ran on a reserved host"
    elif grep -q 'reserved for the Stage C window' "$err" \
        && grep -q 'separate host' "$err"; then
        pass "${label} marker path fails closed"
    else
        fail "${label} marker path did not fail closed clearly"
    fi
}
assert_marker_path_refusal dangling-symlink "$dangling_marker"
assert_marker_path_refusal directory "$directory_marker"
assert_marker_path_refusal relative "relative/window-host.lock"
assert_marker_path_refusal double-slash "${tmp}//window-host.lock"
assert_marker_path_refusal dotdot "${tmp}/../$(basename "$tmp")/window-host.lock"
assert_marker_path_refusal symlink-parent "${link_parent}/window-host.lock"
assert_marker_path_refusal empty-env ""
if [ ! -e "$reserved_root" ] && [ ! -s "$host_log" ]; then
    pass "invalid marker paths leave no lab writes or host commands"
else
    fail "invalid marker paths created lab assets or invoked host commands"
fi

# Missing/forged ownership state must fail closed and leave the directory.
: > "$host_log"
foreign_dir="${tmp}/not-a-lab"
mkdir -p "$foreign_dir"
printf 'keep me\n' > "${foreign_dir}/unrelated"
if run_offline deprovision --lab-root "$foreign_dir" >/dev/null 2>&1; then
    fail "deprovision accepted a directory without harness ownership state"
elif [ ! -f "${foreign_dir}/unrelated" ] || [ -s "$host_log" ]; then
    fail "deprovision touched a directory without ownership state"
else
    pass "deprovision refuses a directory without harness ownership state"
fi
if run_offline cleanup --lab-root "$foreign_dir" >/dev/null 2>&1; then
    fail "cleanup accepted a directory without harness ownership state"
elif [ ! -f "${foreign_dir}/unrelated" ]; then
    fail "cleanup touched a directory without ownership state"
else
    pass "cleanup refuses a directory without harness ownership state"
fi

# The Python suite is the authoritative offline unit coverage; run it here so
# the invariant script fails if the harness and tests drift apart.
if (cd "$REPO_ROOT" && "$PYTHON" -B -m unittest -q tests/test_nested_lab_harness.py) >/dev/null; then
    pass "nested-lab Python unit tests pass"
else
    fail "nested-lab Python unit tests failed"
fi

exit "$rc"

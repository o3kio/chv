#!/usr/bin/env bash
# Stage C pre-window drill, step 3: two consecutive published rc.10
# `install.sh --wipe` runs. The second must remove the first run's VM, network,
# bridge, nft table and netns, and must itself pass the gateway gate.
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
SRC=/tmp/opencode/rc10-src/chv-0.4.0-rc.10-linux-amd64
LOG="$DRILL/03-rc10-double-wipe.log"
API=http://127.0.0.1:8080
DB=/var/lib/chv/controlplane.db
IMAGE_SHA=3264d65d686319120dea5277b7c32c5f0e56b17a5a6d5ea4e46c2223d3e19362

exec > >(tee "$LOG") 2>&1
: > "$DRILL/03-double-wipe-snapshots.txt"
echo "=== rc.10 two consecutive --wipe installs — $(date -u +%FT%TZ) ==="

snapshot() {
  local tag="$1"
  {
    echo "--- snapshot $tag $(date -u +%FT%TZ) ---"
    echo "network_id=$(sqlite3 "$DB" "select network_id from networks limit 1;" 2>/dev/null)"
    echo "vm_ids=$(sqlite3 "$DB" "select group_concat(vm_id, ',') from vms;" 2>/dev/null)"
    echo "node_id=$(sqlite3 "$DB" "select node_id from nodes limit 1;" 2>/dev/null)"
    echo "gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
    echo "bridge=$(ip -br link | awk '$1 ~ /^br-/ {print $1}' | tr '\n' ' ')"
    echo "netns=$(ip netns list 2>/dev/null | awk '{print $1}' | grep -E '^ns-' | tr '\n' ' ')"
    echo "nft_chv_tables=$(nft list tables 2>/dev/null | grep 'inet chv-' | tr '\n' ' ')"
    echo "vmm_pids=$(pgrep -af '^/usr/bin/cloud-hypervisor' | awk '{print $1}' | tr '\n' ' ')"
    echo "node_state=$(sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;' 2>/dev/null)"
    echo "reservation_files=$(ls /var/lib/chv/nwd/dhcp/ 2>/dev/null | tr '\n' ' ')"
  } | tee -a "$DRILL/03-double-wipe-snapshots.txt"
}

wait_ready() {
  local i state=""
  for i in $(seq 1 120); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
  curl -sf "$API/health" >/dev/null 2>&1 || { echo "ABORT: CP unhealthy"; return 1; }
  for i in $(seq 1 180); do
    state="$(sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;' 2>/dev/null || true)"
    [ "$state" = "TenantReady" ] && { echo "node_state=TenantReady after ${i}s"; return 0; }
    sleep 1
  done
  echo "ABORT: node_state=${state:-none}"; return 1
}

run_install() {
  local n="$1"
  local rc
  local out="$DRILL/03-wipe${n}-install.out"
  echo "===== wipe run $n ====="
  cd "$SRC" || return 1
  # Per-run capture: counts read a complete file instead of the live tee stream.
  INSTALL_CHV_BASE_IMAGE_SHA256="$IMAGE_SHA" ./install.sh --wipe 2>&1 | tee "$out"
  rc="${PIPESTATUS[0]}"
  echo "wipe_${n}_install_rc=$rc"
  grep -E 'Wiping previous|Default network created|Test VM created|Verified exactly one owner|Installation Complete|ABORT|Expected exactly' "$out" || true
  echo "wipe_${n}_gate_verified_lines=$(grep -c 'Verified exactly one owner of the default gateway 10.200.0.1' "$out" || true)"
  echo "wipe_${n}_expected_exactly_lines=$(grep -c 'Expected exactly' "$out" || true)"
  return "$rc"
}

snapshot "pre-run1"
run_install 1 || { echo "ABORT: first wipe failed"; exit 1; }
wait_ready || exit 1
snapshot "post-run1"

NET1="$(sqlite3 "$DB" "select network_id from networks limit 1;")"
VM1_IDS="$(sqlite3 "$DB" "select group_concat(vm_id, ',') from vms;")"
BR1="$(ip -br link | awk '$1 ~ /^br-/ {print $1}' | head -1)"
NFT1="$(nft list tables 2>/dev/null | grep -o 'inet chv-[0-9a-f]*' | head -1 | awk '{print $2}')"
NS1="$(ip netns list 2>/dev/null | awk '{print $1}' | grep '^ns-' | head -1)"
echo "run1_network=$NET1 run1_vms=$VM1_IDS bridge=$BR1 nft=$NFT1 netns=$NS1"

run_install 2 || { echo "ABORT: second wipe failed"; exit 1; }
wait_ready || exit 1
snapshot "post-run2"

NET2="$(sqlite3 "$DB" "select network_id from networks limit 1;")"
VM2_IDS="$(sqlite3 "$DB" "select group_concat(vm_id, ',') from vms;")"
echo "run2_network=$NET2 run2_vms=$VM2_IDS"

echo "--- residue checks: run 1 state must be gone ---"
echo "network_replaced=$([ "$NET1" != "$NET2" ] && echo yes || echo no)"
echo "run1_bridge_left=$(ip -br link | awk '$1 ~ /^br-/ {print $1}' | grep -c -- "${NET1:0:12}" || true)"
echo "run1_nft_left=$(nft list tables 2>/dev/null | grep -c -- "$NET1" || true)"
echo "run1_netns_left=$(ip netns list 2>/dev/null | grep -c -- "$NET1" || true)"
echo "run1_vm_dirs_left=$(for v in ${VM1_IDS//,/ }; do [ -d "/var/lib/chv/agent/vms/$v" ] && echo "$v"; done | wc -l)"
echo "run1_vmm_left=$(pgrep -af '^/usr/bin/cloud-hypervisor' | grep -c -- "$(echo "$VM1_IDS" | cut -d, -f1)" || true)"
echo "gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
echo "nft_chv_tables=$(nft list tables 2>/dev/null | grep -c 'inet chv-')"
echo "netns_chv=$(ip netns list 2>/dev/null | grep -c '^ns-')"

echo "--- second install functional spot check ---"
# The seeded VM is defined but not booted (documented explicit start, drill 01),
# and guests get their IPAM address with dhcp4: false, so this check records the
# seed + persisted reservation instead of waiting on a console or lease.
VM_ID="$(sqlite3 "$DB" "select vm_id from vms limit 1;")"
SEED_NC="/var/lib/chv/agent/vms/$VM_ID/seed/network-config"
HOSTS2="/var/lib/chv/nwd/dhcp/dnsmasq-${NET2}.hosts"
for i in $(seq 1 120); do
  [ -f "$SEED_NC" ] && [ -f "$HOSTS2" ] && { echo "seed_and_reservation_after=${i}s"; break; }
  sleep 1
done
GUEST_IP="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$SEED_NC" 2>/dev/null)"
GUEST_MAC="$(awk -F'"' '/macaddress/{print $2; exit}' "$SEED_NC" 2>/dev/null)"
echo "seed_network_config:"; cat "$SEED_NC" 2>/dev/null || true
echo "guest_ip=${GUEST_IP:-none} guest_mac=${GUEST_MAC:-none}"
echo "reservation_present=$([ -n "$GUEST_MAC" ] && grep -q "$GUEST_MAC" "$HOSTS2" && echo yes || echo no)"
echo "reservation_entries=$(wc -l < "$HOSTS2" 2>/dev/null || echo 0)"
LEASE="$(ls /run/chv/nwd/dnsmasq-*.leases 2>/dev/null | head -1)"
echo "dnsmasq_leasefile=${LEASE:-none} bytes=$([ -n "$LEASE" ] && stat -c %s "$LEASE" 2>/dev/null || echo 0)"
echo "vmm_pid_present=$([ -s "/var/lib/chv/agent/vms/$VM_ID/ch.pid" ] && echo yes || echo no) console_bytes=$([ -f "/var/lib/chv/agent/vms/$VM_ID/console.log" ] && stat -c %s "/var/lib/chv/agent/vms/$VM_ID/console.log" || echo 0)"

echo "--- point the drill state at the surviving install ---"
printf '%s\n' "$NET2" > "$STATE/rc10_network_id"
printf '%s\n' "$(printf '%s' "$VM2_IDS" | cut -d, -f1)" > "$STATE/rc10_vm1_id"
rm -f "$STATE/rc10_admin_password" "$STATE/rc10_vm2_id" "$STATE/cookies.txt" "$STATE/login.json"
echo "state_updated network_id=$NET2 vm1_id=$(cat "$STATE/rc10_vm1_id") admin_password_cleared=yes"
echo "STEP3_DONE"

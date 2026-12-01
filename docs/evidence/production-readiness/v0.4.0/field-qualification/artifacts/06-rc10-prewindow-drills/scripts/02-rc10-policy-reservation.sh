#!/usr/bin/env bash
# Stage C pre-window drill, step 2: live network-policy change with a
# before/after connectivity check, a second guest, persistent DHCP
# reservations, and the nwd restart contract (topology + policy + reservations
# re-materialize; a policy update after the restart still succeeds).
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
LOG="$DRILL/02-rc10-policy-reservation.log"
IMG=/var/lib/chv/images/ubuntu-noble-amd64.img

exec > >(tee "$LOG") 2>&1
echo "=== rc.10 policy change + reservation/nwd-restart drill — $(date -u +%FT%TZ) ==="

NET_ID="$(cat "$STATE/rc10_network_id")"
VM1_ID="$(cat "$STATE/rc10_vm1_id")"
# CHV's normal guest path assigns the IPAM address statically (dhcp4: false in
# the NoCloud network-config), so the guest address comes from that seed, not
# from the dnsmasq lease file. The persisted reservation is checked later.
NC1="/var/lib/chv/agent/vms/$VM1_ID/seed/network-config"
VM1_IP="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$NC1" 2>/dev/null)"
VM1_MAC="$(awk -F'"' '/macaddress/{print $2; exit}' "$NC1" 2>/dev/null)"
echo "network_id=$NET_ID vm1_id=$VM1_ID vm1_ip=$VM1_IP vm1_mac=$VM1_MAC"
[ -n "$VM1_IP" ] || { echo "ABORT: no IPAM address for VM1"; exit 1; }

login() {
  rm -f "$JAR"
  curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
    -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
    -d "$(jq -nc --arg u "$1" --arg p "$2" '{username:$u,password:$p}')"
}
api() {
  if [ -n "${3:-}" ]; then
    curl -sS -b "$JAR" -c "$JAR" -X "$1" "$API$2" -H 'content-type: application/json' -d "$3"
  else
    curl -sS -b "$JAR" -c "$JAR" -X "$1" "$API$2"
  fi
}
# Capture the table first: under `set -o pipefail`, `nft | grep -q` can report
# the pipeline as failed when grep exits early and nft takes SIGPIPE.
nft_has_icmp() {
  local table
  table="$(nft list table inet "chv-${NET_ID}" 2>/dev/null)"
  grep -Eq '(l4proto|protocol) icmp accept' <<<"$table"
}

echo "--- admin session (password rotated by drill 01 when required) ---"
ADMIN_PW="$(cat "$STATE/rc10_admin_password" 2>/dev/null || true)"
login_http=""
if [ -n "$ADMIN_PW" ]; then
  login_http="$(login admin "$ADMIN_PW")"
  echo "rotated_login_http=$login_http"
fi
if [ "$login_http" != "200" ]; then
  BOOT_PW="$(cat /etc/chv/initial_admin_password)"
  echo "bootstrap_login_http=$(login admin "$BOOT_PW")"
  jq -c . "$STATE/login.json"
  if [ "$(jq -r '.must_change_password // false' "$STATE/login.json" 2>/dev/null)" = "true" ]; then
    ADMIN_PW="$(openssl rand -hex 16)"
    printf '{"current_password":%s,"new_password":%s}\n' \
      "$(jq -Rn --arg v "$BOOT_PW" '$v')" "$(jq -Rn --arg v "$ADMIN_PW" '$v')" > "$STATE/cp.json"
    chmod 600 "$STATE/cp.json"
    api POST /v1/auth/change-password "$(cat "$STATE/cp.json")"; echo
    rm -f "$STATE/cp.json"
    printf '%s\n' "$ADMIN_PW" > "$STATE/rc10_admin_password"; chmod 600 "$STATE/rc10_admin_password"
    echo "admin_relogin_http=$(login admin "$ADMIN_PW")"; jq -c . "$STATE/login.json"
    [ "$(jq -r '.must_change_password' "$STATE/login.json")" = "false" ] || { echo "ABORT: rotation not effective"; exit 1; }
  fi
fi

echo "--- create VM2 (cloud-init retries a guest-to-guest ping to VM1) ---"
USERDATA="$(printf '#cloud-config\nhostname: field-rc10-vm2\nruncmd:\n  - [ bash, -c, "for i in {1..60}; do if ping -c1 -W1 %s >/dev/null 2>&1; then echo GUEST2_TO_GUEST1_OK >>/dev/console; exit 0; fi; sleep 5; done; echo GUEST2_TO_GUEST1_FAILED >>/dev/console" ]\n' "$VM1_IP")"
VM2_JSON="$(api POST /v1/vms/create "$(jq -nc --arg net "$NET_ID" --arg img "$IMG" --arg ud "$USERDATA" \
  '{display_name:"field-rc10-vm2",cpu_count:1,memory_mb:512,network_id:$net,volume_size_gb:10,image_ref:$img,cloud_init_userdata:$ud}')")"
echo "$VM2_JSON"
VM2_ID="$(printf '%s' "$VM2_JSON" | jq -r '.vm_id // empty')"
[ -n "$VM2_ID" ] || { echo "ABORT: VM2 create failed"; exit 1; }
echo "vm2_id=$VM2_ID"; printf '%s\n' "$VM2_ID" > "$STATE/rc10_vm2_id"

echo "--- wait for VM2 IPAM address, VMM and console ---"
VM2_IP=""
NC2="/var/lib/chv/agent/vms/$VM2_ID/seed/network-config"
for i in $(seq 1 300); do
  if [ -f "$NC2" ]; then
    VM2_IP="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$NC2" 2>/dev/null)"
    VM2_MAC="$(awk -F'"' '/macaddress/{print $2; exit}' "$NC2" 2>/dev/null)"
    pid2="$(cat "/var/lib/chv/agent/vms/$VM2_ID/ch.pid" 2>/dev/null || true)"
    if [ -n "$VM2_IP" ] && [ -n "$pid2" ] && kill -0 "$pid2" 2>/dev/null; then
      echo "vm2_ready_after=${i}s ip=$VM2_IP mac=$VM2_MAC vmm_pid=$pid2"; break
    fi
  fi
  sleep 1
done
echo "vm2_ip=${VM2_IP:-none}"
cat "$NC2" 2>/dev/null || true

# `vms/create` defines the VM and spawns its cloud-hypervisor process; the
# guest itself boots on the documented explicit start (drill 01 and the rc.9
# pre-window drill show the same split). Boot VM2 explicitly before waiting on
# its console.
echo "vm2_create_console_bytes=$([ -f "/var/lib/chv/agent/vms/$VM2_ID/console.log" ] && stat -c %s "/var/lib/chv/agent/vms/$VM2_ID/console.log" || echo 0)"
VM2_START="$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM2_ID" '{vm_id:$id,action:"start"}')")"
echo "vm2_start_response=$VM2_START"
for i in $(seq 1 60); do
  st2="$(api POST /v1/vms/get "$(jq -nc --arg id "$VM2_ID" '{vm_id:$id}')" | jq -r '.summary.power_state // empty')"
  [ "$st2" = "Running" ] && { echo "vm2_power_state=Running after ${i}s"; break; }
  sleep 1
done
echo "vm2_power_state=${st2:-unknown}"

CONSOLE2="/var/lib/chv/agent/vms/$VM2_ID/console.log"
for i in $(seq 1 300); do
  grep -q 'login:' "$CONSOLE2" 2>/dev/null && { echo "vm2_console_login_after=${i}s bytes=$(wc -c < "$CONSOLE2")"; break; }
  sleep 1
done
echo "vm2_console_bytes=$( [ -f "$CONSOLE2" ] && wc -c < "$CONSOLE2" || echo 0)"

echo "--- before policy: host -> guest ICMP (baseline + default-deny) ---"
ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" 2>&1 | tail -4 || true
echo "before_ping_ok=$(ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" >/dev/null 2>&1 && echo yes || echo no)"
echo "before_nft_icmp_rule=$(nft_has_icmp && echo present || echo absent)"

echo "--- live policy change: allow inbound+outbound ICMP ---"
UPDATE_JSON="$(jq -nc --arg net "$NET_ID" '{network_id:$net,firewall_rules:[{direction:"inbound",protocol:"icmp",action:"accept"},{direction:"outbound",protocol:"icmp",action:"accept"}]}')"
echo "update_request=$UPDATE_JSON"
UPDATE_RESP="$(api POST /v1/networks/update "$UPDATE_JSON")"
echo "update_response=$UPDATE_RESP"
echo "update_task=$(printf '%s' "$UPDATE_RESP" | jq -r '.task_id // empty')"

for i in $(seq 1 90); do
  nft_has_icmp && { echo "policy_applied_after=${i}s"; break; }
  sleep 1
done
echo "after_nft_icmp_rule=$(nft_has_icmp && echo present || echo absent)"
nft list table inet "chv-${NET_ID}" 2>/dev/null | sed -n '1,60p'

echo "--- after policy: host -> guest ICMP ---"
ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" 2>&1 | tail -4 || true
echo "after_ping_ok=$(ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" >/dev/null 2>&1 && echo yes || echo no)"

echo "--- persistent DHCP reservations (before nwd restart) ---"
HOSTS="/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts"
ls -l "$HOSTS" 2>/dev/null || echo "no hosts file"
cat "$HOSTS" 2>/dev/null || true
HOSTS_BEFORE="$(sha256sum "$HOSTS" 2>/dev/null | awk '{print $1}')"
echo "hosts_sha_before=$HOSTS_BEFORE"
echo "reservation_entries=$(wc -l < "$HOSTS" 2>/dev/null || echo 0)"
echo "vm1_reserved=$([ -n "$VM1_MAC" ] && grep -q "$VM1_MAC" "$HOSTS" && echo yes || echo no)"
echo "vm2_reserved=$([ -n "${VM2_MAC:-}" ] && grep -q "$VM2_MAC" "$HOSTS" && echo yes || echo no)"
ls -l /run/chv/nwd/ 2>/dev/null

echo "--- restart chv-nwd (B9 contract) ---"
pid1_before="$(cat "/var/lib/chv/agent/vms/$VM1_ID/ch.pid" 2>/dev/null || true)"
pid2_before="$(cat "/var/lib/chv/agent/vms/$VM2_ID/ch.pid" 2>/dev/null || true)"
echo "vmm_pids_before=vm1:$pid1_before vm2:$pid2_before"
systemctl restart chv-nwd
for i in $(seq 1 120); do
  [ -S /run/chv/nwd/api.sock ] && systemctl is-active --quiet chv-nwd && { echo "nwd_api_socket_after=${i}s"; break; }
  sleep 1
done
echo "nwd_active=$(systemctl is-active chv-nwd)"
for i in $(seq 1 120); do
  [ -n "$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//')" ] && { echo "gateway_back_after=${i}s"; break; }
  sleep 1
done
echo "gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
echo "bridges=$(ip -br link | grep -cE 'br-') taps=$(ip -br link | grep -cE 'tap-')"
pgrep -af 'dnsmasq' | grep -v libvirt | grep -v pgrep || echo "no chv dnsmasq after restart"
HOSTS_AFTER="$(sha256sum "$HOSTS" 2>/dev/null | awk '{print $1}')"
echo "hosts_sha_after=$HOSTS_AFTER"
echo "reservation_survived=$([ -n "$HOSTS_BEFORE" ] && [ "$HOSTS_BEFORE" = "$HOSTS_AFTER" ] && echo yes || echo no)"
echo "nft_policy_after_restart=$(nft_has_icmp && echo present || echo absent)"
echo "vmm_pids_after=vm1:$(cat "/var/lib/chv/agent/vms/$VM1_ID/ch.pid" 2>/dev/null) vm2:$(cat "/var/lib/chv/agent/vms/$VM2_ID/ch.pid" 2>/dev/null)"
echo "after_restart_ping_ok=$(ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" >/dev/null 2>&1 && echo yes || echo no)"

echo "--- policy update AFTER the nwd restart (B9 used to fail here) ---"
UPDATE2="$(jq -nc --arg net "$NET_ID" '{network_id:$net,firewall_rules:[{direction:"inbound",protocol:"icmp",action:"accept"},{direction:"outbound",protocol:"icmp",action:"accept"},{direction:"inbound",protocol:"udp",action:"accept",dest_port:"53"}]}')"
UPDATE2_RESP="$(api POST /v1/networks/update "$UPDATE2")"
echo "post_restart_update_response=$UPDATE2_RESP"
echo "post_restart_update_task=$(printf '%s' "$UPDATE2_RESP" | jq -r '.task_id // empty')"

echo "--- guest2 -> guest1 marker (cloud-init on VM2) ---"
for i in $(seq 1 120); do
  grep -qE 'GUEST2_TO_GUEST1_(OK|FAILED)' "$CONSOLE2" 2>/dev/null && { echo "guest_marker_after=${i}s"; break; }
  sleep 2
done
grep -oE 'GUEST2_TO_GUEST1_(OK|FAILED)' "$CONSOLE2" 2>/dev/null | tail -2 || echo "no guest marker"
tail -c 900 "$CONSOLE2" 2>/dev/null | sed 's/\r//g' || true

echo "--- final state ---"
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "node_state=$(sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;')"
  echo "vm1=$VM1_ID($VM1_IP) vm2=$VM2_ID(${VM2_IP:-none})"
  echo "generation=$(sqlite3 "$DB" "select desired_generation from network_desired_state where network_id='$NET_ID';")"
  echo "firewall_rules_json=$(sqlite3 "$DB" "select firewall_rules_json from network_desired_state where network_id='$NET_ID';")"
  echo "reservations=$(tr '\n' ';' < "$HOSTS" 2>/dev/null)"
  echo "nft_icmp=$(nft_has_icmp && echo present || echo absent)"
} | tee "$DRILL/02-policy-reservation-final.txt"

echo "STEP2_DONE"

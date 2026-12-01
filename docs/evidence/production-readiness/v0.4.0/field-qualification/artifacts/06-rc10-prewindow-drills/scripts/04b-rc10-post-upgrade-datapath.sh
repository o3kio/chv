#!/usr/bin/env bash
# Follow-up to drill 04 (2026-12-01): after the published rc.10 package
# upgrade and both restarts, prove the upgraded datapath and the persistent
# reservation path:
#   - the pre-upgrade rc.1 VM is still Running and reachable through the
#     upgraded firewall policy,
#   - the retained rc.1 VM has no /var/lib reservation because rc.1 wrote
#     reservations under /run (widened in rc.10); this is the already-disclosed
#     one-time upgrade gap, and the guest's normal path is static IPAM,
#   - a VM created after the upgrade gets a persistent /var/lib reservation
#     that survives an nwd-only restart (hash + one gateway owner + ping),
#   - the dnsmasq lease file is the writable /run/chv/nwd path (B8).
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
LOG="$DRILL/04b-post-upgrade-datapath.log"
DB=/var/lib/chv/controlplane.db
VMS_DIR=/var/lib/chv/agent/vms

exec > >(tee "$LOG") 2>&1
echo "=== rc.10 post-upgrade datapath + reservation — $(date -u +%FT%TZ) ==="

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

NET_ID="$(cat "$STATE/rc10_network_id")"
VM_ID="$(cat "$STATE/rc10_vm1_id")"
NC="$VMS_DIR/$VM_ID/seed/network-config"
VM_IP="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$NC" 2>/dev/null)"
VM_MAC="$(awk -F'"' '/macaddress/{print $2; exit}' "$NC" 2>/dev/null)"
IMAGE_ID="$(sqlite3 "$DB" 'select image_id from images limit 1;')"
HOSTS="/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts"
echo "network_id=$NET_ID vm_id=$VM_ID vm_ip=$VM_IP vm_mac=$VM_MAC"

echo "admin_login_http=$(login admin "$(cat "$STATE/rc10_admin_password")")"
echo "vm_power_state=$(api POST /v1/vms/get "$(jq -nc --arg id "$VM_ID" '{vm_id:$id}')" | jq -r '.summary.power_state // empty')"
echo "vmm_pid=$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || echo none)"

echo "--- upgraded policy table ---"
nft list table inet "chv-${NET_ID}" 2>/dev/null | sed -n '1,24p'
POLICY_TABLE="$(nft list table inet "chv-${NET_ID}" 2>/dev/null)"
echo "policy_icmp_rule_lines=$(grep -cE '(l4proto|protocol) icmp accept' <<<"$POLICY_TABLE")"

echo "--- host -> guest ICMP through the upgraded policy ---"
ping -c 3 -W 1 -I 10.200.0.1 "$VM_IP" 2>&1 | tail -4 || true
echo "ping_ok=$(ping -c 3 -W 1 -I 10.200.0.1 "$VM_IP" >/dev/null 2>&1 && echo yes || echo no)"

echo "--- retained rc.1 VM: reservation location across the upgrade ---"
echo "rc1_reservation_path_was=/run/chv/nwd (rc.10 persists under /var/lib/chv/nwd/dhcp)"
echo "retained_vm_reservation_present=$([ -n "$VM_MAC" ] && grep -qF "$VM_MAC" "$HOSTS" 2>/dev/null && echo yes || echo no)"
echo "retained_vm_nic_row=$(sqlite3 "$DB" "select mac_address||' '||ip_address from vm_nic_desired_state where vm_id='$VM_ID';")"
echo "gap_note=pre-existing one-time upgrade gap (rc.7-era /run reservations are not migrated); guest addressing is static IPAM, so the VM is unaffected"

echo "--- post-upgrade VM: persistent reservation survives an nwd restart ---"
VM4_JSON="$(api POST /v1/vms/create "$(jq -nc --arg net "$NET_ID" --arg img "$IMAGE_ID" '{display_name:"field-rc10-post-upgrade-vm",cpu_count:1,memory_mb:512,network_id:$net,volume_size_gb:2,image_ref:$img,cloud_init_userdata:"#cloud-config\nhostname: field-rc10-post-upgrade-vm\n"}')")"
echo "$VM4_JSON"
VM4_ID="$(printf '%s' "$VM4_JSON" | jq -r '.vm_id // empty')"
echo "post_upgrade_vm_id=$VM4_ID"
[ -n "$VM4_ID" ] || { echo "ABORT: post-upgrade VM create failed"; exit 1; }
printf '%s\n' "$VM4_ID" > "$STATE/rc10_vm4_id"

VM4_MAC=""
for i in $(seq 1 90); do
  VM4_MAC="$(awk -F'"' '/macaddress/{print $2; exit}' "$VMS_DIR/$VM4_ID/seed/network-config" 2>/dev/null || true)"
  [ -n "$VM4_MAC" ] && [ -f "$HOSTS" ] && grep -qF "$VM4_MAC" "$HOSTS" && { echo "post_upgrade_reservation_after=${i}s"; break; }
  sleep 1
done
echo "post_upgrade_vm_mac=${VM4_MAC:-none}"
echo "post_upgrade_reservation_line=$(grep -F "${VM4_MAC:-__none__}" "$HOSTS" 2>/dev/null || echo none)"
HASH_BEFORE="$(sha256sum "$HOSTS" 2>/dev/null | awk '{print $1}')"
echo "hosts_sha_before_nwd_restart=$HASH_BEFORE"

echo "--- nwd-only restart ---"
systemctl restart chv-nwd
echo "nwd_restart_rc=$?"
for i in $(seq 1 60); do [ -S /run/chv/nwd/api.sock ] && { echo "nwd_socket_after=${i}s"; break; }; sleep 1; done
for i in $(seq 1 60); do
  [ "$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)" = "1" ] && { echo "gateway_back_after=${i}s"; break; }
  sleep 1
done
echo "nwd_active=$(systemctl is-active chv-nwd) gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
HASH_AFTER="$(sha256sum "$HOSTS" 2>/dev/null | awk '{print $1}')"
echo "hosts_sha_after_nwd_restart=$HASH_AFTER"
echo "reservation_unchanged=$([ "$HASH_BEFORE" = "$HASH_AFTER" ] && echo yes || echo NO)"
echo "post_upgrade_reservation_after_restart=$(grep -F "${VM4_MAC:-__none__}" "$HOSTS" 2>/dev/null || echo none)"
echo "retained_vm_ping_after_nwd_restart=$(ping -c 2 -W 1 -I 10.200.0.1 "$VM_IP" >/dev/null 2>&1 && echo ok || echo no)"
echo "vmm_pid_after_nwd_restart=$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || echo none)"
echo "policy_icmp_rule_lines_after_nwd_restart=$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -cE '(l4proto|protocol) icmp accept')"

echo "--- B8 lease file on the writable /run path ---"
pgrep -af 'dnsmasq.*chv' | head -2
LEASE="$(ls /run/chv/nwd/dnsmasq-*.leases 2>/dev/null | head -1)"
echo "leasefile=${LEASE:-none} writable=$([ -n "$LEASE" ] && [ -w "$LEASE" ] && echo yes || echo no)"

echo "STEP4B_DONE"

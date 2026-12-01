#!/usr/bin/env bash
# Follow-up to drill 02 (2026-12-01): the drill's final `nft_icmp` line was
# sampled while nwd was re-materializing the table after the post-restart
# policy update, so it read "absent". This script re-samples after the update
# settles: the ICMP rules must still be present, the host->guest datapath must
# still work, and the persisted reservations must be unchanged.
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
LOG="$DRILL/02b-post-update-settle.log"

exec > >(tee "$LOG") 2>&1
echo "=== rc.10 post-update settle check — $(date -u +%FT%TZ) ==="

NET_ID="$(cat "$STATE/rc10_network_id")"
VM1_ID="$(cat "$STATE/rc10_vm1_id")"
NC1="/var/lib/chv/agent/vms/$VM1_ID/seed/network-config"
VM1_IP="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$NC1" 2>/dev/null)"
echo "network_id=$NET_ID vm1_id=$VM1_ID vm1_ip=$VM1_IP"

login() {
  rm -f "$JAR"
  curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
    -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
    -d "$(jq -nc --arg u admin --arg p "$1" '{username:$u,password:$p}')"
}

echo "admin_login_http=$(login "$(cat "$STATE/rc10_admin_password")")"

# Capture the table first: under `set -o pipefail`, `nft | grep -q` can report
# the pipeline as failed when grep exits early and nft takes SIGPIPE.
nft_has_icmp() {
  local table
  table="$(nft list table inet "chv-${NET_ID}" 2>/dev/null)"
  grep -Eq '(l4proto|protocol) icmp accept' <<<"$table"
}

echo "--- post-update tasks ---"
for t in d71ea35577fe4b8840d2e810924947da 3705e9bd08049882420c0a365664f084; do
  echo "task_$t=$(curl -sS -b "$JAR" -X POST "$API/v1/tasks/get" -H 'content-type: application/json' -d "{\"task_id\":\"$t\"}" | jq -c '.detail | {task_id,status,operation,error_code}' 2>/dev/null)"
done

echo "--- settled policy table ---"
nft list table inet "chv-${NET_ID}" 2>/dev/null | sed -n '1,40p'
echo "nft_icmp_present=$(nft_has_icmp && echo yes || echo no)"
echo "post_restart_update_task_present=$(sqlite3 /var/lib/chv/controlplane.db "select status from operations where operation_id='3705e9bd08049882420c0a365664f084';")"
echo "network_generation=$(sqlite3 /var/lib/chv/controlplane.db "select desired_generation from network_desired_state where network_id='$NET_ID';")"
echo "firewall_rules_json=$(sqlite3 /var/lib/chv/controlplane.db "select firewall_rules_json from network_desired_state where network_id='$NET_ID';")"

echo "--- host -> guest ICMP on the settled policy ---"
ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" 2>&1 | tail -4 || true
echo "settled_ping_ok=$(ping -c 3 -W 1 -I 10.200.0.1 "$VM1_IP" >/dev/null 2>&1 && echo yes || echo no)"

echo "--- reservations (same file as drill 02) ---"
HOSTS="/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts"
sha256sum "$HOSTS" 2>/dev/null || echo "no hosts file"
cat "$HOSTS" 2>/dev/null || true
echo "drill02_hosts_sha=9dc70db06cdafd6d13d439ec02a8e580c3c29a0e59a878eabf3e2d4582483f4d"
echo "hosts_sha_now=$(sha256sum "$HOSTS" 2>/dev/null | awk '{print $1}')"

echo "--- nwd + dnsmasq after the restart ---"
echo "nwd_active=$(systemctl is-active chv-nwd) gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
pgrep -af 'dnsmasq.*chv' | head -2

echo "STEP2B_DONE"

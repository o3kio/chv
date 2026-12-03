#!/usr/bin/env bash
# Stage C on rc.12 — bounded §6.3 workload batch: create, start, stop, reboot,
# live policy change with before/after connectivity, delete closing the stord
# session. Sequential, operation-terminal waits only.
set -uo pipefail

OUT=/root/chv-field/artifacts/rc12-window
STATE=/root/chv-field/state-rc12
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
IMG=/var/lib/chv/images/ubuntu-noble-amd64.img
NET_ID="$(cat "$STATE/network_id")"
DEV_VM="$(cat "$STATE/vm1_id")"
D="$OUT/07-rc12-workload"
LOG="$OUT/07-rc12-workload.log"
mkdir -p "$D"
exec > >(tee "$LOG") 2>&1
echo "=== rc.12 bounded workload — $(date -u +%FT%TZ) ==="
echo "dev_vm=$DEV_VM network_id=$NET_ID"

fail() { echo "ABORT: $*"; exit 1; }
api() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -sS --max-time 10 -b "$JAR" -c "$JAR" -X "$method" "$API$path" -H 'content-type: application/json' -d "$body"
  else
    curl -sS --max-time 10 -b "$JAR" -c "$JAR" -X "$method" "$API$path"
  fi
}
api_json() { api POST "$1" "${2:-{}}"; }
dbq() { runuser -u chv -- sqlite3 "$DB" "$1" 2>/dev/null; }
power() { api_json /v1/vms/get "$(jq -nc --arg id "$1" '{vm_id:$id}')" | jq -r '.summary.power_state // empty' 2>/dev/null; }
observed() { dbq "select runtime_status from vm_observed_state where vm_id='$1';"; }
desired() { dbq "select desired_power_state from vm_desired_state where vm_id='$1';"; }
pending() { dbq "select count(*) from operations where resource_id='$1' and status not in ('Succeeded','Failed','Stale');"; }
last_op() { dbq "select operation_id||'|'||operation_type||'|'||status||'|'||coalesce(error_code,'') from operations where resource_id='$1' order by created_at desc limit 1;"; }
wait_done() {
  local id="$1" timeout="${2:-180}" i
  for i in $(seq 1 "$timeout"); do [ "$(pending "$id")" = "0" ] && { echo "$i"; return 0; }; sleep 1; done
  echo timeout; return 1
}
wait_state() {
  local id="$1" want="$2" timeout="${3:-180}" i
  for i in $(seq 1 "$timeout"); do
    [ "$(power "$id")" = "$want" ] && [ "$(observed "$id")" = "$want" ] && [ "$(desired "$id")" = "$want" ] && { echo "$i"; return 0; }
    sleep 1
  done
  echo "timeout(power=$(power "$id") desired=$(desired "$id") observed=$(observed "$id"))"; return 1
}
wait_console() {
  local id="$1" pattern="$2" timeout="${3:-240}" i
  for i in $(seq 1 "$timeout"); do grep -qa "$pattern" "/var/lib/chv/agent/vms/$id/console.log" 2>/dev/null && { echo "$i"; return 0; }; sleep 1; done
  echo timeout; return 1
}
mutate() {
  local id="$1" action="$2" want="$3" tag="$4"
  echo "${tag}_response=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$id" --arg a "$action" '{vm_id:$id,action:$a}')")"
  echo "${tag}_done_s=$(wait_done "$id")"
  echo "${tag}_op=$(last_op "$id")"
  [ -n "$want" ] && echo "${tag}_state_s=$(wait_state "$id" "$want")"
}
create_vm() {
  local name="$1" payload resp id
  payload="$(python3 - "$name" "$IMG" "$NET_ID" <<'PY'
import json, sys
name, img, net = sys.argv[1:4]
print(json.dumps({"display_name": name, "cpu_count": 1, "memory_mb": 512,
                  "network_id": net, "volume_size_gb": 4, "image_ref": img,
                  "cloud_init_userdata": "#cloud-config\nhostname: "+name+"\n",
                  "storage_class": "local"}))
PY
)"
  resp="$(api_json /v1/vms/create "$payload")"
  printf '%s\n' "$resp" > "$D/create-$name.json"
  id="$(printf '%s' "$resp" | jq -r '.vm_id // empty')"
  [ -n "$id" ] || { echo "create response=$resp"; fail "create $name failed"; }
  echo "created name=$name id=$id" >&2
  printf '%s' "$id"
}
guest_ip() {
  grep -a 'ci-info:' "/var/lib/chv/agent/vms/$1/console.log" 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$4); print $4; exit}' \
    || true
}

echo "--- login ---"
ADMIN_PW="$(cat "$STATE/admin_password")"
LOGIN_HTTP="$(curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
  -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')")"
echo "login_http=$LOGIN_HTTP"; [ "$LOGIN_HTTP" = "200" ] || fail "login failed"

echo "--- create and start A and B ---"
STAMP="$(date -u +%H%M%S)"
NAME_A="field-rc12-a-$STAMP"; NAME_B="field-rc12-b-$STAMP"
VM_A="$(create_vm "$NAME_A")" || fail "create A"
VM_B="$(create_vm "$NAME_B")" || fail "create B"
echo "vm_a=$VM_A vm_b=$VM_B"
printf '%s\n' "$VM_A" > "$STATE/vm_a"; printf '%s\n' "$VM_B" > "$STATE/vm_b"
for pair in "$VM_A a" "$VM_B b"; do
  set -- $pair; id="$1"; tag="$2"
  wait_done "$id" 120 >/dev/null
  echo "create_${tag}_op=$(last_op "$id")"
done
mutate "$VM_A" start Running start_a
mutate "$VM_B" start Running start_b
echo "console_a_login_s=$(wait_console "$VM_A" 'login:' 240)"
echo "console_b_login_s=$(wait_console "$VM_B" 'login:' 240)"
IP_A="$(guest_ip "$VM_A")"; IP_B="$(guest_ip "$VM_B")"
echo "guest_a_ip=$IP_A guest_b_ip=$IP_B"

echo "--- stop/start A, restart B ---"
mutate "$VM_A" stop Stopped stop_a
mutate "$VM_A" start Running start_a2
VMM_B_BEFORE="$(cat "/var/lib/chv/agent/vms/$VM_B/ch.pid" 2>/dev/null)"
mutate "$VM_B" restart Running restart_b
VMM_B_AFTER="$(cat "/var/lib/chv/agent/vms/$VM_B/ch.pid" 2>/dev/null)"
echo "vmm_b_before=$VMM_B_BEFORE vmm_b_after=$VMM_B_AFTER"
echo "console_b_login_after_restart_s=$(wait_console "$VM_B" 'login:' 240)"

echo "--- guest addressing and reservations ---"
for pair in "$VM_A a $IP_A" "$VM_B b $IP_B"; do
  set -- $pair; id="$1"; tag="$2"; ip="$3"
  nc="/var/lib/chv/agent/vms/$id/seed/network-config"
  mac="$(awk -F'"' '/macaddress/{print $2; exit}' "$nc" 2>/dev/null)"
  echo "vm_${tag}_ip=$ip vm_${tag}_mac=$mac"
  grep -F "$mac,$ip" "/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts" >/dev/null 2>&1 \
    && echo "vm_${tag}_reservation=present" || echo "vm_${tag}_reservation=MISSING"
done

echo "--- live policy change with before/after connectivity ---"
nft_icmp() { nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept'; }
ping_guest() { [ -n "$IP_B" ] && ping -c 3 -W 1 -I 10.200.0.1 "$IP_B" >/dev/null 2>&1; }
ALLOW='{"network_id":"'"$NET_ID"'","firewall_rules":[{"direction":"inbound","protocol":"icmp","action":"accept"},{"direction":"outbound","protocol":"icmp","action":"accept"}]}'
DENY='{"network_id":"'"$NET_ID"'","firewall_rules":[]}'
echo "before_ping=$(ping_guest && echo yes || echo no) before_nft_icmp=$(nft_icmp)"
echo "allow_update=$(api_json /v1/networks/update "$ALLOW")"
for i in $(seq 1 60); do [ "$(nft_icmp)" -gt 0 ] && { echo "allow_applied_s=$i"; break; }; sleep 1; done
echo "after_allow_ping=$(ping_guest && echo yes || echo no) after_allow_nft_icmp=$(nft_icmp)"
echo "deny_update=$(api_json /v1/networks/update "$DENY")"
for i in $(seq 1 60); do [ "$(nft_icmp)" -eq 0 ] && { echo "deny_applied_s=$i"; break; }; sleep 1; done
echo "after_deny_ping=$(ping_guest && echo yes || echo no) after_deny_nft_icmp=$(nft_icmp)"
echo "restore_update=$(api_json /v1/networks/update "$ALLOW")"
for i in $(seq 1 60); do [ "$(nft_icmp)" -gt 0 ] && { echo "restore_applied_s=$i"; break; }; sleep 1; done
echo "after_restore_ping=$(ping_guest && echo yes || echo no) after_restore_nft_icmp=$(nft_icmp)"
[ "$(ping_guest && echo yes || echo no)" = "yes" ] || fail "connectivity not restored after policy change"

echo "--- delete B, verify the stord session closes ---"
B_VOL="$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db "select provider_ref from attachments where vm_id='$VM_B' and kind='storage';" 2>/dev/null)"
echo "vm_b_storage_ref=$B_VOL"
echo "stord_sessions_before=$(runuser -u chv -- sqlite3 /var/lib/chv/storage/localdisk/stord.db 'select count(*) from sessions;' 2>/dev/null)"
mutate "$VM_B" stop Stopped stop_b
echo "delete_b_response=$(api_json /v1/vms/delete "$(jq -nc --arg id "$VM_B" '{vm_id:$id}')")"
echo "delete_b_done_s=$(wait_done "$VM_B" 180)"
echo "delete_b_op=$(last_op "$VM_B")"
sleep 3
echo "stord_sessions_after=$(runuser -u chv -- sqlite3 /var/lib/chv/storage/localdisk/stord.db 'select count(*) from sessions;' 2>/dev/null)"
echo "stord_session_for_b=$(runuser -u chv -- sqlite3 /var/lib/chv/storage/localdisk/stord.db "select count(*) from sessions where vm_id='$VM_B';" 2>/dev/null)"
echo "vmm_b_after_delete=$(cat "/var/lib/chv/agent/vms/$VM_B/ch.pid" 2>/dev/null || echo gone)"
echo "vm_a_final_power=$(power "$VM_A") desired=$(desired "$VM_A") observed=$(observed "$VM_A")"

echo "--- post-batch state ---"
VMS_JSON="$(api_json /v1/vms '{}')"
echo "vms=$(printf '%s' "$VMS_JSON" | jq -c '[.items[]?|{name,power_state}]')"
echo "overview=$(api_json /v1/overview '{}')"
echo "failed_ops_24h=$(dbq "select count(*) from operations where status='Failed' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');")"
echo "superseded_ops_24h=$(dbq "select count(*) from operations where status='Stale' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');")"
echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l) chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l) chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l) nft_tables=$(nft list tables 2>/dev/null | wc -l)"
echo "chv_processes:"; pgrep -a -f '^/usr/bin/(chv-|cloud-hypervisor)' | sed 's/ --.*//' | sort | uniq -c
echo "WORKLOAD_DONE"

#!/usr/bin/env bash
# Stage C on rc.11 — plan §6.4 drills, clean sequential run.
# Each mutation is allowed to reach a terminal operation state before the
# next one is accepted, so the drill proves the daemon behavior rather than
# the last-writer-wins supersession path (that path is proven separately by
# 03-rc11-lifecycle-order.sh).
set -uo pipefail

OUT=/root/chv-field/artifacts/rc11-window
STATE=/root/chv-field/state-rc11
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
IMG=/var/lib/chv/images/ubuntu-noble-amd64.img
NET_ID="$(cat "$STATE/network_id")"
D="$OUT/05-rc11-drills-clean"
LOG="$OUT/05-rc11-drills-clean.log"
mkdir -p "$D"
exec > >(tee "$LOG") 2>&1
echo "=== rc.11 §6.4 clean drills — $(date -u +%FT%TZ) ==="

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
vmm_pid() { cat "/var/lib/chv/agent/vms/$1/ch.pid" 2>/dev/null; }
console_bytes() { stat -c %s "/var/lib/chv/agent/vms/$1/console.log" 2>/dev/null || echo 0; }
health_ok() { curl -sf --max-time 2 "$API/health" >/dev/null 2>&1; }
wait_health() { local i; for i in $(seq 1 120); do health_ok && { echo "$i"; return 0; }; sleep 1; done; return 1; }
pending_ops() { dbq "select count(*) from operations where resource_id='$1' and status not in ('Succeeded','Failed','Stale');"; }
wait_no_pending() {
  local id="$1" timeout="${2:-120}" i
  for i in $(seq 1 "$timeout"); do [ "$(pending_ops "$id")" = "0" ] && { echo "$i"; return 0; }; sleep 1; done
  echo timeout; return 1
}
wait_converged() {
  local id="$1" want="$2" timeout="${3:-120}" i
  for i in $(seq 1 "$timeout"); do
    [ "$(power "$id")" = "$want" ] && [ "$(observed "$id")" = "$want" ] && [ "$(desired "$id")" = "$want" ] && { echo "$i"; return 0; }
    sleep 1
  done
  echo "timeout(power=$(power "$id") desired=$(desired "$id") observed=$(observed "$id"))"; return 1
}
last_op() { dbq "select operation_id||'|'||operation_type||'|'||status||'|'||coalesce(error_code,'')||'|'||coalesce(error_message,'') from operations where resource_id='$1' order by created_at desc limit 1;"; }
residue() {
  echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l) chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l) chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l) nft_tables=$(nft list tables 2>/dev/null | wc -l)"
}
units() {
  for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
    systemctl show "$svc" -p Id -p ActiveState -p SubState -p NRestarts -p MainPID | paste -sd' ' -
  done
}
mutate_wait() {
  local id="$1" action="$2" want="$3" tag="$4"
  local resp before
  before="$(dbq "select count(*) from operations where resource_id='$id';")"
  resp="$(api_json /v1/vms/mutate "$(jq -nc --arg id "$id" --arg a "$action" '{vm_id:$id,action:$a}')")"
  echo "${tag}_response=$resp" >&2
  wait_no_pending "$id" 120 >/dev/null
  echo "${tag}_last_op=$(last_op "$id")" >&2
  echo "${tag}_converged_s=$(wait_converged "$id" "$want" 180)" >&2
  echo "$resp"
}

echo "--- login ---"
ADMIN_PW="$(cat "$STATE/admin_password")"
LOGIN_HTTP="$(curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
  -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')")"
echo "login_http=$LOGIN_HTTP"; [ "$LOGIN_HTTP" = "200" ] || fail "login failed"

echo "--- create a fresh drill VM ---"
COUNTER="$(dbq "select count(*) from operations where operation_type='CreateVm';")"
NAME="field-rc11-drill-$COUNTER"
PAYLOAD="$(python3 - "$NAME" "$IMG" "$NET_ID" <<'PY'
import json, sys
name, img, net = sys.argv[1:4]
print(json.dumps({"display_name": name, "cpu_count": 1, "memory_mb": 512,
                  "network_id": net, "volume_size_gb": 4, "image_ref": img,
                  "cloud_init_userdata": "#cloud-config\nhostname: field-rc11-drill\n",
                  "storage_class": "local"}))
PY
)"
RESP="$(api_json /v1/vms/create "$PAYLOAD")"
printf '%s\n' "$RESP" > "$D/create.json"
VM="$(printf '%s' "$RESP" | jq -r '.vm_id // empty')"
[ -n "$VM" ] || { echo "create response=$RESP"; fail "create failed"; }
echo "vm_id=$VM name=$NAME"
wait_no_pending "$VM" 120 >/dev/null
echo "create_op=$(last_op "$VM")"
mutate_wait "$VM" start Running start >/dev/null
echo "start_op=$(last_op "$VM")"
for i in $(seq 1 240); do grep -qa 'login:' "/var/lib/chv/agent/vms/$VM/console.log" 2>/dev/null && { echo "console_login_after=${i}s"; break; }; sleep 1; done
echo "vmm_pid=$(vmm_pid "$VM")"

echo "=== Drill 1 — control-plane restart (clean) ==="
{
  echo "drill=control-plane restart"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_units: $(units)"
  echo "before_vmm=$(vmm_pid "$VM") before_console=$(console_bytes "$VM")"
  T0=$(date +%s); systemctl restart chv-controlplane
  echo "health_after_s=$(wait_health) recovery_s=$(( $(date +%s) - T0 ))"
  echo "after_units: $(units)"
  echo "after_vmm=$(vmm_pid "$VM") after_console=$(console_bytes "$VM")"
  echo "node_state=$(dbq 'select observed_state from node_observed_state limit 1;')"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "stop=$(mutate_wait "$VM" stop Stopped stop)"
  echo "stop_row=$(last_op "$VM")"
  echo "start=$(mutate_wait "$VM" start Running start)"
  echo "start_row=$(last_op "$VM")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/01-cp-restart.txt"
[ "$(power "$VM")" = "Running" ] || fail "drill 1 left probe not Running"

echo "=== Drill 2 — control-plane outage with an accepted stop (clean) ==="
{
  echo "drill=control-plane outage"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_pid=$(systemctl show chv-controlplane -p MainPID --value)"
  echo "before_vmm=$(vmm_pid "$VM") before_console=$(console_bytes "$VM")"
  echo "queued_stop=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  T0=$(date +%s); systemctl kill -s KILL chv-controlplane
  sleep 1
  echo "health_during_outage=$(health_ok && echo up || echo down)"
  echo "pid_during=$(systemctl show chv-controlplane -p MainPID --value)"
  echo "health_after_s=$(wait_health) outage_recovery_s=$(( $(date +%s) - T0 ))"
  echo "after_pid=$(systemctl show chv-controlplane -p MainPID --value)"
  echo "after_vmm=$(vmm_pid "$VM") after_console=$(console_bytes "$VM")"
  echo "controlplane_process_count=$(pgrep -fc '^/usr/bin/chv-controlplane') node_rows=$(dbq 'select count(*) from nodes;')"
  echo "node_state=$(dbq 'select observed_state from node_observed_state limit 1;')"
  echo "stop_terminal_s=$(wait_no_pending "$VM" 120)"
  echo "stop_row=$(last_op "$VM")"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "start=$(mutate_wait "$VM" start Running start)"
  echo "start_row=$(last_op "$VM")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/02-cp-outage.txt"
[ "$(power "$VM")" = "Running" ] || fail "drill 2 left probe not Running"

echo "=== Drill 3 — agent restart with a running VM (clean) ==="
{
  echo "drill=agent restart"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_agent_pid=$(systemctl show chv-agent -p MainPID --value)"
  echo "before_vmm=$(vmm_pid "$VM") before_console=$(console_bytes "$VM")"
  T0=$(date +%s); systemctl restart chv-agent
  for i in $(seq 1 120); do systemctl is-active --quiet chv-agent && break; sleep 1; done
  echo "agent_recovery_s=$(( $(date +%s) - T0 ))"
  sleep 5
  echo "after_agent_pid=$(systemctl show chv-agent -p MainPID --value)"
  echo "after_vmm=$(vmm_pid "$VM") after_console=$(console_bytes "$VM")"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "detached_open_sessions=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db "select count(*) from attachments where requested_state='attached' and observed_state not in ('attached','unknown');")"
  echo "stop=$(mutate_wait "$VM" stop Stopped stop)"; echo "stop_row=$(last_op "$VM")"
  echo "start=$(mutate_wait "$VM" start Running start)"; echo "start_row=$(last_op "$VM")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/03-agent-restart.txt"
[ "$(power "$VM")" = "Running" ] || fail "drill 3 left probe not Running"

echo "=== Drill 4 — stord restart during a stop (clean) ==="
{
  echo "drill=stord restart during operation"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_stord_pid=$(systemctl show chv-stord -p MainPID --value)"
  echo "before_vmm=$(vmm_pid "$VM")"
  STOP_RESP="$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  echo "stop_response=$STOP_RESP"
  sleep 0.2
  T0=$(date +%s); systemctl restart chv-stord
  for i in $(seq 1 120); do systemctl is-active --quiet chv-stord && break; sleep 1; done
  echo "stord_recovery_s=$(( $(date +%s) - T0 )) after_stord_pid=$(systemctl show chv-stord -p MainPID --value)"
  echo "stop_terminal_s=$(wait_no_pending "$VM" 120)"
  echo "stop_row=$(last_op "$VM")"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "start=$(mutate_wait "$VM" start Running start)"; echo "start_row=$(last_op "$VM")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/04-stord-restart.txt"
[ "$(power "$VM")" = "Running" ] || fail "drill 4 left probe not Running"

echo "=== Drill 5 — nwd restart, policy, and guest connectivity (clean) ==="
{
  echo "drill=nwd restart and policy"
  echo "started_utc=$(date -u +%FT%TZ)"
  GUEST_IP="$(grep -a 'ci-info:' "/var/lib/chv/agent/vms/$VM/console.log" 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$4); print $4; exit}')"
  [ -n "$GUEST_IP" ] || GUEST_IP="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "/var/lib/chv/agent/vms/$VM/seed/network-config" 2>/dev/null)"
  echo "guest_ip=$GUEST_IP"
  echo "before_units: $(systemctl show chv-nwd -p MainPID --value)"
  echo "before_objects: $(residue)"
  T0=$(date +%s); systemctl restart chv-nwd
  for i in $(seq 1 120); do systemctl is-active --quiet chv-nwd && break; sleep 1; done
  echo "nwd_recovery_s=$(( $(date +%s) - T0 )) after_pid=$(systemctl show chv-nwd -p MainPID --value)"
  echo "after_objects: $(residue)"
  ALLOW='{"network_id":"'"$NET_ID"'","firewall_rules":[{"direction":"inbound","protocol":"icmp","action":"accept"},{"direction":"outbound","protocol":"icmp","action":"accept"}]}'
  DENY='{"network_id":"'"$NET_ID"'","firewall_rules":[]}'
  nft_icmp() { nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept'; }
  ping_guest() { [ -n "$GUEST_IP" ] && ping -c 3 -W 1 -I 10.200.0.1 "$GUEST_IP" >/dev/null 2>&1; }
  echo "before_allow_ping=$(ping_guest && echo yes || echo no) before_nft_icmp=$(nft_icmp)"
  echo "allow_update=$(api_json /v1/networks/update "$ALLOW")"
  for i in $(seq 1 60); do [ "$(nft_icmp)" -gt 0 ] && { echo "allow_applied_s=$i"; break; }; sleep 1; done
  echo "after_allow_ping=$(ping_guest && echo yes || echo no) after_allow_nft_icmp=$(nft_icmp)"
  echo "deny_update=$(api_json /v1/networks/update "$DENY")"
  for i in $(seq 1 60); do [ "$(nft_icmp)" -eq 0 ] && { echo "deny_applied_s=$i"; break; }; sleep 1; done
  echo "after_deny_ping=$(ping_guest && echo yes || echo no) after_deny_nft_icmp=$(nft_icmp)"
  echo "restore_update=$(api_json /v1/networks/update "$ALLOW")"
  for i in $(seq 1 60); do [ "$(nft_icmp)" -gt 0 ] && { echo "restore_applied_s=$i"; break; }; sleep 1; done
  echo "after_restore_ping=$(ping_guest && echo yes || echo no) after_restore_nft_icmp=$(nft_icmp)"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/05-nwd-restart.txt"

echo "=== Drill 6 — delete after agent restart (clean) ==="
{
  echo "drill=delete after agent restart"
  echo "started_utc=$(date -u +%FT%TZ)"
  systemctl restart chv-agent
  for i in $(seq 1 120); do systemctl is-active --quiet chv-agent && break; sleep 1; done
  sleep 5
  echo "agent_active=$(systemctl is-active chv-agent)"
  echo "stop=$(mutate_wait "$VM" stop Stopped stop)"; echo "stop_row=$(last_op "$VM")"
  echo "delete=$(api_json /v1/vms/delete "$(jq -nc --arg id "$VM" '{vm_id:$id}')")"
  wait_no_pending "$VM" 120 >/dev/null
  echo "delete_row=$(last_op "$VM")"
  for i in $(seq 1 120); do [ -z "$(vmm_pid "$VM")" ] && { echo "vmm_gone_s=$i"; break; }; sleep 1; done
  echo "vmm_after=$(vmm_pid "$VM") vm_rows=$(dbq "select count(*) from vms where vm_id='$VM';")"
  echo "attachments_after=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db "select count(*) from attachments where vm_id='$VM';")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/06-delete-after-agent-restart.txt"

echo "=== post-drill state ==="
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "units: $(units)"
  echo "vms=$(dbq "select group_concat(display_name, ',') from vms;")"
  echo "failed_ops_24h=$(dbq "select count(*) from operations where status='Failed' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');")"
  echo "superseded_ops_24h=$(dbq "select count(*) from operations where status='Stale' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');")"
  echo "residue: $(residue)"
  pgrep -af '^/usr/bin/(chv-|cloud-hypervisor)' || echo none
} | tee "$D/post-drill-state.txt"

echo "CLEAN_DRILLS_DONE"

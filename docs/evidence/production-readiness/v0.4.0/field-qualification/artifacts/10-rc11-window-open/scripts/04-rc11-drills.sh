#!/usr/bin/env bash
# Stage C on rc.11 — plan §6.4 failure and recovery drills (safe subset).
# Control-plane restart/outage, agent restart, stord restart during an
# operation, nwd restart + live policy, delete-after-agent-restart.
# The real host reboot drill is NOT run by this script.
set -uo pipefail

OUT=/root/chv-field/artifacts/rc11-window
STATE=/root/chv-field/state-rc11
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
NODE_ID="$(runuser -u chv -- sqlite3 "$DB" 'select node_id from nodes limit 1;' 2>/dev/null)"
NET_ID="$(cat "$STATE/network_id")"
DEV_VM="$(cat "$STATE/vm1_id")"
VM="$(cat "$STATE/race_vm_id")"
D="$OUT/04-rc11-drills"
LOG="$OUT/04-rc11-drills.log"
mkdir -p "$D"
exec > >(tee "$LOG") 2>&1
echo "=== rc.11 §6.4 drills — $(date -u +%FT%TZ) ==="
echo "node_id=$NODE_ID network_id=$NET_ID dev_vm=$DEV_VM probe_vm=$VM"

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
wait_power() {
  local id="$1" want="$2" timeout="${3:-120}" i st
  for i in $(seq 1 "$timeout"); do st="$(power "$id")"; [ "$st" = "$want" ] && { echo "$i"; return 0; }; sleep 1; done
  echo "timeout(${st:-unknown})"; return 1
}
wait_terminal_after() {
  local before="$1" timeout="${2:-90}" i c
  for i in $(seq 1 "$timeout"); do
    c="$(dbq "select count(*) from operations where resource_id='$VM' and status in ('Succeeded','Failed','Stale');")"
    [ "${c:-0}" -ge "$((before))" ] && { echo "$i"; return 0; }
    sleep 1
  done
  echo timeout; return 1
}
residue() {
  echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l) chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l) chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l) nft_tables=$(nft list tables 2>/dev/null | wc -l)"
}
snapshot_units() {
  for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
    systemctl show "$svc" -p Id -p ActiveState -p SubState -p NRestarts -p MainPID | paste -sd' ' -
  done
}

echo "--- login ---"
ADMIN_PW="$(cat "$STATE/admin_password")"
LOGIN_HTTP="$(curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
  -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')")"
echo "login_http=$LOGIN_HTTP"; [ "$LOGIN_HTTP" = "200" ] || fail "login failed"

echo "=== Drill 1 — control-plane restart ==="
D1="$D/01-cp-restart.txt"; {
  echo "drill=control-plane restart"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_vmm_dev=$(vmm_pid "$DEV_VM") before_vmm_probe=$(vmm_pid "$VM")"
  echo "before_console_dev=$(console_bytes "$DEV_VM") before_console_probe=$(console_bytes "$VM")"
  echo "before_ops_probe=$(dbq "select count(*) from operations where resource_id='$VM';")"
  echo "before_units: $(snapshot_units)"
  T0=$(date +%s)
  systemctl restart chv-controlplane
  W="$(wait_health)"; REC=$(( $(date +%s) - T0 ))
  echo "health_after_s=$W recovery_s=$REC"
  echo "after_units: $(snapshot_units)"
  echo "after_vmm_dev=$(vmm_pid "$DEV_VM") after_vmm_probe=$(vmm_pid "$VM")"
  echo "after_console_dev=$(console_bytes "$DEV_VM") after_console_probe=$(console_bytes "$VM")"
  echo "node_state=$(dbq 'select observed_state from node_observed_state limit 1;')"
  echo "probe_power=$(power "$VM") probe_desired=$(desired "$VM") probe_observed=$(observed "$VM")"
  echo "stop=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  echo "to_stopped_s=$(wait_power "$VM" Stopped 90)"
  echo "start=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
  echo "to_running_s=$(wait_power "$VM" Running 90)"
  echo "after_ops_probe=$(dbq "select count(*) from operations where resource_id='$VM';")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D1"
[ "$(vmm_pid "$DEV_VM")" = "$(sed -n 's/^before_vmm_dev=//p' "$D1")" ] && echo "DRILL1_DEV_VMM_PRESERVED=yes" || echo "DRILL1_DEV_VMM_PRESERVED=NO"
[ "$(power "$VM")" = "Running" ] || fail "drill 1 left probe not Running"

echo "=== Drill 2 — control-plane outage (SIGKILL, auto-restart) ==="
D2="$D/02-cp-outage.txt"; BEFORE_OPS="$(dbq "select count(*) from operations where resource_id='$VM';")"; {
  echo "drill=control-plane outage"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_pid=$(systemctl show chv-controlplane -p MainPID --value)"
  echo "before_vmm_dev=$(vmm_pid "$DEV_VM") before_vmm_probe=$(vmm_pid "$VM")"
  echo "before_console_probe=$(console_bytes "$VM")"
  echo "queued_stop=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  T0=$(date +%s)
  systemctl kill -s KILL chv-controlplane
  sleep 1
  echo "health_during_outage=$(health_ok && echo up || echo down)"
  echo "main_pid_during=$(systemctl show chv-controlplane -p MainPID --value)"
  W="$(wait_health)"; REC=$(( $(date +%s) - T0 ))
  echo "health_after_s=$W outage_recovery_s=$REC"
  echo "after_pid=$(systemctl show chv-controlplane -p MainPID --value)"
  echo "after_vmm_dev=$(vmm_pid "$DEV_VM") after_vmm_probe=$(vmm_pid "$VM")"
  echo "after_console_probe=$(console_bytes "$VM")"
  echo "controlplane_process_count=$(pgrep -fc '^/usr/bin/chv-controlplane')"
  echo "node_rows=$(dbq 'select count(*) from nodes;')"
  echo "node_state=$(dbq 'select observed_state from node_observed_state limit 1;')"
  echo "queued_stop_terminal_s=$(wait_terminal_after "$((BEFORE_OPS + 1))" 120)"
  echo "queued_stop_row=$(dbq "select operation_type||'|'||status||'|'||coalesce(error_code,'') from operations where resource_id='$VM' and operation_type='StopVm' order by created_at desc limit 1;")"
  echo "probe_after_outage_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "start=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
  echo "to_running_s=$(wait_power "$VM" Running 120)"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D2"
[ "$(power "$VM")" = "Running" ] || fail "drill 2 left probe not Running"

echo "=== Drill 3 — agent restart with running VMs ==="
D3="$D/03-agent-restart.txt"; {
  echo "drill=agent restart"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_agent_pid=$(systemctl show chv-agent -p MainPID --value)"
  echo "before_vmm_dev=$(vmm_pid "$DEV_VM") before_vmm_probe=$(vmm_pid "$VM")"
  echo "before_console_dev=$(console_bytes "$DEV_VM") before_console_probe=$(console_bytes "$VM")"
  T0=$(date +%s)
  systemctl restart chv-agent
  for i in $(seq 1 120); do systemctl is-active --quiet chv-agent && break; sleep 1; done
  REC=$(( $(date +%s) - T0 ))
  sleep 5
  echo "agent_recovery_s=$REC"
  echo "after_agent_pid=$(systemctl show chv-agent -p MainPID --value)"
  echo "after_vmm_dev=$(vmm_pid "$DEV_VM") after_vmm_probe=$(vmm_pid "$VM")"
  echo "after_console_dev=$(console_bytes "$DEV_VM") after_console_probe=$(console_bytes "$VM")"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "agent_units: $(snapshot_units)"
  echo "detached_open_sessions=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db "select count(*) from attachments where requested_state='attached' and observed_state not in ('attached','unknown');")"
  echo "stop=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  echo "to_stopped_s=$(wait_power "$VM" Stopped 90)"
  echo "start=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
  echo "to_running_s=$(wait_power "$VM" Running 90)"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D3"
[ "$(power "$VM")" = "Running" ] || fail "drill 3 left probe not Running"

echo "=== Drill 4 — stord restart during a stop operation ==="
D4="$D/04-stord-restart.txt"; BEFORE_OPS="$(dbq "select count(*) from operations where resource_id='$VM';")"; {
  echo "drill=stord restart during operation"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_stord_pid=$(systemctl show chv-stord -p MainPID --value)"
  echo "before_vmm_probe=$(vmm_pid "$VM")"
  ( curl -sS --max-time 15 -o /dev/null -b "$JAR" -c "$JAR" -X POST "$API/v1/vms/mutate" \
      -H 'content-type: application/json' -d "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')" ) &
  SP=$!
  sleep 0.2
  systemctl restart chv-stord
  for i in $(seq 1 120); do systemctl is-active --quiet chv-stord && break; sleep 1; done
  wait "$SP" 2>/dev/null || true
  echo "after_stord_pid=$(systemctl show chv-stord -p MainPID --value)"
  echo "stop_terminal_s=$(wait_terminal_after "$((BEFORE_OPS + 1))" 120)"
  echo "stop_row=$(dbq "select status||'|'||coalesce(error_code,'')||'|'||coalesce(error_message,'') from operations where resource_id='$VM' and operation_type='StopVm' order by created_at desc limit 1;")"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "recovery_start=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
  echo "to_running_s=$(wait_power "$VM" Running 120)"
  echo "stord_units: $(snapshot_units)"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D4"
[ "$(power "$VM")" = "Running" ] || fail "drill 4 left probe not Running"

echo "=== Drill 5 — nwd restart + live policy change ==="
D5="$D/05-nwd-restart.txt"; {
  echo "drill=nwd restart and policy"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "before_nwd_pid=$(systemctl show chv-nwd -p MainPID --value)"
  echo "before_objects: $(residue)"
  echo "before_run=$(ip -br link | awk '$1 ~ /^br-|^tap-/')"
  echo "before_nft_icmp=$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')"
  T0=$(date +%s)
  systemctl restart chv-nwd
  for i in $(seq 1 120); do systemctl is-active --quiet chv-nwd && break; sleep 1; done
  REC=$(( $(date +%s) - T0 ))
  echo "nwd_recovery_s=$REC after_nwd_pid=$(systemctl show chv-nwd -p MainPID --value)"
  echo "after_objects: $(residue)"
  echo "after_run=$(ip -br link | awk '$1 ~ /^br-|^tap-/')"
  ALLOW='{"network_id":"'"$NET_ID"'","firewall_rules":[{"direction":"inbound","protocol":"icmp","action":"accept"},{"direction":"outbound","protocol":"icmp","action":"accept"}]}'
  DENY='{"network_id":"'"$NET_ID"'","firewall_rules":[]}'
  echo "allow_update=$(api_json /v1/networks/update "$ALLOW")"
  for i in $(seq 1 60); do [ "$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')" -gt 0 ] && { echo "allow_applied_s=$i"; break; }; sleep 1; done
  echo "after_allow_nft_icmp=$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')"
  echo "deny_update=$(api_json /v1/networks/update "$DENY")"
  for i in $(seq 1 60); do [ "$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')" -eq 0 ] && { echo "deny_applied_s=$i"; break; }; sleep 1; done
  echo "after_deny_nft_icmp=$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')"
  echo "restore_update=$(api_json /v1/networks/update "$ALLOW")"
  for i in $(seq 1 60); do [ "$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')" -gt 0 ] && { echo "restore_applied_s=$i"; break; }; sleep 1; done
  echo "after_restore_nft_icmp=$(nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept')"
  echo "probe_power=$(power "$VM") desired=$(desired "$VM") observed=$(observed "$VM")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D5"

echo "=== Drill 6 — delete after agent restart ==="
D6="$D/06-delete-after-agent-restart.txt"; {
  echo "drill=delete after agent restart"
  echo "started_utc=$(date -u +%FT%TZ)"
  systemctl restart chv-agent
  for i in $(seq 1 120); do systemctl is-active --quiet chv-agent && break; sleep 1; done
  sleep 5
  echo "agent_active=$(systemctl is-active chv-agent)"
  echo "stop=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  echo "to_stopped_s=$(wait_power "$VM" Stopped 120)"
  echo "delete=$(api_json /v1/vms/delete "$(jq -nc --arg id "$VM" '{vm_id:$id}')")"
  for i in $(seq 1 120); do pid="$(vmm_pid "$VM")"; [ -z "$pid" ] && { echo "vmm_gone_s=$i"; break; }; sleep 1; done
  echo "vmm_after=$(vmm_pid "$VM")"
  echo "vm_row=$(dbq "select count(*) from vms where vm_id='$VM';")"
  echo "attachments_after=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db "select count(*) from attachments where vm_id='$VM';")"
  echo "residue: $(residue)"
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D6"

echo "=== post-drill state ==="
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "units: $(snapshot_units)"
  echo "dev_vm_power=$(power "$DEV_VM") desired=$(desired "$DEV_VM") observed=$(observed "$DEV_VM")"
  echo "vms=$(dbq "select group_concat(display_name, ',') from vms;")"
  echo "failed_ops_24h=$(dbq "select count(*) from operations where status='Failed' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');")"
  echo "superseded_ops_24h=$(dbq "select count(*) from operations where status='Stale' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');")"
  echo "residue: $(residue)"
  pgrep -af '^/usr/bin/(chv-|cloud-hypervisor)' || echo none
} | tee "$D/post-drill-state.txt"

echo "DRILLS_DONE"

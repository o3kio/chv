#!/usr/bin/env bash
# Focused agent-restart trigger check on rc.12: restart the agent immediately
# after a start operation reaches terminal, then again after a quiescent
# settle. Captures whether the guest VMM survives (pid + console bytes) and
# whether the guest is force-stopped/re-spawned. Read/write on one probe VM.
set -uo pipefail

OUT=/root/chv-field/artifacts/rc12-window
STATE=/root/chv-field/state-rc12
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
VM="$(cat "$STATE/vm_a")"
D="$OUT/06-agent-restart-focused"
mkdir -p "$D"

api() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -sS --max-time 10 -b "$JAR" -c "$JAR" -X "$method" "$API$path" -H 'content-type: application/json' -d "$body"
  else
    curl -sS --max-time 10 -b "$JAR" -c "$JAR" -X "$method" "$API$path"
  fi
}
dbq() { runuser -u chv -- sqlite3 "$DB" "$1" 2>/dev/null; }
pending() { dbq "select count(*) from operations where resource_id='$VM' and status not in ('Succeeded','Failed','Stale');"; }
power() { api POST /v1/vms/get "$(jq -nc --arg id "$VM" '{vm_id:$id}')" | jq -r '.summary.power_state // empty' 2>/dev/null; }
observed() { dbq "select runtime_status from vm_observed_state where vm_id='$VM';"; }
desired() { dbq "select desired_power_state from vm_desired_state where vm_id='$VM';"; }
vmm_pid() { cat "/var/lib/chv/agent/vms/$VM/ch.pid" 2>/dev/null; }
cbytes() { stat -c %s "/var/lib/chv/agent/vms/$VM/console.log" 2>/dev/null || echo 0; }
wait_done() { local i; for i in $(seq 1 120); do [ "$(pending)" = "0" ] && { echo "$i"; return 0; }; sleep 1; done; echo timeout; return 1; }
wait_conv() { local want="$1" i; for i in $(seq 1 120); do [ "$(power)" = "$want" ] && [ "$(observed)" = "$want" ] && [ "$(desired)" = "$want" ] && { echo "$i"; return 0; }; sleep 1; done; echo "timeout(power=$(power) desired=$(desired) observed=$(observed))"; return 1; }
restart_agent() {
  local tag="$1" t0 i since
  since="$(date -u +%FT%TZ)"
  echo "--- $tag ---"
  echo "${tag}_restart_issued_utc=$since"
  echo "${tag}_vmm_before=$(vmm_pid) console_before=$(cbytes) console_last_before=$([ -f /var/lib/chv/agent/vms/$VM/console.log.last ] && stat -c %s /var/lib/chv/agent/vms/$VM/console.log.last || echo none)"
  echo "${tag}_power_before=$(power) desired_before=$(desired) observed_before=$(observed)"
  t0=$(date +%s)
  systemctl restart chv-agent
  for i in $(seq 1 180); do systemctl is-active --quiet chv-agent && curl -sf --max-time 2 "$API/health" >/dev/null 2>&1 && break; sleep 1; done
  echo "${tag}_agent_recovery_s=$(( $(date +%s) - t0 ))"
  sleep 10
  echo "${tag}_vmm_after=$(vmm_pid) console_after=$(cbytes) console_last_after=$([ -f /var/lib/chv/agent/vms/$VM/console.log.last ] && stat -c %s /var/lib/chv/agent/vms/$VM/console.log.last || echo none)"
  echo "${tag}_power_after=$(power) desired_after=$(desired) observed_after=$(observed)"
  echo "${tag}_last_agent_journal:"
  journalctl -u chv-agent --since "$since" --no-pager 2>/dev/null | grep -E "force-killing|re-spawning|adopted running vm|received SIGTERM|rotated console" | tail -10
}

{
  echo "probe_vm=$VM"
  echo "started_utc=$(date -u +%FT%TZ)"
  echo "--- lifecycle: stop then start, then restart the agent immediately ---"
  echo "stop=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')")"
  echo "stop_done_s=$(wait_done) stop_conv_s=$(wait_conv Stopped)"
  echo "start=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
  echo "start_done_s=$(wait_done) start_conv_s=$(wait_conv Running)"
  restart_agent after_start
  echo "--- quiescent settle (20 s) then restart again ---"
  sleep 20
  restart_agent quiescent
  echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/agent-restart-trigger.txt"

echo "--- operation rows ---"
dbq "select operation_id,operation_type,status,created_at,completed_at from operations where resource_id='$VM' order by created_at desc limit 8;"

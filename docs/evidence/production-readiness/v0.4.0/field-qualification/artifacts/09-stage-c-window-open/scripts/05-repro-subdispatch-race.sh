#!/usr/bin/env bash
# One sub-dispatch-latency repro (0.2 s) of the stop->start supersession on VM A.
set -uo pipefail
OUT=/root/chv-field/artifacts/stage-c/day2
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
A="$(cat "$STATE/stage-c_vm_a")"
LOG="$OUT/05-subdispatch-race.log"
exec > >(tee "$LOG") 2>&1
echo "=== sub-dispatch repro vm=$A $(date -u +%FT%TZ) ==="
api() { curl -sS -b "$JAR" -c "$JAR" -X POST "$API$1" -H 'content-type: application/json' -d "$2"; }
snap() {
  echo "--- $1 $(date -u +%FT%TZ) ---"
  runuser -u chv -- sqlite3 "$DB" "select 'desired='||desired_power_state||' gen='||desired_generation from vm_desired_state where vm_id='$A'; select 'observed='||runtime_status||' health='||coalesce(health_status,'')||' at='||observed_at from vm_observed_state where vm_id='$A';"
  runuser -u chv -- sqlite3 "$DB" "select operation_id||' '||operation_type||' '||status||' retry='||retry_count||' req='||requested_at||' done='||coalesce(completed_at,'') from operations where resource_id='$A' order by requested_at desc limit 3;"
  echo "api=$(api /v1/vms/get "$(jq -nc --arg id "$A" '{vm_id:$id}')" | jq -c '.summary|{power_state,health}') console=$(stat -c %s "/var/lib/chv/agent/vms/$A/console.log" 2>/dev/null) ping=$(ping -c 2 -W 1 -I 10.200.0.1 10.200.0.231 >/dev/null 2>&1 && echo ok || echo fail)"
}
snap before
echo "stop=$(api /v1/vms/mutate "$(jq -nc --arg id "$A" '{vm_id:$id,action:"stop"}')")"
sleep 0.2
echo "start=$(api /v1/vms/mutate "$(jq -nc --arg id "$A" '{vm_id:$id,action:"start"}')")"
sleep 20
snap after-20s
echo "--- recovery ---"
echo "recover=$(api /v1/vms/mutate "$(jq -nc --arg id "$A" '{vm_id:$id,action:"start"}')")"
for i in $(seq 1 60); do
  st="$(runuser -u chv -- sqlite3 "$DB" "select runtime_status from vm_observed_state where vm_id='$A';" 2>/dev/null)"
  [ "$st" = "Running" ] && { echo "observed_Running_after=${i}s"; break; }
  sleep 1
done
ping -c 2 -W 1 -I 10.200.0.1 10.200.0.231 >/dev/null 2>&1 && echo "recovered_ping=ok" || echo "recovered_ping=fail"
snap final

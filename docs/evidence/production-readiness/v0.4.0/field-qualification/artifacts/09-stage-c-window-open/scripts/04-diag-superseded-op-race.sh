#!/usr/bin/env bash
# Diagnose the day-2 stop/start ordering defect on field-week1-a only.
# Read-only snapshots + the documented idempotent `start` recovery + one
# controlled repro (stop, 2 s, start) on the SAME already-diverged VM.
set -uo pipefail
OUT=/root/chv-field/artifacts/stage-c/day2
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
A="$(cat "$STATE/stage-c_vm_a" 2>/dev/null || echo de577a291e1d3735fabfb7f2b02b60a9)"
LOG="$OUT/04-superseded-op-race.log"
mkdir -p "$OUT"
exec > >(tee "$LOG") 2>&1
echo "=== superseded-op race diagnosis vm=$A $(date -u +%FT%TZ) ==="
api() { curl -sS -b "$JAR" -c "$JAR" -X POST "$API$1" -H 'content-type: application/json' -d "${2:-{\}}"; }
snap() {
  local tag="$1"
  echo "--- snapshot $tag $(date -u +%FT%TZ) ---"
  runuser -u chv -- sqlite3 "$DB" "select 'desired='||desired_power_state||' gen='||desired_generation from vm_desired_state where vm_id='$A'; select 'observed='||runtime_status||' health='||coalesce(health_status,'')||' at='||observed_at from vm_observed_state where vm_id='$A';"
  runuser -u chv -- sqlite3 "$DB" "select operation_id||' '||operation_type||' '||status||' req='||requested_at||' done='||coalesce(completed_at,'') from operations where resource_id='$A' order by requested_at desc limit 4;"
  echo "api_get=$(api /v1/vms/get "$(jq -nc --arg id "$A" '{vm_id:$id}')" | jq -c '.summary|{power_state,health,last_error}')"
  echo "console_bytes=$(stat -c %s "/var/lib/chv/agent/vms/$A/console.log" 2>/dev/null || echo absent)"
  echo "vmm_alive=$(pgrep -fc "vms/$A") tap=$(ip -br link | awk '$1 ~ /^tap-/ && $0 ~ /NO-CARRIER/ {print $1}' | paste -sd, -)"
  ping -c 2 -W 1 -I 10.200.0.1 10.200.0.231 >/dev/null 2>&1 && echo "guest_ping=ok" || echo "guest_ping=fail"
}
wait_observed() {
  local want="$1" t="${2:-120}" i st
  for i in $(seq 1 "$t"); do
    st="$(runuser -u chv -- sqlite3 "$DB" "select runtime_status from vm_observed_state where vm_id='$A';" 2>/dev/null)"
    [ "$st" = "$want" ] && { echo "observed=$want after ${i}s"; return 0; }
    sleep 1
  done
  echo "observed=${st:-unknown} (wanted $want) after ${t}s"; return 1
}
echo "$A" > "$STATE/stage-c_vm_a"
snap before-recovery
echo "--- documented recovery: idempotent start on the diverged VM ---"
echo "start_http=$(curl -sS -o "$OUT/recovery-start.json" -w '%{http_code}' -b "$JAR" -c "$JAR" -X POST "$API/v1/vms/mutate" -H 'content-type: application/json' -d "$(jq -nc --arg id "$A" '{vm_id:$id,action:"start"}')")"
echo "start_body=$(cat "$OUT/recovery-start.json")"
wait_observed Running 120 || true
for i in $(seq 1 120); do grep -qa 'login:' "/var/lib/chv/agent/vms/$A/console.log" 2>/dev/null && { echo "console_login_after=${i}s bytes=$(stat -c %s "/var/lib/chv/agent/vms/$A/console.log")"; break; }; sleep 1; done
ping -c 3 -W 1 -I 10.200.0.1 10.200.0.231 >/dev/null 2>&1 && echo "recovery_ping=ok" || echo "recovery_ping=fail"
snap after-recovery
echo "--- controlled repro on the same VM: stop, 2 s, start ---"
echo "repro_stop=$(api /v1/vms/mutate "$(jq -nc --arg id "$A" '{vm_id:$id,action:"stop"}')")"
sleep 2
echo "repro_start=$(api /v1/vms/mutate "$(jq -nc --arg id "$A" '{vm_id:$id,action:"start"}')")"
echo "waiting 25 s for the superseded stop retry to land..."
sleep 25
snap after-repro
echo "--- post-repro/operator recovery ---"
echo "recover2=$(api /v1/vms/mutate "$(jq -nc --arg id "$A" '{vm_id:$id,action:"start"}')")"
wait_observed Running 120 || true
for i in $(seq 1 120); do grep -qa 'login:' "/var/lib/chv/agent/vms/$A/console.log" 2>/dev/null && { echo "console_login2_after=${i}s bytes=$(stat -c %s "/var/lib/chv/agent/vms/$A/console.log")"; break; }; sleep 1; done
ping -c 3 -W 1 -I 10.200.0.1 10.200.0.231 >/dev/null 2>&1 && echo "final_ping=ok" || echo "final_ping=fail"
snap final

#!/usr/bin/env bash
set -uo pipefail
STATE=/root/chv-field/state-rc12; API=http://127.0.0.1:8080; JAR=$STATE/cookies.txt; DB=/var/lib/chv/controlplane.db
VM=$(cat $STATE/vm_a); D=/root/chv-field/artifacts/rc12-window/06-agent-restart-focused
api(){ curl -sS --max-time 10 -b "$JAR" -c "$JAR" -X POST "$API$1" -H 'content-type: application/json' -d "$2"; }
dbq(){ runuser -u chv -- sqlite3 "$DB" "$1" 2>/dev/null; }
vmm(){ cat /var/lib/chv/agent/vms/$VM/ch.pid 2>/dev/null; }
cb(){ stat -c %s /var/lib/chv/agent/vms/$VM/console.log 2>/dev/null || echo 0; }
pending(){ dbq "select count(*) from operations where resource_id='$VM' and status not in ('Succeeded','Failed','Stale');"; }
{
echo "=== tight agent restart at the start terminal edge $(date -u +%FT%TZ) ==="
echo "vmm_before=$(vmm) console_before=$(cb) console_last=$([ -f /var/lib/chv/agent/vms/$VM/console.log.last ] && echo yes || echo no)"
api /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')" >/dev/null
for i in $(seq 1 300); do [ "$(pending)" = 0 ] && break; sleep 0.2; done
api /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')" >/dev/null
for i in $(seq 1 600); do
  st=$(dbq "select status from operations where resource_id='$VM' order by created_at desc limit 1;")
  [ "$st" = "Succeeded" ] && break
  sleep 0.1
done
echo "start_terminal_observed_utc=$(date -u +%FT%TZ) status=$st"
T0=$(date +%s); systemctl restart chv-agent
for i in $(seq 1 180); do systemctl is-active --quiet chv-agent && curl -sf --max-time 2 "$API/health" >/dev/null 2>&1 && break; sleep 1; done
echo "recovery_s=$(( $(date +%s) - T0 ))"
sleep 10
echo "vmm_after=$(vmm) console_after=$(cb) console_last_after=$([ -f /var/lib/chv/agent/vms/$VM/console.log.last ] && stat -c %s /var/lib/chv/agent/vms/$VM/console.log.last || echo none)"
echo "power=$(api /v1/vms/get "$(jq -nc --arg id "$VM" '{vm_id:$id}')" | jq -r '.summary.power_state')"
echo "observed=$(dbq "select runtime_status from vm_observed_state where vm_id='$VM';")"
journalctl -u chv-agent --since "$(date -u -d @$T0 +%FT%TZ)" --no-pager | grep -E "force-killing|re-spawning|adopted running vm|received SIGTERM|rotated console|gracefully" | tail -10
} | tee -a "$D/agent-restart-tight.txt"

#!/usr/bin/env bash
set -uo pipefail
OUT=/root/chv-field/artifacts/rc12-window; D="$OUT/06-agent-restart-focused"; mkdir -p "$D"
DB=/var/lib/chv/controlplane.db; API=http://127.0.0.1:8080
DEV_VM=$(cat /root/chv-field/state-rc12/vm1_id)
vmm_pid(){ cat "/var/lib/chv/agent/vms/$1/ch.pid" 2>/dev/null; }
cbytes(){ stat -c %s "/var/lib/chv/agent/vms/$1/console.log" 2>/dev/null || echo 0; }
pending(){ runuser -u chv -- sqlite3 "$DB" "select count(*) from operations where status not in ('Succeeded','Failed','Stale');" 2>/dev/null; }
{
echo "drill=agent restart, quiescent (no pending operations)"
echo "started_utc=$(date -u +%FT%TZ)"
echo "pending_ops_before=$(pending)"
echo "before_agent_pid=$(systemctl show chv-agent -p MainPID --value)"
echo "before_vmm=$(vmm_pid "$DEV_VM") before_console=$(cbytes "$DEV_VM")"
echo "before_desired=$(runuser -u chv -- sqlite3 "$DB" "select desired_power_state from vm_desired_state where vm_id='$DEV_VM';") before_observed=$(runuser -u chv -- sqlite3 "$DB" "select runtime_status from vm_observed_state where vm_id='$DEV_VM';")"
T0=$(date +%s); systemctl restart chv-agent
for i in $(seq 1 180); do systemctl is-active --quiet chv-agent && curl -sf --max-time 2 "$API/health" >/dev/null 2>&1 && break; sleep 1; done
echo "recovery_s=$(( $(date +%s) - T0 ))"
sleep 10
echo "after_agent_pid=$(systemctl show chv-agent -p MainPID --value)"
echo "after_vmm=$(vmm_pid "$DEV_VM") after_console=$(cbytes "$DEV_VM")"
echo "after_desired=$(runuser -u chv -- sqlite3 "$DB" "select desired_power_state from vm_desired_state where vm_id='$DEV_VM';") after_observed=$(runuser -u chv -- sqlite3 "$DB" "select runtime_status from vm_observed_state where vm_id='$DEV_VM';")"
echo "node_state=$(runuser -u chv -- sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;')"
echo "units: $(for s in chv-controlplane chv-agent chv-stord chv-nwd; do systemctl show $s -p Id -p ActiveState -p NRestarts | paste -sd' ' -; done)"
echo "stord_sessions=$(runuser -u chv -- sqlite3 /var/lib/chv/storage/localdisk/stord.db 'select count(*) from sessions;')"
echo "pending_ops_after=$(pending)"
echo "console_rotated=$([ -f /var/lib/chv/agent/vms/$DEV_VM/console.log.last ] && echo yes || echo no)"
echo "finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/agent-restart.txt"

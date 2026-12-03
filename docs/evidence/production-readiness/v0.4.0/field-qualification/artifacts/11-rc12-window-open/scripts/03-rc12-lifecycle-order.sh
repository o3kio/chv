#!/usr/bin/env bash
# Stage C on rc.12 — live regression check for #798 (superseded lifecycle
# operation) plus the §6.3 lifecycle cycle. API + documented paths only.
set -uo pipefail

OUT=/root/chv-field/artifacts/rc12-window
STATE=/root/chv-field/state-rc12
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
IMG=/var/lib/chv/images/ubuntu-noble-amd64.img
NODE_ID="$(runuser -u chv -- sqlite3 "$DB" 'select node_id from nodes limit 1;' 2>/dev/null)"
NET_ID="$(cat "$STATE/network_id")"
DEV_VM="$(cat "$STATE/vm1_id")"
D="$OUT/03-rc12-lifecycle-order"
LOG="$OUT/03-rc12-lifecycle-order.log"
mkdir -p "$D"
exec > >(tee "$LOG") 2>&1
echo "=== rc.12 lifecycle-order regression — $(date -u +%FT%TZ) ==="
echo "node_id=$NODE_ID network_id=$NET_ID dev_vm=$DEV_VM"

fail() { echo "ABORT: $*"; exit 1; }
api() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -sS -b "$JAR" -c "$JAR" -X "$method" "$API$path" -H 'content-type: application/json' -d "$body"
  else
    curl -sS -b "$JAR" -c "$JAR" -X "$method" "$API$path"
  fi
}
api_json() { api POST "$1" "${2:-{}}"; }
dbq() { runuser -u chv -- sqlite3 "$DB" "$1" 2>/dev/null; }

echo "--- login ---"
ADMIN_PW="$(cat "$STATE/admin_password")"
LOGIN_HTTP="$(curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
  -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')")"
echo "login_http=$LOGIN_HTTP"
[ "$LOGIN_HTTP" = "200" ] || fail "login failed"

power() { api_json /v1/vms/get "$(jq -nc --arg id "$1" '{vm_id:$id}')" | jq -r '.summary.power_state // empty' 2>/dev/null; }
observed() { dbq "select runtime_status from vm_observed_state where vm_id='$1';"; }
desired() { dbq "select desired_power_state from vm_desired_state where vm_id='$1';"; }
wait_power() {
  local id="$1" want="$2" timeout="${3:-90}" i st
  for i in $(seq 1 "$timeout"); do
    st="$(power "$id")"
    [ "$st" = "$want" ] && { echo "vm $id power=$want after ${i}s"; return 0; }
    sleep 1
  done
  echo "vm $id power=${st:-unknown} (wanted $want)"; return 1
}

echo "--- create the lifecycle probe VM ---"
NAME="field-rc12-race"
PAYLOAD="$(python3 - "$NAME" "$IMG" "$NET_ID" <<'PY'
import json, sys
name, img, net = sys.argv[1:4]
print(json.dumps({"display_name": name, "cpu_count": 1, "memory_mb": 512,
                  "network_id": net, "volume_size_gb": 4, "image_ref": img,
                  "cloud_init_userdata": "#cloud-config\nhostname: field-rc12-race\n",
                  "storage_class": "local"}))
PY
)"
RESP="$(api_json /v1/vms/create "$PAYLOAD")"
printf '%s\n' "$RESP" > "$D/create.json"
VM="$(printf '%s' "$RESP" | jq -r '.vm_id // empty')"
[ -n "$VM" ] || { echo "create response=$RESP"; fail "create failed"; }
echo "vm_id=$VM"
printf '%s\n' "$VM" > "$STATE/race_vm_id"

echo "--- start + console ---"
echo "start=$(api_json /v1/vms/mutate "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
wait_power "$VM" Running 120 || fail "probe did not reach Running"
for i in $(seq 1 240); do
  grep -qa 'login:' "/var/lib/chv/agent/vms/$VM/console.log" 2>/dev/null && { echo "console_login_after=${i}s"; break; }
  sleep 1
done

ops_for() { dbq "select operation_type||'|'||status||'|'||coalesce(error_code,'')||'|'||coalesce(desired_generation,'') from operations where resource_id='$VM' order by created_at;"; }
terminal_count() { dbq "select count(*) from operations where resource_id='$VM' and status in ('Succeeded','Failed','Stale');"; }
all_count() { dbq "select count(*) from operations where resource_id='$VM';"; }

echo "--- 10 aggressive stop/start pairs, 31 ms apart ---"
: > "$D/iterations.tsv"
printf 'iter\tstop_http\tstart_http\tops_before\tops_after\tstop_status\tstart_status\tpower\tobserved\tdesired\tconverged\n' >> "$D/iterations.tsv"
CONVERGED=0
for i in $(seq 1 10); do
  before="$(all_count)"
  # stop first, 31 ms later start, both concurrent with their dispatch
  ( curl -sS -o "$D/iter-$i-stop.json" -w '%{http_code}' -b "$JAR" -c "$JAR" \
      -X POST "$API/v1/vms/mutate" -H 'content-type: application/json' \
      -d "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"stop"}')" > "$D/iter-$i-stop.http" ) &
  STOP_PID=$!
  sleep 0.031
  START_HTTP="$(curl -sS -o "$D/iter-$i-start.json" -w '%{http_code}' -b "$JAR" -c "$JAR" \
      -X POST "$API/v1/vms/mutate" -H 'content-type: application/json' \
      -d "$(jq -nc --arg id "$VM" '{vm_id:$id,action:"start"}')")"
  wait "$STOP_PID" 2>/dev/null || true
  STOP_HTTP="$(cat "$D/iter-$i-stop.http" 2>/dev/null || echo 000)"
  echo "iter=$i stop_http=$STOP_HTTP start_http=$START_HTTP"
  # wait for all operations of this pair to reach a terminal state (or 60 s)
  for t in $(seq 1 60); do
    [ "$(terminal_count)" -ge "$((before + 2))" ] && break
    sleep 1
  done
  # then allow the runtime to converge
  conv=no
  for t in $(seq 1 45); do
    p="$(power "$VM")"; o="$(observed "$VM")"; d="$(desired "$VM")"
    [ "$p" = "Running" ] && [ "$o" = "Running" ] && [ "$d" = "Running" ] && { conv=yes; break; }
    sleep 1
  done
  [ "$conv" = yes ] && CONVERGED=$((CONVERGED + 1))
  after="$(all_count)"
  last_stop="$(dbq "select status||'/'||coalesce(error_code,'') from operations where resource_id='$VM' and operation_type='StopVm' order by created_at desc limit 1;")"
  last_start="$(dbq "select status||'/'||coalesce(error_code,'') from operations where resource_id='$VM' and operation_type='StartVm' order by created_at desc limit 1;")"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$i" "$STOP_HTTP" "$START_HTTP" "$before" "$after" "$last_stop" "$last_start" \
    "$(power "$VM")" "$(observed "$VM")" "$(desired "$VM")" "$conv" >> "$D/iterations.tsv"
  echo "iter=$i stop=$last_stop start=$last_start power=$(power "$VM") observed=$(observed "$VM") desired=$(desired "$VM") converged=$conv"
done

echo "--- operation status distribution for the probe VM ---"
dbq "select operation_type, status, coalesce(error_code,'-') as error_code, count(*) from operations where resource_id='$VM' group by operation_type, status, error_code order by operation_type, status;" | tee "$D/op-status.tsv"
echo "--- superseded rows (expected shape when the race is hit) ---"
dbq "select operation_id, operation_type, status, error_code, error_message, desired_generation, completed_at from operations where resource_id='$VM' and (status='Stale' or error_code='SUPERSEDED');" | tee "$D/superseded-rows.txt"
SUPERSEDED_N="$(dbq "select count(*) from operations where resource_id='$VM' and status='Stale';")"
FAILED_N="$(dbq "select count(*) from operations where resource_id='$VM' and status='Failed';")"
echo "superseded_rows=$SUPERSEDED_N failed_rows=$FAILED_N converged_iterations=$CONVERGED/10"
echo "dev_vm_untouched_power=$(power "$DEV_VM") dev_vm_observed=$(observed "$DEV_VM")"

echo "--- final console check on the probe VM ---"
echo "probe_console_bytes=$(stat -c %s "/var/lib/chv/agent/vms/$VM/console.log" 2>/dev/null || echo 0)"
grep -ac 'login:' "/var/lib/chv/agent/vms/$VM/console.log" 2>/dev/null | sed 's/^/probe_login_prompts=/'
echo "probe_power=$(power "$VM") probe_observed=$(observed "$VM") probe_desired=$(desired "$VM")"

echo "--- 24 h operation summary (all VMs) ---"
dbq "select status, count(*) from operations where created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day') group by status;" | tee "$D/ops-24h.tsv"
dbq "select count(*) from operations where status='Failed' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');" | sed 's/^/failed_ops_24h=/'
dbq "select count(*) from operations where status='Stale' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');" | sed 's/^/superseded_ops_24h=/'

echo "RACE_CHECK_DONE"

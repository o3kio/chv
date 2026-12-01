#!/usr/bin/env bash
# Stage C pre-window appendix (rc.10): reproducible evidence for the disclosed
# M2.5 delete-retention residual.
#
# The field plan §6.9 accepts "M2.5 delete retention (BFF/CP rows, VM
# directory, volume row, and backing file persist after a successful delete)"
# as a disclosed pre-existing residual. This script pins the full observable
# shape after an rc.10 upgrade deployment, including the DHCP reservation that
# follows from the retained VM row:
#   create -> reservation appears -> delete (task Succeeded) -> rows, VM dir,
#   disk image, and dnsmasq reservation are still there.
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
LOG="$DRILL/05-rc10-delete-retention.log"
DB=/var/lib/chv/controlplane.db
VMS_DIR=/var/lib/chv/agent/vms

exec > >(tee "$LOG") 2>&1
echo "=== rc.10 delete-retention appendix — $(date -u +%FT%TZ) ==="

login() {
  rm -f "$JAR"
  curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
    -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
    -d "$(jq -nc --arg u "$1" --arg p "$2" '{username:$u,password:$p}')"
}
api() {
  if [ -n "${3:-}" ]; then
    curl -sS -b "$JAR" -c "$JAR" -X "$1" "$API$2" -H 'content-type: application/json' -d "$3"
  else
    curl -sS -b "$JAR" -c "$JAR" -X "$1" "$API$2"
  fi
}

NET_ID="$(cat "$STATE/rc10_network_id")"
IMAGE_ID="$(sqlite3 "$DB" 'select image_id from images limit 1;')"
HOSTS="/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts"
echo "network_id=$NET_ID image_id=$IMAGE_ID"
echo "admin_login_http=$(login admin "$(cat "$STATE/rc10_admin_password")")"

echo "--- create the delete-probe VM ---"
VM_JSON="$(api POST /v1/vms/create "$(jq -nc --arg net "$NET_ID" --arg img "$IMAGE_ID" '{display_name:"field-rc10-delete-probe",cpu_count:1,memory_mb:512,network_id:$net,volume_size_gb:2,image_ref:$img,cloud_init_userdata:"#cloud-config\nhostname: field-rc10-delete-probe\n"}')")"
echo "$VM_JSON"
VM_ID="$(printf '%s' "$VM_JSON" | jq -r '.vm_id // empty')"
echo "probe_vm_id=$VM_ID"
[ -n "$VM_ID" ] || { echo "ABORT: probe VM create failed"; exit 1; }
printf '%s\n' "$VM_ID" > "$STATE/rc10_delete_probe_vm_id"

MAC="$(awk -F'"' '/macaddress/{print $2; exit}' "$VMS_DIR/$VM_ID/seed/network-config" 2>/dev/null || true)"
for i in $(seq 1 90); do
  [ -n "$MAC" ] && [ -f "$HOSTS" ] && grep -q "$MAC" "$HOSTS" && { echo "reservation_after=${i}s"; break; }
  sleep 1
  MAC="${MAC:-$(awk -F'"' '/macaddress/{print $2; exit}' "$VMS_DIR/$VM_ID/seed/network-config" 2>/dev/null || true)}"
done
echo "probe_mac=${MAC:-none}"
echo "reservation_before_delete=$(grep -F "${MAC:-__none__}" "$HOSTS" 2>/dev/null || echo none)"

echo "--- x-ray before delete ---"
sqlite3 -header -column "$DB" "select v.vm_id, v.display_name, d.desired_power_state, d.desired_status from vms v left join vm_desired_state d using (vm_id) where v.vm_id='$VM_ID';"
sqlite3 -header -column "$DB" "select volume_id, desired_status, attached_vm_id from volume_desired_state where attached_vm_id='$VM_ID';"
echo "vm_dir_bytes=$(du -sb "$VMS_DIR/$VM_ID" 2>/dev/null | awk '{print $1}')"
echo "disk_bytes=$(find "$VMS_DIR/$VM_ID" -name '*.img' -o -name '*.raw' 2>/dev/null | xargs -r du -b | awk '{s+=$1} END{print s+0}')"
echo "vmm_pid_before=$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || echo none)"

echo "--- delete via the documented action ---"
DEL="$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_ID" '{vm_id:$id,action:"delete"}')")"
echo "delete_response=$DEL"
TASK_ID="$(printf '%s' "$DEL" | jq -r '.task_id // empty')"
echo "delete_task_id=${TASK_ID:-none}"
status=""
for i in $(seq 1 90); do
  if [ -n "$TASK_ID" ]; then
    status="$(curl -sS -b "$JAR" -X POST "$API/v1/tasks/get" -H 'content-type: application/json' \
      -d "$(jq -nc --arg t "$TASK_ID" '{task_id:$t}')" | jq -r '.detail.status // empty' 2>/dev/null)"
  else
    status="$(sqlite3 "$DB" "select status from operations where resource_id='$VM_ID' order by requested_at desc limit 1;" 2>/dev/null)"
  fi
  [ "$status" = "Succeeded" ] && { echo "delete_task_status=Succeeded after ${i}s"; break; }
  [ "$status" = "Failed" ] && { echo "delete_task_status=Failed after ${i}s"; break; }
  sleep 1
done
echo "delete_task_status=${status:-none}"
sleep 5

echo "--- x-ray after a successful delete ---"
echo "bff_vms_get_http=$(curl -sS -o "$STATE/delete-probe-get.json" -w '%{http_code}' -b "$JAR" -X POST "$API/v1/vms/get" -H 'content-type: application/json' -d "$(jq -nc --arg id "$VM_ID" '{vm_id:$id}')")"
jq -c '{vm_id:.summary.vm_id,name:.summary.name,power_state:.summary.power_state}' "$STATE/delete-probe-get.json" 2>/dev/null || head -c 300 "$STATE/delete-probe-get.json"; echo
sqlite3 -header -column "$DB" "select v.vm_id, v.display_name, d.desired_power_state, d.desired_status from vms v left join vm_desired_state d using (vm_id) where v.vm_id='$VM_ID';"
sqlite3 -header -column "$DB" "select volume_id, desired_status, attached_vm_id from volume_desired_state where attached_vm_id='$VM_ID';"
echo "vm_dir_present=$([ -d "$VMS_DIR/$VM_ID" ] && echo yes || echo no) vm_dir_bytes=$(du -sb "$VMS_DIR/$VM_ID" 2>/dev/null | awk '{print $1}')"
echo "disk_present=$(find "$VMS_DIR/$VM_ID" \( -name '*.img' -o -name '*.raw' \) 2>/dev/null | wc -l) disk_bytes=$(find "$VMS_DIR/$VM_ID" \( -name '*.img' -o -name '*.raw' \) 2>/dev/null | xargs -r du -b | awk '{s+=$1} END{print s+0}')"
echo "vmm_pid_after=$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || echo none) vmm_alive=$([ -n "$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null)" ] && kill -0 "$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null)" 2>/dev/null && echo yes || echo no)"
echo "reservation_after_delete=$(grep -F "${MAC:-__none__}" "$HOSTS" 2>/dev/null || echo none)"
echo "reservation_lines=$(wc -l < "$HOSTS" 2>/dev/null || echo 0)"
echo "vm_row_count=$(sqlite3 "$DB" "select count(*) from vms where vm_id='$VM_ID';")"
echo "volume_rows_still_attached=$(sqlite3 "$DB" "select count(*) from volume_desired_state where attached_vm_id='$VM_ID';")"

echo "--- documented cleanup that does remove it ---"
echo "cleanup_note=network delete or a --wipe install removes the retained row, VM dir, disk, and reservation; ordinary vm delete does not."
echo "STEP5_DONE"

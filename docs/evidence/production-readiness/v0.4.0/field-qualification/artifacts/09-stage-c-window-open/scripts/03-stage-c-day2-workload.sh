#!/usr/bin/env bash
# Stage C window, day 2 — first weekly-style workload batch on the published
# rc.10 deployment (plan §6.3/§6.7): extra VMs, lifecycle cycle, a live policy
# change with before/after connectivity, and a standalone volume
# create/attach/use/detach/delete with guest write/read-back proof.
#
# Scope guards: never touches dev-vm-1; no source builds; API + documented
# paths only. Leaves the deployment with dev-vm-1 plus two workload VMs
# running and the probe VM/volume removed.
set -uo pipefail

OUT=/root/chv-field/artifacts/stage-c
STATE=/root/chv-field/state
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
IMG=/var/lib/chv/images/ubuntu-noble-amd64.img
NODE_ID="$(runuser -u chv -- sqlite3 "$DB" 'select node_id from nodes limit 1;')"
NET_ID="$(cat "$STATE/stage-c_network_id")"
DEV_VM="$(cat "$STATE/stage-c_vm1_id")"
LOG="$OUT/03-stage-c-day2-workload.log"
DAY2="$OUT/day2"
mkdir -p "$DAY2"
exec > >(tee "$LOG") 2>&1
echo "=== Stage C day 2 workload — $(date -u +%FT%TZ) ==="
echo "node_id=$NODE_ID network_id=$NET_ID dev_vm=$DEV_VM"

fail() { echo "ABORT: $*"; exit 1; }
api() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -sS -b "$JAR" -c "$JAR" -X "$method" "$API$path" \
      -H 'content-type: application/json' -d "$body"
  else
    curl -sS -b "$JAR" -c "$JAR" -X "$method" "$API$path"
  fi
}
api_code() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -sS -o "$DAY2/last.json" -w '%{http_code}' -b "$JAR" -c "$JAR" \
      -X "$method" "$API$path" -H 'content-type: application/json' -d "$body"
  else
    curl -sS -o "$DAY2/last.json" -w '%{http_code}' -b "$JAR" -c "$JAR" \
      -X "$method" "$API$path"
  fi
}

echo "--- login (rotated admin password) ---"
ADMIN_PW="$(cat "$STATE/stage-c_admin_password")"
LOGIN_HTTP="$(curl -sS -c "$JAR" -o "$STATE/login.json" -w '%{http_code}' \
  -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')")"
echo "login_http=$LOGIN_HTTP must_change=$(jq -r '.must_change_password // false' "$STATE/login.json")"
[ "$LOGIN_HTTP" = "200" ] || fail "login failed"
[ "$(jq -r '.must_change_password // false' "$STATE/login.json")" = "false" ] || fail "admin still must change password"

echo "--- pre-batch state ---"
api POST /v1/vms '{}' > "$DAY2/vms-before.json"
api POST /v1/volumes '{}' > "$DAY2/volumes-before.json"
api POST /v1/overview '{}' > "$DAY2/overview-before.json"
jq -c '[.items[]?|{vm_id,name,power_state}]' "$DAY2/vms-before.json" || true
echo "failed_ops_before=$(runuser -u chv -- sqlite3 "$DB" "select count(*) from operations where status='Failed';")"

vm_power() {
  api POST /v1/vms/get "$(jq -nc --arg id "$1" '{vm_id:$id}')" \
    | jq -r '.summary.power_state // empty' 2>/dev/null
}
wait_power() {
  local id="$1" want="$2" timeout="${3:-90}" i st
  for i in $(seq 1 "$timeout"); do
    st="$(vm_power "$id")"
    if [ "$st" = "$want" ]; then echo "vm $id power=$want after ${i}s"; return 0; fi
    sleep 1
  done
  echo "vm $id power=${st:-unknown} (wanted $want)"; return 1
}
wait_console() {
  local id="$1" pattern="$2" timeout="${3:-180}" i
  for i in $(seq 1 "$timeout"); do
    if grep -qa "$pattern" "/var/lib/chv/agent/vms/$id/console.log" 2>/dev/null; then
      echo "console $id matched '$pattern' after ${i}s bytes=$(wc -c < "/var/lib/chv/agent/vms/$id/console.log")"
      return 0
    fi
    sleep 1
  done
  echo "console $id did not match '$pattern' in ${timeout}s"; return 1
}
create_vm() {
  local name="$1" mem="$2" userdata="$3" payload resp id
  payload="$(python3 - "$name" "$mem" "$IMG" "$NET_ID" "$userdata" <<'PY'
import json, sys
name, mem, img, net, ud = sys.argv[1:6]
print(json.dumps({"display_name": name, "cpu_count": 1, "memory_mb": int(mem),
                  "network_id": net, "volume_size_gb": 4, "image_ref": img,
                  "cloud_init_userdata": ud, "storage_class": "local"}))
PY
)"
  resp="$(api POST /v1/vms/create "$payload")"
  printf '%s\n' "$resp" > "$DAY2/create-$name.json"
  id="$(printf '%s' "$resp" | jq -r '.vm_id // empty')"
  [ -n "$id" ] || { echo "create response=$resp"; fail "create $name failed"; }
  echo "created $name id=$id" >&2
  printf '%s' "$id"
}

echo "--- create workload VMs A and B ---"
UD_A=$'#cloud-config\nhostname: field-week1-a\n'
UD_B=$'#cloud-config\nhostname: field-week1-b\n'
VM_A="$(create_vm field-week1-a 512 "$UD_A")" || fail "VM A"
VM_B="$(create_vm field-week1-b 512 "$UD_B")" || fail "VM B"
[ "$VM_A" != "$VM_B" ] || fail "duplicate VM ids"
echo "$VM_A" > "$STATE/stage-c_vm_a"
echo "$VM_B" > "$STATE/stage-c_vm_b"

echo "--- start A and B, wait for running + console login ---"
for pair in "$VM_A a" "$VM_B b"; do
  set -- $pair; id="$1"; tag="$2"
  echo "start_${tag}=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$id" '{vm_id:$id,action:"start"}')")"
  wait_power "$id" Running 90 || fail "VM $tag did not reach Running"
  wait_console "$id" 'login:' 240 || fail "VM $tag no console login"
done

echo "--- lifecycle cycle: stop/start A, reboot B ---"
echo "stop_a=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_A" '{vm_id:$id,action:"stop"}')")"
wait_power "$VM_A" Stopped 90 || fail "VM A did not stop"
echo "start_a=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_A" '{vm_id:$id,action:"start"}')")"
wait_power "$VM_A" Running 90 || fail "VM A did not restart"
wait_console "$VM_A" 'login:' 120 || fail "VM A no console after restart"
echo "reboot_b=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_B" '{vm_id:$id,action:"reboot"}')")"
wait_power "$VM_B" Running 120 || fail "VM B not Running after reboot"
wait_console "$VM_B" 'login:' 120 || fail "VM B no console after reboot"

echo "--- guest addressing + reservations ---"
for pair in "$VM_A a" "$VM_B b"; do
  set -- $pair; id="$1"; tag="$2"
  nc="/var/lib/chv/agent/vms/$id/seed/network-config"
  ip="$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$nc" 2>/dev/null)"
  mac="$(awk -F'"' '/macaddress/{print $2; exit}' "$nc" 2>/dev/null)"
  echo "vm_${tag}_ip=$ip vm_${tag}_mac=$mac"
  printf '%s\n' "$ip" > "$STATE/stage-c_vm_${tag}_ip"
  grep -F "$mac,$ip" "/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts" >/dev/null \
    && echo "vm_${tag}_reservation=present" || echo "vm_${tag}_reservation=MISSING"
done

echo "--- live policy change with before/after connectivity ---"
VM_B_IP="$(cat "$STATE/stage-c_vm_b_ip")"
ping_guest() { ping -c 3 -W 1 -I 10.200.0.1 "$VM_B_IP" >/dev/null 2>&1; }
nft_icmp() { nft list table inet "chv-${NET_ID}" 2>/dev/null | grep -Eq '(l4proto|protocol) icmp accept'; }
echo "before_policy_ping_ok=$(ping_guest && echo yes || echo no) before_nft_icmp=$(nft_icmp && echo present || echo absent)"
ALLOW='{"network_id":"'"$NET_ID"'","firewall_rules":[{"direction":"inbound","protocol":"icmp","action":"accept"},{"direction":"outbound","protocol":"icmp","action":"accept"}]}'
DENY='{"network_id":"'"$NET_ID"'","firewall_rules":[]}'
echo "allow_update=$(api POST /v1/networks/update "$ALLOW")"
for i in $(seq 1 60); do nft_icmp && { echo "allow_applied_after=${i}s"; break; }; sleep 1; done
echo "after_allow_nft_icmp=$(nft_icmp && echo present || echo absent)"
echo "after_allow_ping_ok=$(ping_guest && echo yes || echo no)"
echo "deny_update=$(api POST /v1/networks/update "$DENY")"
for i in $(seq 1 60); do nft_icmp || { echo "deny_applied_after=${i}s"; break; }; sleep 1; done
echo "after_deny_nft_icmp=$(nft_icmp && echo present || echo absent)"
echo "after_deny_ping_ok=$(ping_guest && echo yes || echo no)"
echo "restore_update=$(api POST /v1/networks/update "$ALLOW")"
for i in $(seq 1 60); do nft_icmp && { echo "restore_applied_after=${i}s"; break; }; sleep 1; done
echo "after_restore_ping_ok=$(ping_guest && echo yes || echo no)"
[ "$(ping_guest && echo yes || echo no)" = "yes" ] || fail "connectivity not restored after policy change"
nft list table inet "chv-${NET_ID}" > "$DAY2/nft-policy-final.txt" 2>/dev/null || true

echo "--- standalone volume create (local class) ---"
VOL_RESP="$(api POST /v1/volumes/create "$(jq -nc --arg n field-week1-data --arg node "$NODE_ID" '{display_name:$n,node_id:$node,capacity_bytes:2147483648,storage_class:"local"}')")"
echo "$VOL_RESP" > "$DAY2/create-volume.json"
VOL_ID="$(printf '%s' "$VOL_RESP" | jq -r '.volume_id // empty')"
[ -n "$VOL_ID" ] || { echo "volume response=$VOL_RESP"; fail "volume create failed"; }
echo "volume_id=$VOL_ID"
echo "$VOL_ID" > "$STATE/stage-c_vol_id"
VOL_IMG="/var/lib/chv/storage/localdisk/$VOL_ID.img"
st="$(api POST /v1/volumes/get "$(jq -nc --arg id "$VOL_ID" '{volume_id:$id}')" | jq -r '.summary.status // empty')"
echo "volume_status=$st"
for i in $(seq 1 15); do
  [ -f "$VOL_IMG" ] && { echo "volume_image_created_after=${i}s"; break; }
  sleep 1
done
[ -f "$VOL_IMG" ] && echo "volume_image=$VOL_IMG bytes=$(stat -c %s "$VOL_IMG")" || echo "volume_image=absent (not yet opened)"

echo "--- probe VM C: attach the data volume before first start ---"
UD_C=$'#cloud-config\nhostname: field-vol-probe\nruncmd:\n  - [ bash, -c, "for i in $(seq 1 90); do [ -b /dev/vdb ] && break; sleep 2; done; if [ ! -b /dev/vdb ]; then echo VOL_ABSENT_OK > /dev/console; exit 0; fi; if blkid /dev/vdb >/dev/null 2>&1; then mkdir -p /mnt/chv; mount /dev/vdb /mnt/chv; if [ -f /mnt/chv/marker ]; then echo VOL_PERSIST_OK > /dev/console; else echo VOL_EMPTY_OK > /dev/console; fi; else mkfs.ext4 -F /dev/vdb >/dev/null; mkdir -p /mnt/chv; mount /dev/vdb /mnt/chv; echo chv-vol-marker > /mnt/chv/marker; sync; echo VOL_USE_OK > /dev/console; fi; umount /mnt/chv" ]\n'
VM_C="$(create_vm field-vol-probe 512 "$UD_C")" || fail "VM C"
echo "$VM_C" > "$STATE/stage-c_vm_c"
echo "attach_c=$(api POST /v1/volumes/mutate "$(jq -nc --arg v "$VOL_ID" --arg vm "$VM_C" '{volume_id:$v,action:"attach",vm_id:$vm}')")"
for i in $(seq 1 60); do
  att="$(api POST /v1/volumes/get "$(jq -nc --arg id "$VOL_ID" '{volume_id:$id}')" | jq -r '.summary.attached_vm_id // empty')"
  [ "$att" = "$VM_C" ] && { echo "volume_attached_after=${i}s"; break; }
  sleep 1
done
echo "volume_attached_vm=${att:-unknown}"
[ "${att:-}" = "$VM_C" ] || fail "attach did not persist"

echo "start_c=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_C" '{vm_id:$id,action:"start"}')")"
wait_power "$VM_C" Running 90 || fail "VM C not Running"
wait_console "$VM_C" 'VOL_USE_OK' 240 || fail "guest did not write the volume marker"
grep -q 'VOL_USE_OK' "/var/lib/chv/agent/vms/$VM_C/console.log" && echo "guest_volume_write=ok"

echo "--- stop C, detach, verify the LV/file from the host ---"
echo "stop_c=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_C" '{vm_id:$id,action:"stop"}')")"
wait_power "$VM_C" Stopped 90 || fail "VM C did not stop"
echo "detach_c=$(api POST /v1/volumes/mutate "$(jq -nc --arg v "$VOL_ID" --arg vm "$VM_C" '{volume_id:$v,action:"detach",vm_id:$vm}')")"
for i in $(seq 1 60); do
  att="$(api POST /v1/volumes/get "$(jq -nc --arg id "$VOL_ID" '{volume_id:$id}')" | jq -r '.attached_vm_id // empty')"
  [ -z "$att" ] && { echo "volume_detached_after=${i}s"; break; }
  sleep 1
done
echo "volume_attached_vm_after_detach=${att:-none}"
[ -f "$VOL_IMG" ] || fail "volume image missing after use"
mkdir -p /tmp/opencode/volcheck
if mount -o ro,loop "$VOL_IMG" /tmp/opencode/volcheck 2>"$DAY2/mount.err"; then
  echo "host_volume_mount=ok"
  if [ -f /tmp/opencode/volcheck/marker ]; then
    echo "host_marker=$(cat /tmp/opencode/volcheck/marker)"
  else
    echo "host_marker=MISSING"
  fi
  umount /tmp/opencode/volcheck
else
  echo "host_volume_mount=failed $(cat "$DAY2/mount.err")"
fi

echo "--- re-attach, start C, verify data persisted ---"
echo "reattach_c=$(api POST /v1/volumes/mutate "$(jq -nc --arg v "$VOL_ID" --arg vm "$VM_C" '{volume_id:$v,action:"attach",vm_id:$vm}')")"
for i in $(seq 1 60); do
  att="$(api POST /v1/volumes/get "$(jq -nc --arg id "$VOL_ID" '{volume_id:$id}')" | jq -r '.attached_vm_id // empty')"
  [ "$att" = "$VM_C" ] && { echo "volume_reattached_after=${i}s"; break; }
  sleep 1
done
echo "start_c2=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_C" '{vm_id:$id,action:"start"}')")"
wait_power "$VM_C" Running 90 || fail "VM C did not restart"
wait_console "$VM_C" 'VOL_PERSIST_OK' 240 || fail "guest did not read the volume marker back"

echo "--- delete C, detach/delete the volume, check documented retention ---"
echo "stop_c2=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_C" '{vm_id:$id,action:"stop"}')")"
wait_power "$VM_C" Stopped 90 || fail "VM C did not stop for delete"
echo "detach_c2=$(api POST /v1/volumes/mutate "$(jq -nc --arg v "$VOL_ID" --arg vm "$VM_C" '{volume_id:$v,action:"detach",vm_id:$vm}')")"
sleep 2
echo "delete_c=$(api POST /v1/vms/delete "$(jq -nc --arg id "$VM_C" '{vm_id:$id}')")"
for i in $(seq 1 60); do
  st="$(vm_power "$VM_C")"
  [ -z "$st" ] || [ "$st" = "Deleted" ] && { echo "vm_c_gone_or_deleted_after=${i}s state=${st:-none}"; break; }
  sleep 1
done
echo "delete_volume=$(api POST /v1/volumes/delete "$(jq -nc --arg id "$VOL_ID" '{volume_id:$id}')")"
sleep 2
echo "volume_get_after_delete=$(api POST /v1/volumes/get "$(jq -nc --arg id "$VOL_ID" '{volume_id:$id}')" | jq -c '.summary|{status,attached_vm_id,health}' 2>/dev/null || echo removed)"

echo "--- post-batch state + leak scan ---"
api POST /v1/vms '{}' > "$DAY2/vms-after.json"
api POST /v1/volumes '{}' > "$DAY2/volumes-after.json"
api POST /v1/overview '{}' > "$DAY2/overview-after.json"
echo "vms_after=$(jq -c '[.items[]?|{name,power_state}]' "$DAY2/vms-after.json")"
echo "volumes_after=$(jq -c '[.items[]?|{name,status,attached_vm_id}]' "$DAY2/volumes-after.json")"
echo "overview_after=$(cat "$DAY2/overview-after.json")"
echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l) chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l) chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l) nft_tables=$(nft list tables 2>/dev/null | wc -l)"
echo "chv_processes:"; pgrep -a -f '^/usr/bin/(chv-|cloud-hypervisor)' | sed 's/ --.*//' | sort | uniq -c
echo "localdisk_files=$(find /var/lib/chv/storage/localdisk -maxdepth 1 -type f | wc -l)"
echo "failed_ops_24h=$(runuser -u chv -- sqlite3 "$DB" "select count(*) from operations where status='Failed' and requested_at > datetime('now','-1 day');")"
echo "error_lines_24h=$(journalctl -u chv-controlplane -u chv-agent -u chv-stord -u chv-nwd --since '24 hours ago' --no-pager | grep -cE ' ERROR | panic ' || true)"
echo "=== day 2 workload done — $(date -u +%FT%TZ) ==="

#!/usr/bin/env bash
# Stage C pre-window drill 4 (rc.10): published-package upgrade survival.
#
# Required order (field plan + the rc.1 defect record):
#   1. verify the published rc.10 .deb set and the published rc.1 tarball
#   2. erase the rc.10 tarball deployment
#   3. install the published rc.1 tree (NO_SEED, NO_BRIDGE)
#   4. restart the old control plane ONCE before any write we intend to survive
#      (rc.1's WAL-unlink defect loses acknowledged rows across that restart)
#   5. apply the disclosed rc.1 /dev/net/tun drop-in, then restart the four
#      units together (an agent-only restart breaks rc.1's supervisor probes)
#   6. identifiable writes: admin rotation, operator, image, network, VM, boot
#   7. upgrade with the published rc.10 .deb set only (signed SHA256SUMS)
#   8. restart all four units together, then verify survival
#
# No source build and no local patch: every artifact is a published asset.
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
SRC=/tmp/opencode/rc1-src/chv-0.4.0-rc.1-linux-amd64
RC1_TARBALL=/root/chv-field/downloads/rc.1/chv-0.4.0-rc.1-linux-amd64.tar.gz
DEBS=/root/chv-field/downloads/rc.10
LOG="$DRILL/04-rc10-upgrade-drill.log"
PRE="$DRILL/04-before-upgrade-snapshot.txt"
API=http://127.0.0.1:8080
JAR="$STATE/cookies.txt"
DB=/var/lib/chv/controlplane.db
VMS_DIR=/var/lib/chv/agent/vms
IMAGE_SHA=3264d65d686319120dea5277b7c32c5f0e56b17a5a6d5ea4e46c2223d3e19362

exec > >(tee "$LOG") 2>&1
echo "=== rc.1 -> rc.10 published-package upgrade drill — $(date -u +%FT%TZ) ==="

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
node_state() { sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;' 2>/dev/null || true; }
wait_node_ready() { # $1 = budget seconds, $2 = label
  local s=""
  for i in $(seq 1 "$1"); do
    s="$(node_state)"
    [ "$s" = "TenantReady" ] && { echo "${2}_node_state=TenantReady after ${i}s"; return 0; }
    sleep 1
  done
  echo "${2}_node_state=${s:-none}"
  return 1
}

echo "--- verify the published rc.10 .deb assets before touching the host ---"
( cd "$DEBS" && sha256sum -c <(grep '\.deb$' SHA256SUMS) ) || { echo "ABORT: rc.10 .deb digest mismatch"; exit 1; }
echo "rc10_debs_verified=$(grep -c '\.deb$' "$DEBS/SHA256SUMS")"

echo "--- verify the published rc.1 tarball and the extracted installer ---"
( cd "$(dirname "$RC1_TARBALL")" && sha256sum -c "$(basename "$RC1_TARBALL").sha256" ) \
  || { echo "ABORT: rc.1 tarball digest mismatch"; exit 1; }
echo "rc1_tarball_sha256=$(sha256sum "$RC1_TARBALL" | awk '{print $1}')"
echo "rc1_extracted_installer_sha256=$(sha256sum "$SRC/install.sh" | awk '{print $1}')"
[ "$(sha256sum "$SRC/install.sh" | awk '{print $1}')" = \
  "$(tar -xzOf "$RC1_TARBALL" chv-0.4.0-rc.1-linux-amd64/install.sh | sha256sum | awk '{print $1}')" ] \
  || { echo "ABORT: extracted rc.1 installer does not match the published tarball"; exit 1; }
echo "rc1_installer_matches_published_tarball=yes"

echo "--- stop and fully remove the current rc.10 tarball deployment ---"
for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
  systemctl stop "$svc" 2>/dev/null || true
  systemctl disable "$svc" 2>/dev/null || true
done
pkill -f '^/usr/bin/chv-(controlplane|agent|stord|nwd)' 2>/dev/null || true
pkill -f '^/usr/bin/cloud-hypervisor' 2>/dev/null || true
sleep 3
pgrep -af '^(/usr/bin/)?(chv-|cloud-hypervisor)' || echo "no CHV processes"

# The host is shared with libvirt; only remove CHV-shaped host state
# (br-<12 hex>, tap-<8 hex>, ns-<network id>). Docker's br-<12 hex> is not
# present on this host, and libvirt's virbr*/netns-<uuid> never match.
for l in $(ip -br link show 2>/dev/null | awk '$1 ~ /^(br-[0-9a-f]{12}|tap-[0-9a-f]{8})$/{print $1}'); do
  echo "removing leftover link $l"; ip link del "$l" 2>/dev/null || true
done
for n in $(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/{print $1}'); do
  echo "removing leftover netns $n"; ip netns del "$n" 2>/dev/null || true
done
echo "pre_install_gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
echo "pre_install_chv_links=$(ip -br link show | awk '$1 ~ /^(br-|tap-)/' | wc -l)"

rm -rf /var/lib/chv /etc/chv /var/log/chv /run/chv
rm -rf /etc/systemd/system/chv-agent.service.d
rm -f /etc/systemd/system/chv-controlplane.service /etc/systemd/system/chv-agent.service \
      /etc/systemd/system/chv-stord.service /etc/systemd/system/chv-nwd.service
systemctl daemon-reload
install -d -o chv -g chv -m 0755 /var/lib/chv/images
install -o chv -g chv -m 0644 /root/ubuntu-noble-amd64.img /var/lib/chv/images/ubuntu-noble-amd64.img
chown -R chv:chv /var/lib/chv
echo "pre_install_removed=yes"

echo "--- install the published rc.1 tree (NO_SEED, NO_BRIDGE) ---"
cd "$SRC" || { echo "ABORT: rc.1 release directory missing"; exit 1; }
INSTALL_CHV_NO_BRIDGE=1 INSTALL_CHV_NO_SEED=1 INSTALL_CHV_BASE_IMAGE_SHA256="$IMAGE_SHA" ./install.sh
rc=$?
echo "rc1_install_rc=$rc"
[ "$rc" -eq 0 ] || { echo "ABORT: rc.1 install failed"; exit 1; }
for b in chv-controlplane chv-agent chv-stord chv-nwd; do printf '%s: ' "$b"; "/usr/bin/$b" --version 2>&1 | head -1; done

echo "--- REQUIRED ORDER: restart the old control plane before any write ---"
systemctl restart chv-controlplane
for i in $(seq 1 60); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
curl -sf "$API/health" >/dev/null 2>&1 && echo "rc1_cp_health=ok" || { echo "ABORT: rc.1 CP unhealthy"; exit 1; }
echo "rc1_rows_after_restart users=$(sqlite3 "$DB" 'select count(*) from users;' 2>/dev/null) images=$(sqlite3 "$DB" 'select count(*) from images;' 2>/dev/null) networks=$(sqlite3 "$DB" 'select count(*) from networks;' 2>/dev/null) vms=$(sqlite3 "$DB" 'select count(*) from vms;' 2>/dev/null)"
echo "rc1_schema=$(sqlite3 "$DB" 'select max(version) from _sqlx_migrations;')"

echo "--- disclosed rc.1 tun allowance (rc.1's agent unit allows only /dev/kvm) ---"
install -d -m 0755 /etc/systemd/system/chv-agent.service.d
cat > /etc/systemd/system/chv-agent.service.d/10-field-tun.conf <<'EOF'
# Field-drill workaround: the rc.1 packaged agent unit only allows /dev/kvm.
# rc.10 ships DeviceAllow=/dev/net/tun rw. Removed with `systemctl revert
# chv-agent` at the rc.10 upgrade.
[Service]
DeviceAllow=/dev/net/tun rw
EOF
systemctl daemon-reload

echo "--- restart all four together (rc.1 defect workaround: not agent-only) ---"
systemctl restart chv-controlplane chv-agent chv-stord chv-nwd
echo "rc1_joint_restart_rc=$?"
for i in $(seq 1 90); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
curl -sf "$API/health" >/dev/null 2>&1 && echo "rc1_cp_health_after_joint=ok" || { echo "ABORT: rc.1 CP unhealthy"; exit 1; }
wait_node_ready 120 rc1 || { echo "ABORT: rc.1 node did not reach TenantReady"; journalctl -u chv-agent -n 40 --no-pager; exit 1; }

echo "--- write 1: rotate the bootstrap admin password ---"
BOOT_PW="$(cat /etc/chv/initial_admin_password)"
[ -n "$BOOT_PW" ] || { echo "ABORT: no bootstrap password"; exit 1; }
ADMIN_PW="$(openssl rand -hex 16)"
printf '{"current_password":%s,"new_password":%s}\n' \
  "$(jq -Rn --arg v "$BOOT_PW" '$v')" "$(jq -Rn --arg v "$ADMIN_PW" '$v')" > "$STATE/rc10-upgrade-cp.json"
chmod 600 "$STATE/rc10-upgrade-cp.json"
echo "bootstrap_login_http=$(login admin "$BOOT_PW")"; jq -c . "$STATE/login.json"
echo "change_password_http=$(curl -sS -b "$JAR" -c "$JAR" -o /dev/null -w '%{http_code}' -X POST "$API/v1/auth/change-password" -H 'content-type: application/json' -d "$(cat "$STATE/rc10-upgrade-cp.json")")"
rm -f "$STATE/rc10-upgrade-cp.json"
printf '%s\n' "$ADMIN_PW" > "$STATE/rc10_upgrade_admin_password"; chmod 600 "$STATE/rc10_upgrade_admin_password"
echo "relogin_http=$(login admin "$ADMIN_PW")"; jq -c . "$STATE/login.json"
[ "$(jq -r '.must_change_password' "$STATE/login.json")" = "false" ] || { echo "ABORT: rotation not effective"; exit 1; }

echo "--- write 2: operator account ---"
PROBE_PW="$(openssl rand -hex 12)"
printf '%s\n' "$PROBE_PW" > "$STATE/rc10_upgrade_probe_password"; chmod 600 "$STATE/rc10_upgrade_probe_password"
api POST /v1/users/create "$(jq -nc --arg p "$PROBE_PW" '{username:"field-rc10-probe",password:$p,role:"operator"}')"; echo
login admin "$ADMIN_PW" >/dev/null
echo "users=$(sqlite3 "$DB" "select group_concat(username||':'||role, ',') from users;")"
echo "probe_login_http=$(login field-rc10-probe "$PROBE_PW")"
login admin "$ADMIN_PW" >/dev/null

echo "--- write 3: base image (rc.1's install-time import row does not survive the boundary) ---"
IMAGE_ID="$(sqlite3 "$DB" 'select image_id from images limit 1;' 2>/dev/null || true)"
if [ -n "$IMAGE_ID" ]; then
  echo "image_row_survived_opaque_boundary=yes image_id=$IMAGE_ID"
else
  IMG_JSON="$(api POST /v1/images/import '{"name":"ubuntu-noble","source_url":"/var/lib/chv/images/ubuntu-noble-amd64.img","format":"raw","os":"ubuntu"}')"
  echo "$IMG_JSON"
  IMAGE_ID="$(printf '%s' "$IMG_JSON" | jq -r '.image_id // empty')"
fi
echo "image_id=$IMAGE_ID"
[ -n "$IMAGE_ID" ] || { echo "ABORT: image import failed"; exit 1; }

echo "--- write 4: default network ---"
NET_JSON="$(api POST /v1/networks/create '{"name":"default","cidr":"10.200.0.0/24","gateway":"10.200.0.1","dhcp_enabled":true,"ipam_mode":"internal","is_default":true}')"
echo "$NET_JSON"
NET_ID="$(printf '%s' "$NET_JSON" | jq -r '.network_id // empty')"
echo "network_id=$NET_ID"
[ -n "$NET_ID" ] || { echo "ABORT: network create failed"; exit 1; }

echo "--- write 5: VM that must survive the upgrade (also materializes the rc.1 network) ---"
VM_JSON="$(api POST /v1/vms/create "$(jq -nc --arg net "$NET_ID" --arg img "$IMAGE_ID" '{display_name:"field-rc10-upgrade-vm",cpu_count:2,memory_mb:1024,network_id:$net,volume_size_gb:10,image_ref:$img,cloud_init_userdata:"#cloud-config\nhostname: field-rc10-upgrade-vm\n"}')")"
echo "$VM_JSON"
VM_ID="$(printf '%s' "$VM_JSON" | jq -r '.vm_id // empty')"
echo "vm_id=$VM_ID"
[ -n "$VM_ID" ] || { echo "ABORT: VM create failed"; exit 1; }
printf '%s\n' "$VM_ID" > "$STATE/rc10_upgrade_vm_id"

echo "--- wait for nwd topology + the created VMM ---"
owner=""
pid=""
for i in $(seq 1 180); do
  owner="$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//')"
  if [ -s "$VMS_DIR/$VM_ID/ch.pid" ]; then
    pid="$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || true)"
    [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null || pid=""
  fi
  [ -n "$owner" ] && [ -n "$pid" ] && { echo "topology_and_vmm_after=${i}s"; break; }
  sleep 1
done
echo "gateway_owner=${owner:-none}"
echo "vmm_pid=${pid:-none}"
[ -n "$owner" ] || { echo "ABORT: nwd did not materialize 10.200.0.1"; journalctl -u chv-nwd -n 40 --no-pager; exit 1; }
[ -n "$pid" ] || { echo "ABORT: no live VMM"; journalctl -u chv-agent -n 40 --no-pager; exit 1; }
printf '%s\n' "$pid" > "$STATE/rc10_upgrade_vmm_pid"

echo "--- documented explicit start (rc.1 create only spawns the VMM) ---"
echo "start_response=$(api POST /v1/vms/mutate "$(jq -nc --arg id "$VM_ID" '{vm_id:$id,action:"start"}')")"
CONSOLE="$VMS_DIR/$VM_ID/console.log"
vmm_state=""
for i in $(seq 1 90); do
  vmm_state="$(/usr/local/bin/ch-remote --api-socket "$VMS_DIR/$VM_ID/vm.sock" info 2>/dev/null | jq -r '.state // empty' 2>/dev/null)"
  [ "$vmm_state" = "Running" ] && { echo "vmm_state=Running after ${i}s"; break; }
  sleep 1
done
echo "vmm_state=${vmm_state:-unknown}"
for i in $(seq 1 300); do
  if [ -f "$CONSOLE" ] && grep -q 'login:' "$CONSOLE" 2>/dev/null; then
    echo "console_login_prompt_after=${i}s console_bytes=$(stat -c %s "$CONSOLE")"; break
  fi
  sleep 1
done
echo "console_bytes=$(stat -c %s "$CONSOLE" 2>/dev/null || echo 0)"
echo "vm_power_state=$(api POST /v1/vms/get "$(jq -nc --arg id "$VM_ID" '{vm_id:$id}')" | jq -r '.summary.power_state // empty')"
echo "connectivity_icmp=$(ping -c 2 -W 1 -I 10.200.0.1 "$(awk '/addresses:/{getline; gsub(/^[ -]+/,""); sub(/\/.*/,""); print; exit}' "$VMS_DIR/$VM_ID/seed/network-config" 2>/dev/null)" >/dev/null 2>&1 && echo ok || echo no)"

echo "--- pre-upgrade persistence snapshot ---"
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "vm_id=$VM_ID"; echo "image_id=$IMAGE_ID"; echo "network_id=$NET_ID"; echo "vmm_pid=$pid"
  echo "console_bytes=$(stat -c %s "$CONSOLE" 2>/dev/null || echo 0)"
  echo "schema_version=$(sqlite3 "$DB" 'select max(version) from _sqlx_migrations;')"
  echo "node_id=$(sqlite3 "$DB" 'select node_id from nodes limit 1;' 2>/dev/null)"
  echo "node_row_version=$(sqlite3 "$DB" 'select agent_version from nodes limit 1;' 2>/dev/null)"
  echo "node_state=$(node_state)"
  echo "db_users=$(sqlite3 "$DB" 'select count(*) from users;')"
  echo "db_vms=$(sqlite3 "$DB" 'select count(*) from vms;')"
  echo "db_networks=$(sqlite3 "$DB" 'select count(*) from networks;')"
  echo "db_images=$(sqlite3 "$DB" 'select count(*) from images;')"
  echo "users=$(sqlite3 "$DB" "select group_concat(username||':'||role, ',') from users;")"
  echo "--- config hashes ---"; sha256sum /etc/chv/*.toml /etc/chv/encryption.env 2>/dev/null
  echo "--- cert hashes ---"; sha256sum /etc/chv/certs/* 2>/dev/null
  echo "--- gateway owner ---"; ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' || echo none
  echo "--- links ---"; ip -br link | grep -E 'br-|tap-' || echo none
  echo "--- dnsmasq ---"; pgrep -af 'dnsmasq.*chv' || echo none
  echo "--- vmm cmdline ---"; tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null; echo
} | tee "$PRE"

echo "--- upgrade: dpkg -i the published rc.10 package set ---"
export DEBIAN_FRONTEND=noninteractive
dpkg -i --force-confold "$DEBS"/chv-controlplane_0.4.0.rc.10_amd64.deb \
  "$DEBS"/chv-monitor-agent_0.4.0.rc.10_amd64.deb \
  "$DEBS"/chv-node_0.4.0.rc.10_amd64.deb \
  "$DEBS"/chvctl_0.4.0.rc.10_amd64.deb
echo "dpkg_rc=$?"
dpkg --configure -a; echo "configure_rc=$?"
dpkg-query -W -f='${Package} ${Version} ${Status}\n' chv-controlplane chv-node chv-monitor-agent chvctl
for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do printf '%s: ' "$b"; "/usr/bin/$b" --version 2>&1 | head -1; done

echo "--- unit-shadow remediation (the rc.1 installer wrote /etc shadows) ---"
for u in chv-controlplane chv-agent chv-stord chv-nwd; do systemctl revert "$u" >/dev/null 2>&1; echo "revert_${u}_rc=$?"; done
rm -rf /etc/systemd/system/chv-agent.service.d
systemctl daemon-reload
systemctl enable chv-controlplane chv-agent chv-stord chv-nwd 2>&1 | tail -4
systemctl show -p FragmentPath chv-controlplane chv-agent chv-stord chv-nwd | grep .
echo "--- packaged agent DeviceAllow ---"; systemctl show chv-agent -p DeviceAllow

echo "--- documented post-upgrade restart: all four together ---"
systemctl restart chv-controlplane chv-agent chv-stord chv-nwd
echo "restart_rc=$?"
for i in $(seq 1 90); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
curl -sf "$API/health" >/dev/null 2>&1 && echo "post_upgrade_cp_health=ok" || { echo "ABORT: CP unhealthy after upgrade"; journalctl -u chv-controlplane -n 60 --no-pager; exit 1; }
wait_node_ready 180 post_upgrade || echo "post_upgrade_node_state_not_ready"

echo "--- survival verification ---"
PRE_CONSOLE="$(awk -F= '/^console_bytes=/{print $2}' "$PRE")"
NOW_CONSOLE="$(stat -c %s "$CONSOLE" 2>/dev/null || echo 0)"
echo "admin_login_http=$(login admin "$(cat "$STATE/rc10_upgrade_admin_password")")"; jq -c . "$STATE/login.json"
echo "operator_login_http=$(login field-rc10-probe "$(cat "$STATE/rc10_upgrade_probe_password")")"; jq -c . "$STATE/login.json"
login admin "$(cat "$STATE/rc10_upgrade_admin_password")" >/dev/null
echo "node_id_unchanged=$([ "$(sqlite3 "$DB" 'select node_id from nodes limit 1;')" = "$(awk -F= '/^node_id=/{print $2}' "$PRE")" ] && echo yes || echo NO)"
echo "schema_version=$(sqlite3 "$DB" 'select max(version) from _sqlx_migrations;') pre_schema=$(awk -F= '/^schema_version=/{print $2}' "$PRE")"
echo "node_row_version=$(sqlite3 "$DB" 'select agent_version from nodes limit 1;')"
echo "node_state=$(node_state)"
for t in users vms networks images; do echo "db_$t=$(sqlite3 "$DB" "select count(*) from $t;")"; done
echo "users=$(sqlite3 "$DB" "select group_concat(username||':'||role, ',') from users;")"
echo "vm_power_state=$(api POST /v1/vms/get "$(jq -nc --arg id "$VM_ID" '{vm_id:$id}')" | jq -r '.summary.power_state // empty')"
echo "vmm_pid_before=$(awk -F= '/^vmm_pid=/{print $2}' "$PRE") vmm_pid_after=$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || echo none)"
echo "vmm_pid_unchanged=$([ "$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null)" = "$(awk -F= '/^vmm_pid=/{print $2}' "$PRE")" ] && echo yes || echo NO)"
echo "console_bytes_before=$PRE_CONSOLE console_bytes_after=$NOW_CONSOLE console_grew=$([ "$NOW_CONSOLE" -ge "${PRE_CONSOLE:-0}" ] && echo yes || echo NO)"
echo "console_login_present=$(grep -q 'login:' "$CONSOLE" 2>/dev/null && echo yes || echo no)"
echo "gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
ip -br link | grep -E 'br-|tap-' || echo "no chv links"
pgrep -af 'dnsmasq.*chv' | head -2 || echo "no chv dnsmasq"
LEASE="$(ls /run/chv/nwd/dnsmasq-*.leases 2>/dev/null | head -1)"
echo "leasefile=${LEASE:-none} writable=$([ -n "$LEASE" ] && [ -w "$LEASE" ] && echo yes || echo no)"
echo "cert_hashes_unchanged=$(diff <(awk '/--- cert hashes ---/{f=1;next} f&&/^---/{f=0} f' "$PRE" | grep -E 'certs/') <(sha256sum /etc/chv/certs/* 2>/dev/null | grep -E 'certs/') >/dev/null && echo yes || echo NO)"
echo "config_hashes_unchanged=$(diff <(awk '/--- config hashes ---/{f=1;next} f&&/^---/{f=0} f' "$PRE" | grep -E '\.toml|encryption.env') <(sha256sum /etc/chv/*.toml /etc/chv/encryption.env 2>/dev/null) >/dev/null && echo yes || echo NO)"

echo "--- post-upgrade policy update (the B9 contract on the upgraded control plane) ---"
UPDATE="$(jq -nc --arg net "$NET_ID" '{network_id:$net,firewall_rules:[{direction:"inbound",protocol:"icmp",action:"accept"},{direction:"outbound",protocol:"icmp",action:"accept"}]}')"
UPDATE_RESP="$(api POST /v1/networks/update "$UPDATE")"
echo "policy_update_response=$UPDATE_RESP"
POLICY_TABLE=""
policy_present=no
for i in $(seq 1 60); do
  POLICY_TABLE="$(nft list table inet "chv-${NET_ID}" 2>/dev/null)"
  if grep -Eq '(l4proto|protocol) icmp accept' <<<"$POLICY_TABLE"; then policy_present=yes; echo "policy_present_after=${i}s"; break; fi
  sleep 1
done
echo "policy_rule_present=$policy_present"
echo "policy_icmp_rule_lines=$(grep -cE '(l4proto|protocol) icmp accept' <<<"$POLICY_TABLE")"

echo "--- second restart (control plane only): schema and rows stay put ---"
systemctl restart chv-controlplane
for i in $(seq 1 60); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
echo "cp_health_after_second_restart=$(curl -sf "$API/health" >/dev/null 2>&1 && echo ok || echo FAIL)"
echo "schema_after_second_restart=$(sqlite3 "$DB" 'select max(version) from _sqlx_migrations;')"
echo "node_id_after_second_restart=$(sqlite3 "$DB" 'select node_id from nodes limit 1;')"
echo "db_vms_after_second_restart=$(sqlite3 "$DB" 'select count(*) from vms;')"
echo "vmm_pid_after_second_restart=$(cat "$VMS_DIR/$VM_ID/ch.pid" 2>/dev/null || echo none)"
echo "console_bytes_after_second_restart=$(stat -c %s "$CONSOLE" 2>/dev/null || echo 0)"

echo "--- point the drill state at the upgraded deployment ---"
printf '%s\n' "$NET_ID" > "$STATE/rc10_network_id"
printf '%s\n' "$VM_ID" > "$STATE/rc10_vm1_id"
rm -f "$STATE/rc10_admin_password" "$STATE/rc10_vm2_id"
printf '%s\n' "$ADMIN_PW" > "$STATE/rc10_admin_password"; chmod 600 "$STATE/rc10_admin_password"
echo "state_updated network_id=$NET_ID vm1_id=$VM_ID"
echo "STEP4_DONE"

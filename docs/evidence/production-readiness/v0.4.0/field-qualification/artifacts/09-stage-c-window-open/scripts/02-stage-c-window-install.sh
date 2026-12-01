#!/usr/bin/env bash
# Stage C window open — clean install from the published v0.4.0-rc.10 tarball
# (plan §6.2). This is the deployment the 21–30 day window runs on.
set -uo pipefail

OUT=/root/chv-field/artifacts/stage-c
STATE=/root/chv-field/state
DL=/root/chv-field/downloads/rc.10
SRC=/tmp/opencode/stage-c-src/chv-0.4.0-rc.10-linux-amd64
LOG="$OUT/02-stage-c-window-install.log"
API=http://127.0.0.1:8080
DB=/var/lib/chv/controlplane.db
IMAGE_SHA=3264d65d686319120dea5277b7c32c5f0e56b17a5a6d5ea4e46c2223d3e19362
WINDOW_OPEN="$(cat "$OUT/window-open-utc.txt" 2>/dev/null || date -u +%FT%TZ)"

mkdir -p "$OUT/scripts" "$OUT/logs"
exec > >(tee "$LOG") 2>&1
echo "=== Stage C window install — $WINDOW_OPEN ==="

echo "--- verify the published tarball sidecar and its signature ---"
cd "$DL" || exit 1
sha256sum -c chv-0.4.0-rc.10-linux-amd64.tar.gz.sha256 || { echo "ABORT: tarball digest mismatch"; exit 1; }
gpg --verify chv-0.4.0-rc.10-linux-amd64.tar.gz.sha256.sig chv-0.4.0-rc.10-linux-amd64.tar.gz.sha256 2>&1 | grep -E 'Good signature|using EDDSA' || { echo "ABORT: tarball sidecar signature invalid"; exit 1; }
sha256sum -c SHA256SUMS --ignore-missing 2>&1 | grep -c ': OK$' | sed 's/^/package_sha256_ok_count=/'
gpg --verify SHA256SUMS.sig SHA256SUMS 2>&1 | grep -E 'Good signature|using EDDSA' || true
mkdir -p /tmp/opencode/stage-c-src
rm -rf "$SRC"
tar -xzf chv-0.4.0-rc.10-linux-amd64.tar.gz -C /tmp/opencode/stage-c-src || exit 1
[ -x "$SRC/install.sh" ] || { echo "ABORT: installer missing"; exit 1; }
echo "installer_sha256=$(sha256sum "$SRC/install.sh" | awk '{print $1}')"
echo "installer_gate_marker=$(grep -c 'assert_single_gateway_owner "${gateway_ip}" 300' "$SRC/install.sh")"
echo "installer_wipe_nft_scan=$(grep -c 'chv_network_ids' "$SRC/install.sh")"

echo "--- pre-wipe CHV network residue (documented cleanup must remove it) ---"
echo "nft_tables_before_wipe:"; nft list tables 2>/dev/null
echo "chv_bridges_before_wipe=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l)"
echo "chv_taps_before_wipe=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l)"
echo "chv_netns_before_wipe=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l)"
echo "orphan_nft_note=table inet chv-2b8469abd3efcfd4ea38aaf6a00013a7 is the rc.1 source network from the 04 upgrade drill; the successor nwd never adopted it"

echo "--- stop the drill deployment ---"
for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
  systemctl stop "$svc" 2>/dev/null || true
  systemctl disable "$svc" 2>/dev/null || true
done
pkill -f '^/usr/bin/cloud-hypervisor' 2>/dev/null || true
sleep 2

echo "--- purge dpkg-owned CHV packages (none for a tarball install) ---"
export DEBIAN_FRONTEND=noninteractive
dpkg -P chv-controlplane chv-monitor-agent chv-node chvctl 2>&1 || true
dpkg --configure -a >/dev/null 2>&1 || true
dpkg-query -W -f='${Package} ${Version}\n' 'chv*' 2>&1 || true
rm -f /lib/systemd/system/chv-*.service /etc/systemd/system/chv-*.service
rm -rf /etc/systemd/system/chv-agent.service.d
systemctl daemon-reload

echo "--- published rc.10 tarball install: ./install.sh --wipe (seeding enabled) ---"
cd "$SRC" || exit 1
INSTALL_CHV_BASE_IMAGE_SHA256="$IMAGE_SHA" ./install.sh --wipe
rc=$?; echo "install_rc=$rc"
[ "$rc" -eq 0 ] || { echo "ABORT: install failed"; exit "$rc"; }

echo "--- installer gate + seed markers ---"
grep -E 'Default network created|Test VM created|Verified exactly one owner|Installation Complete' "$LOG" || true
echo "gate_verified_lines=$(grep -c 'Verified exactly one owner of the default gateway 10.200.0.1' "$LOG" || true)"

echo "--- API + node readiness ---"
for i in $(seq 1 120); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
curl -sf "$API/health" >/dev/null 2>&1 && echo "cp_health=ok" || { echo "ABORT: CP unhealthy"; journalctl -u chv-controlplane -n 40 --no-pager; exit 1; }
state=""
for i in $(seq 1 180); do
  state="$(runuser -u chv -- sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;' 2>/dev/null || true)"
  [ "$state" = "TenantReady" ] && { echo "node_state=TenantReady after ${i}s"; break; }
  sleep 1
done
echo "node_state=${state:-none}"

echo "--- single gateway owner / topology ---"
echo "gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' || true
echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l)"
echo "chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l)"
echo "chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l)"
echo "--- nftables after wipe (orphan table must be gone) ---"
nft list tables 2>/dev/null
echo "nft_table_count=$(nft list tables 2>/dev/null | wc -l)"

NET_ID="$(runuser -u chv -- sqlite3 "$DB" "select network_id from networks limit 1;")"
echo "network_id=$NET_ID"
printf '%s\n' "$NET_ID" > "$STATE/stage-c_network_id"

echo "--- dev-vm-1 (installer-created) ---"
VM1_ID="$(runuser -u chv -- sqlite3 "$DB" "select vm_id from vms where display_name='dev-vm-1' limit 1;" 2>/dev/null || true)"
[ -n "$VM1_ID" ] || VM1_ID="$(runuser -u chv -- sqlite3 "$DB" "select vm_id from vms limit 1;")"
echo "dev_vm_id=$VM1_ID"
printf '%s\n' "$VM1_ID" > "$STATE/stage-c_vm1_id"
for i in $(seq 1 300); do
  pid="$(cat "/var/lib/chv/agent/vms/$VM1_ID/ch.pid" 2>/dev/null || true)"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && { echo "dev_vm_vmm_pid=$pid after ${i}s"; break; }
  sleep 1
done

echo "--- first login: rotate the bootstrap password (identifiable write) ---"
login() {
  rm -f "$STATE/cookies.txt"
  curl -sS -c "$STATE/cookies.txt" -o "$STATE/login.json" -w '%{http_code}' \
    -X POST "$API/v1/auth/login" -H 'content-type: application/json' \
    -d "$(jq -nc --arg u "$1" --arg p "$2" '{username:$u,password:$p}')"
}
BOOT_PW="$(cat /etc/chv/initial_admin_password)"
echo "bootstrap_login_http=$(login admin "$BOOT_PW")"
jq -c '{must_change_password}' "$STATE/login.json" 2>/dev/null || true
ADMIN_PW="$BOOT_PW"
if [ "$(jq -r '.must_change_password // false' "$STATE/login.json" 2>/dev/null)" = "true" ]; then
  NEW_PW="StageCfield!$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 20)"
  echo "change_password_http=$(curl -sS -b "$STATE/cookies.txt" -c "$STATE/cookies.txt" \
    -o "$STATE/stage-c_change_password.json" -w '%{http_code}' \
    -X POST "$API/v1/auth/change-password" -H 'content-type: application/json' \
    -d "$(jq -nc --arg c "$BOOT_PW" --arg n "$NEW_PW" '{current_password:$c,new_password:$n}')")"
  printf '%s\n' "$NEW_PW" > "$STATE/stage-c_admin_password"
  chmod 600 "$STATE/stage-c_admin_password"
  echo "relogin_http=$(login admin "$NEW_PW")"
  jq -c '{must_change_password,role}' "$STATE/login.json" 2>/dev/null || true
  ADMIN_PW="$NEW_PW"
fi

echo "--- documented explicit start for dev-vm-1 ---"
START_RESP="$(curl -sS -b "$STATE/cookies.txt" -c "$STATE/cookies.txt" -X POST "$API/v1/vms/mutate" \
  -H 'content-type: application/json' -d "{\"vm_id\":\"$VM1_ID\",\"action\":\"start\"}")"
echo "start_response=$START_RESP"
for i in $(seq 1 60); do
  pstate="$(curl -sS -b "$STATE/cookies.txt" -c "$STATE/cookies.txt" -X POST "$API/v1/vms/get" \
    -H 'content-type: application/json' -d "{\"vm_id\":\"$VM1_ID\"}" \
    | jq -r '.summary.power_state // empty' 2>/dev/null)"
  [ "$pstate" = "Running" ] && { echo "bff_power_state=Running after ${i}s"; break; }
  sleep 1
done
echo "bff_power_state=${pstate:-unknown}"

echo "--- guest network identity + serial login prompt ---"
CONSOLE="/var/lib/chv/agent/vms/$VM1_ID/console.log"
for i in $(seq 1 300); do
  if [ -f "$CONSOLE" ] && grep -q 'login:' "$CONSOLE" 2>/dev/null; then
    echo "console_login_prompt_after=${i}s bytes=$(wc -c < "$CONSOLE")"; break
  fi
  sleep 1
done
GUEST_IP="$(grep -a 'ci-info:' "$CONSOLE" 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$4); print $4; exit}')"
GUEST_MAC="$(grep -a 'ci-info:' "$CONSOLE" 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$7); print $7; exit}')"
echo "guest_ip_from_console=${GUEST_IP:-none}"
echo "guest_mac_from_console=${GUEST_MAC:-none}"
echo "--- seed network-config (static IPAM assignment) ---"
cat "/var/lib/chv/agent/vms/$VM1_ID/seed/network-config" 2>/dev/null || echo "no network-config"
HOSTS="/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts"
echo "--- persisted MAC->IP reservation ---"
ls -l "$HOSTS" 2>/dev/null && cat "$HOSTS" 2>/dev/null || echo "no reservation file"
LEASE="$(ls /run/chv/nwd/dnsmasq-*.leases 2>/dev/null | head -1)"
echo "dnsmasq_leasefile=${LEASE:-none} bytes=$([ -n "$LEASE" ] && stat -c %s "$LEASE" 2>/dev/null || echo 0)"

echo "--- immutable artifact identity on the host ---"
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "node_id=$(runuser -u chv -- sqlite3 "$DB" 'select node_id from nodes limit 1;')"
  echo "node_row_version=$(runuser -u chv -- sqlite3 "$DB" 'select agent_version from nodes limit 1;')"
  echo "node_state=$(runuser -u chv -- sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;')"
  echo "schema_version=$(runuser -u chv -- sqlite3 "$DB" 'select max(version) from _sqlx_migrations;')"
  echo "users=$(runuser -u chv -- sqlite3 "$DB" "select group_concat(username||':'||role, ',') from users;")"
  echo "network_rows=$(runuser -u chv -- sqlite3 "$DB" "select group_concat(network_id||'|'||desired_status, ',') from network_desired_state;")"
  echo "--- versions ---"; for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do printf '%s: ' "$b"; "/usr/bin/$b" --version 2>&1 | head -1; done
  echo "cloud_hypervisor=$(/usr/bin/cloud-hypervisor --version 2>&1 | head -1)"
  echo "cloud_hypervisor_sha256=$(sha256sum /usr/bin/cloud-hypervisor | awk '{print $1}')"
  echo "firmware_sha256=$(sha256sum /var/lib/chv/hypervisor-fw 2>/dev/null | awk '{print $1}')"
  echo "base_image_sha256=$(sha256sum /var/lib/chv/images/*.img 2>/dev/null | awk '{print $1}')"
  echo "--- packages (tarball install: none expected) ---"; dpkg-query -W -f='${Package} ${Version}\n' 'chv*' 2>&1 || true
  echo "--- agent sandbox ---"; systemctl show chv-agent -p DeviceAllow
} | tee "$OUT/deployment-identity-day1.txt"

echo "--- baseline resource snapshot (plan §6.1/§6.6, window day 1) ---"
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "--- units: state, restarts, memory, cpu ---"
  for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
    systemctl show "$svc" -p ActiveState -p SubState -p NRestarts -p MemoryCurrent -p CPUUsageNSec | paste -sd' ' -
  done
  echo "--- open fds ---"
  for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
    pid="$(systemctl show "$svc" -p MainPID --value)"
    printf '%s pid=%s fds=%s\n' "$svc" "$pid" "$(ls "/proc/$pid/fd" 2>/dev/null | wc -l)"
  done
  echo "--- db ---"
  ls -l "$DB" "$DB-wal" "$DB-shm" 2>/dev/null
  runuser -u chv -- sqlite3 "$DB" "select 'vms',count(*) from vms union all select 'volumes',count(*) from volumes union all select 'networks',count(*) from networks union all select 'users',count(*) from users;"
  echo "agent_attachments=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db 'select count(*) from attachments;')"
  echo "agent_operations=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db 'select count(*) from operations;')"
  echo "--- processes ---"
  pgrep -af '^/usr/bin/(chv-|cloud-hypervisor)' || echo none
  echo "--- network objects ---"
  echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l)"
  echo "chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l)"
  echo "chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l)"
  ip -br link | awk '$1 ~ /^br-|^tap-/'
  echo "nft_table_count=$(nft list tables 2>/dev/null | wc -l)"
  nft list tables 2>/dev/null
  echo "nft_rule_count=$(nft list ruleset 2>/dev/null | grep -c '^\s*\(counter\|accept\|drop\|jump\)')"
  echo "--- disk ---"
  df -B1 /var/lib/chv | tail -1
  du -sb /var/lib/chv 2>/dev/null
} | tee "$OUT/deployment-baseline-day1.txt"

echo "WINDOW_INSTALL_DONE"

#!/usr/bin/env bash
# Stage C pre-window drill on the published v0.4.0-rc.10 artifacts.
#
# Step 1: remove the previous (local-tarball) deployment and perform the
# documented clean install from the published rc.10 tarball with seeding
# ENABLED (the default). This is the leg that disqualified rc.9: the installer
# must pass the single-owner gateway gate after its own dev-vm-1 attach.
set -uo pipefail

DRILL=/root/chv-field/artifacts/rc10-drills
STATE=/root/chv-field/state
SRC=/tmp/opencode/rc10-src/chv-0.4.0-rc.10-linux-amd64
LOG="$DRILL/01-rc10-clean-install.log"
API=http://127.0.0.1:8080
DB=/var/lib/chv/controlplane.db
IMAGE_SHA=3264d65d686319120dea5277b7c32c5f0e56b17a5a6d5ea4e46c2223d3e19362

mkdir -p "$DRILL/scripts"
exec > >(tee "$LOG") 2>&1
echo "=== rc.10 purge + clean seeding install (published tarball) — $(date -u +%FT%TZ) ==="

[ -x "$SRC/install.sh" ] || { echo "ABORT: published rc.10 tarball not extracted at $SRC"; exit 1; }
echo "installer_sha256=$(sha256sum "$SRC/install.sh" | awk '{print $1}')"
echo "installer_fix_marker=$(grep -c 'assert_single_gateway_owner "${gateway_ip}" 300' "$SRC/install.sh")"
echo "installer_seed_gate_marker=$(grep -c 'Failed to create the seeded default network' "$SRC/install.sh")"

echo "--- stop and remove the previous install's units ---"
for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
  systemctl stop "$svc" 2>/dev/null || true
  systemctl disable "$svc" 2>/dev/null || true
done
pkill -f '^/usr/bin/cloud-hypervisor' 2>/dev/null || true
sleep 2

echo "--- purge any dpkg-owned CHV packages ---"
export DEBIAN_FRONTEND=noninteractive
dpkg -P chv-controlplane chv-monitor-agent chv-node chvctl 2>&1 || true
dpkg --configure -a >/dev/null 2>&1 || true
echo "remaining_packages:"; dpkg-query -W -f='${Package} ${Version}\n' 'chv*' 2>&1 || true
rm -f /lib/systemd/system/chv-*.service /etc/systemd/system/chv-*.service
rm -rf /etc/systemd/system/chv-agent.service.d
# The rc.1-era tun drop-in must never be part of the rc.10 result.
ls -l /etc/systemd/system/chv-agent.service.d 2>/dev/null || echo "no agent drop-in"
systemctl daemon-reload

echo "--- residue before install (install.sh --wipe must own the rest) ---"
ip -br link | grep -E 'chvbr|br-|tap-' || echo "no chv links"
ip netns list 2>/dev/null | grep -E '^ns-|netns-' || echo "no chv netns"
pgrep -af '^/usr/bin/(chv-|cloud-hypervisor)' || echo "no chv processes"
echo "nft_tables_before=$(nft list tables 2>/dev/null | wc -l)"

echo "--- published rc.10 tarball install: ./install.sh --wipe (seeding enabled) ---"
cd "$SRC" || exit 1
INSTALL_CHV_BASE_IMAGE_SHA256="$IMAGE_SHA" ./install.sh --wipe
rc=$?; echo "install_rc=$rc"
[ "$rc" -eq 0 ] || { echo "ABORT: install failed"; tail -40 "$LOG"; exit "$rc"; }

echo "--- installer gate + seed markers ---"
grep -E 'Default network created|Test VM created|Verified exactly one owner|Installation Complete' "$LOG" || true
gate_lines="$(grep -c 'Verified exactly one owner of the default gateway 10.200.0.1' "$LOG" || true)"
echo "gate_verified_lines=$gate_lines"

echo "--- API + node readiness ---"
for i in $(seq 1 120); do curl -sf "$API/health" >/dev/null 2>&1 && break; sleep 1; done
curl -sf "$API/health" >/dev/null 2>&1 && echo "cp_health=ok" || { echo "ABORT: CP unhealthy"; journalctl -u chv-controlplane -n 40 --no-pager; exit 1; }
state=""
for i in $(seq 1 180); do
  state="$(sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;' 2>/dev/null || true)"
  [ "$state" = "TenantReady" ] && { echo "node_state=TenantReady after ${i}s"; break; }
  sleep 1
done
echo "node_state=${state:-none}"

echo "--- single gateway owner / topology ---"
echo "gateway_owner_count=$(ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' | wc -l)"
ip -o -4 addr show | awk '$4 ~ /^10\.200\.0\.1\//' || true
ip -br link | grep -E 'br-|tap-' || true
ip -o route show | grep '10.200.0.0/24' || true

NET_ID="$(sqlite3 "$DB" "select network_id from networks limit 1;")"
echo "network_id=$NET_ID"
printf '%s\n' "$NET_ID" > "$STATE/rc10_network_id"

echo "--- dnsmasq + fixed lease file ---"
pgrep -af 'dnsmasq' | grep -v libvirt | grep -v pgrep || echo "no chv dnsmasq"
ls -l /run/chv/nwd/ 2>/dev/null || true
echo "leasefile_present=$(ls /run/chv/nwd/dnsmasq-*.leases 2>/dev/null | wc -l)"

echo "--- nwd directory modes ---"
stat -c '%a %U:%G %n' /run/chv/nwd /var/lib/chv/nwd /var/lib/chv/nwd/dhcp 2>/dev/null || true

echo "--- dev-vm-1 (created by the installer) ---"
VM1_ID="$(sqlite3 "$DB" "select vm_id from vms where display_name='dev-vm-1' limit 1;" 2>/dev/null || true)"
[ -n "$VM1_ID" ] || VM1_ID="$(sqlite3 "$DB" "select vm_id from vms limit 1;")"
echo "dev_vm_id=$VM1_ID"
printf '%s\n' "$VM1_ID" > "$STATE/rc10_vm1_id"
for i in $(seq 1 300); do
  pid="$(cat "/var/lib/chv/agent/vms/$VM1_ID/ch.pid" 2>/dev/null || true)"
  [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && { echo "dev_vm_vmm_pid=$pid after ${i}s"; break; }
  sleep 1
done
cat "/var/lib/chv/agent/vms/$VM1_ID/ch.pid" 2>/dev/null; echo

echo "--- documented explicit start for dev-vm-1 ---"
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
  # A fresh install ships a must_change_password admin (#660). Every mutation,
  # including vms/mutate, is refused until it is rotated, and the rotation
  # revokes the token, so change it and log in again.
  NEW_PW="Rc10field!$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 20)"
  echo "change_password_http=$(curl -sS -b "$STATE/cookies.txt" -c "$STATE/cookies.txt" \
    -o "$STATE/change_password.json" -w '%{http_code}' \
    -X POST "$API/v1/auth/change-password" -H 'content-type: application/json' \
    -d "$(jq -nc --arg c "$BOOT_PW" --arg n "$NEW_PW" '{current_password:$c,new_password:$n}')")"
  printf '%s\n' "$NEW_PW" > "$STATE/rc10_admin_password"
  chmod 600 "$STATE/rc10_admin_password"
  echo "relogin_http=$(login admin "$NEW_PW")"
  jq -c '{must_change_password,role}' "$STATE/login.json" 2>/dev/null || true
  ADMIN_PW="$NEW_PW"
fi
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
echo "vmm_pid_alive=$([ -n "${pid:-}" ] && kill -0 "$pid" 2>/dev/null && echo yes || echo no)"

echo "--- guest network identity + serial login prompt ---"
# The agent seeds the guest from IPAM with a static address and `dhcp4: false`
# (crates/chv-agent-runtime-ch/src/process.rs). The normal CHV guest path does
# not use DHCP, so the dnsmasq lease file legitimately stays empty; the network
# evidence is the guest-side address on the serial console plus the persisted
# MAC->IP reservation nwd keeps for dnsmasq.
CONSOLE="/var/lib/chv/agent/vms/$VM1_ID/console.log"
for i in $(seq 1 300); do
  if [ -f "$CONSOLE" ] && grep -q 'login:' "$CONSOLE" 2>/dev/null; then
    echo "console_login_prompt_after=${i}s bytes=$(wc -c < "$CONSOLE")"; break
  fi
  sleep 1
done
echo "console_bytes=$( [ -f "$CONSOLE" ] && wc -c < "$CONSOLE" || echo 0)"
GUEST_IP="$(grep -a 'ci-info:' "$CONSOLE" 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$4); print $4; exit}')"
GUEST_MAC="$(grep -a 'ci-info:' "$CONSOLE" 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$7); print $7; exit}')"
echo "guest_ip_from_console=${GUEST_IP:-none}"
echo "guest_mac_from_console=${GUEST_MAC:-none}"
echo "--- seed network-config (static IPAM assignment) ---"
cat "/var/lib/chv/agent/vms/$VM1_ID/seed/network-config" 2>/dev/null || echo "no network-config"
echo "--- persisted MAC->IP reservation ---"
HOSTS="/var/lib/chv/nwd/dhcp/dnsmasq-${NET_ID}.hosts"
ls -l "$HOSTS" 2>/dev/null && cat "$HOSTS" 2>/dev/null || echo "no reservation file"
LEASE="$(ls /run/chv/nwd/dnsmasq-*.leases 2>/dev/null | head -1)"
echo "dnsmasq_leasefile=${LEASE:-none} bytes=$([ -n "$LEASE" ] && stat -c %s "$LEASE" 2>/dev/null || echo 0)"
tail -c 800 "$CONSOLE" 2>/dev/null | sed 's/\r//g' || true

echo "--- identity, versions, units, residue ---"
{
  echo "time_utc=$(date -u +%FT%TZ)"
  echo "node_id=$(sqlite3 "$DB" 'select node_id from nodes limit 1;')"
  echo "node_row_version=$(sqlite3 "$DB" 'select agent_version from nodes limit 1;')"
  echo "node_state=$(sqlite3 "$DB" 'select observed_state from node_observed_state limit 1;')"
  for t in users vms networks images; do echo "db_$t=$(sqlite3 "$DB" "select count(*) from $t;")"; done
  echo "users=$(sqlite3 "$DB" "select group_concat(username||':'||role, ',') from users;")"
  echo "network_rows=$(sqlite3 "$DB" "select group_concat(network_id||'|'||desired_status, ',') from network_desired_state;")"
  echo "schema_version=$(sqlite3 "$DB" 'select max(version) from _sqlx_migrations;')"
  echo "--- units ---"; systemctl is-active chv-controlplane chv-agent chv-stord chv-nwd
  echo "--- fragment paths ---"; systemctl show -p FragmentPath chv-controlplane chv-agent chv-stord chv-nwd | grep .
  echo "--- agent DeviceAllow ---"; systemctl show chv-agent -p DeviceAllow
  echo "--- versions ---"; for b in chv-controlplane chv-agent chv-stord chv-nwd chvctl; do printf '%s: ' "$b"; "/usr/bin/$b" --version 2>&1 | head -1; done
  echo "--- packages (tarball install: none expected) ---"; dpkg-query -W -f='${Package} ${Version}\n' 'chv*' 2>&1 || true
  echo "nft_tables_after=$(nft list tables 2>/dev/null | wc -l)"; nft list tables 2>/dev/null
  echo "--- dhcp reservations file ---"; ls -l /var/lib/chv/nwd/dhcp/ 2>/dev/null || echo none
} | tee "$DRILL/01-clean-install-baseline.txt"

echo "STEP1_DONE"

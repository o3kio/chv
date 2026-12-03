#!/usr/bin/env bash
# Stage C window open on v0.4.0-rc.12 — pre-flight capture (plan §6.1) and
# final rc.11 pre-wipe snapshot. Published rc.12 artifacts only; no source build.
set -uo pipefail

OUT=/root/chv-field/artifacts/rc12-window
DL=/root/chv-field/downloads/rc.12
LOG="$OUT/01-rc12-preflight.log"
mkdir -p "$OUT/scripts" "$OUT/logs" "$OUT/prewipe-rc11"

exec > >(tee "$LOG") 2>&1

TAG=v0.4.0-rc.12
API=http://127.0.0.1:8080
DB=/var/lib/chv/controlplane.db

echo "=== Stage C pre-flight (rc.12) — $(date -u +%FT%TZ) ==="
echo "preflight_started_utc=$(date -u +%FT%TZ)"
echo "tag=$TAG"
echo "tag_object=$(git -C /root/git/chv rev-parse "$TAG")"
echo "tag_commit=$(git -C /root/git/chv rev-parse "$TAG^{commit}")"
echo "version_file=$(cat /root/git/chv/VERSION)"
echo "published_at=$(gh release view "$TAG" --json publishedAt -q .publishedAt)"

echo "--- published asset identity (downloads/rc.12) ---"
cd "$DL" || exit 1
sha256sum -c SHA256SUMS 2>&1 | grep -c ': OK$' | sed 's/^/package_sha256_ok_count=/'
sha256sum -c SHA256SUMS 2>&1 | grep -v ': OK$' || echo "all_listed_assets_ok"
sha256sum -c chv-0.4.0-rc.12-linux-amd64.tar.gz.sha256 2>&1 | sed 's/^/tarball_/'
gpg --verify SHA256SUMS.sig SHA256SUMS 2>&1 | grep -E 'Good signature|using EDDSA' | sed 's/^/sha256sums_/'
gpg --verify chv-0.4.0-rc.12-linux-amd64.tar.gz.sha256.sig chv-0.4.0-rc.12-linux-amd64.tar.gz.sha256 2>&1 | grep -E 'Good signature|using EDDSA' | sed 's/^/tarball_sidecar_/'
sha256sum chv-0.4.0-rc.12-linux-amd64.tar.gz SHA256SUMS SHA256SUMS.sig | sed 's/^/asset_/'
echo "attestation_file_bytes=$(stat -c %s attestation.json)"
echo "attestation_subject=$(jq -r '.attestations[0].bundle.dsseEnvelope.payload' attestation.json | base64 -d | jq -r '.subject[0].digest.sha256')"
echo "cosign_available=$(command -v cosign >/dev/null && echo yes || echo no)"

echo "--- extract the published tarball for identity checks (not executed here) ---"
SRC=/tmp/opencode/rc12-src/chv-0.4.0-rc.12-linux-amd64
mkdir -p /tmp/opencode/rc12-src
rm -rf "$SRC"
tar -xzf chv-0.4.0-rc.12-linux-amd64.tar.gz -C /tmp/opencode/rc12-src || { echo "ABORT: tarball extract failed"; exit 1; }
[ -x "$SRC/install.sh" ] || { echo "ABORT: installer missing"; exit 1; }
echo "installer_sha256=$(sha256sum "$SRC/install.sh" | awk '{print $1}')"

echo "--- host identity ---"
echo "hostname_raw=$(hostname)"
echo "machine_id_raw=$(cat /etc/machine-id)"
. /etc/os-release; echo "os=$PRETTY_NAME"; echo "kernel=$(uname -r)"
echo "architecture=$(uname -m)"
echo "cpu_model=$(awk -F: '/model name/{gsub(/^ +/,"",$2); print $2; exit}' /proc/cpuinfo)"
echo "cpu_count=$(nproc)"
echo "cpu_flags_virt=$(grep -m1 -oE '\b(vmx|svm)\b' /proc/cpuinfo | head -1)"
echo "kvm_device=$([ -e /dev/kvm ] && echo present || echo absent)"
echo "kvm_access=$([ -r /dev/kvm ] && [ -w /dev/kvm ] && echo rw || echo no)"
echo "memory_total=$(free -b | awk '/^Mem:/{print $2}')"
echo "swap_total=$(free -b | awk '/^Swap:/{print $2}')"
echo "--- disk layout ---"
lsblk -o NAME,SIZE,TYPE,FSTYPE,MOUNTPOINT
df -B1 / /var/lib/chv 2>/dev/null
echo "--- firmware / base image ---"
ls -l /root/CLOUDHV.fd 2>/dev/null && sha256sum /root/CLOUDHV.fd
echo "firmware_pin_in_installer=$(grep -m1 -oE 'FIRMWARE_SHA256="?[0-9a-f]{64}' "$SRC"/install.sh 2>/dev/null || true)"
ls -l /root/ubuntu-noble-amd64.img 2>/dev/null && sha256sum /root/ubuntu-noble-amd64.img

echo "--- network topology (pre-window) ---"
ip -br link | sed 's/[0-9a-f]\{2\}:[0-9a-f]\{2\}:[0-9a-f]\{2\}:[0-9a-f]\{2\}:[0-9a-f]\{2\}:[0-9a-f]\{2\}/<mac>/'
ip -o -4 addr show | awk '{print $2, $4}'
ip -o route show | head -20
echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l)"
echo "chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l)"
echo "chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l)"
echo "--- nftables ---"
nft list tables 2>/dev/null
echo "nft_table_count=$(nft list tables 2>/dev/null | wc -l)"
echo "--- co-resident libvirt (must not be touched) ---"
ip -br link | awk '$1 ~ /^virbr/ || $1 ~ /^netns-/'
pgrep -af 'dnsmasq' | grep -v chv | head -5
virsh list --all 2>/dev/null | head -10 || echo "no virsh"

echo "--- superseded rc.11 state being replaced ---"
{
  echo "captured_utc=$(date -u +%FT%TZ)"
  echo "installed_version=$(/usr/bin/chv-controlplane --version 2>&1 | head -1)"
  echo "--- vms ---"
  runuser -u chv -- sqlite3 -header -column "$DB" "select vm_id,display_name,desired_power_state from vms;" 2>/dev/null
  echo "--- desired state ---"
  runuser -u chv -- sqlite3 -header -column "$DB" "select vm_id,desired_power_state,desired_generation from vm_desired_state;" 2>/dev/null
  echo "--- observed state ---"
  runuser -u chv -- sqlite3 -header -column "$DB" "select vm_id,runtime_status,observed_generation from vm_observed_state;" 2>/dev/null
  echo "--- operations (last 20) ---"
  runuser -u chv -- sqlite3 -header -column "$DB" "select operation_id,verb,status,desired_generation,created_at,completed_at from operations order by created_at desc limit 20;" 2>/dev/null
  echo "--- failed ops 24h ---"
  runuser -u chv -- sqlite3 "$DB" "select count(*) from operations where status='Failed' and created_at >= strftime('%Y-%m-%dT%H:%M:%SZ','now','-1 day');" 2>/dev/null
  echo "--- monitoring db ---"
  ls -l /var/lib/chv/monitoring/ 2>/dev/null
  runuser -u chv -- sqlite3 /var/lib/chv/monitoring/monitoring.db "select count(*), min(sampled_at), max(sampled_at) from samples;" 2>/dev/null || echo "monitoring read skipped"
  echo "--- processes ---"
  pgrep -af '^/usr/bin/(chv-|cloud-hypervisor)' || echo none
  echo "--- units ---"
  for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
    systemctl show "$svc" -p Id -p ActiveState -p SubState -p NRestarts | paste -sd' ' -
  done
} | tee "$OUT/prewipe-rc11/final-state.txt"

echo "--- DB copy of the superseded rc.11 deployment ---"
runuser -u chv -- sqlite3 "$DB" ".backup '$OUT/prewipe-rc11/controlplane.db'" 2>/dev/null || sqlite3 "$DB" ".backup '$OUT/prewipe-rc11/controlplane.db'"
cp /var/lib/chv/agent/core.db "$OUT/prewipe-rc11/agent-core.db" 2>/dev/null || true
cp /var/lib/chv/monitoring/monitoring.db "$OUT/prewipe-rc11/monitoring.db" 2>/dev/null || true
sha256sum "$OUT"/prewipe-rc11/*.db 2>/dev/null
journalctl -u chv-controlplane -u chv-agent -u chv-stord -u chv-nwd --since '2026-12-02T00:00:00Z' --no-pager > "$OUT/prewipe-rc11/journal-2026-12-02.log" 2>/dev/null || true
cp /var/lib/chv/agent/vms/*/console.log "$OUT/prewipe-rc11/" 2>/dev/null || true
ls -l "$OUT/prewipe-rc11"

echo "PREFLIGHT_DONE"

#!/usr/bin/env bash
# Stage C window open — pre-flight capture (plan §6.1), before the delivery
# deployment is wiped. Published rc.10 artifacts only; no source build.
set -uo pipefail

OUT=/root/chv-field/artifacts/stage-c
DL=/root/chv-field/downloads/rc.10
LOG="$OUT/01-stage-c-preflight.log"
mkdir -p "$OUT/scripts" "$OUT/logs"

exec > >(tee "$LOG") 2>&1

TAG=v0.4.0-rc.10
echo "=== Stage C pre-flight — $(date -u +%FT%TZ) ==="
echo "window_open_utc=$(date -u +%FT%TZ)"
echo "planned_min_close_utc=$(date -u -d '+21 days' +%FT%TZ)"
echo "planned_max_close_utc=$(date -u -d '+30 days' +%FT%TZ)"
echo "tag=$TAG"
echo "tag_object=$(git -C /root/git/chv rev-parse "$TAG")"
echo "tag_commit=$(git -C /root/git/chv rev-parse "$TAG^{commit}")"
echo "version_file=$(cat /root/git/chv/VERSION)"

echo "--- published asset identity (downloads/rc.10) ---"
cd "$DL" || exit 1
sha256sum -c SHA256SUMS --ignore-missing 2>&1 | grep -c ': OK$' | sed 's/^/sha256_ok_count=/'
sha256sum -c SHA256SUMS --ignore-missing 2>&1 | grep -v ': OK$' || echo "all_listed_assets_ok"
gpg --verify SHA256SUMS.sig SHA256SUMS 2>&1 | grep -E 'Good signature|using EDDSA' || true
sha256sum chv-0.4.0-rc.10-linux-amd64.tar.gz SHA256SUMS SHA256SUMS.sig | sed 's/^/asset_/'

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
echo "--- firmware ---"
ls -l /root/CLOUDHV.fd 2>/dev/null && sha256sum /root/CLOUDHV.fd
echo "firmware_pin_in_installer=$(grep -m1 -oE 'FIRMWARE_SHA256="?[0-9a-f]{64}' /root/chv-field/downloads/rc.10/*/install.sh 2>/dev/null || true)"
echo "--- base image ---"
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

echo "--- pre-window deployment being replaced (drill-upgraded rc.10) ---"
DB=/var/lib/chv/controlplane.db
sqlite3 "$DB" "select vm_id,display_name from vms;" 2>/dev/null
echo "--- vmm processes ---"
pgrep -af '^/usr/bin/cloud-hypervisor' || echo none
echo "--- installed version banners ---"
for b in chv-controlplane chv-agent chv-stord chv-nwd; do printf '%s: ' "$b"; /usr/bin/$b --version 2>&1 | head -1; done
echo "--- stord/network state ---"
sqlite3 "$DB" "select network_id,desired_status from network_desired_state;" 2>/dev/null
ls -l /var/lib/chv/nwd/dhcp/ 2>/dev/null || true
cat /var/lib/chv/nwd/dhcp/dnsmasq-*.hosts 2>/dev/null || true
echo "--- DB size ---"
ls -l "$DB" "$DB-wal" "$DB-shm" 2>/dev/null

echo "PREFLIGHT_DONE"

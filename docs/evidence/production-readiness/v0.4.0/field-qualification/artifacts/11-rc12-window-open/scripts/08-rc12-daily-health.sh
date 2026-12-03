#!/usr/bin/env bash
# Stage C on rc.12 daily health capture (plan §6.7). Appends one block per
# run to /root/chv-field/artifacts/rc12-window/daily-<UTC date>.txt.
# Read-only: it never mutates VM, network, or service state.
set -uo pipefail

OUT=/root/chv-field/artifacts/rc12-window
STATE=/root/chv-field/state-rc12
API=http://127.0.0.1:8080
DB=/var/lib/chv/controlplane.db
OPEN="$(cat "$OUT/window-open-utc.txt" 2>/dev/null || echo unknown)"
# Calendar-day index of the window: day 1 is the window-open date, day N is
# the Nth UTC calendar date at/after it. The overhead is that an elapsed-24h
# index would label the second calendar date as day 1 before the open
# time-of-day, as found in the rc.10 capture.
DAY="?"
if [ -n "$OPEN" ] && [ "$OPEN" != "unknown" ]; then
  DAY="$(( ( $(date -u -d "$(date -u +%F)" +%s) - $(date -u -d "${OPEN%%T*}" +%s) ) / 86400 + 1 ))"
fi
mkdir -p "$OUT"
LOG="$OUT/daily-$(date -u +%F).txt"

{
  echo "===== rc.12 daily check $(date -u +%FT%TZ) day=${DAY} window_open=${OPEN} ====="
  echo "--- units ---"
  for svc in chv-controlplane chv-agent chv-stord chv-nwd; do
    systemctl show "$svc" -p ActiveState -p SubState -p NRestarts -p MemoryCurrent | paste -sd' ' -
  done
  echo "--- node ---"
  runuser -u chv -- sqlite3 "$DB" "select 'node_state='||observed_state from node_observed_state; select 'node_version='||agent_version from nodes;" 2>/dev/null
  echo "--- vms (db) ---"
  runuser -u chv -- sqlite3 "$DB" "select vm_id,display_name from vms;" 2>/dev/null
  runuser -u chv -- sqlite3 "$DB" "select d.vm_id,coalesce(d.desired_status,'-'),d.desired_power_state,coalesce(o.runtime_status,'-') from vm_desired_state d left join vm_observed_state o using(vm_id);" 2>/dev/null
  echo "--- volumes/attachments ---"
  runuser -u chv -- sqlite3 "$DB" "select 'volumes='||count(*) from volumes;"
  echo "agent_attachments=$(runuser -u chv -- sqlite3 /var/lib/chv/agent/core.db 'select count(*) from attachments;' 2>/dev/null)"
  echo "stord_sessions=$(runuser -u chv -- sqlite3 /var/lib/chv/storage/localdisk/stord.db 'select count(*) from sessions;' 2>/dev/null)"
  echo "--- operations (last 24h) ---"
  runuser -u chv -- sqlite3 "$DB" "select 'failed_ops_24h='||count(*) from operations where status='Failed' and requested_at >= datetime('now','-1 day');" 2>/dev/null
  runuser -u chv -- sqlite3 "$DB" "select 'superseded_ops_24h='||count(*) from operations where status='Stale' and requested_at >= datetime('now','-1 day');" 2>/dev/null
  runuser -u chv -- sqlite3 "$DB" "select operation_id,operation_type,status,error_code from operations where status in ('Accepted','Running','RetryPending') order by requested_at limit 5;" 2>/dev/null
  echo "--- network state ---"
  runuser -u chv -- sqlite3 "$DB" "select 'network='||network_id||' desired='||coalesce(desired_status,'-') from network_desired_state;" 2>/dev/null
  echo "network_observed_rows=$(runuser -u chv -- sqlite3 "$DB" 'select count(*) from network_observed_state;' 2>/dev/null)"
  echo "--- api (supported tools) ---"
  PW="$(cat "$STATE/admin_password" 2>/dev/null || true)"
  if [ -n "$PW" ]; then
    rm -f "$STATE/daily-cookies.txt"
    code="$(curl -sS -c "$STATE/daily-cookies.txt" -o /dev/null -w '%{http_code}' -X POST "$API/v1/auth/login" -H 'content-type: application/json' -d "$(jq -nc --arg p "$PW" '{username:"admin",password:$p}')")"
    echo "api_login_http=$code"
    if [ "$code" = 200 ]; then
      curl -sS -b "$STATE/daily-cookies.txt" -X POST "$API/v1/overview" -H 'content-type: application/json' -d '{}' \
        | jq -c '{nodes_total,nodes_healthy,networks_total,networks_healthy,clusters_total,alerts:(.alerts|length),active_tasks}' 2>/dev/null
      curl -sS -b "$STATE/daily-cookies.txt" -X POST "$API/v1/vms" -H 'content-type: application/json' -d '{}' \
        | jq -c '[.items[]|{name,power_state,health}]' 2>/dev/null
    fi
  fi
  echo "--- processes ---"
  pgrep -af '^/usr/bin/(chv-|cloud-hypervisor)' || echo none
  echo "--- network objects ---"
  echo "chv_bridges=$(ip -br link | awk '$1 ~ /^br-[0-9a-f]{12}$/' | wc -l) chv_taps=$(ip -br link | awk '$1 ~ /^tap-[0-9a-f]{8}$/' | wc -l) chv_netns=$(ip netns list 2>/dev/null | awk '$1 ~ /^ns-[0-9a-f]{32}$/' | wc -l) nft_tables=$(nft list tables 2>/dev/null | wc -l)"
  echo "--- disk/inode ---"
  df -B1 / | tail -1
  df -i / | tail -1
  du -sb /var/lib/chv 2>/dev/null
  echo "--- db/wal ---"
  ls -l "$DB" "$DB-wal" 2>/dev/null | awk '{print $5, $9}'
  echo "--- chv unit errors since 24h ago ---"
  journalctl -u chv-controlplane -u chv-agent -u chv-stord -u chv-nwd --since '24 hours ago' --no-pager 2>/dev/null | grep -cE ' ERROR | panic' | sed 's/^/error_lines_24h=/'
  journalctl -u chv-controlplane -u chv-agent -u chv-stord -u chv-nwd --since '24 hours ago' --no-pager 2>/dev/null | grep -E ' ERROR | panic' | tail -5
  echo "===== end ====="
  echo
} >> "$LOG"

echo "appended to $LOG"

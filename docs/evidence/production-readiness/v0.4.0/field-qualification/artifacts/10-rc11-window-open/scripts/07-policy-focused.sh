#!/usr/bin/env bash
set -uo pipefail
OUT=/root/chv-field/artifacts/rc11-window; D="$OUT/07-rc11-workload"; mkdir -p "$D"
API=http://127.0.0.1:8080; JAR=/root/chv-field/state-rc11/cookies.txt
NET=$(cat /root/chv-field/state-rc11/network_id); VM_A=$(cat /root/chv-field/state-rc11/vm_a)
IP_A=$(grep -a 'ci-info:' /var/lib/chv/agent/vms/$VM_A/console.log 2>/dev/null | awk -F'|' '$2 ~ /ens|eth/ && $4 ~ /10\.200\./ {gsub(/ /,"",$4); print $4; exit}')
nft_icmp(){ nft list table inet "chv-$NET" 2>/dev/null | grep -Ec '(l4proto|protocol) icmp accept'; }
ping_guest(){ [ -n "$IP_A" ] && ping -c 3 -W 1 -I 10.200.0.1 "$IP_A" >/dev/null 2>&1; }
ALLOW='{"network_id":"'"$NET"'","firewall_rules":[{"direction":"inbound","protocol":"icmp","action":"accept"},{"direction":"outbound","protocol":"icmp","action":"accept"}]}'
DENY='{"network_id":"'"$NET"'","firewall_rules":[]}'
{
echo "policy_focus_started_utc=$(date -u +%FT%TZ) vm_a=$VM_A ip_a=$IP_A"
echo "baseline_nft_icmp=$(nft_icmp) baseline_ping=$(ping_guest && echo yes || echo no)"
echo "allow_update=$(curl -sS -b "$JAR" -c "$JAR" -X POST "$API/v1/networks/update" -H 'content-type: application/json' -d "$ALLOW")"
for i in $(seq 1 60); do [ "$(nft_icmp)" -gt 0 ] && { echo "allow_applied_s=$i"; break; }; sleep 1; done
echo "allow_nft_icmp=$(nft_icmp) allow_ping=$(ping_guest && echo yes || echo no)"
echo "deny_update=$(curl -sS -b "$JAR" -c "$JAR" -X POST "$API/v1/networks/update" -H 'content-type: application/json' -d "$DENY")"
for i in $(seq 1 60); do [ "$(nft_icmp)" -eq 0 ] && { echo "deny_applied_s=$i"; break; }; sleep 1; done
echo "deny_nft_icmp=$(nft_icmp) deny_ping=$(ping_guest && echo yes || echo no)"
echo "restore_update=$(curl -sS -b "$JAR" -c "$JAR" -X POST "$API/v1/networks/update" -H 'content-type: application/json' -d "$ALLOW")"
for i in $(seq 1 60); do [ "$(nft_icmp)" -gt 0 ] && { echo "restore_applied_s=$i"; break; }; sleep 1; done
echo "restore_nft_icmp=$(nft_icmp) restore_ping=$(ping_guest && echo yes || echo no)"
echo "policy_focus_finished_utc=$(date -u +%FT%TZ)"
} | tee "$D/policy-focused.txt"

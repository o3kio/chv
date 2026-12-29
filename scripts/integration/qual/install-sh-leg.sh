#!/usr/bin/env bash
# install-sh-leg.sh — prompt-04 qualification leg for the install.sh path
# (scripts/integration/qual/).
#
# The M4.2 clean-install harness (clean-install.sh) covers the .deb path
# (Legs A+B). The release-tarball install.sh path had no automated coverage,
# which is exactly how it drifted: embedded systemd units and a storage
# chown in start_services() carried the stale pre-#323/#328 model for two
# fix rounds while the packaged surfaces were corrected (review finding,
# 2026-10-01). This leg closes that gap.
#
# What it proves, on a clean debootstrap+nspawn container:
#   1. install.sh completes end-to-end (rc=0) from a release tarball.
#   2. The units it installs into /usr/lib/systemd/system/ are byte-identical
#      to the canonical units shipped in the tarball's systemd/
#      (packaging/systemd/ is the source of truth) — no stale embedded copies
#      and no /etc/systemd/system shadow that would outlive package upgrades.
#   3. The tmpfiles entry is installed and applied (/run/netns root:chv 0770).
#   4. Storage/agent directory ownership matches the deb postinst contract
#      (#323): /var/lib/chv/storage* chv:chv-stord 0770, agent/vms.
#   5. All four CHV units reach active/running with zero restarts under the
#      canonical units (same boot semantics as clean-install Leg B).
#
# Container-environment adjustments (documented, not product behavior):
#   - 'universe' is enabled in apt sources: the debootstrap base carries only
#     'main' (dnsmasq lives in universe), while stock Ubuntu server images
#     enable universe by default.
#   - The default nginx.conf [::]:80 listen is commented out: the container
#     shares the host network namespace, which may have no IPv6. Real hosts
#     are unaffected.
#   - INSTALL_CHV_NO_SEED=1 and INSTALL_CHV_NO_BRIDGE=1: dev-resource seeding
#     would drive network creation through nwd inside the restricted shared
#     netns, and the legacy bridge bootstrap needs CAP_NET_ADMIN that nspawn
#     withholds when not using --private-network. Both are environment
#     constraints, not install.sh defects; the deb-path legs cover the
#     daemon-side behavior.
#   - Pre-flight: the host must not have anything bound on ports 80 or 443
#     (the container shares the host netns, and nginx binds 0.0.0.0:80 for
#     the redirect and 0.0.0.0:443 for the D7 default TLS edge).
#
# Usage:
#   sudo ./install-sh-leg.sh --tarball dist/chv-0.2.0-linux-amd64.tar.gz
#
# Environment:
#   CHV_QUAL_ROOT  qualification state dir (default /var/lib/chv-qual)
#   CHV_QUAL_FAIL_FAST  set to abort on the first failed assertion

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/integration/qual/lib.sh
source "${SCRIPT_DIR}/lib.sh"

TARBALL=""
SUITE="${SUITE:-noble}"

usage() {
    echo "usage: sudo $0 --tarball <release-tarball.tar.gz>" >&2
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --tarball) TARBALL="${2:?}"; shift 2 ;;
        --tarball=*) TARBALL="${1#*=}"; shift ;;
        *) usage ;;
    esac
done
[ -n "$TARBALL" ] || usage
[ -f "$TARBALL" ] || qual_die "tarball not found: ${TARBALL}"
TARBALL="$(realpath "$TARBALL")"
TARBALL_BASE="$(basename "$TARBALL")"
TARBALL_NAME="${TARBALL_BASE%.tar.gz}"

CHV_QUAL_ROOT="${CHV_QUAL_ROOT:-/var/lib/chv-qual}"
BASE_TARBALL="${CHV_QUAL_ROOT}/nspawn-base-${SUITE}.tar.gz"
ROOT="${CHV_QUAL_ROOT}/installsh-root"
MACHINE="chv-installsh-qual"

[ "$(id -u)" -eq 0 ] || qual_die "must run as root (sudo)"
# Issue #1033: the nspawn root is written and booted by root; refuse a
# chv/group/other-writable qual tree.
qual_check_path "$CHV_QUAL_ROOT" "CHV_QUAL_ROOT"
qual_ensure_root_dir "$CHV_QUAL_ROOT" "qualification root"
[ -s "$BASE_TARBALL" ] || qual_die "base tarball missing: ${BASE_TARBALL} (run clean-install.sh once to build it)"
qual_assert_root_owned_file "$BASE_TARBALL" "cached base tarball"
[ -x "$(command -v systemd-nspawn)" ] || qual_die "systemd-nspawn not available"
command -v bootctl >/dev/null 2>&1 || true

# Pre-flight: the container shares the host network namespace, so nginx's
# 0.0.0.0:80 (redirect) and 0.0.0.0:443 (D7 default TLS edge) binds collide
# with anything already on those host ports.
for port in 80 443; do
    if ss -xltne 2>/dev/null | grep -q ":${port} "; then
        holder="$(ss -xltnp 2>/dev/null | grep ":${port} " | head -1 | sed 's/.*users:(("//' | cut -d'"' -f1)"
        qual_die "host port ${port} is occupied (by '${holder:-unknown}'); the container shares the host netns and install.sh starts nginx on :80/:443. Stop the host service first (e.g. 'systemctl stop nginx')."
    fi
    qual_pass "host port ${port} free for the container leg"
done

# ---------------------------------------------------------------------------
# Fresh container from the cached base
# ---------------------------------------------------------------------------
qual_info "preparing clean container from ${BASE_TARBALL}"
rm -rf "$ROOT"
qual_ensure_root_dir "$ROOT" "install.sh nspawn root"
qual_assert_root_owned_file "$BASE_TARBALL" "cached base tarball"
tar -C "$ROOT" -xzf "$BASE_TARBALL"
rm -rf "${ROOT}/dev/.static/" 2>/dev/null || true
cp "$TARBALL" "${ROOT}/root/"

# ---------------------------------------------------------------------------
# One-shot service: run install.sh inside the booted container, then record
# the contract evidence.
# ---------------------------------------------------------------------------
cat > "${ROOT}/usr/local/bin/chv-installsh-run.sh" <<EOS
#!/bin/bash
out=/var/installsh-results.txt
: > "\$out"
cd /root
# Environment parity with a stock server image (see header note).
echo "deb http://archive.ubuntu.com/ubuntu ${SUITE} main universe" > /etc/apt/sources.list
sed -i 's/^\s*listen \[::\]:80/#&/' /etc/nginx/nginx.conf 2>/dev/null || true
tar -xzf "${TARBALL_BASE}"
echo "=== install.sh run ===" >> "\$out"
INSTALL_CHV_TARBALL_PATH="/root/${TARBALL_NAME}" \\
INSTALL_CHV_NO_SEED=1 INSTALL_CHV_NO_BRIDGE=1 \\
  "/root/${TARBALL_NAME}/install.sh" > /var/installsh.log 2>&1
echo "INSTALL_RC=\$?" >> "\$out"
sleep 15
echo "=== units ===" >> "\$out"
for u in chv-controlplane chv-agent chv-stord chv-nwd; do
  if diff -q "/usr/lib/systemd/system/\${u}.service" "/root/${TARBALL_NAME}/systemd/\${u}.service" >/dev/null 2>&1; then
    echo "UNIT-IDENTICAL \${u}" >> "\$out"
  else
    echo "UNIT-DIFFERS \${u}" >> "\$out"
  fi
  if [ -e "/etc/systemd/system/\${u}.service" ]; then
    echo "UNIT-ETC-SHADOW \${u}" >> "\$out"
  else
    echo "UNIT-NO-ETC-SHADOW \${u}" >> "\$out"
  fi
  systemctl show "\$u" -p ActiveState -p SubState -p Result -p NRestarts --no-pager | sed "s/^/\${u} /" >> "\$out"
done
echo "=== tmpfiles ===" >> "\$out"
if diff -q /usr/lib/tmpfiles.d/chv-node.conf "/root/${TARBALL_NAME}/tmpfiles/chv-node.conf" >/dev/null 2>&1; then
  echo "TMPFILES-IDENTICAL" >> "\$out"
else
  echo "TMPFILES-DIFFERS-OR-MISSING" >> "\$out"
fi
echo "=== runtime contract ===" >> "\$out"
stat -c 'CHECK /run/netns %a %U:%G' /run/netns >> "\$out" 2>&1 || echo "CHECK /run/netns MISSING" >> "\$out"
echo "=== credential encryption key (#335/#336) ===" >> "\$out"
if [ -f /etc/chv/encryption.key ]; then
  stat -c 'CHECK /etc/chv/encryption.key %a %U:%G' /etc/chv/encryption.key >> "\$out"
  grep -qE '^[[:space:]]*[0-9a-fA-F]{64}[[:space:]]*$' /etc/chv/encryption.key \
    && echo "ENCKEY-FORMAT-OK" >> "\$out" \
    || echo "ENCKEY-FORMAT-BAD" >> "\$out"
else
  echo "CHECK /etc/chv/encryption.key MISSING" >> "\$out"
fi
if [ -f /etc/chv/encryption.env ]; then
  stat -c 'CHECK /etc/chv/encryption.env %a %U:%G' /etc/chv/encryption.env >> "\$out"
  grep -qx 'CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key' /etc/chv/encryption.env \
    && echo "ENCENV-POINTER-OK" >> "\$out" \
    || echo "ENCENV-POINTER-BAD" >> "\$out"
else
  echo "CHECK /etc/chv/encryption.env MISSING" >> "\$out"
fi
# Runtime proof the key is actually loaded (not just present): the
# control plane must NOT log a no-key, key-file, or deprecated-env warning.
if journalctl -u chv-controlplane --no-pager 2>/dev/null \
    | grep -qE 'S3 credentials will be stored in plaintext|no credential encryption key is configured|CHV_ENCRYPTION_KEY is deprecated|credential encryption key file is unusable'; then
  echo "ENCKEY-NOT-LOADED (plaintext/no-key/deprecated warning present in CP journal)" >> "\$out"
else
  echo "ENCKEY-LOADED (no plaintext/no-key/deprecated warning in CP journal)" >> "\$out"
fi
for d in /var/lib/chv/storage /var/lib/chv/storage/localdisk /var/lib/chv/storage/lvm /var/lib/chv/agent /var/lib/chv/agent/vms; do
  stat -c "CHECK \${d} %a %U:%G" "\$d" >> "\$out" 2>&1 || echo "CHECK \${d} MISSING" >> "\$out"
done
echo "=== TLS edge (D7 default) ===" >> "\$out"
stat -c 'TLS-EDGE-CERT-STAT %a %U:%G' /etc/chv/certs/edge.crt >> "\$out" 2>&1 || echo "TLS-EDGE-CERT-STAT MISSING" >> "\$out"
stat -c 'TLS-EDGE-KEY-STAT %a %U:%G' /etc/chv/certs/edge.key >> "\$out" 2>&1 || echo "TLS-EDGE-KEY-STAT MISSING" >> "\$out"
if openssl x509 -in /etc/chv/certs/edge.crt -noout -checkend 0 >/dev/null 2>&1 \
    && openssl pkey -in /etc/chv/certs/edge.key -noout >/dev/null 2>&1; then
  echo "TLS-EDGE-CERT-VALID" >> "\$out"
else
  echo "TLS-EDGE-CERT-INVALID" >> "\$out"
fi
if openssl verify -CAfile /etc/chv/certs/ca.crt /etc/chv/certs/edge.crt >/dev/null 2>&1; then
  echo "TLS-EDGE-CERT-CA-OK" >> "\$out"
else
  echo "TLS-EDGE-CERT-CA-BAD" >> "\$out"
fi
if openssl x509 -in /etc/chv/certs/edge.crt -noout -ext subjectAltName 2>/dev/null \
    | grep -q 'DNS:localhost' \
    && openssl x509 -in /etc/chv/certs/edge.crt -noout -ext subjectAltName 2>/dev/null \
    | grep -q 'IP Address:127.0.0.1'; then
  echo "TLS-EDGE-CERT-SAN-OK" >> "\$out"
else
  echo "TLS-EDGE-CERT-SAN-BAD" >> "\$out"
fi
if [ -f /etc/chv/webui.env ] && grep -qx 'CHV_COOKIE_SECURE=1' /etc/chv/webui.env; then
  echo "WEBUI-ENV-OK" >> "\$out"
else
  echo "WEBUI-ENV-BAD" >> "\$out"
fi
code=""
for _ in $(seq 1 30); do
  code="\$(curl -sS --max-time 10 --cacert /etc/chv/certs/ca.crt -o /tmp/tls-ui.html -w '%{http_code}' https://127.0.0.1/ 2>/dev/null || true)"
  [ "\$code" = "200" ] && break
  sleep 2
done
if [ "\$code" = "200" ] && grep -qi '<!doctype html>' /tmp/tls-ui.html 2>/dev/null; then
  echo "TLS-EDGE-HTTPS-UI-OK" >> "\$out"
else
  echo "TLS-EDGE-HTTPS-UI-BAD (HTTP \${code:-no-response})" >> "\$out"
fi
if curl -sSI --max-time 10 --cacert /etc/chv/certs/ca.crt https://127.0.0.1/ 2>/dev/null \
    | grep -qi '^strict-transport-security:.*max-age=31536000'; then
  echo "TLS-EDGE-HSTS-OK" >> "\$out"
else
  echo "TLS-EDGE-HSTS-BAD" >> "\$out"
fi
# Login through the TLS edge as the seeded admin: session cookie must be
# HttpOnly+SameSite=Strict+Secure (webui.env CHV_COOKIE_SECURE=1). Never
# record the cookie or password material.
admin_pw="\$(cat /etc/chv/initial_admin_password 2>/dev/null || true)"
if [ -n "\$admin_pw" ]; then
  # Password body on stdin, never curl argv.
  code="\$(printf '{"username":"admin","password":"%s"}' "\$admin_pw" \
      | curl -sS --max-time 15 --cacert /etc/chv/certs/ca.crt \
          -D /tmp/tls-login.headers -o /dev/null -w '%{http_code}' \
          -X POST https://127.0.0.1/v1/auth/login \
          -H 'Content-Type: application/json' \
          --data-binary @- 2>/dev/null || true)"
  if [ "\$code" = "200" ] \
      && grep -qi '^set-cookie:.*chv_session=.*; Secure' /tmp/tls-login.headers 2>/dev/null \
      && grep -qi '^set-cookie:.*chv_session=.*HttpOnly' /tmp/tls-login.headers 2>/dev/null \
      && grep -qi '^set-cookie:.*chv_session=.*SameSite=Strict' /tmp/tls-login.headers 2>/dev/null; then
    echo "TLS-EDGE-COOKIE-SECURE-OK" >> "\$out"
  else
    echo "TLS-EDGE-COOKIE-SECURE-BAD (HTTP \${code:-no-response})" >> "\$out"
  fi
else
  echo "TLS-EDGE-COOKIE-SECURE-BAD (no initial admin password)" >> "\$out"
fi
rm -f /tmp/tls-login.headers /tmp/tls-ui.html
code=""
for _ in $(seq 1 15); do
  code="\$(curl -sS --max-time 10 -D /tmp/tls-redirect.headers -o /dev/null -w '%{http_code}' http://127.0.0.1/ 2>/dev/null || true)"
  [ "\$code" = "301" ] && break
  sleep 2
done
if [ "\$code" = "301" ] && grep -qi '^location: https://' /tmp/tls-redirect.headers 2>/dev/null; then
  echo "TLS-EDGE-REDIRECT-OK" >> "\$out"
else
  echo "TLS-EDGE-REDIRECT-BAD (HTTP \${code:-no-response})" >> "\$out"
fi
rm -f /tmp/tls-redirect.headers
nginx -T > /tmp/tls-nginx.conf 2>/dev/null || true
if grep -Fq 'listen 443 ssl;' /tmp/tls-nginx.conf \
    && grep -Fq 'ssl_protocols TLSv1.2 TLSv1.3;' /tmp/tls-nginx.conf \
    && grep -Fq 'add_header Strict-Transport-Security "max-age=31536000" always;' /tmp/tls-nginx.conf \
    && grep -Fq 'return 301 https://\$host\$request_uri;' /tmp/tls-nginx.conf; then
  echo "TLS-EDGE-NGINX-TLS-OK" >> "\$out"
else
  echo "TLS-EDGE-NGINX-TLS-BAD" >> "\$out"
fi
if grep -Fq 'map \$http_upgrade \$connection_upgrade' /tmp/tls-nginx.conf \
    && grep -Fq 'map \$request_uri \$ws_backend' /tmp/tls-nginx.conf \
    && grep -Fq 'rewrite ^/ws/vms/[^/]+/(.*)\$ /vms/\$1 break;' /tmp/tls-nginx.conf \
    && grep -Fq 'proxy_pass http://\$ws_backend;' /tmp/tls-nginx.conf \
    && grep -Fq 'proxy_set_header Upgrade \$http_upgrade;' /tmp/tls-nginx.conf \
    && grep -Fq 'proxy_set_header Connection \$connection_upgrade;' /tmp/tls-nginx.conf \
    && grep -Fq 'location ~ ^/ws/vms/' /tmp/tls-nginx.conf \
    && grep -Fq 'proxy_set_header X-Forwarded-Proto \$scheme;' /tmp/tls-nginx.conf; then
  echo "TLS-EDGE-WSS-PROXY-OK" >> "\$out"
else
  echo "TLS-EDGE-WSS-PROXY-BAD" >> "\$out"
fi
rm -f /tmp/tls-nginx.conf
echo "=== install log tail ===" >> "\$out"
tail -15 /var/installsh.log >> "\$out"
systemctl poweroff
EOS
chmod +x "${ROOT}/usr/local/bin/chv-installsh-run.sh"

cat > "${ROOT}/etc/systemd/system/chv-installsh-run.service" <<'EOF'
[Unit]
Description=CHV install.sh qualification (one-shot)
After=multi-user.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/chv-installsh-run.sh
TimeoutStartSec=900

[Install]
WantedBy=multi-user.target
EOF

systemd-nspawn -q -D "$ROOT" --machine="${MACHINE}-setup" systemctl enable chv-installsh-run.service \
    >/dev/null 2>&1 || qual_die "failed to enable the one-shot service in the container"
qual_pass "one-shot install service enabled"

# ---------------------------------------------------------------------------
# Source-of-truth parity (host-side, pre-boot): the tarball's systemd/ and
# tmpfiles/ must match packaging/ — the deb source of truth. build-release.sh
# sources docs/examples/systemd/, so this also catches
# docs/examples <-> packaging drift (the bug class this leg exists for);
# diffing only inside the container (installed vs tarball) would be nearly
# tautological.
# ---------------------------------------------------------------------------
PACKAGING_DIR="${SCRIPT_DIR}/../../../packaging"
[ -d "${PACKAGING_DIR}/systemd" ] || qual_die "packaging/ source of truth not found at ${PACKAGING_DIR} (run this leg from a repository checkout)"
tmpdir="$(mktemp -d)"
trap 'rm -rf "${tmpdir}"' EXIT
# Extract the root-owned copy staged into the container root, not the
# operator-supplied path: the copy is root:root under ${ROOT} (which was
# path-checked and re-created above), so this root-side tar cannot be swapped
# by a non-root writer. A $TARBALL outside the qual tree is still read to
# compute the copy, but it never reaches this extraction.
qual_assert_root_owned_file "${ROOT}/root/${TARBALL_BASE}" "staged release tarball"
tar -xzf "${ROOT}/root/${TARBALL_BASE}" -C "$tmpdir"
for f in chv-controlplane.service chv-agent.service chv-stord.service chv-nwd.service; do
    if diff -q "${tmpdir}/${TARBALL_NAME}/systemd/${f}" "${PACKAGING_DIR}/systemd/${f}" >/dev/null 2>&1; then
        qual_pass "tarball systemd/${f} matches packaging/ (source of truth)"
    else
        qual_error "tarball systemd/${f} differs from packaging/${f} — release build and deb have drifted"
    fi
done
if diff -q "${tmpdir}/${TARBALL_NAME}/tmpfiles/chv-node.conf" "${PACKAGING_DIR}/tmpfiles/chv-node.conf" >/dev/null 2>&1; then
    qual_pass "tarball tmpfiles/chv-node.conf matches packaging/ (source of truth)"
else
    qual_error "tarball tmpfiles/chv-node.conf differs from packaging/tmpfiles/ — release build and deb have drifted"
fi
rm -rf "${tmpdir}"

# ---------------------------------------------------------------------------
# Boot and collect
# ---------------------------------------------------------------------------
qual_info "booting container (install.sh runs inside; several minutes)"
RESULTS="${ROOT}/var/installsh-results.txt"
rm -f "$RESULTS"
timeout 900 systemd-nspawn -b -D "$ROOT" --machine="$MACHINE" \
    >"${CHV_QUAL_ROOT}/installsh-boot.log" 2>&1 \
    || qual_warn "container boot ended via timeout/failure (log: ${CHV_QUAL_ROOT}/installsh-boot.log)"

[ -s "$RESULTS" ] || qual_die "no results collected (see ${CHV_QUAL_ROOT}/installsh-boot.log)"
RESULTS_TEXT="$(cat "$RESULTS")"
qual_pass "results collected"

# ---------------------------------------------------------------------------
# Assertions
# ---------------------------------------------------------------------------
assert_contains "install.sh completed with rc=0" "$RESULTS_TEXT" "INSTALL_RC=0"

for u in chv-controlplane chv-agent chv-stord chv-nwd; do
    assert_contains "unit ${u} byte-identical to the tarball's canonical unit" \
        "$RESULTS_TEXT" "UNIT-IDENTICAL ${u}"
    assert_contains "unit ${u} has no /etc shadow" \
        "$RESULTS_TEXT" "UNIT-NO-ETC-SHADOW ${u}"
    assert_contains "unit ${u} active" "$RESULTS_TEXT" "${u} ActiveState=active"
    assert_contains "unit ${u} running (not crash-looping)" "$RESULTS_TEXT" "${u} SubState=running"
    assert_contains "unit ${u} zero restarts" "$RESULTS_TEXT" "${u} NRestarts=0"
done

assert_contains "tmpfiles entry installed and identical to packaging" \
    "$RESULTS_TEXT" "TMPFILES-IDENTICAL"
assert_contains "/run/netns 770 root:chv (tmpfiles applied)" \
    "$RESULTS_TEXT" "CHECK /run/netns 770 root:chv"

assert_contains "storage dir chv:chv-stord 0770 (#323 contract)" \
    "$RESULTS_TEXT" "CHECK /var/lib/chv/storage 770 chv:chv-stord"
assert_contains "localdisk chv:chv-stord 0770" \
    "$RESULTS_TEXT" "CHECK /var/lib/chv/storage/localdisk 770 chv:chv-stord"
assert_contains "lvm chv:chv-stord 0770" \
    "$RESULTS_TEXT" "CHECK /var/lib/chv/storage/lvm 770 chv:chv-stord"
assert_contains "agent/vms 0775" \
    "$RESULTS_TEXT" "CHECK /var/lib/chv/agent/vms 775"
assert_contains "agent dir 0700 chv:chv (deb/tmpfiles contract)" \
    "$RESULTS_TEXT" "CHECK /var/lib/chv/agent 700 chv:chv"

# Credential encryption key (#335/#336): 0600 key file owned by the service
# user plus a pointer-only env shim loaded by EnvironmentFile.
assert_contains "encryption.key minted 0600 chv:chv (#336)" \
    "$RESULTS_TEXT" "CHECK /etc/chv/encryption.key 600 chv:chv"
assert_contains "encryption.env pointer shim 0600 root:root (#336)" \
    "$RESULTS_TEXT" "CHECK /etc/chv/encryption.env 600 root:root"
assert_contains "CHV_ENCRYPTION_KEY_FILE points at the key file (#336)" \
    "$RESULTS_TEXT" "ENCENV-POINTER-OK"
assert_contains "encryption key file is 64 hex chars (#335/#336)" \
    "$RESULTS_TEXT" "ENCKEY-FORMAT-OK"
assert_not_contains "no malformed encryption key" \
    "$RESULTS_TEXT" "ENCKEY-FORMAT-BAD"
assert_contains "control plane loaded the key — no plaintext/fallback/no-key warning (#335)" \
    "$RESULTS_TEXT" "ENCKEY-LOADED (no plaintext/no-key/deprecated warning in CP journal)"
assert_not_contains "no plaintext credential storage (#335)" \
    "$RESULTS_TEXT" "ENCKEY-NOT-LOADED"

# D7 default TLS edge on install.sh (nginx :443 + :80 redirect + wss proxy).
assert_contains "edge certificate is 0644 root:root" \
    "$RESULTS_TEXT" "TLS-EDGE-CERT-STAT 644 root:root"
assert_contains "edge private key is 0600 root:root" \
    "$RESULTS_TEXT" "TLS-EDGE-KEY-STAT 600 root:root"
assert_contains "edge certificate/key are parseable and unexpired" \
    "$RESULTS_TEXT" "TLS-EDGE-CERT-VALID"
assert_not_contains "edge certificate/key material is invalid" \
    "$RESULTS_TEXT" "TLS-EDGE-CERT-INVALID"
assert_contains "edge certificate chains to the CHV CA" \
    "$RESULTS_TEXT" "TLS-EDGE-CERT-CA-OK"
assert_contains "edge certificate covers localhost/127.0.0.1" \
    "$RESULTS_TEXT" "TLS-EDGE-CERT-SAN-OK"
assert_contains "webui.env pins CHV_COOKIE_SECURE=1 under TLS" \
    "$RESULTS_TEXT" "WEBUI-ENV-OK"
assert_contains "WebUI is served over HTTPS on :443 (CHV CA verified)" \
    "$RESULTS_TEXT" "TLS-EDGE-HTTPS-UI-OK"
assert_contains "HTTPS response carries HSTS" \
    "$RESULTS_TEXT" "TLS-EDGE-HSTS-OK"
assert_contains "login over HTTPS sets Secure HttpOnly SameSite cookie" \
    "$RESULTS_TEXT" "TLS-EDGE-COOKIE-SECURE-OK"
assert_contains ":80 redirects to HTTPS with 301" \
    "$RESULTS_TEXT" "TLS-EDGE-REDIRECT-OK"
assert_contains "nginx site config has TLS :443, HSTS, and :80 redirect" \
    "$RESULTS_TEXT" "TLS-EDGE-NGINX-TLS-OK"
assert_contains "nginx wss:// console proxy/Upgrade/forwarded-proto config present" \
    "$RESULTS_TEXT" "TLS-EDGE-WSS-PROXY-OK"

assert_not_contains "no unit diverged from the canonical copies" \
    "$RESULTS_TEXT" "UNIT-DIFFERS"
assert_not_contains "no tarball unit shadows a future package unit from /etc" \
    "$RESULTS_TEXT" "UNIT-ETC-SHADOW"

qual_info "full results transcript: ${RESULTS}"
qual_summary "install-sh-leg"
# qual_summary returns non-zero on errors, but never let an `|| true` style
# guard (or a trailing command) mask the gate: a regressed install path must
# fail CI, which is the entire point of this leg.
[ "${QUAL_ERRORS}" -gt 0 ] && exit 1 || exit 0

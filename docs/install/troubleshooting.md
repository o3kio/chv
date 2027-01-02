# Install and Bring-Up Troubleshooting

Use the table to find the symptom, then follow the section for exact commands
and log names. The commands are diagnostic; they do not carry a qualification
tier. Release and path tiers are in
[current release status](../release/current-status.md) and the
[install path router](README.md).

| Symptom | First check | Fix |
|---|---|---|
| `install.sh` exits: `Expected exactly one interface to own the default gateway 10.200.0.1` | `ip -o -4 addr show \| grep '10.200.0.1/'` | Remove the legacy `chvbr0` and CHV's persisted network files, then restart nwd/agent. `--wipe` only if expendable. [Detail](#gateway-owner-conflict) |
| `Interface ens19 not found — bridge created without upstream port`, or guests have no egress | `ip link show ens19`; `sysctl net.ipv4.ip_forward` | Only the legacy `NO_SEED` path uses the uplink name. Set `INSTALL_CHV_BRIDGE_IFACE`, or use the default seeded path. Check `NO_BRIDGE` and the host firewall. [Detail](#legacy-uplink-interface-and-guest-egress) |
| A service fails with `Address already in use` on 80, 443, 8080, 8443, 8444, 9101, 9102, 9103, or 9901 | `sudo ss -ltnp \| grep -E ':(80\|443\|8080\|8443\|8444\|9101\|9102\|9103\|9901)\b'` | Stop or rebind the conflicting listener. `install.sh` uses loopback `:8080` behind nginx TLS `:443` (`:80` redirect); `quick-install.sh` uses binary `[http_tls]` on `0.0.0.0:443` with no nginx (plaintext `:8080` only with explicit opt-out/preserved config). [Detail](#port-already-in-use) |
| UI returns 404, a blank page, or a TLS certificate warning | `curl -sS --cacert /etc/chv/certs/ca.crt -o /dev/null -w '%{http_code}\n' https://127.0.0.1/` for all-in-one/quick-install/package paths (multi-host `--role=control-plane` uses `--cacert /etc/chv/pki/cp-server-ca.crt`), and `http://127.0.0.1:8080/` for the loopback backend | Trust the generated CHV CA (`/etc/chv/certs/ca.crt`; on the multi-host control-plane role trust `/etc/chv/pki/cp-server-ca.crt`, which signs its edge cert) or supply `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`; never use `curl -k`. Package mode: enable `[webui]`, set the right `dir`, and ensure the edge/cert paths are valid. [Detail](#web-ui-returns-404) |
| Login page loads but API calls return 401/403, often `PASSWORD_CHANGE_REQUIRED` | `stat -c '%a %U:%G' /etc/chv/initial_admin_password` | Rotate the seeded admin password in the UI first. The API login returns a bearer token; the browser login sets an HttpOnly cookie. [Detail](#login-page-loads-but-api-returns-401-or-403) |
| Node never enrolls; node list stays empty | `journalctl -u chv-agent -n 100`; `ls -l /etc/chv/bootstrap.token` | Check the token path, content, and mode, then the CA, `control_plane_addr`, control-plane health, and unit order. [Detail](#agent-not-enrolled) |
| Installer aborts during GPG verification | Key and fingerprint; `gpg --verify <tarball>.sha256.sig <tarball>.sha256` | Use the correct release key, or omit the key for checksum-only (unsigned) verification. [Detail](#gpg-verification-abort) |
| Installer aborts on arm64 | `uname -m` | Use an `x86_64` host. Published artifacts are amd64 only. [Detail](#arm64-abort) |
| `cloud-hypervisor` off-pin warning | `cloud-hypervisor --version`; `ch-remote --version` | The default replaces a mismatched pair with v53.0. Keeping it via `INSTALL_CHV_ALLOW_VMM_MISMATCH=1` is OFF-PIN and UNQUALIFIED. [Detail](#vmm-off-pin-warning) |
| `install.sh` re-run refuses: `Persistent CHV data exists` | `ls -A /var/lib/chv/agent/vms /var/lib/chv/storage/localdisk` | There is no in-place upgrade. `--wipe` is destructive. `quick-install.sh` re-run semantics differ. [Detail](#installer-re-run-refuses-with-persistent-data) |
| Console WebSocket fails or returns typed `CONSOLE_ROUTE_UNAVAILABLE` | `sudo nginx -T \| grep -nE 'location ~ \^/ws/vms/\|proxy_pass'`; confirm the edge forwards `/ws/vms/{node_id}/{vm_id}/console` unchanged to `127.0.0.1:8080` with `Upgrade`/`Connection` and long timeouts; verify the installer did not generate keys and that you manually provisioned `[secrets] console_ticket_signing_key_path` on the control plane and `[secrets] console_ticket_verify_key_path` on every agent (see [OPERATIONS.md § Console and boot-log ticket signing keys](../OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348)), and that the owning node advertises `console.rpc-v1`. Old/missing-capability agents fail closed with no `:8444` fallback; never expose `console_bind`/`:8444` (loopback default `127.0.0.1:8444`) and restrict only existing management mTLS `:9443` to the control-plane/management network. Verify the path `node_id` matches the live owning node. Direct binary `[http_tls]` supports basic WebUI/API only; browser and `chvctl` serial console/boot-log require the installed proxy-only nginx TLS edge (#1345), and the edge alone does not enable or qualify the managed relay. A `quick-install.sh` host has no nginx edge and does not support serial console/boot-log under this policy; install the proxy-only nginx TLS edge to use them. Legacy direct mode requires `console_legacy_direct_enabled = true` opt-in. |
| Legacy direct console map fails with 502 and nginx log says `no resolver defined` | `/etc/nginx/conf.d/chv-console-backends.conf` (or an inline legacy `$ws_backend` map) | Applies only to deprecated legacy/direct mappings: use an `IP:port` literal instead of a hostname; the edge configures no nginx `resolver`. Also escape PCRE metacharacters in the map key (`.` for installer-minted node ids, all metacharacters for hand-minted ids), validate with `nginx -t`, and use canonical unencoded node ids in `/ws/vms/{node_id}/{vm_id}/console`. The managed path does not require this map. |
| `quick-install.sh` refuses a release below `0.4.0` | The resolved version in the error text | Pin `--version 0.4.0-rc.23` or use `install.sh`. `0.3.0` has no binary-served UI or `:9103`. [Detail](#quick-install-refuses-a-release-below-040) |
| VMs fail with `Couldn't open /dev/net/tun: Operation not permitted` | `systemctl cat chv-agent \| grep DeviceAllow`; `lsmod \| grep '^tun'` | The unit needs both `DeviceAllow` entries; load the `tun` module; containers need the device passed through. [Detail](#vms-fail-with-devnettun) |
| A service exits on an explicit `[secrets]` value that is short or the placeholder, or on an unreadable certificate path | `journalctl -u chv-controlplane -n 100`; `journalctl -u chv-agent -n 100` | Set explicit secrets to at least 32 characters and fix certificate paths. `production = true` refuses the development bypass. [Detail](#services-crash-on-secrets-or-certificates) |
| `chvctl: command not found` after `install.sh` | `command -v chvctl` | `install.sh` does not install it. Install the `chvctl` package; `quick-install.sh` includes it but would take over an `install.sh` host. [Detail](#chvctl-missing-after-installsh) |

## Gateway owner conflict

The two-owner failure reads (the owner count and list are elided):

```text
Expected exactly one interface to own the default gateway 10.200.0.1, found N (...)
The seeded default network must be the only owner: the legacy chvbr0 bridge
must not also carry that address.
```

Count the owners:

```bash
ip -o -4 addr show | grep '10.200.0.1/'
```

- **Two or more owners:** an rc.6-or-earlier host still has the legacy
  `chvbr0` alongside the seeded `br-<id>`. Remove the legacy bridge and the
  CHV-created files that recreate it. Do **not** delete unrelated
  `/etc/systemd/network` files.

  ```bash
  sudo ip link del dev chvbr0

  sudo rm -f /etc/network/interfaces.d/chvbr0 \
             /etc/systemd/network/10-chvbr0.netdev \
             /etc/systemd/network/11-chvbr0.network

  for f in /etc/systemd/network/12-*.network; do
    [ -f "$f" ] || continue
    if grep -Fqx 'Bridge=chvbr0' "$f"; then
      sudo rm -f "$f"
    fi
  done

  sudo systemctl reload systemd-networkd 2>/dev/null || true
  sudo systemctl restart chv-nwd chv-agent
  ```

  Only do this when `chvbr0` appears **together with** a `br-<id>`. A network
  whose id is literally `default` maps to `chvbr0`; if it is the only owner,
  it is the live seeded bridge, not legacy residue. The full transition notes
  are in [upgrade § rc.6 or earlier](upgrade.md#rc6-or-earlier--current).

- **Zero owners:** nwd did not materialize the seeded network. Inspect
  `journalctl -u chv-nwd -n 100` and `journalctl -u chv-agent -n 100`. The
  installer only treats zero as a failure on a seeded install; a package-only
  host with no seeded network legitimately has no `10.200.0.1`.

A plain installer re-run still refuses while persistent data exists. Use
`--wipe` only if the deployment is expendable
([upgrade § Re-run, wipe](upgrade.md#re-run-wipe-and-the-quick-installer)).
A package host does not need an installer re-run: fix the duplicate owner and
restart the services.

## Legacy uplink interface and guest egress

`INSTALL_CHV_BRIDGE_IFACE` (default `ens19`) is used **only** by the legacy
`INSTALL_CHV_NO_SEED=1` bridge path. In that path, a missing interface produces:

```text
Interface ens19 not found — bridge created without upstream port.
Set INSTALL_CHV_BRIDGE_IFACE to an existing interface if you need external
connectivity.
```

Check the real uplink names and set one that exists:

```bash
ip -br link
# then, only for the legacy path:
#   INSTALL_CHV_BRIDGE_IFACE=<uplink> INSTALL_CHV_NO_SEED=1 ...
```

On the default seeded path, the variable is ignored. `chv-nwd` owns
`br-<id>` and `10.200.0.1`, and the installer adds forwarding plus a
subnet-wide `MASQUERADE` rule, so no uplink is attached to the bridge. If
guests still have no egress, check:

```bash
sysctl net.ipv4.ip_forward
sudo iptables -t nat -S POSTROUTING
sudo nft list ruleset 2>/dev/null | head
```

Common causes are `INSTALL_CHV_NO_BRIDGE=1` (the installer skipped forwarding
and NAT), a host firewall dropping forwarded traffic, or an upstream network
that does not route the `10.200.0.0/24` subnet. The installer warns when
`NO_BRIDGE=1` leaves guests without external connectivity.

## Port already in use

The bind is fatal, not a warning. List the listeners:

```bash
sudo ss -ltnp | grep -E ':(80|443|8080|8443|8444|9101|9102|9103|9901)\b'
```

| Port | `install.sh` | `quick-install.sh` |
|---|---|---|
| 80 | nginx plaintext redirect to HTTPS (`0.0.0.0`) | not used |
| 443 | nginx TLS edge (`0.0.0.0`) | binary `[http_tls]` listener (`0.0.0.0`) |
| 8080 | control plane, `127.0.0.1` (plaintext upstream) | explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out or preserved pre-D7 config (`0.0.0.0`) |
| 8443 | control-plane gRPC, loopback | same |
| 8444 | legacy agent console, loopback `console_bind = "127.0.0.1:8444"` (must not be exposed; not the managed remote path) | same |
| 9443 | multi-host agent management mTLS (`[agent.grpc]`; restrict to control-plane/management network; no new node port for console/boot-log) | not used (local Unix socket) |
| 9103 / 9901 / 9101 / 9102 | control plane / agent / stord / nwd metrics, loopback | same |

Stop the conflicting service, or change the listener in the relevant config
(`http_bind`, `grpc_bind`, `metrics_bind`) and restart. For `install.sh`, keep
`:8080` on loopback; the supported front door is nginx on `:443` (with `:80`
redirecting to HTTPS). The quick path defaults to binary-served HTTPS on
`:443`; only an explicit plaintext opt-out or preserved plaintext config binds
`:8080` on `0.0.0.0`, and that must never be exposed to untrusted networks.
See [DEPLOYMENT § Default Ports](../DEPLOYMENT.md#default-ports).

## Web UI returns 404

First determine whether the control plane or the edge is at fault. On an
`install.sh` host the backend is loopback HTTP; on a default `quick-install.sh`
or package binary-TLS host the listener itself is HTTPS on `:443`:

```bash
# install.sh loopback backend / explicit plaintext quick path:
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/
# default TLS edge or binary [http_tls] listener (never use -k):
# all-in-one/quick-install/package paths use /etc/chv/certs/ca.crt; a
# multi-host control-plane role edge is signed by /etc/chv/pki/cp-server-ca.crt.
curl -sS --cacert /etc/chv/certs/ca.crt -o /dev/null -w '%{http_code}\n' https://127.0.0.1/
```

If this host uses the nginx edge (`install.sh` or a manual package edge), also
inspect the proxy and certificate configuration and verify nginx accepts it:

```bash
sudo nginx -T | grep -nE 'proxy_pass|ssl_certificate|listen 443|location ~ \^/ws/vms/'
sudo nginx -t
```

`quick-install.sh` hosts have no nginx; skip those checks there and verify
`[http_tls]` in `/etc/chv/controlplane.toml` plus `/etc/chv/webui.env`.

- `:8080` returns `404`: the control plane is not serving static assets.
  Serving is opt-in in package mode and disabled by default:

  ```bash
  grep -A5 '^\[webui\]' /etc/chv/controlplane.toml
  ```

  Set `enabled = true` and point `dir` at the tree that exists:

  ```toml
  [webui]
  enabled = true
  dir = "/usr/share/chv/ui"   # package tree
  # dir = "/opt/chv/ui"       # install.sh tree
  ```

  Then `sudo systemctl restart chv-controlplane` and re-check `:8080`.

- `:8080` (or the binary HTTPS listener on `:443`) serves the UI but the
  HTTPS edge does not: fix the edge certificate/configuration. The binary
  serves the UI; nginx is proxy-only. `sudo nginx -t && sudo systemctl restart
  nginx`. A `:80` request is expected to return a 301 to HTTPS under D7.
- Browser TLS warning / `curl` certificate error: use
  `--cacert /etc/chv/certs/ca.crt` (all-in-one, quick-install, and package
  paths), install/trust the CHV CA on the client, or supply an operator
  certificate through `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`. On a
  multi-host `--role=control-plane` host the generated edge certificate is
  signed by the control-plane server CA `/etc/chv/pki/cp-server-ca.crt`; trust
  that CA (or the issuer of an operator-supplied certificate) instead, not
  `/etc/chv/certs/ca.crt`. Do not bypass verification with `-k`.

The two trees are not interchangeable: `install.sh` writes `/opt/chv/ui` and
`/usr/local/share/chv/migrations`; packages ship `/usr/share/chv/ui` and
`/usr/share/chv/migrations`. The package example edge is
`/usr/share/chv/examples/chv-example.conf`. See
[DEPLOYMENT § Serving the Web UI in package mode](../DEPLOYMENT.md#serving-the-web-ui-in-package-mode).

## Login page loads but API returns 401 or 403

The login page is a static asset and loads before authentication. A `401` on
the API means no valid credential; a `403` with
`"code": "PASSWORD_CHANGE_REQUIRED"` means the seeded admin has not rotated
its password yet.

- The **browser** login is `POST /v1/auth/login`. It sets the HttpOnly
  `chv_session` cookie and does not return the JWT.
- The **API-only** login is `POST /api/v1/auth/login`. It returns a bearer
  token for scripts such as the verification commands in the
  [quickstart](quickstart.md#6-verify).

Rotate the password in the UI first. Then check the bootstrap file:

```bash
stat -c '%a %U:%G' /etc/chv/initial_admin_password
# expect: 600 root:root
```

If the file is missing, it was not a seeded install (package-only hosts do not
seed an admin), or the deployment was rebuilt. The file is not rewritten after
rotation; treat it as the bootstrap credential only. If you are scripting the
API login, do not put the password on the command line; use the `read -rsp`
pattern from the [quickstart](quickstart.md#6-verify).

## Agent not enrolled

Start with the agent log and the one-time token:

```bash
journalctl -u chv-agent -n 100 --no-pager
ls -l /etc/chv/bootstrap.token          # expect 640 root:chv
wc -c /etc/chv/bootstrap.token
```

The installer-seeded token is one-time. Check whether it was already used or
expired:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT description, expires_at, used_at FROM bootstrap_tokens;"
```

Then check the control-plane side and the agent's trust config:

```bash
systemctl status chv-controlplane
ss -ltnp | grep 8443
curl -fsS http://127.0.0.1:8080/health
grep -n 'control_plane_addr\|bootstrap_token_path' /etc/chv/agent.toml
ls -l /etc/chv/certs/ca.crt          # all-in-one/quick-install/package paths
ls -l /etc/chv/pki/cp-server-ca.crt  # multi-host node (--control-plane-ca-cert)
```

`:8443` is the control-plane gRPC listener, not an HTTP endpoint; use the
loopback HTTP `/health` check on `:8080` for `install.sh`, or
`curl --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health` for the default
binary-served TLS path on all-in-one/quick-install/package hosts (never `-k`).
For the multi-host control-plane role, the UI edge is signed by
`/etc/chv/pki/cp-server-ca.crt`; use that as `--cacert` when checking it.

Common causes:

- The token is absent, empty, not readable by the `chv` user, already used, or
  expired. The normal API seeding path leaves its expiry unset; the sqlite
  fallback sets one hour. A used or expired token must be re-issued; a
  package-only host must create the token itself.
- `control_plane_addr` does not point at a reachable control plane, or the
  agent does not trust the CA.
- The control plane is not listening on `:8443`, or its health is failing.
- Unit order: `chv-agent` starts after `chv-controlplane`, `chv-stord`, and
  `chv-nwd`. If you started the agent alone during a repair, restart the stack
  in order.

See [DEPLOYMENT § Agent Fails to Enroll](../DEPLOYMENT.md#agent-fails-to-enroll)
and [OPERATIONS § Agent Fails to Enroll](../OPERATIONS.md#agent-fails-to-enroll).

## GPG verification abort

This applies to `scripts/install.sh`. A downloaded release tarball is always
checked against its `<tarball>.sha256` sidecar. When `CHV_RELEASE_GPG_PUBKEY`
or `INSTALL_CHV_GPG_PUBKEY_FILE` is set, the installer also requires a valid
detached signature over that sidecar and fails closed if it is missing or
invalid. With no key configured, the install is **checksum-only and explicitly
unsigned**.

Verify by hand against the downloaded sidecar:

```bash
VERSION="0.4.0-rc.23"
gpg --verify "chv-${VERSION}-linux-amd64.tar.gz.sha256.sig" \
             "chv-${VERSION}-linux-amd64.tar.gz.sha256"
gpg --fingerprint
```

Confirm the fingerprint against
[Verify Release Artifacts](../release/verify-release-artifacts.md). If you
cannot obtain the right key, omit both key variables and accept checksum-only
verification for a downloaded tarball. A local tarball
(`INSTALL_CHV_TARBALL_PATH`) is used as-is with no verification unless you set
`INSTALL_CHV_TARBALL_SHA256`; set it. `quick-install.sh` does not verify GPG at
all; it verifies `SHA256SUMS` for packages and the `.sha256` sidecar for a
tarball.

## arm64 abort

```bash
uname -m    # expect x86_64
```

Published CHV packages and release tarballs are `linux-amd64` only. `install.sh`
exits before downloading anything on `aarch64`/`arm64`. `quick-install.sh`
resolves architecture-specific asset names and aborts at asset resolution
(before `dpkg`/`rpm`) because the release does not carry arm64 assets. Use an
`x86_64` host; there is no arm64 support claim. See the
[compatibility matrix](README.md#compatibility-matrix).

## VMM off-pin warning

```bash
cloud-hypervisor --version
ch-remote --version
```

The qualified pair is Cloud Hypervisor v53.0 and `ch-remote` 53.0. By default,
the installers replace a mismatched or missing pair with digest-verified static
binaries at that pin. If you set `INSTALL_CHV_ALLOW_VMM_MISMATCH=1`, the host
pair is kept and the install is **OFF-PIN and UNQUALIFIED**; the installer says
so in a warning. `INSTALL_CHV_SKIP_CLOUD_HV=1` skips the VMM install entirely
and runs no version gate, so the host must already provide a compatible pair.

Existing VMM processes keep the old binary after a replacement; only new VMs
use the new one. Restarting the agent adopts the existing VMMs
(`KillMode=process`) rather than replacing their binaries. Recreate a VM if you
need that guest on the new VMM.

## Installer re-run refuses with persistent data

The refusal text lists the trigger:

```text
Persistent CHV data exists (/var/lib/chv/agent/vms, ...,
/var/lib/chv/storage/localdisk, /var/lib/chv/images, or
/var/lib/chv/controlplane.db). Refusing to overwrite it on a re-run.
```

`install.sh` has no in-place upgrade. Choose one:

- **Keep the data:** do not re-run the installer. On a package host, upgrade
  the packages ([upgrade](upgrade.md#package-upgrade-deb-and-rpm)). On an
  all-in-one host, there is no supported data-preserving upgrade in this
  release.
- **Rebuild:** re-run with `--wipe` (or `INSTALL_CHV_WIPE=1`). This destroys
  the database, the monitoring telemetry store (`/var/lib/chv/monitoring`),
  `/etc/chv` (including certificates and node identity), the VMs, host network
  state, and Core authority state. It preserves `/var/lib/chv/images`,
  `/var/lib/chv/hypervisor-fw`, and `/var/lib/chv/backups`. See the
  [wipe table](installer-reference.md#installsh-flags-and---wipe).

`quick-install.sh` is different: re-running it on a host it configured
upgrades in place. It refuses a foreign layout unless `--force`, and `--force`
does not bypass the version floor, architecture check, or checksum
verification. Use `--uninstall` / `--purge`, not `--wipe`
([upgrade § quick-install](upgrade.md#re-run-wipe-and-the-quick-installer)).

## quick-install refuses a release below 0.4.0

The script requires `QUICK_INSTALL_MIN_VERSION=0.4.0` and strips the
prerelease suffix before comparing, so `0.4.0-rc.N` is accepted and `0.3.0`
is refused:

```text
CHV quick install requires v0.4.0 or newer (resolved v0.3.0).
v0.3.0 predates the package-serving shape this path installs: its control
plane does not serve the WebUI and has no dedicated metrics listener, so the
install would come up with a 404 UI.
```

Pin a supported release, or use the qualified installer:

```bash
# Lab path, pinned to the current candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.23

# Qualified installer path.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.23 bash -s
```

`latest` still resolves `0.3.0` until `0.4.0` is stable. See
[current release status](../release/current-status.md).

## VMs fail with `/dev/net/tun`

`vm.boot` fails with `Couldn't open /dev/net/tun: Operation not permitted`
when the agent's device cgroup does not allow the NIC device. The unit needs
**both** entries because any `DeviceAllow` switches the unit to a closed
device cgroup:

```bash
systemctl cat chv-agent | grep DeviceAllow
# DeviceAllow=/dev/kvm rw
# DeviceAllow=/dev/net/tun rw
```

Also check the kernel module and the container boundary:

```bash
ls -l /dev/net/tun
lsmod | grep '^tun' || sudo modprobe tun
```

If the host is a container, `/dev/net/tun` and `/dev/kvm` must be passed into
it; a container without the tun device cannot boot a CHV VM regardless of the
unit. After fixing the unit, apply it and restart the agent:

```bash
sudo systemctl daemon-reload
sudo systemctl restart chv-agent
```

If a VM was already started under the broken unit, delete and recreate it:
`start_vm` now fails visibly, and a retried start or stop/start cycle does not
restore a missing `config.net`. See
[DEPLOYMENT § Cloud Hypervisor Fails to Open /dev/net/tun](../DEPLOYMENT.md#cloud-hypervisor-fails-to-open-devnettun).

## Services crash on secrets or certificates

```bash
systemctl status chv-controlplane chv-agent chv-stord chv-nwd
journalctl -u chv-controlplane -n 100 --no-pager
journalctl -u chv-agent -n 100 --no-pager
```

Check the control-plane auth material:

- Set `jwt_secret` to at least 32 characters and not the shipped placeholder.
  Per-purpose `[secrets]` values (`user_jwt`, `console_jwt`,
  `agent_auth_token`, `credential_encryption`) are also at least 32 characters
  when set explicitly; on a single-host upgrade they may be derived from a
  matching legacy `jwt_secret`.
- `production = true` refuses the local-development auth bypass. Explicit
  per-purpose secrets that are short or the development placeholder are
  startup errors. A missing or short legacy `jwt_secret` is not fatal: the
  daemon falls back to `CHV_JWT_SECRET`, then `/etc/chv/jwt_secret`, then a
  random per-process secret. Every systemd-managed path (packages,
  `install.sh`, and `quick-install.sh`) installs units with `/etc/chv`
  read-only, so that shared-file write fails and each daemon keeps its own
  secret; console JWTs and derived agent tokens then stop matching across
  services. The installers write a matching strong secret at install time, so
  this is a broken-config symptom, not an installer default. Fix it by setting
  the same `jwt_secret` (and any shared per-purpose secrets) explicitly in
  `/etc/chv/controlplane.toml` and `/etc/chv/agent.toml`, then restart the
  units.
- Certificate paths in `controlplane.toml` and `agent.toml` must exist and be
  readable by the `chv` user. `ls -l /etc/chv/certs/` and `openssl x509 -in
  <cert> -noout -subject` are the quick checks.
- `chv-controlplane.service` loads
  `CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key` from
  `/etc/chv/encryption.env` via `EnvironmentFile`; the key itself lives in
  `/etc/chv/encryption.key` (64 hex characters, mode `0600`, owned by `chv`).
  If the key file is missing, empty, malformed, a symlink, or readable by
  group/world, the control plane logs an error naming the path and rejects
  credential writes (fail-closed) rather than storing them in plaintext. Fix
  the key rather than deleting it, and do not regenerate a key that already
  protects stored credentials. A legacy file that still contains
  `CHV_ENCRYPTION_KEY=...` keeps working until the installer migrates it.

Do not paste secret values into tickets or logs. The startup log names the
failing key or path; use that, not the value.

## chvctl missing after install.sh

`scripts/install.sh` does not install `chvctl`; the qualified all-in-one path
is driven by the API and UI. Confirm:

```bash
command -v chvctl || echo "chvctl not installed"
```

To get it, install the `chvctl` package from the release. `quick-install.sh`
also installs `chvctl`, but re-running it on an `install.sh` host is a takeover
that requires `--force` and leaves the old nginx edge in place; do not do that
just to get the CLI. The API and UI do not depend on `chvctl`; the absence is
only a problem for scripts that expect the CLI. See the
[installer reference § Mode differences](installer-reference.md#mode-differences).

## See also

- [Upgrade](upgrade.md) — package upgrades, transitions, and rollback.
- [Quickstart](quickstart.md) — the canonical install and verification flow.
- [Installer reference](installer-reference.md) — flags, trust checks, wipe
  table, and ports.
- [Uninstall](uninstall.md) — removal and `--wipe` paths.
- [OPERATIONS § Troubleshooting Quick Reference](../OPERATIONS.md#troubleshooting-quick-reference)
  — day-2 service and database checks.
- [Package contract](../release/package-contract.md) — package lifecycle,
  config treatment, and manual rollback.
- [Verify Release Artifacts](../release/verify-release-artifacts.md) — keys,
  fingerprints, and checksums.
- [Current release status](../release/current-status.md) — stable, candidate,
  and qualification state.
